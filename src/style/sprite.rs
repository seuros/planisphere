//! `MapLibre` sprites: `<base>.json` (name → rectangle in the sheet) and `<base>.png`.
//! Loaded once with the style; icons are cut out up front.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;
use tiny_skia::{IntRect, Pixmap, PremultipliedColorU8};

use super::Color;

/// SDF icons (tiny-sdf encoding): alpha 192 is the edge, 8 px of distance either side.
const SDF_EDGE: f32 = 191.25;
const SDF_PER_PX: f32 = 255.0 / 16.0;

#[derive(Debug, thiserror::Error)]
pub enum SpriteError {
    #[error("reading sprite {path}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("sprite index {path} is not valid JSON: {message}")]
    Index { path: String, message: String },
    #[error("sprite sheet {path} is not a usable PNG: {message}")]
    Sheet { path: String, message: String },
    #[error("sprite icon {name:?} lies outside the sheet")]
    Bounds { name: String },
}

#[derive(Deserialize)]
struct Entry {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    #[serde(rename = "pixelRatio", default = "one")]
    pixel_ratio: f32,
    #[serde(default)]
    sdf: bool,
}

const fn one() -> f32 {
    1.0
}

#[derive(Debug)]
pub struct Icon {
    /// Premultiplied; for SDF icons, white with the decoded coverage as alpha.
    pub pixmap: Pixmap,
    pub pixel_ratio: f32,
    pub sdf: bool,
}

impl Icon {
    /// The icon to draw: as is, or for SDF icons filled with `color`.
    pub fn painted(&self, color: Color) -> Option<Pixmap> {
        if !self.sdf {
            return Some(self.pixmap.clone());
        }
        let mut out = self.pixmap.clone();
        let c = color.to_skia().to_color_u8();
        for px in out.pixels_mut() {
            let a = f32::from(px.alpha()) / 255.0 * f32::from(c.alpha());
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "0..=255")]
            let scale = |v: u8| (f32::from(v) * a / 255.0).round() as u8;
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "0..=255")]
            let alpha = a.round() as u8;
            *px = PremultipliedColorU8::from_rgba(
                scale(c.red()),
                scale(c.green()),
                scale(c.blue()),
                alpha,
            )?;
        }
        Some(out)
    }
}

#[derive(Debug)]
pub struct Sprite {
    icons: HashMap<String, Arc<Icon>>,
    /// Hash of index and sheet: reloads compare sprites by content.
    digest: u64,
}

impl PartialEq for Sprite {
    fn eq(&self, other: &Self) -> bool {
        self.digest == other.digest
    }
}

impl Sprite {
    /// `<base>.json` and `<base>.png`.
    pub fn load(base: &Path) -> Result<Self, SpriteError> {
        let path = |ext: &str| {
            base.with_file_name(format!(
                "{}.{ext}",
                base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            ))
        };
        let (index_path, sheet_path) = (path("json"), path("png"));
        let read = |p: &Path| {
            std::fs::read(p)
                .map_err(|source| SpriteError::Read { path: p.display().to_string(), source })
        };
        let (index, sheet) = (read(&index_path)?, read(&sheet_path)?);
        Self::parse(&index, &sheet).map_err(|e| match e {
            SpriteError::Index { message, .. } => {
                SpriteError::Index { path: index_path.display().to_string(), message }
            }
            SpriteError::Sheet { message, .. } => {
                SpriteError::Sheet { path: sheet_path.display().to_string(), message }
            }
            other => other,
        })
    }

    pub fn parse(index: &[u8], sheet: &[u8]) -> Result<Self, SpriteError> {
        let entries: HashMap<String, Entry> = serde_json::from_slice(index)
            .map_err(|e| SpriteError::Index { path: String::new(), message: e.to_string() })?;
        let sheet = decode_png(sheet)
            .map_err(|message| SpriteError::Sheet { path: String::new(), message })?;
        let mut icons = HashMap::new();
        for (name, e) in entries {
            let rect = IntRect::from_xywh(
                i32::try_from(e.x).unwrap_or(i32::MAX),
                i32::try_from(e.y).unwrap_or(i32::MAX),
                e.width,
                e.height,
            );
            let mut pixmap = rect
                .filter(|r| r.right() <= i32::try_from(sheet.width()).unwrap_or(0))
                .filter(|r| r.bottom() <= i32::try_from(sheet.height()).unwrap_or(0))
                .and_then(|r| sheet.clone_rect(r))
                .ok_or_else(|| SpriteError::Bounds { name: name.clone() })?;
            if e.sdf {
                sdf_to_coverage(&mut pixmap);
            }
            let pixel_ratio = if e.pixel_ratio > 0.0 { e.pixel_ratio } else { 1.0 };
            icons.insert(name, Arc::new(Icon { pixmap, pixel_ratio, sdf: e.sdf }));
        }
        let mut material = index.to_vec();
        material.extend_from_slice(sheet.data());
        Ok(Self { icons, digest: xxhash_rust::xxh3::xxh3_64(&material) })
    }

    pub fn get(&self, name: &str) -> Option<&Arc<Icon>> {
        self.icons.get(name)
    }
}

/// Distance field in the alpha channel → white with antialiased coverage.
fn sdf_to_coverage(pixmap: &mut Pixmap) {
    for px in pixmap.pixels_mut() {
        let coverage = ((f32::from(px.alpha()) - SDF_EDGE) / SDF_PER_PX + 0.5).clamp(0.0, 1.0);
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "0..=255")]
        let a = (coverage * 255.0).round() as u8;
        *px = PremultipliedColorU8::from_rgba(a, a, a, a)
            .unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
}

/// Any PNG colour type to a premultiplied pixmap.
fn decode_png(bytes: &[u8]) -> Result<Pixmap, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("image too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(info.buffer_size());
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::GrayscaleAlpha => {
            buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
        }
        other => return Err(format!("unexpected decoded colour type {other:?}")),
    };
    let premultiplied: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| {
            #[expect(clippy::cast_possible_truncation, reason = "product / 255 fits u8")]
            let m = |v: u8| ((u16::from(v) * u16::from(a) + 127) / 255) as u8;
            [m(r), m(g), m(b), a]
        })
        .collect();
    let size = tiny_skia::IntSize::from_wh(info.width, info.height).ok_or("empty image")?;
    Pixmap::from_vec(premultiplied, size).ok_or_else(|| "pixel data does not match the size".into())
}

#[cfg(test)]
pub mod test_support;
#[cfg(test)]
mod tests;
