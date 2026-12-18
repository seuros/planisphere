//! Prometheus text exposition at `/metrics`, rendered from the live counters.

use rama::telemetry::tracing;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use probabilistic_machines::TDigest;
use rama::http::Response;
use rama::http::headers::ContentType;
use rama::http::service::web::extract::State;
use rama::http::service::web::response::{Headers, IntoResponse};

use crate::server::App;
use crate::status::{self, Status};

/// Upper bounds in seconds; tile queries span sub-millisecond to many seconds.
const BUCKETS: [f64; 12] = [0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0];

#[derive(Debug, Default)]
pub struct Histogram {
    buckets: [AtomicU64; BUCKETS.len()],
    count: AtomicU64,
    sum_micros: AtomicU64,
}

impl Histogram {
    pub fn observe(&self, elapsed: Duration) {
        let secs = elapsed.as_secs_f64();
        if let Some(i) = BUCKETS.iter().position(|bound| secs <= *bound) {
            self.buckets[i].fetch_add(1, Ordering::Relaxed);
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.sum_micros.fetch_add(micros, Ordering::Relaxed);
    }

    /// `_bucket` lines are cumulative, as Prometheus requires.
    fn write(&self, out: &mut String, name: &str, labels: &str) {
        let mut cumulative = 0;
        for (bound, bucket) in BUCKETS.iter().zip(&self.buckets) {
            cumulative += bucket.load(Ordering::Relaxed);
            line(out, &format!("{name}_bucket{{{labels},le=\"{bound}\"}}"), cumulative);
        }
        let count = self.count.load(Ordering::Relaxed);
        line(out, &format!("{name}_bucket{{{labels},le=\"+Inf\"}}"), count);
        #[expect(clippy::cast_precision_loss, reason = "seconds as a float")]
        let sum = self.sum_micros.load(Ordering::Relaxed) as f64 / 1e6;
        writeln!(out, "{name}_sum{{{labels}}} {sum}").expect("writing to a String cannot fail");
        line(out, &format!("{name}_count{{{labels}}}"), count);
    }
}

/// Tile database time as seen by planisphere, in milliseconds. Quantiles come from a
/// t-digest (probabilistic-machines), so the tails are sharp.
#[derive(Debug, Clone, PartialEq, serde::Serialize, schemars::JsonSchema)]
pub struct Summary {
    pub count: u64,
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

/// Empty t-digest at compression 100: about 100 centroids, sub-percent error at p99.
const EMPTY_DIGEST: TDigest = TDigest::new(100).expect("compression is at least MIN_COMPRESSION");

/// One layer's timings: a histogram for Prometheus and a t-digest for quantiles.
#[derive(Debug)]
struct LayerTiming {
    histogram: Histogram,
    digest: Mutex<TDigest>,
}

impl Default for LayerTiming {
    fn default() -> Self {
        Self { histogram: Histogram::default(), digest: Mutex::new(EMPTY_DIGEST) }
    }
}

/// Database time per layer, for tiles that reached `PostGIS`.
#[derive(Debug, Default)]
pub struct LayerTimings {
    layers: RwLock<BTreeMap<Arc<str>, Arc<LayerTiming>>>,
}

impl LayerTimings {
    pub fn observe(&self, layer: &str, elapsed: Duration) {
        let existing =
            self.layers.read().unwrap_or_else(PoisonError::into_inner).get(layer).cloned();
        let timing = existing.unwrap_or_else(|| {
            let mut layers = self.layers.write().unwrap_or_else(PoisonError::into_inner);
            layers.entry(layer.into()).or_default().clone()
        });
        timing.histogram.observe(elapsed);
        let ms = elapsed.as_secs_f64() * 1000.0;
        let mut digest = timing.digest.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(refusal) = digest.add(ms) {
            tracing::debug!(%refusal, layer, "tile timing not recorded");
        }
    }

    /// Count, mean, p50/p95/p99 and max; `None` before the layer's first query.
    pub fn summary(&self, layer: &str) -> Option<Summary> {
        let timing = self.layers.read().unwrap_or_else(PoisonError::into_inner).get(layer)?.clone();
        let digest = timing.digest.lock().unwrap_or_else(PoisonError::into_inner);
        if digest.is_empty() {
            return None;
        }
        let count = timing.histogram.count.load(Ordering::Relaxed);
        #[expect(clippy::cast_precision_loss, reason = "milliseconds as a float")]
        let mean_ms = timing.histogram.sum_micros.load(Ordering::Relaxed) as f64
            / count.max(1) as f64
            / 1000.0;
        Some(Summary {
            count,
            mean_ms,
            p50_ms: digest.quantile(0.5),
            p95_ms: digest.quantile(0.95),
            p99_ms: digest.quantile(0.99),
            max_ms: digest.maximum(),
        })
    }

    fn snapshot(&self) -> Vec<(Arc<str>, Arc<LayerTiming>)> {
        self.layers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

fn line(out: &mut String, series: &str, value: u64) {
    writeln!(out, "{series} {value}").expect("writing to a String cannot fail");
}

fn family(out: &mut String, name: &str, kind: &str, help: &str) {
    writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}")
        .expect("writing to a String cannot fail");
}

/// Label values are layer ids from the database: escape them for the text format.
fn label(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

fn admission(out: &mut String, status: &Status) {
    family(
        out,
        "planisphere_listener_connected",
        "gauge",
        "1 while the LISTEN connection for reloads and live events is up.",
    );
    line(out, "planisphere_listener_connected", u64::from(status.listener_connected));
    let a = &status.admission;
    family(
        out,
        "planisphere_tile_concurrency_limit",
        "gauge",
        "Adaptive (AIMD) limit on tile queries running at once.",
    );
    line(out, "planisphere_tile_concurrency_limit", u64::from(a.limit));
    family(out, "planisphere_tile_queries_in_flight", "gauge", "Tile queries running now.");
    line(out, "planisphere_tile_queries_in_flight", u64::from(a.in_flight));
}

pub fn render(status: &Status, timings: &LayerTimings) -> String {
    let mut out = String::new();
    let t = &status.tiles;
    family(&mut out, "planisphere_tiles_total", "counter", "Tile requests by outcome.");
    for (outcome, n) in [
        ("ok", t.ok),
        ("empty", t.empty),
        ("not_modified", t.not_modified),
        ("client_error", t.client_error),
        ("server_error", t.server_error),
        ("circuit_rejected", t.circuit_rejected),
        ("shed", t.shed),
    ] {
        line(&mut out, &format!("planisphere_tiles_total{{outcome=\"{outcome}\"}}"), n);
    }
    family(
        &mut out,
        "planisphere_rate_limited_total",
        "counter",
        "Requests refused by the rate limiter.",
    );
    line(&mut out, "planisphere_rate_limited_total", t.rate_limited);

    admission(&mut out, status);

    let c = &status.cache;
    family(
        &mut out,
        "planisphere_cache_requests_total",
        "counter",
        "Tile cache lookups by result.",
    );
    line(&mut out, "planisphere_cache_requests_total{result=\"hit\"}", c.hits);
    line(&mut out, "planisphere_cache_requests_total{result=\"miss\"}", c.misses);
    family(&mut out, "planisphere_cache_entries", "gauge", "Tiles held in the cache.");
    line(&mut out, "planisphere_cache_entries", c.entries);
    family(&mut out, "planisphere_cache_bytes", "gauge", "Bytes held in the cache.");
    line(&mut out, "planisphere_cache_bytes", c.bytes);

    family(
        &mut out,
        "planisphere_database_circuit_open",
        "gauge",
        "1 while the database circuit is open.",
    );
    line(&mut out, "planisphere_database_circuit_open", u64::from(status.circuit == "open"));
    let p = &status.pool;
    family(
        &mut out,
        "planisphere_pool_connections",
        "gauge",
        "Database pool connections by state.",
    );
    line(
        &mut out,
        "planisphere_pool_connections{state=\"in_use\"}",
        (p.size.saturating_sub(p.available)) as u64,
    );
    line(&mut out, "planisphere_pool_connections{state=\"idle\"}", p.available as u64);
    line(&mut out, "planisphere_pool_connections{state=\"max\"}", p.max_size as u64);
    family(
        &mut out,
        "planisphere_pool_waiting",
        "gauge",
        "Requests waiting for a database connection.",
    );
    line(&mut out, "planisphere_pool_waiting", p.waiting as u64);

    family(&mut out, "planisphere_event_streams", "gauge", "Open /events streams.");
    line(&mut out, "planisphere_event_streams", status.event_streams);
    family(
        &mut out,
        "planisphere_events_delivered_total",
        "counter",
        "Change events delivered to clients.",
    );
    line(&mut out, "planisphere_events_delivered_total", status.events_delivered);
    family(
        &mut out,
        "planisphere_catalog_reloads_total",
        "counter",
        "Reloads that changed the catalog.",
    );
    line(&mut out, "planisphere_catalog_reloads_total", status.reloads);
    family(&mut out, "planisphere_catalog_generation", "gauge", "Current catalog generation.");
    line(&mut out, "planisphere_catalog_generation", status.catalog_generation);
    family(&mut out, "planisphere_layers", "gauge", "Tile layers in the catalog.");
    line(&mut out, "planisphere_layers", status.layers.len() as u64);
    family(&mut out, "planisphere_uptime_seconds", "gauge", "Seconds since start.");
    line(&mut out, "planisphere_uptime_seconds", status.uptime_secs);

    family(
        &mut out,
        "planisphere_tile_db_seconds",
        "histogram",
        "Database time per tile query (cache misses), by layer.",
    );
    for (layer, timing) in timings.snapshot() {
        timing.histogram.write(
            &mut out,
            "planisphere_tile_db_seconds",
            &format!("layer=\"{}\"", label(&layer)),
        );
    }
    out
}

pub async fn handle(State(app): State<Arc<App>>) -> Response {
    app.cache.settle().await;
    let body = render(&status::snapshot(&app), &app.timings);
    let mime =
        ContentType::new("text/plain; version=0.0.4; charset=utf-8".parse().expect("static mime"));
    (Headers((mime,)), body).into_response()
}

#[cfg(test)]
mod tests;
