//! Tests for [`aws`](super).

use std::collections::BTreeMap;

use super::time::parse_rfc3339;
use super::*;

/// botocore 1.x `generate_db_auth_token` with the same inputs and its clock frozen at
/// 2026-11-01T12:00:00Z. botocore orders the query differently; the server canonicalises it,
/// so the parameters are compared, signature included.
const BOTOCORE: &str = "planisphere.abc123.eu-west-1.rds.amazonaws.com:5432/?Action=connect&DBUser=planisphere_reader&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20261101%2Feu-west-1%2Frds-db%2Faws4_request&X-Amz-Date=20261101T120000Z&X-Amz-Expires=900&X-Amz-SignedHeaders=host&X-Amz-Security-Token=session%2Ftoken%2Bvalue%3D&X-Amz-Signature=25976dbea23c02a4c8e83e4d3cf8df136936a51c48cb689a7f82466b108c08c7";

fn split(token: &str) -> (&str, BTreeMap<&str, &str>) {
    let (endpoint, query) = token.split_once("/?").expect("endpoint/?query");
    (endpoint, query.split('&').filter_map(|kv| kv.split_once('=')).collect())
}

#[test]
fn rds_tokens_match_botocore() {
    let credentials = Credentials {
        access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
        secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        session_token: Some("session/token+value=".into()),
        expires_at: None,
    };
    let now = parse_rfc3339("2026-11-01T12:00:00Z").expect("time");
    let token = rds_auth_token(
        "planisphere.abc123.eu-west-1.rds.amazonaws.com",
        5432,
        "planisphere_reader",
        "eu-west-1",
        &credentials,
        now,
    );
    assert_eq!(split(&token), split(BOTOCORE));
}

#[test]
fn debug_output_hides_secrets() {
    let credentials = Credentials {
        access_key_id: "AKIDEXAMPLE".into(),
        secret_access_key: "secret".into(),
        session_token: Some("session".into()),
        expires_at: None,
    };
    let shown = format!("{credentials:?}");
    assert!(
        shown.contains("AKIDEXAMPLE") && !shown.contains("secret") && !shown.contains("session\"")
    );
}
