//! Tests for [`glyphs`](super).

use super::*;
use crate::render::text::LabelFont;

#[test]
fn ranges_are_256_aligned_blocks() {
    assert_eq!(parse_range("0-255"), Ok(0));
    assert_eq!(parse_range("8192-8447"), Ok(8192));
    for bad in ["1-256", "0-300", "65536-65791", "abc", "0-", "-255", "256"] {
        assert_eq!(parse_range(bad), Err(RangeError::Invalid), "{bad}");
    }
}

#[test]
fn latin_range_has_letters_and_blanks_but_no_controls() {
    let glyphs = range(LabelFont::bundled().arc(), 0);
    let by_id = |id: u32| glyphs.iter().find(|g| g.id == id);
    assert!(by_id(0x07).is_none(), "control characters have no glyph");
    let space = by_id(u32::from(' ')).expect("space");
    assert!(space.bitmap.is_empty() && space.width == 0 && space.advance > 0);
    let a = by_id(u32::from('A')).expect("A");
    assert_eq!(a.bitmap.len(), ((a.width + 6) * (a.height + 6)) as usize);
    assert!((14..=19).contains(&a.height), "cap height at 24 px: {}", a.height);
    assert!(a.top < 0, "top is relative to MapLibre's baseline convention: {}", a.top);
    assert!(by_id(u32::from('é')).is_some(), "Latin-1 accents");
}

#[test]
fn distance_field_matches_tinysdf_at_the_outline() {
    // A 3-pixel-wide solid bar, 4 tall, with half-covered pixels either side of it.
    let (w, h) = (5, 4);
    let coverage: Vec<f64> = (0..w * h)
        .map(|i| match i % w {
            0 | 4 => 0.5,
            _ => 1.0,
        })
        .collect();
    let field = sdf(&coverage, w, h);
    let grid_w = w + 2 * BUFFER;
    let at = |x: usize, y: usize| field[(y + BUFFER) * grid_w + x + BUFFER];
    // Half coverage is the outline itself: 255 - 255 * (0 / 8 + 0.25).
    assert_eq!(at(0, 1), 191);
    assert_eq!(at(4, 2), 191);
    // A pixel outside, 1 px from the outline: 255 - 255 * (1 / 8 + 0.25) = 159.4.
    assert_eq!(field[(1 + BUFFER) * grid_w + BUFFER - 1], 159);
    assert!(at(2, 1) > 191, "inside the bar");
    // The grid corner is sqrt(3² + 3²) px from the nearest outline pixel:
    // 255 - 255 * (4.243 / 8 + 0.25) = 56.
    assert_eq!(field[0], 56);
}

#[test]
fn encodes_the_glyphs_protobuf() {
    let glyph = SdfGlyph {
        id: 65,
        bitmap: vec![9, 9],
        width: 1,
        height: 1,
        left: -1,
        top: -27,
        advance: 12,
    };
    let bytes = encode("Noto", 0, &[glyph]);
    let message: Vec<u8> = [
        vec![0x08, 65],         // id
        vec![0x12, 2, 9, 9],    // bitmap
        vec![0x18, 1, 0x20, 1], // width, height
        vec![0x28, 1],          // left -1, zigzag 1
        vec![0x30, 53],         // top -27, zigzag 53
        vec![0x38, 12],         // advance
    ]
    .concat();
    let mut stack = vec![0x0a, 4];
    stack.extend_from_slice(b"Noto");
    stack.extend_from_slice(&[0x12, 5]);
    stack.extend_from_slice(b"0-255");
    stack.push(0x1a);
    stack.push(u8::try_from(message.len()).expect("small"));
    stack.extend_from_slice(&message);
    let mut expected = vec![0x0a, u8::try_from(stack.len()).expect("small")];
    expected.extend_from_slice(&stack);
    assert_eq!(bytes, expected);
}
