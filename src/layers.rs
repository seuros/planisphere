//! Tile layers are `PostgreSQL` functions:
//! `fn(z int, x int, y int [, query json|jsonb]) RETURNS bytea`, the same contract Martin and
//! `pg_tileserv` use. Optional metadata lives in the function `COMMENT` as JSON.

use rama::telemetry::tracing;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use sqlx::Row;

use crate::db::{DbError, Pool};

/// Deepest `WebMercatorQuad` tile matrix defined by OGC 17-083r4.
pub const MAX_ZOOM: u8 = 24;

#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub id: String,
    pub schema: String,
    pub function: String,
    pub signature: Signature,
    pub meta: LayerMeta,
    /// `SELECT "schema"."fn"($1, $2, $3[, $4])`, built once at discovery.
    pub sql: String,
    pub security_definer: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signature {
    /// `(z, x, y)`
    Xyz,
    /// `(z, x, y, query json)`
    XyzJson,
    /// `(z, x, y, query jsonb)`
    XyzJsonb,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LayerCrs {
    #[default]
    Earth,
    Local,
}

impl LayerCrs {
    #[expect(clippy::trivially_copy_pass_by_ref, reason = "serde's skip_serializing_if passes &T")]
    pub const fn is_earth(&self) -> bool {
        matches!(self, Self::Earth)
    }
}

/// JSON accepted in `COMMENT ON FUNCTION`. A plain-text comment becomes the description.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LayerMeta {
    /// Human-readable name (WMS `Title`, OGC API `title`, `TileJSON` `name`); the id if unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    #[serde(default)]
    pub minzoom: u8,
    #[serde(default = "LayerMeta::default_maxzoom")]
    pub maxzoom: u8,
    /// WGS84 `[west, south, east, north]`.
    #[serde(default = "LayerMeta::default_bounds")]
    pub bounds: [f64; 4],
    /// `earth` (default): Web Mercator tiles of real-world data. `local`: the function
    /// tiles its own planar space (e.g. a game world in SRID 0), so the layer is served
    /// only as XYZ tiles and left out of OGC API, WMS and anything that assumes the Earth.
    #[serde(default, skip_serializing_if = "LayerCrs::is_earth")]
    pub crs: LayerCrs,
    /// Served without a token even when auth is on (basemaps, public views).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public: bool,
    /// `TileJSON` `vector_layers`, passed through verbatim.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vector_layers: Vec<serde_json::Value>,
}

impl LayerMeta {
    /// `title`, else the layer id.
    pub fn title<'a>(&'a self, id: &'a str) -> &'a str {
        self.title.as_deref().unwrap_or(id)
    }

    const fn default_maxzoom() -> u8 {
        22
    }

    const fn default_bounds() -> [f64; 4] {
        [-180.0, -85.051_128_779_806_59, 180.0, 85.051_128_779_806_59]
    }

    fn defaults() -> Self {
        Self { maxzoom: Self::default_maxzoom(), bounds: Self::default_bounds(), ..Self::default() }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MetaError {
    #[error("comment JSON is invalid: {0}")]
    Json(String),
    #[error("minzoom {min} must be <= maxzoom {max} <= {MAX_ZOOM}")]
    ZoomRange { min: u8, max: u8 },
}

/// Raw catalog row; kept separate from `Layer` so signature matching is unit-testable.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub schema: String,
    pub function: String,
    /// `format_type()` of each input argument.
    pub arg_types: Vec<String>,
    pub comment: Option<String>,
    /// Runs as its owner, not as planisphere's role: row-level security sees the owner.
    pub security_definer: bool,
}

const CATALOG_SQL: &str = "\
SELECT n.nspname, p.proname, \
       array(SELECT format_type(t, NULL) FROM unnest(p.proargtypes::oid[]) t), \
       obj_description(p.oid, 'pg_proc'), p.prosecdef \
FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
WHERE n.nspname = ANY($1) \
  AND p.prokind = 'f' \
  AND p.prorettype = 'bytea'::regtype \
  AND p.pronargs BETWEEN 3 AND 4 \
  AND has_function_privilege(p.oid, 'EXECUTE') \
ORDER BY n.nspname, p.proname";

pub async fn discover(pool: &Pool, schemas: &[String]) -> Result<Vec<Layer>, DbError> {
    let mut conn = pool.get().await?;
    let rows = sqlx::query(CATALOG_SQL)
        .bind(schemas)
        .fetch_all(&mut *conn)
        .await
        .map_err(DbError::Query)?;
    let candidates = rows
        .iter()
        .map(|row| {
            Ok(Candidate {
                schema: row.try_get(0)?,
                function: row.try_get(1)?,
                arg_types: row.try_get(2)?,
                comment: row.try_get(3)?,
                security_definer: row.try_get(4)?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(DbError::Query)?;
    Ok(resolve(candidates))
}

/// Turn catalog rows into layers. Rejects are logged, never silently dropped.
pub fn resolve(candidates: impl IntoIterator<Item = Candidate>) -> Vec<Layer> {
    let mut by_id: BTreeMap<String, Layer> = BTreeMap::new();
    for candidate in candidates {
        let Some(signature) = match_signature(&candidate.arg_types) else {
            tracing::debug!(
                schema = candidate.schema,
                function = candidate.function,
                args = ?candidate.arg_types,
                "skipping bytea function: not a (z int, x int, y int [, json]) signature"
            );
            continue;
        };
        let meta = match parse_meta(candidate.comment.as_deref()) {
            Ok(meta) => meta,
            Err(error) => {
                tracing::warn!(
                    schema = candidate.schema,
                    function = candidate.function,
                    %error,
                    "skipping tile function with bad metadata"
                );
                continue;
            }
        };
        let id = candidate.function.clone();
        if let Some(existing) = by_id.get(&id) {
            tracing::warn!(
                id,
                kept = existing.schema,
                skipped = candidate.schema,
                "duplicate tile function name across schemas"
            );
            continue;
        }
        let sql = tile_sql(&candidate.schema, &candidate.function, signature);
        by_id.insert(
            id.clone(),
            Layer {
                id,
                schema: candidate.schema,
                function: candidate.function,
                signature,
                meta,
                sql,
                security_definer: candidate.security_definer,
            },
        );
    }
    by_id.into_values().collect()
}

fn match_signature(arg_types: &[String]) -> Option<Signature> {
    let [z, x, y, rest @ ..] = arg_types else { return None };
    [z, x, y].iter().all(|t| t.as_str() == "integer").then_some(())?;
    match rest {
        [] => Some(Signature::Xyz),
        [q] if q == "json" => Some(Signature::XyzJson),
        [q] if q == "jsonb" => Some(Signature::XyzJsonb),
        _ => None,
    }
}

/// Half the width given to a zero-width bounds axis (a single point): about 11 m. Clients
/// build requests from advertised bounds, and an empty box is not a valid WMS `BBOX`.
const POINT_PAD_DEG: f64 = 0.000_1;

fn widen([mut w, mut s, mut e, mut n]: [f64; 4]) -> [f64; 4] {
    if w >= e {
        (w, e) = ((w - POINT_PAD_DEG).max(-180.0), (e + POINT_PAD_DEG).min(180.0));
    }
    if s >= n {
        (s, n) = ((s - POINT_PAD_DEG).max(-90.0), (n + POINT_PAD_DEG).min(90.0));
    }
    [w, s, e, n]
}

fn parse_meta(comment: Option<&str>) -> Result<LayerMeta, MetaError> {
    let meta = match comment.map(str::trim) {
        None | Some("") => LayerMeta::defaults(),
        Some(text) if text.starts_with('{') => {
            serde_json::from_str(text).map_err(|e| MetaError::Json(e.to_string()))?
        }
        Some(text) => LayerMeta { description: Some(text.to_owned()), ..LayerMeta::defaults() },
    };
    (meta.minzoom <= meta.maxzoom && meta.maxzoom <= MAX_ZOOM)
        .ok_or(MetaError::ZoomRange { min: meta.minzoom, max: meta.maxzoom })?;
    let mut meta = meta;
    meta.bounds = widen(meta.bounds);
    Ok(meta)
}

fn tile_sql(schema: &str, function: &str, signature: Signature) -> String {
    let target = format!("{}.{}", quote_ident(schema), quote_ident(function));
    match signature {
        Signature::Xyz => format!("SELECT {target}($1, $2, $3)"),
        Signature::XyzJson => format!("SELECT {target}($1, $2, $3, $4::json)"),
        Signature::XyzJsonb => format!("SELECT {target}($1, $2, $3, $4::jsonb)"),
    }
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

#[cfg(test)]
pub mod test_support;
#[cfg(test)]
mod tests;
