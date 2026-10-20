//! Image encodings for `GetMap`: PNG (RGBA), PNG8 (palette) and JPEG.

use std::collections::HashMap;

use tiny_skia::Pixmap;

use super::ImageFormat;
use super::draw::DrawError;

/// JPEG quality: maps are flat colours and sharp edges, where low quality rings visibly.
const JPEG_QUALITY: u8 = 85;
/// `NeuQuant` sampling factor (1 = best, 30 = fastest).
const QUANT_SAMPLE: i32 = 10;

pub fn encode(pixmap: &Pixmap, format: ImageFormat) -> Result<Vec<u8>, DrawError> {
    let fail = |e: &dyn std::fmt::Display| DrawError::Encode(e.to_string());
    match format {
        ImageFormat::Png => pixmap.encode_png().map_err(|e| fail(&e)),
        ImageFormat::Png8 => png8(pixmap).map_err(|e| fail(&e)),
        ImageFormat::Jpeg => {
            let (width, height) = (
                u16::try_from(pixmap.width()).map_err(|e| fail(&e))?,
                u16::try_from(pixmap.height()).map_err(|e| fail(&e))?,
            );
            let mut out = Vec::new();
            // The pixmap is opaque for JPEG (no TRANSPARENT), so premultiplied == straight.
            jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY)
                .encode(pixmap.data(), width, height, jpeg_encoder::ColorType::Rgba)
                .map_err(|e| fail(&e))?;
            Ok(out)
        }
    }
}

/// Straight (not premultiplied) RGBA bytes.
fn straight_rgba(pixmap: &Pixmap) -> Vec<u8> {
    pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect()
}

fn png8(pixmap: &Pixmap) -> Result<Vec<u8>, png::EncodingError> {
    let rgba = straight_rgba(pixmap);
    let (palette, indices) = exact_palette(&rgba).unwrap_or_else(|| quantise(&rgba));
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, pixmap.width(), pixmap.height());
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_palette(palette.iter().flat_map(|c| [c[0], c[1], c[2]]).collect::<Vec<_>>());
    // tRNS may stop after the last translucent entry; opaque maps omit it entirely.
    if let Some(last) = palette.iter().rposition(|c| c[3] < 255) {
        encoder.set_trns(palette[..=last].iter().map(|c| c[3]).collect::<Vec<_>>());
    }
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&indices)?;
    writer.finish()?;
    Ok(out)
}

/// Lossless palette when the image has at most 256 distinct colours (typical for maps).
fn exact_palette(rgba: &[u8]) -> Option<(Vec<[u8; 4]>, Vec<u8>)> {
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut index: HashMap<[u8; 4], u8> = HashMap::new();
    let mut indices = Vec::with_capacity(rgba.len() / 4);
    for &colour in rgba.as_chunks::<4>().0 {
        let i = if let Some(i) = index.get(&colour) {
            *i
        } else {
            let i = u8::try_from(palette.len()).ok()?;
            palette.push(colour);
            index.insert(colour, i);
            i
        };
        indices.push(i);
    }
    Some((palette, indices))
}

fn quantise(rgba: &[u8]) -> (Vec<[u8; 4]>, Vec<u8>) {
    let quant = color_quant::NeuQuant::new(QUANT_SAMPLE, 256, rgba);
    let palette = quant.color_map_rgba().as_chunks::<4>().0.to_vec();
    let indices = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| u8::try_from(quant.index_of(px)).unwrap_or(u8::MAX))
        .collect();
    (palette, indices)
}

#[cfg(test)]
mod tests;
