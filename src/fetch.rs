//! Small HTTP(S) client for JWKS documents, AWS credential endpoints and geocoder
//! downloads, on rama's own client pieces.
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
use rama::http::{Body, Method, Request, Response, StatusCode, header};
use rama::net::client::{AddressCandidates, ConnectorTargetStream, EstablishedClientConnection};
use rama::rt::Executor;
use rama::tcp::client::service::TcpConnector;
use rama::tls::rustls::client::TlsConnector;
use rama_http_backend::client::{HttpConnectRequestAdapter, HttpConnector};
use tokio::io::AsyncWriteExt as _;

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
    Status {
        url: String,
        status: StatusCode,
        /// `url` is a redirect's target, not the URL asked for.
        redirected: bool,
    },
    #[error("{url}: no answer within {secs}s")]
    Timeout { url: String, secs: u64 },
    #[error("{url}: more than {MAX_REDIRECTS} redirects")]
    Redirects { url: String },
    #[error("{url}: redirect without a usable Location")]
    BadRedirect { url: String },
    #[error("writing {path}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl FetchError {
    /// Whether the same request may well succeed later: the server is overloaded, down or
    /// restarting (408, 429, 5xx), it redirected to a file not there yet (404 on a
    /// redirect target), the answer stalled, the connection was refused or reset, or the
    /// name did not resolve. A refused scheme, a redirect loop, a 404 on the URL asked for,
    /// other 4xx and local write errors are not.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Status { status, redirected, .. } => {
                matches!(status.as_u16(), 408 | 429 | 500..=599)
                    || (*redirected && *status == StatusCode::NOT_FOUND)
            }
            Self::Timeout { .. } => true,
            Self::Request { source, .. } => connection_failure(source.as_ref()),
            Self::Scheme(_)
            | Self::Redirects { .. }
            | Self::BadRedirect { .. }
            | Self::Io { .. } => false,
        }
    }

    /// A 404, whether on the URL asked for or on a redirect's target.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Status { status: StatusCode::NOT_FOUND, .. })
    }
}

/// A name the system resolver could not resolve; marks the error for [`connection_failure`].
#[derive(Debug, thiserror::Error)]
#[error("resolving {host}: {source}")]
pub struct DnsError {
    host: String,
    #[source]
    source: std::io::Error,
}

/// A failure to resolve, reach or keep talking to the server, anywhere in `error`'s chain.
fn connection_failure(error: &(dyn std::error::Error + 'static)) -> bool {
    use std::io::ErrorKind;
    let mut next = Some(error);
    while let Some(error) = next {
        if error.is::<DnsError>() {
            return true;
        }
        if let Some(io) = error.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::NotConnected
                    | ErrorKind::BrokenPipe
                    | ErrorKind::TimedOut
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::NetworkDown
            )
        {
            return true;
        }
        next = error.source();
    }
    false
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
    let response = send(method, url, headers).await?;
    if response.status() != StatusCode::OK {
        let status = response.status();
        return Err(FetchError::Status { url: url.to_owned(), status, redirected: false });
    }
    collect(url, response.into_body(), MAX_BYTES).await
}

async fn collect(url: &str, body: Body, limit: usize) -> Result<Vec<u8>, FetchError> {
    let body = Body::with_limit(body, limit)
        .collect()
        .await
        .map_err(|e| FetchError::Request { url: url.to_owned(), source: e.into() })?
        .to_bytes();
    Ok(body.to_vec())
}

/// One request, one response: no redirects, any status.
async fn send(
    method: Method,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<Response<Body>, FetchError> {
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
    conn.serve(input).await.map_err(fail)
}

/// Redirects followed by [`get_limited`] and [`download`].
const MAX_REDIRECTS: usize = 5;

/// `method url`, following redirects (each hop passes the same scheme check), to a 200.
async fn follow(
    method: &Method,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<Response<Body>, FetchError> {
    let mut url = url.to_owned();
    for hop in 0..=MAX_REDIRECTS {
        let response = send(method.clone(), &url, headers).await?;
        let status = response.status();
        if status == StatusCode::OK {
            return Ok(response);
        }
        if !status.is_redirection() {
            return Err(FetchError::Status { url, status, redirected: hop > 0 });
        }
        let location = response.headers().get(header::LOCATION).and_then(|v| v.to_str().ok());
        url = location
            .and_then(|location| redirect_target(&url, location))
            .ok_or_else(|| FetchError::BadRedirect { url: url.clone() })?;
    }
    Err(FetchError::Redirects { url })
}

/// An absolute `Location`, or a path on the same origin. Never from https to plain http:
/// a remote server must not be able to point the client at loopback or metadata endpoints.
fn redirect_target(from: &str, location: &str) -> Option<String> {
    if location.starts_with("https://") {
        return Some(location.to_owned());
    }
    if location.starts_with("http://") {
        return (!from.starts_with("https://")).then(|| location.to_owned());
    }
    let path = location.strip_prefix('/')?;
    let scheme_end = from.find("://")? + 3;
    let origin_end = from[scheme_end..].find('/').map_or(from.len(), |i| scheme_end + i);
    Some(format!("{}/{path}", &from[..origin_end]))
}

/// `GET url` following redirects, returning a 200 body of at most `limit` bytes.
pub async fn get_limited(
    url: &str,
    headers: &[(&str, &str)],
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>, FetchError> {
    let fetch =
        async { collect(url, follow(&Method::GET, url, headers).await?.into_body(), limit).await };
    tokio::time::timeout(timeout, fetch)
        .await
        .map_err(|_| FetchError::Timeout { url: url.to_owned(), secs: timeout.as_secs() })?
}

/// `HEAD url` following redirects: the `Content-Length` of the 200, `None` when it sends
/// none (or one that is not a number).
pub async fn content_length(
    url: &str,
    headers: &[(&str, &str)],
    timeout: Duration,
) -> Result<Option<u64>, FetchError> {
    let response = tokio::time::timeout(timeout, follow(&Method::HEAD, url, headers))
        .await
        .map_err(|_| FetchError::Timeout { url: url.to_owned(), secs: timeout.as_secs() })??;
    Ok(response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok()))
}

/// Stream `GET url` (following redirects) into `dest` without buffering the body, passing
/// every chunk to `inspect` (a running checksum). Fails when no data arrives for `idle`.
/// Returns the bytes written.
pub async fn download(
    url: &str,
    headers: &[(&str, &str)],
    dest: &std::path::Path,
    idle: Duration,
    mut inspect: impl FnMut(&[u8]),
) -> Result<u64, FetchError> {
    let timeout = || FetchError::Timeout { url: url.to_owned(), secs: idle.as_secs() };
    let io = |source| FetchError::Io { path: dest.to_owned(), source };
    let mut body = tokio::time::timeout(idle, follow(&Method::GET, url, headers))
        .await
        .map_err(|_| timeout())??
        .into_body();
    let mut file = tokio::fs::File::create(dest).await.map_err(io)?;
    let mut written = 0_u64;
    while let Some(frame) = tokio::time::timeout(idle, body.frame()).await.map_err(|_| timeout())? {
        let frame = frame.map_err(|e| FetchError::Request { url: url.to_owned(), source: e })?;
        if let Ok(data) = frame.into_data() {
            inspect(&data);
            file.write_all(&data).await.map_err(io)?;
            written += data.len() as u64;
        }
    }
    file.flush().await.map_err(io)?;
    file.sync_all().await.map_err(io)?;
    Ok(written)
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
                |source| vec![Err(BoxError::from(DnsError { host: self.host.clone(), source }))],
                |addrs| addrs.map(Ok).collect::<Vec<_>>(),
            )
        })
        .flat_map(stream::iter)
        .boxed()
    }
}

#[cfg(test)]
mod tests;
