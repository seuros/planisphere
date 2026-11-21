//! Tests for [`sql`](super): what the generated SQL depends on.

use super::*;

fn ext(trgm: Option<&str>) -> Extensions {
    Extensions { postgis: "public".to_owned(), trgm: trgm.map(str::to_owned) }
}

#[test]
fn every_placeholder_is_filled() {
    for e in [ext(Some("public")), ext(None)] {
        let sql = functions("planisphere_geocoder", &e);
        assert!(!sql.contains('@'), "{sql}");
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
    assert!(fuzzy.contains("d.street OPERATOR(\"extensions\".%) v_street"));
    assert!(fuzzy.contains("\"extensions\".similarity(d.street, v_street)"));
    assert!(
        fuzzy
            .contains("ORDER BY t.street OPERATOR(\"extensions\".<->) v_street, t.street LIMIT 10")
    );
    assert!(fuzzy.contains("SET search_path = \"geo\", \"public\", \"extensions\", pg_temp"));

    let exact = functions("geo", &ext(None));
    assert!(exact.contains("lower(d.street) = lower(v_street)"));
    assert!(exact.contains("lower(t.street) = lower(v_street)"));
    assert!(!exact.contains("similarity("));
    assert!(exact.contains("SET search_path = \"geo\", \"public\", pg_temp"));

    let same = functions("geo", &ext(Some("public")));
    assert!(same.contains("SET search_path = \"geo\", \"public\", pg_temp"), "no duplicate entry");
}

#[test]
fn search_narrows_by_postcode_then_city_then_country() {
    let sql = functions("geo", &ext(Some("public")));
    let postcode =
        sql.find("a.postcode = v_postcode AND a.street IS NOT NULL").expect("postcode pass");
    let city = sql.find("lower(a.city) = v_city AND a.street IS NOT NULL").expect("city pass");
    let wide = sql.find("FROM \"geo\".streets t").expect("country-wide pass");
    assert!(postcode < city && city < wide, "narrowest first");
    let body: String = sql.lines().filter(|l| !l.trim_start().starts_with("--")).collect();
    assert_eq!(body.matches("INTO cand").count(), 3, "one scored query per pass");
    assert!(!sql.contains(
        "FROM \"geo\".addresses a\n             WHERE a.country = v_country AND a.street OPERATOR"
    ));
}

#[test]
fn schema_ddl_picks_the_street_index() {
    let fuzzy = schema("geo", &ext(Some("public")));
    assert!(fuzzy.contains(
        "streets_trgm_idx ON \"geo\".streets \
                   USING gist (street \"public\".gist_trgm_ops)"
    ));
    assert!(fuzzy.contains("DROP INDEX IF EXISTS \"geo\".streets_lower_idx"));
    let exact = schema("geo", &ext(None));
    assert!(exact.contains(
        "streets_lower_idx ON \"geo\".streets \
                   (country, lower(street))"
    ));
    assert!(!exact.contains("gin_trgm_ops") && !exact.contains("gist_trgm_ops"));
    for ddl in [fuzzy, exact] {
        assert!(ddl.contains("geom \"public\".geography(Point, 4326) NOT NULL"));
        assert!(ddl.contains("USING gist (geom)"));
        assert!(ddl.contains("addresses (country, postcode)"));
        assert!(ddl.contains("addresses (country, lower(city))"));
        assert!(ddl.contains("addresses (country, street)"));
        assert!(ddl.contains("DROP INDEX IF EXISTS \"geo\".addresses_street_trgm_idx"));
        assert!(ddl.contains("CREATE INDEX IF NOT EXISTS"), "idempotent");
        assert!(!ddl.contains("CREATE INDEX addresses"), "every index IF NOT EXISTS");
        let drop =
            ddl.find("DROP INDEX IF EXISTS \"geo\".addresses_street_trgm_idx").expect("drop");
        assert!(
            ddl[drop..].lines().all(|l| l.starts_with("DROP INDEX") || l.trim().is_empty()),
            "dropping an addresses index locks readers out until commit: it comes last"
        );
    }
}

#[test]
fn identifiers_are_quoted() {
    assert_eq!(quote("geo"), "\"geo\"");
    assert_eq!(quote("we\"ird"), "\"we\"\"ird\"");
}
