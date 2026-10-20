use std::assert_matches;

use super::test_support::candidate;
use super::*;

#[test]
fn matches_tile_signatures() {
    const CASES: &[(&[&str], Option<Signature>)] = &[
        (&["integer", "integer", "integer"], Some(Signature::Xyz)),
        (&["integer", "integer", "integer", "json"], Some(Signature::XyzJson)),
        (&["integer", "integer", "integer", "jsonb"], Some(Signature::XyzJsonb)),
        (&["bigint", "integer", "integer"], None),
        (&["integer", "integer", "integer", "text"], None),
        (&["integer", "integer"], None),
    ];
    for (args, expected) in CASES {
        let args: Vec<String> = args.iter().map(|&a| a.to_owned()).collect();
        assert_eq!(match_signature(&args), *expected, "args: {args:?}");
    }
}

#[test]
fn parses_comment_metadata() {
    assert_eq!(parse_meta(None), Ok(LayerMeta::defaults()));
    assert_eq!(
        parse_meta(Some("Roads of the world")).unwrap().description.as_deref(),
        Some("Roads of the world")
    );
    let meta = parse_meta(Some(r#"{"minzoom": 4, "maxzoom": 14, "attribution": "OSM"}"#)).unwrap();
    assert_eq!((meta.minzoom, meta.maxzoom), (4, 14));
    assert_eq!(meta.bounds, LayerMeta::default_bounds());

    assert_matches!(
        parse_meta(Some(r#"{"minzoom": 9, "maxzoom": 3}"#)),
        Err(MetaError::ZoomRange { .. })
    );
    assert_matches!(parse_meta(Some(r#"{"maxzoom": 25}"#)), Err(MetaError::ZoomRange { .. }));
    assert_matches!(parse_meta(Some(r#"{"bogus": 1}"#)), Err(MetaError::Json(_)));
    assert_eq!(parse_meta(Some(r#"{"crs": "local"}"#)).unwrap().crs, LayerCrs::Local);
    assert_eq!(parse_meta(None).unwrap().crs, LayerCrs::Earth);
    assert_matches!(parse_meta(Some(r#"{"crs": "mars"}"#)), Err(MetaError::Json(_)));
}

#[test]
fn resolves_layers_and_skips_rejects() {
    let layers = resolve([
        candidate("tiles", "roads", &["integer", "integer", "integer"], None),
        candidate("tiles", "pois", &["integer", "integer", "integer", "json"], None),
        candidate("tiles", "not_a_tile", &["text"], None),
        candidate("tiles", "bad_meta", &["integer", "integer", "integer"], Some("{oops")),
        candidate("other", "roads", &["integer", "integer", "integer"], None),
    ]);
    let ids: Vec<&str> = layers.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids, ["pois", "roads"]);
    assert_eq!(layers[1].schema, "tiles", "first schema wins on duplicate names");
    assert_eq!(layers[0].sql, r#"SELECT "tiles"."pois"($1, $2, $3, $4::json)"#);
    assert_eq!(layers[1].sql, r#"SELECT "tiles"."roads"($1, $2, $3)"#);
}

#[test]
fn quotes_identifiers() {
    assert_eq!(quote_ident(r#"we"ird"#), r#""we""ird""#);
}

#[test]
fn titles_fall_back_to_the_id() {
    let titled = parse_meta(Some(r#"{"title": "cite:Lakes"}"#)).unwrap();
    assert_eq!(titled.title("Lakes"), "cite:Lakes");
    assert_eq!(parse_meta(None).unwrap().title("Lakes"), "Lakes");
}

#[test]
fn point_bounds_are_widened_to_a_usable_box() {
    let point = parse_meta(Some(r#"{"bounds": [0.0002, 0.0007, 0.0002, 0.0007]}"#)).unwrap();
    let [w, s, e, n] = point.bounds;
    assert!(w < 0.0002 && e > 0.0002 && s < 0.0007 && n > 0.0007, "{:?}", point.bounds);
    assert!((e - w - 0.0002).abs() < 1e-12);
    let edge = parse_meta(Some(r#"{"bounds": [180, 10, 180, 20]}"#)).unwrap();
    assert!(edge.bounds[2] <= 180.0 && edge.bounds[0] < 180.0, "clamped: {:?}", edge.bounds);
    let normal = parse_meta(Some(r#"{"bounds": [1, 2, 3, 4]}"#)).unwrap();
    assert_eq!(normal.bounds, [1.0, 2.0, 3.0, 4.0]);
}
