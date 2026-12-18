//! The most requested tiles since start, by Space-Saving heavy hitters
//! (probabilistic-machines): 64 counters however many distinct tiles there are. Every
//! tile seen more than 1/64 of the time is listed, with its count's possible overestimate.
//!
//! Recording is on the hottest path, so a contended lock skips the sample rather than
//! queueing behind it; Space-Saving's guarantees hold over what is sampled.

use rama::telemetry::tracing;
use std::sync::{Mutex, PoisonError, RwLock};

use probabilistic_machines::HeavyHitters;
use serde::Serialize;

const SLOTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TileKey {
    layer: u32,
    z: u8,
    x: u32,
    y: u32,
}

#[derive(Debug, Default)]
pub struct HotTiles {
    /// Layer ids by index, so recording a request never allocates a key.
    layers: RwLock<Vec<String>>,
    /// Boxed: 64 inline slots would make every `App` move a few kilobytes.
    hitters: Mutex<Box<HeavyHitters<TileKey, SLOTS>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct HotTile {
    pub layer: String,
    pub z: u8,
    pub x: u32,
    pub y: u32,
    /// Requests counted; the true count is within `count - overestimate ..= count`.
    pub count: u64,
    pub overestimate: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct HotTilesReport {
    /// Tile requests sampled since start.
    pub sampled: u64,
    pub tiles: Vec<HotTile>,
}

impl HotTiles {
    fn intern(&self, layer: &str) -> u32 {
        let index = |layers: &[String]| layers.iter().position(|l| l == layer);
        let known = index(&self.layers.read().unwrap_or_else(PoisonError::into_inner));
        let i = known.unwrap_or_else(|| {
            let mut layers = self.layers.write().unwrap_or_else(PoisonError::into_inner);
            index(&layers).unwrap_or_else(|| {
                layers.push(layer.to_owned());
                layers.len() - 1
            })
        });
        u32::try_from(i).unwrap_or(u32::MAX)
    }

    pub fn record(&self, layer: &str, (z, x, y): (u8, u32, u32)) {
        let key = TileKey { layer: self.intern(layer), z, x, y };
        if let Ok(mut hitters) = self.hitters.try_lock()
            && let Err(refusal) = hitters.add(key)
        {
            tracing::debug!(%refusal, "hot tile not counted");
        }
    }

    /// The `limit` most requested tiles, most first.
    pub fn report(&self, limit: usize) -> HotTilesReport {
        let (sampled, ranked) = {
            let hitters = self.hitters.lock().unwrap_or_else(PoisonError::into_inner);
            (hitters.observed(), hitters.ranked())
        };
        let layers = self.layers.read().unwrap_or_else(PoisonError::into_inner);
        let tiles = ranked
            .into_iter()
            .take(limit)
            .map(|h| HotTile {
                layer: layers.get(h.key().layer as usize).cloned().unwrap_or_default(),
                z: h.key().z,
                x: h.key().x,
                y: h.key().y,
                count: h.count(),
                overestimate: h.overestimate(),
            })
            .collect();
        HotTilesReport { sampled, tiles }
    }
}

#[cfg(test)]
mod tests;
