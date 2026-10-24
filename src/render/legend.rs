//! `GetLegendGraphic`: one row per style layer drawing a graticule layer, with a swatch in
//! the layer's own paint. A colour driven by a feature property (`interpolate`, `step` or
//! `match` over `get`) becomes one row per stop or category, so a choropleth shows its
//! classes. Everything else is evaluated once, at the legend's zoom.

use tiny_skia::{
    FillRule, LineCap, Paint as SkPaint, PathBuilder, Pixmap, Rect, Stroke, Transform,
};

use super::text::LabelFont;
use crate::style::{Color, Context, Expr, Paint, Style, StyleLayer, Value};

const TEXT_PX: f32 = 12.0;
const GAP: f32 = 6.0;
const MARGIN: f32 = 4.0;
/// How far stop rows sit to the right of their layer's heading.
const INDENT: f32 = 12.0;

#[derive(Debug, Clone, PartialEq)]
pub enum Swatch {
    Fill {
        color: Color,
        outline: Option<Color>,
    },
    Line {
        color: Color,
        width: f32,
    },
    Circle {
        color: Color,
        radius: f32,
        stroke: Option<(Color, f32)>,
    },
    Text {
        color: Color,
        halo: Option<(Color, f32)>,
    },
    /// A sprite icon, already tinted, drawn to fit the swatch.
    Icon(std::sync::Arc<Pixmap>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub label: String,
    /// `None` for a heading above a layer's stop rows.
    pub swatch: Option<Swatch>,
    pub indent: bool,
}

/// Rows for every style layer drawing `layer`, visible at `zoom`, in style order.
pub fn entries(style: &Style, layer: &str, zoom: f64) -> Vec<Entry> {
    let mut out = Vec::new();
    for style_layer in style.layers.iter().filter(|l| l.source == layer) {
        if !(style_layer.minzoom..style_layer.maxzoom).contains(&zoom) {
            continue;
        }
        layer_entries(style_layer, zoom, &mut out);
    }
    out
}

fn layer_entries(layer: &StyleLayer, zoom: f64, out: &mut Vec<Entry>) {
    let ctx = Context { properties: None, geometry_type: "Point", zoom };
    #[expect(clippy::cast_possible_truncation, reason = "style numbers are small")]
    let num = |e: &Expr, default: f64| e.eval(&ctx).as_num().unwrap_or(default) as f32;
    let colour = |e: &Expr| e.eval(&ctx).as_color();
    let opacity = |e: &Expr| num(e, 1.0);
    let (color_expr, make): (&Expr, Box<dyn Fn(Color) -> Swatch>) = match &layer.paint {
        Paint::Fill { color, opacity: o, outline } => {
            let o = opacity(o);
            let outline = outline.as_ref().and_then(colour).map(|c| c.with_opacity(o));
            (color, Box::new(move |c: Color| Swatch::Fill { color: c.with_opacity(o), outline }))
        }
        Paint::Line { color, width, opacity: o } => {
            let (o, width) = (opacity(o), num(width, 1.0).clamp(0.5, 8.0));
            (color, Box::new(move |c: Color| Swatch::Line { color: c.with_opacity(o), width }))
        }
        Paint::Circle { color, radius, opacity: o, stroke_color, stroke_width } => {
            let (o, radius, sw) =
                (opacity(o), num(radius, 5.0).clamp(1.0, 9.0), num(stroke_width, 0.0));
            let stroke =
                colour(stroke_color).filter(|_| sw > 0.0).map(|c| (c.with_opacity(o), sw.min(3.0)));
            (
                color,
                Box::new(move |c: Color| Swatch::Circle {
                    color: c.with_opacity(o),
                    radius,
                    stroke,
                }),
            )
        }
        Paint::Symbol(symbol) => {
            if let Some(layout) = &symbol.icon {
                let tint = colour(&layout.color).unwrap_or(Color::rgb(0, 0, 0));
                let icon_of = |v: Value| {
                    let icon = layout.sprite.get(&v.into_text())?.painted(tint)?;
                    Some(Swatch::Icon(std::sync::Arc::new(icon)))
                };
                let rows = classes(&layout.image, &ctx, icon_of);
                push_rows(layer, rows, || icon_of(layout.image.eval(&ctx)), out);
                return;
            }
            let o = opacity(&symbol.opacity);
            let halo_width = num(&symbol.halo_width, 0.0);
            let halo = colour(&symbol.halo_color)
                .filter(|c| c.a > 0.0 && halo_width > 0.0)
                .map(|c| (c.with_opacity(o), halo_width.min(3.0)));
            (
                &symbol.color,
                Box::new(move |c: Color| Swatch::Text { color: c.with_opacity(o), halo }),
            )
        }
    };
    let rows = classes(color_expr, &ctx, |v| v.as_color().map(&make));
    push_rows(layer, rows, || colour(color_expr).map(&make), out);
}

/// A single row when nothing is property-driven, else a heading and one row per class.
fn push_rows(
    layer: &StyleLayer,
    rows: Vec<(String, Swatch)>,
    single: impl FnOnce() -> Option<Swatch>,
    out: &mut Vec<Entry>,
) {
    if rows.is_empty() {
        out.push(Entry { label: layer.id.clone(), swatch: single(), indent: false });
        return;
    }
    out.push(Entry { label: layer.id.clone(), swatch: None, indent: false });
    out.extend(rows.into_iter().map(|(label, swatch)| Entry {
        label,
        swatch: Some(swatch),
        indent: true,
    }));
}

/// `(label, picked value)` per class of a property-driven expression (`interpolate`, `step`
/// or `match` over `get`); empty for anything else. Classes `pick` rejects are left out.
fn classes<T>(
    expr: &Expr,
    ctx: &Context<'_>,
    pick: impl Fn(Value) -> Option<T>,
) -> Vec<(String, T)> {
    let by_property = |input: &Expr| match input {
        Expr::Get(_) => true,
        Expr::ToNumber(args) => matches!(args.first(), Some(Expr::Get(_))),
        _ => false,
    };
    let colour = |e: &Expr| pick(e.eval(ctx));
    match expr {
        Expr::Interpolate { input, stops, .. } if by_property(input) => {
            stops.iter().filter_map(|(at, out)| Some((number(*at), colour(out)?))).collect()
        }
        Expr::Step(input, default, stops) if by_property(input) => {
            let mut rows = Vec::new();
            if let (Some(first), Some(c)) = (stops.first(), colour(default)) {
                rows.push((format!("< {}", number(first.0)), c));
            }
            for (i, (at, out)) in stops.iter().enumerate() {
                let Some(c) = colour(out) else { continue };
                let label = stops.get(i + 1).map_or_else(
                    || format!("{} and over", number(*at)),
                    |(next, _)| format!("{} – {}", number(*at), number(*next)),
                );
                rows.push((label, c));
            }
            rows
        }
        Expr::Match(input, arms, default) if by_property(input) => {
            let mut rows: Vec<_> = arms
                .iter()
                .filter_map(|(labels, out)| {
                    let names: Vec<_> = labels.iter().map(|v| v.clone().into_text()).collect();
                    Some((names.join(", "), colour(out)?))
                })
                .collect();
            rows.extend(colour(default).map(|c| ("other".to_owned(), c)));
            rows
        }
        _ => Vec::new(),
    }
}

/// Stop values as people write them: 5000000 → "5,000,000", 0.5 → "0.5".
fn number(value: f64) -> String {
    if value.fract() != 0.0 || value.abs() >= 1e15 {
        return Value::Num(value).into_text();
    }
    #[expect(clippy::cast_possible_truncation, reason = "integral and below 1e15")]
    let digits = (value.abs() as i64).to_string();
    let mut grouped = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(d);
    }
    if value < 0.0 { format!("-{grouped}") } else { grouped }
}

/// Draw `entries` with `swatch` (width, height) symbols; `None` when there is nothing to show.
pub fn draw(
    entries: &[Entry],
    font: &LabelFont,
    (sw, sh): (f32, f32),
    background: Option<Color>,
) -> Option<Pixmap> {
    let row = sh.max(TEXT_PX * 1.4);
    let labels: Vec<_> =
        entries.iter().map(|e| font.layout(&e.label, TEXT_PX, f32::INFINITY)).collect();
    let width = 2.0f32.mul_add(
        MARGIN,
        entries
            .iter()
            .zip(&labels)
            .map(|(e, l)| {
                let indent = if e.indent { INDENT } else { 0.0 };
                indent + sw + GAP + l.as_ref().map_or(0.0, |l| l.width)
            })
            .fold(0.0, f32::max),
    );
    #[expect(clippy::cast_precision_loss, reason = "a handful of rows")]
    let height = 2.0f32.mul_add(MARGIN, entries.len() as f32 * row);
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "small, positive")]
    let mut pixmap = Pixmap::new(width.ceil() as u32, height.ceil() as u32)?;
    if let Some(bg) = background {
        pixmap.fill(bg.to_skia());
    }
    let text = Color::rgb(0x22, 0x22, 0x22);
    #[expect(clippy::cast_precision_loss, reason = "a handful of rows")]
    for (i, (entry, label)) in entries.iter().zip(&labels).enumerate() {
        let top = (i as f32).mul_add(row, MARGIN);
        let left = MARGIN + if entry.indent { INDENT } else { 0.0 };
        let (cx, cy) = (left + sw / 2.0, top + row / 2.0);
        if let Some(swatch) = &entry.swatch {
            draw_swatch(
                &mut pixmap,
                font,
                swatch,
                Rect::from_xywh(left, cy - sh / 2.0, sw, sh)?,
                (cx, cy),
            );
        }
        if let Some(label) = label {
            let x = if entry.swatch.is_some() || entry.indent { left + sw + GAP } else { left };
            let at = Transform::from_translate(x, cy - label.height / 2.0);
            pixmap.fill_path(&label.path, &solid(text), FillRule::Winding, at, None);
        }
    }
    Some(pixmap)
}

fn draw_swatch(
    pixmap: &mut Pixmap,
    font: &LabelFont,
    swatch: &Swatch,
    rect: Rect,
    (cx, cy): (f32, f32),
) {
    let id = Transform::identity();
    match swatch {
        Swatch::Fill { color, outline } => {
            let path = PathBuilder::from_rect(rect);
            pixmap.fill_path(&path, &solid(*color), FillRule::Winding, id, None);
            if let Some(o) = outline {
                pixmap.stroke_path(&path, &solid(*o), &Stroke::default(), id, None);
            }
        }
        Swatch::Line { color, width } => {
            let mut b = PathBuilder::new();
            b.move_to(rect.left() + 1.0, cy);
            b.line_to(rect.right() - 1.0, cy);
            let stroke = Stroke { width: *width, line_cap: LineCap::Round, ..Stroke::default() };
            if let Some(path) = b.finish() {
                pixmap.stroke_path(&path, &solid(*color), &stroke, id, None);
            }
        }
        Swatch::Circle { color, radius, stroke } => {
            let Some(path) = PathBuilder::from_circle(cx, cy, *radius) else { return };
            pixmap.fill_path(&path, &solid(*color), FillRule::Winding, id, None);
            if let Some((c, w)) = stroke {
                pixmap.stroke_path(
                    &path,
                    &solid(*c),
                    &Stroke { width: *w, ..Stroke::default() },
                    id,
                    None,
                );
            }
        }
        Swatch::Icon(icon) => {
            #[expect(clippy::cast_precision_loss, reason = "icon sizes are small")]
            let (w, h) = (icon.width() as f32, icon.height() as f32);
            let scale = (rect.width() / w).min(rect.height() / h).min(1.0);
            let (left, top) = (cx - w * scale / 2.0, cy - h * scale / 2.0);
            let pattern = tiny_skia::Pattern::new(
                icon.as_ref().as_ref(),
                tiny_skia::SpreadMode::Pad,
                tiny_skia::FilterQuality::Bilinear,
                1.0,
                Transform::from_row(scale, 0.0, 0.0, scale, left, top),
            );
            let paint = SkPaint { shader: pattern, anti_alias: true, ..SkPaint::default() };
            if let Some(r) = Rect::from_xywh(left, top, w * scale, h * scale) {
                pixmap.fill_rect(r, &paint, id, None);
            }
        }
        Swatch::Text { color, halo } => {
            let Some(sample) = font.layout("Abc", TEXT_PX, f32::INFINITY) else { return };
            let at = Transform::from_translate(cx - sample.width / 2.0, cy - sample.height / 2.0);
            if let Some((c, w)) = halo {
                let stroke = Stroke {
                    width: 2.0 * w,
                    line_join: tiny_skia::LineJoin::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&sample.path, &solid(*c), &stroke, at, None);
            }
            pixmap.fill_path(&sample.path, &solid(*color), FillRule::Winding, at, None);
        }
    }
}

fn solid(color: Color) -> SkPaint<'static> {
    let mut paint = SkPaint::default();
    paint.set_color(color.to_skia());
    paint.anti_alias = true;
    paint
}

#[cfg(test)]
mod tests;
