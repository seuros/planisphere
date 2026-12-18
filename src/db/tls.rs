//! libpq-compatible connection strings and TLS for `PostgreSQL`. Operators paste libpq
//! connection strings (URLs or `key=value` lists), so `sslmode`, `sslrootcert`, `sslcert` and
//! `sslkey` mean what libpq says they mean:
//!
//! | `sslmode`     | encrypted | server verified                                   |
//! |---------------|-----------|---------------------------------------------------|
//! | `disable`     | no        | –                                                 |
//! | `prefer`      | if offered| no (falls back to plaintext)                      |
//! | `require`     | yes       | no, unless `sslrootcert` is set (then `verify-ca`)|
//! | `verify-ca`   | yes       | certificate chain, host name not checked          |
//! | `verify-full` | yes       | chain and host name (use this with Amazon RDS)    |
//!
//! sqlx's rustls backend does the handshake and verification. It trusts the operating
//! system's trust store plus `sslrootcert` when given (libpq trusts only `sslrootcert`): with
//! a pinned CA bundle, `verify-full` still requires the RDS host name, but `verify-ca` would
//! accept any publicly trusted certificate, so prefer `verify-full`. Certificate and key files
//! are read and checked here, once, so a bad path fails at startup.

use rama::telemetry::tracing;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use rustls::RootCertStore;
use rustls::pki_types::pem::{self, PemObject};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sqlx::postgres::{PgConnectOptions, PgSslMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Disable,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl Mode {
    fn parse(value: &str) -> Result<Self, TlsError> {
        Ok(match value {
            "disable" => Self::Disable,
            "allow" | "prefer" => Self::Prefer,
            "require" => Self::Require,
            "verify-ca" => Self::VerifyCa,
            "verify-full" => Self::VerifyFull,
            other => return Err(TlsError::Mode(other.to_owned())),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub mode: Mode,
    pub root_cert: Option<PathBuf>,
    pub client_cert: Option<PathBuf>,
    pub client_key: Option<PathBuf>,
}

impl Settings {
    /// Is every connection encrypted? `prefer` may fall back to plaintext, so no.
    pub const fn encrypts(&self) -> bool {
        matches!(self.mode, Mode::Require | Mode::VerifyCa | Mode::VerifyFull)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    #[error("unknown sslmode {0:?}")]
    Mode(String),
    #[error("invalid database.url")]
    Url(#[source] sqlx::Error),
    #[error("reading {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: pem::Error,
    },
    #[error("{0} contains no certificates")]
    NoCertificates(PathBuf),
    #[error("loading the system trust store found no certificates")]
    NoSystemRoots,
}

/// Keys planisphere handles itself, with libpq's semantics.
const TLS_KEYS: [&str; 4] = ["sslmode", "sslrootcert", "sslcert", "sslkey"];

/// A parsed connection string, before TLS is applied (see [`configure`]).
#[derive(Debug, Clone)]
pub struct Parsed {
    pub options: PgConnectOptions,
    pub settings: Settings,
    /// The user the connection string names; libpq falls back to the OS user without one.
    pub user: Option<String>,
}

/// Split a libpq connection string into connection options and TLS settings.
pub fn parse(conn: &str) -> Result<Parsed, TlsError> {
    let (rest, pairs) = extract(conn);
    let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let root_cert = get("sslrootcert").map(PathBuf::from);
    let mut mode = get("sslmode").map(|m| Mode::parse(&m)).transpose()?.unwrap_or(Mode::Prefer);
    // libpq: with a root certificate, `require` behaves like `verify-ca`.
    if mode == Mode::Require && root_cert.is_some() {
        mode = Mode::VerifyCa;
    }
    let (url, user) = if is_url(&rest) {
        let user = url_user(&rest);
        (rest, user)
    } else {
        dsn_url(&rest)
    };
    let options = PgConnectOptions::from_str(&url).map_err(TlsError::Url)?;
    let settings = Settings {
        mode,
        root_cert,
        client_cert: get("sslcert").map(PathBuf::from),
        client_key: get("sslkey").map(PathBuf::from),
    };
    Ok(Parsed { options, settings, user })
}

fn is_url(conn: &str) -> bool {
    conn.starts_with("postgres://") || conn.starts_with("postgresql://")
}

/// The user of a `postgres://` URL: its userinfo, else a `user=` query parameter.
fn url_user(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    let from_userinfo = authority
        .rsplit_once('@')
        .map(|(userinfo, _)| userinfo.split(':').next().unwrap_or_default())
        .filter(|user| !user.is_empty())
        .map(percent_decode);
    from_userinfo.or_else(|| {
        let (_, query) = rest.split_once('?')?;
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix("user="))
            .filter(|user| !user.is_empty())
            .map(percent_decode)
    })
}

/// A `key=value` string as an authority-less `postgres:` URL, which sqlx parses with the
/// same keys; and its user. Without `host`, sqlx (like libpq) uses `$PGHOST` or the socket.
fn dsn_url(conn: &str) -> (String, Option<String>) {
    let pairs = dsn_pairs(conn);
    let user = pairs.iter().find(|(k, ..)| k == "user").map(|(_, v, _)| v.clone());
    let query: Vec<String> = pairs
        .iter()
        .map(|(key, value, _)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect();
    (format!("postgres:?{}", query.join("&")), user.filter(|u| !u.is_empty()))
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.extend([
                '%',
                char::from(HEX[usize::from(byte >> 4)]),
                char::from(HEX[usize::from(byte & 15)]),
            ]);
        }
    }
    out
}

/// Remove [`TLS_KEYS`] from a URL query or a `key=value` string, returning both parts.
fn extract(conn: &str) -> (String, Vec<(String, String)>) {
    let mut found = Vec::new();
    if conn.starts_with("postgres://") || conn.starts_with("postgresql://") {
        let Some((base, query)) = conn.split_once('?') else { return (conn.to_owned(), found) };
        let kept: Vec<&str> = query
            .split('&')
            .filter(|pair| match pair.split_once('=') {
                Some((k, v)) if TLS_KEYS.contains(&k) => {
                    found.push((k.to_owned(), percent_decode(v)));
                    false
                }
                _ => !pair.is_empty(),
            })
            .collect();
        let rest =
            if kept.is_empty() { base.to_owned() } else { format!("{base}?{}", kept.join("&")) };
        return (rest, found);
    }
    let kept: Vec<String> = dsn_pairs(conn)
        .into_iter()
        .filter_map(|(k, v, raw)| {
            if TLS_KEYS.contains(&k.as_str()) {
                found.push((k, v));
                None
            } else {
                Some(raw)
            }
        })
        .collect();
    (kept.join(" "), found)
}

/// `key=value key='quoted value'` → `(key, value, original text)`.
fn dsn_pairs(conn: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut chars = conn.char_indices().peekable();
    while let Some(&(start, c)) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut key = String::new();
        while let Some(&(_, c)) = chars.peek() {
            if c == '=' || c.is_whitespace() {
                break;
            }
            key.push(c);
            chars.next();
        }
        while chars.peek().is_some_and(|&(_, c)| c.is_whitespace() || c == '=') {
            chars.next();
        }
        let mut value = String::new();
        if chars.peek().is_some_and(|&(_, c)| c == '\'') {
            chars.next();
            while let Some((_, c)) = chars.next() {
                match c {
                    '\\' => value.extend(chars.next().map(|(_, c)| c)),
                    '\'' => break,
                    c => value.push(c),
                }
            }
        } else {
            while let Some(&(_, c)) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                value.push(c);
                chars.next();
            }
        }
        let end = chars.peek().map_or(conn.len(), |&(i, _)| i);
        out.push((key, value, conn[start..end].to_owned()));
    }
    out
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = value.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `options` with `settings` applied. Certificate and key files are read and checked now.
pub fn configure(
    options: PgConnectOptions,
    settings: &Settings,
) -> Result<PgConnectOptions, TlsError> {
    if settings.mode == Mode::Disable {
        return Ok(options.ssl_mode(PgSslMode::Disable));
    }
    let options = options.ssl_mode(match settings.mode {
        Mode::Disable => PgSslMode::Disable,
        Mode::Prefer => PgSslMode::Prefer,
        Mode::Require => PgSslMode::Require,
        Mode::VerifyCa => PgSslMode::VerifyCa,
        Mode::VerifyFull => PgSslMode::VerifyFull,
    });
    let options = match (settings.mode, &settings.root_cert) {
        (Mode::Prefer | Mode::Require, _) => {
            tracing::warn!(
                sslmode = ?settings.mode,
                "PostgreSQL TLS without server verification; use sslmode=verify-full in production"
            );
            options
        }
        (_, Some(path)) => {
            if settings.mode == Mode::VerifyCa {
                tracing::warn!(
                    "sslmode=verify-ca also trusts the system roots, without a host name \
                     check; use sslmode=verify-full in production"
                );
            }
            options.ssl_root_cert_from_pem(certificates(path)?)
        }
        (_, None) => {
            system_roots()?;
            options
        }
    };
    Ok(match (&settings.client_cert, &settings.client_key) {
        (Some(cert), Some(key)) => {
            let key_pem = read(key)?;
            PrivateKeyDer::from_pem_slice(&key_pem)
                .map_err(|source| TlsError::Read { path: key.clone(), source })?;
            options.ssl_client_cert_from_pem(certificates(cert)?).ssl_client_key_from_pem(key_pem)
        }
        _ => options,
    })
}

fn read(path: &Path) -> Result<Vec<u8>, TlsError> {
    std::fs::read(path)
        .map_err(|e| TlsError::Read { path: path.to_owned(), source: pem::Error::Io(e) })
}

/// The PEM file at `path`, checked to hold at least one certificate.
fn certificates(path: &Path) -> Result<Vec<u8>, TlsError> {
    let pem = read(path)?;
    let count = CertificateDer::pem_slice_iter(&pem)
        .try_fold(0_usize, |n, cert| cert.map(|_| n + 1))
        .map_err(|source| TlsError::Read { path: path.to_owned(), source })?;
    (count > 0).then_some(pem).ok_or_else(|| TlsError::NoCertificates(path.to_owned()))
}

/// Fail at startup, not on the first handshake, when the OS trust store is empty.
fn system_roots() -> Result<(), TlsError> {
    let native = rustls_native_certs::load_native_certs();
    for error in &native.errors {
        tracing::warn!(%error, "skipping unreadable system certificate");
    }
    let mut store = RootCertStore::empty();
    let (_added, _ignored) = store.add_parsable_certificates(native.certs);
    (!store.is_empty()).ok_or(TlsError::NoSystemRoots)
}

#[cfg(test)]
mod tests;
