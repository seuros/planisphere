//! Tests for [`sigv4`](super).

use super::*;

/// AWS's published example: "Authenticating Requests: Using Query Parameters (AWS
/// Signature Version 4)", a presigned GET for examplebucket/test.txt.
#[test]
fn matches_the_aws_documentation_example() {
    let credentials = Credentials {
        access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
        secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        session_token: None,
        expires_at: None,
    };
    let query = presign(
        Presign {
            method: "GET",
            host: "examplebucket.s3.amazonaws.com",
            path: "/test.txt",
            query: Vec::new(),
            region: "us-east-1",
            service: "s3",
            expires_secs: 86_400,
            payload_hash: UNSIGNED_PAYLOAD,
        },
        &credentials,
        crate::aws::time::parse_rfc3339("2013-05-24T00:00:00Z").expect("date"),
    );
    assert!(query.starts_with("X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host"), "{query}");
    assert!(
        query.ends_with(
            "&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        ),
        "{query}"
    );
}

#[test]
fn encodes_like_sigv4() {
    assert_eq!(encode("a b/c=d~e"), "a%20b%2Fc%3Dd~e");
    assert_eq!(encode("planisphere_reader"), "planisphere_reader");
}
