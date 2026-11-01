//! AWS Signature Version 4 query presigning, as used for RDS IAM authentication tokens.

use std::fmt::Write as _;
use std::time::SystemTime;

use ring::{digest, hmac};

use super::Credentials;
use super::time::amz_date;

/// SHA-256 of an empty payload, as RDS auth tokens sign.
pub const EMPTY_PAYLOAD: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
/// S3 presigned URLs sign this instead of a payload hash.
#[cfg(test)]
pub const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

pub struct Presign<'a> {
    pub method: &'a str,
    pub host: &'a str,
    pub path: &'a str,
    /// Unencoded `(name, value)` pairs; the `X-Amz-*` ones are added.
    pub query: Vec<(&'a str, String)>,
    pub region: &'a str,
    pub service: &'a str,
    pub expires_secs: u64,
    pub payload_hash: &'a str,
}

/// The signed query string (without `?`).
pub fn presign(request: Presign<'_>, credentials: &Credentials, now: SystemTime) -> String {
    let date_time = amz_date(now);
    let date = &date_time[..8];
    let scope = format!("{date}/{}/{}/aws4_request", request.region, request.service);
    let mut query: Vec<(String, String)> = request
        .query
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .chain([
            ("X-Amz-Algorithm".to_owned(), "AWS4-HMAC-SHA256".to_owned()),
            ("X-Amz-Credential".to_owned(), format!("{}/{scope}", credentials.access_key_id)),
            ("X-Amz-Date".to_owned(), date_time.clone()),
            ("X-Amz-Expires".to_owned(), request.expires_secs.to_string()),
            ("X-Amz-SignedHeaders".to_owned(), "host".to_owned()),
        ])
        .chain(
            credentials
                .session_token
                .iter()
                .map(|t| ("X-Amz-Security-Token".to_owned(), t.clone())),
        )
        .collect();
    query.sort_by_key(|a| (encode(&a.0), encode(&a.1)));
    let canonical_query = query
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let canonical_request = format!(
        "{}\n{}\n{canonical_query}\nhost:{}\n\nhost\n{}",
        request.method, request.path, request.host, request.payload_hash
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{date_time}\n{scope}\n{}",
        hex(digest::digest(&digest::SHA256, canonical_request.as_bytes()).as_ref())
    );
    let key = [date, request.region, request.service, "aws4_request"].iter().fold(
        format!("AWS4{}", credentials.secret_access_key).into_bytes(),
        |key, part| {
            hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &key), part.as_bytes()).as_ref().to_vec()
        },
    );
    let signature =
        hex(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &key), string_to_sign.as_bytes())
            .as_ref());
    format!("{canonical_query}&X-Amz-Signature={signature}")
}

/// RFC 3986 percent-encoding of everything but unreserved characters, as `SigV4` requires.
pub fn encode(value: &str) -> String {
    value.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            write!(out, "%{b:02X}").expect("writing to a String");
        }
        out
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
        write!(out, "{b:02x}").expect("writing to a String");
        out
    })
}

#[cfg(test)]
mod tests;
