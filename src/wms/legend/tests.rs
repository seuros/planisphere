//! Tests for [`legend`](super).

use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;
use crate::server::test_support::app;

fn test_app() -> App {
    app(resolve([
        candidate("tiles", "roads", &["integer"; 3], None),
        candidate("tiles", "Odd Name", &["integer"; 3], None),
        candidate("tiles", "territories", &["integer"; 3], Some(r#"{"crs": "local"}"#)),
    ]))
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

#[test]
fn reports_ogc_exception_codes() {
    let app = test_app();
    let layers = app.catalog.snapshot().layers.clone();
    for (query, code) in [
        ("LAYER=nope&FORMAT=image/png", Some("LayerNotDefined")),
        ("LAYER=territories&FORMAT=image/png", Some("LayerNotDefined")),
        ("LAYER=roads&FORMAT=image/gif", Some("InvalidFormat")),
        ("LAYER=roads&FORMAT=image/png&STYLE=fancy", Some("StyleNotDefined")),
        ("LAYER=roads&FORMAT=image/png&WIDTH=0", None),
        ("LAYER=roads&FORMAT=image/png&SCALE=-1", None),
        ("FORMAT=image/png", None),
    ] {
        let error = parse(&params(query), &layers).err().expect(query);
        assert_eq!(error.code, code, "{query}: {}", error.message);
    }
    let ok = parse(
        &params("LAYER=roads&FORMAT=image/png8&STYLE=default&WIDTH=16&HEIGHT=12&TRANSPARENT=TRUE"),
        &layers,
    )
    .expect("valid");
    assert_eq!((ok.swatch, ok.format, ok.background), ((16, 12), ImageFormat::Png8, None));
}

#[test]
fn scale_denominators_map_back_to_zoom() {
    // The capabilities advertise 559 082 264 at zoom 0 (512 px tiles, 0.28 mm pixels).
    for z in [0.0_f64, 5.0, 12.0] {
        let resolution = 2.0 * HALF_WORLD / (512.0 * z.exp2());
        assert!((scale_to_zoom(resolution / PIXEL_METRES) - z).abs() < 1e-9, "zoom {z}");
    }
}

#[test]
fn renders_the_automatic_style_and_advertises_it() {
    let app = test_app();
    let request = parse(&params("LAYER=roads&FORMAT=image/png"), &app.catalog.snapshot().layers)
        .expect("valid");
    let png = image(&app, &request).expect("drawn").expect("not empty");
    assert_eq!(&png[1..4], b"PNG");

    let catalog = app.catalog.snapshot();
    let layer = &catalog.layers["Odd Name"];
    let url = legend_url(&app, layer, "https://maps.example", Version::V130);
    assert!(url.starts_with(r#"<LegendURL width=""#), "{url}");
    assert!(url.contains("LAYER=Odd%20Name"), "layer ids are percent-encoded: {url}");
    assert!(url.contains("&amp;REQUEST=GetLegendGraphic"), "and XML-escaped: {url}");
}
