//! A two-icon sprite built in memory: `square` (opaque red, 12x12) and `dot` (an SDF disc
//! of radius 4 in a 12x12 cell, tiny-sdf encoding).

use std::sync::Arc;

use super::Sprite;

pub const INDEX: &str = r#"{
  "square": {"x": 0, "y": 0, "width": 12, "height": 12, "pixelRatio": 1},
  "dot": {"x": 12, "y": 0, "width": 12, "height": 12, "pixelRatio": 1, "sdf": true}
}"#;

pub fn sheet() -> Vec<u8> {
    let mut rgba = vec![0u8; 24 * 12 * 4];
    for y in 0..12 {
        for x in 0..24 {
            let i = (y * 24 + x) * 4;
            if x < 12 {
                rgba[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
            } else {
                #[expect(clippy::cast_precision_loss, reason = "tiny coordinates")]
                let d = ((x as f32 - 17.5).hypot(y as f32 - 5.5)) - 4.0;
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "clamped"
                )]
                let a = (255.0 * (1.0 - (d / 8.0 + 0.25))).clamp(0.0, 255.0) as u8;
                rgba[i..i + 4].copy_from_slice(&[0, 0, 0, a]);
            }
        }
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 24, 12);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("header");
    writer.write_image_data(&rgba).expect("pixels");
    writer.finish().expect("finish");
    out
}

pub fn sprite() -> Arc<Sprite> {
    Arc::new(Sprite::parse(INDEX.as_bytes(), &sheet()).expect("test sprite"))
}

/// Write `sprite.json` and `sprite.png` into `dir`, beside a style file.
pub fn write_sprite(dir: &std::path::Path) {
    std::fs::write(dir.join("sprite.json"), INDEX).expect("index");
    std::fs::write(dir.join("sprite.png"), sheet()).expect("sheet");
}
