use std::collections::HashMap;

use geo_types::{Point, polygon};
use mvt_reader::feature::Value as M;
use serde_json::json;

use super::*;
use crate::render::HALF_WORLD;
use crate::render::ImageFormat;
use crate::style::Style;

fn request(width: u32, transparent: bool) -> MapRequest {
    MapRequest {
        crs: Crs::WebMercator,
        bbox: [-HALF_WORLD, -HALF_WORLD, HALF_WORLD, HALF_WORLD],
        width,
        height: width,
        layers: vec!["src".into()],
        transparent,
        background: None,
        format: ImageFormat::Png,
    }
}

fn tile(z: u8, x: u32, y: u32, features: Vec<Feature>) -> DecodedTile {
    DecodedTile {
        source: "src".into(),
        tile: TileId { z, x, y },
        layers: HashMap::from([("lyr".to_owned(), (4096, features))]),
    }
}

fn feature(geometry: Geometry<f32>, props: &[(&str, M)]) -> Feature {
    Feature {
        geometry,
        id: None,
        properties: Some(props.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect()),
    }
}

fn style(layers: &serde_json::Value) -> Style {
    Style::parse(&json!({ "version": 8, "layers": layers }).to_string()).expect("style")
}

fn rgba(pixmap: &Pixmap, x: u32, y: u32) -> [u8; 4] {
    let p = pixmap.pixel(x, y).expect("in bounds").demultiply();
    [p.red(), p.green(), p.blue(), p.alpha()]
}

const WHOLE_TILE: fn() -> Geometry<f32> = || {
    Geometry::Polygon(
        polygon![(x: 0.0, y: 0.0), (x: 4096.0, y: 0.0), (x: 4096.0, y: 4096.0), (x: 0.0, y: 4096.0)],
    )
};

#[test]
fn fills_with_data_driven_colour_and_background() {
    let style = style(&json!([
        {"id": "bg", "type": "background", "paint": {"background-color": "#0000ff"}},
        {"id": "f", "type": "fill", "source": "src", "source-layer": "lyr",
         "filter": ["==", ["get", "kind"], "land"],
         "paint": {"fill-color": ["match", ["get", "kind"], "land", "#ff0000", "#00ff00"]}}
    ]));
    // Left half of the z1 world: tile 0/0 land, tile 0/1 water (filtered out).
    let tiles = [
        tile(1, 0, 0, vec![feature(WHOLE_TILE(), &[("kind", M::String("land".into()))])]),
        tile(1, 0, 1, vec![feature(WHOLE_TILE(), &[("kind", M::String("water".into()))])]),
    ];
    let pixmap =
        paint(&style, &request(64, false), 0.0, &tiles, &LabelFont::bundled()).expect("paint");
    assert_eq!(rgba(&pixmap, 10, 10), [255, 0, 0, 255], "land filled red");
    assert_eq!(rgba(&pixmap, 10, 50), [0, 0, 255, 255], "water filtered: style background");
    assert_eq!(rgba(&pixmap, 50, 10), [0, 0, 255, 255], "no tile: background");

    let transparent =
        paint(&style, &request(64, true), 0.0, &tiles, &LabelFont::bundled()).expect("paint");
    assert_eq!(rgba(&transparent, 50, 50)[3], 0, "TRANSPARENT ignores background");
}

#[test]
fn clips_buffered_geometry_to_its_tile() {
    // Polygon spills 2048 units (half a tile) past the right edge of tile 1/0/0 with 50% opacity.
    let spill = Geometry::Polygon(
        polygon![(x: 0.0, y: 0.0), (x: 6144.0, y: 0.0), (x: 6144.0, y: 4096.0), (x: 0.0, y: 4096.0)],
    );
    let style = style(&json!([{"id": "f", "type": "fill", "source": "src", "source-layer": "lyr",
        "paint": {"fill-color": "#000000", "fill-opacity": 0.5}}]));
    let tiles = [tile(1, 0, 0, vec![feature(spill, &[])])];
    let pixmap =
        paint(&style, &request(64, true), 0.0, &tiles, &LabelFont::bundled()).expect("paint");
    assert!(rgba(&pixmap, 16, 16)[3] > 100, "inside the tile");
    assert_eq!(rgba(&pixmap, 48, 16)[3], 0, "buffer spill past the tile edge is clipped");
}

#[test]
fn draws_circles_by_zoom_and_skips_outside_layer_zoom() {
    let centre = Geometry::Point(Point::new(2048.0, 2048.0));
    let style = style(
        &json!([{"id": "c", "type": "circle", "source": "src", "source-layer": "lyr", "maxzoom": 5,
        "paint": {"circle-color": "#00ff00", "circle-radius": ["interpolate", ["linear"], ["zoom"], 0, 2, 4, 20]}}]),
    );
    let tiles = [tile(0, 0, 0, vec![feature(centre, &[])])];
    let small =
        paint(&style, &request(64, true), 0.0, &tiles, &LabelFont::bundled()).expect("paint");
    let big = paint(&style, &request(64, true), 4.0, &tiles, &LabelFont::bundled()).expect("paint");
    assert_eq!(rgba(&small, 32, 32), [0, 255, 0, 255]);
    assert_eq!(rgba(&small, 32, 40)[3], 0, "radius 2 at zoom 0");
    assert_eq!(rgba(&big, 32, 40), [0, 255, 0, 255], "radius 20 at zoom 4");
    let hidden =
        paint(&style, &request(64, true), 6.0, &tiles, &LabelFont::bundled()).expect("paint");
    assert_eq!(rgba(&hidden, 32, 32)[3], 0, "zoom 6 is past the style layer maxzoom");
}

#[test]
fn rejects_corrupt_tiles() {
    let bad = SourceTile {
        source: "src".into(),
        tile: TileId { z: 0, x: 0, y: 0 },
        bytes: Bytes::from_static(b"\xff\xff"),
    };
    let empty =
        SourceTile { source: "src".into(), tile: TileId { z: 0, x: 0, y: 0 }, bytes: Bytes::new() };
    assert!(matches!(decode(&[bad]), Err(DrawError::Decode { .. })));
    assert!(decode(&[empty]).expect("empty tiles are skipped").is_empty());
}

#[test]
fn adjacent_tiles_leave_no_seam() {
    // 100 px across z1 puts the tile edge at x = 50 exactly, and 99 px at 49.5.
    let style = style(&json!([{"id": "f", "type": "fill", "source": "src", "source-layer": "lyr",
        "paint": {"fill-color": "#000000", "fill-opacity": 0.5}}]));
    let tiles = [
        tile(1, 0, 0, vec![feature(WHOLE_TILE(), &[])]),
        tile(1, 1, 0, vec![feature(WHOLE_TILE(), &[])]),
    ];
    for width in [100, 99, 77] {
        let pixmap = paint(&style, &request(width, true), 0.0, &tiles, &LabelFont::bundled())
            .expect("paint");
        let alphas: Vec<u8> = (0..width).map(|x| rgba(&pixmap, x, 5)[3]).collect();
        assert!(alphas.windows(2).all(|w| w[0].abs_diff(w[1]) <= 1), "width {width}: {alphas:?}");
    }
}
