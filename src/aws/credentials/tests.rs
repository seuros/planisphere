//! Tests for [`credentials`](super).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

/// Loopback HTTP server answering each path with a fixed body (404 otherwise).
struct Endpoint {
    base: String,
    hits: Arc<AtomicUsize>,
    headers: Arc<std::sync::Mutex<Vec<String>>>,
}

async fn endpoint(routes: &[(&str, &str)]) -> Endpoint {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let routes: HashMap<String, String> =
        routes.iter().map(|(p, b)| ((*p).to_owned(), (*b).to_owned())).collect();
    let hits = Arc::new(AtomicUsize::new(0));
    let headers = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (count, seen) = (Arc::clone(&hits), Arc::clone(&headers));
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut buf = [0u8; 2048];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            count.fetch_add(1, Ordering::SeqCst);
            let text = String::from_utf8_lossy(&request).into_owned();
            let path = text
                .split_whitespace()
                .nth(1)
                .unwrap_or("/")
                .split('?')
                .next()
                .unwrap_or("/")
                .to_owned();
            seen.lock().expect("headers").push(text.to_ascii_lowercase());
            let (status, body) = routes
                .get(&path)
                .map_or(("404 Not Found", String::new()), |b| ("200 OK", b.clone()));
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(body.as_bytes()).await;
        }
    });
    Endpoint { base, hits, headers }
}

fn provider(vars: &[(&str, String)]) -> CredentialsProvider {
    let vars: HashMap<String, String> =
        vars.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect();
    CredentialsProvider::with_env("eu-west-1", move |name| vars.get(name).cloned())
}

const JSON: &str = r#"{"AccessKeyId": "ASIATEMP", "SecretAccessKey": "s3cr3t", "Token": "tok", "Expiration": "2999-01-01T00:00:00Z"}"#;

#[tokio::test]
async fn environment_variables_come_first() {
    let p =
        provider(&[("AWS_ACCESS_KEY_ID", "AKIDENV".into()), ("AWS_SECRET_ACCESS_KEY", "x".into())]);
    let c = p.credentials().await.expect("env");
    assert_eq!((c.access_key_id.as_str(), c.session_token, c.expires_at), ("AKIDENV", None, None));
    let half = provider(&[("AWS_ACCESS_KEY_ID", "AKIDENV".into())]);
    assert!(matches!(
        half.credentials().await,
        Err(CredentialError::Source { source_name: "environment", .. })
    ));
}

#[tokio::test]
async fn container_endpoint_with_pod_identity_token() {
    let server = endpoint(&[("/creds", JSON)]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let token = dir.path().join("token");
    std::fs::write(&token, "pod-identity-token\n").expect("token");
    let p = provider(&[
        ("AWS_CONTAINER_CREDENTIALS_FULL_URI", format!("{}/creds", server.base)),
        ("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE", token.display().to_string()),
    ]);
    let c = p.credentials().await.expect("container");
    assert_eq!((c.access_key_id.as_str(), c.session_token.as_deref()), ("ASIATEMP", Some("tok")));
    assert!(
        server.headers.lock().expect("headers")[0].contains("authorization: pod-identity-token")
    );
    // Cached until close to expiry: a second call does not hit the endpoint.
    p.credentials().await.expect("cached");
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn web_identity_exchanges_the_token_with_sts() {
    let xml = "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult><Credentials>\
        <AccessKeyId>ASIAWEB</AccessKeyId><SecretAccessKey>websecret</SecretAccessKey>\
        <SessionToken>websession</SessionToken><Expiration>2999-01-01T00:00:00Z</Expiration>\
        </Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>";
    let server = endpoint(&[("/", xml)]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let token = dir.path().join("token");
    std::fs::write(&token, "eyJhbGciOi.service-account").expect("token");
    let p = provider(&[
        ("AWS_WEB_IDENTITY_TOKEN_FILE", token.display().to_string()),
        ("AWS_ROLE_ARN", "arn:aws:iam::123456789012:role/planisphere".into()),
        ("AWS_STS_ENDPOINT", server.base.clone()),
    ]);
    let c = p.credentials().await.expect("web identity");
    assert_eq!(
        (c.access_key_id.as_str(), c.session_token.as_deref()),
        ("ASIAWEB", Some("websession"))
    );
    let request = &server.headers.lock().expect("headers")[0];
    assert!(
        request.contains("action=assumerolewithwebidentity")
            && request.contains("role%2fplanisphere"),
        "{request}"
    );
}

#[tokio::test]
async fn instance_metadata_uses_an_imdsv2_session() {
    let server = endpoint(&[
        ("/latest/api/token", "imds-session"),
        ("/latest/meta-data/iam/security-credentials/", "planisphere-role\n"),
        ("/latest/meta-data/iam/security-credentials/planisphere-role", JSON),
    ])
    .await;
    let p = provider(&[("AWS_EC2_METADATA_SERVICE_ENDPOINT", server.base.clone())]);
    let c = p.credentials().await.expect("imds");
    assert_eq!(c.access_key_id, "ASIATEMP");
    let requests = server.headers.lock().expect("headers").clone();
    assert!(requests[0].starts_with("put /latest/api/token"), "{}", requests[0]);
    assert!(requests[1].contains("x-aws-ec2-metadata-token: imds-session"));
}

#[tokio::test]
async fn nothing_to_find_is_not_found() {
    // A closed loopback port stands in for "not on EC2".
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", closed.local_addr().expect("addr"));
    drop(closed);
    let p = provider(&[("AWS_EC2_METADATA_SERVICE_ENDPOINT", base)]);
    assert!(matches!(p.credentials().await, Err(CredentialError::NotFound)));
    let disabled = provider(&[("AWS_EC2_METADATA_DISABLED", "true".into())]);
    assert!(matches!(disabled.credentials().await, Err(CredentialError::NotFound)));
}

#[test]
fn expiring_credentials_are_refreshed_early() {
    let soon = Credentials {
        access_key_id: "a".into(),
        secret_access_key: "b".into(),
        session_token: None,
        expires_at: Some(SystemTime::now() + Duration::from_secs(120)),
    };
    assert!(!fresh(&soon, SystemTime::now()));
    assert!(fresh(&Credentials { expires_at: None, ..soon }, SystemTime::now()));
}
