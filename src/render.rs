//! `GetMap` rendering from the same tile functions that serve MVT.
//!
//! For a requested bbox: pick the tile zoom a `MapLibre` client would load for that view
//! (512 px tiles, `floor(zoom)`, clamped to the layer's zoom range), fetch the covering tiles
//! through the circuit breaker, decode them, and draw with tiny-skia on the blocking pool.
//! Rendering from tiles keeps one layer contract: `fn(z, x, y [, query]) RETURNS bytea`.

pub mod draw;
pub mod encode;
pub mod glyphs;
pub mod labels;
pub mod legend;
pub mod query;
pub mod text;

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::sync::Arc;

use rama::bytes::Bytes;
use rama::futures::future::try_join_all;

use crate::auth::Claims;
use crate::catalog::Catalog;
use crate::layers::Layer;
use crate::server::{App, AppError};
use crate::style::Color;

/// Half the Web Mercator world width in metres.
pub const HALF_WORLD: f64 = 20_037_508.342_789_244;
const WORLD: f64 = 2.0 * HALF_WORLD;
const MAX_LAT: f64 = 85.051_128_779_806_59;
const EARTH_RADIUS: f64 = 6_378_137.0;
/// `MapLibre` vector sources use 512 px tiles; zoom semantics follow them.
const TILE_PX: f64 = 512.0;

/// Output CRS. Data is always fetched as Web Mercator tiles and projected per vertex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Crs {
    WebMercator,
    /// Longitude, latitude in degrees (`CRS:84`; `EPSG:4326` once axes are normalised).
    LonLat,
}

impl Crs {
    /// Web Mercator metres to output CRS units.
    pub fn mercator_to_crs(self, x: f64, y: f64) -> (f64, f64) {
        match self {
            Self::WebMercator => (x, y),
            Self::LonLat => {
                ((x / EARTH_RADIUS).to_degrees(), (y / EARTH_RADIUS).sinh().atan().to_degrees())
            }
        }
    }

    /// Output CRS units to Web Mercator metres (latitude clamped to the Mercator limit).
    pub fn crs_to_mercator(self, x: f64, y: f64) -> (f64, f64) {
        match self {
            Self::WebMercator => (x, y),
            Self::LonLat => {
                let lat = y.clamp(-MAX_LAT, MAX_LAT).to_radians();
                (x.to_radians() * EARTH_RADIUS, (PI / 4.0 + lat / 2.0).tan().ln() * EARTH_RADIUS)
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct MapRequest {
    pub crs: Crs,
    /// `[minx, miny, maxx, maxy]` in `crs` units, x = easting/longitude.
    pub bbox: [f64; 4],
    pub width: u32,
    pub height: u32,
    /// Planisphere layer ids, bottom to top.
    pub layers: Vec<String>,
    pub transparent: bool,
    pub background: Option<Color>,
    pub format: ImageFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    /// Palette PNG: a quarter of the size for flat-styled maps.
    Png8,
    /// Opaque; `TRANSPARENT` is ignored.
    Jpeg,
}

impl ImageFormat {
    /// Advertised in capabilities, in order of preference.
    pub const ALL: [Self; 3] = [Self::Png, Self::Png8, Self::Jpeg];

    pub const fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Png8 => "image/png; mode=8bit",
            Self::Jpeg => "image/jpeg",
        }
    }

    /// Response `Content-Type`: a palette PNG is still `image/png`.
    pub const fn content_type(self) -> &'static str {
        match self {
            Self::Png | Self::Png8 => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }

    /// `FORMAT` values, including the `GeoServer` and `MapServer` spellings of PNG8.
    pub fn parse(value: &str) -> Option<Self> {
        let value: String =
            value.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
        match value.as_str() {
            "image/png" | "png" => Some(Self::Png),
            "image/png;mode=8bit" | "image/png8" | "png8" => Some(Self::Png8),
            "image/jpeg" | "image/jpg" | "jpeg" | "jpg" => Some(Self::Jpeg),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TileId {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

/// What to fetch for one request.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Continuous `MapLibre` zoom of the output, for style `zoom` and layer min/maxzoom.
    pub style_zoom: f64,
    /// Tiles per requested layer, in request order. Layers outside their zoom range are absent.
    pub tiles: Vec<(String, Vec<TileId>)>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PlanError {
    #[error("bbox must have minx < maxx and miny < maxy")]
    EmptyBbox,
    #[error("request needs {needed} tiles; the limit is {limit} (smaller bbox or image)")]
    TooManyTiles { needed: usize, limit: usize },
}

pub fn plan(
    request: &MapRequest,
    layers: &BTreeMap<String, Layer>,
    max_tiles: usize,
) -> Result<Plan, PlanError> {
    let [x0, y0, x1, y1] = request.bbox;
    (x0 < x1 && y0 < y1).ok_or(PlanError::EmptyBbox)?;
    let (mx0, my0) = request.crs.crs_to_mercator(x0, y0);
    let (mx1, my1) = request.crs.crs_to_mercator(x1, y1);
    if !(mx0 < mx1 && my0 < my1) {
        // Valid bbox entirely beyond the Mercator latitude limit: nothing to draw.
        return Ok(Plan { style_zoom: 0.0, tiles: Vec::new() });
    }
    let style_zoom = style_zoom(mx1 - mx0, request.width);

    let mut tiles = Vec::new();
    let mut needed = 0;
    for id in &request.layers {
        let Some(layer) = layers.get(id) else { continue };
        let Some(z) = fetch_zoom(style_zoom, layer.meta.minzoom, layer.meta.maxzoom) else {
            continue;
        };
        let covering = covering_tiles([mx0, my0, mx1, my1], z);
        needed += covering.len();
        tiles.push((id.clone(), covering));
    }
    (needed <= max_tiles).ok_or(PlanError::TooManyTiles { needed, limit: max_tiles })?;
    Ok(Plan { style_zoom, tiles })
}

/// Continuous `MapLibre` zoom of an image `width` px wide spanning `span` Mercator metres.
fn style_zoom(span: f64, width: u32) -> f64 {
    (WORLD / (TILE_PX * span / f64::from(width))).log2()
}

/// `floor(zoom)` like a `MapLibre` client, overzooming past `maxzoom`; `None` below `minzoom`.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0..=24")]
fn fetch_zoom(style_zoom: f64, minzoom: u8, maxzoom: u8) -> Option<u8> {
    let z = style_zoom.floor().clamp(0.0, f64::from(crate::layers::MAX_ZOOM)) as u8;
    (z >= minzoom).then_some(z.min(maxzoom))
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0..2^z")]
fn covering_tiles([mx0, my0, mx1, my1]: [f64; 4], z: u8) -> Vec<TileId> {
    let n = f64::from(1u32 << z);
    let span = WORLD / n;
    let col = |x: f64| ((x + HALF_WORLD) / span).floor().clamp(0.0, n - 1.0) as u32;
    let row = |y: f64| ((HALF_WORLD - y) / span).floor().clamp(0.0, n - 1.0) as u32;
    // Max edges are exclusive so a bbox ending on a tile edge does not pull in the next tile.
    let edge = span * 1e-9;
    let (c0, c1) = (col(mx0), col(mx1 - edge));
    let (r0, r1) = (row(my1), row(my0 + edge));
    (r0..=r1).flat_map(|y| (c0..=c1).map(move |x| TileId { z, x, y })).collect()
}

/// Fetch every planned tile through the breaker, then draw on the blocking pool.
pub async fn render(
    app: &App,
    catalog: Arc<Catalog>,
    request: MapRequest,
    max_tiles: usize,
    claims: Option<&Claims>,
) -> Result<Vec<u8>, AppError> {
    let plan = plan(&request, &catalog.layers, max_tiles).map_err(AppError::Render)?;
    let no_query = BTreeMap::new();
    let jobs = plan.tiles.iter().flat_map(|(id, tiles)| tiles.iter().map(move |t| (id, *t)));
    let fetched = try_join_all(jobs.map(|(id, tile)| {
        let layer = &catalog.layers[id];
        let no_query = &no_query;
        async move {
            let bytes: Bytes = app.tile(layer, (tile.z, tile.x, tile.y), no_query, claims).await?;
            Ok::<_, AppError>(draw::SourceTile { source: id.clone(), tile, bytes })
        }
    }))
    .await?;

    let style = catalog.style.clone();
    let font = app.font.clone();
    tokio::task::spawn_blocking(move || {
        draw::draw(&style, &request, plan.style_zoom, &fetched, &font)
    })
    .await
    .map_err(|e| AppError::Internal(format!("render task failed: {e}")))?
    .map_err(|e| AppError::Internal(e.to_string()))
}

#[cfg(test)]
mod tests;
