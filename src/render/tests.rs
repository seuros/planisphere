use std::assert_matches;

use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;

fn layers(comment: Option<&str>) -> BTreeMap<String, Layer> {
    resolve([candidate("tiles", "roads", &["integer"; 3], comment)])
        .into_iter()
        .map(|l| (l.id.clone(), l))
        .collect()
}

fn request(crs: Crs, bbox: [f64; 4], width: u32, height: u32) -> MapRequest {
    MapRequest {
        crs,
        bbox,
        width,
        height,
        layers: vec!["roads".into()],
        transparent: false,
        background: None,
        format: ImageFormat::Png,
    }
}

#[test]
fn projects_lonlat_round_trip() {
    for (lon, lat) in [(0.0, 0.0), (2.3522, 48.8566), (-179.9, -84.0), (139.69, 35.68)] {
        let (mx, my) = Crs::LonLat.crs_to_mercator(lon, lat);
        let (lon2, lat2) = Crs::LonLat.mercator_to_crs(mx, my);
        assert!((lon - lon2).abs() < 1e-9 && (lat - lat2).abs() < 1e-9, "({lon}, {lat})");
    }
    let (_, top) = Crs::LonLat.crs_to_mercator(0.0, 90.0);
    assert!((top - HALF_WORLD).abs() < 1e-3, "latitude clamps to the Mercator limit");
}

#[test]
fn plans_world_and_city_views() {
    let world =
        request(Crs::WebMercator, [-HALF_WORLD, -HALF_WORLD, HALF_WORLD, HALF_WORLD], 512, 512);
    let planned = plan(&world, &layers(None), 64).expect("plan");
    assert!(planned.style_zoom.abs() < 1e-9, "512 px world is zoom 0");
    assert_eq!(planned.tiles[0].1, [TileId { z: 0, x: 0, y: 0 }]);

    let world2x = request(Crs::LonLat, [-180.0, -85.0, 180.0, 85.0], 2048, 1024);
    let planned = plan(&world2x, &layers(None), 64).expect("plan");
    assert_eq!(planned.tiles[0].1.len(), 16, "z2 covers 4x4");

    // ~Paris at zoom 10.5: 1024 px wide.
    let res = WORLD / (TILE_PX * 10.5f64.exp2());
    let (cx, cy) = Crs::LonLat.crs_to_mercator(2.35, 48.85);
    let half = res * 512.0;
    let paris = request(Crs::WebMercator, [cx - half, cy - half, cx + half, cy + half], 1024, 1024);
    let planned = plan(&paris, &layers(None), 64).expect("plan");
    assert!((planned.style_zoom - 10.5).abs() < 1e-9);
    assert!(planned.tiles[0].1.iter().all(|t| t.z == 10));
    assert!(planned.tiles[0].1.len() <= 9, "a 2-tile-wide view needs at most 3x3 tiles");
}

#[test]
fn respects_layer_zoom_range_and_limits() {
    let world =
        request(Crs::WebMercator, [-HALF_WORLD, -HALF_WORLD, HALF_WORLD, HALF_WORLD], 512, 512);
    let gated = plan(&world, &layers(Some(r#"{"minzoom": 3}"#)), 64).expect("plan");
    assert_eq!(gated.tiles, [], "below minzoom the layer is skipped");

    let big =
        request(Crs::WebMercator, [-HALF_WORLD, -HALF_WORLD, HALF_WORLD, HALF_WORLD], 4096, 4096);
    let capped = plan(&big, &layers(Some(r#"{"maxzoom": 1}"#)), 64).expect("plan");
    assert!(capped.tiles[0].1.iter().all(|t| t.z == 1), "overzoom past maxzoom");
    assert_eq!(capped.tiles[0].1.len(), 4);

    assert_matches!(
        plan(&big, &layers(None), 8),
        Err(PlanError::TooManyTiles { needed: 64, limit: 8 })
    );
    let inverted = request(Crs::WebMercator, [10.0, 0.0, 0.0, 10.0], 256, 256);
    assert_matches!(plan(&inverted, &layers(None), 64), Err(PlanError::EmptyBbox));
    let polar = request(Crs::LonLat, [-10.0, 86.0, 10.0, 90.0], 256, 256);
    assert_eq!(plan(&polar, &layers(None), 64).expect("polar bbox is valid").tiles, []);
}

#[test]
fn covering_tiles_excludes_touching_edges() {
    let quarter = covering_tiles([-HALF_WORLD, 0.0, 0.0, HALF_WORLD], 1);
    assert_eq!(quarter, [TileId { z: 1, x: 0, y: 0 }], "bbox ending on a tile edge");
}
