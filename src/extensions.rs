//! PostgreSQL extensions planisphere knows how to use. `PostGIS` is required; the rest are
//! detected so features can build on established extensions instead of reimplementing them.
//! The list is bounded by what Amazon RDS for PostgreSQL 18 allows.

use serde::Serialize;
use sqlx::Row;

use crate::db::{DbError, Pool};

/// `(name, purpose)`; every entry is on the RDS for PostgreSQL 18 allow-list.
pub const KNOWN: &[(&str, &str)] = &[
    ("postgis", "geometry, MVT encoding, reprojection (required)"),
    ("postgis_raster", "raster storage and rendering"),
    ("postgis_topology", "topological data model"),
    ("h3", "H3 hexagonal grid indexing"),
    ("h3_postgis", "H3 cells as PostGIS geometry"),
    ("pgrouting", "routing, isochrones, network analysis"),
    ("vector", "vector similarity search (pgvector)"),
    ("pg_cron", "in-database scheduling: view refresh, tile seeding"),
    ("pg_partman", "time-based partitioning of large feature tables"),
    ("pgtap", "unit tests for tile and query functions"),
    ("hypopg", "hypothetical indexes for tile function tuning"),
    ("pg_repack", "online spatial re-clustering"),
    ("btree_gist", "mixed geometry + attribute GiST indexes"),
    ("pg_trgm", "fuzzy text search (geocoding, feature lookup)"),
    ("bloom", "multi-column equality indexes"),
    ("pg_stat_statements", "per-query timing for tile functions"),
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct Extension {
    pub name: &'static str,
    pub purpose: &'static str,
    /// Installed in this database (`CREATE EXTENSION` done).
    pub installed: Option<String>,
    /// Version `CREATE EXTENSION` would install; `None` when the server lacks it.
    pub available: Option<String>,
    pub note: Option<String>,
}

impl Extension {
    pub const fn state(&self) -> &'static str {
        match (&self.installed, &self.available) {
            (Some(_), _) => "installed",
            (None, Some(_)) => "available",
            (None, None) => "missing",
        }
    }
}

/// Raw catalog facts, separate from the query so classification is unit-testable.
#[derive(Debug, Default)]
pub struct Catalog {
    /// `(name, installed_version, default_version)` from `pg_available_extensions`.
    pub rows: Vec<(String, Option<String>, Option<String>)>,
    pub current_database: String,
    /// `cron.database_name`: `pg_cron` lives in exactly one database per cluster.
    pub cron_database: Option<String>,
}

const CATALOG_SQL: &str = "\
SELECT name, installed_version, default_version \
FROM pg_available_extensions WHERE name = ANY($1)";

/// Through `pg_settings`, which simply omits settings an ordinary role may not read
/// (`current_setting` errors instead without `pg_read_all_settings`).
const SETTINGS_SQL: &str = "SELECT current_database(), \
    (SELECT setting FROM pg_settings WHERE name = 'cron.database_name')";

pub async fn detect(pool: &Pool) -> Result<Vec<Extension>, DbError> {
    let mut conn = pool.get().await?;
    let names: Vec<&str> = KNOWN.iter().map(|(name, _)| *name).collect();
    let rows = sqlx::query(CATALOG_SQL)
        .bind(&names)
        .fetch_all(&mut *conn)
        .await
        .map_err(DbError::Query)?;
    let settings = sqlx::query(SETTINGS_SQL).fetch_one(&mut *conn).await.map_err(DbError::Query)?;
    let rows = rows
        .iter()
        .map(|r| Ok((r.try_get(0)?, r.try_get(1)?, r.try_get(2)?)))
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(DbError::Query)?;
    Ok(classify(&Catalog {
        rows,
        current_database: settings.try_get(0).map_err(DbError::Query)?,
        cron_database: settings.try_get(1).map_err(DbError::Query)?,
    }))
}

pub fn classify(catalog: &Catalog) -> Vec<Extension> {
    KNOWN
        .iter()
        .map(|&(name, purpose)| {
            let row = catalog.rows.iter().find(|(n, ..)| n == name);
            let mut ext = Extension {
                name,
                purpose,
                installed: row.and_then(|(_, installed, _)| installed.clone()),
                available: row.and_then(|(.., available)| available.clone()),
                note: None,
            };
            ext.note = note(&ext, catalog);
            ext
        })
        .collect()
}

fn note(ext: &Extension, catalog: &Catalog) -> Option<String> {
    match ext.name {
        "pg_cron" => match &catalog.cron_database {
            Some(db) if *db != catalog.current_database => Some(format!(
                "scheduler runs in database {db:?}; jobs target this one via cron.schedule_in_database"
            )),
            None if ext.available.is_some() => {
                Some("not in shared_preload_libraries (or not visible to this role)".to_owned())
            }
            _ => None,
        },
        // RDS ships 3.8; 4.0 removed pgr_createTopology/pgr_analyzeGraph/pgr_nodeNetwork.
        "pgrouting" => ext
            .installed
            .as_deref()
            .or(ext.available.as_deref())
            .filter(|v| {
                v.split('.').next().and_then(|m| m.parse::<u32>().ok()).is_some_and(|m| m >= 4)
            })
            .map(|_| {
                "4.x: use only functions shared with 3.8 (RDS); pgr_createTopology is gone"
                    .to_owned()
            }),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
