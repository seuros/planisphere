use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

mod vitals;

pub use vitals::{DOWNLOAD_MARGIN, VitalsSettings};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("parsing config")]
    Parse(#[from] toml::de::Error),
    #[error("invalid config: {0}")]
    Invalid(&'static str),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    /// Base URL advertised in TileJSON/OGC links. Derived from the request `Host` when unset.
    pub public_url: Option<String>,
    pub database: DatabaseConfig,
    #[serde(default)]
    pub tiles: TilesConfig,
    #[serde(default)]
    pub rate_limit: RateLimitConfig,
    #[serde(default)]
    pub mcp: McpConfig,
    #[serde(default)]
    pub wms: WmsConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub functions: FunctionsConfig,
    /// Street-level geocoding from OpenStreetMap extracts (`planisphere geocoder sync`).
    pub geocoder: Option<GeocoderConfig>,
    /// `planisphere worker`: recurring jobs scheduled and run through stampeded.
    #[serde(default)]
    pub worker: WorkerConfig,
}

/// `planisphere worker`: its stampeded database, queue and schedules.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WorkerConfig {
    /// The stampeded database. `$PLANISPHERE_WORKER_DATABASE_URL` wins. Unset: the jobs
    /// live in `database.url`.
    pub database_url: Option<String>,
    /// The queue this worker claims from and schedules into.
    pub queue: String,
    /// The schedule owner: a sync makes this owner's schedules exactly the declared ones
    /// and leaves every other owner's alone.
    pub owner: String,
    /// Install or upgrade stampeded's schema on start (safe to repeat). Turn off when
    /// another runtime owns the schema of a shared database.
    pub migrate: bool,
    /// Run stampeded's maintenance in-process: the scheduler that turns due schedules
    /// into jobs, the reaper, expiry and pruning. Turn off when a stampeded daemon
    /// already serves this database.
    pub maintenance: bool,
    pub pool_size: u32,
    /// How long a running job may finish after SIGTERM/SIGINT before it is stopped and
    /// handed back to the queue.
    pub shutdown_grace_secs: u64,
    pub geocoder_sync: JobSchedule,
    /// Host vitals that stop claiming while short (`[worker.vitals]`). Unset: none watched.
    pub vitals: Option<VitalsSettings>,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            database_url: None,
            queue: "planisphere".to_owned(),
            owner: "planisphere".to_owned(),
            migrate: true,
            maintenance: true,
            pool_size: 4,
            shutdown_grace_secs: 20,
            geocoder_sync: JobSchedule::default(),
            vitals: None,
        }
    }
}

impl WorkerConfig {
    /// `database_url`, else the tile database's URL. The jobs database is reached with the
    /// URL alone, so an IAM-authenticated tile database cannot stand in for it.
    pub fn jobs_database_url<'a>(
        &'a self,
        database: &'a DatabaseConfig,
    ) -> Result<&'a str, ConfigError> {
        match &self.database_url {
            Some(url) => Ok(url),
            None if database.iam_auth => Err(ConfigError::Invalid(
                "worker.database_url (or $PLANISPHERE_WORKER_DATABASE_URL) is required with \
                 database.iam_auth",
            )),
            None => Ok(&database.url),
        }
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if let Some(url) = &self.database_url {
            (!url.trim().is_empty()).ok_or(ConfigError::Invalid("worker.database_url is empty"))?;
        }
        (!self.queue.trim().is_empty()).ok_or(ConfigError::Invalid("worker.queue is empty"))?;
        (!self.owner.trim().is_empty()).ok_or(ConfigError::Invalid("worker.owner is empty"))?;
        (self.pool_size > 0).ok_or(ConfigError::Invalid("worker.pool_size must be > 0"))?;
        if let Some(vitals) = &self.vitals {
            vitals.validate()?;
        }
        self.geocoder_sync.validate()
    }

    /// What a geocoder download must leave free on `data_dir`: `vitals.min_free`, else
    /// [`DOWNLOAD_MARGIN`]. The one-shot `geocoder sync` honours it too.
    pub fn download_reserve(&self) -> stampeded::FreeSpace {
        self.vitals.as_ref().map_or(DOWNLOAD_MARGIN, |v| v.min_free)
    }
}

/// One recurring job: when it runs and how long it may take.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct JobSchedule {
    /// Five-field cron expression.
    pub cron: String,
    /// IANA zone the cron fields are read in.
    pub timezone: String,
    /// The worker stops a run after this long and retries it later.
    pub job_timeout_secs: u64,
    /// The database gives up on a run it has not heard from for this long, so another
    /// worker may claim it. Must exceed `job_timeout_secs`.
    pub expire_seconds: u32,
    /// Attempts per occurrence, the first included.
    pub max_attempts: u16,
    /// Worker deaths tolerated per occurrence.
    pub max_interruptions: u16,
}

impl Default for JobSchedule {
    /// Daily, sized for a large country: a France extract is about 4.5 GB to download,
    /// read and load.
    fn default() -> Self {
        Self {
            cron: "20 4 * * *".to_owned(),
            timezone: "UTC".to_owned(),
            job_timeout_secs: 6 * 3600,
            expire_seconds: 8 * 3600,
            max_attempts: 3,
            max_interruptions: 1,
        }
    }
}

impl JobSchedule {
    fn validate(&self) -> Result<(), ConfigError> {
        stampeded::Cron::parse(&self.cron).map_err(|_| {
            ConfigError::Invalid("worker.geocoder_sync.cron is not a five-field cron expression")
        })?;
        (!self.timezone.trim().is_empty())
            .ok_or(ConfigError::Invalid("worker.geocoder_sync.timezone is empty"))?;
        (self.job_timeout_secs > 0)
            .ok_or(ConfigError::Invalid("worker.geocoder_sync.job_timeout_secs must be > 0"))?;
        // stampeded: a job still running past its expiry can be claimed a second time.
        (i32::try_from(self.expire_seconds).is_ok()
            && u64::from(self.expire_seconds) > self.job_timeout_secs)
            .ok_or(ConfigError::Invalid(
                "worker.geocoder_sync.expire_seconds must exceed job_timeout_secs",
            ))?;
        (i16::try_from(self.max_attempts).is_ok_and(|n| n >= 1)).ok_or(ConfigError::Invalid(
            "worker.geocoder_sync.max_attempts must be between 1 and 32767",
        ))?;
        i16::try_from(self.max_interruptions).is_ok().ok_or(ConfigError::Invalid(
            "worker.geocoder_sync.max_interruptions must be at most 32767",
        ))?;
        Ok(())
    }
}

/// Countries whose OpenStreetMap addresses `planisphere geocoder sync` loads.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GeocoderConfig {
    /// ISO 3166-1 alpha-2 codes, normalized to upper case. Countries dropped from this
    /// list lose their rows on the next sync.
    pub countries: Vec<String>,
    /// Schema holding the address table and the lookup functions.
    pub schema: String,
    /// Where extracts are downloaded, relative to the config file. Unset: the user's
    /// cache directory.
    pub data_dir: Option<PathBuf>,
    /// Geofabrik's extract index (the JSON without geometries).
    pub index_url: String,
    /// Geofabrik region id per country, for codes the index maps to several extracts.
    pub extracts: std::collections::BTreeMap<String, String>,
}

impl Default for GeocoderConfig {
    fn default() -> Self {
        Self {
            countries: Vec::new(),
            schema: "planisphere_geocoder".to_owned(),
            data_dir: None,
            index_url: "https://download.geofabrik.de/index-v1-nogeom.json".to_owned(),
            extracts: std::collections::BTreeMap::new(),
        }
    }
}

impl GeocoderConfig {
    /// `data_dir`, else `$XDG_CACHE_HOME`, `~/.cache` or the temp dir, plus
    /// `planisphere/geocoder`.
    pub fn data_dir(&self) -> PathBuf {
        if let Some(dir) = &self.data_dir {
            return dir.clone();
        }
        let env = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        env("XDG_CACHE_HOME")
            .or_else(|| env("HOME").map(|home| home.join(".cache")))
            .unwrap_or_else(std::env::temp_dir)
            .join("planisphere")
            .join("geocoder")
    }

    /// Upper-case and de-duplicate the country codes, then check every value.
    fn normalize(&mut self) -> Result<(), ConfigError> {
        let mut seen = std::collections::BTreeSet::new();
        self.countries = self
            .countries
            .iter()
            .map(|code| code.trim().to_ascii_uppercase())
            .filter(|code| seen.insert(code.clone()))
            .collect();
        self.countries.iter().all(|code| is_alpha2(code)).ok_or(ConfigError::Invalid(
            "geocoder.countries: each entry must be an ISO 3166-1 alpha-2 code such as \"LU\"",
        ))?;
        self.extracts = std::mem::take(&mut self.extracts)
            .into_iter()
            .map(|(code, region)| (code.trim().to_ascii_uppercase(), region))
            .collect();
        self.extracts.keys().all(|code| self.countries.contains(code)).ok_or(
            ConfigError::Invalid("geocoder.extracts: every key must be listed in countries"),
        )?;
        is_identifier(&self.schema).ok_or(ConfigError::Invalid(
            "geocoder.schema must be a lower-case SQL identifier (a-z, 0-9, _)",
        ))?;
        (self.index_url.starts_with("https://") || self.index_url.starts_with("http://"))
            .ok_or(ConfigError::Invalid("geocoder.index_url must be an https:// URL"))?;
        Ok(())
    }
}

fn is_alpha2(code: &str) -> bool {
    code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase())
}

/// A plain lower-case identifier: safe to splice into SQL once double-quoted.
fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && name.len() <= 63
}

/// Query functions `fn(params jsonb) RETURNS jsonb` at `/functions/{name}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FunctionsConfig {
    /// Schemas scanned for query functions; empty disables them.
    pub schemas: Vec<String>,
}

impl Default for FunctionsConfig {
    fn default() -> Self {
        Self { schemas: vec!["api".to_owned()] }
    }
}

/// JWT verification. With no issuers, auth is off (development only): every layer is public.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuthConfig {
    /// Required `aud` claim.
    pub audience: String,
    /// Clock skew tolerated on `exp` / `nbf`.
    pub leeway_secs: u64,
    pub issuers: Vec<IssuerConfig>,
    /// Start even when connected as a superuser or `BYPASSRLS` role (RLS would not apply).
    pub allow_privileged_role: bool,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            audience: "planisphere".to_owned(),
            leeway_secs: 30,
            issuers: Vec::new(),
            allow_privileged_role: false,
        }
    }
}

/// One trusted token issuer: a single public key, or a JWKS file or URL (key rotation).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssuerConfig {
    /// Exact `iss` claim value.
    pub iss: String,
    /// PEM public key, relative to the config file.
    pub public_key: Option<PathBuf>,
    /// `EdDSA`, `ES256`, `ES384`, `RS256`, `PS256`… (required with `public_key`).
    pub algorithm: Option<String>,
    /// JWKS JSON file, relative to the config file; keys are chosen by `kid`.
    pub jwks_file: Option<PathBuf>,
    /// JWKS URL (`https://`; plain `http://` only to loopback), fetched at startup and
    /// refreshed in the background, or early when a token names an unknown `kid`.
    pub jwks_url: Option<String>,
    #[serde(default = "default_jwks_refresh_secs")]
    pub jwks_refresh_secs: u64,
}

const fn default_jwks_refresh_secs() -> u64 {
    300
}

/// WMS 1.3.0 / 1.1.1 at `/wms`, rendered from the tile functions.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WmsConfig {
    pub title: String,
    /// `MapLibre` style JSON (v8 subset). Unset: one automatic style per layer.
    pub style: Option<PathBuf>,
    /// Largest WIDTH/HEIGHT accepted, advertised as MaxWidth/MaxHeight.
    pub max_size: u32,
    /// Most tiles one `GetMap` may fetch across all its layers.
    pub max_tiles: usize,
    /// TrueType/OpenType font for labels, relative to the config file. Unset: bundled
    /// Noto Sans (Latin, Greek, Cyrillic).
    pub font: Option<PathBuf>,
}

impl Default for WmsConfig {
    fn default() -> Self {
        Self {
            title: "planisphere".to_owned(),
            style: None,
            max_size: 4096,
            max_tiles: 64,
            font: None,
        }
    }
}

/// Admin MCP endpoint at `/mcp`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct McpConfig {
    pub enabled: bool,
    /// Environment variable holding the bearer token. Required unless `listen` is loopback.
    pub token_env: String,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self { enabled: true, token_env: "PLANISPHERE_MCP_TOKEN".to_owned() }
    }
}

/// Per-client-IP GCRA limit on every route except `/health` and `/ready`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RateLimitConfig {
    /// Sustained rate; 0 disables rate limiting.
    pub requests_per_sec: f64,
    /// Requests allowed back-to-back from idle (a map viewport loads dozens of tiles at once).
    pub burst: u32,
    /// Key on the first `X-Forwarded-For` hop. Only enable behind a proxy that sets it.
    pub trust_x_forwarded_for: bool,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self { requests_per_sec: 50.0, burst: 100, trust_x_forwarded_for: false }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TilesConfig {
    /// Schemas scanned for tile functions `fn(z int, x int, y int [, query json]) RETURNS bytea`.
    pub schemas: Vec<String>,
    pub cache_max_age_secs: u32,
    /// In-process tile cache budget; 0 disables it.
    pub cache_max_mb: u64,
    /// Safety net for data changed without a change trigger.
    pub cache_ttl_secs: u64,
    /// Log tile queries slower than this (milliseconds).
    pub slow_ms: u64,
    /// Tile queries waiting for a slot longer than this, for a whole `queue_interval_ms`,
    /// start being shed with 503 (`CoDel`).
    pub queue_target_ms: u64,
    pub queue_interval_ms: u64,
    /// No tile query waits for a slot longer than this.
    pub queue_max_wait_ms: u64,
}

impl Default for TilesConfig {
    fn default() -> Self {
        Self {
            schemas: vec!["public".to_owned()],
            cache_max_age_secs: 300,
            cache_max_mb: 256,
            cache_ttl_secs: 3600,
            slow_ms: 1000,
            queue_target_ms: 50,
            queue_interval_ms: 500,
            queue_max_wait_ms: 2000,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseConfig {
    /// libpq-style connection string or `postgres://` URL. `$PLANISPHERE_DATABASE_URL` wins.
    pub url: String,
    #[serde(default = "DatabaseConfig::default_pool_size")]
    pub pool_size: usize,
    /// Per-connection `statement_timeout`; 0 disables it.
    #[serde(default = "DatabaseConfig::default_statement_timeout_ms")]
    pub statement_timeout_ms: u32,
    /// `serve` retries the initial connection this many times (exponential backoff).
    #[serde(default = "DatabaseConfig::default_connect_attempts")]
    pub connect_attempts: u8,
    #[serde(default)]
    pub breaker: BreakerConfig,
    /// RDS IAM database authentication: each new connection signs a 15-minute token from
    /// the process's AWS credentials instead of using a password. Needs TLS (`sslmode`).
    #[serde(default)]
    pub iam_auth: bool,
    /// AWS region for `iam_auth`; else `$AWS_REGION` or `$AWS_DEFAULT_REGION`.
    #[serde(default)]
    pub region: Option<String>,
}

/// Circuit breaker around tile queries. Only database-health failures count
/// (connection loss, `08`/`53`/`57P0x` SQLSTATEs), never per-query errors.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BreakerConfig {
    /// Health failures within `window_secs` that open the circuit.
    pub failure_threshold: usize,
    pub window_secs: f64,
    /// How long the circuit stays open before probing; also the `Retry-After` value.
    pub open_secs: u32,
    /// Concurrent tile queries before shedding load; 0 = 4 x `pool_size`.
    pub max_concurrency: usize,
}

impl Default for BreakerConfig {
    fn default() -> Self {
        Self { failure_threshold: 5, window_secs: 30.0, open_secs: 10, max_concurrency: 0 }
    }
}

impl DatabaseConfig {
    const fn default_pool_size() -> usize {
        8
    }

    const fn default_statement_timeout_ms() -> u32 {
        10_000
    }

    const fn default_connect_attempts() -> u8 {
        10
    }
}

/// Overrides `database.url`, so credentials need not live in the config file.
pub const DATABASE_URL_ENV: &str = "PLANISPHERE_DATABASE_URL";
/// Overrides `public_url`, so one config file serves every deployment.
pub const PUBLIC_URL_ENV: &str = "PLANISPHERE_PUBLIC_URL";
/// Overrides `geocoder.countries` (comma-separated codes), so deployments sharing a
/// config file can load different countries.
pub const GEOCODER_COUNTRIES_ENV: &str = "PLANISPHERE_GEOCODER_COUNTRIES";
/// Overrides `worker.database_url`, so the jobs database's credentials need not live in
/// the config file either.
pub const WORKER_DATABASE_URL_ENV: &str = "PLANISPHERE_WORKER_DATABASE_URL";

/// Values the environment overrides, applied before validation.
#[derive(Debug, Default)]
struct Overrides {
    database_url: Option<String>,
    public_url: Option<String>,
    geocoder_countries: Option<String>,
    worker_database_url: Option<String>,
}

impl Config {
    /// Read `path`, apply `$PLANISPHERE_DATABASE_URL`, `$PLANISPHERE_PUBLIC_URL`,
    /// `$PLANISPHERE_GEOCODER_COUNTRIES` and `$PLANISPHERE_WORKER_DATABASE_URL`, and
    /// resolve relative paths against the config file's directory.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let raw = std::fs::read_to_string(path)
            .map_err(|source| ConfigError::Read { path: path.to_owned(), source })?;
        let env = |name| std::env::var(name).ok().filter(|value: &String| !value.trim().is_empty());
        let overrides = Overrides {
            database_url: env(DATABASE_URL_ENV),
            public_url: env(PUBLIC_URL_ENV),
            geocoder_countries: env(GEOCODER_COUNTRIES_ENV),
            worker_database_url: env(WORKER_DATABASE_URL_ENV),
        };
        Self::build(&raw, overrides, path.parent())
    }

    #[cfg(test)]
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        Self::build(raw, Overrides::default(), None)
    }

    fn build(raw: &str, overrides: Overrides, base: Option<&Path>) -> Result<Self, ConfigError> {
        let mut config: Self = toml::from_str(raw)?;
        if let Some(url) = overrides.database_url {
            config.database.url = url;
        }
        if let Some(url) = overrides.public_url {
            config.public_url = Some(url);
        }
        if let Some(list) = overrides.geocoder_countries {
            config.geocoder.get_or_insert_with(GeocoderConfig::default).countries = list
                .split(',')
                .map(str::trim)
                .filter(|code| !code.is_empty())
                .map(str::to_owned)
                .collect();
        }
        if let Some(url) = overrides.worker_database_url {
            config.worker.database_url = Some(url);
        }
        if let Some(base) = base {
            let resolve = |path: &mut PathBuf| {
                if path.is_relative() {
                    *path = base.join(&*path);
                }
            };
            let paths = config.wms.style.iter_mut().chain(config.wms.font.iter_mut()).chain(
                config
                    .auth
                    .issuers
                    .iter_mut()
                    .flat_map(|i| i.public_key.iter_mut().chain(i.jwks_file.iter_mut())),
            );
            paths.for_each(&resolve);
            if let Some(dir) = config.geocoder.as_mut().and_then(|g| g.data_dir.as_mut()) {
                resolve(dir);
            }
        }
        if let Some(geocoder) = &mut config.geocoder {
            geocoder.normalize()?;
        }
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        (!self.database.url.trim().is_empty())
            .ok_or(ConfigError::Invalid("database.url is empty"))?;
        (self.database.pool_size > 0)
            .ok_or(ConfigError::Invalid("database.pool_size must be > 0"))?;
        let breaker = &self.database.breaker;
        (breaker.failure_threshold > 0)
            .ok_or(ConfigError::Invalid("database.breaker.failure_threshold must be > 0"))?;
        std::time::Duration::try_from_secs_f64(breaker.window_secs)
            .is_ok_and(|window| !window.is_zero())
            .ok_or(ConfigError::Invalid("database.breaker.window_secs must be > 0"))?;
        (breaker.open_secs > 0)
            .ok_or(ConfigError::Invalid("database.breaker.open_secs must be > 0"))?;
        (self.database.connect_attempts > 0)
            .ok_or(ConfigError::Invalid("database.connect_attempts must be > 0"))?;
        if self.database.iam_auth {
            let parsed = crate::db::tls::parse(&self.database.url).map_err(|_| {
                ConfigError::Invalid("database.url is not a valid connection string")
            })?;
            parsed.settings.encrypts().ok_or(ConfigError::Invalid(
                "database.iam_auth needs TLS: set sslmode=require, verify-ca or verify-full",
            ))?;
        }
        (self.tiles.queue_target_ms > 0)
            .ok_or(ConfigError::Invalid("tiles.queue_target_ms must be > 0"))?;
        (self.tiles.queue_interval_ms > 0)
            .ok_or(ConfigError::Invalid("tiles.queue_interval_ms must be > 0"))?;
        let limit = &self.rate_limit;
        (limit.requests_per_sec.is_finite() && limit.requests_per_sec >= 0.0)
            .ok_or(ConfigError::Invalid("rate_limit.requests_per_sec must be >= 0"))?;
        (limit.requests_per_sec == 0.0 || limit.burst > 0)
            .ok_or(ConfigError::Invalid("rate_limit.burst must be > 0"))?;
        (self.wms.max_size >= 64).ok_or(ConfigError::Invalid("wms.max_size must be >= 64"))?;
        (self.wms.max_tiles > 0).ok_or(ConfigError::Invalid("wms.max_tiles must be > 0"))?;
        (!self.auth.audience.trim().is_empty())
            .ok_or(ConfigError::Invalid("auth.audience is empty"))?;
        for issuer in &self.auth.issuers {
            (!issuer.iss.trim().is_empty())
                .ok_or(ConfigError::Invalid("auth.issuers[].iss is empty"))?;
            match (&issuer.public_key, &issuer.algorithm, &issuer.jwks_file, &issuer.jwks_url) {
                (Some(_), Some(_), None, None)
                | (None, None, Some(_), None)
                | (None, None, None, Some(_)) => {}
                _ => {
                    return Err(ConfigError::Invalid(
                        "each auth issuer needs exactly one of public_key + algorithm, \
                         jwks_file, or jwks_url",
                    ));
                }
            }
            (issuer.jwks_refresh_secs > 0)
                .ok_or(ConfigError::Invalid("auth.issuers[].jwks_refresh_secs must be > 0"))?;
        }
        (!self.tiles.schemas.is_empty()).ok_or(ConfigError::Invalid("tiles.schemas is empty"))?;
        if let Some(url) = &self.public_url {
            (url.starts_with("http://") || url.starts_with("https://"))
                .ok_or(ConfigError::Invalid("public_url must start with http:// or https://"))?;
        }
        self.worker.validate()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
