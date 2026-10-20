use std::assert_matches;

use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;

fn layer(args: &[&str], comment: Option<&str>) -> Layer {
    resolve([candidate("tiles", "roads", args, comment)]).pop().expect("valid candidate")
}

fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect()
}

#[test]
fn embedded_tms_matches_spec() {
    let tms = &*WEB_MERCATOR_QUAD;
    assert_eq!(tms["id"], TMS_ID);
    assert_eq!(tms["uri"], TMS_URI);
    assert_eq!(tms["crs"], CRS_3857);
    assert_eq!(
        tms["tileMatrices"].as_array().map(Vec::len),
        Some(usize::from(crate::layers::MAX_ZOOM) + 1)
    );
}

#[test]
fn enforces_query_param_rules() {
    assert_matches!(check_meta_params(&params(&[])), Ok(()));
    assert_matches!(check_meta_params(&params(&[("f", "json")])), Ok(()));
    assert_matches!(
        check_meta_params(&params(&[("f", "html")])),
        Err(AppError::BadParamValue { .. })
    );
    assert_matches!(check_meta_params(&params(&[("F", "json")])), Err(AppError::UnknownParam(_)));

    let plain = layer(&["integer"; 3], None);
    let open = layer(&["integer", "integer", "integer", "json"], None);
    let q = params(&[("min_pop", "5")]);
    assert_matches!(check_tile_params(&plain, &params(&[])), Ok(()));
    assert_matches!(check_tile_params(&plain, &q), Err(AppError::UnknownParam(_)));
    assert_matches!(check_tile_params(&open, &q), Ok(()));

    assert_matches!(check_tms(TMS_ID), Ok(()));
    assert_matches!(check_tms("WorldCRS84Quad"), Err(AppError::UnknownTileMatrixSet(_)));
}

#[test]
fn converts_lonlat_to_tiles() {
    type Case = (f64, f64, u8, (u32, u32), (u32, u32));
    const CASES: &[Case] = &[
        // (lon, lat, z, floor = min edge, ceil-1 = max edge)
        (-180.0, 85.06, 0, (0, 0), (0, 0)),
        (180.0, -85.06, 0, (0, 0), (0, 0)),
        (-180.0, 85.06, 2, (0, 0), (0, 0)),
        (180.0, -85.06, 2, (3, 3), (3, 3)),
        (2.3522, 48.8566, 10, (518, 352), (518, 352)), // Paris
        (0.0, 0.0, 1, (1, 1), (0, 0)),                 // exactly on a tile corner
    ];
    let max_edge: fn(f64) -> f64 = |v| v.ceil() - 1.0;
    for &(lon, lat, z, min, max) in CASES {
        assert_eq!(lonlat_to_tile(lon, lat, z, f64::floor), min, "min ({lon}, {lat}) z{z}");
        assert_eq!(lonlat_to_tile(lon, lat, z, max_edge), max, "max ({lon}, {lat}) z{z}");
    }
}

#[test]
fn builds_tileset_metadata() {
    let roads =
        layer(&["integer"; 3], Some(r#"{"minzoom": 1, "maxzoom": 3, "bounds": [0, 0, 180, 85]}"#));
    let doc = tileset_doc(&roads, "http://h");
    assert_eq!(doc["tileMatrixSetURI"], TMS_URI);
    let limits = doc["tileMatrixSetLimits"].as_array().expect("limits");
    assert_eq!(limits.len(), 3);
    assert_eq!(
        limits[0],
        json!({ "tileMatrix": "1", "minTileRow": 0, "maxTileRow": 0, "minTileCol": 1, "maxTileCol": 1 })
    );
    let item =
        doc["links"].as_array().unwrap().iter().find(|l| l["rel"] == "item").expect("item link");
    assert_eq!(
        item["href"],
        "http://h/collections/roads/tiles/WebMercatorQuad/{tileMatrix}/{tileRow}/{tileCol}"
    );
    assert_eq!(item["templated"], true);
}

#[test]
fn landing_links_required_rels() {
    let doc = landing_doc("http://h");
    let rels: Vec<&str> =
        doc["links"].as_array().unwrap().iter().filter_map(|l| l["rel"].as_str()).collect();
    for rel in [
        "self",
        "service-desc",
        &format!("{REL}conformance"),
        &format!("{REL}data"),
        &format!("{REL}tiling-schemes"),
    ] {
        assert!(rels.contains(&rel), "missing rel {rel}");
    }
}

#[test]
fn openapi_declares_table_11_operation_ids() {
    let app = crate::server::test_support::app(vec![layer(&["integer"; 3], None)]);
    let doc = openapi_doc(&app, "http://h");
    let ids: Vec<&str> = doc["paths"]
        .as_object()
        .unwrap()
        .values()
        .filter_map(|p| p["get"]["operationId"].as_str())
        .collect();
    for suffix in [
        ".collection.vector.getTileSetsList",
        ".collection.vector.getTileSet",
        ".collection.vector.getTile",
    ] {
        assert!(ids.iter().any(|id| id.ends_with(suffix)), "missing {suffix} in {ids:?}");
    }
    assert_eq!(
        doc["paths"]["/collections/{collectionId}"]["get"]["parameters"][0]["schema"]["enum"],
        json!(["roads"])
    );
}
