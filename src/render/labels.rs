//! Label placement, after all geometry is drawn (a label cache, as `MapServer` keeps):
//! candidates are collected per feature during drawing, then placed topmost layer first,
//! skipping any that would overlap a placed label or be cut by the image edge (so tiled
//! WMS clients never show half a label).

use geo_types::{Coord, Geometry, LineString, Polygon};
use mvt_reader::feature::Feature;
use std::sync::Arc;

use tiny_skia::{
    FillRule, FilterQuality, LineJoin, Path, Pattern, Pixmap, Rect, SpreadMode, Stroke, Transform,
};

use super::text::LabelFont;
use crate::style::{Anchor, Color, Context, IconLayout, Placement, Symbol, TextTransform};

/// Empty pixels kept around each label.
const PADDING: f32 = 2.0;

pub struct Candidate {
    /// `None` for an icon without text.
    pub text: Option<String>,
    pub icon: Option<IconDraw>,
    pub place: Place,
    pub size: f32,
    pub color: Color,
    pub halo: Option<(Color, f32)>,
    pub symbol: Symbol,
}

/// An icon ready to draw: its pixels (tinted when SDF) and display size.
pub struct IconDraw {
    pub pixels: Arc<Pixmap>,
    /// Device pixels per sheet pixel.
    pub scale: f32,
    pub opacity: f32,
    pub anchor: Anchor,
    /// Device pixels, `[right, down]`.
    pub offset: (f32, f32),
    pub allow_overlap: bool,
}

/// Where a label goes, in output pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    /// Anchor point; the label box is positioned around it by `text-anchor`.
    Point((f32, f32)),
    /// Centred `at` pixels along the polyline, glyphs following its bends.
    Line { points: Vec<(f32, f32)>, at: f32 },
}

/// Candidates for one feature: one for point placement, one per `symbol-spacing` along each
/// line for line placement. Only anchors inside the tile proper (`0..extent`) count, so
/// features repeated in neighbouring tiles' buffers label once.
#[expect(clippy::cast_possible_truncation, reason = "style numbers are small")]
pub fn candidates(
    symbol: &Symbol,
    feature: &Feature,
    ctx: &Context<'_>,
    extent: u32,
    to_px: &impl Fn(Coord<f32>) -> (f32, f32),
) -> Vec<Candidate> {
    let text =
        symbol.field.as_ref().map(|f| f.eval(ctx).into_text()).map(|t| match symbol.transform {
            TextTransform::None => t,
            TextTransform::Uppercase => t.to_uppercase(),
            TextTransform::Lowercase => t.to_lowercase(),
        });
    let text = text.filter(|t| !t.trim().is_empty());
    let num = |e: &crate::style::Expr, default: f64| e.eval(ctx).as_num().unwrap_or(default) as f32;
    let icon = symbol.icon.as_ref().and_then(|layout| icon(layout, ctx));
    if text.is_none() && icon.is_none() {
        return Vec::new();
    }
    let opacity = num(&symbol.opacity, 1.0);
    let color =
        symbol.color.eval(ctx).as_color().unwrap_or(Color::rgb(0, 0, 0)).with_opacity(opacity);
    let halo_width = num(&symbol.halo_width, 0.0);
    let halo = symbol
        .halo_color
        .eval(ctx)
        .as_color()
        .filter(|c| c.a > 0.0 && halo_width > 0.0)
        .map(|c| (c.with_opacity(opacity), halo_width));
    #[expect(clippy::cast_precision_loss, reason = "MVT extents are small")]
    let inside =
        |c: Coord<f32>| (0.0..extent as f32).contains(&c.x) && (0.0..extent as f32).contains(&c.y);
    let label = |place| Candidate {
        text: text.clone(),
        icon: icon.clone(),
        place,
        size: num(&symbol.size, 16.0).max(1.0),
        color,
        halo,
        symbol: symbol.clone(),
    };
    match symbol.placement {
        Placement::Point => anchor(&feature.geometry)
            .filter(|c| inside(*c))
            .map(|c| label(Place::Point(to_px(c))))
            .into_iter()
            .collect(),
        Placement::Line | Placement::LineCenter => {
            if text.is_none() {
                return Vec::new();
            }
            let mut out = Vec::new();
            for line in lines(&feature.geometry) {
                let tile: Vec<Coord<f32>> = line.coords().copied().collect();
                let points: Vec<(f32, f32)> = tile.iter().map(|c| to_px(*c)).collect();
                let length = polyline_length(&points);
                let distances: Vec<f32> = if symbol.placement == Placement::LineCenter {
                    vec![length / 2.0]
                } else {
                    let spacing = symbol.spacing as f32;
                    std::iter::successors(Some(spacing / 2.0), |d| Some(d + spacing))
                        .take_while(|d| *d < length)
                        .collect()
                };
                for at in distances {
                    let Some((i, t)) = locate(&points, at) else { continue };
                    let a = tile[i];
                    let b = tile[i + 1];
                    let anchor =
                        Coord { x: (b.x - a.x).mul_add(t, a.x), y: (b.y - a.y).mul_add(t, a.y) };
                    if inside(anchor) {
                        out.push(label(Place::Line { points: points.clone(), at }));
                    }
                }
            }
            out
        }
    }
}

/// The sprite icon `icon-image` names for this feature, scaled and tinted; `None` when the
/// expression is empty or names no icon in the sprite.
#[expect(clippy::cast_possible_truncation, reason = "style numbers are small")]
fn icon(layout: &IconLayout, ctx: &Context<'_>) -> Option<IconDraw> {
    let name = layout.image.eval(ctx).into_text();
    let icon = layout.sprite.get(&name)?;
    let size = layout.size.eval(ctx).as_num().unwrap_or(1.0) as f32;
    let color = layout.color.eval(ctx).as_color().unwrap_or(Color::rgb(0, 0, 0));
    Some(IconDraw {
        pixels: Arc::new(icon.painted(color)?),
        scale: size.max(0.0) / icon.pixel_ratio,
        opacity: (layout.opacity.eval(ctx).as_num().unwrap_or(1.0) as f32).clamp(0.0, 1.0),
        anchor: layout.anchor,
        offset: (layout.offset[0] as f32 * size, layout.offset[1] as f32 * size),
        allow_overlap: layout.allow_overlap,
    })
}

impl Clone for IconDraw {
    fn clone(&self) -> Self {
        Self { pixels: Arc::clone(&self.pixels), ..*self }
    }
}

/// Lines a label can follow: linestrings, and polygon outlines.
fn lines(geometry: &Geometry<f32>) -> Vec<&LineString<f32>> {
    match geometry {
        Geometry::LineString(l) => vec![l],
        Geometry::MultiLineString(ml) => ml.iter().collect(),
        Geometry::Polygon(p) => vec![p.exterior()],
        Geometry::MultiPolygon(mp) => mp.iter().map(Polygon::exterior).collect(),
        _ => Vec::new(),
    }
}

fn polyline_length(points: &[(f32, f32)]) -> f32 {
    points.windows(2).map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1)).sum()
}

/// Segment index and fraction along it at `distance` from the start.
fn locate(points: &[(f32, f32)], distance: f32) -> Option<(usize, f32)> {
    let mut remaining = distance;
    for (i, w) in points.windows(2).enumerate() {
        let step = (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
        if remaining <= step && step > 0.0 {
            return Some((i, remaining / step));
        }
        remaining -= step;
    }
    None
}

/// Position and direction (radians) at `distance` along the polyline.
fn along(points: &[(f32, f32)], distance: f32) -> Option<((f32, f32), f32)> {
    let (i, t) = locate(points, distance)?;
    let ((x0, y0), (x1, y1)) = (points[i], points[i + 1]);
    Some((((x1 - x0).mul_add(t, x0), (y1 - y0).mul_add(t, y0)), (y1 - y0).atan2(x1 - x0)))
}

/// Point: itself (first of a multipoint). Line: halfway along the longest part.
/// Polygon: centroid of the largest part's outer ring.
fn anchor(geometry: &Geometry<f32>) -> Option<Coord<f32>> {
    match geometry {
        Geometry::Point(p) => Some(p.0),
        Geometry::MultiPoint(mp) => mp.iter().next().map(|p| p.0),
        Geometry::LineString(l) => midpoint(l),
        Geometry::MultiLineString(ml) => {
            ml.iter().max_by(|a, b| length(a).total_cmp(&length(b))).and_then(midpoint)
        }
        Geometry::Polygon(p) => centroid(p),
        Geometry::MultiPolygon(mp) => mp
            .iter()
            .max_by(|a, b| ring_area(a.exterior()).abs().total_cmp(&ring_area(b.exterior()).abs()))
            .and_then(centroid),
        _ => None,
    }
}

fn length(line: &LineString<f32>) -> f32 {
    line.lines().map(|l| (l.end.x - l.start.x).hypot(l.end.y - l.start.y)).sum()
}

fn midpoint(line: &LineString<f32>) -> Option<Coord<f32>> {
    let mut remaining = length(line) / 2.0;
    for segment in line.lines() {
        let step = (segment.end.x - segment.start.x).hypot(segment.end.y - segment.start.y);
        if remaining <= step && step > 0.0 {
            let t = remaining / step;
            return Some(Coord {
                x: (segment.end.x - segment.start.x).mul_add(t, segment.start.x),
                y: (segment.end.y - segment.start.y).mul_add(t, segment.start.y),
            });
        }
        remaining -= step;
    }
    line.0.first().copied()
}

fn ring_area(ring: &LineString<f32>) -> f32 {
    ring.lines().map(|l| l.start.x.mul_add(l.end.y, -(l.end.x * l.start.y))).sum::<f32>() / 2.0
}

fn centroid(polygon: &Polygon<f32>) -> Option<Coord<f32>> {
    let ring = polygon.exterior();
    let area = ring_area(ring);
    if area.abs() < f32::EPSILON {
        return ring.0.first().copied();
    }
    let (mut cx, mut cy) = (0.0, 0.0);
    for l in ring.lines() {
        let cross = l.start.x.mul_add(l.end.y, -(l.end.x * l.start.y));
        cx = f32::mul_add(l.start.x + l.end.x, cross, cx);
        cy = f32::mul_add(l.start.y + l.end.y, cross, cy);
    }
    Some(Coord { x: cx / (6.0 * area), y: cy / (6.0 * area) })
}

/// Place candidates in priority order (first wins) and draw those that fit.
pub fn place(pixmap: &mut Pixmap, font: &LabelFont, candidates: &[Candidate]) {
    #[expect(clippy::cast_precision_loss, reason = "image sizes fit f32")]
    let image = (pixmap.width() as f32, pixmap.height() as f32);
    let mut placed: Vec<Rect> = Vec::new();
    for label in candidates {
        let pad = PADDING + label.halo.map_or(0.0, |(_, w)| w);
        let shapes = match (&label.text, &label.place) {
            (None, _) => Some(Vec::new()),
            (Some(text), Place::Point(at)) => point_shapes(font, label, text, *at),
            (Some(text), Place::Line { points, at }) => line_shapes(font, label, text, points, *at),
        };
        let Some(shapes) = shapes else { continue };
        let text_boxes: Vec<Rect> = shapes
            .iter()
            .filter_map(|(path, ts)| {
                let b = path.clone().transform(*ts)?.bounds();
                Rect::from_ltrb(b.left() - pad, b.top() - pad, b.right() + pad, b.bottom() + pad)
            })
            .collect();
        let icon_box = match (&label.icon, &label.place) {
            (Some(icon), Place::Point(at)) => icon_rect(icon, *at),
            _ => None,
        };
        if label.text.is_some() && text_boxes.is_empty()
            || label.text.is_none() && icon_box.is_none()
        {
            continue;
        }
        let all: Vec<&Rect> = text_boxes.iter().chain(icon_box.as_ref()).collect();
        let partial = all.iter().any(|b| {
            b.left() < 0.0 || b.top() < 0.0 || b.right() > image.0 || b.bottom() > image.1
        });
        let hits = |b: &Rect| placed.iter().any(|p| overlaps(p, b));
        let text_collides = !label.symbol.allow_overlap && text_boxes.iter().any(hits);
        let icon_collides = label.icon.as_ref().is_some_and(|i| !i.allow_overlap)
            && icon_box.as_ref().is_some_and(hits);
        if partial || text_collides || icon_collides {
            continue;
        }
        placed.extend(all.into_iter().copied());
        if let (Some(icon), Some(rect)) = (&label.icon, icon_box) {
            draw_icon(pixmap, icon, rect);
        }
        if let Some((colour, width)) = label.halo {
            let stroke =
                Stroke { width: 2.0 * width, line_join: LineJoin::Round, ..Stroke::default() };
            for (path, ts) in &shapes {
                pixmap.stroke_path(path, &super::draw::solid(colour), &stroke, *ts, None);
            }
        }
        for (path, ts) in &shapes {
            pixmap.fill_path(path, &super::draw::solid(label.color), FillRule::Winding, *ts, None);
        }
    }
}

/// Where the icon goes around the anchor, in device pixels (unpadded).
fn icon_rect(icon: &IconDraw, (x, y): (f32, f32)) -> Option<Rect> {
    #[expect(clippy::cast_precision_loss, reason = "icon sizes are small")]
    let (w, h) =
        (icon.pixels.width() as f32 * icon.scale, icon.pixels.height() as f32 * icon.scale);
    let (fx, fy) = icon.anchor.fraction();
    Rect::from_xywh(w.mul_add(-fx, x + icon.offset.0), h.mul_add(-fy, y + icon.offset.1), w, h)
}

fn draw_icon(pixmap: &mut Pixmap, icon: &IconDraw, rect: Rect) {
    let pattern = Pattern::new(
        icon.pixels.as_ref().as_ref(),
        SpreadMode::Pad,
        FilterQuality::Bilinear,
        icon.opacity,
        Transform::from_row(icon.scale, 0.0, 0.0, icon.scale, rect.left(), rect.top()),
    );
    let paint =
        tiny_skia::Paint { shader: pattern, anti_alias: true, ..tiny_skia::Paint::default() };
    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
}

/// The whole label as one shape, positioned around the anchor by `text-anchor`.
fn point_shapes(
    font: &LabelFont,
    label: &Candidate,
    text: &str,
    at: (f32, f32),
) -> Option<Vec<(Path, Transform)>> {
    let symbol = &label.symbol;
    #[expect(clippy::cast_possible_truncation, reason = "ems are small")]
    let max_width = symbol.max_width as f32 * label.size;
    let laid = font.layout(text, label.size, max_width)?;
    let (fx, fy) = symbol.anchor.fraction();
    #[expect(clippy::cast_possible_truncation, reason = "ems are small")]
    let (ox, oy) = (symbol.offset[0] as f32 * label.size, symbol.offset[1] as f32 * label.size);
    let left = laid.width.mul_add(-fx, at.0 + ox);
    let top = laid.height.mul_add(-fy, at.1 + oy);
    Some(vec![(laid.path, Transform::from_translate(left, top))])
}

/// One shape per glyph, each centred on the line and turned to its direction. Reads left to
/// right whichever way the line was drawn; `None` if the label overruns the line or the line
/// bends more than `text-max-angle` between neighbouring glyphs.
fn line_shapes(
    font: &LabelFont,
    label: &Candidate,
    text: &str,
    points: &[(f32, f32)],
    at: f32,
) -> Option<Vec<(Path, Transform)>> {
    let run = font.run(text, label.size)?;
    let length = polyline_length(points);
    let half = run.width / 2.0;
    if at - half < 0.0 || at + half > length {
        return None;
    }
    let ((x0, y0), _) = along(points, at - half)?;
    let ((x1, y1), _) = along(points, at + half)?;
    // Upside down if it would run leftwards; a vertical line reads bottom to top.
    let flip = if (x1 - x0).abs() < 0.5 { y1 > y0 } else { x1 < x0 };
    let reversed: Vec<(f32, f32)>;
    let (points, at) = if flip {
        reversed = points.iter().rev().copied().collect();
        (reversed.as_slice(), length - at)
    } else {
        (points, at)
    };
    #[expect(clippy::cast_possible_truncation, reason = "ems and degrees are small")]
    let (max_bend, offset) =
        ((label.symbol.max_angle as f32).to_radians(), label.symbol.offset[1] as f32 * label.size);
    let mut pen = at - half;
    let mut previous: Option<f32> = None;
    let mut shapes = Vec::new();
    for glyph in &run.glyphs {
        let ((x, y), angle) = along(points, glyph.advance.mul_add(0.5, pen))?;
        if let Some(prev) = previous {
            let bend = (angle - prev + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            if bend.abs() > max_bend {
                return None;
            }
        }
        previous = Some(angle);
        if let Some(path) = &glyph.path {
            let ts = Transform::from_translate(x, y)
                .pre_rotate(angle.to_degrees())
                .pre_translate(-glyph.advance / 2.0, run.middle + offset);
            shapes.push((path.clone(), ts));
        }
        pen += glyph.advance;
    }
    Some(shapes)
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.left() < b.right() && b.left() < a.right() && a.top() < b.bottom() && b.top() < a.bottom()
}

#[cfg(test)]
mod tests;
