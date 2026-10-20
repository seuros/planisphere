use super::*;

#[test]
fn parses_css_colours() {
    let cases: &[(&str, Option<Color>)] = &[
        ("#fff", Some(Color::WHITE)),
        ("#000000", Some(Color::BLACK)),
        ("#ff000080", Some(Color { a: 128.0 / 255.0, ..Color::rgb(255, 0, 0) })),
        ("#f008", Some(Color { a: 136.0 / 255.0, ..Color::rgb(255, 0, 0) })),
        ("rgb(0, 0, 255)", Some(Color::rgb(0, 0, 255))),
        ("RGBA(255,255,255,0.5)", Some(Color { a: 0.5, ..Color::WHITE })),
        ("Grey", Some(Color::rgb(128, 128, 128))),
        ("transparent", Some(Color::TRANSPARENT)),
        ("#ggg", None),
        ("#ffff0", None),
        ("rgb(300, 0, 0)", None),
        ("rgba(0,0,0,2)", None),
        ("chartreuse-ish", None),
    ];
    for (text, expected) in cases {
        assert_eq!(Color::parse(text), *expected, "{text:?}");
    }
}

#[test]
fn interpolates_and_applies_opacity() {
    let mid = Color::BLACK.lerp(Color::WHITE, 0.5);
    assert!((mid.r - 0.5).abs() < 1e-6 && (mid.a - 1.0).abs() < 1e-6);
    assert!((Color::WHITE.with_opacity(0.25).a - 0.25).abs() < 1e-6);
    assert!((Color::WHITE.with_opacity(7.0).a - 1.0).abs() < 1e-6, "opacity clamps");
}
