//! Street-level geocoding from OpenStreetMap address data.
//!
//! `planisphere geocoder sync` downloads each configured country's Geofabrik extract,
//! keeps the address nodes, and replaces that country's rows in `<schema>.addresses`. The
//! lookups are query functions (`address_search`, `address_reverse`) the sync installs in
//! the same schema, served at `/functions/{name}` like any other.

pub mod download;
pub mod extract;
pub mod index;
pub mod space;
pub mod sql;
pub mod store;

use rama::telemetry::tracing;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use sqlx::PgConnection;
use stampeded::FreeSpace;
use tokio::sync::mpsc;

use crate::config::{FunctionsConfig, GeocoderConfig};
use crate::db::{DbError, Pool};
use crate::fetch::FetchError;

/// Addresses per batch handed from the PBF reader to `COPY`.
const BATCH: usize = 10_000;
/// Batches buffered between the reader and `COPY`: bounds memory on large extracts.
const CHANNEL_DEPTH: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum GeocoderError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("database query failed")]
    Query(#[from] sqlx::Error),
    #[error("PostGIS is not installed in this database (CREATE EXTENSION postgis)")]
    NoPostgis,
    #[error("another geocoder sync is running on schema {0}")]
    Busy(String),
    #[error("fetching the Geofabrik index")]
    Index(#[source] FetchError),
    #[error(transparent)]
    Resolve(#[from] index::IndexError),
    #[error(transparent)]
    Download(#[from] download::DownloadError),
    #[error("reading {path}")]
    Pbf {
        path: PathBuf,
        #[source]
        source: osmpbf::Error,
    },
    #[error("address reader task failed")]
    Reader(#[from] tokio::task::JoinError),
    #[error("{failed} of {total} countries failed to sync")]
    Failed { failed: usize, total: usize },
    /// Every country that did not sync was refused for disk space: nothing else is wrong,
    /// so the run is worth retrying once space is freed.
    #[error(
        "{} of {total} countries not synced for lack of disk space: {}",
        shortages.len(),
        shortages.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
    )]
    NoRoom { shortages: Vec<space::Shortage>, total: usize },
    /// Every country that did not sync failed on the source side in a way that passes:
    /// Geofabrik had not published the file yet (`-latest` redirects to a dated file that
    /// 404s until it is), or it was overloaded, down or unreachable. Worth retrying later.
    #[error(
        "Geofabrik has not published the extract yet or is temporarily unavailable \
         ({} of {total} countries); try again later: {}",
        sources.len(),
        sources.join("; ")
    )]
    SourceUnavailable {
        /// `<country or "index">: <error>`, one per country (or the index) that failed.
        sources: Vec<String>,
        total: usize,
    },
}

/// Why one country did not sync.
#[derive(Debug)]
pub enum Setback {
    /// Its download would have left less than the reserve free.
    NoRoom(space::Shortage),
    /// The source may serve it later: `<country>: <error>`.
    SourceUnavailable(String),
    /// Anything else: a real failure.
    Failed,
}

impl Setback {
    /// Classify `error`, the reason `country` did not sync.
    pub fn of(country: &str, error: GeocoderError) -> Self {
        match error {
            GeocoderError::Download(download::DownloadError::NoRoom(shortage)) => {
                Self::NoRoom(shortage)
            }
            GeocoderError::Download(error) if error.is_transient() => {
                Self::SourceUnavailable(format!("{country}: {}", crate::errors::chain(&error)))
            }
            _ => Self::Failed,
        }
    }
}

/// The run's outcome once every country has been tried. Any real failure fails the run;
/// with none, setbacks that pass defer it: [`GeocoderError::NoRoom`] when disk space is
/// all that is missing, else [`GeocoderError::SourceUnavailable`] (a country short of space
/// is then retried with the rest, and was logged).
pub fn verdict(
    loaded: Vec<Loaded>,
    setbacks: Vec<Setback>,
    total: usize,
) -> Result<Vec<Loaded>, GeocoderError> {
    if setbacks.is_empty() {
        return Ok(loaded);
    }
    if setbacks.iter().any(|s| matches!(s, Setback::Failed)) {
        return Err(GeocoderError::Failed { failed: setbacks.len(), total });
    }
    let mut shortages = Vec::new();
    let mut sources = Vec::new();
    for setback in setbacks {
        match setback {
            Setback::NoRoom(shortage) => shortages.push(shortage),
            Setback::SourceUnavailable(source) => sources.push(source),
            Setback::Failed => {}
        }
    }
    if sources.is_empty() {
        return Err(GeocoderError::NoRoom { shortages, total });
    }
    Err(GeocoderError::SourceUnavailable { sources, total })
}

/// One country's completed load.
#[derive(Debug)]
pub struct Loaded {
    pub country: String,
    pub region: String,
    pub source_date: Option<String>,
    pub rows: u64,
    pub downloaded: bool,
    pub nodes: u64,
    pub elapsed: Duration,
}

/// Bring the database in line with `config`: schema and functions, removed countries
/// deleted, every configured country reloaded. One country failing does not stop the
/// others; the run then ends in [`GeocoderError::Failed`], or in
/// [`GeocoderError::NoRoom`] when every failure was a download refused because it would
/// leave less than `reserve` free in the data directory.
pub async fn sync(
    config: &GeocoderConfig,
    functions: &FunctionsConfig,
    pool: &Pool,
    reserve: FreeSpace,
) -> Result<Vec<Loaded>, GeocoderError> {
    if !functions.schemas.contains(&config.schema) {
        tracing::warn!(
            schema = config.schema,
            "the geocoder schema is not in [functions] schemas: `serve` will not expose \
             address_search / address_reverse"
        );
    }
    // Detached, so it never goes back to the pool: the advisory lock is per session, and a
    // sync cut short (timeout, shutdown) must not leave a pooled connection holding it or
    // mid-transaction. Closing the connection, or dropping it, releases both.
    let mut conn = pool.get().await?.detach();
    let result = sync_locked(&mut conn, config, reserve).await;
    if let Err(error) = sqlx::Connection::close(conn).await {
        tracing::debug!(error = crate::errors::chain(&error), "closing the geocoder connection");
    }
    result
}

async fn sync_locked(
    client: &mut PgConnection,
    config: &GeocoderConfig,
    reserve: FreeSpace,
) -> Result<Vec<Loaded>, GeocoderError> {
    sqlx::raw_sql(
        "SET statement_timeout = 0; SET client_min_messages = warning; \
         SET application_name = 'planisphere-geocoder'",
    )
    .execute(&mut *client)
    .await?;
    if !store::try_lock(client, &config.schema).await? {
        return Err(GeocoderError::Busy(config.schema.clone()));
    }
    let (ext, trgm_available) = store::extensions(client).await?;
    let ext = ext.ok_or(GeocoderError::NoPostgis)?;
    match (&ext.trgm, trgm_available) {
        (Some(schema), _) => tracing::info!(schema, "pg_trgm installed: fuzzy street matching"),
        (None, true) => tracing::info!(
            "pg_trgm is not installed: skipping the trigram street index, streets match \
             exactly (case-insensitive); CREATE EXTENSION pg_trgm and re-sync for fuzzy matching"
        ),
        (None, false) => tracing::info!(
            "pg_trgm is not available on this server: skipping the trigram street index, \
             streets match exactly (case-insensitive)"
        ),
    }
    let path: Vec<String> = [Some(&config.schema), Some(&ext.postgis), ext.trgm.as_ref()]
        .into_iter()
        .flatten()
        .map(|s| sql::quote(s))
        .collect();
    sqlx::query("SELECT set_config('search_path', $1, false)")
        .bind(path.join(", "))
        .execute(&mut *client)
        .await?;
    store::prepare(client, &config.schema, &ext).await?;
    store::notify_reload(client).await?;

    for (country, rows) in store::prune(client, &config.schema, &config.countries).await? {
        tracing::info!(country, rows, "country removed from the config: rows deleted");
    }
    if config.countries.is_empty() {
        tracing::info!("no countries configured");
        return Ok(Vec::new());
    }

    let total = config.countries.len();
    let index = match download::get_small(&config.index_url).await {
        Ok(index) => index,
        Err(error) if error.is_transient() => {
            let source = format!("index: {}", crate::errors::chain(&error));
            return Err(GeocoderError::SourceUnavailable { sources: vec![source], total });
        }
        Err(error) => return Err(GeocoderError::Index(error)),
    };
    let data_dir = config.data_dir();
    let mut loaded = Vec::new();
    let mut setbacks = Vec::new();
    for country in &config.countries {
        match sync_country(client, config, &index, &data_dir, country, reserve).await {
            Ok(done) => {
                tracing::info!(
                    country = done.country,
                    region = done.region,
                    source_date = done.source_date.as_deref().unwrap_or("unknown"),
                    rows = done.rows,
                    nodes = done.nodes,
                    downloaded = done.downloaded,
                    secs = format!("{:.1}", done.elapsed.as_secs_f64()),
                    "country loaded"
                );
                loaded.push(done);
            }
            Err(error) => {
                let shown = crate::errors::chain(&error);
                let setback = Setback::of(country, error);
                match &setback {
                    Setback::NoRoom(_) => {
                        tracing::warn!(
                            country,
                            error = shown,
                            "country deferred: not enough disk space"
                        );
                    }
                    Setback::SourceUnavailable(_) => tracing::warn!(
                        country,
                        error = shown,
                        "country deferred: extract not published yet or source unavailable"
                    ),
                    Setback::Failed => {
                        tracing::error!(country, error = shown, "country failed to sync");
                    }
                }
                setbacks.push(setback);
            }
        }
    }
    verdict(loaded, setbacks, total)
}

async fn sync_country(
    client: &mut PgConnection,
    config: &GeocoderConfig,
    index_json: &[u8],
    data_dir: &std::path::Path,
    country: &str,
    reserve: FreeSpace,
) -> Result<Loaded, GeocoderError> {
    let started = Instant::now();
    let extract =
        index::resolve(index_json, country, config.extracts.get(country).map(String::as_str))?;
    let dest = data_dir.join(format!("{}.osm.pbf", extract.id.replace('/', "_")));
    tracing::info!(country, region = extract.id, url = extract.pbf_url, "checking extract");
    let local = download::fetch_verified(&extract.pbf_url, &dest, reserve).await?;
    tracing::info!(
        country,
        path = %local.path.display(),
        md5 = local.md5,
        downloaded = local.downloaded,
        "extract ready"
    );

    let (sender, receiver) = mpsc::channel(CHANNEL_DEPTH);
    let path = local.path.clone();
    let reader = tokio::task::spawn_blocking(move || {
        extract::read(&path, BATCH, |batch| sender.blocking_send(batch).is_ok())
    });
    let mut tx = sqlx::Connection::begin(&mut *client).await?;
    store::stage(&mut tx).await?;
    let copied = store::copy(&mut tx, receiver).await;
    // The reader's outcome first: a truncated read must never replace a country's rows.
    let summary =
        reader.await?.map_err(|source| GeocoderError::Pbf { path: local.path.clone(), source })?;
    let copied = copied?;
    let source = store::Source {
        country,
        region: &extract.id,
        url: &extract.pbf_url,
        md5: &local.md5,
        replication_timestamp: summary.replication_timestamp,
    };
    let (rows, source_date) = store::replace(&mut tx, &config.schema, &source).await?;
    tx.commit().await?;
    debug_assert_eq!(rows, copied);
    store::analyze(client, &config.schema).await?;
    Ok(Loaded {
        country: country.to_owned(),
        region: extract.id,
        source_date,
        rows,
        downloaded: local.downloaded,
        nodes: summary.nodes,
        elapsed: started.elapsed(),
    })
}

#[cfg(test)]
mod tests;
