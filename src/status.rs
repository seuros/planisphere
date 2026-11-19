//! Live server state: counters the request path increments, and a `Status` snapshot that
//! the `/status` Datastar panel (and later the MCP tools) render.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::markup::escape;
use crate::server::App;

/// Request outcomes since start. Relaxed atomics: these are statistics, not synchronisation.
#[derive(Debug)]
pub struct Stats {
    started: Instant,
    pub tiles_ok: AtomicU64,
    pub tiles_empty: AtomicU64,
    pub tiles_not_modified: AtomicU64,
    pub tiles_client_error: AtomicU64,
    pub tiles_server_error: AtomicU64,
    pub circuit_rejected: AtomicU64,
    /// Tile queries refused by admission control (queue backed up).
    pub tiles_shed: AtomicU64,
    /// The `LISTEN` connection behind hot reload and live events is up.
    pub listener_connected: AtomicBool,
    pub rate_limited: AtomicU64,
    /// Reloads that changed the catalog.
    pub reloads: AtomicU64,
    /// Open `/events` streams (a gauge, not a counter).
    pub event_streams: AtomicU64,
    pub events_delivered: AtomicU64,
    /// Sum of database time for tiles that reached `PostGIS`, in microseconds.
    pub db_micros: AtomicU64,
    pub db_calls: AtomicU64,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            tiles_ok: AtomicU64::new(0),
            tiles_empty: AtomicU64::new(0),
            tiles_not_modified: AtomicU64::new(0),
            tiles_client_error: AtomicU64::new(0),
            tiles_server_error: AtomicU64::new(0),
            circuit_rejected: AtomicU64::new(0),
            tiles_shed: AtomicU64::new(0),
            listener_connected: AtomicBool::new(false),
            rate_limited: AtomicU64::new(0),
            reloads: AtomicU64::new(0),
            event_streams: AtomicU64::new(0),
            events_delivered: AtomicU64::new(0),
            db_micros: AtomicU64::new(0),
            db_calls: AtomicU64::new(0),
        }
    }
}

impl Stats {
    pub fn bump(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_db(&self, elapsed: Duration) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.db_micros.fetch_add(micros, Ordering::Relaxed);
        self.db_calls.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, schemars::JsonSchema)]
pub struct Status {
    pub version: &'static str,
    pub uptime_secs: u64,
    pub circuit: &'static str,
    pub pool: PoolStatus,
    pub tiles: TileCounts,
    /// Bumped by every reload that changed layers, extensions or the style.
    pub catalog_generation: u64,
    /// Seconds since the current catalog was loaded.
    pub catalog_age_secs: u64,
    pub reloads: u64,
    /// Hot reload and live events depend on this connection; tiles do not.
    pub listener_connected: bool,
    pub event_streams: u64,
    pub events_delivered: u64,
    pub cache: CacheStatus,
    /// Tile query concurrency: the AIMD limit, queries running, total shed.
    pub admission: crate::admission::AdmissionStatus,
    pub layers: Vec<LayerStatus>,
    pub extensions: Vec<crate::extensions::Extension>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct CacheStatus {
    pub enabled: bool,
    pub entries: u64,
    pub bytes: u64,
    pub hits: u64,
    pub misses: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct PoolStatus {
    pub max_size: usize,
    pub size: usize,
    pub available: usize,
    pub waiting: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, schemars::JsonSchema)]
pub struct TileCounts {
    pub ok: u64,
    pub empty: u64,
    pub not_modified: u64,
    pub client_error: u64,
    pub server_error: u64,
    pub circuit_rejected: u64,
    /// Refused by admission control: the tile queue stayed backed up.
    pub shed: u64,
    pub rate_limited: u64,
    pub avg_db_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, schemars::JsonSchema)]
pub struct LayerStatus {
    pub id: String,
    pub function: String,
    pub minzoom: u8,
    pub maxzoom: u8,
}

pub fn snapshot(app: &App) -> Status {
    let catalog = app.catalog.snapshot();
    let s = &app.stats;
    let load = |c: &AtomicU64| c.load(Ordering::Relaxed);
    let pool = app.pool.status();
    let calls = load(&s.db_calls);
    #[expect(clippy::cast_precision_loss, reason = "statistics; precision loss is irrelevant")]
    let avg_db_ms = (calls > 0).then(|| load(&s.db_micros) as f64 / calls as f64 / 1000.0);
    Status {
        version: env!("CARGO_PKG_VERSION"),
        uptime_secs: s.started.elapsed().as_secs(),
        circuit: app.breaker.state().name(),
        pool: PoolStatus {
            max_size: pool.max_size,
            size: pool.size,
            available: pool.available,
            waiting: pool.waiting,
        },
        tiles: TileCounts {
            ok: load(&s.tiles_ok),
            empty: load(&s.tiles_empty),
            not_modified: load(&s.tiles_not_modified),
            client_error: load(&s.tiles_client_error),
            server_error: load(&s.tiles_server_error),
            circuit_rejected: load(&s.circuit_rejected),
            shed: load(&s.tiles_shed),
            rate_limited: load(&s.rate_limited),
            avg_db_ms,
        },
        catalog_generation: catalog.generation,
        catalog_age_secs: catalog.loaded_at.elapsed().map_or(0, |d| d.as_secs()),
        reloads: load(&s.reloads),
        listener_connected: s.listener_connected.load(Ordering::Relaxed),
        event_streams: load(&s.event_streams),
        events_delivered: load(&s.events_delivered),
        admission: app.admission.status(),
        cache: {
            let (entries, bytes) = app.cache.entries();
            CacheStatus {
                enabled: app.cache.enabled(),
                entries,
                bytes,
                hits: load(&app.cache.stats.hits),
                misses: load(&app.cache.stats.misses),
            }
        },
        layers: catalog
            .layers
            .values()
            .map(|l| LayerStatus {
                id: l.id.clone(),
                function: format!("{}.{}", l.schema, l.function),
                minzoom: l.meta.minzoom,
                maxzoom: l.meta.maxzoom,
            })
            .collect(),
        extensions: catalog.extensions.clone(),
    }
}

/// The `#status` element patched into the page on every tick.
pub fn render(status: &Status) -> String {
    let circuit_class = match status.circuit {
        "closed" => "ok",
        "half_open" => "warn",
        _ => "bad",
    };
    let t = &status.tiles;
    let avg = t.avg_db_ms.map_or_else(|| "–".to_owned(), |ms| format!("{ms:.1} ms"));
    let mut layers = String::new();
    for l in &status.layers {
        write!(
            layers,
            "<tr><td>{}</td><td><code>{}</code></td><td>z{}–{}</td></tr>",
            escape(&l.id),
            escape(&l.function),
            l.minzoom,
            l.maxzoom
        )
        .expect("writing to a String cannot fail");
    }
    let mut extensions = String::new();
    for e in &status.extensions {
        let version = e.installed.as_deref().or(e.available.as_deref()).unwrap_or("–");
        let note = e
            .note
            .as_deref()
            .map(|n| format!("<br><small>{}</small>", escape(n)))
            .unwrap_or_default();
        write!(
            extensions,
            r#"<tr class="ext-{state}"><td>{name}</td><td>{state}</td><td>{version}</td><td>{purpose}{note}</td></tr>"#,
            state = e.state(),
            name = e.name,
            version = escape(version),
            purpose = escape(e.purpose),
        )
        .expect("writing to a String cannot fail");
    }
    let p = &status.pool;
    format!(
        r#"<div id="status">
  <section class="cards">
    <div class="card {circuit_class}"><h2>database circuit</h2><b>{circuit}</b></div>
    <div class="card"><h2>pool</h2><b>{in_use}/{max}</b><small>in use · {waiting} waiting</small></div>
    <div class="card"><h2>tiles served</h2><b>{ok}</b><small>{empty} empty · {nm} not modified</small></div>
    <div class="card"><h2>avg db time</h2><b>{avg}</b></div>
    <div class="card {err_class}"><h2>errors</h2><b>{errors}</b><small>{ce} client · {se} server</small></div>
    <div class="card"><h2>tile cache</h2><b>{hit_rate}</b><small>hit rate · {entries} tiles · {cache_mb} MB</small></div>
    <div class="card {listener_class}"><h2>live events</h2><b>{streams}</b><small>streams · {delivered} delivered · listener {listener}</small></div>
    <div class="card"><h2>tile queries</h2><b>{in_flight_q}/{limit_q}</b><small>running · adaptive limit</small></div>
    <div class="card {shed_class}"><h2>shed</h2><b>{shed}</b><small>{cr} circuit · {sq} queue · {rl} rate limit</small></div>
  </section>
  <table><thead><tr><th>layer</th><th>function</th><th>zoom</th></tr></thead><tbody>{layers}</tbody></table>
  <table><thead><tr><th>extension</th><th>state</th><th>version</th><th>use</th></tr></thead><tbody>{extensions}</tbody></table>
  <footer>planisphere {version} · up {uptime} · catalog v{generation}, loaded {age} ago</footer>
</div>"#,
        circuit = status.circuit,
        in_use = p.size.saturating_sub(p.available),
        max = p.max_size,
        waiting = p.waiting,
        ok = t.ok,
        empty = t.empty,
        nm = t.not_modified,
        errors = t.client_error + t.server_error,
        err_class = if t.server_error > 0 { "bad" } else { "" },
        ce = t.client_error,
        se = t.server_error,
        shed = t.circuit_rejected + t.shed + t.rate_limited,
        shed_class = if t.circuit_rejected + t.shed + t.rate_limited > 0 { "warn" } else { "" },
        cr = t.circuit_rejected,
        sq = t.shed,
        in_flight_q = status.admission.in_flight,
        limit_q = status.admission.limit,
        rl = t.rate_limited,
        version = status.version,
        uptime = format_uptime(status.uptime_secs),
        generation = status.catalog_generation,
        streams = status.event_streams,
        listener = if status.listener_connected { "up" } else { "down" },
        listener_class = if status.listener_connected { "" } else { "warn" },
        hit_rate = hit_rate(&status.cache),
        entries = status.cache.entries,
        cache_mb = format_mb(status.cache.bytes),
        delivered = status.events_delivered,
        age = format_uptime(status.catalog_age_secs),
    )
}

fn hit_rate(cache: &CacheStatus) -> String {
    let total = cache.hits + cache.misses;
    match (cache.enabled, total) {
        (false, _) => "off".to_owned(),
        (true, 0) => "–".to_owned(),
        #[expect(clippy::cast_precision_loss, reason = "a percentage")]
        (true, _) => format!("{:.0}%", cache.hits as f64 * 100.0 / total as f64),
    }
}

fn format_mb(bytes: u64) -> String {
    #[expect(clippy::cast_precision_loss, reason = "display only")]
    let mb = bytes as f64 / 1_048_576.0;
    format!("{mb:.1}")
}

fn format_uptime(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
    }
}

#[cfg(test)]
mod tests;
