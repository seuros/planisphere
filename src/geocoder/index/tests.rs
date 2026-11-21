//! Tests for [`index`](super), against a trimmed copy of Geofabrik's index.

use std::assert_matches;

use super::*;

const INDEX: &[u8] = include_bytes!("../testdata/geofabrik-index.json");

#[test]
fn resolves_a_country_to_its_whole_country_extract() {
    let lu = resolve(INDEX, "LU", None).expect("luxembourg");
    assert_eq!(lu.id, "luxembourg");
    assert_eq!(lu.name, "Luxembourg");
    assert_eq!(
        lu.pbf_url,
        "https://download.geofabrik.de/europe/luxembourg/luxembourg-latest.osm.pbf"
    );
    assert_eq!(lu.countries, ["LU"]);
}

#[test]
fn overseas_codes_resolve_to_their_own_extract() {
    // guyane sits under france but has its own alpha-2; FR still means all of France.
    assert_eq!(resolve(INDEX, "GF", None).unwrap().id, "guyane");
    assert_eq!(resolve(INDEX, "FR", None).unwrap().id, "france");
}

#[test]
fn sub_regions_never_match_a_country_code() {
    // us/georgia has only iso3166-2 US-GA; GE is the country.
    assert_eq!(resolve(INDEX, "GE", None).unwrap().id, "georgia");
    assert_matches!(resolve(INDEX, "US", None), Err(IndexError::NotFound(c)) if c == "US");
}

#[test]
fn multi_country_extracts_match_each_code() {
    let gm = resolve(INDEX, "GM", None).expect("gambia");
    assert_eq!(gm.id, "senegal-and-gambia");
    assert_eq!(gm.countries, ["SN", "GM"]);
}

#[test]
fn array_codes_are_accepted() {
    assert_eq!(resolve(INDEX, "XA", None).unwrap().id, "array-land");
}

#[test]
fn a_match_nested_under_another_match_loses_to_its_parent() {
    assert_eq!(resolve(INDEX, "XP", None).unwrap().id, "parentland");
}

#[test]
fn extracts_without_a_pbf_are_skipped() {
    assert_matches!(resolve(INDEX, "XN", None), Err(IndexError::NotFound(_)));
}

#[test]
fn ambiguous_codes_need_an_explicit_region() {
    let error = resolve(INDEX, "PF", None).unwrap_err();
    assert_matches!(
        &error,
        IndexError::Ambiguous { candidates, .. }
            if candidates == &["ile-de-clipperton", "polynesie-francaise"]
    );
    assert!(error.to_string().contains("[geocoder.extracts] PF"), "{error}");
    let pf = resolve(INDEX, "PF", Some("polynesie-francaise")).expect("override");
    assert_eq!(pf.id, "polynesie-francaise");
    assert_matches!(
        resolve(INDEX, "PF", Some("tahiti")),
        Err(IndexError::UnknownRegion { id, .. }) if id == "tahiti"
    );
}

#[test]
fn malformed_index_is_a_parse_error() {
    assert_matches!(
        resolve(b"{\"type\":\"FeatureCollection\"}", "LU", None),
        Err(IndexError::Parse(_))
    );
    assert_matches!(resolve(b"<html>", "LU", None), Err(IndexError::Parse(_)));
}
