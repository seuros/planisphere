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

fn candidate_for(symbol: &Symbol, feature: &Feature) -> Option<Candidate> {
    let ctx =
        Context { properties: feature.properties.as_ref(), geometry_type: "Point", zoom: 0.0 };
    // Tile units straight to pixels at 1/16 scale.
    candidate(symbol, feature, &ctx, 4096, &|c: Coord<f32>| (c.x / 16.0, c.y / 16.0))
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
    let inside = candidate_for(&s, &feature(Geometry::Point(Point::new(1600.0, 1600.0)), "Bern"))
        .expect("candidate");
    assert_eq!((inside.text.as_str(), inside.at), ("BERN", (100.0, 100.0)));
    assert!(
        candidate_for(&s, &feature(Geometry::Point(Point::new(-5.0, 100.0)), "buffer")).is_none()
    );
    assert!(candidate_for(&s, &feature(Geometry::Point(Point::new(100.0, 100.0)), " ")).is_none());
}

fn label(text: &str, at: (f32, f32), symbol: &Symbol) -> Candidate {
    Candidate {
        text: text.into(),
        at,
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
