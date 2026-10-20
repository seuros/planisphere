//! Bearer-token authentication. Apps mint short-lived JWTs signed with asymmetric keys;
//! planisphere verifies them and hands the verified claims to `PostgreSQL`
//! (`request.jwt.claims`), where row-level security does the isolation.
//!
//! Only asymmetric algorithms are accepted: holding a verification key must never be
//! enough to mint tokens.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, dangerous::insecure_decode, decode, decode_header,
};
use rama::http::HeaderMap;
use serde_json::{Map, Value};

use crate::config::{AuthConfig, IssuerConfig};
pub use remote::{KeySet, Remotes};

const ASYMMETRIC: &[Algorithm] = &[
    Algorithm::EdDSA,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
];

/// Verified token claims, passed to `PostgreSQL` verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claims {
    /// Compact JSON of every verified claim (for `set_config('request.jwt.claims', ..)`).
    pub json: Arc<str>,
    pub sub: Option<String>,
    /// The tenant the caller belongs to; part of every cache and event key.
    pub tenant: Option<String>,
    /// `exp` as Unix seconds: long-lived streams end here.
    pub expires_at: Option<u64>,
    /// The claims minus time fields: two tokens with the same scope see the same tiles.
    pub scope: Arc<str>,
}

impl Claims {
    fn from_map(map: &Map<String, Value>) -> Self {
        let text = |key: &str| map.get(key).and_then(Value::as_str).map(str::to_owned);
        Self {
            json: Value::Object(map.clone()).to_string().into(),
            sub: text("sub"),
            tenant: text("tenant"),
            expires_at: map.get("exp").and_then(Value::as_u64),
            scope: {
                let mut stable = map.clone();
                for volatile in ["exp", "iat", "nbf", "jti"] {
                    stable.remove(volatile);
                }
                Value::Object(stable).to_string().into()
            },
        }
    }

    /// Admin impersonation (MCP): claims supplied directly, not from a token.
    pub fn trusted(map: &Map<String, Value>) -> Self {
        Self::from_map(map)
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("authentication required")]
    Missing,
    #[error("invalid token: {0}")]
    Invalid(String),
}

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("reading {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("issuer {iss:?}: {message}")]
    Key { iss: String, message: String },
}

pub struct Key {
    kid: Option<String>,
    algorithm: Algorithm,
    decoding: DecodingKey,
}

/// Where an issuer's keys come from.
enum Keys {
    /// Read from a file when the catalog loaded.
    Fixed(Arc<[Key]>),
    /// Fetched from a URL and refreshed in the background (shared across reloads).
    Remote(Arc<KeySet>),
}

impl Keys {
    fn current(&self) -> Arc<[Key]> {
        match self {
            Self::Fixed(keys) => keys.clone(),
            Self::Remote(set) => set.current(),
        }
    }
}

/// Immutable set of trusted issuers; rebuilt and swapped on reload.
pub struct Verifier {
    audience: String,
    leeway: u64,
    issuers: HashMap<String, Keys>,
    /// Hash of the settings and key material, so reloads can tell when keys rotated.
    fingerprint: u64,
}

impl std::fmt::Debug for Verifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut issuers: Vec<_> =
            self.issuers.iter().map(|(iss, keys)| (iss, keys.current().len())).collect();
        issuers.sort();
        f.debug_struct("Verifier")
            .field("audience", &self.audience)
            .field("issuers", &issuers)
            .finish_non_exhaustive()
    }
}

impl Verifier {
    /// Files are read now; `jwks_url` issuers use the sets in `remotes`.
    pub fn load(config: &AuthConfig, remotes: &Remotes) -> Result<Self, KeyError> {
        let mut material = format!("{}|{}", config.audience, config.leeway_secs).into_bytes();
        let mut issuers = HashMap::new();
        for issuer in &config.issuers {
            material.extend(issuer.iss.as_bytes());
            let keys = if let Some(url) = &issuer.jwks_url {
                let set = remotes.get(&issuer.iss).ok_or_else(|| KeyError::Key {
                    iss: issuer.iss.clone(),
                    message: format!("{url} was never fetched"),
                })?;
                // Rotation behind a URL is the issuer's business, not a catalog change.
                material.extend(url.as_bytes());
                Keys::Remote(set.clone())
            } else {
                let (keys, bytes) = load_keys(issuer)?;
                material.extend(bytes);
                Keys::Fixed(keys.into())
            };
            issuers.insert(issuer.iss.clone(), keys);
        }
        Ok(Self {
            audience: config.audience.clone(),
            leeway: config.leeway_secs,
            issuers,
            fingerprint: xxhash_rust::xxh3::xxh3_64(&material),
        })
    }

    pub const fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// Auth is on once any issuer is configured.
    pub fn enabled(&self) -> bool {
        !self.issuers.is_empty()
    }

    pub fn verify(&self, token: &str) -> Result<Claims, AuthError> {
        let invalid = |message: &str| AuthError::Invalid(message.to_owned());
        let header = decode_header(token).map_err(|e| AuthError::Invalid(e.to_string()))?;
        ASYMMETRIC
            .contains(&header.alg)
            .ok_or_else(|| invalid("only asymmetric algorithms are accepted"))?;
        // `iss` only selects the key set; the signature check below re-validates it.
        let unverified = insecure_decode::<Map<String, Value>>(token)
            .map_err(|e| AuthError::Invalid(e.to_string()))?;
        let iss = unverified
            .claims
            .get("iss")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("missing iss"))?;
        let issuer = self.issuers.get(iss).ok_or_else(|| invalid("untrusted issuer"))?;
        let keys = issuer.current();

        let candidates: Vec<_> = keys
            .iter()
            .filter(|k| k.algorithm == header.alg && (header.kid.is_none() || header.kid == k.kid))
            .collect();
        if let (Keys::Remote(set), true) = (issuer, candidates.is_empty()) {
            set.request_refresh();
            return Err(invalid("unknown key; refreshing the issuer's key set, retry shortly"));
        }
        let mut validation = Validation::new(header.alg);
        validation.set_audience(&[&self.audience]);
        validation.set_issuer(&[iss]);
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.validate_nbf = true;
        validation.leeway = self.leeway;

        let mut last = invalid("no key matches the token's algorithm and kid");
        for key in candidates {
            match decode::<Map<String, Value>>(token, &key.decoding, &validation) {
                Ok(data) => return Ok(Claims::from_map(&data.claims)),
                Err(e) => last = AuthError::Invalid(e.to_string()),
            }
        }
        Err(last)
    }
}

/// Keys plus the raw file bytes they came from (for the fingerprint).
fn load_keys(issuer: &IssuerConfig) -> Result<(Vec<Key>, Vec<u8>), KeyError> {
    let fail = |message: String| KeyError::Key { iss: issuer.iss.clone(), message };
    if let (Some(path), Some(alg)) = (&issuer.public_key, &issuer.algorithm) {
        let algorithm =
            Algorithm::from_str(alg).map_err(|_| fail(format!("unknown algorithm {alg:?}")))?;
        ASYMMETRIC.contains(&algorithm).ok_or_else(|| fail(format!("{alg} is not asymmetric")))?;
        let pem = read(path)?;
        let key = match algorithm {
            Algorithm::EdDSA => DecodingKey::from_ed_pem(&pem),
            Algorithm::ES256 | Algorithm::ES384 => DecodingKey::from_ec_pem(&pem),
            _ => DecodingKey::from_rsa_pem(&pem),
        }
        .map_err(|e| fail(format!("{}: {e}", path.display())))?;
        return Ok((vec![Key { kid: None, algorithm, decoding: key }], pem));
    }
    let path = issuer.jwks_file.as_ref().ok_or_else(|| fail("no key configured".into()))?;
    let bytes = read(path)?;
    let keys = parse_jwks(&bytes).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    Ok((keys, bytes))
}

/// The usable keys of a JWKS document: asymmetric, with an `alg`.
fn parse_jwks(bytes: &[u8]) -> Result<Vec<Key>, String> {
    let set: JwkSet = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let keys = set
        .keys
        .iter()
        .filter_map(|jwk| {
            let algorithm = jwk.common.key_algorithm.and_then(|a| Algorithm::try_from(a).ok())?;
            let decoding = DecodingKey::from_jwk(jwk).ok()?;
            ASYMMETRIC.contains(&algorithm).then(|| Key {
                kid: jwk.common.key_id.clone(),
                algorithm,
                decoding,
            })
        })
        .collect::<Vec<_>>();
    (!keys.is_empty()).ok_or_else(|| "no usable asymmetric keys with an `alg`".to_owned())?;
    Ok(keys)
}

fn read(path: &Path) -> Result<Vec<u8>, KeyError> {
    fs::read(path).map_err(|source| KeyError::Read { path: path.to_owned(), source })
}

/// `Authorization: Bearer <token>`.
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get("authorization")?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim()).filter(|t| !t.is_empty())
}

pub mod audit;
pub mod fetch;
pub mod remote;
#[cfg(test)]
pub mod test_support;
#[cfg(test)]
mod tests;
