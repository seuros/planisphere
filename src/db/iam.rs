//! RDS IAM database authentication: every new connection authenticates with a short-lived
//! token signed from the process's AWS credentials, instead of a stored password.
//! Tokens are valid for 15 minutes; one is reused for 10.
//!
//! sqlx reads a pool's connect options afresh for every connection it opens, so
//! [`IamAuth::attach`] keeps the current token in them: re-checked every minute, a pool never
//! logs in with a token older than 11 minutes.

use rama::telemetry::tracing;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use tokio::sync::Mutex;

use crate::aws::{self, CredentialError, CredentialsProvider};

const REUSE: Duration = Duration::from_secs(600);
/// How often an attached pool's password is brought up to date.
const REFRESH: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum IamError {
    #[error("IAM authentication needs a TCP host in database.url")]
    NoHost,
    #[error("IAM authentication needs a user in database.url")]
    NoUser,
    #[error("IAM authentication needs database.region, $AWS_REGION or $AWS_DEFAULT_REGION")]
    NoRegion,
    #[error("IAM authentication needs TLS: set sslmode=require, verify-ca or verify-full")]
    NeedsTls,
}

/// Signs auth tokens for one endpoint and user.
pub struct IamAuth {
    host: String,
    port: u16,
    user: String,
    region: String,
    provider: CredentialsProvider,
    token: Mutex<Option<(String, SystemTime)>>,
}

impl std::fmt::Debug for IamAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IamAuth")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

impl IamAuth {
    /// For the TCP host of `pg` and the `user` its connection string names, in `region`
    /// (else the AWS environment's).
    pub fn new(
        pg: &PgConnectOptions,
        user: Option<&str>,
        region: Option<&str>,
        provider: impl FnOnce(&str) -> CredentialsProvider,
    ) -> Result<Self, IamError> {
        let host = pg.get_host();
        if pg.get_socket().is_some() || host.is_empty() || host.starts_with('/') {
            return Err(IamError::NoHost);
        }
        let host = host.to_owned();
        let port = pg.get_port();
        let user = user.map(str::to_owned).ok_or(IamError::NoUser)?;
        let region = region
            .map(str::to_owned)
            .or_else(|| std::env::var("AWS_REGION").ok())
            .or_else(|| std::env::var("AWS_DEFAULT_REGION").ok())
            .filter(|r| !r.is_empty())
            .ok_or(IamError::NoRegion)?;
        let provider = provider(&region);
        Ok(Self { host, port, user, region, provider, token: Mutex::new(None) })
    }

    /// A token for a new connection, reused for ten minutes.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "held while signing on purpose: concurrent connections share one token"
    )]
    pub async fn token(&self) -> Result<String, CredentialError> {
        let mut cached = self.token.lock().await;
        let now = SystemTime::now();
        if let Some((token, signed)) = cached.as_ref()
            && now.duration_since(*signed).unwrap_or(Duration::MAX) < REUSE
        {
            return Ok(token.clone());
        }
        let credentials = self.provider.credentials().await?;
        let token =
            aws::rds_auth_token(&self.host, self.port, &self.user, &self.region, &credentials, now);
        *cached = Some((token.clone(), now));
        Ok(token)
    }

    /// `pg` with this connection's token as its password. Without credentials the error is
    /// logged and `pg` is left as it was, so new connections fail visibly at login.
    pub async fn authenticate(&self, pg: PgConnectOptions) -> PgConnectOptions {
        match self.token().await {
            Ok(token) => pg.password(&token),
            Err(error) => {
                tracing::error!(%error, host = self.host, "RDS IAM: no auth token for new connections");
                pg
            }
        }
    }

    /// Give `pool` a token now, then keep it current until the pool closes.
    pub async fn attach(self: &Arc<Self>, pool: &PgPool) {
        let base = (*pool.connect_options()).clone();
        pool.set_connect_options(self.authenticate(base.clone()).await);
        let (auth, pool) = (self.clone(), pool.clone());
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(REFRESH);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticks.reset();
            let closed = pool.close_event();
            tokio::pin!(closed);
            loop {
                tokio::select! {
                    () = &mut closed => return,
                    _ = ticks.tick() => {
                        pool.set_connect_options(auth.authenticate(base.clone()).await);
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests;
