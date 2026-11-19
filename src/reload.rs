//! Catalog reload triggers: `SIGHUP`, and `LISTEN planisphere_reload` fed by the optional event
//! trigger in `sql/planisphere-reload.sql` (or any `NOTIFY planisphere_reload`). The MCP `reload`
//! tool calls [`crate::catalog::Live::reload`] directly.

use std::num::NonZeroU8;
use std::sync::Arc;
use std::time::Duration;

use chrono_machines::{Exponential, Retry};
use rama::futures::{StreamExt, stream};
use rama::graceful::ShutdownGuard;
use tokio::sync::mpsc;
use tokio_postgres::tls::{MakeTlsConnect, TlsConnect};
use tokio_postgres::{AsyncMessage, NoTls, Socket};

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

pub fn spawn(app: &Arc<App>, notify_config: Listener, guard: &ShutdownGuard) {
    #[cfg(unix)]
    guard.spawn_task(sighup(app.clone(), guard.clone()));
    guard.spawn_task(listen(app.clone(), notify_config, guard.clone()));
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
async fn sighup(app: Arc<App>, guard: ShutdownGuard) {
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
            () = guard.cancelled() => return,
            received = hangups.recv() => {
                if received.is_none() { return; }
                reload(&app, "SIGHUP").await;
            }
        }
    }
}

/// Holds one dedicated connection (pooled ones are recycled, which would drop the LISTEN).
async fn listen(app: Arc<App>, config: Listener, guard: ShutdownGuard) {
    let mut reconnect = Retry::new(RECONNECT.into(), None);
    loop {
        let session = tokio::select! {
            () = guard.cancelled() => return,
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
            () = guard.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
    }
}

/// One connected session; returns when the connection ends.
async fn listen_once(
    app: &Arc<App>,
    listener: &Listener,
    resumed: bool,
) -> Result<(), tokio_postgres::Error> {
    let config = match &listener.iam {
        Some(auth) => auth.authenticate(&listener.config).await,
        None => listener.config.clone(),
    };
    match &listener.tls {
        Some(rustls) => listen_session(app, &config, rustls.clone(), resumed).await,
        None => listen_session(app, &config, NoTls, resumed).await,
    }
}

/// One connected session; generic because plain and TLS connections are different types.
async fn listen_session<T>(
    app: &Arc<App>,
    config: &tokio_postgres::Config,
    tls: T,
    resumed: bool,
) -> Result<(), tokio_postgres::Error>
where
    T: MakeTlsConnect<Socket> + Send,
    T::Stream: Send + 'static,
    T::TlsConnect: Send,
    <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
{
    let (client, mut connection) = config.connect(tls).await?;
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let hub_app = app.clone();
    let pump = tokio::spawn(async move {
        let mut messages = stream::poll_fn(move |cx| connection.poll_message(cx));
        while let Some(message) = messages.next().await {
            match message {
                // Data changes fan out at once; they were already deduplicated per transaction.
                Ok(AsyncMessage::Notification(n)) if n.channel() == events::CHANNEL => {
                    if let Some(change) = events::parse(n.payload()) {
                        // Invalidate before telling clients, so their refetch misses.
                        hub_app.cache.invalidate(&change.layer, change.tenant.as_deref());
                        hub_app.events.publish(Published::Change(change));
                    }
                }
                Ok(AsyncMessage::Notification(n)) => {
                    // A send error means the session loop is gone; stop pumping.
                    if tx.send(n.payload().to_owned()).is_err() {
                        break;
                    }
                }
                Ok(_) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    });
    client.batch_execute(&format!("LISTEN {CHANNEL}; LISTEN {}", events::CHANNEL)).await?;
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
    drop(client);
    pump.await.unwrap_or(Ok(()))
}
