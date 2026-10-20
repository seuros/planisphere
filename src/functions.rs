//! Query functions: `fn(params jsonb) RETURNS jsonb`, served at `/functions/{name}`.
//! For request-shaped work that is not a tile: routing (pgRouting), lookups, statistics.
//! They follow the tile functions' rules: discovery by signature, JSON `COMMENT`
//! metadata, verified claims in the transaction (so row-level security applies),
//! `statement_timeout`, and the circuit breaker.

use std::collections::BTreeMap;
use std::sync::Arc;

use deadpool_postgres::Pool;
use rama::http::headers::ContentType;
use rama::http::service::web::extract::{Path, Query, State};
use rama::http::service::web::response::{Headers, IntoResponse, Json};
use rama::http::{HeaderMap, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_postgres::types::Type;

use crate::auth::Claims;
use crate::db::DbError;
use crate::server::{App, AppError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryFunction {
    pub id: String,
    pub schema: String,
    pub function: String,
    pub meta: FunctionMeta,
    /// `SELECT "schema"."fn"($1::jsonb)`, built once at discovery.
    pub sql: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Callable without a token even when auth is on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public: bool,
}

const CATALOG_SQL: &str = "\
SELECT n.nspname, p.proname, obj_description(p.oid, 'pg_proc') \
FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
WHERE n.nspname = ANY($1) \
  AND p.prokind = 'f' \
  AND p.prorettype = 'jsonb'::regtype \
  AND p.pronargs = 1 AND p.proargtypes[0] = 'jsonb'::regtype \
  AND has_function_privilege(p.oid, 'EXECUTE') \
ORDER BY n.nspname, p.proname";

pub async fn discover(
    pool: &Pool,
    schemas: &[String],
) -> Result<BTreeMap<String, QueryFunction>, DbError> {
    if schemas.is_empty() {
        return Ok(BTreeMap::new());
    }
    let client = pool.get().await.map_err(DbError::Acquire)?;
    let rows = client.query(CATALOG_SQL, &[&schemas]).await.map_err(DbError::Query)?;
    Ok(resolve(rows.iter().map(|r| (r.get(0), r.get(1), r.get(2)))))
}

/// Catalog rows to functions; bad metadata and duplicate names are logged and skipped.
pub fn resolve(
    rows: impl IntoIterator<Item = (String, String, Option<String>)>,
) -> BTreeMap<String, QueryFunction> {
    let mut out = BTreeMap::new();
    for (schema, function, comment) in rows {
        let meta = match comment.as_deref().map(str::trim) {
            None | Some("") => FunctionMeta::default(),
            Some(text) if text.starts_with('{') => match serde_json::from_str(text) {
                Ok(meta) => meta,
                Err(error) => {
                    tracing::warn!(schema, function, %error, "skipping query function with bad metadata");
                    continue;
                }
            },
            Some(text) => FunctionMeta { description: Some(text.to_owned()), public: false },
        };
        if let Some(existing) = out.get::<str>(&function) {
            let existing: &QueryFunction = existing;
            tracing::warn!(
                function,
                kept = existing.schema,
                skipped = schema,
                "duplicate query function name"
            );
            continue;
        }
        let sql = format!("SELECT {}.{}($1::jsonb)", quote(&schema), quote(&function));
        out.insert(
            function.clone(),
            QueryFunction { id: function.clone(), schema, function, meta, sql },
        );
    }
    out
}

fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Run a function; claims (when present) are set for row-level security first.
pub async fn call(
    pool: &Pool,
    function: &QueryFunction,
    params: &Value,
    claims: Option<&Claims>,
) -> Result<Value, DbError> {
    let mut client = pool.get().await.map_err(DbError::Acquire)?;
    let tx = client.transaction().await.map_err(DbError::Query)?;
    if let Some(claims) = claims {
        tx.execute("SELECT set_config('request.jwt.claims', $1, true)", &[&&*claims.json])
            .await
            .map_err(DbError::Query)?;
    }
    let row =
        tx.query_typed(&function.sql, &[(params, Type::JSONB)]).await.map_err(DbError::Query)?;
    tx.commit().await.map_err(DbError::Query)?;
    Ok(row.first().and_then(|r| r.get::<_, Option<Value>>(0)).unwrap_or(Value::Null))
}

/// `RAISE EXCEPTION` and data errors are the caller's fault (bad parameters, no route):
/// a 400 with the function's own message. Anything else is a server error.
fn caller_error(error: &DbError) -> Option<String> {
    let DbError::Query(e) = error else { return None };
    let db = e.as_db_error()?;
    let class = &db.code().code()[..2];
    matches!(class, "P0" | "22" | "23").then(|| db.message().to_owned())
}

#[derive(Debug, Deserialize)]
pub struct FunctionPath {
    name: String,
}

pub async fn list(State(app): State<Arc<App>>) -> Json<Value> {
    let catalog = app.catalog.snapshot();
    let functions: Vec<Value> = catalog
        .functions
        .values()
        .map(|f| json!({ "id": f.id, "description": f.meta.description, "public": f.meta.public }))
        .collect();
    Json(json!({ "functions": functions }))
}

/// `GET /functions/{name}?k=v`: query parameters become a JSON object of strings.
pub async fn get(
    State(app): State<Arc<App>>,
    Path(FunctionPath { name }): Path<FunctionPath>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let params =
        Value::Object(query.into_iter().map(|(k, v)| (k, Value::String(v))).collect::<Map<_, _>>());
    run(&app, &name, &params, &headers).await
}

/// `POST /functions/{name}` with a JSON object body.
pub async fn post(
    State(app): State<Arc<App>>,
    Path(FunctionPath { name }): Path<FunctionPath>,
    headers: HeaderMap,
    Json(params): Json<Value>,
) -> Response {
    if !params.is_object() {
        return AppError::BadParamValue {
            param: "body",
            value: "expected a JSON object".to_owned(),
        }
        .into_response();
    }
    run(&app, &name, &params, &headers).await
}

async fn run(app: &App, name: &str, params: &Value, headers: &HeaderMap) -> Response {
    let catalog = app.catalog.snapshot();
    let Some(function) = catalog.functions.get(name) else {
        return AppError::UnknownFunction(name.to_owned()).into_response();
    };
    let claims = match catalog.authorize(headers, function.meta.public) {
        Ok(claims) => claims,
        Err(error) => return error.into_response(),
    };
    let result = app.breaker.call(|| call(&app.pool, function, params, claims.as_ref())).await;
    match result {
        Ok(value) => respond(&value, claims.as_ref()),
        Err(breaker_machines::CircuitError::Execution(error)) => caller_error(&error)
            .map_or_else(|| AppError::Db(error), AppError::FunctionFailed)
            .into_response(),
        Err(other) => AppError::from_circuit(other, app.retry_after_secs).into_response(),
    }
}

fn respond(value: &Value, claims: Option<&Claims>) -> Response {
    let geojson = value.get("type").and_then(Value::as_str) == Some("FeatureCollection");
    let mime = if geojson { "application/geo+json" } else { "application/json" };
    let content_type = ContentType::new(mime.parse().expect("static mime"));
    crate::server::vary(claims, (Headers((content_type,)), value.to_string()).into_response())
}

#[cfg(test)]
mod tests;
