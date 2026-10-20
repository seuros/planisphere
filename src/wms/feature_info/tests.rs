//! Tests for [`feature_info`](super).

use serde_json::Map;

use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;
use crate::server::test_support::app;

fn layers() -> BTreeMap<String, Layer> {
    let app = app(resolve([
        candidate("tiles", "roads", &["integer"; 3], None),
        candidate("tiles", "cities", &["integer"; 3], None),
    ]));
    app.catalog.snapshot().layers.clone()
}

fn params(query: &str) -> Params {
    super::super::normalise(
        query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
    )
}

const MAP: &str = "LAYERS=roads,cities&STYLES=&CRS=CRS:84&BBOX=-10,-10,10,10&WIDTH=200&HEIGHT=100";

fn parse_v(version: Version, query: &str) -> Result<(QueryRequest, InfoFormat), WmsError> {
    parse(&params(query), version, &layers(), 4096)
}

#[test]
fn parses_a_query_without_format() {
    let (request, format) = parse_v(
        Version::V130,
        &format!(
            "{MAP}&QUERY_LAYERS=cities&INFO_FORMAT=application/json&I=10&J=99&FEATURE_COUNT=500"
        ),
    )
    .expect("valid");
    assert_eq!(
        (request.i, request.j, request.layers.as_slice()),
        (10, 99, ["cities".to_owned()].as_slice())
    );
    assert_eq!(request.feature_count, MAX_FEATURE_COUNT, "capped");
    assert_eq!(format, InfoFormat::Json);
}

#[test]
fn version_111_uses_x_and_y() {
    let query = format!("{MAP}&QUERY_LAYERS=roads&INFO_FORMAT=text/plain&X=5&Y=6");
    let (request, _) = parse_v(Version::V111, &query.replace("CRS=", "SRS=")).expect("valid");
    assert_eq!((request.i, request.j, request.feature_count), (5, 6, 1));
    assert!(parse_v(Version::V130, &query).is_err(), "1.3.0 needs I and J");
}

#[test]
fn reports_ogc_exception_codes() {
    let ok = "INFO_FORMAT=text/html&I=1&J=1";
    for (query, code) in [
        (format!("{MAP}&QUERY_LAYERS=nope&{ok}"), Some("LayerNotDefined")),
        (
            format!("{}&QUERY_LAYERS=roads&{ok}", MAP.replace("roads,", "")),
            Some("LayerNotQueryable"),
        ),
        (format!("{MAP}&QUERY_LAYERS=roads&INFO_FORMAT=image/png&I=1&J=1"), Some("InvalidFormat")),
        (format!("{MAP}&QUERY_LAYERS=roads&INFO_FORMAT=text/html&I=200&J=1"), Some("InvalidPoint")),
        (format!("{MAP}&QUERY_LAYERS=roads&INFO_FORMAT=text/html&I=1&J=-1"), Some("InvalidPoint")),
        (format!("{MAP}&{ok}"), None),
        (format!("{MAP}&QUERY_LAYERS=roads&{ok}&FEATURE_COUNT=0"), None),
    ] {
        let error = parse_v(Version::V130, &query).expect_err(&query);
        assert_eq!(error.code, code, "{query}: {}", error.message);
    }
}

fn hit(layer: &str, id: u64, name: &str) -> Hit {
    let mut properties = Map::new();
    properties.insert("name".into(), json!(name));
    properties.insert("pop".into(), json!(42));
    Hit {
        layer: layer.into(),
        source_layer: layer.into(),
        id: Some(id),
        properties,
        geometry: json!({"type": "Point", "coordinates": [1.0, 2.0]}),
    }
}

#[test]
fn renders_every_info_format() {
    let layers = ["roads".to_owned(), "cities".to_owned()];
    let hits = [hit("cities", 3, "<Zürich & co>")];

    let geojson: Json =
        serde_json::from_str(&render(InfoFormat::GeoJson, &layers, &hits)).expect("json");
    assert_eq!(geojson["features"][0]["properties"]["name"], "<Zürich & co>");
    assert_eq!(geojson["features"][0]["geometry"]["coordinates"], json!([1.0, 2.0]));

    let plain = render(InfoFormat::Plain, &layers, &hits);
    assert!(
        plain.contains(
            "Layer 'roads'\nLayer 'cities'\n  Feature 3:\n    name = <Zürich & co>\n    pop = 42\n"
        ),
        "{plain}"
    );

    let html = render(InfoFormat::Html, &layers, &hits);
    assert!(html.contains("&lt;Zürich &amp; co&gt;") && !html.contains("<Zürich"), "{html}");
    assert!(html.contains("<h2>roads</h2>\n<p>No features.</p>"));

    let xml = render(InfoFormat::Xml, &layers, &hits);
    let doc = roxmltree::Document::parse(&xml).expect("well-formed XML");
    let feature = doc.descendants().find(|n| n.has_tag_name("Feature")).expect("feature");
    assert_eq!(feature.attribute("id"), Some("3"));
}
