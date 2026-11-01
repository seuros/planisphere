//! `MapLibre` glyph ranges (`/fonts/{fontstack}/{start}-{end}.pbf`) from the label font, so
//! clients can draw text without a font CDN. One font serves every fontstack name.
//!
//! Glyphs are signed distance fields made the way `MapLibre`'s `TinySDF` makes them (24 px
//! em, 3 px buffer, radius 8, cutoff 0.25: alpha 192 is the outline), with metrics in the
//! convention `MapLibre` applies to its own `TinySDF` glyphs.

use ab_glyph::{Font as _, FontArc, Glyph, GlyphId, PxScale, ScaleFont as _, point};

/// Em size the glyphs are rendered at; `MapLibre` scales from it.
const SIZE: f32 = 24.0;
const BUFFER: usize = 3;
const RADIUS: f64 = 8.0;
const CUTOFF: f64 = 0.25;
/// `MapLibre` shifts `TinySDF` glyphs up by this much to line them up with server glyphs.
const TOP_ADJUSTMENT: i32 = 27;
const INF: f64 = 1e20;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RangeError {
    #[error(
        "glyph range must be START-END with START a multiple of 256 and END = START + 255, up to 65535"
    )]
    Invalid,
}

/// `start` of a valid `"{start}-{end}"` range.
pub fn parse_range(range: &str) -> Result<u32, RangeError> {
    let (start, end) = range.split_once('-').ok_or(RangeError::Invalid)?;
    let (start, end): (u32, u32) = (
        start.parse().map_err(|_| RangeError::Invalid)?,
        end.parse().map_err(|_| RangeError::Invalid)?,
    );
    (start % 256 == 0 && end == start + 255 && end <= 0xFFFF)
        .then_some(start)
        .ok_or(RangeError::Invalid)
}

/// One glyph: its SDF (`(width + 6) x (height + 6)` bytes, absent for blanks) and metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdfGlyph {
    pub id: u32,
    pub bitmap: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    pub advance: u32,
}

/// Every codepoint of the range the font has a glyph for.
pub fn range(font: &FontArc, start: u32) -> Vec<SdfGlyph> {
    let units = font.units_per_em().unwrap_or(1000.0);
    let height = font.ascent_unscaled() - font.descent_unscaled();
    // ab_glyph scales by ascent - descent; this makes 1 em = SIZE px.
    let scale = PxScale::from(SIZE * height / units);
    let scaled = font.as_scaled(scale);
    (start..=start + 255)
        .filter_map(char::from_u32)
        .filter_map(|c| {
            let id = font.glyph_id(c);
            (id != GlyphId(0)).then(|| sdf_glyph(font, &scaled, c, id, scale))
        })
        .collect()
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "pixel metrics")]
fn sdf_glyph(
    font: &FontArc,
    scaled: &ab_glyph::PxScaleFont<&FontArc>,
    c: char,
    id: GlyphId,
    scale: PxScale,
) -> SdfGlyph {
    let advance = scaled.h_advance(id).round() as u32;
    let glyph = Glyph { id, scale, position: point(0.0, 0.0) };
    let Some(outlined) = font.outline_glyph(glyph) else {
        return SdfGlyph {
            id: c as u32,
            bitmap: Vec::new(),
            width: 0,
            height: 0,
            left: 0,
            top: 0,
            advance,
        };
    };
    let bounds = outlined.px_bounds();
    let (w, h) = (bounds.width() as usize, bounds.height() as usize);
    let mut coverage = vec![0.0_f64; w * h];
    outlined.draw(|x, y, c| {
        if let Some(cell) = coverage.get_mut(y as usize * w + x as usize) {
            *cell = f64::from(c.clamp(0.0, 1.0));
        }
    });
    SdfGlyph {
        id: c as u32,
        bitmap: sdf(&coverage, w, h),
        width: w as u32,
        height: h as u32,
        left: bounds.min.x as i32,
        top: -(bounds.min.y as i32) - TOP_ADJUSTMENT,
        advance,
    }
}

/// `TinySDF`: coverage seeds sub-pixel distances inside and outside the outline, a 2D
/// Euclidean distance transform spreads them, and alpha encodes outside minus inside.
fn sdf(coverage: &[f64], glyph_w: usize, glyph_h: usize) -> Vec<u8> {
    let (grid_w, grid_h) = (glyph_w + 2 * BUFFER, glyph_h + 2 * BUFFER);
    let mut outer = vec![INF; grid_w * grid_h];
    let mut inner = vec![0.0; grid_w * grid_h];
    for y in 0..glyph_h {
        for x in 0..glyph_w {
            let cover = coverage[y * glyph_w + x];
            if cover == 0.0 {
                continue;
            }
            let j = (y + BUFFER) * grid_w + x + BUFFER;
            if cover >= 1.0 {
                outer[j] = 0.0;
                inner[j] = INF;
            } else {
                let d = 0.5 - cover;
                outer[j] = if d > 0.0 { d * d } else { 0.0 };
                inner[j] = if d < 0.0 { d * d } else { 0.0 };
            }
        }
    }
    let longest = grid_w.max(grid_h);
    let mut scratch =
        Scratch { f: vec![0.0; longest], v: vec![0; longest], z: vec![0.0; longest + 1] };
    edt(&mut outer, (0, 0, grid_w, grid_h), grid_w, &mut scratch);
    edt(&mut inner, (BUFFER, BUFFER, glyph_w, glyph_h), grid_w, &mut scratch);
    outer
        .iter()
        .zip(&inner)
        .map(|(o, i)| {
            let d = o.sqrt() - i.sqrt();
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped")]
            let value =
                255.0f64.mul_add(-(d / RADIUS + CUTOFF), 255.0).round().clamp(0.0, 255.0) as u8;
            value
        })
        .collect()
}

struct Scratch {
    f: Vec<f64>,
    v: Vec<usize>,
    z: Vec<f64>,
}

/// Felzenszwalb–Huttenlocher squared distance transform over a sub-rectangle, columns then
/// rows.
fn edt(
    grid: &mut [f64],
    (x0, y0, width, height): (usize, usize, usize, usize),
    stride: usize,
    s: &mut Scratch,
) {
    for x in x0..x0 + width {
        edt_1d(grid, y0 * stride + x, stride, height, s);
    }
    for y in y0..y0 + height {
        edt_1d(grid, y * stride + x0, 1, width, s);
    }
}

/// A line-for-line port of `TinySDF`'s `edt1d`, including how its `do … while` lets the
/// hull index reach -1 and overwrite the first boundary.
#[expect(
    clippy::cast_precision_loss,
    clippy::while_float,
    clippy::cast_sign_loss,
    reason = "glyph-sized indices, k is never negative where it indexes; hull boundaries are floats"
)]
fn edt_1d(grid: &mut [f64], offset: usize, step: usize, length: usize, s: &mut Scratch) {
    if length == 0 {
        return;
    }
    s.v[0] = 0;
    s.z[0] = -INF;
    s.z[1] = INF;
    s.f[0] = grid[offset];
    let mut k: isize = 0;
    for q in 1..length {
        s.f[q] = grid[offset + q * step];
        let qf = q as f64;
        let mut at;
        loop {
            let r = s.v[k as usize];
            let rf = r as f64;
            at = rf.mul_add(-rf, qf.mul_add(qf, s.f[q] - s.f[r])) / (qf - rf) / 2.0;
            if at <= s.z[k as usize] {
                k -= 1;
                if k > -1 {
                    continue;
                }
            }
            break;
        }
        k += 1;
        s.v[k as usize] = q;
        s.z[k as usize] = at;
        s.z[k as usize + 1] = INF;
    }
    let mut k = 0usize;
    for q in 0..length {
        while s.z[k + 1] < q as f64 {
            k += 1;
        }
        let r = s.v[k];
        let qr = q as f64 - r as f64;
        grid[offset + q * step] = qr.mul_add(qr, s.f[r]);
    }
}

/// The `glyphs` protobuf `MapLibre` reads: one fontstack, one range.
pub fn encode(fontstack: &str, start: u32, glyphs: &[SdfGlyph]) -> Vec<u8> {
    let mut stack = Vec::new();
    bytes(&mut stack, 1, fontstack.as_bytes());
    bytes(&mut stack, 2, format!("{start}-{}", start + 255).as_bytes());
    for g in glyphs {
        let mut m = Vec::new();
        uint(&mut m, 1, u64::from(g.id));
        if !g.bitmap.is_empty() {
            bytes(&mut m, 2, &g.bitmap);
        }
        uint(&mut m, 3, u64::from(g.width));
        uint(&mut m, 4, u64::from(g.height));
        sint(&mut m, 5, g.left);
        sint(&mut m, 6, g.top);
        uint(&mut m, 7, u64::from(g.advance));
        bytes(&mut stack, 3, &m);
    }
    let mut out = Vec::new();
    bytes(&mut out, 1, &stack);
    out
}

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        #[expect(clippy::cast_possible_truncation, reason = "low seven bits")]
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    #[expect(clippy::cast_possible_truncation, reason = "below 0x80")]
    out.push(value as u8);
}

fn uint(out: &mut Vec<u8>, field: u64, value: u64) {
    varint(out, field << 3);
    varint(out, value);
}

fn sint(out: &mut Vec<u8>, field: u64, value: i32) {
    #[expect(clippy::cast_sign_loss, reason = "zigzag encoding")]
    let zigzag = ((value << 1) ^ (value >> 31)) as u32;
    uint(out, field, u64::from(zigzag));
}

fn bytes(out: &mut Vec<u8>, field: u64, data: &[u8]) {
    varint(out, (field << 3) | 2);
    varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

#[cfg(test)]
mod tests;
