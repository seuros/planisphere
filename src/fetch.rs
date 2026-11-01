//! Small HTTP(S) client for JWKS documents and AWS credential endpoints, on rama's own
//! client pieces.
//!
//! rama's ready-made client needs its `dns` feature, which builds rama-dns (bindgen,
//! libclang). Its transport only needs candidate addresses, so the system resolver
//! (`tokio::net::lookup_host`) supplies them instead: same stack, no extra build deps.

use std::net::SocketAddr;
use std::time::Duration;

use rama::Service;
use rama::error::BoxError;
use rama::extensions::{Extensions, ExtensionsRef as _};
use rama::futures::StreamExt as _;
use rama::futures::stream::{self, BoxStream};
use rama::http::body::util::BodyExt as _;
use rama::http::{Body, Method, Request, StatusCode, header};
use rama::net::client::{AddressCandidates, ConnectorTargetStream, EstablishedClientConnection};
use rama::rt::Executor;
use rama::tcp::client::service::TcpConnector;
use rama::tls::rustls::client::TlsConnector;
use rama_http_backend::client::{HttpConnectRequestAdapter, HttpConnector};

/// A JWKS is a few kilobytes; anything near this is not one.
const MAX_BYTES: usize = 1 << 20;

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error(
        "{0}: only https:// (or http:// to a loopback or link-local metadata address) is allowed"
    )]
    Scheme(String),
    #[error("{url}: {source}")]
    Request {
        url: String,
        #[source]
        source: BoxError,
    },
    #[error("{url}: HTTP {status}")]
    Status { url: String, status: StatusCode },
    #[error("{url}: no answer within {secs}s")]
    Timeout { url: String, secs: u64 },
}

/// `GET url` for a JWKS document, returning the body of a 200 response.
pub async fn get(url: &str, timeout: Duration) -> Result<Vec<u8>, FetchError> {
    let accept = [(header::ACCEPT.as_str(), "application/jwk-set+json, application/json")];
    request(Method::GET, url, &accept, timeout).await
}

/// `method url` with extra headers, returning the body of a 200 response.
pub async fn request(
    method: Method,
    url: &str,
    headers: &[(&str, &str)],
    timeout: Duration,
) -> Result<Vec<u8>, FetchError> {
    tokio::time::timeout(timeout, fetch(method, url, headers))
        .await
        .map_err(|_| FetchError::Timeout { url: url.to_owned(), secs: timeout.as_secs() })?
}

async fn fetch(method: Method, url: &str, headers: &[(&str, &str)]) -> Result<Vec<u8>, FetchError> {
    let fail = |source: BoxError| FetchError::Request { url: url.to_owned(), source };
    let mut builder = Request::builder().method(method).uri(url);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder.body(Body::empty()).map_err(|e| fail(e.into()))?;
    let uri = request.uri();
    let host = uri.host().map(|h| h.to_string()).unwrap_or_default();
    let host = host.trim_matches(['[', ']']).to_owned();
    let secure = match uri.scheme_str() {
        Some("https") => true,
        Some("http") if is_loopback(&host) || is_metadata(&host) => false,
        _ => return Err(FetchError::Scheme(url.to_owned())),
    };
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
    request.extensions().insert(ConnectorTargetStream::new(SystemResolver { host, port }));

    let connector = HttpConnectRequestAdapter::new(HttpConnector::<_, Body>::new(
        TlsConnector::auto(TcpConnector::new()),
        Executor::default(),
    ));
    let EstablishedClientConnection { input, conn } =
        connector.serve(request).await.map_err(|e| fail(e.into()))?;
    let response = conn.serve(input).await.map_err(fail)?;
    if response.status() != StatusCode::OK {
        return Err(FetchError::Status { url: url.to_owned(), status: response.status() });
    }
    let body = Body::with_limit(response.into_body(), MAX_BYTES)
        .collect()
        .await
        .map_err(|e| fail(e.into()))?
        .to_bytes();
    Ok(body.to_vec())
}

fn is_loopback(host: &str) -> bool {
    host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Cloud metadata endpoints: IPv4 link-local (169.254.0.0/16: EC2, ECS, EKS Pod Identity)
/// and EC2's IPv6 metadata address. They are reachable only from the instance itself.
fn is_metadata(host: &str) -> bool {
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => {
            ip == std::net::Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)
        }
        Err(_) => false,
    }
}

/// Candidate addresses from the operating system's resolver, resolved when dialled.
struct SystemResolver {
    host: String,
    port: u16,
}

impl AddressCandidates for SystemResolver {
    fn stream<'a>(&'a self, _: &'a Extensions) -> BoxStream<'a, Result<SocketAddr, BoxError>> {
        stream::once(async move {
            tokio::net::lookup_host((self.host.as_str(), self.port)).await.map_or_else(
                |e| vec![Err(BoxError::from(e))],
                |addrs| addrs.map(Ok).collect::<Vec<_>>(),
            )
        })
        .flat_map(stream::iter)
        .boxed()
    }
}

#[cfg(test)]
mod tests;
