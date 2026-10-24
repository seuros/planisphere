//! Tests for [`sprite`](super).

use super::test_support::{INDEX, sheet, sprite};
use super::*;

#[test]
fn cuts_icons_out_of_the_sheet() {
    let sprite = sprite();
    let square = sprite.get("square").expect("square");
    assert_eq!((square.pixmap.width(), square.pixmap.height(), square.sdf), (12, 12, false));
    let p = square.pixmap.pixel(6, 6).expect("pixel");
    assert_eq!((p.red(), p.green(), p.alpha()), (255, 0, 255));
    assert!(sprite.get("missing").is_none());
}

#[test]
fn sdf_icons_decode_to_coverage_and_take_a_colour() {
    let dot = sprite().get("dot").cloned().expect("dot");
    assert!(dot.sdf);
    assert_eq!(dot.pixmap.pixel(5, 5).expect("centre").alpha(), 255, "inside the disc");
    assert_eq!(dot.pixmap.pixel(0, 0).expect("corner").alpha(), 0, "outside the disc");
    let painted = dot.painted(Color::rgb(0, 0, 200)).expect("tinted");
    let centre = painted.pixel(5, 5).expect("centre").demultiply();
    assert_eq!((centre.red(), centre.blue(), centre.alpha()), (0, 200, 255));
}

#[test]
fn rejects_broken_sprites() {
    assert!(matches!(Sprite::parse(b"nope", &sheet()), Err(SpriteError::Index { .. })));
    assert!(matches!(
        Sprite::parse(INDEX.as_bytes(), b"not a png"),
        Err(SpriteError::Sheet { .. })
    ));
    let outside = r#"{"far": {"x": 20, "y": 0, "width": 12, "height": 12}}"#;
    assert!(
        matches!(Sprite::parse(outside.as_bytes(), &sheet()), Err(SpriteError::Bounds { name }) if name == "far")
    );
}

#[test]
fn sprites_compare_by_content() {
    assert_eq!(*sprite(), *sprite());
    let other = Sprite::parse(
        r#"{"square": {"x": 0, "y": 0, "width": 6, "height": 6}}"#.as_bytes(),
        &sheet(),
    )
    .expect("sprite");
    assert_ne!(*sprite(), other);
}

#[test]
fn loads_index_and_sheet_beside_a_base_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    super::test_support::write_sprite(dir.path());
    let sprite = Sprite::load(&dir.path().join("sprite")).expect("loads");
    assert!(sprite.get("dot").is_some());
    let missing = Sprite::load(&dir.path().join("nothing")).unwrap_err();
    assert!(
        matches!(missing, SpriteError::Read { ref path, .. } if path.ends_with("nothing.json")),
        "{missing}"
    );
}
