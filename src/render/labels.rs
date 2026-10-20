//! Label placement, after all geometry is drawn (a label cache, as `MapServer` keeps):
//! candidates are collected per feature during drawing, then placed topmost layer first,
//! skipping any that would overlap a placed label or be cut by the image edge (so tiled
//! WMS clients never show half a label).

use geo_types::{Coord, Geometry, LineString, Polygon};
use mvt_reader::feature::Feature;
use tiny_skia::{FillRule, LineJoin, Pixmap, Rect, Stroke, Transform};

use super::text::LabelFont;
use crate::style::{Color, Context, Symbol, TextTransform};

/// Empty pixels kept around each label.
const PADDING: f32 = 2.0;

pub struct Candidate {
    pub text: String,
    /// Pixel position of the anchor point.
    pub at: (f32, f32),
    pub size: f32,
    pub color: Color,
    pub halo: Option<(Color, f32)>,
    pub symbol: Symbol,
}

/// The candidate for one feature, if it has text and its anchor lies inside the tile
/// proper (`0..extent`), so features repeated in neighbouring tiles' buffers label once.
#[expect(clippy::cast_possible_truncation, reason = "style numbers are small")]
pub fn candidate(
    symbol: &Symbol,
    feature: &Feature,
    ctx: &Context<'_>,
    extent: u32,
    to_px: &impl Fn(Coord<f32>) -> (f32, f32),
) -> Option<Candidate> {
    let text = symbol.field.eval(ctx).into_text();
    let text = match symbol.transform {
        TextTransform::None => text,
        TextTransform::Uppercase => text.to_uppercase(),
        TextTransform::Lowercase => text.to_lowercase(),
    };
    if text.trim().is_empty() {
        return None;
    }
    let anchor = anchor(&feature.geometry)?;
    #[expect(clippy::cast_precision_loss, reason = "MVT extents are small")]
    let inside =
        (0.0..extent as f32).contains(&anchor.x) && (0.0..extent as f32).contains(&anchor.y);
    if !inside {
        return None;
    }
    let num = |e: &crate::style::Expr, default: f64| e.eval(ctx).as_num().unwrap_or(default) as f32;
    let opacity = num(&symbol.opacity, 1.0);
    let color = symbol.color.eval(ctx).as_color()?.with_opacity(opacity);
    let halo_width = num(&symbol.halo_width, 0.0);
    let halo = symbol
        .halo_color
        .eval(ctx)
        .as_color()
        .filter(|c| c.a > 0.0 && halo_width > 0.0)
        .map(|c| (c.with_opacity(opacity), halo_width));
    Some(Candidate {
        text,
        at: to_px(anchor),
        size: num(&symbol.size, 16.0).max(1.0),
        color,
        halo,
        symbol: symbol.clone(),
    })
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
        let symbol = &label.symbol;
        #[expect(clippy::cast_possible_truncation, reason = "ems are small")]
        let max_width = symbol.max_width as f32 * label.size;
        let Some(laid) = font.layout(&label.text, label.size, max_width) else { continue };
        let (fx, fy) = symbol.anchor.fraction();
        #[expect(clippy::cast_possible_truncation, reason = "ems are small")]
        let (ox, oy) = (symbol.offset[0] as f32 * label.size, symbol.offset[1] as f32 * label.size);
        let left = laid.width.mul_add(-fx, label.at.0 + ox);
        let top = laid.height.mul_add(-fy, label.at.1 + oy);
        let halo = label.halo.map_or(0.0, |(_, w)| w);
        let pad = PADDING + halo;
        let Some(bounds) = Rect::from_ltrb(
            left - pad,
            top - pad,
            left + laid.width + pad,
            top + laid.height + pad,
        ) else {
            continue;
        };
        let partial = bounds.left() < 0.0
            || bounds.top() < 0.0
            || bounds.right() > image.0
            || bounds.bottom() > image.1;
        let collides = !symbol.allow_overlap && placed.iter().any(|p| overlaps(p, &bounds));
        if partial || collides {
            continue;
        }
        placed.push(bounds);
        let at = Transform::from_translate(left, top);
        if let Some((colour, width)) = label.halo {
            let stroke =
                Stroke { width: 2.0 * width, line_join: LineJoin::Round, ..Stroke::default() };
            pixmap.stroke_path(&laid.path, &super::draw::solid(colour), &stroke, at, None);
        }
        pixmap.fill_path(&laid.path, &super::draw::solid(label.color), FillRule::Winding, at, None);
    }
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.left() < b.right() && b.left() < a.right() && a.top() < b.bottom() && b.top() < a.bottom()
}

#[cfg(test)]
mod tests;
