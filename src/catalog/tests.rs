use std::sync::Arc;

use super::*;
use crate::extensions::{Catalog as ExtCatalog, classify};
use crate::layers::resolve;
use crate::layers::test_support::candidate;
use crate::server::test_support::catalog;

fn layers(specs: &[(&str, Option<&str>)]) -> Vec<Layer> {
    resolve(specs.iter().map(|(name, comment)| candidate("tiles", name, &["integer"; 3], *comment)))
}

fn with_extensions(mut c: Catalog, installed: &[(&str, &str)]) -> Catalog {
    c.extensions = classify(&ExtCatalog {
        rows: installed
            .iter()
            .map(|(n, v)| ((*n).to_owned(), Some((*v).to_owned()), Some((*v).to_owned())))
            .collect(),
        ..ExtCatalog::default()
    });
    c
}

#[test]
fn diffs_layers_extensions_and_style() {
    let old = with_extensions(
        catalog(layers(&[("roads", None), ("rivers", None), ("cities", None)])),
        &[("postgis", "3.6.4")],
    );
    let new = with_extensions(
        catalog(layers(&[
            ("roads", None),
            ("cities", Some(r#"{"maxzoom": 12}"#)),
            ("parcels", None),
        ])),
        &[("postgis", "3.6.4"), ("h3", "4.2.3")],
    );
    let changes = diff(&old, &new);
    assert_eq!(changes.added, ["parcels"]);
    assert_eq!(changes.removed, ["rivers"]);
    assert_eq!(changes.changed, ["cities"], "comment metadata changed");
    assert_eq!(changes.extensions, ["h3"]);
    assert!(changes.style, "the automatic style follows the layers");
    assert!(!changes.is_empty());

    let same = catalog(layers(&[("roads", None)]));
    assert!(diff(&same, &catalog(layers(&[("roads", None)]))).is_empty(), "identical rediscovery");

    let mut restyled = catalog(layers(&[("roads", None)]));
    restyled.style = Arc::new(Style { background: None, layers: Vec::new() });
    let changes = diff(&same, &restyled);
    assert!(changes.style && changes.added.is_empty(), "style edits alone count as a change");
}

#[test]
fn snapshots_are_stable_across_swaps() {
    let live = Live::new(
        catalog(layers(&[("roads", None)])),
        Source {
            schemas: Vec::new(),
            style_path: None,
            auth: crate::config::AuthConfig::default(),
            remotes: std::sync::Arc::default(),
            function_schemas: Vec::new(),
        },
    );
    let before = live.snapshot();
    *live.current.write().unwrap() = Arc::new(catalog(layers(&[("parcels", None)])));
    assert!(before.layers.contains_key("roads"), "an in-flight request keeps its generation");
    assert!(live.snapshot().layers.contains_key("parcels"));
}

#[test]
fn local_layers_are_invisible_to_earth_services() {
    let c = catalog(layers(&[("roads", None), ("territories", Some(r#"{"crs": "local"}"#))]));
    assert!(c.layer("territories").is_ok(), "XYZ tiles still serve it");
    assert!(matches!(c.earth_layer("territories"), Err(crate::server::AppError::UnknownLayer(_))));
    assert!(c.earth_layer("roads").is_ok());
    assert_eq!(c.earth_layers().map(|l| l.id.as_str()).collect::<Vec<_>>(), ["roads"]);
}
