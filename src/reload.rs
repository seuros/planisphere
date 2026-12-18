//! Catalog reload triggers: `SIGHUP`, and `LISTEN planisphere_reload` fed by the optional event
//! trigger in `sql/planisphere-reload.sql` (or any `NOTIFY planisphere_reload`). The MCP `reload`
//! tool calls [`crate::catalog::Live::reload`] directly.

use rama::telemetry::tracing;
use std::num::NonZeroU8;
use std::sync::Arc;
use std::time::Duration;

use chrono_machines::{Exponential, Retry};
use rama::graceful::{Scope, WeakScope};
use sqlx::postgres::PgListener;
use tokio::sync::mpsc;

use crate::db::Listener;
use crate::events::{self, Published};
use crate::server::App;

pub const CHANNEL: &str = "planisphere_reload";
/// DDL arrives in bursts (a migration, a fixtures file); coalesce them into one reload.
const DEBOUNCE: Duration = Duration::from_millis(500);
/// Listener reconnect: 500ms doubling to 30s, 20% jitter, never gives up.
const RECONNECT: Exponential =
    match Exponential::new(Duration::from_millis(500), 2.0, Duration::from_secs(30), 0.2) {
        Some(shape) => shape,
        None => panic!("invalid reconnect backoff"),
    };

pub fn spawn(app: &Arc<App>, notify_config: Listener, scope: &Scope) {
    #[cfg(unix)]
    scope.spawn_task(sighup(app.clone(), scope.clone_weak()));
    scope.spawn_task(listen(app.clone(), notify_config, scope.clone_weak()));
}

async fn reload(app: &App, reason: &str) {
    // Errors are logged by `Live::reload`; the current catalog keeps serving.
    let reloaded = app.catalog.reload(&app.pool, reason).await;
    if reloaded.is_ok() {
        // Function DDL can change tiles without changing any layer metadata.
        app.cache.invalidate_all();
    }
    if let Ok(report) = reloaded
        && !report.changes.is_empty()
    {
        crate::status::Stats::bump(&app.stats.reloads);
        app.events.publish(Published::Catalog { generation: report.generation });
    }
}

#[cfg(unix)]
async fn sighup(app: Arc<App>, scope: WeakScope) {
    use tokio::signal::unix::{SignalKind, signal};
    let mut hangups = match signal(SignalKind::hangup()) {
        Ok(hangups) => hangups,
        Err(error) => {
            tracing::error!(%error, "cannot install SIGHUP handler; reload via NOTIFY or MCP only");
            return;
        }
    };
    loop {
        tokio::select! {
            () = scope.cancelled() => return,
            received = hangups.recv() => {
                if received.is_none() { return; }
                reload(&app, "SIGHUP").await;
            }
        }
    }
}

/// Holds one dedicated connection (pooled ones are recycled, which would drop the LISTEN).
async fn listen(app: Arc<App>, config: Listener, scope: WeakScope) {
    let mut reconnect = Retry::new(RECONNECT.into(), None);
    loop {
        let session = tokio::select! {
            () = scope.cancelled() => return,
            session = listen_once(&app, &config, reconnect.failures() > 0) => session,
        };
        app.stats.listener_connected.store(false, std::sync::atomic::Ordering::Relaxed);
        let delay = match session {
            Ok(()) => {
                reconnect.succeeded();
                RECONNECT.delay(NonZeroU8::MIN, rand::random())
            }
            Err(error) => {
                // Unbounded: never refused.
                let delay = reconnect.failed(rand::random()).unwrap_or(RECONNECT.max());
                tracing::warn!(
                    error = crate::errors::chain(&error),
                    attempt = reconnect.failures(),
                    "reload listener disconnected"
                );
                delay
            }
        };
        tokio::select! {
            () = scope.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
    }
}

/// Why a listener session ended.
#[derive(Debug, thiserror::Error)]
enum SessionError {
    #[error("listener connection failed")]
    Db(#[from] sqlx::Error),
    #[error("listener connection lost")]
    Lost,
}

/// One connected session; returns when the connection ends.
async fn listen_once(
    app: &Arc<App>,
    listener: &Listener,
    resumed: bool,
) -> Result<(), SessionError> {
    // A fresh connection per session: sqlx would otherwise reconnect behind our back, and the
    // status flag and catch-up reload would miss it.
    let mut connection = PgListener::connect_with(&listener.pool).await?;
    connection.eager_reconnect(false);
    connection.listen_all([CHANNEL, events::CHANNEL]).await?;
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let hub_app = app.clone();
    let pump = tokio::spawn(async move {
        loop {
            match connection.try_recv().await? {
                // Data changes fan out at once; they were already deduplicated per transaction.
                Some(n) if n.channel() == events::CHANNEL => {
                    if let Some(change) = events::parse(n.payload()) {
                        // Invalidate before telling clients, so their refetch misses.
                        hub_app.cache.invalidate(&change.layer, change.tenant.as_deref());
                        hub_app.events.publish(Published::Change(change));
                    }
                }
                Some(n) => {
                    // A send error means the session loop is gone; stop pumping.
                    if tx.send(n.payload().to_owned()).is_err() {
                        return Ok(());
                    }
                }
                None => return Err(SessionError::Lost),
            }
        }
    });
    tracing::info!(channels = ?[CHANNEL, events::CHANNEL], "listening for catalog and data changes");
    app.stats.listener_connected.store(true, std::sync::atomic::Ordering::Relaxed);
    if resumed {
        // Notifications sent while disconnected are lost; catch up once.
        reload(app, "listener reconnected").await;
    }

    while let Some(first) = rx.recv().await {
        let mut reasons = vec![first];
        let deadline = tokio::time::sleep(DEBOUNCE);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                () = &mut deadline => break,
                more = rx.recv() => match more {
                    Some(payload) => reasons.push(payload),
                    None => break,
                },
            }
        }
        reasons.dedup();
        reload(app, &format!("NOTIFY {}", reasons.join(", "))).await;
    }
    pump.await.unwrap_or(Ok(()))
}
