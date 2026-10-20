use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;
use crate::server::test_support::app;

fn caps(version: Version) -> String {
    let layers = resolve([
        candidate(
            "tiles",
            "roads",
            &["integer"; 3],
            Some(r#"{"description": "R & D", "minzoom": 4, "bounds": [0, 10, 20, 30]}"#),
        ),
        candidate("tiles", "cities", &["integer"; 3], None),
    ]);
    document(&app(layers), version, "http://h")
}

#[test]
fn v130_is_well_formed_and_ordered() {
    let xml = caps(Version::V130);
    let doc = roxmltree::Document::parse(&xml).expect("well-formed XML");
    let root = doc.root_element();
    assert_eq!(root.tag_name().name(), "WMS_Capabilities");
    assert_eq!(root.tag_name().namespace(), Some("http://www.opengis.net/wms"));
    let named: Vec<_> = root
        .descendants()
        .filter(|n| n.has_tag_name("Layer") && n.children().any(|c| c.has_tag_name("Name")))
        .collect();
    assert_eq!(named.len(), 2);
    let roads =
        named.iter().find(|l| l.children().any(|c| c.text() == Some("roads"))).expect("roads");
    let order: Vec<&str> =
        roads.children().filter(roxmltree::Node::is_element).map(|c| c.tag_name().name()).collect();
    assert_eq!(
        order,
        [
            "Name",
            "Title",
            "Abstract",
            "EX_GeographicBoundingBox",
            "BoundingBox",
            "BoundingBox",
            "BoundingBox",
            "Style",
            "MaxScaleDenominator"
        ],
        "XSD sequence order"
    );
    let bbox_4326 =
        roads.children().find(|c| c.attribute("CRS") == Some("EPSG:4326")).expect("4326 box");
    assert_eq!(
        (bbox_4326.attribute("minx"), bbox_4326.attribute("miny")),
        (Some("10"), Some("0")),
        "lat,lon order"
    );
    assert!(xml.contains("R &amp; D"), "abstract escaped");
}

#[test]
fn v111_uses_legacy_elements() {
    let xml = caps(Version::V111);
    let doc = roxmltree::Document::parse_with_options(
        &xml,
        roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    )
    .expect("well-formed XML");
    assert_eq!(doc.root_element().tag_name().name(), "WMT_MS_Capabilities");
    assert!(
        xml.contains("<Name>OGC:WMS</Name>")
            && xml.contains("<LatLonBoundingBox minx=\"0\" miny=\"10\"")
    );
    assert!(!xml.contains("MaxScaleDenominator") && !xml.contains("<CRS>"));
}

#[test]
fn scale_denominator_matches_wmts_well_known_scale_set() {
    // GoogleMapsCompatible level 0 (256 px tiles) is 559082264.028717; 512 px zoom z = level z+1.
    assert!((max_scale_denominator(0) - 559_082_264.028_717 / 2.0).abs() < 1e-3);
}
