//! Key sets fetched from an issuer's JWKS URL, refreshed in the background.
//!
//! Auth config is fixed for the process lifetime, so each URL is fetched once at
//! startup (a failure there fails startup, like a missing key file) and shared by
//! every catalog reload: a reload never waits on, or fails because of, an issuer.
//! After that a task per URL refetches on an interval, or sooner when a token names
//! a `kid` the set does not have (the issuer rotated). Failed refreshes keep the
//! last good keys.

use rama::telemetry::tracing;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use super::{Key, KeyError, parse_jwks};
use crate::config::AuthConfig;
use crate::fetch::{self, FetchError};

/// How long a single fetch may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Least time between two fetches of one URL, so tokens with made-up `kid`s cannot
/// turn planisphere into a load generator against the issuer.
const MIN_GAP: Duration = Duration::from_secs(30);

/// Every remote key set, by issuer.
#[derive(Default)]
pub struct Remotes(HashMap<String, Arc<KeySet>>);

impl std::fmt::Debug for Remotes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.values().map(|s| (&s.iss, &s.url))).finish()
    }
}

impl Remotes {
    /// Fetch every `jwks_url` issuer and start its refresh task.
    pub async fn start(config: &AuthConfig) -> Result<Self, KeyError> {
        Self::start_with(config, MIN_GAP).await
    }

    async fn start_with(config: &AuthConfig, min_gap: Duration) -> Result<Self, KeyError> {
        let mut sets = HashMap::new();
        for issuer in &config.issuers {
            let Some(url) = &issuer.jwks_url else { continue };
            let fail = |message: String| KeyError::Key { iss: issuer.iss.clone(), message };
            let bytes = fetch::get(url, FETCH_TIMEOUT).await.map_err(|e| fail(e.to_string()))?;
            let keys = parse_jwks(&bytes).map_err(|e| fail(format!("{url}: {e}")))?;
            tracing::info!(iss = issuer.iss, url, keys = keys.len(), "fetched issuer key set");
            let set = Arc::new(KeySet {
                iss: issuer.iss.clone(),
                url: url.clone(),
                keys: RwLock::new(keys.into()),
                digest: AtomicU64::new(xxhash_rust::xxh3::xxh3_64(&bytes)),
                wake: Notify::new(),
            });
            tokio::spawn(refresh(
                Arc::downgrade(&set),
                Duration::from_secs(issuer.jwks_refresh_secs),
                min_gap,
            ));
            sets.insert(issuer.iss.clone(), set);
        }
        Ok(Self(sets))
    }

    pub fn get(&self, iss: &str) -> Option<&Arc<KeySet>> {
        self.0.get(iss)
    }
}

pub struct KeySet {
    pub iss: String,
    pub url: String,
    keys: RwLock<Arc<[Key]>>,
    /// Hash of the last document fetched, to log rotations and skip no-op swaps.
    digest: AtomicU64,
    wake: Notify,
}

impl KeySet {
    pub fn current(&self) -> Arc<[Key]> {
        self.keys.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Ask for an early refetch (rate-limited by the refresh task).
    pub fn request_refresh(&self) {
        self.wake.notify_one();
    }

    /// Fetch now; `Ok(true)` when the key set changed.
    async fn refetch(&self) -> Result<bool, FetchError> {
        let bytes = fetch::get(&self.url, FETCH_TIMEOUT).await?;
        let digest = xxhash_rust::xxh3::xxh3_64(&bytes);
        if digest == self.digest.load(Ordering::Relaxed) {
            return Ok(false);
        }
        match parse_jwks(&bytes) {
            Ok(keys) => {
                *self.keys.write().unwrap_or_else(PoisonError::into_inner) = keys.into();
                self.digest.store(digest, Ordering::Relaxed);
                Ok(true)
            }
            Err(message) => {
                tracing::warn!(
                    iss = self.iss,
                    url = self.url,
                    message,
                    "ignoring unusable key set"
                );
                Ok(false)
            }
        }
    }
}

async fn refresh(set: Weak<KeySet>, every: Duration, min_gap: Duration) {
    let mut last = Instant::now();
    loop {
        {
            let Some(set) = set.upgrade() else { return };
            let wake = set.wake.notified();
            tokio::select! {
                () = tokio::time::sleep(every) => {}
                () = wake => {
                    tokio::time::sleep(min_gap.saturating_sub(last.elapsed())).await;
                }
            }
        }
        let Some(set) = set.upgrade() else { return };
        last = Instant::now();
        match set.refetch().await {
            Ok(true) => tracing::info!(
                iss = set.iss,
                url = set.url,
                keys = set.current().len(),
                "issuer key set rotated"
            ),
            Ok(false) => tracing::debug!(iss = set.iss, "issuer key set unchanged"),
            Err(error) => tracing::warn!(
                iss = set.iss,
                error = %error,
                "key set refresh failed; keeping the current keys"
            ),
        }
    }
}

#[cfg(test)]
mod tests;
