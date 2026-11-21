use super::App;
use crate::catalog::{Catalog, Live, Source};
use crate::config::{BreakerConfig, DatabaseConfig};
use crate::layers::Layer;

/// A catalog as `catalog::load` builds it without a style file: one automatic style per layer.
pub fn catalog(layers: Vec<Layer>) -> Catalog {
    let layers: std::collections::BTreeMap<_, _> =
        layers.into_iter().map(|l| (l.id.clone(), l)).collect();
    Catalog {
        generation: 1,
        style: std::sync::Arc::new(crate::style::Style::default_for(&layers)),
        layers,
        ..Catalog::empty()
    }
}

/// `App` with a lazy pool: nothing connects until a connection is requested.
pub fn app(layers: Vec<Layer>) -> App {
    app_with(catalog(layers))
}

pub fn app_with(catalog: Catalog) -> App {
    let database = DatabaseConfig {
        url: "postgres://planisphere@127.0.0.1:1/unused".to_owned(),
        pool_size: 1,
        statement_timeout_ms: 0,
        connect_attempts: 1,
        breaker: BreakerConfig::default(),
        iam_auth: false,
        region: None,
    };
    App {
        pool: crate::db::lazy_pool(&database, false).expect("lazy pool builds offline"),
        catalog: Live::new(
            catalog,
            Source {
                schemas: Vec::new(),
                style_path: None,
                auth: crate::config::AuthConfig::default(),
                remotes: std::sync::Arc::default(),
                function_schemas: Vec::new(),
            },
        ),
        breaker: crate::db::breaker(&database).expect("valid breaker config"),
        stats: std::sync::Arc::default(),
        events: crate::events::Hub::default(),
        cache: crate::cache::TileCache::new(&crate::config::TilesConfig::default()),
        timings: crate::metrics::LayerTimings::default(),
        slow_tile: std::time::Duration::from_secs(1),
        shutdown: tokio::sync::watch::Sender::new(false),
        retry_after_secs: 1,
        public_url: None,
        cache_max_age_secs: 0,
        wms: crate::config::WmsConfig::default(),
        font: crate::render::text::LabelFont::bundled(),
        glyph_cache: crate::fonts::GlyphCache::default(),
        hot: crate::hot::HotTiles::default(),
        #[cfg(feature = "chaos")]
        chaos: crate::chaos::Chaos::default(),
        admission: crate::admission::Admission::new(
            4,
            16,
            std::time::Duration::from_millis(50),
            std::time::Duration::from_millis(500),
            std::time::Duration::from_secs(2),
        )
        .expect("valid admission"),
    }
}
