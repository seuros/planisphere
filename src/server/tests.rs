use std::assert_matches;

use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;

fn layer(comment: Option<&str>) -> Layer {
    resolve([candidate("tiles", "roads", &["integer"; 3], comment)]).pop().expect("valid candidate")
}

#[test]
fn validates_tile_coordinates() {
    let roads = layer(Some(r#"{"minzoom": 2, "maxzoom": 14}"#));
    for (z, x, y) in [(2, 0, 0), (2, 3, 3), (14, 16_383, 0)] {
        assert_matches!(check_tile(&roads, z, x, y), Ok(()), "{z}/{x}/{y}");
    }
    for (z, x, y) in [(2, 4, 0), (2, 0, 4), (25, 0, 0)] {
        assert_matches!(
            check_tile(&roads, z, x, y),
            Err(AppError::OutOfMatrix { .. }),
            "{z}/{x}/{y}"
        );
    }
    for z in [0, 1, 15] {
        assert_matches!(check_tile(&roads, z, 0, 0), Err(AppError::OutOfZoom { .. }), "z {z}");
    }
}

#[test]
fn builds_tilejson() {
    let doc = tilejson_doc(&layer(Some("Road network")), "https://tiles.example");
    assert_eq!(doc["tilejson"], "3.0.0");
    assert_eq!(doc["tiles"][0], "https://tiles.example/tiles/roads/{z}/{x}/{y}.mvt");
    assert_eq!(doc["description"], "Road network");
    assert_eq!(doc["vector_layers"][0]["id"], "roads");
    assert!(doc.get("attribution").is_none());
}

#[tokio::test]
async fn an_unreachable_database_answers_503_through_the_cache() {
    let layer = resolve([candidate("tiles", "cities", &["integer"; 3], None)]).pop().unwrap();
    let app = test_support::app(vec![layer.clone()]);
    let error = app.tile(&layer, (0, 0, 0), &BTreeMap::new(), None).await.expect_err("port 1");
    let response = error.into_response();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.headers().contains_key("retry-after"));
}
