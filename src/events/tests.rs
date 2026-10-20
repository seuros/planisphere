use std::sync::Arc;

use serde_json::{Map, json};

use super::*;
use crate::auth::Verifier;
use crate::layers::resolve;
use crate::layers::test_support::candidate;
use crate::server::test_support::catalog;

fn catalog_with_auth(auth: bool) -> Catalog {
    let mut c = catalog(resolve([
        candidate("tiles", "depots", &["integer"; 3], None),
        candidate("tiles", "cities", &["integer"; 3], Some(r#"{"public": true}"#)),
    ]));
    if auth {
        c.verifier = Arc::new(
            Verifier::load(&crate::auth::test_support::config(), &crate::auth::Remotes::default())
                .unwrap(),
        );
    }
    c
}

fn subscriber(tenant: Option<&str>, layers: Option<&[&str]>) -> Subscriber {
    let claims = tenant.map(|t| {
        let mut map = Map::new();
        map.insert("tenant".into(), json!(t));
        Claims::trusted(&map)
    });
    Subscriber { layers: layers.map(|l| l.iter().map(|s| (*s).to_owned()).collect()), claims }
}

fn change(layer: &str, tenant: Option<&str>) -> Change {
    Change { layer: layer.into(), tenant: tenant.map(str::to_owned), bbox: None }
}

#[test]
fn delivers_tenant_changes_only_to_that_tenant() {
    let cat = catalog_with_auth(true);
    let acme = subscriber(Some("acme"), None);
    let globex = subscriber(Some("globex"), None);
    let anonymous = subscriber(None, None);
    let cases = [
        (change("depots", Some("acme")), [true, false, false]),
        (change("depots", Some("globex")), [false, true, false]),
        (change("depots", None), [true, true, false]),
        (change("cities", Some("acme")), [true, true, true]),
        (change("cities", None), [true, true, true]),
        (change("unknown", None), [false, false, false]),
    ];
    for (c, expected) in cases {
        let got = [&acme, &globex, &anonymous].map(|s| visible(&c, s, &cat));
        assert_eq!(got, expected, "{c:?} to [acme, globex, anonymous]");
    }
}

#[test]
fn respects_layer_subscriptions_and_auth_off() {
    let cat = catalog_with_auth(true);
    let only_cities = subscriber(Some("acme"), Some(&["cities"]));
    assert!(!visible(&change("depots", Some("acme")), &only_cities, &cat), "not subscribed");
    assert!(visible(&change("cities", None), &only_cities, &cat));

    let open = catalog_with_auth(false);
    assert!(
        visible(&change("depots", Some("acme")), &subscriber(None, None), &open),
        "auth off: everything visible"
    );
}

#[test]
fn parses_payloads() {
    let full = r#"{"layer": "depots", "tenant": "acme", "bbox": [2, 48, 3, 49]}"#;
    assert_eq!(
        parse(full),
        Some(Change {
            layer: "depots".into(),
            tenant: Some("acme".into()),
            bbox: Some([2.0, 48.0, 3.0, 49.0])
        })
    );
    assert_eq!(parse(r#"{"layer": "x"}"#).map(|c| c.tenant), Some(None));
    assert_eq!(
        parse(r#"{"layer" : "cities", "tenant" : null, "bbox" : null}"#).map(|c| c.layer),
        Some("cities".into()),
        "json_build_object spacing"
    );
    for bad in ["", "nope", r#"{"tenant": "acme"}"#, r#"{"layer": 3}"#] {
        assert_eq!(parse(bad), None, "{bad:?}");
    }
}

#[test]
fn change_events_omit_the_tenant() {
    let data = serde_json::to_string(&ChangeEvent { layer: "depots", bbox: None }).unwrap();
    assert_eq!(data, r#"{"layer":"depots"}"#, "subscribers never learn other tenants' ids");
}
