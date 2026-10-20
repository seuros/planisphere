//! `GetFeatureInfo` from the same tiles `GetMap` draws: for each queried layer, fetch the
//! one tile under the pixel at the zoom `GetMap` would use (a cache hit after a `GetMap`),
//! and report the features drawn there, topmost first.
//!
//! Hit-testing happens in output pixels through the same projection as drawing, using the
//! style: polygons must contain the pixel, lines and circles are hit within their drawn
//! width plus a small tolerance, and features a style filter hides are never reported.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use geo_types::{Coord, Geometry, LineString, Polygon};
use mvt_reader::feature::{Feature, Value as MvtValue};
use serde_json::{Map, Value as Json, json};

use super::draw::{self, DecodedTile, SourceTile, View, base_type};
use super::{Crs, HALF_WORLD, MapRequest, TileId, fetch_zoom, style_zoom};
use crate::auth::Claims;
use crate::catalog::Catalog;
use crate::server::{App, AppError};
use crate::style::{Context, Paint, StyleLayer, Value};

/// Pixels of slack around lines and points: a click rarely lands exactly on a 1 px line.
const TOLERANCE_PX: f32 = 3.0;

#[derive(Debug, Clone)]
pub struct QueryRequest {
    pub map: MapRequest,
    /// Subset of `map.layers`, in the order given.
    pub layers: Vec<String>,
    /// Pixel column and row from the top-left corner.
    pub i: u32,
    pub j: u32,
    /// Most features reported per layer.
    pub feature_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub layer: String,
    /// MVT layer name inside the layer's tiles.
    pub source_layer: String,
    pub id: Option<u64>,
    pub properties: Map<String, Json>,
    /// `GeoJSON` geometry in longitude/latitude, at the tile's resolution.
    pub geometry: Json,
}

pub async fn query(
    app: &App,
    catalog: Arc<Catalog>,
    request: &QueryRequest,
    claims: Option<&Claims>,
) -> Result<Vec<Hit>, AppError> {
    let Some((style_zoom, mx, my)) = locate(&request.map, request.i, request.j) else {
        return Ok(Vec::new());
    };
    let no_query = BTreeMap::new();
    let mut hits = Vec::new();
    for id in &request.layers {
        let layer = &catalog.layers[id];
        let Some(z) = fetch_zoom(style_zoom, layer.meta.minzoom, layer.meta.maxzoom) else {
            continue;
        };
        let tile = tile_at(mx, my, z);
        let bytes = app.tile(layer, (tile.z, tile.x, tile.y), &no_query, claims).await?;
        let decoded = draw::decode(&[SourceTile { source: id.clone(), tile, bytes }])
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let styles: Vec<_> = catalog.style.layers.iter().filter(|l| &l.source == id).collect();
        for tile in &decoded {
            hits.extend(hit_test(&request.map, style_zoom, &styles, tile, request));
        }
    }
    Ok(hits)
}

/// Style zoom and the Web Mercator position of the centre of pixel (`i`, `j`).
fn locate(map: &MapRequest, i: u32, j: u32) -> Option<(f64, f64, f64)> {
    let [x0, y0, x1, y1] = map.bbox;
    let (mx0, my0) = map.crs.crs_to_mercator(x0, y0);
    let (mx1, my1) = map.crs.crs_to_mercator(x1, y1);
    (mx0 < mx1 && my0 < my1).then_some(())?;
    let x = f64::mul_add((f64::from(i) + 0.5) / f64::from(map.width), x1 - x0, x0);
    let y = f64::mul_add((f64::from(j) + 0.5) / f64::from(map.height), -(y1 - y0), y1);
    let (mx, my) = map.crs.crs_to_mercator(x, y);
    Some((style_zoom(mx1 - mx0, map.width), mx, my))
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0..2^z")]
fn tile_at(mx: f64, my: f64, z: u8) -> TileId {
    let n = f64::from(1u32 << z);
    let span = 2.0 * HALF_WORLD / n;
    let clamp = |v: f64| v.floor().clamp(0.0, n - 1.0) as u32;
    TileId { z, x: clamp((mx + HALF_WORLD) / span), y: clamp((HALF_WORLD - my) / span) }
}

/// Features of one decoded tile under the query pixel, topmost first, at most
/// `feature_count`.
pub fn hit_test(
    map: &MapRequest,
    zoom: f64,
    styles: &[&StyleLayer],
    tile: &DecodedTile,
    request: &QueryRequest,
) -> Vec<Hit> {
    let view = View::new(map);
    #[expect(clippy::cast_precision_loss, reason = "pixel indices are small")]
    let point = (request.i as f32 + 0.5, request.j as f32 + 0.5);
    let visible: Vec<_> =
        styles.iter().filter(|l| (l.minzoom..l.maxzoom).contains(&zoom)).collect();
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    // Later style layers and later features draw on top.
    for style in visible.iter().rev() {
        let Some((extent, features)) = tile.layers.get(&style.source_layer) else { continue };
        let to_px = |c: Coord<f32>| view.pixel(tile.tile, *extent, c);
        for (index, feature) in features.iter().enumerate().rev() {
            if hits.len() >= request.feature_count {
                return hits;
            }
            if seen.contains(&(&style.source_layer, index))
                || !drawn(style, feature, zoom)
                || !hits_point(style, feature, zoom, point, &to_px)
            {
                continue;
            }
            seen.insert((&style.source_layer, index));
            hits.push(Hit {
                layer: tile.source.clone(),
                source_layer: style.source_layer.clone(),
                id: feature.id,
                properties: properties(feature),
                geometry: geojson(&feature.geometry, tile.tile, *extent),
            });
        }
    }
    hits
}

const fn context(feature: &Feature, zoom: f64) -> Context<'_> {
    Context {
        properties: feature.properties.as_ref(),
        geometry_type: base_type(&feature.geometry),
        zoom,
    }
}

fn drawn(style: &StyleLayer, feature: &Feature, zoom: f64) -> bool {
    style.filter.as_ref().is_none_or(|f| f.eval(&context(feature, zoom)) == Value::Bool(true))
}

#[expect(clippy::cast_possible_truncation, reason = "style numbers are small")]
fn hits_point(
    style: &StyleLayer,
    feature: &Feature,
    zoom: f64,
    (x, y): (f32, f32),
    to_px: &impl Fn(Coord<f32>) -> (f32, f32),
) -> bool {
    let ctx = context(feature, zoom);
    let num =
        |e: &crate::style::Expr, default: f64| e.eval(&ctx).as_num().unwrap_or(default) as f32;
    let geometry = &feature.geometry;
    match &style.paint {
        // Labels are not features; the layer drawing the geometry answers for it.
        Paint::Symbol(_) => false,
        Paint::Fill { .. } => polygons(geometry).iter().any(|p| contains(p, (x, y), to_px)),
        Paint::Line { width, .. } => {
            let reach = num(width, 1.0) / 2.0 + TOLERANCE_PX;
            lines(geometry).iter().any(|l| near_line(l, (x, y), reach, to_px))
        }
        Paint::Circle { radius, stroke_width, .. } => {
            let reach = num(radius, 5.0) + num(stroke_width, 0.0) + TOLERANCE_PX;
            points(geometry).into_iter().any(|c| {
                let (px, py) = to_px(c);
                (px - x).hypot(py - y) <= reach
            })
        }
    }
}

fn polygons(geometry: &Geometry<f32>) -> Vec<&Polygon<f32>> {
    match geometry {
        Geometry::Polygon(p) => vec![p],
        Geometry::MultiPolygon(mp) => mp.iter().collect(),
        _ => Vec::new(),
    }
}

fn lines(geometry: &Geometry<f32>) -> Vec<&LineString<f32>> {
    match geometry {
        Geometry::LineString(l) => vec![l],
        Geometry::MultiLineString(ml) => ml.iter().collect(),
        _ => Vec::new(),
    }
}

fn points(geometry: &Geometry<f32>) -> Vec<Coord<f32>> {
    match geometry {
        Geometry::Point(p) => vec![p.0],
        Geometry::MultiPoint(mp) => mp.iter().map(|p| p.0).collect(),
        _ => Vec::new(),
    }
}

/// Even-odd over all rings, matching how fills are drawn.
fn contains(
    polygon: &Polygon<f32>,
    (x, y): (f32, f32),
    to_px: &impl Fn(Coord<f32>) -> (f32, f32),
) -> bool {
    let mut inside = false;
    for ring in std::iter::once(polygon.exterior()).chain(polygon.interiors()) {
        let px: Vec<_> = ring.coords().map(|c| to_px(*c)).collect();
        for (a, b) in px.iter().zip(px.iter().cycle().skip(1)) {
            if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
                inside = !inside;
            }
        }
    }
    inside
}

fn near_line(
    line: &LineString<f32>,
    (x, y): (f32, f32),
    reach: f32,
    to_px: &impl Fn(Coord<f32>) -> (f32, f32),
) -> bool {
    let px: Vec<_> = line.coords().map(|c| to_px(*c)).collect();
    px.windows(2).any(|w| segment_distance(w[0], w[1], (x, y)) <= reach)
        || (px.len() == 1 && segment_distance(px[0], px[0], (x, y)) <= reach)
}

fn segment_distance(a: (f32, f32), b: (f32, f32), p: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx.mul_add(dx, dy * dy);
    let t = if length == 0.0 {
        0.0
    } else {
        ((p.0 - a.0).mul_add(dx, (p.1 - a.1) * dy) / length).clamp(0.0, 1.0)
    };
    (f32::mul_add(t, dx, a.0) - p.0).hypot(f32::mul_add(t, dy, a.1) - p.1)
}

fn properties(feature: &Feature) -> Map<String, Json> {
    let mut out: Map<String, Json> = feature
        .properties
        .iter()
        .flatten()
        .map(|(k, v)| {
            let value = match v {
                MvtValue::String(s) => json!(s),
                MvtValue::Float(f) => json!(f),
                MvtValue::Double(f) => json!(f),
                MvtValue::Int(i) | MvtValue::SInt(i) => json!(i),
                MvtValue::UInt(u) => json!(u),
                MvtValue::Bool(b) => json!(b),
                MvtValue::Null => Json::Null,
            };
            (k.clone(), value)
        })
        .collect();
    out.sort_keys();
    out
}

/// Tile coordinates to a `GeoJSON` geometry in longitude/latitude (6 decimals, ~0.1 m).
fn geojson(geometry: &Geometry<f32>, tile: TileId, extent: u32) -> Json {
    let (left, top, span) = View::tile_origin(tile);
    let unit = span / f64::from(extent);
    let lonlat = |c: &Coord<f32>| {
        let (lon, lat) = Crs::LonLat.mercator_to_crs(
            f64::from(c.x).mul_add(unit, left),
            f64::from(c.y).mul_add(-unit, top),
        );
        json!([(lon * 1e6).round() / 1e6, (lat * 1e6).round() / 1e6])
    };
    let ring = |l: &LineString<f32>| l.coords().map(lonlat).collect::<Vec<_>>();
    let polygon = |p: &Polygon<f32>| {
        std::iter::once(p.exterior()).chain(p.interiors()).map(ring).collect::<Vec<_>>()
    };
    match geometry {
        Geometry::Point(p) => json!({ "type": "Point", "coordinates": lonlat(&p.0) }),
        Geometry::MultiPoint(mp) => json!({
            "type": "MultiPoint",
            "coordinates": mp.iter().map(|p| lonlat(&p.0)).collect::<Vec<_>>(),
        }),
        Geometry::LineString(l) => json!({ "type": "LineString", "coordinates": ring(l) }),
        Geometry::MultiLineString(ml) => json!({
            "type": "MultiLineString",
            "coordinates": ml.iter().map(ring).collect::<Vec<_>>(),
        }),
        Geometry::Polygon(p) => json!({ "type": "Polygon", "coordinates": polygon(p) }),
        Geometry::MultiPolygon(mp) => json!({
            "type": "MultiPolygon",
            "coordinates": mp.iter().map(polygon).collect::<Vec<_>>(),
        }),
        _ => Json::Null,
    }
}

#[cfg(test)]
mod tests;
