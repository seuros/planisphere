use std::collections::BTreeMap;
use std::time::Instant;

use mcp_host::prelude::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Tools;
use crate::catalog::Catalog;
use crate::db::DbError;
use crate::layers::{Layer, LayerMeta, Signature};
use crate::server::{AppError, check_tile, fetch_tile};
use crate::status;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NoParams {}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct HotTilesParams {
    /// How many tiles to list (default 20, at most 64 are tracked).
    #[schemars(range(min = 1, max = 64))]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LayerParams {
    /// Layer id as listed by `list_layers`.
    pub layer: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProbeParams {
    pub layer: String,
    /// Zoom level (tile matrix).
    pub z: u8,
    pub x: u32,
    pub y: u32,
    /// Query parameters forwarded to `query json` layers.
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    /// Claims to run the tile function with, as if a token carried them (e.g.
    /// `{"tenant": "acme"}`), to see what that tenant sees under row-level security.
    #[serde(default)]
    pub claims: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct LayerInfo {
    pub id: String,
    pub function: String,
    pub accepts_query: bool,
    pub minzoom: u8,
    pub maxzoom: u8,
    pub description: Option<String>,
    pub bounds: [f64; 4],
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct LayerStats {
    /// Whether `pg_stat_statements` had anything on these layers.
    pg_stat_statements: bool,
    layers: Vec<LayerStat>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct LayerStat {
    id: String,
    /// Timings planisphere measured, since it started.
    served: Option<crate::metrics::Summary>,
    /// `pg_stat_statements` for this layer's tile query, since its last reset.
    database: Option<crate::stats::DatabaseStats>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct LayerList {
    pub layers: Vec<LayerInfo>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct LayerDescription {
    #[serde(flatten)]
    pub info: LayerInfo,
    /// `vector_layers` from the function comment, if any.
    pub vector_layers: Vec<serde_json::Value>,
    /// `pg_get_functiondef` output: the SQL that builds every tile.
    pub source: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ProbeResult {
    pub layer: String,
    pub tile: String,
    pub bytes: usize,
    pub empty: bool,
    pub db_ms: f64,
    pub circuit: String,
}

fn info(layer: &Layer) -> LayerInfo {
    let LayerMeta { minzoom, maxzoom, bounds, description, .. } = layer.meta.clone();
    LayerInfo {
        id: layer.id.clone(),
        function: format!("{}.{}", layer.schema, layer.function),
        accepts_query: layer.signature != Signature::Xyz,
        minzoom,
        maxzoom,
        description,
        bounds,
    }
}

/// `to_regprocedure` text for the layer's exact overload.
fn regprocedure(layer: &Layer) -> String {
    let extra = match layer.signature {
        Signature::Xyz => "",
        Signature::XyzJson => ",json",
        Signature::XyzJsonb => ",jsonb",
    };
    format!("{}.{}(integer,integer,integer{extra})", quote(&layer.schema), quote(&layer.function))
}

fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn tool_error(error: &AppError) -> ToolError {
    match error {
        AppError::Db(_) | AppError::Unavailable { .. } | AppError::Internal(_) => {
            ToolError::Execution(error.to_string())
        }
        _ => ToolError::InvalidArguments(error.to_string()),
    }
}

#[mcp_router]
impl Tools {
    fn layer<'c>(catalog: &'c Catalog, id: &str) -> Result<&'c Layer, ToolError> {
        catalog.layer(id).map_err(|e| tool_error(&e))
    }

    #[mcp_tool(name = "status", read_only = true, idempotent = true, output = "status::Status")]
    /// Server health: database circuit state, pool usage, tile counters, layers.
    async fn status(
        &self,
        _ctx: Ctx<'_>,
        _params: Parameters<NoParams>,
    ) -> Result<status::Status, ToolError> {
        self.app.cache.settle().await;
        Ok(status::snapshot(&self.app))
    }

    #[mcp_tool(name = "list_layers", read_only = true, idempotent = true, output = "LayerList")]
    /// Tile layers: each is a `PostgreSQL` function `fn(z, x, y [, query json]) RETURNS bytea`.
    async fn list_layers(
        &self,
        _ctx: Ctx<'_>,
        _params: Parameters<NoParams>,
    ) -> Result<LayerList, ToolError> {
        let layers = self.app.catalog.snapshot().layers.values().map(info).collect();
        Ok(LayerList { layers })
    }

    #[mcp_tool(
        name = "describe_layer",
        read_only = true,
        idempotent = true,
        output = "LayerDescription"
    )]
    /// One layer's metadata plus the SQL source of its tile function.
    async fn describe_layer(
        &self,
        _ctx: Ctx<'_>,
        params: Parameters<LayerParams>,
    ) -> Result<LayerDescription, ToolError> {
        let catalog = self.app.catalog.snapshot();
        let layer = Self::layer(&catalog, &params.0.layer)?;
        let client = self
            .app
            .pool
            .get()
            .await
            .map_err(|e| tool_error(&AppError::Db(DbError::Acquire(e))))?;
        let row = client
            .query_one("SELECT pg_get_functiondef(to_regprocedure($1))", &[&regprocedure(layer)])
            .await
            .map_err(|e| tool_error(&AppError::Db(DbError::Query(e))))?;
        let description = LayerDescription {
            info: info(layer),
            vector_layers: layer.meta.vector_layers.clone(),
            source: row.get(0),
        };
        Ok(description)
    }

    #[mcp_tool(name = "layer_stats", read_only = true, idempotent = true, output = "LayerStats")]
    /// Per-layer tile performance: planisphere's own database timings since start (count,
    /// mean, estimated p50/p95/p99), and `PostgreSQL`'s view from `pg_stat_statements`
    /// (calls, mean, stddev, max, rows, buffer cache hit ratio) when it is installed.
    /// Slowest layers first.
    async fn layer_stats(
        &self,
        _ctx: Ctx<'_>,
        _params: Parameters<NoParams>,
    ) -> Result<LayerStats, ToolError> {
        let catalog = self.app.catalog.snapshot();
        let database = crate::stats::database_stats(&self.app.pool, catalog.layers.values())
            .await
            .map_err(|e| tool_error(&AppError::Db(e)))?;
        let mut layers: Vec<LayerStat> = catalog
            .layers
            .keys()
            .map(|id| LayerStat {
                id: id.clone(),
                served: self.app.timings.summary(id),
                database: database.get(id).cloned(),
            })
            .collect();
        let slowness = |l: &LayerStat| {
            l.database
                .as_ref()
                .map(|d| d.mean_ms)
                .or_else(|| l.served.as_ref().map(|s| s.mean_ms))
                .unwrap_or(0.0)
        };
        layers.sort_by(|a, b| slowness(b).total_cmp(&slowness(a)));
        Ok(LayerStats { pg_stat_statements: !database.is_empty(), layers })
    }

    #[mcp_tool(
        name = "hot_tiles",
        read_only = true,
        idempotent = true,
        output = "crate::hot::HotTilesReport"
    )]
    /// The most requested tiles since start (Space-Saving over 64 counters): candidates to
    /// pre-render or cache longer. Each count may overstate by `overestimate`.
    async fn hot_tiles(
        &self,
        _ctx: Ctx<'_>,
        params: Parameters<HotTilesParams>,
    ) -> Result<crate::hot::HotTilesReport, ToolError> {
        Ok(self.app.hot.report(params.0.limit.unwrap_or(20)))
    }

    #[mcp_tool(name = "probe_tile", read_only = true, output = "ProbeResult")]
    /// Render one tile now (through the circuit breaker) and report size and database time.
    /// Probes are not counted in `/status` tile statistics.
    async fn probe_tile(
        &self,
        _ctx: Ctx<'_>,
        params: Parameters<ProbeParams>,
    ) -> Result<ProbeResult, ToolError> {
        let ProbeParams { layer, z, x, y, query, claims } = params.0;
        let claims = claims.as_ref().map(crate::auth::Claims::trusted);
        let catalog = self.app.catalog.snapshot();
        let layer = Self::layer(&catalog, &layer)?;
        check_tile(layer, z, x, y).map_err(|e| tool_error(&e))?;
        let started = Instant::now();
        let body = self
            .app
            .breaker
            .call(|| fetch_tile(&self.app.pool, layer, z, x, y, &query, claims.as_ref()))
            .await
            .map_err(|e| tool_error(&AppError::from_circuit(e, self.app.retry_after_secs)))?;
        let result = ProbeResult {
            layer: layer.id.clone(),
            tile: format!("{z}/{x}/{y}"),
            bytes: body.len(),
            empty: body.is_empty(),
            db_ms: started.elapsed().as_secs_f64() * 1000.0,
            circuit: self.app.breaker.state_name().to_owned(),
        };
        Ok(result)
    }

    #[mcp_tool(name = "reload", idempotent = true, output = "crate::catalog::ReloadReport")]
    /// Rediscover tile functions and extensions and reload the WMS style. Returns what changed;
    /// on failure the current catalog keeps serving.
    async fn reload(
        &self,
        _ctx: Ctx<'_>,
        _params: Parameters<NoParams>,
    ) -> Result<crate::catalog::ReloadReport, ToolError> {
        let report = self
            .app
            .catalog
            .reload(&self.app.pool, "MCP reload")
            .await
            .map_err(|e| ToolError::Execution(crate::errors::chain(&e)))?;
        self.app.cache.invalidate_all();
        if !report.changes.is_empty() {
            status::Stats::bump(&self.app.stats.reloads);
            self.app
                .events
                .publish(crate::events::Published::Catalog { generation: report.generation });
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests;
