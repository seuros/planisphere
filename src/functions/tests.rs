use super::*;

fn row(schema: &str, function: &str, comment: Option<&str>) -> (String, String, Option<String>) {
    (schema.to_owned(), function.to_owned(), comment.map(str::to_owned))
}

#[test]
fn resolves_metadata_and_duplicates() {
    let functions = resolve([
        row("api", "route", Some(r#"{"description": "Shortest path", "public": true}"#)),
        row("api", "lookup", Some("Find a depot by name")),
        row("api", "broken", Some("{oops")),
        row("other", "route", None),
    ]);
    let ids: Vec<&str> = functions.keys().map(String::as_str).collect();
    assert_eq!(ids, ["lookup", "route"], "bad metadata skipped; first schema wins");
    assert!(functions["route"].meta.public);
    assert_eq!(functions["route"].schema, "api");
    assert_eq!(functions["lookup"].meta.description.as_deref(), Some("Find a depot by name"));
    assert_eq!(functions["route"].sql, r#"SELECT "api"."route"($1::jsonb)"#);
}

#[test]
fn serves_feature_collections_as_geojson() {
    let geo = respond(&json!({ "type": "FeatureCollection", "features": [] }), None);
    assert_eq!(geo.headers()["content-type"], "application/geo+json");
    let plain = respond(&json!({ "cost": 3 }), None);
    assert_eq!(plain.headers()["content-type"], "application/json");
}
