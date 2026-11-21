//! Tests for [`fetch`](super).

use super::*;
use crate::auth::test_support::{JwksServer, jwks};

const SECOND: Duration = Duration::from_secs(1);

#[tokio::test]
async fn returns_the_body_of_a_200() {
    let server = JwksServer::start(&jwks(&["2026-09"])).await;
    assert_eq!(get(&server.url, SECOND).await.expect("fetch"), jwks(&["2026-09"]));
}

#[tokio::test]
async fn other_statuses_are_errors() {
    let server = JwksServer::start(b"{}").await;
    server.serve(503, b"down");
    let error = get(&server.url, SECOND).await.unwrap_err();
    assert!(matches!(error, FetchError::Status { status: StatusCode::SERVICE_UNAVAILABLE, .. }));
}

#[tokio::test]
async fn bodies_are_capped() {
    let server = JwksServer::start(&vec![b' '; MAX_BYTES + 1]).await;
    assert!(matches!(get(&server.url, SECOND).await, Err(FetchError::Request { .. })));
}

#[tokio::test]
async fn plain_http_is_only_for_loopback() {
    for url in ["http://issuer.example/jwks.json", "ftp://127.0.0.1/jwks.json", "/jwks.json"] {
        assert!(matches!(get(url, SECOND).await, Err(FetchError::Scheme(_))), "{url}");
    }
    assert!(is_loopback("localhost") && is_loopback("127.0.0.1") && is_loopback("::1"));
    assert!(!is_loopback("10.0.0.1") && !is_loopback("issuer.example"));
    assert!(
        is_metadata("169.254.169.254")
            && is_metadata("169.254.170.2")
            && is_metadata("fd00:ec2::254")
    );
    assert!(!is_metadata("10.0.0.1") && !is_metadata("metadata.example"));
}

#[tokio::test]
async fn unreachable_hosts_fail_instead_of_hanging() {
    // Nothing listens on port 9 (discard) on loopback in CI or dev.
    let error = get("http://127.0.0.1:9/jwks.json", SECOND).await.unwrap_err();
    assert!(matches!(error, FetchError::Request { .. } | FetchError::Timeout { .. }), "{error}");
}

#[tokio::test]
#[ignore = "needs internet access"]
async fn fetches_a_public_jwks_over_tls() {
    let body = get("https://www.googleapis.com/oauth2/v3/certs", Duration::from_secs(10))
        .await
        .expect("fetch");
    let set: jsonwebtoken::jwk::JwkSet = serde_json::from_slice(&body).expect("jwks");
    assert_ne!(set.keys.len(), 0);
}

#[test]
fn redirects_resolve_and_never_downgrade() {
    let from = "https://download.example/europe/lu.osm.pbf";
    assert_eq!(
        redirect_target(from, "/europe/lu/lu.osm.pbf").as_deref(),
        Some("https://download.example/europe/lu/lu.osm.pbf")
    );
    assert_eq!(
        redirect_target(from, "https://mirror.example/lu.osm.pbf").as_deref(),
        Some("https://mirror.example/lu.osm.pbf")
    );
    assert_eq!(
        redirect_target("https://download.example", "/x").as_deref(),
        Some("https://download.example/x")
    );
    assert_eq!(redirect_target(from, "http://169.254.169.254/latest/meta-data/"), None);
    assert_eq!(redirect_target(from, "http://127.0.0.1/x"), None);
    assert_eq!(redirect_target(from, "lu/lu.osm.pbf"), None, "relative paths are not followed");
    assert_eq!(
        redirect_target("http://127.0.0.1:9/a", "http://127.0.0.1:9/b").as_deref(),
        Some("http://127.0.0.1:9/b")
    );
}
