//! AWS credentials from the sources a container on AWS has, tried in the SDKs' order:
//! environment variables, web identity (EKS IRSA), the container endpoint (ECS task roles,
//! EKS Pod Identity), and EC2 instance metadata (`IMDSv2`). Temporary credentials are cached
//! until five minutes before they expire. Profiles and SSO are not read.

use std::time::{Duration, SystemTime};

use rama::http::Method;
use serde::Deserialize;
use tokio::sync::Mutex;

use super::Credentials;
use super::time::parse_rfc3339;
use crate::fetch::{self, FetchError};

const TIMEOUT: Duration = Duration::from_secs(5);
/// Refresh this long before temporary credentials expire.
const EARLY: Duration = Duration::from_secs(300);
const ECS_HOST: &str = "http://169.254.170.2";
const IMDS: &str = "http://169.254.169.254";

#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error(
        "no AWS credentials: set AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY, or run with a web identity, task or instance role"
    )]
    NotFound,
    #[error("{source_name}: {message}")]
    Source { source_name: &'static str, message: String },
}

fn source_error(source_name: &'static str, message: &dyn std::fmt::Display) -> CredentialError {
    CredentialError::Source { source_name, message: message.to_string() }
}

/// Reads an environment variable (a closure, so tests can supply their own).
type EnvLookup = dyn Fn(&str) -> Option<String> + Send + Sync;

/// Where credentials come from; `env` reads variables, so tests can supply their own.
pub struct CredentialsProvider {
    env: Box<EnvLookup>,
    region: String,
    cached: Mutex<Option<Credentials>>,
}

impl std::fmt::Debug for CredentialsProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialsProvider").field("region", &self.region).finish_non_exhaustive()
    }
}

impl CredentialsProvider {
    pub fn from_env(region: &str) -> Self {
        Self::with_env(region, |name| std::env::var(name).ok().filter(|v| !v.is_empty()))
    }

    pub fn with_env(
        region: &str,
        env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self { env: Box::new(env), region: region.to_owned(), cached: Mutex::new(None) }
    }

    /// Current credentials, fetched again when the cached ones are about to expire.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "held across the fetch on purpose: concurrent connections share one fetch"
    )]
    pub async fn credentials(&self) -> Result<Credentials, CredentialError> {
        let mut cached = self.cached.lock().await;
        if let Some(c) = cached.as_ref().filter(|c| fresh(c, SystemTime::now())) {
            return Ok(c.clone());
        }
        let found = self.resolve().await?;
        *cached = Some(found.clone());
        Ok(found)
    }

    async fn resolve(&self) -> Result<Credentials, CredentialError> {
        if let Some(c) = self.variables()? {
            return Ok(c);
        }
        if let Some(c) = self.web_identity().await? {
            return Ok(c);
        }
        if let Some(c) = self.container().await? {
            return Ok(c);
        }
        if (self.env)("AWS_EC2_METADATA_DISABLED").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            return Err(CredentialError::NotFound);
        }
        self.instance_metadata().await
    }

    fn variables(&self) -> Result<Option<Credentials>, CredentialError> {
        let env = &self.env;
        match (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY")) {
            (Some(access_key_id), Some(secret_access_key)) => Ok(Some(Credentials {
                access_key_id,
                secret_access_key,
                session_token: env("AWS_SESSION_TOKEN"),
                expires_at: None,
            })),
            (None, None) => Ok(None),
            _ => Err(source_error(
                "environment",
                &"AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY must be set together",
            )),
        }
    }

    /// EKS IRSA: exchange the projected service-account token with STS.
    async fn web_identity(&self) -> Result<Option<Credentials>, CredentialError> {
        let env = &self.env;
        let (Some(token_file), Some(role)) =
            (env("AWS_WEB_IDENTITY_TOKEN_FILE"), env("AWS_ROLE_ARN"))
        else {
            return Ok(None);
        };
        let fail = |m: String| source_error("web identity", &m);
        let token =
            std::fs::read_to_string(&token_file).map_err(|e| fail(format!("{token_file}: {e}")))?;
        let session = env("AWS_ROLE_SESSION_NAME").unwrap_or_else(|| "planisphere".to_owned());
        let endpoint = env("AWS_STS_ENDPOINT")
            .unwrap_or_else(|| format!("https://sts.{}.amazonaws.com", self.region));
        let url = format!(
            "{endpoint}/?Action=AssumeRoleWithWebIdentity&Version=2011-06-15&RoleArn={}&RoleSessionName={}&WebIdentityToken={}",
            super::sigv4::encode(&role),
            super::sigv4::encode(&session),
            super::sigv4::encode(token.trim()),
        );
        let body = fetch::request(Method::GET, &url, &[], TIMEOUT)
            .await
            .map_err(|e| fail(e.to_string()))?;
        parse_sts(&String::from_utf8_lossy(&body))
            .map(Some)
            .ok_or_else(|| fail("unexpected STS response".into()))
    }

    /// ECS task roles (relative URI) and EKS Pod Identity (full URI plus an auth token).
    async fn container(&self) -> Result<Option<Credentials>, CredentialError> {
        let env = &self.env;
        let url = match (
            env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"),
            env("AWS_CONTAINER_CREDENTIALS_FULL_URI"),
        ) {
            (Some(relative), _) => format!("{ECS_HOST}{relative}"),
            (None, Some(full)) => full,
            (None, None) => return Ok(None),
        };
        let fail = |m: String| source_error("container credentials", &m);
        let token = match (
            env("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE"),
            env("AWS_CONTAINER_AUTHORIZATION_TOKEN"),
        ) {
            (Some(file), _) => {
                Some(std::fs::read_to_string(&file).map_err(|e| fail(format!("{file}: {e}")))?)
            }
            (None, token) => token,
        };
        let token = token.map(|t| t.trim().to_owned());
        let headers: Vec<(&str, &str)> =
            token.iter().map(|t| ("authorization", t.as_str())).collect();
        let body = fetch::request(Method::GET, &url, &headers, TIMEOUT)
            .await
            .map_err(|e| fail(e.to_string()))?;
        parse_json(&body).map(Some).map_err(fail)
    }

    /// EC2 instance metadata, `IMDSv2` (session token first).
    async fn instance_metadata(&self) -> Result<Credentials, CredentialError> {
        let base =
            (self.env)("AWS_EC2_METADATA_SERVICE_ENDPOINT").unwrap_or_else(|| IMDS.to_owned());
        let base = base.trim_end_matches('/');
        let token = fetch::request(
            Method::PUT,
            &format!("{base}/latest/api/token"),
            &[("x-aws-ec2-metadata-token-ttl-seconds", "21600")],
            TIMEOUT,
        )
        .await
        .map_err(|e| match e {
            // Off EC2 nothing answers: that is "no credentials", not a broken source.
            FetchError::Request { .. } | FetchError::Timeout { .. } => CredentialError::NotFound,
            other => source_error("instance metadata", &other),
        })?;
        let token = String::from_utf8_lossy(&token).trim().to_owned();
        let auth = [("x-aws-ec2-metadata-token", token.as_str())];
        let fail = |e: FetchError| source_error("instance metadata", &e);
        let roles = fetch::request(
            Method::GET,
            &format!("{base}/latest/meta-data/iam/security-credentials/"),
            &auth,
            TIMEOUT,
        )
        .await
        .map_err(fail)?;
        let role =
            String::from_utf8_lossy(&roles).lines().next().unwrap_or_default().trim().to_owned();
        if role.is_empty() {
            return Err(source_error("instance metadata", &"the instance has no IAM role"));
        }
        let body = fetch::request(
            Method::GET,
            &format!("{base}/latest/meta-data/iam/security-credentials/{role}"),
            &auth,
            TIMEOUT,
        )
        .await
        .map_err(fail)?;
        parse_json(&body).map_err(|m| source_error("instance metadata", &m))
    }
}

fn fresh(c: &Credentials, now: SystemTime) -> bool {
    c.expires_at.is_none_or(|at| now + EARLY < at)
}

/// The JSON credential endpoints answer with (ECS, Pod Identity, IMDS).
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct EndpointCredentials {
    access_key_id: String,
    secret_access_key: String,
    token: Option<String>,
    expiration: Option<String>,
}

fn parse_json(body: &[u8]) -> Result<Credentials, String> {
    let c: EndpointCredentials = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    Ok(Credentials {
        access_key_id: c.access_key_id,
        secret_access_key: c.secret_access_key,
        session_token: c.token,
        expires_at: c.expiration.as_deref().and_then(parse_rfc3339),
    })
}

/// `AssumeRoleWithWebIdentityResponse` XML: the four fields under `<Credentials>`.
fn parse_sts(xml: &str) -> Option<Credentials> {
    let field = |name: &str| {
        let open = format!("<{name}>");
        let start = xml.find(&open)? + open.len();
        let end = xml[start..].find(&format!("</{name}>"))? + start;
        Some(xml[start..end].trim().to_owned())
    };
    Some(Credentials {
        access_key_id: field("AccessKeyId")?,
        secret_access_key: field("SecretAccessKey")?,
        session_token: field("SessionToken"),
        expires_at: field("Expiration").as_deref().and_then(parse_rfc3339),
    })
}

#[cfg(test)]
mod tests;
