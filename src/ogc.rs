//! OGC API - Common (landing, conformance, collections) and OGC API - Tiles over the
//! function layers, with the `WebMercatorQuad` tile matrix set (OGC 17-083r4).
//!
//! OGC API rules differ from WMS: unknown query parameters are a 400 and names are
//! case-sensitive. Layers taking a `query json` argument accept any parameter.

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::sync::{Arc, LazyLock};

use rama::http::headers::{ContentType, Host, IfNoneMatch};
use rama::http::service::web::extract::{Path, Query, State, TypedHeader};
use rama::http::service::web::response::{Headers, IntoResponse, Json};
use rama::http::{HeaderMap, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::layers::{Layer, Signature};
use crate::server::App;
use crate::server::{AppError, MVT_MIME, base_url, render_tile};

pub const TMS_ID: &str = "WebMercatorQuad";
const TMS_URI: &str = "http://www.opengis.net/def/tilematrixset/OGC/1.0/WebMercatorQuad";
const CRS_3857: &str = "http://www.opengis.net/def/crs/EPSG/0/3857";
const CRS_84: &str = "http://www.opengis.net/def/crs/OGC/1.3/CRS84";
const OPENAPI_MIME: &str = "application/vnd.oai.openapi+json;version=3.0";
const JSON_MIME: &str = "application/json";
const REL: &str = "http://www.opengis.net/def/rel/ogc/1.0/";

/// Official 17-083r4 Annex F.3.1 definition, embedded verbatim so numbers match the spec.
static WEB_MERCATOR_QUAD: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("ogc/WebMercatorQuad.json"))
        .expect("embedded WebMercatorQuad.json is valid JSON")
});

pub const CONFORMANCE: &[&str] = &[
    "http://www.opengis.net/spec/ogcapi-common-1/1.0/conf/core",
    "http://www.opengis.net/spec/ogcapi-common-1/1.0/conf/landing-page",
    "http://www.opengis.net/spec/ogcapi-common-1/1.0/conf/json",
    "http://www.opengis.net/spec/ogcapi-common-1/1.0/conf/oas30",
    "http://www.opengis.net/spec/ogcapi-common-2/1.0/conf/collections",
    "http://www.opengis.net/spec/ogcapi-tiles-1/1.0/conf/core",
    "http://www.opengis.net/spec/ogcapi-tiles-1/1.0/conf/tileset",
    "http://www.opengis.net/spec/ogcapi-tiles-1/1.0/conf/tilesets-list",
    "http://www.opengis.net/spec/ogcapi-tiles-1/1.0/conf/geodata-tilesets",
    "http://www.opengis.net/spec/ogcapi-tiles-1/1.0/conf/oas30",
    "http://www.opengis.net/spec/ogcapi-tiles-1/1.0/conf/mvt",
    "http://www.opengis.net/spec/tms/2.0/conf/tilematrixset",
    "http://www.opengis.net/spec/tms/2.0/conf/json-tilematrixset",
    "http://www.opengis.net/spec/tms/2.0/conf/tilematrixsetlimits",
    "http://www.opengis.net/spec/tms/2.0/conf/json-tilematrixsetlimits",
];

type Params = Query<BTreeMap<String, String>>;
type HostHeader = Option<TypedHeader<Host>>;

/// Metadata endpoints accept only `f=json`.
fn check_meta_params(query: &BTreeMap<String, String>) -> Result<(), AppError> {
    for (name, value) in query {
        match name.as_str() {
            "f" if value == "json" => {}
            "f" => return Err(AppError::BadParamValue { param: "f", value: value.clone() }),
            _ => return Err(AppError::UnknownParam(name.clone())),
        }
    }
    Ok(())
}

/// Tile requests: open-ended for `query json` layers, closed otherwise.
fn check_tile_params(layer: &Layer, query: &BTreeMap<String, String>) -> Result<(), AppError> {
    match (layer.signature, query.keys().next()) {
        (Signature::Xyz, Some(name)) => Err(AppError::UnknownParam(name.clone())),
        _ => Ok(()),
    }
}

fn check_tms(tms: &str) -> Result<(), AppError> {
    (tms == TMS_ID).ok_or_else(|| AppError::UnknownTileMatrixSet(tms.to_owned()))
}

fn link(href: &str, rel: &str, kind: &str, title: &str) -> Value {
    json!({ "href": href, "rel": rel, "type": kind, "title": title })
}

fn json_or_error(doc: Result<Value, AppError>) -> Response {
    doc.map_or_else(IntoResponse::into_response, |doc| Json(doc).into_response())
}

pub async fn landing(State(app): State<Arc<App>>, Query(q): Params, host: HostHeader) -> Response {
    let base = base_url(&app, host.as_ref());
    json_or_error(check_meta_params(&q).map(|()| landing_doc(&base)))
}

pub async fn conformance(Query(q): Params) -> Response {
    json_or_error(check_meta_params(&q).map(|()| json!({ "conformsTo": CONFORMANCE })))
}

pub async fn api(State(app): State<Arc<App>>, Query(q): Params, host: HostHeader) -> Response {
    let base = base_url(&app, host.as_ref());
    match check_meta_params(&q) {
        Ok(()) => {
            let mime = ContentType::new(OPENAPI_MIME.parse().expect("static mime"));
            (Headers((mime,)), openapi_doc(&app, &base).to_string()).into_response()
        }
        Err(error) => error.into_response(),
    }
}

pub async fn tile_matrix_sets(
    State(app): State<Arc<App>>,
    Query(q): Params,
    host: HostHeader,
) -> Response {
    let base = base_url(&app, host.as_ref());
    json_or_error(check_meta_params(&q).map(|()| {
        json!({ "tileMatrixSets": [{
            "id": TMS_ID,
            "title": WEB_MERCATOR_QUAD["title"],
            "uri": TMS_URI,
            "crs": CRS_3857,
            "links": [link(&format!("{base}/tileMatrixSets/{TMS_ID}"), "self", JSON_MIME, TMS_ID)],
        }]})
    }))
}

#[derive(Debug, Deserialize)]
pub struct TmsPath {
    tms: String,
}

pub async fn tile_matrix_set(Path(TmsPath { tms }): Path<TmsPath>, Query(q): Params) -> Response {
    json_or_error(
        check_meta_params(&q).and_then(|()| check_tms(&tms)).map(|()| WEB_MERCATOR_QUAD.clone()),
    )
}

pub async fn collections(
    State(app): State<Arc<App>>,
    Query(q): Params,
    host: HostHeader,
) -> Response {
    let base = base_url(&app, host.as_ref());
    json_or_error(check_meta_params(&q).map(|()| {
        let collections: Vec<Value> =
            app.catalog.snapshot().earth_layers().map(|l| collection_doc(l, &base)).collect();
        json!({
            "links": [link(&format!("{base}/collections"), "self", JSON_MIME, "Collections")],
            "collections": collections,
        })
    }))
}

#[derive(Debug, Deserialize)]
pub struct CollectionPath {
    collection: String,
}

pub async fn collection(
    State(app): State<Arc<App>>,
    Path(CollectionPath { collection }): Path<CollectionPath>,
    Query(q): Params,
    host: HostHeader,
) -> Response {
    let base = base_url(&app, host.as_ref());
    let catalog = app.catalog.snapshot();
    json_or_error(
        check_meta_params(&q)
            .and_then(|()| catalog.earth_layer(&collection))
            .map(|l| collection_doc(l, &base)),
    )
}

pub async fn tilesets(
    State(app): State<Arc<App>>,
    Path(CollectionPath { collection }): Path<CollectionPath>,
    Query(q): Params,
    host: HostHeader,
) -> Response {
    let base = base_url(&app, host.as_ref());
    let catalog = app.catalog.snapshot();
    json_or_error(check_meta_params(&q).and_then(|()| catalog.earth_layer(&collection)).map(|layer| {
        let tiles = format!("{base}/collections/{}/tiles", layer.id);
        json!({
            "links": [link(&tiles, "self", JSON_MIME, "Tilesets")],
            "tilesets": [{
                "title": layer.id,
                "dataType": "vector",
                "crs": CRS_3857,
                "tileMatrixSetURI": TMS_URI,
                "links": [
                    link(&format!("{tiles}/{TMS_ID}"), "self", JSON_MIME, "Tileset"),
                    link(&format!("{base}/tileMatrixSets/{TMS_ID}"), &format!("{REL}tiling-scheme"), JSON_MIME, TMS_ID),
                ],
            }],
        })
    }))
}

#[derive(Debug, Deserialize)]
pub struct TilesetPath {
    collection: String,
    tms: String,
}

pub async fn tileset(
    State(app): State<Arc<App>>,
    Path(TilesetPath { collection, tms }): Path<TilesetPath>,
    Query(q): Params,
    host: HostHeader,
) -> Response {
    let base = base_url(&app, host.as_ref());
    let catalog = app.catalog.snapshot();
    json_or_error(
        check_meta_params(&q)
            .and_then(|()| check_tms(&tms))
            .and_then(|()| catalog.earth_layer(&collection))
            .map(|layer| tileset_doc(layer, &base)),
    )
}

#[derive(Debug, Deserialize)]
pub struct TilePath {
    collection: String,
    tms: String,
    tm: u8,
    row: u32,
    col: u32,
}

pub async fn tile(
    State(app): State<Arc<App>>,
    Path(TilePath { collection, tms, tm, row, col }): Path<TilePath>,
    Query(q): Params,
    if_none_match: Option<TypedHeader<IfNoneMatch>>,
    headers: HeaderMap,
) -> Response {
    let catalog = app.catalog.snapshot();
    let layer = check_tms(&tms).and_then(|()| catalog.earth_layer(&collection)).and_then(|layer| {
        check_tile_params(layer, &q)?;
        Ok((layer, catalog.authorize(&headers, layer.meta.public)?))
    });
    let result = match layer {
        // Tile matrix row is y, column is x.
        Ok((layer, claims)) => {
            render_tile(&app, layer, (tm, col, row), &q, if_none_match, claims.as_ref()).await
        }
        Err(error) => Err(app.rejected(error)),
    };
    result.unwrap_or_else(IntoResponse::into_response)
}

fn landing_doc(base: &str) -> Value {
    json!({
        "title": "planisphere",
        "description": "PostGIS-native map server",
        "links": [
            link(&format!("{base}/"), "self", JSON_MIME, "Landing page"),
            link(&format!("{base}/api"), "service-desc", OPENAPI_MIME, "API definition"),
            link(&format!("{base}/conformance"), &format!("{REL}conformance"), JSON_MIME, "Conformance"),
            link(&format!("{base}/collections"), &format!("{REL}data"), JSON_MIME, "Collections"),
            link(&format!("{base}/tileMatrixSets"), &format!("{REL}tiling-schemes"), JSON_MIME, "Tile matrix sets"),
        ],
    })
}

fn collection_doc(layer: &Layer, base: &str) -> Value {
    let href = format!("{base}/collections/{}", layer.id);
    json!({
        "id": layer.id,
        "title": layer.meta.title(&layer.id),
        "description": layer.meta.description,
        "attribution": layer.meta.attribution,
        "extent": { "spatial": { "bbox": [layer.meta.bounds], "crs": CRS_84 } },
        "dataType": "vector",
        "links": [
            link(&href, "self", JSON_MIME, &layer.id),
            link(&format!("{href}/tiles"), &format!("{REL}tilesets-vector"), JSON_MIME, "Vector tilesets"),
        ],
    })
}

fn tileset_doc(layer: &Layer, base: &str) -> Value {
    let href = format!("{base}/collections/{}/tiles/{TMS_ID}", layer.id);
    let mut item = link(
        &format!("{href}/{{tileMatrix}}/{{tileRow}}/{{tileCol}}"),
        "item",
        MVT_MIME,
        "Mapbox vector tiles",
    );
    item["templated"] = json!(true);
    json!({
        "title": layer.meta.title(&layer.id),
        "description": layer.meta.description,
        "dataType": "vector",
        "crs": CRS_3857,
        "tileMatrixSetURI": TMS_URI,
        "tileMatrixSetLimits": tile_matrix_set_limits(layer),
        "layers": [{ "id": layer.id, "dataType": "vector" }],
        "links": [
            link(&href, "self", JSON_MIME, "Tileset"),
            link(&format!("{base}/tileMatrixSets/{TMS_ID}"), &format!("{REL}tiling-scheme"), JSON_MIME, TMS_ID),
            item,
        ],
    })
}

/// Row/column limits per zoom covering the layer's WGS84 `bounds`.
fn tile_matrix_set_limits(layer: &Layer) -> Vec<Value> {
    let [west, south, east, north] = layer.meta.bounds;
    (layer.meta.minzoom..=layer.meta.maxzoom)
        .map(|z| {
            let (min_col, min_row) = lonlat_to_tile(west, north, z, f64::floor);
            // East/south edges are exclusive: a bound on a tile edge must not pull in the next tile.
            let (max_col, max_row) = lonlat_to_tile(east, south, z, |v| v.ceil() - 1.0);
            json!({
                "tileMatrix": z.to_string(),
                "minTileRow": min_row,
                "maxTileRow": max_row,
                "minTileCol": min_col,
                "maxTileCol": max_col,
            })
        })
        .collect()
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "values are clamped to [0, 2^z - 1] before the cast, z <= 24"
)]
fn lonlat_to_tile(lon: f64, lat: f64, z: u8, round: fn(f64) -> f64) -> (u32, u32) {
    let n = f64::from(1u32 << z);
    let lat = lat.clamp(-85.051_128_779_806_59, 85.051_128_779_806_59).to_radians();
    let x = (lon + 180.0) / 360.0 * n;
    let y = (1.0 - lat.tan().asinh() / PI) / 2.0 * n;
    let clamp = |v: f64| round(v).clamp(0.0, n - 1.0) as u32;
    (clamp(x), clamp(y))
}

fn openapi_doc(app: &App, base: &str) -> Value {
    let catalog = app.catalog.snapshot();
    let ids: Vec<&str> = catalog.earth_layers().map(|l| l.id.as_str()).collect();
    let json_ok = json!({ "200": { "description": "OK", "content": { JSON_MIME: {} } } });
    let path_param = |name: &str, schema: Value| json!({ "name": name, "in": "path", "required": true, "schema": schema });
    let collection = path_param("collectionId", json!({ "type": "string", "enum": ids }));
    let tms = path_param("tileMatrixSetId", json!({ "type": "string", "enum": [TMS_ID] }));
    let f = json!({ "name": "f", "in": "query", "required": false,
                    "schema": { "type": "string", "enum": ["json"] } });
    // operationId suffixes for tile resources follow OGC 20-057 Table 11.
    let get = |op: &str, summary: &str, params: Vec<Value>| {
        json!({ "get": {
            "operationId": format!("planisphere.{op}"),
            "summary": summary,
            "parameters": params,
            "responses": json_ok,
        }})
    };
    json!({
        "openapi": "3.0.3",
        "info": { "title": "planisphere", "version": env!("CARGO_PKG_VERSION") },
        "servers": [{ "url": base }],
        "paths": {
            "/": get("getLandingPage", "Landing page", vec![f.clone()]),
            "/conformance": get("getConformance", "Conformance classes", vec![f.clone()]),
            "/tileMatrixSets": get("getTileMatrixSetsList", "Tile matrix sets", vec![f.clone()]),
            "/tileMatrixSets/{tileMatrixSetId}": get("getTileMatrixSet", "Tile matrix set", vec![tms.clone(), f.clone()]),
            "/collections": get("getCollections", "Collections", vec![f.clone()]),
            "/collections/{collectionId}": get("getCollection", "Collection", vec![collection.clone(), f.clone()]),
            "/collections/{collectionId}/tiles": get("collection.vector.getTileSetsList", "Vector tilesets", vec![collection.clone(), f.clone()]),
            "/collections/{collectionId}/tiles/{tileMatrixSetId}":
                get("collection.vector.getTileSet", "Vector tileset", vec![collection.clone(), tms.clone(), f]),
            "/collections/{collectionId}/tiles/{tileMatrixSetId}/{tileMatrix}/{tileRow}/{tileCol}": {
                "get": {
                    "operationId": "planisphere.collection.vector.getTile",
                    "summary": "Vector tile",
                    "parameters": [
                        collection, tms,
                        path_param("tileMatrix", json!({ "type": "string" })),
                        path_param("tileRow", json!({ "type": "integer", "minimum": 0 })),
                        path_param("tileCol", json!({ "type": "integer", "minimum": 0 })),
                    ],
                    "responses": {
                        "200": { "description": "Tile", "content": { MVT_MIME: {} } },
                        "204": { "description": "Empty tile" },
                        "304": { "description": "Not modified" },
                        "404": { "description": "Outside the tile matrix or layer zoom range" },
                    },
                },
            },
        },
    })
}

#[cfg(test)]
mod tests;
