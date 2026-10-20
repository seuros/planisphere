use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;
use crate::server::test_support::app;

fn test_app() -> App {
    app(resolve([
        candidate("tiles", "roads", &["integer"; 3], None),
        candidate("tiles", "cities", &["integer"; 3], None),
        candidate("tiles", "territories", &["integer"; 3], Some(r#"{"crs": "local"}"#)),
    ]))
}

fn params(query: &str) -> Params {
    normalise(
        query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
    )
}

const BASE: &str = "LAYERS=roads,cities&STYLES=&WIDTH=256&HEIGHT=128&FORMAT=image/png";

#[test]
fn negotiates_versions() {
    for (requested, expected) in [
        (None, Version::V130),
        (Some("1.3.0"), Version::V130),
        (Some("2.0.0"), Version::V130),
        (Some("1.1.1"), Version::V111),
        (Some("1.1.0"), Version::V111),
        (Some("1.0.0"), Version::V111),
        (Some("garbage"), Version::V111),
    ] {
        assert_eq!(Version::negotiate(requested), expected, "{requested:?}");
    }
}

#[test]
fn applies_axis_order_per_version_and_crs() {
    let app = test_app();
    let cases = [
        (Version::V130, "CRS=EPSG:4326&BBOX=10,0,30,20", Crs::LonLat, [0.0, 10.0, 20.0, 30.0]),
        (Version::V130, "CRS=CRS:84&BBOX=0,10,20,30", Crs::LonLat, [0.0, 10.0, 20.0, 30.0]),
        (Version::V111, "SRS=EPSG:4326&BBOX=0,10,20,30", Crs::LonLat, [0.0, 10.0, 20.0, 30.0]),
        (Version::V130, "crs=epsg:3857&bbox=-1,-2,3,4", Crs::WebMercator, [-1.0, -2.0, 3.0, 4.0]),
        (Version::V111, "CRS=EPSG:900913&BBOX=-1,-2,3,4", Crs::WebMercator, [-1.0, -2.0, 3.0, 4.0]),
    ];
    for (version, extra, crs, bbox) in cases {
        let request = parse_get_map(
            &params(&format!("{BASE}&{extra}")),
            version,
            &app.catalog.snapshot().layers,
            app.wms.max_size,
        )
        .unwrap_or_else(|e| panic!("{extra}: {e:?}"));
        assert_eq!((request.crs, request.bbox), (crs, bbox), "{version:?} {extra}");
        assert_eq!((request.width, request.height, request.layers.len()), (256, 128, 2));
    }
}

#[test]
fn reports_ogc_exception_codes() {
    let app = test_app();
    let ok = "CRS=CRS:84&BBOX=0,0,1,1";
    let cases: &[(Version, String, Option<&str>)] = &[
        (
            Version::V130,
            format!("LAYERS=nope&STYLES=&WIDTH=1&HEIGHT=1&FORMAT=image/png&{ok}"),
            Some("LayerNotDefined"),
        ),
        (
            Version::V130,
            format!("LAYERS=territories&STYLES=&WIDTH=1&HEIGHT=1&FORMAT=image/png&{ok}"),
            Some("LayerNotDefined"),
        ),
        (Version::V130, format!("{BASE}&CRS=EPSG:2056&BBOX=0,0,1,1"), Some("InvalidCRS")),
        (Version::V111, format!("{BASE}&SRS=EPSG:2056&BBOX=0,0,1,1"), Some("InvalidSRS")),
        (
            Version::V130,
            format!("{}&{ok}", BASE.replace("image/png", "image/gif")),
            Some("InvalidFormat"),
        ),
        (
            Version::V130,
            format!("{}&{ok}", BASE.replace("STYLES=", "STYLES=fancy,")),
            Some("StyleNotDefined"),
        ),
        (Version::V130, format!("{}&{ok}", BASE.replace("STYLES=", "STYLES=default")), None),
        (Version::V130, format!("{}&{ok}", BASE.replace("STYLES=&", "")), None),
        (Version::V130, format!("{BASE}&CRS=CRS:84&BBOX=1,0,0,1"), None),
        (Version::V130, format!("{BASE}&CRS=CRS:84&BBOX=0,0,1"), None),
        (Version::V130, format!("{}&{ok}", BASE.replace("WIDTH=256", "WIDTH=99999")), None),
        (Version::V130, format!("{BASE}&{ok}&TRANSPARENT=maybe"), None),
        (Version::V130, format!("{BASE}&{ok}&BGCOLOR=red"), None),
    ];
    for (version, query, code) in cases {
        let error = parse_get_map(
            &params(query),
            *version,
            &app.catalog.snapshot().layers,
            app.wms.max_size,
        )
        .expect_err(query);
        assert_eq!(error.code, *code, "{query}: {}", error.message);
    }
}

#[test]
fn accepts_lenient_but_valid_requests() {
    let app = test_app();
    let base = format!("{BASE}&CRS=CRS:84&BBOX=0,0,1,1");
    let v111_no_styles = base.replace("STYLES=&", "");
    assert!(
        parse_get_map(
            &params(&v111_no_styles),
            Version::V111,
            &app.catalog.snapshot().layers,
            app.wms.max_size
        )
        .is_ok(),
        "STYLES optional in 1.1.1"
    );
    let styled =
        base.replace("STYLES=", "STYLES=default,DEFAULT") + "&TRANSPARENT=true&BGCOLOR=0x00FF00";
    let request = parse_get_map(
        &params(&styled),
        Version::V130,
        &app.catalog.snapshot().layers,
        app.wms.max_size,
    )
    .expect("valid");
    assert!(request.transparent);
    assert_eq!(request.background, Some(Color::rgb(0, 255, 0)));
}

#[test]
fn renders_exception_reports() {
    let response = WmsError::new(Some("InvalidCRS"), "bad <crs>").into_response(Version::V130);
    assert_eq!(response.status(), StatusCode::OK);
    let unavailable =
        WmsError::from_app(&AppError::Unavailable { reason: "circuit open", retry_after_secs: 7 });
    let response = unavailable.into_response(Version::V111);
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers().get("retry-after").map(|v| v.to_str().unwrap()), Some("7"));
}

async fn body_of(app: App, query: &str) -> String {
    use rama::http::body::util::BodyExt as _;
    let raw = query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    let response = handle(State(Arc::new(app)), Query(raw), None, HeaderMap::new()).await;
    let bytes = response.into_body().collect().await.expect("body").to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf-8")
}

#[tokio::test]
async fn only_get_capabilities_may_omit_version() {
    let getmap = format!("REQUEST=GetMap&{BASE}&CRS=CRS:84&BBOX=0,0,1,1");
    let body = body_of(test_app(), &getmap).await;
    assert!(body.contains("missing VERSION parameter"), "{body}");
    let info = "REQUEST=GetFeatureInfo&QUERY_LAYERS=cities&I=0&J=0";
    assert!(body_of(test_app(), info).await.contains("missing VERSION parameter"));
    let caps = body_of(test_app(), "SERVICE=WMS&REQUEST=GetCapabilities").await;
    assert!(caps.contains("<WMS_Capabilities"), "{caps}");
}
