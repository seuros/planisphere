//! CPU rasterisation of decoded tiles. Pure and synchronous: no I/O, no async.

use std::collections::HashMap;

use geo_types::{Coord, Geometry, LineString, Polygon};
use mvt_reader::Reader;
use mvt_reader::feature::Feature;
use rama::bytes::Bytes;
use tiny_skia::{FillRule, Mask, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform};

use super::text::LabelFont;
use super::{Crs, HALF_WORLD, MapRequest, TileId, labels};
use crate::style::{Color, Context, Expr, Paint as StylePaint, Style, StyleLayer};

const WORLD: f64 = 2.0 * HALF_WORLD;

pub struct SourceTile {
    pub source: String,
    pub tile: TileId,
    pub bytes: Bytes,
}

/// MVT layers of one tile, decoded once and shared by every style layer that reads them.
pub struct DecodedTile {
    pub source: String,
    pub tile: TileId,
    pub layers: HashMap<String, (u32, Vec<Feature>)>,
}

#[derive(Debug, thiserror::Error)]
pub enum DrawError {
    #[error("image size {0}x{1} is not drawable")]
    Size(u32, u32),
    #[error("tile {z}/{x}/{y} of {source_id:?} is not a valid vector tile: {message}")]
    Decode { source_id: String, z: u8, x: u32, y: u32, message: String },
    #[error("encoding image: {0}")]
    Encode(String),
}

pub fn decode(tiles: &[SourceTile]) -> Result<Vec<DecodedTile>, DrawError> {
    tiles
        .iter()
        .filter(|t| !t.bytes.is_empty())
        .map(|t| {
            let fail = |message: String| DrawError::Decode {
                source_id: t.source.clone(),
                z: t.tile.z,
                x: t.tile.x,
                y: t.tile.y,
                message,
            };
            let reader = Reader::new(t.bytes.to_vec()).map_err(|e| fail(e.to_string()))?;
            let meta = reader.get_layer_metadata().map_err(|e| fail(e.to_string()))?;
            let layers = meta
                .into_iter()
                .map(|m| {
                    let features =
                        reader.get_features(m.layer_index).map_err(|e| fail(e.to_string()))?;
                    Ok((m.name, (m.extent, features)))
                })
                .collect::<Result<_, DrawError>>()?;
            Ok(DecodedTile { source: t.source.clone(), tile: t.tile, layers })
        })
        .collect()
}

pub fn draw(
    style: &Style,
    request: &MapRequest,
    zoom: f64,
    tiles: &[SourceTile],
    font: &LabelFont,
) -> Result<Vec<u8>, DrawError> {
    let decoded = decode(tiles)?;
    let pixmap = paint(style, request, zoom, &decoded, font)?;
    super::encode::encode(&pixmap, request.format)
}

/// Draw decoded tiles; split from [`draw`] so tests can feed synthetic features.
pub fn paint(
    style: &Style,
    request: &MapRequest,
    zoom: f64,
    tiles: &[DecodedTile],
    font: &LabelFont,
) -> Result<Pixmap, DrawError> {
    let mut pixmap = Pixmap::new(request.width, request.height)
        .ok_or(DrawError::Size(request.width, request.height))?;
    if !request.transparent {
        let ctx = Context { properties: None, geometry_type: "Point", zoom };
        let background = request
            .background
            .or_else(|| style.background.as_ref().and_then(|e| e.eval(&ctx).as_color()))
            .unwrap_or(Color::WHITE);
        pixmap.fill(background.to_skia());
    }
    let view = View::new(request);
    let mut labels = Vec::new();
    for source in &request.layers {
        for style_layer in style.layers.iter().filter(|l| &l.source == source) {
            if !(style_layer.minzoom..style_layer.maxzoom).contains(&zoom) {
                continue;
            }
            for tile in tiles.iter().filter(|t| &t.source == source) {
                let Some((extent, features)) = tile.layers.get(&style_layer.source_layer) else {
                    continue;
                };
                let Some(mask) = view.tile_mask(tile.tile) else { continue };
                let px = |c: Coord<f32>| view.pixel(tile.tile, *extent, c);
                let bleed = |c: Coord<f32>| view.bleed(*extent, c, px(c));
                for feature in features {
                    if let StylePaint::Symbol(symbol) = &style_layer.paint {
                        let ctx = Context {
                            properties: feature.properties.as_ref(),
                            geometry_type: base_type(&feature.geometry),
                            zoom,
                        };
                        if passes(style_layer, &ctx) {
                            labels.extend(labels::candidates(symbol, feature, &ctx, *extent, &px));
                        }
                        continue;
                    }
                    draw_feature(&mut pixmap, &mask, style_layer, feature, zoom, &px, &bleed);
                }
            }
        }
    }
    // Topmost layers claim space first.
    labels.reverse();
    labels::place(&mut pixmap, font, &labels);
    Ok(pixmap)
}

fn passes(layer: &StyleLayer, ctx: &Context<'_>) -> bool {
    layer.filter.as_ref().is_none_or(|f| f.eval(ctx) == crate::style::Value::Bool(true))
}

/// Maps tile coordinates through Web Mercator and the output CRS to pixels.
pub(super) struct View {
    crs: Crs,
    bbox: [f64; 4],
    width: f64,
    height: f64,
}

impl View {
    pub(super) fn new(request: &MapRequest) -> Self {
        Self {
            crs: request.crs,
            bbox: request.bbox,
            width: f64::from(request.width),
            height: f64::from(request.height),
        }
    }

    fn mercator_to_px(&self, mx: f64, my: f64) -> (f32, f32) {
        let (x, y) = self.crs.mercator_to_crs(mx, my);
        let [x0, y0, x1, y1] = self.bbox;
        #[expect(clippy::cast_possible_truncation, reason = "pixel coordinates fit f32")]
        (
            (((x - x0) / (x1 - x0)) * self.width) as f32,
            (((y1 - y) / (y1 - y0)) * self.height) as f32,
        )
    }

    pub(super) fn tile_origin(tile: TileId) -> (f64, f64, f64) {
        let span = WORLD / f64::from(1u32 << tile.z);
        (
            f64::from(tile.x).mul_add(span, -HALF_WORLD),
            f64::from(tile.y).mul_add(-span, HALF_WORLD),
            span,
        )
    }

    pub(super) fn pixel(&self, tile: TileId, extent: u32, c: Coord<f32>) -> (f32, f32) {
        let (left, top, span) = Self::tile_origin(tile);
        let unit = span / f64::from(extent);
        self.mercator_to_px(f64::from(c.x).mul_add(unit, left), f64::from(c.y).mul_add(-unit, top))
    }

    /// Push a vertex lying exactly on the tile edge 1 px outward. The tile mask hides the
    /// overshoot, so a fill or stroke that ends on the edge (MVT buffer 0) fully covers the
    /// boundary pixel instead of leaving a half-covered antialiased seam.
    #[expect(clippy::unused_self, reason = "kept beside `pixel` it complements")]
    fn bleed(&self, extent: u32, c: Coord<f32>, (x, y): (f32, f32)) -> (f32, f32) {
        #[expect(clippy::cast_precision_loss, reason = "MVT extents are small")]
        let edge = extent as f32;
        let push = |v: f32| {
            if v <= 0.0 {
                -1.0
            } else if v >= edge {
                1.0
            } else {
                0.0
            }
        };
        (x + push(c.x), y + push(c.y))
    }

    /// Clip to the tile's own square so buffered geometry is not drawn twice at seams.
    #[expect(clippy::cast_possible_truncation, reason = "image size fits f32")]
    fn tile_mask(&self, tile: TileId) -> Option<Mask> {
        let (left, top, span) = Self::tile_origin(tile);
        let (l, t) = self.mercator_to_px(left, top);
        let (r, b) = self.mercator_to_px(left + span, top - span);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "image size fits u32"
        )]
        let mut mask = Mask::new(self.width as u32, self.height as u32)?;
        // Whole-pixel edges: neighbours round the shared edge identically, so every pixel
        // belongs to exactly one tile and translucent fills show no seam.
        let rect = Rect::from_ltrb(
            l.round().max(0.0),
            t.round().max(0.0),
            r.round().min(self.width as f32),
            b.round().min(self.height as f32),
        )?;
        mask.fill_path(
            &PathBuilder::from_rect(rect),
            FillRule::Winding,
            false,
            Transform::identity(),
        );
        Some(mask)
    }
}

pub(super) const fn base_type(geometry: &Geometry<f32>) -> &'static str {
    match geometry {
        Geometry::Point(_) | Geometry::MultiPoint(_) => "Point",
        Geometry::Line(_) | Geometry::LineString(_) | Geometry::MultiLineString(_) => "LineString",
        _ => "Polygon",
    }
}

fn draw_feature(
    pixmap: &mut Pixmap,
    mask: &Mask,
    layer: &StyleLayer,
    feature: &Feature,
    zoom: f64,
    to_px: &impl Fn(Coord<f32>) -> (f32, f32),
    to_px_bleed: &impl Fn(Coord<f32>) -> (f32, f32),
) {
    let ctx = Context {
        properties: feature.properties.as_ref(),
        geometry_type: base_type(&feature.geometry),
        zoom,
    };
    if !passes(layer, &ctx) {
        return;
    }
    let num = |e: &Expr, default: f64| e.eval(&ctx).as_num().unwrap_or(default);
    let colour = |e: &Expr| e.eval(&ctx).as_color();
    #[expect(clippy::cast_possible_truncation, reason = "style numbers are small")]
    let f = |v: f64| v as f32;
    match &layer.paint {
        // Collected by `paint` and placed after all geometry.
        StylePaint::Symbol(_) => {}
        StylePaint::Fill { color, opacity, outline } => {
            let Some(path) = polygon_path(&feature.geometry, to_px_bleed) else { return };
            let opacity = f(num(opacity, 1.0));
            if let Some(c) = colour(color) {
                pixmap.fill_path(
                    &path,
                    &solid(c.with_opacity(opacity)),
                    FillRule::EvenOdd,
                    Transform::identity(),
                    Some(mask),
                );
            }
            if let Some(c) = outline.as_ref().and_then(colour) {
                let hairline = Stroke { width: 1.0, ..Stroke::default() };
                pixmap.stroke_path(
                    &path,
                    &solid(c.with_opacity(opacity)),
                    &hairline,
                    Transform::identity(),
                    Some(mask),
                );
            }
        }
        StylePaint::Line { color, width, opacity } => {
            let (Some(path), Some(c)) = (line_path(&feature.geometry, to_px_bleed), colour(color))
            else {
                return;
            };
            let stroke = Stroke { width: f(num(width, 1.0)).max(0.0), ..Stroke::default() };
            pixmap.stroke_path(
                &path,
                &solid(c.with_opacity(f(num(opacity, 1.0)))),
                &stroke,
                Transform::identity(),
                Some(mask),
            );
        }
        StylePaint::Circle { color, radius, opacity, stroke_color, stroke_width } => {
            let radius = f(num(radius, 5.0));
            let opacity = f(num(opacity, 1.0));
            let stroke_width = f(num(stroke_width, 0.0));
            for point in points(&feature.geometry) {
                let (x, y) = to_px(point);
                let Some(circle) = PathBuilder::from_circle(x, y, radius.max(0.1)) else {
                    continue;
                };
                if let Some(c) = colour(color) {
                    pixmap.fill_path(
                        &circle,
                        &solid(c.with_opacity(opacity)),
                        FillRule::Winding,
                        Transform::identity(),
                        Some(mask),
                    );
                }
                if stroke_width > 0.0
                    && let Some(c) = colour(stroke_color)
                {
                    let stroke = Stroke { width: stroke_width, ..Stroke::default() };
                    pixmap.stroke_path(
                        &circle,
                        &solid(c.with_opacity(opacity)),
                        &stroke,
                        Transform::identity(),
                        Some(mask),
                    );
                }
            }
        }
    }
}

pub(super) fn solid(color: Color) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(color.to_skia());
    paint.anti_alias = true;
    paint
}

fn push_ring(
    builder: &mut PathBuilder,
    ring: &LineString<f32>,
    to_px: &impl Fn(Coord<f32>) -> (f32, f32),
    close: bool,
) {
    let mut coords = ring.coords().map(|c| to_px(*c));
    let Some((x, y)) = coords.next() else { return };
    builder.move_to(x, y);
    for (x, y) in coords {
        builder.line_to(x, y);
    }
    if close {
        builder.close();
    }
}

fn polygon_path(
    geometry: &Geometry<f32>,
    to_px: &impl Fn(Coord<f32>) -> (f32, f32),
) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let mut add = |polygon: &Polygon<f32>| {
        push_ring(&mut builder, polygon.exterior(), to_px, true);
        for hole in polygon.interiors() {
            push_ring(&mut builder, hole, to_px, true);
        }
    };
    match geometry {
        Geometry::Polygon(p) => add(p),
        Geometry::MultiPolygon(mp) => mp.iter().for_each(add),
        _ => return None,
    }
    builder.finish()
}

fn line_path(geometry: &Geometry<f32>, to_px: &impl Fn(Coord<f32>) -> (f32, f32)) -> Option<Path> {
    let mut builder = PathBuilder::new();
    match geometry {
        Geometry::LineString(l) => push_ring(&mut builder, l, to_px, false),
        Geometry::MultiLineString(ml) => {
            ml.iter().for_each(|l| push_ring(&mut builder, l, to_px, false));
        }
        _ => return None,
    }
    builder.finish()
}

fn points(geometry: &Geometry<f32>) -> Vec<Coord<f32>> {
    match geometry {
        Geometry::Point(p) => vec![p.0],
        Geometry::MultiPoint(mp) => mp.iter().map(|p| p.0).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests;
