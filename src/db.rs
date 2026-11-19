use std::num::{NonZeroU8, NonZeroU32};
use std::sync::Arc;
use std::time::Duration;

use breaker_machines::{AsyncCircuitBreaker, Policy, PredicateClassifier, Recovery, Threshold};
use chrono_machines::{Exponential, Retry};
use deadpool_postgres::{
    Manager, ManagerConfig, Pool, PoolError, RecyclingMethod, Runtime, TimeoutType,
};
use tokio_postgres::NoTls;

use crate::config::{ConfigError, DatabaseConfig};

pub mod iam;
pub mod tls;

const MIN_SERVER_VERSION_NUM: i32 = 180_000;
const MIN_POSTGIS: (u32, u32) = (3, 6);
const POOL_WAIT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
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
    #[error("building connection pool")]
    Pool(#[source] deadpool_postgres::BuildError),
    #[error("acquiring a database connection")]
    Acquire(#[source] deadpool_postgres::PoolError),
    #[error("PostGIS is not installed in this database (CREATE EXTENSION postgis)")]
    NoPostgis,
    #[error("database query failed")]
    Query(#[source] tokio_postgres::Error),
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

/// The dedicated `LISTEN` connection: no statement timeout, its own name, same TLS and
/// authentication as the pool.
#[derive(Clone)]
pub struct Listener {
    pub config: tokio_postgres::Config,
    pub tls: Option<tokio_postgres_rustls::MakeRustlsConnect>,
    pub iam: Option<Arc<iam::IamAuth>>,
}

pub fn listener(
    config: &DatabaseConfig,
    iam: Option<Arc<iam::IamAuth>>,
) -> Result<Listener, DbError> {
    let (mut pg, settings) = tls::parse(&config.url)?;
    pg.application_name("planisphere-listener").connect_timeout(CONNECT_TIMEOUT);
    Ok(Listener { config: pg, tls: tls::connector(&settings)?, iam })
}

/// IAM token signing for `config`, when `iam_auth` is on.
pub fn iam(config: &DatabaseConfig) -> Result<Option<Arc<iam::IamAuth>>, DbError> {
    if !config.iam_auth {
        return Ok(None);
    }
    let (pg, _) = tls::parse(&config.url)?;
    let auth = iam::IamAuth::new(
        &pg,
        config.region.as_deref(),
        crate::aws::CredentialsProvider::from_env,
    )?;
    Ok(Some(Arc::new(auth)))
}

pub fn pool(config: &DatabaseConfig, iam: Option<Arc<iam::IamAuth>>) -> Result<Pool, DbError> {
    let (mut pg, settings) = tls::parse(&config.url)?;
    pg.application_name("planisphere");
    if config.statement_timeout_ms > 0 {
        pg.options(format!("-c statement_timeout={}", config.statement_timeout_ms));
    }
    let recycling = ManagerConfig { recycling_method: RecyclingMethod::Fast };
    let manager = match (tls::connector(&settings)?, iam) {
        (Some(tls), Some(auth)) => {
            Manager::from_connect(pg, iam::IamConnect { tls, auth }, recycling)
        }
        // Config validation requires TLS with IAM; a token over plaintext is never sent.
        (None, Some(_)) => return Err(DbError::Iam(iam::IamError::NeedsTls)),
        (Some(rustls), None) => Manager::from_config(pg, rustls, recycling),
        (None, None) => Manager::from_config(pg, NoTls, recycling),
    };
    Pool::builder(manager)
        .max_size(config.pool_size)
        .runtime(Runtime::Tokio1)
        .wait_timeout(Some(POOL_WAIT))
        .create_timeout(Some(CONNECT_TIMEOUT))
        .build()
        .map_err(DbError::Pool)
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
        DbError::Acquire(PoolError::Timeout(_)) => true,
        DbError::Query(e) if e.code().is_some_and(|c| c.code() == "57014") => true,
        other => trips_breaker(other),
    }
}

/// Does this error say the database (not the query) is unhealthy?
pub fn trips_breaker(error: &DbError) -> bool {
    match error {
        DbError::Acquire(PoolError::Backend(e)) | DbError::Query(e) => {
            e.code().is_none_or(|code| sqlstate_trips(code.code()))
        }
        // Pool saturation is load, not ill health: the bulkhead handles it.
        DbError::Acquire(PoolError::Timeout(TimeoutType::Wait))
        | DbError::Tls(_)
        | DbError::Pool(_)
        | DbError::NoPostgis
        | DbError::PostgresTooOld(_)
        | DbError::PostgisTooOld(_)
        | DbError::Iam(_) => false,
        DbError::Acquire(_) => true,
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
    let client = pool.get().await.map_err(DbError::Acquire)?;
    let row = client.query_one(PRIVILEGES_SQL, &[]).await.map_err(DbError::Query)?;
    Ok(Privileges {
        role: row.get(0),
        superuser: row.get(1),
        bypass_rls: row.get(2),
        owned_unforced: row.get(3),
    })
}

/// Return the `PostGIS` version. Planisphere refuses to run without PostgreSQL 18 and `PostGIS` 3.6.
pub async fn probe(pool: &Pool) -> Result<String, DbError> {
    let client = pool.get().await.map_err(DbError::Acquire)?;
    let row = client
        .query_one(
            "SELECT current_setting('server_version_num')::int, \
             (SELECT extversion FROM pg_extension WHERE extname = 'postgis')",
            &[],
        )
        .await
        .map_err(DbError::Query)?;

    let postgis: Option<String> = row.get(1);
    check_versions(row.get(0), postgis.as_deref())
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
