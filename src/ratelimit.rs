//! Per-client-IP rate limiting: `throttle-machines` keyed GCRA behind a rama layer.

use std::net::IpAddr;
use std::sync::Arc;

use rama::extensions::ExtensionsRef;
use rama::http::service::web::response::IntoResponse;
use rama::http::{HeaderMap, Request, Response};
use rama::net::stream::SocketInfo;
use rama::{Layer, Service};
use throttle_machines::{GcraParams, KeyedGcra};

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

#[derive(Debug, Clone)]
pub struct RateLimitLayer {
    limiter: Arc<KeyedGcra<IpAddr>>,
    stats: Arc<Stats>,
    trust_forwarded: bool,
}

impl RateLimitLayer {
    /// `None` when disabled (`requests_per_sec = 0`).
    pub fn from_config(config: &RateLimitConfig, stats: Arc<Stats>) -> Option<Self> {
        (config.requests_per_sec > 0.0).then(|| Self {
            limiter: Arc::new(KeyedGcra::new(GcraParams::from_rate(
                config.requests_per_sec,
                config.burst,
            ))),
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
    limiter: Arc<KeyedGcra<IpAddr>>,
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
            let decision = self.limiter.check(&client);
            if !decision.allowed {
                tracing::debug!(%client, retry_after = decision.retry_after, "rate limited");
                Stats::bump(&self.stats.rate_limited);
                return Ok(AppError::RateLimited { retry_after_secs: decision.retry_after }
                    .into_response());
            }
        }
        self.inner.serve(req).await
    }
}

#[cfg(test)]
mod tests;
