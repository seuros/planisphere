//! Tests for [`query`](super).

use std::collections::HashMap;

use geo_types::{Point, line_string, polygon};
use mvt_reader::feature::Value as M;

use super::*;
use crate::render::ImageFormat;
use crate::style::Style;

/// Whole world at 512 px: zoom 0, tile 0/0/0, 8 tile units per pixel.
fn map() -> MapRequest {
    MapRequest {
        crs: Crs::WebMercator,
        bbox: [-HALF_WORLD, -HALF_WORLD, HALF_WORLD, HALF_WORLD],
        width: 512,
        height: 512,
        layers: vec!["src".into()],
        transparent: false,
        background: None,
        format: ImageFormat::Png,
    }
}

fn feature(id: u64, geometry: Geometry<f32>, kind: &str) -> Feature {
    Feature {
        geometry,
        id: Some(id),
        properties: Some(HashMap::from([("kind".to_owned(), M::String(kind.into()))])),
    }
}

fn tile(features: Vec<Feature>) -> DecodedTile {
    DecodedTile {
        source: "src".into(),
        tile: TileId { z: 0, x: 0, y: 0 },
        layers: HashMap::from([("lyr".to_owned(), (4096, features))]),
    }
}

fn style(layers: &Json) -> Style {
    Style::parse(&json!({ "version": 8, "layers": layers }).to_string()).expect("style")
}

fn hits(style: &Style, tile: &DecodedTile, (i, j): (u32, u32), count: usize) -> Vec<Option<u64>> {
    let request =
        QueryRequest { map: map(), layers: vec!["src".into()], i, j, feature_count: count };
    let styles: Vec<_> = style.layers.iter().collect();
    hit_test(&request.map, 0.0, &styles, tile, &request).into_iter().map(|h| h.id).collect()
}

fn left_half() -> Geometry<f32> {
    Geometry::Polygon(
        polygon![(x: 0.0, y: 0.0), (x: 2048.0, y: 0.0), (x: 2048.0, y: 4096.0), (x: 0.0, y: 4096.0)],
    )
}

#[test]
fn polygons_are_hit_inside_only() {
    let style = style(&json!([{"id": "f", "type": "fill", "source": "src", "source-layer": "lyr",
        "paint": {"fill-color": "#f00"}}]));
    let tile = tile(vec![feature(1, left_half(), "a")]);
    assert_eq!(hits(&style, &tile, (100, 100), 1), [Some(1)]);
    assert_eq!(hits(&style, &tile, (400, 100), 1), []);
}

#[test]
fn circles_are_hit_within_their_drawn_radius() {
    let style =
        style(&json!([{"id": "c", "type": "circle", "source": "src", "source-layer": "lyr",
        "paint": {"circle-radius": 5, "circle-stroke-width": 1}}]));
    // The point lands on pixel corner (256, 256); queries test pixel centres.
    let tile = tile(vec![feature(7, Geometry::Point(Point::new(2048.0, 2048.0)), "a")]);
    assert_eq!(hits(&style, &tile, (262, 256), 1), [Some(7)], "radius + stroke + tolerance");
    assert_eq!(hits(&style, &tile, (275, 256), 1), []);
}

#[test]
fn lines_are_hit_within_half_their_width_plus_tolerance() {
    let style = style(&json!([{"id": "l", "type": "line", "source": "src", "source-layer": "lyr",
        "paint": {"line-width": 4}}]));
    let road = Geometry::LineString(line_string![(x: 0.0, y: 2048.0), (x: 4096.0, y: 2048.0)]);
    let tile = tile(vec![feature(3, road, "a")]);
    assert_eq!(hits(&style, &tile, (100, 260), 1), [Some(3)]);
    assert_eq!(hits(&style, &tile, (100, 270), 1), []);
}

#[test]
fn filtered_out_features_are_never_reported() {
    let style = style(&json!([{"id": "f", "type": "fill", "source": "src", "source-layer": "lyr",
        "filter": ["==", ["get", "kind"], "shown"], "paint": {"fill-color": "#f00"}}]));
    let tile = tile(vec![feature(1, left_half(), "hidden"), feature(2, left_half(), "shown")]);
    assert_eq!(hits(&style, &tile, (100, 100), 10), [Some(2)]);
}

#[test]
fn topmost_first_up_to_feature_count_without_duplicates() {
    // Two style layers over the same source layer must not report a feature twice.
    let style = style(&json!([
        {"id": "f", "type": "fill", "source": "src", "source-layer": "lyr", "paint": {"fill-color": "#f00"}},
        {"id": "o", "type": "fill", "source": "src", "source-layer": "lyr", "paint": {"fill-color": "#0f0"}}
    ]));
    let tile = tile(vec![feature(1, left_half(), "a"), feature(2, left_half(), "b")]);
    assert_eq!(hits(&style, &tile, (100, 100), 10), [Some(2), Some(1)]);
    assert_eq!(hits(&style, &tile, (100, 100), 1), [Some(2)]);
}

#[test]
fn reports_properties_and_lonlat_geometry() {
    let style =
        style(&json!([{"id": "c", "type": "circle", "source": "src", "source-layer": "lyr"}]));
    let tile = tile(vec![feature(9, Geometry::Point(Point::new(2048.0, 2048.0)), "depot")]);
    let request =
        QueryRequest { map: map(), layers: vec!["src".into()], i: 255, j: 255, feature_count: 1 };
    let styles: Vec<_> = style.layers.iter().collect();
    let hit = &hit_test(&request.map, 0.0, &styles, &tile, &request)[0];
    assert_eq!(hit.properties, json!({"kind": "depot"}).as_object().cloned().expect("object"));
    assert_eq!(hit.geometry, json!({"type": "Point", "coordinates": [0.0, 0.0]}));
    assert_eq!((hit.layer.as_str(), hit.source_layer.as_str()), ("src", "lyr"));
}

#[test]
fn locates_the_pixel_in_the_tile_getmap_would_fetch() {
    // 1024 px over the world: zoom 1, so the top-left pixel lies in tile 1/0/0.
    let mut request = map();
    request.width = 1024;
    request.height = 1024;
    let (zoom, mx, my) = locate(&request, 0, 0).expect("inside");
    assert!((zoom - 1.0).abs() < 1e-9);
    assert_eq!(tile_at(mx, my, 1), TileId { z: 1, x: 0, y: 0 });
    let (_, mx, my) = locate(&request, 1023, 1023).expect("inside");
    assert_eq!(tile_at(mx, my, 1), TileId { z: 1, x: 1, y: 1 });

    // Lon/lat output: the pixel centre is projected, not assumed linear in Mercator.
    request.crs = Crs::LonLat;
    request.bbox = [-180.0, -85.0, 180.0, 85.0];
    let (_, _, my) = locate(&request, 0, 0).expect("inside");
    assert!(my > 0.0);
}
