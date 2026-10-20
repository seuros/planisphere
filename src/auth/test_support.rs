//! Signing for tests only, with the keys in `testdata/` (never used outside tests).

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::Value;

use crate::config::{AuthConfig, IssuerConfig};

pub const ED_PRIVATE: &[u8] = include_bytes!("testdata/ed25519.pem");
pub const OTHER_ED_PRIVATE: &[u8] = include_bytes!("testdata/other-ed25519.pem");
pub const ES_PRIVATE: &[u8] = include_bytes!("testdata/es256.pem");

pub fn testdata(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/auth/testdata").join(name)
}

pub fn config() -> AuthConfig {
    AuthConfig {
        issuers: vec![
            IssuerConfig {
                iss: "hallucination".into(),
                public_key: Some(testdata("ed25519.pub.pem")),
                algorithm: Some("EdDSA".into()),
                jwks_file: None,
                jwks_url: None,
                jwks_refresh_secs: 300,
            },
            IssuerConfig {
                iss: "commonshare".into(),
                public_key: Some(testdata("es256.pub.pem")),
                algorithm: Some("ES256".into()),
                jwks_file: None,
                jwks_url: None,
                jwks_refresh_secs: 300,
            },
        ],
        ..AuthConfig::default()
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

pub fn sign(alg: Algorithm, private_pem: &[u8], kid: Option<&str>, claims: &Value) -> String {
    let key = match alg {
        Algorithm::EdDSA => EncodingKey::from_ed_pem(private_pem),
        Algorithm::ES256 => EncodingKey::from_ec_pem(private_pem),
        Algorithm::HS256 => Ok(EncodingKey::from_secret(private_pem)),
        _ => unimplemented!("test signer supports EdDSA, ES256, HS256"),
    }
    .expect("test key");
    let mut header = Header::new(alg);
    header.kid = kid.map(str::to_owned);
    encode(&header, claims, &key).expect("sign")
}

/// Loopback HTTP server answering every request with the current status and body.
pub struct JwksServer {
    pub url: String,
    state: std::sync::Arc<std::sync::Mutex<(u16, Vec<u8>)>>,
    hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl JwksServer {
    pub async fn start(body: &[u8]) -> Self {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/.well-known/jwks.json", listener.local_addr().expect("addr"));
        let state = std::sync::Arc::new(std::sync::Mutex::new((200, body.to_vec())));
        let hits = std::sync::Arc::default();
        let (shared, counter) = (std::sync::Arc::clone(&state), std::sync::Arc::clone(&hits));
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                std::sync::atomic::AtomicUsize::fetch_add(
                    &counter,
                    1,
                    std::sync::atomic::Ordering::SeqCst,
                );
                let (status, body) = shared.lock().expect("state").clone();
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            }
        });
        Self { url, state, hits }
    }

    pub fn serve(&self, status: u16, body: &[u8]) {
        *self.state.lock().expect("state") = (status, body.to_vec());
    }

    pub fn hits(&self) -> usize {
        self.hits.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// `testdata/jwks.json` restricted to the given key ids.
pub fn jwks(kids: &[&str]) -> Vec<u8> {
    let mut set: Value =
        serde_json::from_slice(&std::fs::read(testdata("jwks.json")).expect("jwks")).expect("json");
    set["keys"]
        .as_array_mut()
        .expect("keys")
        .retain(|k| k["kid"].as_str().is_some_and(|kid| kids.contains(&kid)));
    serde_json::to_vec(&set).expect("json")
}

pub fn url_issuer(iss: &str, url: &str) -> IssuerConfig {
    IssuerConfig {
        iss: iss.into(),
        public_key: None,
        algorithm: None,
        jwks_file: None,
        jwks_url: Some(url.into()),
        jwks_refresh_secs: 3600,
    }
}
