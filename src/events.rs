//! Live data-change events. Database triggers `NOTIFY planisphere_changes` (see
//! `sql/planisphere-changes.sql`); the listener publishes each change here, and `/events`
//! streams it as SSE to every subscriber allowed to read the layer: for a tenant-scoped
//! change, only subscribers of that tenant. Clients then refetch that layer's tiles.

use rama::telemetry::tracing;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rama::futures::async_stream::stream_fn;
use rama::http::HeaderMap;
use rama::http::Response;
use rama::http::service::web::extract::{Query, State};
use rama::http::service::web::response::{IntoResponse, Sse};
use rama::http::sse::Event;
use rama::http::sse::server::{KeepAlive, KeepAliveStream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

use crate::auth::{self, AuthError, Claims};
use crate::catalog::Catalog;
use crate::server::{App, AppError};
use crate::status::Stats;

pub const CHANNEL: &str = "planisphere_changes";
/// Events buffered per subscriber before it is told to resync.
const CAPACITY: usize = 1024;

/// One `NOTIFY planisphere_changes` payload.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Change {
    pub layer: String,
    #[serde(default)]
    pub tenant: Option<String>,
    /// WGS84 `[w, s, e, n]` of what changed, when the producer knows it.
    #[serde(default)]
    pub bbox: Option<[f64; 4]>,
}

#[derive(Debug, Clone)]
pub enum Published {
    Change(Change),
    /// The catalog was reloaded: layers may have appeared or gone.
    Catalog {
        generation: u64,
    },
}

#[derive(Debug)]
pub struct Hub {
    tx: broadcast::Sender<Arc<Published>>,
}

impl Default for Hub {
    fn default() -> Self {
        Self { tx: broadcast::channel(CAPACITY).0 }
    }
}

impl Hub {
    /// No subscribers is fine: nobody is watching.
    pub fn publish(&self, event: Published) {
        let _no_subscribers_is_ok = self.tx.send(Arc::new(event));
    }

    fn subscribe(&self) -> broadcast::Receiver<Arc<Published>> {
        self.tx.subscribe()
    }
}

/// Parse a payload; malformed ones are logged and dropped (they come from user SQL).
pub fn parse(payload: &str) -> Option<Change> {
    serde_json::from_str(payload)
        .inspect_err(
            |error| tracing::warn!(%error, payload, "ignoring malformed {CHANNEL} payload"),
        )
        .ok()
}

/// Who is listening and what they may see.
#[derive(Debug, Clone)]
pub struct Subscriber {
    /// `None` = every layer the subscriber may read.
    pub layers: Option<HashSet<String>>,
    pub claims: Option<Claims>,
}

/// Should `change` reach `subscriber`, given the catalog at delivery time?
pub fn visible(change: &Change, subscriber: &Subscriber, catalog: &Catalog) -> bool {
    let Some(layer) = catalog.layers.get(&change.layer) else { return false };
    if subscriber.layers.as_ref().is_some_and(|wanted| !wanted.contains(&change.layer)) {
        return false;
    }
    if !catalog.verifier.enabled() || layer.meta.public {
        return true;
    }
    let Some(claims) = &subscriber.claims else { return false };
    change.tenant.as_ref().is_none_or(|tenant| claims.tenant.as_ref() == Some(tenant))
}

#[derive(Debug, Serialize, PartialEq)]
struct ChangeEvent<'a> {
    layer: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    bbox: Option<[f64; 4]>,
}

#[derive(Debug, Deserialize)]
pub struct EventsQuery {
    /// Comma-separated layer ids; default every readable layer.
    layers: Option<String>,
    /// For `EventSource`, which cannot send headers (RFC 6750 §2.3).
    access_token: Option<String>,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn sse(name: &str, data: String) -> Result<Event<String>, rama::error::BoxError> {
    Ok(Event::new().try_with_event(name)?.with_data(data))
}

/// `GET /events`: `change`, `catalog`, `resync` and (on token expiry) `expired` events.
pub async fn stream(
    State(app): State<Arc<App>>,
    Query(query): Query<EventsQuery>,
    headers: HeaderMap,
) -> Response {
    let catalog = app.catalog.snapshot();
    let token = auth::bearer(&headers).or(query.access_token.as_deref());
    let claims = match (token, catalog.verifier.enabled()) {
        (Some(token), true) => match catalog.verifier.verify(token) {
            Ok(claims) => Some(claims),
            Err(error) => return AppError::Unauthorized(error).into_response(),
        },
        _ => None,
    };
    let layers =
        query.layers.map(|l| l.split(',').map(|s| s.trim().to_owned()).collect::<HashSet<_>>());
    if let Some(wanted) = &layers {
        let readable = wanted.iter().any(|id| {
            catalog
                .layers
                .get(id)
                .is_some_and(|l| l.meta.public || !catalog.verifier.enabled() || claims.is_some())
        });
        if !readable {
            return AppError::Unauthorized(AuthError::Missing).into_response();
        }
    }
    let subscriber = Subscriber { layers, claims };
    let mut rx = app.events.subscribe();
    let mut shutdown = app.shutdown.subscribe();
    let expires_in = subscriber
        .claims
        .as_ref()
        .and_then(|c| c.expires_at)
        .map(|exp| exp.saturating_sub(now_secs()));
    Stats::bump(&app.stats.event_streams);

    Sse::new(KeepAliveStream::new(
        KeepAlive::new(),
        stream_fn(move |mut yielder| async move {
            let _gauge = StreamGauge(app.stats.clone());
            yielder
                .yield_item(sse("ready", json!({ "generation": catalog.generation }).to_string()))
                .await;
            let expiry =
                tokio::time::sleep(Duration::from_secs(expires_in.unwrap_or(u64::MAX / 4)));
            tokio::pin!(expiry);
            loop {
                let event = tokio::select! {
                    () = shutting_down(&mut shutdown) => break,
                    () = &mut expiry => {
                        yielder.yield_item(sse("expired", "{}".to_owned())).await;
                        break;
                    }
                    event = rx.recv() => event,
                };
                let item = match event {
                    Ok(published) => match &*published {
                        Published::Change(change) => {
                            if !visible(change, &subscriber, &app.catalog.snapshot()) {
                                continue;
                            }
                            Stats::bump(&app.stats.events_delivered);
                            let data = ChangeEvent { layer: &change.layer, bbox: change.bbox };
                            sse(
                                "change",
                                serde_json::to_string(&data).expect("plain struct serializes"),
                            )
                        }
                        Published::Catalog { generation } => {
                            sse("catalog", json!({ "generation": generation }).to_string())
                        }
                    },
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        sse("resync", json!({ "missed": missed }).to_string())
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                yielder.yield_item(item).await;
            }
        }),
    ))
    .into_response()
}

/// Resolves once shutdown starts. Wrapped so the non-`Send` `watch::Ref` never crosses an await.
async fn shutting_down(shutdown: &mut tokio::sync::watch::Receiver<bool>) {
    // An Err means the sender is gone, which also means we are shutting down.
    let _closed_or_down = shutdown.wait_for(|down| *down).await.map(|_| ());
}

/// Decrements the open-stream gauge however the stream ends (client gone, expiry, shutdown).
struct StreamGauge(Arc<Stats>);

impl Drop for StreamGauge {
    fn drop(&mut self) {
        self.0.event_streams.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests;
