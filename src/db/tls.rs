//! libpq-compatible TLS for `PostgreSQL`. Operators paste libpq connection strings, so
//! `sslmode`, `sslrootcert`, `sslcert` and `sslkey` mean what libpq says they mean:
//!
//! | `sslmode`     | encrypted | server verified                                   |
//! |---------------|-----------|---------------------------------------------------|
//! | `disable`     | no        | –                                                 |
//! | `prefer`      | if offered| no (falls back to plaintext)                      |
//! | `require`     | yes       | no, unless `sslrootcert` is set (then `verify-ca`)|
//! | `verify-ca`   | yes       | certificate chain against `sslrootcert`           |
//! | `verify-full` | yes       | chain and host name (use this with Amazon RDS)    |
//!
//! tokio-postgres only knows disable/prefer/require; the verify modes are enforced here,
//! in the rustls certificate verifier. Without `sslrootcert`, verification uses the
//! operating system's trust store (RDS needs its CA bundle passed explicitly).

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use tokio_postgres::config::SslMode;
use tokio_postgres_rustls::MakeRustlsConnect;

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
    Url(#[source] tokio_postgres::Error),
    #[error("reading {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: rustls::pki_types::pem::Error,
    },
    #[error("{0} contains no certificates")]
    NoCertificates(PathBuf),
    #[error("loading the system trust store found no certificates")]
    NoSystemRoots,
    #[error("building TLS configuration")]
    Rustls(#[from] rustls::Error),
    #[error("building the certificate verifier")]
    Verifier(#[from] rustls::client::VerifierBuilderError),
}

/// Keys tokio-postgres would reject or misread; planisphere handles them itself.
const TLS_KEYS: [&str; 4] = ["sslmode", "sslrootcert", "sslcert", "sslkey"];

/// Split a libpq connection string into a tokio-postgres config and TLS settings.
pub fn parse(conn: &str) -> Result<(tokio_postgres::Config, Settings), TlsError> {
    let (rest, pairs) = extract(conn);
    let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let root_cert = get("sslrootcert").map(PathBuf::from);
    let mut mode = get("sslmode").map(|m| Mode::parse(&m)).transpose()?.unwrap_or(Mode::Prefer);
    // libpq: with a root certificate, `require` behaves like `verify-ca`.
    if mode == Mode::Require && root_cert.is_some() {
        mode = Mode::VerifyCa;
    }
    let mut config = tokio_postgres::Config::from_str(&rest).map_err(TlsError::Url)?;
    config.ssl_mode(match mode {
        Mode::Disable => SslMode::Disable,
        Mode::Prefer => SslMode::Prefer,
        Mode::Require | Mode::VerifyCa | Mode::VerifyFull => SslMode::Require,
    });
    let settings = Settings {
        mode,
        root_cert,
        client_cert: get("sslcert").map(PathBuf::from),
        client_key: get("sslkey").map(PathBuf::from),
    };
    Ok((config, settings))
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

/// The rustls connector for `settings`, or `None` for `sslmode=disable`.
pub fn connector(settings: &Settings) -> Result<Option<MakeRustlsConnect>, TlsError> {
    if settings.mode == Mode::Disable {
        return Ok(None);
    }
    let provider = Arc::new(ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?;
    let verifier: Arc<dyn ServerCertVerifier> = match settings.mode {
        Mode::Prefer | Mode::Require => {
            tracing::warn!(
                sslmode = ?settings.mode,
                "PostgreSQL TLS without server verification; use sslmode=verify-full in production"
            );
            Arc::new(AcceptAny(provider))
        }
        Mode::VerifyCa | Mode::VerifyFull => {
            let roots = Arc::new(roots(settings.root_cert.as_deref())?);
            let webpki = WebPkiServerVerifier::builder_with_provider(roots, provider).build()?;
            if settings.mode == Mode::VerifyCa { Arc::new(IgnoreHostname(webpki)) } else { webpki }
        }
        Mode::Disable => unreachable!("handled above"),
    };
    let builder = builder.dangerous().with_custom_certificate_verifier(verifier);
    let config = match (&settings.client_cert, &settings.client_key) {
        (Some(cert), Some(key)) => {
            let chain = certificates(cert)?;
            let key = PrivateKeyDer::from_pem_file(key)
                .map_err(|source| TlsError::Read { path: key.clone(), source })?;
            builder.with_client_auth_cert(chain, key)?
        }
        _ => builder.with_no_client_auth(),
    };
    Ok(Some(MakeRustlsConnect::new(config)))
}

fn certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, TlsError> {
    let certs = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|source| TlsError::Read { path: path.to_owned(), source })?;
    (!certs.is_empty()).then_some(certs).ok_or_else(|| TlsError::NoCertificates(path.to_owned()))
}

fn roots(root_cert: Option<&Path>) -> Result<RootCertStore, TlsError> {
    let mut store = RootCertStore::empty();
    if let Some(path) = root_cert {
        for cert in certificates(path)? {
            store.add(cert)?;
        }
        return Ok(store);
    }
    let native = rustls_native_certs::load_native_certs();
    for error in &native.errors {
        tracing::warn!(%error, "skipping unreadable system certificate");
    }
    let (_added, _ignored) = store.add_parsable_certificates(native.certs);
    (!store.is_empty()).ok_or(TlsError::NoSystemRoots)?;
    Ok(store)
}

/// `require` / `prefer`: encrypt, but accept any server certificate (libpq semantics).
#[derive(Debug)]
struct AcceptAny(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// `verify-ca`: full chain verification, host name not checked.
#[derive(Debug)]
struct IgnoreHostname(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for IgnoreHostname {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.0.verify_server_cert(end_entity, intermediates, server_name, ocsp, now) {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests;
