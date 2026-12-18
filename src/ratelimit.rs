//! Per-client-IP rate limiting: `throttle-machines` keyed GCRA behind a rama layer.

use rama::telemetry::tracing;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rama::extensions::ExtensionsRef;
use rama::http::service::web::response::IntoResponse;
use rama::http::{HeaderMap, Request, Response};
use rama::net::stream::SocketInfo;
use rama::{Layer, Service};
use throttle_machines::{GcraPolicy, KeyedGcra};

use crate::config::RateLimitConfig;
use crate::server::AppError;
use crate::status::Stats;

/// Liveness/readiness probes are never limited.
const EXEMPT: &[&str] = &["/health", "/ready", "/metrics"];

/// Client IP: first `X-Forwarded-For` hop when the proxy in front is trusted, else the peer.
fn client_ip(headers: &HeaderMap, peer: Option<IpAddr>, trust_forwarded: bool) -> Option<IpAddr> {
    let forwarded = trust_forwarded
        .then(|| {
            headers.get("x-forwarded-for")?.to_str().ok()?.split(',').next()?.trim().parse().ok()
        })
        .flatten();
    forwarded.or(peer)
}

/// `per_second` sustained, `burst` back to back from idle (0 and 1 both mean no burst).
/// `None` for a rate no nanosecond interval can express (zero, negative, NaN, or past one
/// call per nanosecond), which limits nothing.
fn policy(per_second: f64, burst: u32) -> Option<GcraPolicy> {
    let interval = Duration::try_from_secs_f64(per_second.recip()).ok()?;
    GcraPolicy::new(interval, interval.checked_mul(burst.saturating_sub(1))?)
}

/// A keyed limiter and the epoch its `Duration` clock counts from.
#[derive(Debug)]
struct Limiter {
    gcra: KeyedGcra<IpAddr>,
    epoch: Instant,
}

#[derive(Debug, Clone)]
pub struct RateLimitLayer {
    limiter: Arc<Limiter>,
    stats: Arc<Stats>,
    trust_forwarded: bool,
}

impl RateLimitLayer {
    /// `None` when disabled (`requests_per_sec = 0`).
    pub fn from_config(config: &RateLimitConfig, stats: Arc<Stats>) -> Option<Self> {
        let policy = policy(config.requests_per_sec, config.burst)?;
        Some(Self {
            limiter: Arc::new(Limiter { gcra: KeyedGcra::new(policy), epoch: Instant::now() }),
            trust_forwarded: config.trust_x_forwarded_for,
            stats,
        })
    }
}

impl<S> Layer<S> for RateLimitLayer {
    type Service = RateLimit<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RateLimit {
            inner,
            limiter: self.limiter.clone(),
            trust_forwarded: self.trust_forwarded,
            stats: self.stats.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RateLimit<S> {
    inner: S,
    limiter: Arc<Limiter>,
    stats: Arc<Stats>,
    trust_forwarded: bool,
}

impl<S> Service<Request> for RateLimit<S>
where
    S: Service<Request, Output = Response>,
{
    type Output = Response;
    type Error = S::Error;

    async fn serve(&self, req: Request) -> Result<Self::Output, Self::Error> {
        if !EXEMPT.contains(&&*req.uri().path_or_root()) {
            let peer = req
                .extensions()
                .ingress()
                .and_then(|ext| ext.get_ref::<SocketInfo>())
                .map(|socket| std::net::SocketAddr::from(socket.peer_addr()).ip());
            // TCP always provides a peer; only exotic transports (unix sockets) lack one.
            let Some(client) = client_ip(req.headers(), peer, self.trust_forwarded) else {
                tracing::debug!("no client address on request; not rate limited");
                return self.inner.serve(req).await;
            };
            let now = self.limiter.epoch.elapsed();
            if let Err(refusal) = self.limiter.gcra.check(&client, now) {
                let retry_after = self.limiter.gcra.retry_after(&client, now).as_secs_f64();
                tracing::debug!(%client, %refusal, retry_after, "rate limited");
                Stats::bump(&self.stats.rate_limited);
                return Ok(AppError::RateLimited { retry_after_secs: retry_after }.into_response());
            }
        }
        self.inner.serve(req).await
    }
}

#[cfg(test)]
mod tests;
