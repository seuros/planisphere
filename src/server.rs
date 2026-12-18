use rama::telemetry::tracing;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use breaker_machines::{AsyncCircuitBreaker, CircuitError, Refusal};
use rama::Layer as _;
use rama::bytes::Bytes;
use rama::futures::async_stream::stream_fn;
use rama::graceful::Scope;
use rama::http::headers::util::Seconds;
use rama::http::headers::{
    CacheControl, ContentType, ETag, HeaderMapExt, Host, IfNoneMatch, RetryAfter,
};
use rama::http::layer::compression::CompressionLayer;
use rama::http::layer::cors::CorsLayer;
use rama::http::layer::error_handling::ErrorHandlerLayer;
use rama::http::layer::timeout::TimeoutLayer;
use rama::http::layer::trace::TraceLayer;
use rama::http::server::HttpServer;
use rama::http::service::web::Router;
use rama::http::service::web::extract::{Path, Query, State, TypedHeader};
use rama::http::service::web::response::{DatastarScript, Sse};
use rama::http::service::web::response::{Headers, Html, IntoResponse, Json};
use rama::http::sse::datastar::PatchElements;
use rama::http::sse::server::{KeepAlive, KeepAliveStream};
use rama::http::{HeaderMap, Response, StatusCode};
use rama::tcp::server::TcpListener;
use rama::utils::str::NonEmptyStr;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgArgumentBuffer, PgTypeInfo};
use sqlx::{Postgres, Row};
use tokio::sync::watch;

use crate::auth::Claims;
use crate::config::{McpConfig, WmsConfig};
use crate::db::{DbError, Pool};
use crate::layers::{Layer, MAX_ZOOM, Signature};
use crate::ogc;
use crate::ratelimit::RateLimitLayer;
use crate::status::{self, Stats};

pub const MVT_MIME: &str = "application/vnd.mapbox-vector-tile";
const PROBLEM_MIME: &str = "application/problem+json";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(30);
const STATUS_TICK: Duration = Duration::from_secs(1);

pub struct App {
    pub pool: Pool,
    pub catalog: crate::catalog::Live,
    pub stats: Arc<Stats>,
    pub cache: crate::cache::TileCache,
    pub timings: crate::metrics::LayerTimings,
    /// Tile queries slower than this are logged with their coordinates.
    pub slow_tile: Duration,
    pub events: crate::events::Hub,
    /// Flips to `true` when shutdown starts, so long-lived SSE streams end promptly.
    pub shutdown: watch::Sender<bool>,
    pub breaker: AsyncCircuitBreaker,
    /// `Retry-After` for 503s while the circuit is open.
    pub retry_after_secs: u64,
    pub public_url: Option<String>,
    pub cache_max_age_secs: u32,
    pub wms: WmsConfig,
    /// Label font, loaded once at startup.
    pub font: crate::render::text::LabelFont,
    /// `MapLibre` glyph ranges rendered from `font` so far.
    pub glyph_cache: crate::fonts::GlyphCache,
    /// How many tile queries run at once, and who waits (AIMD + `CoDel`).
    pub admission: crate::admission::Admission,
    /// The most requested tiles since start.
    pub hot: crate::hot::HotTiles,
    /// Armed fault-injection experiments, per layer.
    #[cfg(feature = "chaos")]
    pub chaos: crate::chaos::Chaos,
}

impl App {
    /// Tile bytes through the cache and the circuit breaker. Database time is recorded
    /// only for queries that actually ran (misses).
    pub async fn tile(
        &self,
        layer: &Layer,
        (z, x, y): (u8, u32, u32),
        query: &BTreeMap<String, String>,
        claims: Option<&Claims>,
    ) -> Result<Bytes, AppError> {
        self.hot.record(&layer.id, (z, x, y));
        let fetch = async {
            let permit = self.admission.acquire().await.map_err(|refused| {
                Stats::bump(&self.stats.tiles_shed);
                tracing::debug!(layer = layer.id, %refused, "tile query shed");
                AppError::Unavailable {
                    reason: crate::admission::SHED_REASON,
                    retry_after_secs: self.retry_after_secs,
                }
            })?;
            let started = Instant::now();
            let fetched =
                self.breaker.call(|| self.query_tile(layer, (z, x, y), query, claims)).await;
            permit.finish(
                matches!(&fetched, Err(CircuitError::Execution(e)) if crate::db::overloaded(e)),
            );
            if !matches!(
                fetched,
                Err(CircuitError::Refused {
                    refusal: Refusal::Open | Refusal::Busy | Refusal::Full,
                    ..
                })
            ) {
                let elapsed = started.elapsed();
                self.stats.record_db(elapsed);
                self.timings.observe(&layer.id, elapsed);
                if elapsed >= self.slow_tile {
                    tracing::warn!(
                        layer = layer.id,
                        z,
                        x,
                        y,
                        ms = elapsed.as_millis(),
                        "slow tile query"
                    );
                }
            }
            fetched.map_err(|e| AppError::from_circuit(e, self.retry_after_secs))
        };
        self.cache.get_or_fetch(&layer.id, (z, x, y), query, claims, fetch).await
    }

    /// One tile query, without cache, admission or breaker. In `chaos` builds an armed
    /// experiment on the layer runs first.
    pub async fn query_tile(
        &self,
        layer: &Layer,
        (z, x, y): (u8, u32, u32),
        query: &BTreeMap<String, String>,
        claims: Option<&Claims>,
    ) -> Result<Bytes, DbError> {
        #[cfg(feature = "chaos")]
        match self.chaos.before_query(&layer.id).await {
            crate::chaos::Outcome::Run => {}
            crate::chaos::Outcome::Fail => return Err(DbError::Injected),
            crate::chaos::Outcome::Garble => return Ok(Bytes::from_static(crate::chaos::GARBLED)),
        }
        // Boxed: sqlx's futures are large, and every tile caller would carry this one inline.
        Box::pin(fetch_tile(&self.pool, layer, z, x, y, query, claims)).await
    }

    /// Count a tile request refused before it reached [`render_tile`].
    pub fn rejected(&self, error: AppError) -> AppError {
        Stats::bump(&self.stats.tiles_client_error);
        error
    }
}

/// `AppError::Unavailable` reason when no pooled connection could be had (503, a server error).
pub const NO_CONNECTION: &str = "no database connection";

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("unknown layer {0:?}")]
    UnknownLayer(String),
    #[error("unknown function {0:?}")]
    UnknownFunction(String),
    #[error("{0}")]
    FunctionFailed(String),
    #[error("unknown tile matrix set {0:?}")]
    UnknownTileMatrixSet(String),
    #[error("unknown query parameter {0:?}")]
    UnknownParam(String),
    #[error("unsupported value {value:?} for parameter {param:?}")]
    BadParamValue { param: &'static str, value: String },
    #[error("tile {z}/{x}/{y} is outside the tile matrix")]
    OutOfMatrix { z: u8, x: u32, y: u32 },
    #[error("zoom {z} is outside layer range {min}..={max}")]
    OutOfZoom { z: u8, min: u8, max: u8 },
    #[error(transparent)]
    Render(crate::render::PlanError),
    #[error("internal error: {0}")]
    Internal(String),
    #[error(transparent)]
    Unauthorized(crate::auth::AuthError),
    #[error("rate limit exceeded")]
    RateLimited { retry_after_secs: f64 },
    #[error("database unavailable: {reason}")]
    Unavailable { reason: &'static str, retry_after_secs: u64 },
    #[error(transparent)]
    Db(#[from] DbError),
}

impl AppError {
    /// For requests that shared one failed fetch (cache coalescing): same status, same message.
    pub fn duplicate(&self) -> Self {
        match self {
            Self::Unavailable { reason, retry_after_secs } => {
                Self::Unavailable { reason, retry_after_secs: *retry_after_secs }
            }
            other => Self::Internal(other.to_string()),
        }
    }

    pub fn from_circuit(error: CircuitError<DbError>, retry_after_secs: u64) -> Self {
        let reason = match error {
            // Unavailable rather than Db: it keeps its 503 when the cache shares the failure.
            CircuitError::Execution(DbError::Acquire(e)) => {
                tracing::warn!(error = %crate::errors::chain(&e), "no database connection");
                NO_CONNECTION
            }
            CircuitError::Execution(e) => return Self::Db(e),
            CircuitError::Refused { refusal: Refusal::Open | Refusal::Busy, .. } => "circuit open",
            CircuitError::Refused { refusal: Refusal::Full, .. } => {
                "too many concurrent tile queries"
            }
            CircuitError::Refused { .. } | CircuitError::Storage(_) => "circuit state unavailable",
        };
        Self::Unavailable { reason, retry_after_secs }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::UnknownLayer(_)
            | Self::UnknownFunction(_)
            | Self::UnknownTileMatrixSet(_)
            | Self::OutOfMatrix { .. }
            | Self::OutOfZoom { .. } => StatusCode::NOT_FOUND,
            Self::UnknownParam(_)
            | Self::BadParamValue { .. }
            | Self::Render(_)
            | Self::FunctionFailed(_) => StatusCode::BAD_REQUEST,
            Self::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Db(DbError::Acquire(_)) | Self::Unavailable { .. } => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::Db(_) | Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        // Circuit rejections are expected during an outage; the breaker logs state changes.
        if status.is_server_error() && !matches!(self, Self::Unavailable { .. }) {
            tracing::error!(error = ?self, "request failed");
        }
        // RFC 7807 fields (OGC API Common) plus `code`/`description` (OGC API Features).
        let title = status.canonical_reason().unwrap_or("error");
        let detail = self.to_string();
        let body = json!({
            "type": "about:blank",
            "title": title,
            "status": status.as_u16(),
            "detail": detail,
            "code": title,
            "description": detail,
        });
        let mime = ContentType::new(PROBLEM_MIME.parse().expect("static mime"));
        let mut response = (status, Headers((mime,)), body.to_string()).into_response();
        let retry_after = match self {
            Self::Unavailable { retry_after_secs, .. } => Some(retry_after_secs),
            Self::RateLimited { retry_after_secs } => Some(ceil_secs(retry_after_secs)),
            _ => None,
        };
        if let Self::Unauthorized(error) = &self {
            let challenge = match error {
                crate::auth::AuthError::Missing => r#"Bearer realm="planisphere""#,
                crate::auth::AuthError::Invalid(_) => {
                    r#"Bearer realm="planisphere", error="invalid_token""#
                }
            };
            response
                .headers_mut()
                .insert("www-authenticate", challenge.parse().expect("static header"));
        }
        if let Some(secs) = retry_after {
            response.headers_mut().typed_insert(RetryAfter::delay(Seconds::new(secs)));
        }
        response
    }
}

/// `Retry-After` is whole seconds; round up so clients never retry too early.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to [1, 3600]")]
const fn ceil_secs(secs: f64) -> u64 {
    secs.ceil().clamp(1.0, 3600.0) as u64
}

pub async fn serve(
    app: App,
    listen: SocketAddr,
    rate_limit: Option<RateLimitLayer>,
    mcp: Option<&McpConfig>,
    listener: crate::db::Listener,
) -> anyhow::Result<()> {
    let app = Arc::new(app);
    let mcp = mcp.map(|config| crate::mcp::service(app.clone(), config, listen)).transpose()?;
    let router = Router::new_with_state(app.clone())
        .with_get("/health", async || Json(json!({ "status": "ok" })))
        .with_get("/ready", ready)
        .with_get("/viewer", Html(include_str!("viewer.html")))
        .with_get("/wms", crate::wms::handle)
        .with_get("/status", Html(include_str!("status.html")))
        .with_get("/status/stream", status_stream)
        .with_get("/events", crate::events::stream)
        .with_get("/metrics", crate::metrics::handle)
        .with_get("/functions", crate::functions::list)
        .with_get("/functions/{name}", crate::functions::get)
        .with_post("/functions/{name}", crate::functions::post)
        .with_get("/assets/datastar.js", DatastarScript::default())
        .with_get("/fonts/{fontstack}/{range}.pbf", crate::fonts::glyphs)
        .with_get("/tiles", list_layers)
        .with_get("/tiles/{layer}.json", tilejson)
        .with_get("/tiles/{layer}/{z}/{x}/{y}.mvt", tile)
        .with_get("/", ogc::landing)
        .with_get("/api", ogc::api)
        .with_get("/conformance", ogc::conformance)
        .with_get("/tileMatrixSets", ogc::tile_matrix_sets)
        .with_get("/tileMatrixSets/{tms}", ogc::tile_matrix_set)
        .with_get("/collections", ogc::collections)
        .with_get("/collections/{collection}", ogc::collection)
        .with_get("/collections/{collection}/tiles", ogc::tilesets)
        .with_get("/collections/{collection}/tiles/{tms}", ogc::tileset)
        .with_get("/collections/{collection}/tiles/{tms}/{tm}/{row}/{col}", ogc::tile);
    let router = match mcp {
        Some(mcp) => {
            tracing::info!("MCP endpoint at /mcp");
            router
                .with_post("/mcp", mcp.clone())
                .with_get("/mcp", mcp.clone())
                .with_delete("/mcp", mcp)
        }
        None => router,
    };

    let service = Arc::new(
        (
            TraceLayer::new_for_http(),
            CorsLayer::permissive(),
            CompressionLayer::new(),
            TimeoutLayer::with_status_code(StatusCode::GATEWAY_TIMEOUT, REQUEST_TIMEOUT),
            rate_limit,
            ErrorHandlerLayer::new(),
        )
            .into_layer(router),
    );

    let scope = Scope::new().with_default_signal().with_grace(SHUTDOWN_GRACE);
    let cancelled = scope.clone_weak();
    let signal_app = app.clone();
    tokio::spawn(async move {
        cancelled.cancelled().await;
        signal_app.shutdown.send_replace(true);
    });
    crate::reload::spawn(&app, listener, &scope);
    let listener = TcpListener::bind_address(listen, scope.clone_weak())
        .await
        .map_err(|e| anyhow::anyhow!("binding {listen}: {e}"))?;
    tracing::info!(%listen, "listening");
    scope.spawn_task(listener.serve(HttpServer::auto(scope.clone_weak()).service(service)));

    scope.join_once_cancelled().await?;
    tracing::info!("shut down");
    Ok(())
}

/// Datastar SSE: re-render the `#status` element every tick until shutdown.
async fn status_stream(State(app): State<Arc<App>>) -> impl IntoResponse {
    let mut shutdown = app.shutdown.subscribe();
    Sse::new(KeepAliveStream::new(
        KeepAlive::new(),
        stream_fn(move |mut yielder| async move {
            let mut tick = tokio::time::interval(STATUS_TICK);
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = shutdown.wait_for(|down| *down) => break,
                }
                app.cache.settle().await;
                let html = status::render(&status::snapshot(&app));
                let event =
                    NonEmptyStr::try_from(html).map_err(rama::error::BoxError::from).and_then(
                        |html| PatchElements::new(html).try_into_sse_event().map_err(Into::into),
                    );
                yielder.yield_item(event).await;
            }
        }),
    ))
}

/// Readiness: 503 while the database circuit is open, so load balancers drain this instance.
async fn ready(State(app): State<Arc<App>>) -> Response {
    let circuit = app.breaker.state().name();
    let status =
        if app.breaker.is_open() { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::OK };
    (status, Json(json!({ "database_circuit": circuit }))).into_response()
}

async fn list_layers(State(app): State<Arc<App>>, host: Option<TypedHeader<Host>>) -> Json<Value> {
    let base = base_url(&app, host.as_ref());
    let catalog = app.catalog.snapshot();
    let layers: Vec<Value> = catalog
        .layers
        .values()
        .map(|layer| {
            json!({
                "id": layer.id,
                "description": layer.meta.description,
                "minzoom": layer.meta.minzoom,
                "maxzoom": layer.meta.maxzoom,
                "crs": layer.meta.crs,
                "tilejson": format!("{base}/tiles/{}.json", layer.id),
            })
        })
        .collect();
    Json(json!({ "layers": layers }))
}

#[derive(Debug, Deserialize)]
struct LayerPath {
    layer: String,
}

async fn tilejson(
    State(app): State<Arc<App>>,
    Path(LayerPath { layer }): Path<LayerPath>,
    host: Option<TypedHeader<Host>>,
) -> Response {
    match app.catalog.snapshot().layer(&layer) {
        Ok(found) => Json(tilejson_doc(found, &base_url(&app, host.as_ref()))).into_response(),
        Err(error) => error.into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct TilePath {
    layer: String,
    z: u8,
    x: u32,
    y: u32,
}

async fn tile(
    State(app): State<Arc<App>>,
    Path(path): Path<TilePath>,
    Query(query): Query<BTreeMap<String, String>>,
    if_none_match: Option<TypedHeader<IfNoneMatch>>,
    headers: HeaderMap,
) -> Response {
    let TilePath { layer, z, x, y } = path;
    let catalog = app.catalog.snapshot();
    let authorized =
        catalog.layer(&layer).and_then(|l| Ok((l, catalog.authorize(&headers, l.meta.public)?)));
    let result = match authorized {
        Ok((layer, claims)) => {
            render_tile(&app, layer, (z, x, y), &query, if_none_match, claims.as_ref()).await
        }
        Err(error) => Err(app.rejected(error)),
    };
    result.unwrap_or_else(IntoResponse::into_response)
}

/// Render a tile and record its outcome in [`Stats`].
pub async fn render_tile(
    app: &App,
    layer: &Layer,
    zxy: (u8, u32, u32),
    query: &BTreeMap<String, String>,
    if_none_match: Option<TypedHeader<IfNoneMatch>>,
    claims: Option<&Claims>,
) -> Result<Response, AppError> {
    let result = render_tile_inner(app, layer, zxy, query, if_none_match, claims).await;
    let stats = &app.stats;
    let counter = match &result {
        Ok(r) if r.status() == StatusCode::NO_CONTENT => Some(&stats.tiles_empty),
        Ok(r) if r.status() == StatusCode::NOT_MODIFIED => Some(&stats.tiles_not_modified),
        Ok(_) => Some(&stats.tiles_ok),
        // Already counted as shed by `App::tile`, which WMS shares.
        Err(AppError::Unavailable { reason, .. }) if *reason == crate::admission::SHED_REASON => {
            None
        }
        Err(AppError::Unavailable { reason, .. }) if *reason == NO_CONNECTION => {
            Some(&stats.tiles_server_error)
        }
        Err(AppError::Unavailable { .. }) => Some(&stats.circuit_rejected),
        Err(AppError::Db(_) | AppError::Internal(_)) => Some(&stats.tiles_server_error),
        Err(_) => Some(&stats.tiles_client_error),
    };
    if let Some(counter) = counter {
        Stats::bump(counter);
    }
    result
}

async fn render_tile_inner(
    app: &App,
    layer: &Layer,
    (z, x, y): (u8, u32, u32),
    query: &BTreeMap<String, String>,
    if_none_match: Option<TypedHeader<IfNoneMatch>>,
    claims: Option<&Claims>,
) -> Result<Response, AppError> {
    check_tile(layer, z, x, y)?;

    let body = app.tile(layer, (z, x, y), query, claims).await?;
    let cache = cache_control(app, claims);
    if body.is_empty() {
        return Ok(vary(claims, (StatusCode::NO_CONTENT, Headers((cache,))).into_response()));
    }

    let etag: ETag = format!("\"{:016x}\"", xxhash_rust::xxh3::xxh3_64(&body))
        .parse()
        .expect("hex digest is a valid entity tag");
    if let Some(TypedHeader(inm)) = if_none_match
        && !inm.precondition_passes(&etag)
    {
        return Ok(vary(
            claims,
            (StatusCode::NOT_MODIFIED, Headers((etag, cache))).into_response(),
        ));
    }
    let mime = ContentType::new(MVT_MIME.parse().expect("static mime"));
    Ok(vary(claims, (Headers((mime, cache, etag)), body).into_response()))
}

/// Per-caller responses must never be stored by shared caches (CDNs, proxies).
pub fn cache_control(app: &App, claims: Option<&Claims>) -> CacheControl {
    let cache = CacheControl::new().with_max_age_seconds(u64::from(app.cache_max_age_secs));
    if claims.is_some() { cache.with_private() } else { cache.with_public() }
}

pub fn vary(claims: Option<&Claims>, mut response: Response) -> Response {
    if claims.is_some() {
        response.headers_mut().insert("vary", "authorization".parse().expect("static header"));
    }
    response
}

pub fn check_tile(layer: &Layer, z: u8, x: u32, y: u32) -> Result<(), AppError> {
    let side = 1u64 << z.min(MAX_ZOOM);
    (z <= MAX_ZOOM && u64::from(x) < side && u64::from(y) < side).ok_or(AppError::OutOfMatrix {
        z,
        x,
        y,
    })?;
    (layer.meta.minzoom..=layer.meta.maxzoom).contains(&z).ok_or(AppError::OutOfZoom {
        z,
        min: layer.meta.minzoom,
        max: layer.meta.maxzoom,
    })
}

pub async fn fetch_tile(
    pool: &Pool,
    layer: &Layer,
    z: u8,
    x: u32,
    y: u32,
    query: &BTreeMap<String, String>,
    claims: Option<&Claims>,
) -> Result<Bytes, DbError> {
    let mut conn = pool.get().await?;
    // x, y < 2^30 so they fit in int4; validated by `check_tile`.
    let (z, x, y) = (i32::from(z), x.cast_signed(), y.cast_signed());
    // Unnamed statements: every call gets a custom plan, so z0 and z18 never share one.
    // The SQL was built at discovery from quoted catalog identifiers.
    let sql = sqlx::AssertSqlSafe(layer.sql.as_str());
    let mut statement = sqlx::query(sql).persistent(false).bind(z).bind(x).bind(y);
    if layer.signature != Signature::Xyz {
        statement = statement.bind(JsonParam(query));
    }
    let row = match claims {
        None => statement.fetch_optional(&mut *conn).await.map_err(DbError::Query)?,
        Some(claims) => {
            // Transaction-local: the claims vanish at COMMIT, before the connection is reused.
            let mut tx = sqlx::Connection::begin(&mut *conn).await.map_err(DbError::Query)?;
            sqlx::query("SELECT set_config('request.jwt.claims', $1, true)")
                .bind(&*claims.json)
                .execute(&mut *tx)
                .await
                .map_err(DbError::Query)?;
            let row = statement.fetch_optional(&mut *tx).await.map_err(DbError::Query)?;
            tx.commit().await.map_err(DbError::Query)?;
            row
        }
    };
    let bytes: Option<Vec<u8>> =
        row.map(|r| r.try_get(0)).transpose().map_err(DbError::Query)?.flatten();
    Ok(bytes.map_or_default(Bytes::from))
}

/// A parameter sent as `json` (sqlx's `Json` is always `jsonb`): the tile query object.
struct JsonParam<'a, T>(&'a T);

/// `json`'s type OID.
const JSON_OID: Oid = Oid(114);

impl<T> sqlx::Type<Postgres> for JsonParam<'_, T> {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(JSON_OID)
    }
}

impl<T: serde::Serialize> sqlx::Encode<'_, Postgres> for JsonParam<'_, T> {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        // `json`'s binary format is its text.
        serde_json::to_writer(&mut **buf, self.0)?;
        Ok(IsNull::No)
    }
}

pub fn base_url(app: &App, host: Option<&TypedHeader<Host>>) -> String {
    match (&app.public_url, host) {
        (Some(url), _) => url.trim_end_matches('/').to_owned(),
        (None, Some(TypedHeader(Host(host)))) => format!("http://{host}"),
        (None, None) => String::new(),
    }
}

fn tilejson_doc(layer: &Layer, base: &str) -> Value {
    let meta = &layer.meta;
    let vector_layers = if meta.vector_layers.is_empty() {
        // Convention: ST_AsMVT(..., '<function name>'). Override via the COMMENT JSON.
        vec![json!({ "id": layer.id, "fields": {} })]
    } else {
        meta.vector_layers.clone()
    };
    let mut doc = json!({
        "tilejson": "3.0.0",
        "name": layer.meta.title(&layer.id),
        "tiles": [format!("{base}/tiles/{}/{{z}}/{{x}}/{{y}}.mvt", layer.id)],
        "minzoom": meta.minzoom,
        "maxzoom": meta.maxzoom,
        "bounds": meta.bounds,
        "vector_layers": vector_layers,
    });
    for (key, value) in [("description", &meta.description), ("attribution", &meta.attribution)] {
        if let Some(value) = value {
            doc[key] = json!(value);
        }
    }
    doc
}

#[cfg(test)]
pub mod test_support;
#[cfg(test)]
mod tests;
