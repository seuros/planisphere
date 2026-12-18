//! Everything discovered from the database, swapped as one unit on reload: tile layers,
//! extensions, and the WMS style (which may be generated from the layers).
//!
//! Requests take one `Arc<Catalog>` snapshot up front, so a reload never mixes generations
//! inside a request. A failed reload keeps the previous catalog serving.

use rama::telemetry::tracing;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::SystemTime;

use serde::Serialize;

use rama::http::HeaderMap;

use crate::auth::{self, AuthError, Claims, KeyError, Remotes, Verifier};
use crate::config::AuthConfig;
use crate::db::{DbError, Pool};
use crate::extensions::{self, Extension};
use crate::layers::{self, Layer};
use crate::server::AppError;
use crate::style::{Style, StyleError};

#[derive(Debug)]
pub struct Catalog {
    /// Starts at 1, +1 per successful reload that changed something.
    pub generation: u64,
    pub loaded_at: SystemTime,
    pub layers: BTreeMap<String, Layer>,
    pub extensions: Vec<Extension>,
    pub style: Arc<Style>,
    pub verifier: Arc<Verifier>,
    pub functions: BTreeMap<String, crate::functions::QueryFunction>,
}

impl Catalog {
    pub fn layer(&self, id: &str) -> Result<&Layer, AppError> {
        self.layers.get(id).ok_or_else(|| AppError::UnknownLayer(id.to_owned()))
    }

    /// Layers that live on the Earth: the ones OGC API and WMS may advertise and serve.
    pub fn earth_layers(&self) -> impl Iterator<Item = &Layer> {
        self.layers.values().filter(|l| l.meta.crs.is_earth())
    }

    /// [`Self::layer`] for OGC API / WMS: `local`-CRS layers do not exist there.
    pub fn earth_layer(&self, id: &str) -> Result<&Layer, AppError> {
        self.layer(id).and_then(|l| {
            l.meta.crs.is_earth().then_some(l).ok_or_else(|| AppError::UnknownLayer(id.to_owned()))
        })
    }

    /// Claims for reading `layer`. An invalid token is always refused; a missing one only
    /// when auth is on and the layer is not public. With auth off, tokens are ignored.
    pub fn authorize(&self, headers: &HeaderMap, public: bool) -> Result<Option<Claims>, AppError> {
        if !self.verifier.enabled() {
            return Ok(None);
        }
        match auth::bearer(headers) {
            Some(token) => self.verifier.verify(token).map(Some).map_err(AppError::Unauthorized),
            None if public => Ok(None),
            None => Err(AppError::Unauthorized(AuthError::Missing)),
        }
    }

    #[cfg(test)]
    pub fn empty() -> Self {
        Self {
            generation: 0,
            loaded_at: SystemTime::now(),
            layers: BTreeMap::new(),
            extensions: Vec::new(),
            style: Arc::new(Style { background: None, layers: Vec::new() }),
            verifier: Arc::new(
                Verifier::load(&AuthConfig::default(), &Remotes::default())
                    .expect("no issuers: nothing to load"),
            ),
            functions: BTreeMap::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("loading auth keys")]
    Keys(#[from] KeyError),
    #[error("loading WMS style {path}")]
    Style {
        path: PathBuf,
        #[source]
        source: StyleError,
    },
}

/// Where a catalog comes from; fixed for the process lifetime.
#[derive(Debug, Clone)]
pub struct Source {
    pub schemas: Vec<String>,
    pub style_path: Option<PathBuf>,
    pub auth: AuthConfig,
    /// Key sets of `jwks_url` issuers, fetched once and refreshed in the background.
    pub remotes: Arc<Remotes>,
    pub function_schemas: Vec<String>,
}

pub async fn load(pool: &Pool, source: &Source, generation: u64) -> Result<Catalog, LoadError> {
    let layers: BTreeMap<String, Layer> = layers::discover(pool, &source.schemas)
        .await?
        .into_iter()
        .map(|l| (l.id.clone(), l))
        .collect();
    let extensions = extensions::detect(pool).await?;
    let functions = crate::functions::discover(pool, &source.function_schemas).await?;
    let verifier = Arc::new(Verifier::load(&source.auth, &source.remotes)?);
    let style = match &source.style_path {
        Some(path) => {
            Style::load(path).map_err(|source| LoadError::Style { path: path.clone(), source })?
        }
        None => Style::default_for(&layers),
    };
    for (style_layer, source) in style.unknown_sources(&layers) {
        tracing::warn!(style_layer, source, "style references a source that is not a layer");
    }
    Ok(Catalog {
        generation,
        loaded_at: SystemTime::now(),
        layers,
        extensions,
        style: Arc::new(style),
        verifier,
        functions,
    })
}

/// What a reload changed. Empty when the database still says the same thing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Changes {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
    /// Extensions whose installed version changed (including installs and drops).
    pub extensions: Vec<String>,
    pub style: bool,
    /// Trusted issuers or their keys changed.
    pub auth: bool,
    /// Query functions added, removed or changed.
    pub functions: Vec<String>,
}

impl Changes {
    pub const fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.changed.is_empty()
            && self.extensions.is_empty()
            && !self.style
            && !self.auth
            && self.functions.is_empty()
    }
}

pub fn diff(old: &Catalog, new: &Catalog) -> Changes {
    let in_old = |id: &String| old.layers.contains_key(id);
    let in_new = |id: &String| new.layers.contains_key(id);
    Changes {
        added: new.layers.keys().filter(|id| !in_old(id)).cloned().collect(),
        removed: old.layers.keys().filter(|id| !in_new(id)).cloned().collect(),
        changed: new
            .layers
            .iter()
            .filter(|(id, layer)| old.layers.get(*id).is_some_and(|before| before != *layer))
            .map(|(id, _)| id.clone())
            .collect(),
        extensions: new
            .extensions
            .iter()
            .filter(|e| {
                old.extensions.iter().find(|o| o.name == e.name).map(|o| &o.installed)
                    != Some(&e.installed)
            })
            .map(|e| e.name.to_owned())
            .collect(),
        style: old.style != new.style,
        auth: old.verifier.fingerprint() != new.verifier.fingerprint(),
        functions: old
            .functions
            .keys()
            .chain(new.functions.keys())
            .filter(|id| old.functions.get(*id) != new.functions.get(*id))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .cloned()
            .collect(),
    }
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ReloadReport {
    pub generation: u64,
    pub layers: usize,
    #[serde(flatten)]
    pub changes: Changes,
}

/// Holder of the live catalog plus a lock that serialises reloads.
#[derive(Debug)]
pub struct Live {
    current: RwLock<Arc<Catalog>>,
    reloading: tokio::sync::Mutex<()>,
    source: Source,
}

impl Live {
    pub fn new(catalog: Catalog, source: Source) -> Self {
        Self {
            current: RwLock::new(Arc::new(catalog)),
            reloading: tokio::sync::Mutex::new(()),
            source,
        }
    }

    /// Cheap: clones an `Arc` under a read lock that is never held across `.await`.
    pub fn snapshot(&self) -> Arc<Catalog> {
        self.current.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Rediscover and swap. On error the current catalog keeps serving.
    pub async fn reload(&self, pool: &Pool, reason: &str) -> Result<ReloadReport, LoadError> {
        let _serialised = self.reloading.lock().await;
        let old = self.snapshot();
        let mut next = load(pool, &self.source, old.generation).await.inspect_err(|error| {
            tracing::error!(
                reason,
                error = crate::errors::chain(error),
                "reload failed; keeping the current catalog"
            );
        })?;
        let changes = diff(&old, &next);
        if changes.is_empty() {
            tracing::debug!(reason, "reload: no changes");
        } else {
            next.generation = old.generation + 1;
            tracing::info!(reason, generation = next.generation, ?changes, "catalog reloaded");
            *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(next);
        }
        let current = self.snapshot();
        Ok(ReloadReport { generation: current.generation, layers: current.layers.len(), changes })
    }
}

#[cfg(test)]
mod tests;
