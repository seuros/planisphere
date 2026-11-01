//! Just enough AWS for RDS IAM database authentication: credentials from the standard
//! sources, and SigV4-presigned auth tokens. No AWS SDK: it would bring its own HTTP and
//! TLS stack for one signature.

pub mod credentials;
pub mod sigv4;
pub mod time;

use std::time::{Duration, SystemTime};

pub use credentials::{CredentialError, CredentialsProvider};

/// AWS credentials; `session_token` for temporary ones, which also expire.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub expires_at: Option<SystemTime>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("access_key_id", &self.access_key_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// RDS accepts an auth token for 15 minutes after it is signed.
pub const RDS_TOKEN_LIFETIME: Duration = Duration::from_mins(15);

/// An RDS IAM auth token: the password for `user` at `host:port`, as
/// `aws rds generate-db-auth-token` prints it.
pub fn rds_auth_token(
    host: &str,
    port: u16,
    user: &str,
    region: &str,
    credentials: &Credentials,
    now: SystemTime,
) -> String {
    let endpoint = format!("{host}:{port}");
    let query = sigv4::presign(
        sigv4::Presign {
            method: "GET",
            host: &endpoint,
            path: "/",
            query: vec![("Action", "connect".to_owned()), ("DBUser", user.to_owned())],
            region,
            service: "rds-db",
            expires_secs: RDS_TOKEN_LIFETIME.as_secs(),
            payload_hash: sigv4::EMPTY_PAYLOAD,
        },
        credentials,
        now,
    );
    format!("{endpoint}/?{query}")
}

#[cfg(test)]
mod tests;
