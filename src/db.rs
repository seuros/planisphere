use rama::telemetry::tracing;
use std::num::{NonZeroU8, NonZeroU32};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use breaker_machines::{AsyncCircuitBreaker, Policy, PredicateClassifier, Recovery, Threshold};
use chrono_machines::{Exponential, Retry};
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgPool, Postgres, Row};

use crate::config::{ConfigError, DatabaseConfig};

pub mod iam;
pub mod tls;

const MIN_SERVER_VERSION_NUM: i32 = 180_000;
const MIN_POSTGIS: (u32, u32) = (3, 6);
/// Longest wait for a pooled connection, opening one included.
const POOL_WAIT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// A pooled connection idle this long is pinged before reuse. sqlx has no background reader
/// to notice a server-closed connection, so one dropped while idle (failover, proxy or admin
/// termination) would otherwise fail the next request. Busy connections skip the round trip.
const STALE_AFTER: Duration = Duration::from_secs(1);
/// Startup probe backoff: 250ms doubling to 5s, full jitter.
const PROBE_BACKOFF: Exponential =
    match Exponential::new(Duration::from_millis(250), 2.0, Duration::from_secs(5), 1.0) {
        Some(shape) => shape,
        None => panic!("invalid probe backoff"),
    };

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database TLS settings")]
    Tls(#[from] tls::TlsError),
    #[error("acquiring a database connection")]
    Acquire(#[source] AcquireError),
    #[error("PostGIS is not installed in this database (CREATE EXTENSION postgis)")]
    NoPostgis,
    #[error("database query failed")]
    Query(#[source] sqlx::Error),
    #[error("PostgreSQL 18+ required, server reports {0}")]
    PostgresTooOld(i32),
    #[error("PostGIS 3.6+ required, database has {0}")]
    PostgisTooOld(String),
    #[error(transparent)]
    Iam(#[from] iam::IamError),
    /// A `chaos` experiment's failure, standing in for a lost connection.
    #[cfg(feature = "chaos")]
    #[error("injected fault (chaos experiment)")]
    Injected,
}

/// Why no pooled connection could be had.
#[derive(Debug, thiserror::Error)]
pub enum AcquireError {
    /// Every connection stayed in use for the whole wait: load, not ill health.
    #[error("all {0} pooled connections stayed busy")]
    Saturated(u32),
    /// Opening a connection failed or timed out.
    #[error(transparent)]
    Connect(sqlx::Error),
}

impl DbError {
    /// The server's SQLSTATE, when the error came from the server.
    pub fn sqlstate(&self) -> Option<String> {
        match self {
            Self::Query(e) | Self::Acquire(AcquireError::Connect(e)) => e
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .map(std::borrow::Cow::into_owned),
            _ => None,
        }
    }
}

/// The application's connection pool: sqlx's, plus a count of requests waiting on it.
#[derive(Clone, Debug)]
pub struct Pool {
    inner: PgPool,
    waiting: Arc<AtomicUsize>,
}

/// Connection counts for status and metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolState {
    pub max_size: usize,
    pub size: usize,
    pub available: usize,
    pub waiting: usize,
}

impl Pool {
    /// Connections live until they break: sqlx checks each one as it comes back, and
    /// [`STALE_AFTER`] covers those closed while idle.
    fn lazy(size: u32, options: PgConnectOptions) -> Self {
        let inner = PgPoolOptions::new()
            .max_connections(size)
            .min_connections(0)
            .acquire_timeout(POOL_WAIT)
            .max_lifetime(None)
            .idle_timeout(None)
            .test_before_acquire(false)
            .before_acquire(|conn, meta| {
                Box::pin(async move {
                    if meta.idle_for >= STALE_AFTER {
                        sqlx::Connection::ping(conn).await?;
                    }
                    Ok(true)
                })
            })
            .connect_lazy_with(options);
        Self { inner, waiting: Arc::default() }
    }

    /// A connection, waiting at most [`POOL_WAIT`].
    pub async fn get(&self) -> Result<PoolConnection<Postgres>, DbError> {
        let _waiting = Waiting::new(&self.waiting);
        self.inner.acquire().await.map_err(|error| DbError::Acquire(self.classify(error)))
    }

    /// sqlx reports a timeout the same way whether every connection was busy or a new one
    /// could not be opened. A full pool with nothing idle means busy.
    fn classify(&self, error: sqlx::Error) -> AcquireError {
        let max = self.inner.options().get_max_connections();
        match error {
            sqlx::Error::PoolTimedOut if self.inner.size() >= max && self.inner.num_idle() == 0 => {
                AcquireError::Saturated(max)
            }
            other => AcquireError::Connect(other),
        }
    }

    pub fn status(&self) -> PoolState {
        PoolState {
            max_size: self.inner.options().get_max_connections() as usize,
            size: self.inner.size() as usize,
            available: self.inner.num_idle(),
            waiting: self.waiting.load(Ordering::Relaxed),
        }
    }

    pub const fn pg(&self) -> &PgPool {
        &self.inner
    }
}

/// Counts one waiter while alive.
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The dedicated `LISTEN` connection: no statement timeout, its own name, same TLS and
/// authentication as the pool. sqlx's listener draws it from a pool of one.
#[derive(Clone, Debug)]
pub struct Listener {
    pub pool: PgPool,
}

pub async fn listener(
    config: &DatabaseConfig,
    iam: Option<Arc<iam::IamAuth>>,
) -> Result<Listener, DbError> {
    let options = connect_options(config, iam.is_some())?.application_name("planisphere-listener");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(CONNECT_TIMEOUT)
        .max_lifetime(None)
        .idle_timeout(None)
        .test_before_acquire(false)
        .connect_lazy_with(options);
    if let Some(auth) = iam {
        auth.attach(&pool).await;
    }
    Ok(Listener { pool })
}

/// IAM token signing for `config`, when `iam_auth` is on.
pub fn iam(config: &DatabaseConfig) -> Result<Option<Arc<iam::IamAuth>>, DbError> {
    if !config.iam_auth {
        return Ok(None);
    }
    let parsed = tls::parse(&config.url)?;
    let auth = iam::IamAuth::new(
        &parsed.options,
        parsed.user.as_deref(),
        config.region.as_deref(),
        crate::aws::CredentialsProvider::from_env,
    )?;
    Ok(Some(Arc::new(auth)))
}

/// `config.url` with TLS applied. A token over plaintext is never sent: config validation
/// requires TLS with IAM, and this refuses it again.
fn connect_options(config: &DatabaseConfig, iam: bool) -> Result<PgConnectOptions, DbError> {
    let parsed = tls::parse(&config.url)?;
    if iam && !parsed.settings.encrypts() {
        return Err(DbError::Iam(iam::IamError::NeedsTls));
    }
    // Slow tiles are logged by planisphere, with their coordinates; not twice.
    let options = parsed.options.log_slow_statements(log::LevelFilter::Off, Duration::ZERO);
    Ok(tls::configure(options, &parsed.settings)?)
}

/// The application pool: `pool_size` connections named `planisphere`, each with the
/// configured `statement_timeout`. Connections open on first use.
pub async fn pool(
    config: &DatabaseConfig,
    iam: Option<Arc<iam::IamAuth>>,
) -> Result<Pool, DbError> {
    let pool = lazy_pool(config, iam.is_some())?;
    if let Some(auth) = iam {
        auth.attach(pool.pg()).await;
    }
    Ok(pool)
}

/// [`pool`] without IAM; nothing connects until a connection is requested.
pub fn lazy_pool(config: &DatabaseConfig, iam: bool) -> Result<Pool, DbError> {
    let mut options = connect_options(config, iam)?.application_name("planisphere");
    if config.statement_timeout_ms > 0 {
        options = options.options([("statement_timeout", config.statement_timeout_ms)]);
    }
    let size = u32::try_from(config.pool_size).unwrap_or(u32::MAX);
    Ok(Pool::lazy(size, options))
}

/// Most tile queries allowed at once: `database.breaker.max_concurrency`, else 4 per
/// pooled connection. The breaker's bulkhead and the admission limit's ceiling.
pub const fn max_concurrency(config: &DatabaseConfig) -> usize {
    match config.breaker.max_concurrency {
        0 => config.pool_size.saturating_mul(4),
        n => n,
    }
}

/// Half-open probes that must succeed before the circuit closes.
const HALF_OPEN_SUCCESSES: NonZeroU32 = NonZeroU32::MIN.saturating_add(1);

/// Breaker around tile queries. Trips only on database-health failures; see [`trips_breaker`].
pub fn breaker(config: &DatabaseConfig) -> Result<AsyncCircuitBreaker, ConfigError> {
    let policy = breaker_policy(config)
        .ok_or(ConfigError::Invalid("database.breaker: threshold and window must be > 0"))?;
    Ok(AsyncCircuitBreaker::builder("postgis", policy)
        .classifier(PredicateClassifier::new(|ctx| {
            // Unknown error types are unexpected here; count them rather than hide them.
            ctx.error.downcast_ref::<DbError>().is_none_or(trips_breaker)
        }))
        .on_open(|name| tracing::warn!(circuit = name, "circuit opened: database unhealthy"))
        .on_half_open(|name| tracing::info!(circuit = name, "circuit half-open: probing database"))
        .on_close(|name| tracing::info!(circuit = name, "circuit closed: database healthy"))
        .build_async())
}

/// Count threshold over the window, cooldown with 10% jitter, one probe at a time, and the
/// bulkhead at [`max_concurrency`]. `None` for a zero threshold or window.
fn breaker_policy(config: &DatabaseConfig) -> Option<Policy> {
    let breaker = &config.breaker;
    let failures = NonZeroU32::new(u32::try_from(breaker.failure_threshold).unwrap_or(u32::MAX))?;
    let window = Duration::try_from_secs_f64(breaker.window_secs).ok()?;
    let cooldown = Duration::from_secs(u64::from(breaker.open_secs));
    let recovery = Recovery::new(cooldown, 0.1, HALF_OPEN_SUCCESSES, NonZeroU32::MIN)?;
    let bulkhead = NonZeroU32::new(u32::try_from(max_concurrency(config)).unwrap_or(u32::MAX));
    Policy::new(Threshold::new(Some(failures), None, 0)?, window, recovery, bulkhead)
}

/// Does this error say the database is overloaded, so fewer queries should run at once?
/// Pool wait and statement timeouts count, and so does everything that trips the breaker.
pub fn overloaded(error: &DbError) -> bool {
    match error {
        DbError::Acquire(
            AcquireError::Saturated(_) | AcquireError::Connect(sqlx::Error::PoolTimedOut),
        ) => true,
        DbError::Query(_) if error.sqlstate().as_deref() == Some("57014") => true,
        other => trips_breaker(other),
    }
}

/// Does this error say the database (not the query) is unhealthy?
pub fn trips_breaker(error: &DbError) -> bool {
    match error {
        DbError::Acquire(AcquireError::Connect(_)) | DbError::Query(_) => {
            error.sqlstate().is_none_or(|code| sqlstate_trips(&code))
        }
        // Pool saturation is load, not ill health: the bulkhead handles it.
        DbError::Acquire(AcquireError::Saturated(_))
        | DbError::Tls(_)
        | DbError::NoPostgis
        | DbError::PostgresTooOld(_)
        | DbError::PostgisTooOld(_)
        | DbError::Iam(_) => false,
        #[cfg(feature = "chaos")]
        DbError::Injected => true,
    }
}

/// SQLSTATEs that mean the server is unavailable. Everything else (timeouts via `57014`,
/// data errors `22`, missing objects `42`) is the query's fault and must not open the circuit.
fn sqlstate_trips(code: &str) -> bool {
    code.starts_with("08") // connection exception
        || code.starts_with("53") // insufficient resources
        || code.starts_with("58") // system error (I/O)
        || matches!(code, "57P01" | "57P02" | "57P03") // admin/crash shutdown, cannot connect now
}

/// [`probe`] with exponential backoff on connection failures, for `serve` startup where the
/// database may still be booting. Version and extension errors fail immediately.
pub async fn probe_with_retry(pool: &Pool, attempts: u8) -> Result<String, DbError> {
    let mut retry = Retry::new(PROBE_BACKOFF.into(), NonZeroU8::new(attempts));
    loop {
        match probe(pool).await {
            Err(error @ DbError::Acquire(_)) => {
                let Ok(delay) = retry.failed(rand::random()) else { return Err(error) };
                tracing::warn!(attempt = retry.failures(), "database not ready, retrying");
                tokio::time::sleep(delay).await;
            }
            result => return result,
        }
    }
}

/// How planisphere's database role relates to row-level security.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Privileges {
    pub role: String,
    pub superuser: bool,
    pub bypass_rls: bool,
    /// RLS tables this role owns without `FORCE ROW LEVEL SECURITY`: policies skip it there.
    pub owned_unforced: Vec<String>,
}

impl Privileges {
    /// Row-level security cannot apply to this role at all.
    pub const fn bypasses_rls(&self) -> bool {
        self.superuser || self.bypass_rls
    }
}

const PRIVILEGES_SQL: &str = "\
SELECT current_user::text, r.rolsuper, r.rolbypassrls, \
       array(SELECT c.oid::regclass::text FROM pg_class c \
             WHERE c.relrowsecurity AND NOT c.relforcerowsecurity \
               AND pg_has_role(current_user, c.relowner, 'USAGE') ORDER BY 1) \
FROM pg_roles r WHERE r.rolname = current_user";

pub async fn privileges(pool: &Pool) -> Result<Privileges, DbError> {
    let mut conn = pool.get().await?;
    let row = sqlx::query(PRIVILEGES_SQL).fetch_one(&mut *conn).await.map_err(DbError::Query)?;
    Ok(Privileges {
        role: row.try_get(0).map_err(DbError::Query)?,
        superuser: row.try_get(1).map_err(DbError::Query)?,
        bypass_rls: row.try_get(2).map_err(DbError::Query)?,
        owned_unforced: row.try_get(3).map_err(DbError::Query)?,
    })
}

/// Return the `PostGIS` version. Planisphere refuses to run without PostgreSQL 18 and `PostGIS` 3.6.
pub async fn probe(pool: &Pool) -> Result<String, DbError> {
    let mut conn = pool.get().await?;
    let row = sqlx::query(
        "SELECT current_setting('server_version_num')::int, \
         (SELECT extversion FROM pg_extension WHERE extname = 'postgis')",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(DbError::Query)?;

    let postgis: Option<String> = row.try_get(1).map_err(DbError::Query)?;
    check_versions(row.try_get(0).map_err(DbError::Query)?, postgis.as_deref())
}

fn check_versions(server_version_num: i32, postgis: Option<&str>) -> Result<String, DbError> {
    (server_version_num >= MIN_SERVER_VERSION_NUM)
        .ok_or(DbError::PostgresTooOld(server_version_num))?;
    let postgis = postgis.ok_or(DbError::NoPostgis)?;
    (parse_major_minor(postgis).is_some_and(|v| v >= MIN_POSTGIS))
        .ok_or_else(|| DbError::PostgisTooOld(postgis.to_owned()))?;
    Ok(postgis.to_owned())
}

/// `3.6.1` / `3.7.0rc2` / `3.6.0dev` -> `(3, 6)`.
fn parse_major_minor(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.chars().take_while(char::is_ascii_digit).collect::<String>();
    Some((major, minor.parse().ok()?))
}

#[cfg(test)]
mod tests;
