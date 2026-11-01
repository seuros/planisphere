//! Per-layer database statistics from `pg_stat_statements`, matched on each layer's exact
//! tile query (parameterised, so the extension normalises every call to the same text).
//! Empty when the extension is not installed or not readable by planisphere's role.

use std::collections::BTreeMap;

use deadpool_postgres::Pool;
use serde::Serialize;

use crate::db::DbError;
use crate::layers::Layer;

#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct DatabaseStats {
    pub calls: i64,
    pub mean_ms: f64,
    pub stddev_ms: f64,
    pub max_ms: f64,
    pub rows: i64,
    /// Shared buffer hits over hits plus reads: low means tiles come off disk.
    pub cache_hit_ratio: Option<f64>,
}

/// Layer id to its statistics, for the layers `pg_stat_statements` has seen.
pub async fn database_stats<'a>(
    pool: &Pool,
    layers: impl IntoIterator<Item = &'a Layer>,
) -> Result<BTreeMap<String, DatabaseStats>, DbError> {
    let layers: Vec<&Layer> = layers.into_iter().collect();
    let client = pool.get().await.map_err(DbError::Acquire)?;
    let available: bool = client
        .query_one("SELECT to_regclass('pg_stat_statements') IS NOT NULL", &[])
        .await
        .map_err(DbError::Query)?
        .get(0);
    if !available {
        return Ok(BTreeMap::new());
    }
    let queries: Vec<&str> = layers.iter().map(|l| l.sql.as_str()).collect();
    let rows = client
        .query(
            "SELECT query, sum(calls)::bigint, sum(total_exec_time) / nullif(sum(calls), 0),
                    max(stddev_exec_time), max(max_exec_time), sum(rows)::bigint,
                    sum(shared_blks_hit)::float8, sum(shared_blks_read)::float8
             FROM pg_stat_statements
             WHERE query = ANY($1) AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
             GROUP BY query",
            &[&queries],
        )
        .await
        .map_err(DbError::Query)?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let query: &str = row.get(0);
            let layer = layers.iter().find(|l| l.sql == query)?;
            let (hit, read): (f64, f64) = (row.get(6), row.get(7));
            Some((
                layer.id.clone(),
                DatabaseStats {
                    calls: row.get(1),
                    mean_ms: row.get::<_, Option<f64>>(2).unwrap_or(0.0),
                    stddev_ms: row.get(3),
                    max_ms: row.get(4),
                    rows: row.get(5),
                    cache_hit_ratio: (hit + read > 0.0).then(|| hit / (hit + read)),
                },
            ))
        })
        .collect())
}
