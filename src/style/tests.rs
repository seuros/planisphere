use std::assert_matches;

use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;

#[test]
fn parses_supported_layers() {
    let style = Style::parse(
        r##"{"version": 8, "sources": {}, "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#eef"}},
            {"id": "hex", "type": "fill", "source": "hexbins", "source-layer": "hexbins",
             "paint": {"fill-color": ["interpolate", ["linear"], ["get", "km"], 0, "#ff0", 6000, "#004"]}},
            {"id": "hidden", "type": "line", "source": "x", "source-layer": "x", "layout": {"visibility": "none"}},
            {"id": "pts", "type": "circle", "source": "cities", "source-layer": "cities", "minzoom": 3,
             "filter": [">", ["get", "pop"], 1000000], "paint": {"circle-radius": 6}}
        ]}"##,
    )
    .expect("valid style");
    assert!(style.background.is_some());
    let ids: Vec<&str> = style.layers.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids, ["hex", "pts"], "background separated, hidden layer skipped");
    assert!((style.layers[1].minzoom - 3.0).abs() < f64::EPSILON);
    assert!(style.layers[1].filter.is_some());
}

#[test]
fn rejects_unsupported_styles() {
    let cases = [
        (r#"{"version": 7, "layers": []}"#, "version"),
        (
            r#"{"version": 8, "layers": [{"id": "s", "type": "symbol", "source": "a", "source-layer": "a"}]}"#,
            "text-field",
        ),
        (
            r#"{"version": 8, "layers": [{"id": "s", "type": "symbol", "source": "a", "source-layer": "a",
            "layout": {"text-field": "x", "icon-image": "pin"}}]}"#,
            "needs a `sprite`",
        ),
        (
            r#"{"version": 8, "layers": [{"id": "s", "type": "symbol", "source": "a", "source-layer": "a",
            "layout": {"text-field": "x", "symbol-placement": "spiral"}}]}"#,
            "symbol-placement",
        ),
        (
            r#"{"version": 8, "layers": [{"id": "s", "type": "symbol", "source": "a", "source-layer": "a",
            "layout": {"text-field": "x", "text-anchor": "middle"}}]}"#,
            "text-anchor",
        ),
        (
            r#"{"version": 8, "layers": [{"id": "f", "type": "fill", "source-layer": "a"}]}"#,
            "source",
        ),
        (
            r#"{"version": 8, "layers": [{"id": "f", "type": "fill", "source": "a", "source-layer": "a",
            "paint": {"fill-color": ["slice", "x", 1]}}]}"#,
            "fill-color",
        ),
    ];
    for (text, needle) in cases {
        let error = Style::parse(text).expect_err(text).to_string();
        assert!(error.contains(needle), "{text}: {error}");
    }
    assert_matches!(Style::parse("nope"), Err(StyleError::Json(_)));
}

#[test]
fn builds_default_style_per_layer() {
    let layers: BTreeMap<String, Layer> = resolve([
        candidate("tiles", "roads", &["integer"; 3], None),
        candidate(
            "tiles",
            "hex",
            &["integer"; 3],
            Some(r#"{"vector_layers": [{"id": "a"}, {"id": "b"}]}"#),
        ),
    ])
    .into_iter()
    .map(|l| (l.id.clone(), l))
    .collect();
    let style = Style::default_for(&layers);
    assert_eq!(style.layers.len(), 9, "3 kinds x (hex:a, hex:b, roads)");
    assert_eq!(style.layers[0].source_layer, "a");
    assert_eq!(style.layers[6].source, "roads");
    assert_eq!(style.unknown_sources(&layers), []);
}

fn symbol_of(layout: &serde_json::Value, paint: &serde_json::Value) -> Symbol {
    let text = serde_json::json!({"version": 8, "layers": [{"id": "s", "type": "symbol",
        "source": "a", "source-layer": "a", "layout": layout, "paint": paint}]})
    .to_string();
    match Style::parse(&text).expect("valid symbol").layers.remove(0).paint {
        Paint::Symbol(symbol) => *symbol,
        other => panic!("expected a symbol, got {other:?}"),
    }
}

#[test]
fn parses_symbol_layers_with_defaults() {
    let symbol =
        symbol_of(&serde_json::json!({"text-field": ["get", "name"]}), &serde_json::json!({}));
    assert_eq!(symbol.anchor, Anchor::Center);
    assert_eq!(symbol.transform, TextTransform::None);
    assert!((symbol.max_width - 10.0).abs() < f64::EPSILON);
    assert!(!symbol.allow_overlap);

    let symbol = symbol_of(
        &serde_json::json!({"text-field": "{name}", "text-anchor": "top-left", "text-offset": [0.5, 1],
            "text-transform": "uppercase", "text-allow-overlap": true, "text-max-width": 6}),
        &serde_json::json!({"text-color": "#333", "text-halo-color": "#fff", "text-halo-width": 1.5}),
    );
    assert_eq!((symbol.anchor, symbol.transform), (Anchor::TopLeft, TextTransform::Uppercase));
    assert_eq!(symbol.offset, [0.5, 1.0]);
    assert!(symbol.allow_overlap);
}

#[test]
fn text_field_templates_become_concatenations() {
    let template = text_field(&serde_json::json!("{name} ({pop})")).expect("template");
    let expected = Expr::parse(&serde_json::json!([
        "concat",
        ["to-string", ["get", "name"]],
        " (",
        ["to-string", ["get", "pop"]],
        ")"
    ]))
    .expect("expr");
    assert_eq!(template, expected);
    assert_eq!(
        text_field(&serde_json::json!("plain")).expect("literal"),
        Expr::parse(&serde_json::json!("plain")).expect("literal")
    );
}

fn icon_style(dir: &std::path::Path, layout: &serde_json::Value) -> Result<Style, StyleError> {
    crate::style::sprite::test_support::write_sprite(dir);
    let text = serde_json::json!({"version": 8, "sprite": "sprite", "layers": [
        {"id": "pins", "type": "symbol", "source": "a", "source-layer": "a", "layout": layout}
    ]})
    .to_string();
    Style::parse_at(&text, Some(dir))
}

#[test]
fn icons_resolve_against_a_sprite_beside_the_style() {
    let dir = tempfile::tempdir().expect("tempdir");
    let style = icon_style(
        dir.path(),
        &serde_json::json!({"icon-image": "square", "icon-anchor": "bottom",
        "icon-offset": [0, -2], "icon-size": 1.5}),
    )
    .expect("icon without text");
    let Paint::Symbol(symbol) = &style.layers[0].paint else { panic!("symbol") };
    assert!(symbol.field.is_none());
    let icon = symbol.icon.as_ref().expect("icon");
    assert_eq!((icon.anchor, icon.offset), (Anchor::Bottom, [0.0, -2.0]));
    assert!(icon.sprite.get("square").is_some());
}

#[test]
fn rejects_unusable_icons() {
    let dir = tempfile::tempdir().expect("tempdir");
    let line = icon_style(
        dir.path(),
        &serde_json::json!({"icon-image": "square", "symbol-placement": "line"}),
    );
    assert!(line.unwrap_err().to_string().contains("only supported with"));
    let no_sprite = Style::parse(
        &serde_json::json!({"version": 8, "layers": [{"id": "p", "type": "symbol",
        "source": "a", "source-layer": "a", "layout": {"icon-image": "x"}}]})
        .to_string(),
    );
    assert!(no_sprite.unwrap_err().to_string().contains("needs a `sprite`"));
    let remote =
        Style::parse(r#"{"version": 8, "sprite": "https://example.com/sprite", "layers": []}"#);
    assert!(matches!(remote, Err(StyleError::SpriteRef(m)) if m.contains("remote")));
    let relative = Style::parse(r#"{"version": 8, "sprite": "sprite", "layers": []}"#);
    assert!(matches!(relative, Err(StyleError::SpriteRef(m)) if m.contains("relative")));
    let neither = icon_style(dir.path(), &serde_json::json!({"text-size": 12}));
    assert!(neither.unwrap_err().to_string().contains("`text-field` or `icon-image`"));
}
