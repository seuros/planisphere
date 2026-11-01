//! Label text: glyph outlines from one font, laid out into a tiny-skia path.
//!
//! Single font, no shaping: fine for Latin, Greek and Cyrillic (what the bundled Noto Sans
//! covers). Scripts that need shaping (Arabic, Indic) render unjoined; point `[wms] font`
//! at a font covering them for CJK.

use std::path::Path;

use ab_glyph::{Font as _, FontArc, GlyphId, OutlineCurve};
use tiny_skia::{Path as SkPath, PathBuilder};

/// Noto Sans Regular, SIL Open Font License 1.1 (`assets/fonts/NotoSans-OFL.txt`).
static BUNDLED: &[u8] = include_bytes!("../../assets/fonts/NotoSans-Regular.ttf");
/// Line spacing in ems, as `MapLibre`'s default `text-line-height`.
const LINE_HEIGHT: f32 = 1.2;

#[derive(Debug, thiserror::Error)]
pub enum FontError {
    #[error("reading font {path}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("font {path} is not a usable TrueType/OpenType font: {message}")]
    Invalid { path: String, message: String },
}

#[derive(Clone)]
pub struct LabelFont(FontArc);

impl std::fmt::Debug for LabelFont {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LabelFont").finish_non_exhaustive()
    }
}

/// One glyph of a single-line run: its outline with the pen at the origin on the baseline
/// (y down), and how far the pen moves after it, kerning included.
pub struct Glyph {
    /// `None` for blanks such as spaces.
    pub path: Option<SkPath>,
    pub advance: f32,
}

/// A single line of text as separate glyphs, for placing along a path.
pub struct Run {
    pub glyphs: Vec<Glyph>,
    pub width: f32,
    /// Distance from the baseline to the middle of the em box (positive is up).
    pub middle: f32,
}

/// A laid-out label: its outline with the box's top-left corner at the origin.
pub struct Laid {
    pub path: SkPath,
    pub width: f32,
    pub height: f32,
}

impl LabelFont {
    /// The underlying font, for glyph ranges.
    pub const fn arc(&self) -> &FontArc {
        &self.0
    }

    pub fn bundled() -> Self {
        Self(FontArc::try_from_slice(BUNDLED).expect("bundled font parses"))
    }

    pub fn load(path: &Path) -> Result<Self, FontError> {
        let shown = path.display().to_string();
        let bytes = std::fs::read(path)
            .map_err(|source| FontError::Read { path: shown.clone(), source })?;
        let font = FontArc::try_from_vec(bytes)
            .map_err(|e| FontError::Invalid { path: shown.clone(), message: e.to_string() })?;
        font.units_per_em()
            .ok_or_else(|| FontError::Invalid { path: shown, message: "no units per em".into() })?;
        Ok(Self(font))
    }

    /// Lay `text` out at `size` px, wrapping at spaces past `max_width` px; lines centred.
    /// `None` for text with no visible glyphs.
    pub fn layout(&self, text: &str, size: f32, max_width: f32) -> Option<Laid> {
        let font = &self.0;
        let scale = size / font.units_per_em()?;
        let lines = self.wrap(text, scale, max_width);
        let width = lines.iter().map(|(_, w)| *w).fold(0.0, f32::max);
        let line_height = LINE_HEIGHT * size;
        // Centre the em box of each line within its line height.
        let ascent = font.ascent_unscaled() * scale;
        let descent = font.descent_unscaled() * scale;
        let lead = (line_height - (ascent - descent)) / 2.0;

        let mut builder = PathBuilder::new();
        #[expect(clippy::cast_precision_loss, reason = "a handful of lines")]
        for (n, (line, line_width)) in lines.iter().enumerate() {
            let baseline = (n as f32).mul_add(line_height, lead + ascent);
            let mut pen = (width - line_width) / 2.0;
            let mut previous: Option<GlyphId> = None;
            for c in line.chars() {
                let id = font.glyph_id(c);
                if let Some(prev) = previous {
                    pen = f32::mul_add(font.kern_unscaled(prev, id), scale, pen);
                }
                if let Some(outline) = font.outline(id) {
                    push_outline(&mut builder, &outline.curves, pen, baseline, scale);
                }
                pen = f32::mul_add(font.h_advance_unscaled(id), scale, pen);
                previous = Some(id);
            }
        }
        #[expect(clippy::cast_precision_loss, reason = "a handful of lines")]
        let height = lines.len() as f32 * line_height;
        Some(Laid { path: builder.finish()?, width, height })
    }

    /// `text` on one line as individual glyphs; `None` when nothing would be visible.
    pub fn run(&self, text: &str, size: f32) -> Option<Run> {
        let font = &self.0;
        let scale = size / font.units_per_em()?;
        let ids: Vec<GlyphId> = text.chars().map(|c| font.glyph_id(c)).collect();
        let glyphs: Vec<Glyph> = ids
            .iter()
            .enumerate()
            .map(|(i, &id)| {
                let kern = ids.get(i + 1).map_or(0.0, |&next| font.kern_unscaled(id, next));
                let path = font.outline(id).and_then(|outline| {
                    let mut builder = PathBuilder::new();
                    push_outline(&mut builder, &outline.curves, 0.0, 0.0, scale);
                    builder.finish()
                });
                Glyph { path, advance: (font.h_advance_unscaled(id) + kern) * scale }
            })
            .collect();
        glyphs.iter().any(|g| g.path.is_some()).then_some(())?;
        let width = glyphs.iter().map(|g| g.advance).sum();
        let middle = (font.ascent_unscaled() + font.descent_unscaled()) * scale / 2.0;
        Some(Run { glyphs, width, middle })
    }

    fn advance(&self, text: &str, scale: f32) -> f32 {
        let font = &self.0;
        let mut width = 0.0;
        let mut previous: Option<GlyphId> = None;
        for c in text.chars() {
            let id = font.glyph_id(c);
            if let Some(prev) = previous {
                width += font.kern_unscaled(prev, id);
            }
            width += font.h_advance_unscaled(id);
            previous = Some(id);
        }
        width * scale
    }

    /// Greedy wrapping at spaces; a single word wider than `max_width` keeps its own line.
    fn wrap(&self, text: &str, scale: f32, max_width: f32) -> Vec<(String, f32)> {
        let mut lines: Vec<(String, f32)> = Vec::new();
        for paragraph in text.split('\n') {
            let mut line = String::new();
            for word in paragraph.split_whitespace() {
                let candidate =
                    if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
                if !line.is_empty() && self.advance(&candidate, scale) > max_width {
                    let width = self.advance(&line, scale);
                    lines.push((std::mem::replace(&mut line, word.to_owned()), width));
                } else {
                    line = candidate;
                }
            }
            if !line.is_empty() {
                let width = self.advance(&line, scale);
                lines.push((line, width));
            }
        }
        lines
    }
}

/// Font units (y up, origin on the baseline) to pixels (y down) at the pen position.
fn push_outline(builder: &mut PathBuilder, curves: &[OutlineCurve], x: f32, y: f32, scale: f32) {
    let px = |p: ab_glyph::Point| (p.x.mul_add(scale, x), (-p.y).mul_add(scale, y));
    let mut last: Option<ab_glyph::Point> = None;
    for curve in curves {
        let start = match curve {
            OutlineCurve::Line(a, _) | OutlineCurve::Quad(a, _, _) | OutlineCurve::Cubic(a, ..) => {
                *a
            }
        };
        // A curve that does not continue the previous one starts a new contour.
        if last != Some(start) {
            if last.is_some() {
                builder.close();
            }
            let (sx, sy) = px(start);
            builder.move_to(sx, sy);
        }
        last = Some(match curve {
            OutlineCurve::Line(_, b) => {
                let (bx, by) = px(*b);
                builder.line_to(bx, by);
                *b
            }
            OutlineCurve::Quad(_, c, b) => {
                let ((cx, cy), (bx, by)) = (px(*c), px(*b));
                builder.quad_to(cx, cy, bx, by);
                *b
            }
            OutlineCurve::Cubic(_, c1, c2, b) => {
                let ((ax, ay), (cx, cy), (bx, by)) = (px(*c1), px(*c2), px(*b));
                builder.cubic_to(ax, ay, cx, cy, bx, by);
                *b
            }
        });
    }
    if last.is_some() {
        builder.close();
    }
}

#[cfg(test)]
mod tests;
