use jsonwebtoken::Algorithm;
use serde_json::json;

use super::test_support::{ED_PRIVATE, ES_PRIVATE, OTHER_ED_PRIVATE, config, now, sign, testdata};
use super::*;

fn claims(iss: &str, extra: &Value) -> Value {
    let mut base = json!({ "iss": iss, "aud": "planisphere", "sub": "alice", "tenant": "acme", "exp": now() + 300 });
    for (k, v) in extra.as_object().expect("object") {
        base[k] = v.clone();
    }
    base
}

#[test]
fn accepts_valid_tokens_from_each_issuer() {
    let verifier = Verifier::load(&config(), &crate::auth::Remotes::default()).expect("keys load");
    assert!(verifier.enabled());
    let ed = sign(
        Algorithm::EdDSA,
        ED_PRIVATE,
        None,
        &claims("hallucination", &json!({ "nation": "Qwendom" })),
    );
    let got = verifier.verify(&ed).expect("valid EdDSA token");
    assert_eq!((got.sub.as_deref(), got.tenant.as_deref()), (Some("alice"), Some("acme")));
    assert!(got.json.contains("\"nation\":\"Qwendom\""), "extra claims pass through: {}", got.json);

    let es = sign(Algorithm::ES256, ES_PRIVATE, None, &claims("commonshare", &json!({})));
    assert!(verifier.verify(&es).is_ok(), "valid ES256 token");
}

#[test]
fn rejects_bad_tokens() {
    let verifier = Verifier::load(&config(), &crate::auth::Remotes::default()).expect("keys load");
    let t = now();
    let cases = [
        (
            "expired",
            sign(
                Algorithm::EdDSA,
                ED_PRIVATE,
                None,
                &claims("hallucination", &json!({ "exp": t - 3600 })),
            ),
        ),
        (
            "not yet valid",
            sign(
                Algorithm::EdDSA,
                ED_PRIVATE,
                None,
                &claims("hallucination", &json!({ "nbf": t + 3600 })),
            ),
        ),
        (
            "wrong audience",
            sign(
                Algorithm::EdDSA,
                ED_PRIVATE,
                None,
                &claims("hallucination", &json!({ "aud": "other" })),
            ),
        ),
        ("untrusted issuer", sign(Algorithm::EdDSA, ED_PRIVATE, None, &claims("evil", &json!({})))),
        (
            "forged: right iss, wrong key",
            sign(Algorithm::EdDSA, OTHER_ED_PRIVATE, None, &claims("hallucination", &json!({}))),
        ),
        (
            "algorithm/key mismatch",
            sign(Algorithm::ES256, ES_PRIVATE, None, &claims("hallucination", &json!({}))),
        ),
        (
            "symmetric algorithm",
            sign(Algorithm::HS256, b"secret", None, &claims("hallucination", &json!({}))),
        ),
        ("garbage", "not.a.token".to_owned()),
    ];
    for (name, token) in cases {
        assert!(
            matches!(verifier.verify(&token), Err(AuthError::Invalid(_))),
            "{name} must be rejected"
        );
    }
    let no_exp = sign(
        Algorithm::EdDSA,
        ED_PRIVATE,
        None,
        &json!({ "iss": "hallucination", "aud": "planisphere" }),
    );
    assert!(verifier.verify(&no_exp).is_err(), "exp is required");
}

#[test]
fn selects_jwks_keys_by_kid_and_ignores_symmetric_ones() {
    let config = AuthConfig {
        issuers: vec![IssuerConfig {
            iss: "rotating".into(),
            public_key: None,
            algorithm: None,
            jwks_file: Some(testdata("jwks.json")),
            jwks_url: None,
            jwks_refresh_secs: 300,
        }],
        ..AuthConfig::default()
    };
    let verifier = Verifier::load(&config, &crate::auth::Remotes::default()).expect("jwks loads");
    let body = claims("rotating", &json!({}));
    for (kid, key) in [("2026-09", ED_PRIVATE), ("2026-10", OTHER_ED_PRIVATE)] {
        assert!(
            verifier.verify(&sign(Algorithm::EdDSA, key, Some(kid), &body)).is_ok(),
            "kid {kid}"
        );
    }
    assert!(
        verifier.verify(&sign(Algorithm::EdDSA, ED_PRIVATE, None, &body)).is_ok(),
        "no kid: try every key"
    );
    assert!(
        verifier.verify(&sign(Algorithm::EdDSA, ED_PRIVATE, Some("2026-10"), &body)).is_err(),
        "kid points at another key"
    );
    assert!(
        verifier.verify(&sign(Algorithm::HS256, b"secret", Some("symmetric"), &body)).is_err(),
        "oct keys are never loaded"
    );
}

#[test]
fn reports_key_errors_at_load() {
    let bad = |issuer: IssuerConfig| {
        Verifier::load(
            &AuthConfig { issuers: vec![issuer], ..AuthConfig::default() },
            &crate::auth::Remotes::default(),
        )
    };
    let issuer = |public_key: &str, alg: &str| IssuerConfig {
        iss: "x".into(),
        public_key: Some(testdata(public_key)),
        algorithm: Some(alg.into()),
        jwks_file: None,
        jwks_url: None,
        jwks_refresh_secs: 300,
    };
    assert!(matches!(bad(issuer("missing.pem", "EdDSA")), Err(KeyError::Read { .. })));
    assert!(
        matches!(bad(issuer("ed25519.pub.pem", "HS256")), Err(KeyError::Key { .. })),
        "symmetric refused"
    );
    assert!(
        matches!(bad(issuer("ed25519.pub.pem", "ES256")), Err(KeyError::Key { .. })),
        "wrong key type"
    );
    assert!(
        !Verifier::load(&AuthConfig::default(), &crate::auth::Remotes::default())
            .expect("empty")
            .enabled(),
        "no issuers: auth off"
    );
}

#[test]
fn parses_bearer_header() {
    let mut headers = HeaderMap::new();
    assert_eq!(bearer(&headers), None);
    for (value, expected) in [
        ("Bearer abc", Some("abc")),
        ("bearer  abc ", Some("abc")),
        ("Basic abc", None),
        ("Bearer ", None),
    ] {
        headers.insert("authorization", value.parse().unwrap());
        assert_eq!(bearer(&headers), expected, "{value:?}");
    }
}
