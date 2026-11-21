//! Tests for [`extract`](super). `addresses.osm.pbf` comes from
//! `testdata/make_addresses_pbf.py`.

use std::path::PathBuf;

use super::*;

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/geocoder/testdata/addresses.osm.pbf")
}

#[test]
fn keeps_nodes_with_a_housenumber_or_a_postcode() {
    let full = address(
        1,
        6.13,
        49.61,
        [
            ("addr:housenumber", "12"),
            ("addr:street", "Rue du Fossé"),
            ("addr:postcode", "1536"),
            ("addr:city", "Luxembourg"),
            ("name", "ignored"),
        ],
    )
    .expect("address");
    assert_eq!(full.housenumber.as_deref(), Some("12"));
    assert_eq!(full.street.as_deref(), Some("Rue du Fossé"));
    assert_eq!(full.postcode.as_deref(), Some("1536"));
    assert_eq!(full.city.as_deref(), Some("Luxembourg"));
    assert_eq!((full.osm_id, full.lon, full.lat), (1, 6.13, 49.61));

    assert!(address(2, 0.0, 0.0, [("addr:postcode", "1536")]).is_some());
    assert!(address(3, 0.0, 0.0, [("addr:housenumber", "4b")]).is_some());
}

#[test]
fn drops_nodes_without_one() {
    assert!(address(1, 0.0, 0.0, [("addr:street", "Main Street"), ("addr:city", "X")]).is_none());
    assert!(address(2, 0.0, 0.0, [("amenity", "bench")]).is_none());
    assert!(address(3, 0.0, 0.0, []).is_none());
    assert!(address(4, 0.0, 0.0, [("addr:housenumber", "   ")]).is_none(), "blank is absent");
}

#[test]
fn trims_values_and_upper_cases_postcodes() {
    let found =
        address(1, 0.0, 0.0, [("addr:postcode", " sw1a 1aa "), ("addr:street", " High St ")])
            .expect("address");
    assert_eq!(found.postcode.as_deref(), Some("SW1A 1AA"));
    assert_eq!(found.street.as_deref(), Some("High St"));
}

#[test]
fn reads_plain_and_dense_nodes_from_a_pbf() {
    let mut batches = Vec::new();
    let summary = read(&fixture(), 2, |batch| {
        batches.push(batch);
        true
    })
    .expect("reads");
    assert_eq!(summary.replication_timestamp, Some(1_763_683_200));
    assert_eq!(summary.nodes, 6);
    assert_eq!(summary.addresses, 3);

    let found: Vec<Address> = batches.into_iter().flatten().collect();
    let ids: Vec<i64> = found.iter().map(|a| a.osm_id).collect();
    assert_eq!(ids, [101, 201, 203]);
    let plain = &found[0];
    assert_eq!(plain.street.as_deref(), Some("Rue du Fossé"));
    assert!((plain.lat - 49.6116).abs() < 1e-7 && (plain.lon - 6.1319).abs() < 1e-7);
    assert_eq!(found[1].postcode.as_deref(), Some("L-4002"));
    let dense = &found[2];
    assert_eq!(dense.housenumber.as_deref(), Some("3a"));
    assert_eq!(dense.street, None, "blank street dropped");
    assert_eq!(dense.city.as_deref(), Some("Esch-sur-Alzette"));
    assert!((dense.lat - 49.5002).abs() < 1e-7 && (dense.lon - 6.0002).abs() < 1e-7);
}

#[test]
fn a_sink_can_stop_the_read() {
    let mut calls = 0;
    let summary = read(&fixture(), 1, |_| {
        calls += 1;
        false
    })
    .expect("reads");
    assert_eq!(calls, 1);
    assert_eq!(summary.addresses, 3, "one block, counted before the sink declined");
}

#[test]
fn missing_and_corrupt_files_are_errors() {
    assert!(read(std::path::Path::new("/nonexistent.osm.pbf"), 10, |_| true).is_err());
    let dir = tempfile::TempDir::new().unwrap();
    let junk = dir.path().join("junk.osm.pbf");
    std::fs::write(&junk, b"\x00\x00\x00\x05hello world").unwrap();
    assert!(read(&junk, 10, |_| true).is_err());
}
