//! RDS IAM database authentication: every new connection authenticates with a short-lived
//! token signed from the process's AWS credentials, instead of a stored password.
//! Tokens are valid for 15 minutes; one is reused for 10.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::Connect;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio_postgres::config::Host;
use tokio_postgres::tls::{MakeTlsConnect, TlsConnect};
use tokio_postgres::{Client, Socket};

use crate::aws::{self, CredentialError, CredentialsProvider};

const REUSE: Duration = Duration::from_secs(600);
const DEFAULT_PORT: u16 = 5432;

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
    /// For the first TCP host and user of `pg`, in `region` (else the AWS environment's).
    pub fn new(
        pg: &tokio_postgres::Config,
        region: Option<&str>,
        provider: impl FnOnce(&str) -> CredentialsProvider,
    ) -> Result<Self, IamError> {
        let host = pg
            .get_hosts()
            .iter()
            .find_map(|h| match h {
                Host::Tcp(name) => Some(name.clone()),
                #[cfg(unix)]
                Host::Unix(_) => None,
            })
            .ok_or(IamError::NoHost)?;
        let port = pg.get_ports().first().copied().unwrap_or(DEFAULT_PORT);
        let user = pg.get_user().map(str::to_owned).ok_or(IamError::NoUser)?;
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
    /// logged and the connection is attempted without one, so it fails visibly at login
    /// (deadpool's connect hook can only return `tokio_postgres` errors).
    pub async fn authenticate(&self, pg: &tokio_postgres::Config) -> tokio_postgres::Config {
        let mut pg = pg.clone();
        match self.token().await {
            Ok(token) => {
                pg.password(token);
            }
            Err(error) => {
                tracing::error!(%error, host = self.host, "RDS IAM: no auth token for this connection");
            }
        }
        pg
    }
}

/// deadpool connect hook: a fresh token per pooled connection.
pub struct IamConnect<T> {
    pub tls: T,
    pub auth: Arc<IamAuth>,
}

impl<T> Connect for IamConnect<T>
where
    T: MakeTlsConnect<Socket> + Clone + Sync + Send + 'static,
    T::Stream: Sync + Send,
    T::TlsConnect: Sync + Send,
    <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
{
    fn connect(
        &self,
        pg: &tokio_postgres::Config,
    ) -> rama::futures::future::BoxFuture<'_, Result<(Client, JoinHandle<()>), tokio_postgres::Error>>
    {
        let tls = self.tls.clone();
        let pg = pg.clone();
        Box::pin(async move {
            let pg = self.auth.authenticate(&pg).await;
            let (client, connection) = pg.connect(tls).await?;
            let task = tokio::spawn(async move {
                if let Err(error) = connection.await {
                    tracing::warn!(%error, "database connection error");
                }
            });
            Ok((client, task))
        })
    }
}

#[cfg(test)]
mod tests;
