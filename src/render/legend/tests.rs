//! Tests for [`legend`](super).

use serde_json::json;

use super::*;

fn style(layers: &serde_json::Value) -> Style {
    Style::parse(&json!({ "version": 8, "layers": layers }).to_string()).expect("style")
}

fn labels(entries: &[Entry]) -> Vec<(&str, bool, bool)> {
    entries.iter().map(|e| (e.label.as_str(), e.swatch.is_some(), e.indent)).collect()
}

#[test]
fn interpolated_colours_list_their_stops() {
    let style = style(
        &json!([{"id": "hexbins", "type": "fill", "source": "hex", "source-layer": "h",
        "paint": {"fill-color": ["interpolate", ["linear"], ["get", "km"], 0, "#ffffcc", 1500, "#41b6c4", 6000, "#253494"],
                  "fill-opacity": 0.8}}]),
    );
    let entries = entries(&style, "hex", 10.0);
    assert_eq!(
        labels(&entries),
        [
            ("hexbins", false, false),
            ("0", true, true),
            ("1,500", true, true),
            ("6,000", true, true)
        ]
    );
    assert_eq!(
        entries[1].swatch,
        Some(Swatch::Fill { color: Color::rgb(0xff, 0xff, 0xcc).with_opacity(0.8), outline: None })
    );
}

#[test]
fn steps_become_ranges() {
    let style = style(
        &json!([{"id": "cities", "type": "circle", "source": "c", "source-layer": "c",
        "paint": {"circle-color": ["step", ["get", "pop"], "#fdae61", 5_000_000, "#f46d43", 10_000_000, "#d73027"]}}]),
    );
    let names: Vec<_> = entries(&style, "c", 10.0).into_iter().map(|e| e.label).collect();
    assert_eq!(names, ["cities", "< 5,000,000", "5,000,000 – 10,000,000", "10,000,000 and over"]);
}

#[test]
fn matches_list_categories_and_other() {
    let style = style(&json!([{"id": "roads", "type": "line", "source": "r", "source-layer": "r",
        "paint": {"line-color": ["match", ["get", "kind"], ["motorway", "trunk"], "#e00", "primary", "#f80", "#999"],
                  "line-width": 3}}]));
    let entries = entries(&style, "r", 10.0);
    let names: Vec<_> = entries.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(names, ["roads", "motorway, trunk", "primary", "other"]);
    assert!(
        matches!(entries[1].swatch, Some(Swatch::Line { width, .. }) if (width - 3.0).abs() < f32::EPSILON)
    );
}

#[test]
fn zoom_driven_and_constant_colours_are_one_row() {
    let style = style(&json!([
        {"id": "by-zoom", "type": "fill", "source": "s", "source-layer": "s",
         "paint": {"fill-color": ["interpolate", ["linear"], ["zoom"], 0, "#000", 20, "#fff"]}},
        {"id": "labels", "type": "symbol", "source": "s", "source-layer": "s",
         "layout": {"text-field": "{name}"}, "paint": {"text-halo-color": "#fff", "text-halo-width": 1}},
        {"id": "far", "type": "fill", "source": "s", "source-layer": "s", "minzoom": 14},
        {"id": "elsewhere", "type": "fill", "source": "other", "source-layer": "o"}
    ]));
    let entries = entries(&style, "s", 10.0);
    assert_eq!(labels(&entries), [("by-zoom", true, false), ("labels", true, false)]);
    assert!(matches!(entries[1].swatch, Some(Swatch::Text { halo: Some(_), .. })));
}

#[test]
fn numbers_read_like_people_write_them() {
    assert_eq!(number(0.0), "0");
    assert_eq!(number(1234.0), "1,234");
    assert_eq!(number(-1_234_567.0), "-1,234,567");
    assert_eq!(number(0.5), "0.5");
}

#[test]
fn draws_one_row_per_entry() {
    let entries = vec![
        Entry { label: "cities".into(), swatch: None, indent: false },
        Entry {
            label: "< 5,000,000".into(),
            swatch: Some(Swatch::Circle {
                color: Color::rgb(200, 0, 0),
                radius: 5.0,
                stroke: None,
            }),
            indent: true,
        },
    ];
    let font = LabelFont::bundled();
    let pixmap = draw(&entries, &font, (20.0, 20.0), Some(Color::WHITE)).expect("pixmap");
    assert_eq!(pixmap.height(), 48, "two 20 px rows plus margins");
    assert!(pixmap.width() > 60);
    let red = pixmap
        .pixels()
        .iter()
        .filter(|p| p.red() > 150 && p.green() < 60 && p.alpha() == 255)
        .count();
    assert!(red > 20, "the circle swatch is drawn");
}

#[test]
fn constant_icons_are_their_own_swatch() {
    let dir = tempfile::tempdir().expect("tempdir");
    crate::style::sprite::test_support::write_sprite(dir.path());
    let text = json!({"version": 8, "sprite": "sprite", "layers": [{"id": "depots", "type": "symbol",
        "source": "d", "source-layer": "d", "layout": {"icon-image": "dot"}, "paint": {"icon-color": "#00c800"}}]})
    .to_string();
    let style = Style::parse_at(&text, Some(dir.path())).expect("style");
    let entries = entries(&style, "d", 10.0);
    let Some(Swatch::Icon(icon)) = &entries[0].swatch else {
        panic!("icon swatch: {:?}", entries[0].swatch)
    };
    assert_eq!(icon.pixel(5, 5).expect("centre").demultiply().green(), 200, "tinted SDF");
    let font = LabelFont::bundled();
    assert!(draw(&entries, &font, (20.0, 20.0), None).is_some());
}

#[test]
fn property_driven_icons_list_their_classes() {
    let dir = tempfile::tempdir().expect("tempdir");
    crate::style::sprite::test_support::write_sprite(dir.path());
    let text =
        json!({"version": 8, "sprite": "sprite", "layers": [{"id": "places", "type": "symbol",
        "source": "p", "source-layer": "p", "layout": {"text-field": "{name}",
        "icon-image": ["step", ["get", "pop"], "", 10_000_000, "square"]}}]})
        .to_string();
    let style = Style::parse_at(&text, Some(dir.path())).expect("style");
    let entries = entries(&style, "p", 10.0);
    assert_eq!(
        labels(&entries),
        [("places", false, false), ("10,000,000 and over", true, true)],
        "the empty class has no icon"
    );
    assert!(matches!(entries[1].swatch, Some(Swatch::Icon(_))));
}
