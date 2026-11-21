//! Tests for [`sql`](super): what the generated SQL depends on.

use super::*;

fn ext(trgm: Option<&str>) -> Extensions {
    Extensions { postgis: "public".to_owned(), trgm: trgm.map(str::to_owned) }
}

#[test]
fn every_placeholder_is_filled() {
    for e in [ext(Some("public")), ext(None)] {
        let sql = functions("planisphere_geocoder", &e);
        let body = sql.lines().filter(|l| !l.starts_with("--")).collect::<Vec<_>>().join("\n");
        assert!(!body.contains('@'), "{body}");
        assert!(sql.contains("CREATE OR REPLACE FUNCTION \"planisphere_geocoder\".address_search(params jsonb) RETURNS jsonb"));
        assert!(sql.contains("CREATE OR REPLACE FUNCTION \"planisphere_geocoder\".address_reverse(params jsonb) RETURNS jsonb"));
    }
}

#[test]
fn comments_are_planisphere_function_metadata() {
    let sql = functions("geo", &ext(None));
    let comments: Vec<&str> = sql
        .lines()
        .filter_map(|l| l.strip_prefix("COMMENT ON FUNCTION "))
        .filter_map(|l| l.split_once(" IS '").map(|(_, json)| json.trim_end_matches("';")))
        .collect();
    assert_eq!(comments.len(), 2);
    for json in comments {
        let meta: crate::functions::FunctionMeta = serde_json::from_str(json).expect(json);
        assert!(meta.public, "{json}");
        assert!(meta.description.is_some_and(|d| !d.is_empty()));
    }
}

#[test]
fn street_matching_follows_pg_trgm() {
    let fuzzy = functions("geo", &ext(Some("extensions")));
    assert!(fuzzy.contains("a.street OPERATOR(\"extensions\".%) v_street"));
    assert!(fuzzy.contains("\"extensions\".similarity(a.street, v_street)"));
    assert!(fuzzy.contains("SET search_path = \"geo\", \"public\", \"extensions\", pg_temp"));

    let exact = functions("geo", &ext(None));
    assert!(exact.contains("lower(a.street) = lower(v_street)"));
    assert!(!exact.contains("similarity("));
    assert!(exact.contains("SET search_path = \"geo\", \"public\", pg_temp"));

    let same = functions("geo", &ext(Some("public")));
    assert!(same.contains("SET search_path = \"geo\", \"public\", pg_temp"), "no duplicate entry");
}

#[test]
fn schema_ddl_picks_the_street_index() {
    let fuzzy = schema("geo", &ext(Some("public")));
    assert!(fuzzy.contains("USING gin (street \"public\".gin_trgm_ops)"));
    assert!(fuzzy.contains("DROP INDEX IF EXISTS \"geo\".addresses_street_lower_idx"));
    let exact = schema("geo", &ext(None));
    assert!(
        exact.contains("addresses_street_lower_idx ON \"geo\".addresses (country, lower(street))")
    );
    assert!(!exact.contains("gin_trgm_ops"));
    for ddl in [fuzzy, exact] {
        assert!(ddl.contains("geom \"public\".geography(Point, 4326) NOT NULL"));
        assert!(ddl.contains("USING gist (geom)"));
        assert!(ddl.contains("(country, postcode)"));
    }
}

#[test]
fn identifiers_are_quoted() {
    assert_eq!(quote("geo"), "\"geo\"");
    assert_eq!(quote("we\"ird"), "\"we\"\"ird\"");
}
