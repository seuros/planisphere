//! Tile cache: bounded by bytes, keyed by everything that determines a tile's content,
//! invalidated by live change events and catalog reloads.
//!
//! Invalidation bumps version counters instead of deleting entries. A tile query that
//! was already running when a change committed finishes under the old version, so its
//! (possibly stale) result can never be served again; LRU evicts it. Concurrent misses
//! for one key share a single database query.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use moka::future::Cache;
use rama::bytes::Bytes;

use crate::auth::Claims;
use crate::config::TilesConfig;
use crate::server::AppError;

/// Everything a tile's bytes depend on, plus the versions current at lookup time.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    layer: Arc<str>,
    z: u8,
    x: u32,
    y: u32,
    query: String,
    /// Verified claims minus time fields: RLS may read any claim, not just `tenant`.
    scope: Option<Arc<str>>,
    versions: (u64, u64, u64),
}

/// Which entries a version counter covers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Scope {
    /// Every entry of a layer.
    Layer(Arc<str>),
    /// Entries of a layer for one tenant; `None` = requests without a tenant.
    Tenant(Arc<str>, Option<Arc<str>>),
}

#[derive(Debug, Default)]
pub struct CacheStats {
    pub hits: AtomicU64,
    pub misses: AtomicU64,
}

pub struct TileCache {
    tiles: Option<Cache<Key, Bytes>>,
    global: AtomicU64,
    versions: RwLock<HashMap<Scope, u64>>,
    pub stats: CacheStats,
}

impl std::fmt::Debug for TileCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TileCache").field("enabled", &self.tiles.is_some()).finish_non_exhaustive()
    }
}

impl TileCache {
    pub fn new(config: &TilesConfig) -> Self {
        let tiles = (config.cache_max_mb > 0).then(|| {
            Cache::builder()
                .max_capacity(config.cache_max_mb.saturating_mul(1024 * 1024))
                // Key overhead (~100 bytes) matters for the many tiny or empty tiles.
                .weigher(|_key: &Key, tile: &Bytes| {
                    u32::try_from(tile.len() + 100).unwrap_or(u32::MAX)
                })
                .time_to_live(Duration::from_secs(config.cache_ttl_secs))
                .build()
        });
        Self {
            tiles,
            global: AtomicU64::new(0),
            versions: RwLock::default(),
            stats: CacheStats::default(),
        }
    }

    pub const fn enabled(&self) -> bool {
        self.tiles.is_some()
    }

    fn version(&self, scope: &Scope) -> u64 {
        self.versions
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(scope)
            .copied()
            .unwrap_or(0)
    }

    fn bump(&self, scope: Scope) {
        *self.versions.write().unwrap_or_else(PoisonError::into_inner).entry(scope).or_insert(0) +=
            1;
    }

    fn key(
        &self,
        layer: &str,
        (z, x, y): (u8, u32, u32),
        query: &BTreeMap<String, String>,
        claims: Option<&Claims>,
    ) -> Key {
        let layer: Arc<str> = layer.into();
        let tenant = claims.and_then(|c| c.tenant.as_deref()).map(Arc::from);
        let versions = (
            self.global.load(Ordering::Acquire),
            self.version(&Scope::Layer(layer.clone())),
            self.version(&Scope::Tenant(layer.clone(), tenant)),
        );
        Key {
            layer,
            z,
            x,
            y,
            query: serde_json::to_string(query).expect("string map serializes"),
            scope: claims.map(|c| c.scope.clone()),
            versions,
        }
    }

    /// Cached tile, or `fetch` it (once, however many requests miss together).
    pub async fn get_or_fetch<F>(
        &self,
        layer: &str,
        zxy: (u8, u32, u32),
        query: &BTreeMap<String, String>,
        claims: Option<&Claims>,
        fetch: F,
    ) -> Result<Bytes, AppError>
    where
        F: Future<Output = Result<Bytes, AppError>>,
    {
        let Some(tiles) = &self.tiles else { return fetch.await };
        let key = self.key(layer, zxy, query, claims);
        let fetched = AtomicBool::new(false);
        let result = tiles
            .try_get_with(key, async {
                fetched.store(true, Ordering::Relaxed);
                fetch.await
            })
            .await
            .map_err(|shared| Arc::try_unwrap(shared).unwrap_or_else(|shared| shared.duplicate()));
        let counter =
            if fetched.load(Ordering::Relaxed) { &self.stats.misses } else { &self.stats.hits };
        counter.fetch_add(1, Ordering::Relaxed);
        result
    }

    /// A data change: `tenant = None` affects every tenant's tiles of the layer; otherwise
    /// that tenant's, plus requests without a tenant (public layers show everyone's rows).
    pub fn invalidate(&self, layer: &str, tenant: Option<&str>) {
        let layer: Arc<str> = layer.into();
        match tenant {
            None => self.bump(Scope::Layer(layer)),
            Some(tenant) => {
                self.bump(Scope::Tenant(layer.clone(), Some(tenant.into())));
                self.bump(Scope::Tenant(layer, None));
            }
        }
    }

    /// Function DDL can change any tile without changing layer metadata.
    pub fn invalidate_all(&self) {
        self.global.fetch_add(1, Ordering::AcqRel);
        if let Some(tiles) = &self.tiles {
            tiles.invalidate_all();
        }
    }

    /// moka updates its counters lazily; settle them before reporting.
    pub async fn settle(&self) {
        if let Some(tiles) = &self.tiles {
            tiles.run_pending_tasks().await;
        }
    }

    pub fn entries(&self) -> (u64, u64) {
        self.tiles.as_ref().map_or((0, 0), |t| (t.entry_count(), t.weighted_size()))
    }
}

#[cfg(test)]
mod tests;
