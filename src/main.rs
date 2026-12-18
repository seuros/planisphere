mod admission;
mod auth;
mod aws;
mod cache;
mod catalog;
#[cfg(feature = "chaos")]
mod chaos;
mod cli;
mod config;
mod db;
mod errors;
mod events;
mod extensions;
mod fetch;
mod fonts;
mod functions;
mod geocoder;
mod hot;
mod layers;
mod markup;
mod mcp;
mod metrics;
mod ogc;
mod ratelimit;
mod reload;
mod render;
mod server;
mod stats;
mod status;
mod style;
mod wms;
mod worker;

use rama::telemetry::tracing;
use std::sync::Arc;

use anyhow::Context;

use crate::cli::{Cli, Command, GeocoderCommand};
use crate::config::Config;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing::subscriber::fmt()
        .with_env_filter(
            tracing::subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    run(Cli::parse()).await
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let serve = match &cli.command {
        Command::Token(token) => {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
            println!("{}", token.mint(now)?);
            return Ok(());
        }
        Command::Check => false,
        Command::Serve => true,
        Command::Geocoder(geocoder) => match geocoder.command {
            GeocoderCommand::Sync => return geocoder_sync(&cli.config).await,
        },
        Command::Worker => {
            let config = Config::load(&cli.config)
                .with_context(|| format!("loading config {}", cli.config.display()))?;
            return worker::run(&config).await;
        }
    };
    let config = Config::load(&cli.config)
        .with_context(|| format!("loading config {}", cli.config.display()))?;
    let iam = db::iam(&config.database)?;
    let pool = db::pool(&config.database, iam.clone()).await?;
    let postgis = if serve {
        db::probe_with_retry(&pool, config.database.connect_attempts).await?
    } else {
        db::probe(&pool).await?
    };
    let source = catalog::Source {
        schemas: config.tiles.schemas.clone(),
        style_path: config.wms.style.clone(),
        auth: config.auth.clone(),
        remotes: Arc::new(auth::Remotes::start(&config.auth).await?),
        function_schemas: config.functions.schemas.clone(),
    };
    let catalog = catalog::load(&pool, &source, 1).await?;
    let privileges = db::privileges(&pool).await?;
    let warnings = auth::audit::audit(
        catalog.verifier.enabled(),
        &privileges,
        &catalog.layers,
        config.auth.allow_privileged_role,
    )?;
    for warning in &warnings {
        tracing::warn!("{warning}");
    }

    let font = match &config.wms.font {
        Some(path) => render::text::LabelFont::load(path)?,
        None => render::text::LabelFont::bundled(),
    };
    if !serve {
        print_check(&postgis, &catalog, &privileges, &warnings);
        return Ok(());
    }

    let installed: Vec<&str> =
        catalog.extensions.iter().filter(|e| e.installed.is_some()).map(|e| e.name).collect();
    tracing::info!(
        listen = %config.listen, %postgis, layers = catalog.layers.len(), ?installed,
        "planisphere starting"
    );
    let stats = std::sync::Arc::new(status::Stats::default());
    let admission = admission(&config)?;
    let app = server::App {
        pool,
        catalog: catalog::Live::new(catalog, source),
        stats: stats.clone(),
        events: events::Hub::default(),
        cache: cache::TileCache::new(&config.tiles),
        timings: metrics::LayerTimings::default(),
        slow_tile: std::time::Duration::from_millis(config.tiles.slow_ms),
        shutdown: tokio::sync::watch::Sender::new(false),
        breaker: db::breaker(&config.database)?,
        retry_after_secs: u64::from(config.database.breaker.open_secs),
        public_url: config.public_url,
        cache_max_age_secs: config.tiles.cache_max_age_secs,
        wms: config.wms.clone(),
        font,
        glyph_cache: crate::fonts::GlyphCache::default(),
        admission,
        hot: hot::HotTiles::default(),
        #[cfg(feature = "chaos")]
        chaos: chaos::Chaos::default(),
    };
    #[cfg(feature = "chaos")]
    tracing::warn!("chaos build: MCP chaos_arm injects faults into tile queries");
    let rate_limit = ratelimit::RateLimitLayer::from_config(&config.rate_limit, stats);
    if rate_limit.is_none() {
        tracing::warn!("rate limiting disabled");
    }
    let mcp = config.mcp.enabled.then_some(&config.mcp);
    let listener = db::listener(&config.database, iam).await?;
    server::serve(app, config.listen, rate_limit, mcp, listener).await
}

/// `planisphere geocoder sync`: a one-shot run, by hand or from an external scheduler.
async fn geocoder_sync(path: &std::path::Path) -> anyhow::Result<()> {
    let config =
        Config::load(path).with_context(|| format!("loading config {}", path.display()))?;
    let geocoder =
        config.geocoder.as_ref().context("no [geocoder] section in the config: nothing to sync")?;
    let iam = db::iam(&config.database)?;
    let pool = db::pool(&config.database, iam).await?;
    db::probe(&pool).await?;
    let reserve = config.worker.download_reserve();
    let loaded = geocoder::sync(geocoder, &config.functions, &pool, reserve).await?;
    let rows: u64 = loaded.iter().map(|l| l.rows).sum();
    tracing::info!(countries = loaded.len(), rows, "geocoder sync done");
    Ok(())
}

fn print_check(
    postgis: &str,
    catalog: &catalog::Catalog,
    privileges: &db::Privileges,
    warnings: &[String],
) {
    println!("config ok, PostGIS {postgis}, {} tile layer(s)", catalog.layers.len());
    for layer in catalog.layers.values() {
        let public = if layer.meta.public { " (public)" } else { "" };
        println!("  {} -> {}.{}{public}", layer.id, layer.schema, layer.function);
    }
    if catalog.verifier.enabled() {
        println!("auth: on ({:?}), database role {:?}", catalog.verifier, privileges.role);
    } else {
        println!("auth: OFF (no issuers configured): every layer is public");
    }
    for warning in warnings {
        println!("  warning: {warning}");
    }
    println!("extensions:");
    for ext in &catalog.extensions {
        let version = ext.installed.as_deref().or(ext.available.as_deref()).unwrap_or("-");
        println!("  {:<18} {:<9} {:<9} {}", ext.name, ext.state(), version, ext.purpose);
        if let Some(note) = &ext.note {
            println!("  {:<18} note: {note}", "");
        }
    }
}

/// Start at one tile query per pooled connection; AIMD moves it up to the bulkhead.
fn admission(config: &Config) -> Result<admission::Admission, config::ConfigError> {
    let ms = std::time::Duration::from_millis;
    let ceiling = u32::try_from(db::max_concurrency(&config.database)).unwrap_or(u32::MAX);
    let initial = u32::try_from(config.database.pool_size).unwrap_or(u32::MAX);
    admission::Admission::new(
        initial,
        ceiling,
        ms(config.tiles.queue_target_ms),
        ms(config.tiles.queue_interval_ms),
        ms(config.tiles.queue_max_wait_ms),
    )
    .ok_or(config::ConfigError::Invalid("tiles.queue_target_ms and queue_interval_ms must be > 0"))
}
