//! Tests for [`text`](super).

use super::*;

#[test]
fn lays_out_one_line_within_its_box() {
    let font = LabelFont::bundled();
    let short = font.layout("Paris", 16.0, 160.0).expect("glyphs");
    let long = font.layout("Paris Paris", 16.0, 400.0).expect("glyphs");
    assert!(short.width > 30.0 && long.width > short.width * 1.8, "{} {}", short.width, long.width);
    assert!(16.0f32.mul_add(-LINE_HEIGHT, short.height).abs() < 0.01);
    let bounds = short.path.bounds();
    assert!(bounds.left() >= -1.0 && bounds.right() <= short.width + 1.0);
    assert!(bounds.top() >= 0.0 && bounds.bottom() <= short.height);
}

#[test]
fn wraps_at_spaces_past_max_width() {
    let font = LabelFont::bundled();
    let laid = font.layout("Saint Petersburg Oblast", 16.0, 80.0).expect("glyphs");
    assert!(
        48.0f32.mul_add(-LINE_HEIGHT, laid.height).abs() < 0.01,
        "three lines: {}",
        laid.height
    );
    // A single word never breaks, even when wider than the limit.
    let word = font.layout("Llanfairpwllgwyngyll", 16.0, 20.0).expect("glyphs");
    assert!(16.0f32.mul_add(-LINE_HEIGHT, word.height).abs() < 0.01);
}

#[test]
fn blank_text_has_no_path() {
    assert!(LabelFont::bundled().layout("   ", 16.0, 100.0).is_none());
}

#[test]
fn rejects_files_that_are_not_fonts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("font.ttf");
    std::fs::write(&path, b"not a font").expect("write");
    assert!(matches!(LabelFont::load(&path), Err(FontError::Invalid { .. })));
    assert!(matches!(
        LabelFont::load(&dir.path().join("missing.ttf")),
        Err(FontError::Read { .. })
    ));
}
