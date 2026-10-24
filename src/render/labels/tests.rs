//! Tests for [`labels`](super).

use std::collections::HashMap;

use geo_types::{Point, line_string, polygon};
use mvt_reader::feature::Value as M;
use serde_json::json;

use super::*;
use crate::style::{Paint, Style};

fn symbol(layout: &serde_json::Value, paint: &serde_json::Value) -> Symbol {
    let text = json!({"version": 8, "layers": [{"id": "s", "type": "symbol", "source": "a",
        "source-layer": "a", "layout": layout, "paint": paint}]})
    .to_string();
    match Style::parse(&text).expect("style").layers.remove(0).paint {
        Paint::Symbol(s) => *s,
        _ => unreachable!(),
    }
}

fn feature(geometry: Geometry<f32>, name: &str) -> Feature {
    Feature {
        geometry,
        id: None,
        properties: Some(HashMap::from([("name".to_owned(), M::String(name.into()))])),
    }
}

fn candidates_for(symbol: &Symbol, feature: &Feature) -> Vec<Candidate> {
    let ctx =
        Context { properties: feature.properties.as_ref(), geometry_type: "Point", zoom: 0.0 };
    // Tile units straight to pixels at 1/16 scale.
    candidates(symbol, feature, &ctx, 4096, &|c: Coord<f32>| (c.x / 16.0, c.y / 16.0))
}

#[test]
fn anchors_points_lines_and_polygons() {
    let point = Geometry::Point(Point::new(10.0, 20.0));
    assert_eq!(anchor(&point), Some(Coord { x: 10.0, y: 20.0 }));
    let line =
        Geometry::LineString(line_string![(x: 0.0, y: 0.0), (x: 10.0, y: 0.0), (x: 10.0, y: 30.0)]);
    assert_eq!(anchor(&line), Some(Coord { x: 10.0, y: 10.0 }), "halfway along 40 units");
    let square = Geometry::Polygon(
        polygon![(x: 0.0, y: 0.0), (x: 40.0, y: 0.0), (x: 40.0, y: 20.0), (x: 0.0, y: 20.0)],
    );
    let c = anchor(&square).expect("centroid");
    assert!((c.x - 20.0).abs() < 1e-3 && (c.y - 10.0).abs() < 1e-3, "{c:?}");
}

#[test]
fn candidates_need_text_and_an_anchor_inside_the_tile() {
    let s =
        symbol(&json!({"text-field": ["get", "name"], "text-transform": "uppercase"}), &json!({}));
    let inside = candidates_for(&s, &feature(Geometry::Point(Point::new(1600.0, 1600.0)), "Bern"))
        .pop()
        .expect("candidate");
    assert_eq!((inside.text.as_str(), inside.place), ("BERN", Place::Point((100.0, 100.0))));
    assert!(
        candidates_for(&s, &feature(Geometry::Point(Point::new(-5.0, 100.0)), "buffer")).is_empty()
    );
    assert!(
        candidates_for(&s, &feature(Geometry::Point(Point::new(100.0, 100.0)), " ")).is_empty()
    );
}

fn label(text: &str, at: (f32, f32), symbol: &Symbol) -> Candidate {
    Candidate {
        text: text.into(),
        place: Place::Point(at),
        size: 16.0,
        color: Color::rgb(0, 0, 0),
        halo: None,
        symbol: symbol.clone(),
    }
}

fn inked(pixmap: &Pixmap) -> usize {
    pixmap.pixels().iter().filter(|p| p.alpha() > 0).count()
}

#[test]
fn colliding_and_partial_labels_are_dropped() {
    let font = LabelFont::bundled();
    let s = symbol(&json!({"text-field": "x"}), &json!({}));
    let mut one = Pixmap::new(200, 100).expect("pixmap");
    place(&mut one, &font, &[label("Geneva", (100.0, 50.0), &s)]);
    let mut two = Pixmap::new(200, 100).expect("pixmap");
    place(
        &mut two,
        &font,
        &[label("Geneva", (100.0, 50.0), &s), label("Lausanne", (105.0, 52.0), &s)],
    );
    assert!(inked(&one) > 0);
    assert_eq!(inked(&one), inked(&two), "the overlapping second label is not drawn");

    let mut edge = Pixmap::new(200, 100).expect("pixmap");
    place(&mut edge, &font, &[label("Geneva", (2.0, 50.0), &s)]);
    assert_eq!(inked(&edge), 0, "a label cut by the image edge is not drawn");

    let overlap = symbol(&json!({"text-field": "x", "text-allow-overlap": true}), &json!({}));
    let mut both = Pixmap::new(200, 100).expect("pixmap");
    place(
        &mut both,
        &font,
        &[label("Geneva", (100.0, 50.0), &overlap), label("Lausanne", (105.0, 52.0), &overlap)],
    );
    assert!(inked(&both) > inked(&one));
}

#[test]
fn halos_ink_around_the_glyphs() {
    let font = LabelFont::bundled();
    let s = symbol(&json!({"text-field": "x"}), &json!({}));
    let mut plain = Pixmap::new(200, 100).expect("pixmap");
    place(&mut plain, &font, &[label("Basel", (100.0, 50.0), &s)]);
    let mut haloed = Pixmap::new(200, 100).expect("pixmap");
    let mut with_halo = label("Basel", (100.0, 50.0), &s);
    with_halo.halo = Some((Color::rgb(255, 255, 255), 2.0));
    place(&mut haloed, &font, &[with_halo]);
    assert!(inked(&haloed) > inked(&plain) * 3 / 2, "{} vs {}", inked(&haloed), inked(&plain));
}

fn line_label(text: &str, points: Vec<(f32, f32)>, at: f32, symbol: &Symbol) -> Candidate {
    Candidate { place: Place::Line { points, at }, ..label(text, (0.0, 0.0), symbol) }
}

#[test]
fn line_labels_repeat_every_spacing_inside_the_tile() {
    let s = symbol(
        &json!({"text-field": ["get", "name"], "symbol-placement": "line", "symbol-spacing": 100}),
        &json!({}),
    );
    // 4096 tile units = 256 px; the road starts 25 px into the left buffer, ends 50 px past the tile.
    let road = Geometry::LineString(line_string![(x: -400.0, y: 2048.0), (x: 4896.0, y: 2048.0)]);
    let found = candidates_for(&s, &feature(road, "Main Street"));
    let at: Vec<f32> = found
        .iter()
        .map(|c| match c.place {
            Place::Line { at, .. } => at,
            Place::Point(_) => f32::NAN,
        })
        .collect();
    // 331 px of line, anchors every 100 px from 50: at x 25, 125, 225 px; 325 px is past the tile.
    assert_eq!(at, [50.0, 150.0, 250.0]);

    let centre = symbol(&json!({"text-field": "x", "symbol-placement": "line-center"}), &json!({}));
    assert_eq!(
        candidates_for(
            &centre,
            &feature(
                Geometry::LineString(line_string![(x: 0.0, y: 0.0), (x: 1600.0, y: 0.0)]),
                "y"
            )
        )
        .len(),
        1
    );
}

#[test]
fn line_labels_follow_the_line_and_read_left_to_right() {
    let font = LabelFont::bundled();
    let s = symbol(&json!({"text-field": "x", "symbol-placement": "line"}), &json!({}));
    let forward = vec![(20.0, 50.0), (280.0, 50.0)];
    let backward: Vec<_> = forward.iter().rev().copied().collect();
    let mut a = Pixmap::new(300, 100).expect("pixmap");
    place(&mut a, &font, &[line_label("Rue de Lausanne", forward, 130.0, &s)]);
    let mut b = Pixmap::new(300, 100).expect("pixmap");
    place(&mut b, &font, &[line_label("Rue de Lausanne", backward, 130.0, &s)]);
    assert!(inked(&a) > 0);
    // Both centre the label at x = 150; geometry drawn right to left renders upright, identically.
    assert!(a.data() == b.data(), "reversed line renders the same pixels");
}

#[test]
fn sharp_bends_and_short_lines_get_no_label() {
    let font = LabelFont::bundled();
    let s = symbol(&json!({"text-field": "x", "symbol-placement": "line"}), &json!({}));
    let zigzag = vec![(20.0, 50.0), (60.0, 50.0), (70.0, 90.0), (80.0, 50.0), (280.0, 50.0)];
    let mut bent = Pixmap::new(300, 100).expect("pixmap");
    place(&mut bent, &font, &[line_label("Avenue", zigzag, 70.0, &s)]);
    assert_eq!(inked(&bent), 0, "a near-reversal under the text");

    let mut short = Pixmap::new(300, 100).expect("pixmap");
    place(
        &mut short,
        &font,
        &[line_label("Boulevard Georges-Favon", vec![(100.0, 50.0), (140.0, 50.0)], 20.0, &s)],
    );
    assert_eq!(inked(&short), 0, "text longer than the line");
}

#[test]
fn vertical_line_labels_read_bottom_to_top_either_way() {
    let font = LabelFont::bundled();
    let s = symbol(&json!({"text-field": "x", "symbol-placement": "line"}), &json!({}));
    let up = vec![(50.0, 280.0), (50.0, 20.0)];
    let down: Vec<_> = up.iter().rev().copied().collect();
    let mut a = Pixmap::new(100, 300).expect("pixmap");
    place(&mut a, &font, &[line_label("Street 104", up, 130.0, &s)]);
    let mut b = Pixmap::new(100, 300).expect("pixmap");
    place(&mut b, &font, &[line_label("Street 104", down, 130.0, &s)]);
    assert!(inked(&a) > 0);
    assert!(a.data() == b.data(), "same reading direction whichever way the line was drawn");
}
