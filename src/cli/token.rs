use std::path::PathBuf;

use anyhow::Context as _;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Map, Value, json};

/// Mint a signed token for development and testing
///
/// Apps mint their own tokens in production; this signs one with a local private key so
/// the auth path can be exercised end to end. Prints the token to stdout.
#[derive(usage_rs::Args, Debug)]
pub struct Token {
    /// PEM private key (Ed25519 for `EdDSA`, P-256 for `ES256`)
    #[usage(long, value_name = "PEM")]
    pub key: PathBuf,
    /// `EdDSA` or `ES256`
    #[usage(long, default = "EdDSA")]
    pub alg: String,
    /// Issuer (`iss`); must match an `[[auth.issuers]]` entry
    #[usage(long)]
    pub iss: String,
    /// Audience (`aud`)
    #[usage(long, default = "planisphere")]
    pub aud: String,
    /// Subject (`sub`)
    #[usage(long)]
    pub sub: Option<String>,
    /// Tenant claim used by `planisphere.tenant()`
    #[usage(long)]
    pub tenant: Option<String>,
    /// Lifetime in seconds
    #[usage(long, default = "900")]
    pub ttl: u64,
    /// Extra claim `name=value` (repeatable; JSON values are parsed, else strings)
    #[usage(long, value_name = "NAME=VALUE")]
    pub claim: Vec<String>,
    /// Key id header (`kid`)
    #[usage(long)]
    pub kid: Option<String>,
}

impl Token {
    pub fn mint(&self, now: u64) -> anyhow::Result<String> {
        let pem =
            std::fs::read(&self.key).with_context(|| format!("reading {}", self.key.display()))?;
        let (algorithm, key) = match self.alg.as_str() {
            "EdDSA" => (Algorithm::EdDSA, EncodingKey::from_ed_pem(&pem)),
            "ES256" => (Algorithm::ES256, EncodingKey::from_ec_pem(&pem)),
            other => anyhow::bail!("--alg {other:?}: use EdDSA or ES256"),
        };
        let key = key
            .with_context(|| format!("{} is not a {} private key", self.key.display(), self.alg))?;
        let mut claims = Map::new();
        for pair in &self.claim {
            let (name, value) = pair
                .split_once('=')
                .with_context(|| format!("--claim {pair:?}: expected NAME=VALUE"))?;
            let value =
                serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.to_owned()));
            claims.insert(name.to_owned(), value);
        }
        let fixed = json!({ "iss": self.iss, "aud": self.aud, "iat": now, "exp": now + self.ttl });
        claims.extend(fixed.as_object().expect("object literal").clone());
        for (name, value) in [("sub", &self.sub), ("tenant", &self.tenant)] {
            if let Some(value) = value {
                claims.insert(name.to_owned(), json!(value));
            }
        }
        let mut header = Header::new(algorithm);
        header.kid.clone_from(&self.kid);
        Ok(encode(&header, &claims, &key)?)
    }
}
