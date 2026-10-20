//! Tests for [`encode`](super).

use tiny_skia::{Color, Paint, PathBuilder, Transform};

use super::*;

fn map(colours: usize) -> Pixmap {
    let mut pixmap = Pixmap::new(64, 32).expect("pixmap");
    pixmap.fill(Color::from_rgba8(255, 255, 255, 255));
    for i in 0..colours {
        let mut paint = Paint::default();
        #[expect(clippy::cast_possible_truncation, reason = "test colours < 256")]
        paint.set_color_rgba8(i as u8, 0, 128, 255);
        #[expect(clippy::cast_precision_loss, reason = "small")]
        let (x, y) = ((i % 64) as f32, (i / 64) as f32 * 8.0);
        let rect = tiny_skia::Rect::from_xywh(x, y, 1.0, 8.0).expect("rect");
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
    pixmap
}

fn decode_png(bytes: &[u8]) -> (png::ColorType, Vec<u8>) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().expect("png");
    let mut buf = vec![0; reader.output_buffer_size().expect("size")];
    let info = reader.next_frame(&mut buf).expect("frame");
    (info.color_type, buf)
}

#[test]
fn png8_is_lossless_up_to_256_colours() {
    let pixmap = map(100);
    let bytes = encode(&pixmap, ImageFormat::Png8).expect("png8");
    let mut reader = png::Decoder::new(std::io::Cursor::new(&bytes)).read_info().expect("png");
    assert_eq!(reader.info().color_type, png::ColorType::Indexed);
    let palette = reader.info().palette.clone().expect("palette");
    let mut indices = vec![0; reader.output_buffer_size().expect("size")];
    reader.next_frame(&mut indices).expect("frame");
    let rgb: Vec<u8> =
        indices.iter().flat_map(|&i| palette[usize::from(i) * 3..][..3].to_vec()).collect();
    let expected: Vec<u8> =
        straight_rgba(&pixmap).as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    assert_eq!(rgb, expected);
}

#[test]
fn png8_quantises_beyond_256_colours() {
    let mut pixmap = Pixmap::new(64, 64).expect("pixmap");
    for (i, px) in pixmap.pixels_mut().iter_mut().enumerate() {
        #[expect(clippy::cast_possible_truncation, reason = "wraps on purpose")]
        let (r, g) = ((i % 64 * 4) as u8, (i / 64 * 4) as u8);
        *px = tiny_skia::PremultipliedColorU8::from_rgba(r, g, 99, 255).expect("opaque");
    }
    let (colour_type, _) = decode_png(&encode(&pixmap, ImageFormat::Png8).expect("png8"));
    assert_eq!(colour_type, png::ColorType::Indexed);
}

#[test]
fn png8_keeps_transparency() {
    let mut pixmap = Pixmap::new(8, 8).expect("pixmap");
    let mut paint = Paint::default();
    paint.set_color_rgba8(200, 0, 0, 128);
    let dot = PathBuilder::from_circle(4.0, 4.0, 2.0).expect("circle");
    pixmap.fill_path(&dot, &paint, tiny_skia::FillRule::Winding, Transform::identity(), None);
    let bytes = encode(&pixmap, ImageFormat::Png8).expect("png8");
    let reader = png::Decoder::new(std::io::Cursor::new(&bytes)).read_info().expect("png");
    let trns = reader.info().trns.clone().expect("tRNS for a transparent map");
    assert!(trns.contains(&0), "fully transparent background entry");
}

#[test]
fn jpeg_has_the_jfif_signature() {
    let bytes = encode(&map(3), ImageFormat::Jpeg).expect("jpeg");
    assert_eq!(&bytes[..3], &[0xFF, 0xD8, 0xFF]);
    assert_eq!(&bytes[bytes.len() - 2..], &[0xFF, 0xD9]);
}

#[test]
fn format_names_cover_common_spellings() {
    for (value, format) in [
        ("image/png", ImageFormat::Png),
        ("image/png; mode=8bit", ImageFormat::Png8),
        ("image/png8", ImageFormat::Png8),
        ("IMAGE/JPEG", ImageFormat::Jpeg),
        ("image/jpg", ImageFormat::Jpeg),
    ] {
        assert_eq!(ImageFormat::parse(value), Some(format), "{value}");
    }
    assert_eq!(ImageFormat::parse("image/gif"), None);
    assert_eq!(ImageFormat::Png8.content_type(), "image/png");
}
