//! Tests for [`remote`](super).

use jsonwebtoken::Algorithm;
use serde_json::json;

use super::*;
use crate::auth::test_support::{
    ED_PRIVATE, JwksServer, OTHER_ED_PRIVATE, jwks, now, sign, url_issuer,
};
use crate::auth::{AuthError, Verifier};

fn config(url: &str) -> AuthConfig {
    AuthConfig { issuers: vec![url_issuer("rotating", url)], ..AuthConfig::default() }
}

fn token(key: &[u8], kid: &str) -> String {
    let claims = json!({ "iss": "rotating", "aud": "planisphere", "exp": now() + 600 });
    sign(Algorithm::EdDSA, key, Some(kid), &claims)
}

async fn eventually(verifier: &Verifier, token: &str) -> Result<(), AuthError> {
    for _ in 0..100 {
        if verifier.verify(token).is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    verifier.verify(token).map(drop)
}

#[tokio::test]
async fn an_unknown_kid_pulls_in_the_rotated_key() {
    let server = JwksServer::start(&jwks(&["2026-09"])).await;
    let config = config(&server.url);
    let remotes = Remotes::start_with(&config, Duration::ZERO).await.expect("initial fetch");
    let verifier = Verifier::load(&config, &remotes).expect("verifier");
    assert!(verifier.verify(&token(ED_PRIVATE, "2026-09")).is_ok());

    server.serve(200, &jwks(&["2026-09", "2026-10"]));
    let rotated = token(OTHER_ED_PRIVATE, "2026-10");
    let first = verifier.verify(&rotated).unwrap_err();
    assert!(first.to_string().contains("refreshing"), "{first}");
    eventually(&verifier, &rotated).await.expect("rotated key accepted after refresh");
    assert_eq!(server.hits(), 2);
}

#[tokio::test]
async fn unknown_kids_cannot_hammer_the_issuer() {
    let server = JwksServer::start(&jwks(&["2026-09"])).await;
    let config = config(&server.url);
    let remotes = Remotes::start_with(&config, Duration::from_secs(3600)).await.expect("fetch");
    let verifier = Verifier::load(&config, &remotes).expect("verifier");
    for i in 0..50 {
        assert!(verifier.verify(&token(OTHER_ED_PRIVATE, &format!("forged-{i}"))).is_err());
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(server.hits(), 1, "only the startup fetch");
}

#[tokio::test]
async fn a_failed_or_garbage_refresh_keeps_the_last_good_keys() {
    let server = JwksServer::start(&jwks(&["2026-09"])).await;
    let config = config(&server.url);
    let remotes = Remotes::start_with(&config, Duration::ZERO).await.expect("fetch");
    let verifier = Verifier::load(&config, &remotes).expect("verifier");
    let set = remotes.get("rotating").expect("set");

    server.serve(500, b"oops");
    assert!(set.refetch().await.is_err());
    server.serve(200, b"{\"keys\": []}");
    assert!(!set.refetch().await.expect("fetched"), "unusable set is not swapped in");
    assert!(verifier.verify(&token(ED_PRIVATE, "2026-09")).is_ok());
}

#[tokio::test]
async fn startup_fails_when_the_issuer_is_unreachable_or_unusable() {
    let server = JwksServer::start(b"not json").await;
    let error = Remotes::start(&config(&server.url)).await.unwrap_err();
    assert!(error.to_string().contains("rotating"), "{error}");
    server.serve(404, b"");
    assert!(Remotes::start(&config(&server.url)).await.is_err());
}

#[tokio::test]
async fn reloads_reuse_the_fetched_set() {
    let server = JwksServer::start(&jwks(&["2026-09"])).await;
    let config = config(&server.url);
    let remotes = Remotes::start(&config).await.expect("fetch");
    let first = Verifier::load(&config, &remotes).expect("verifier");
    let second = Verifier::load(&config, &remotes).expect("verifier");
    assert_eq!(server.hits(), 1, "a reload does not refetch");
    assert_eq!(first.fingerprint(), second.fingerprint());
}

#[test]
fn a_url_issuer_needs_its_set() {
    let error =
        Verifier::load(&config("https://issuer.example/jwks"), &Remotes::default()).unwrap_err();
    assert!(error.to_string().contains("never fetched"), "{error}");
}
