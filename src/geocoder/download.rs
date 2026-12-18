//! Extract downloads, verified against the `.md5` Geofabrik publishes beside each file.

use rama::telemetry::tracing;
use std::path::{Path, PathBuf};
use std::time::Duration;

use md5::{Digest as _, Md5};
use stampeded::FreeSpace;

use super::space::{self, Shortage};
use crate::fetch::{self, FetchError};

/// Index and checksum files are small; anything near this is not one.
pub const SMALL_BODY: usize = 16 << 20;
const SMALL_TIMEOUT: Duration = Duration::from_secs(60);
/// A download fails when no bytes arrive for this long (not on total duration: extracts
/// run to gigabytes).
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("{0}: not an md5 checksum file")]
    BadChecksumFile(String),
    #[error("{url}: md5 {actual} does not match the published {expected}")]
    Mismatch { url: String, expected: String, actual: String },
    #[error(transparent)]
    NoRoom(#[from] Shortage),
    #[error("{path}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl DownloadError {
    /// Whether the source may serve the file later: any transient fetch error, and a 404
    /// on the extract or its `.md5`. Their URLs come from Geofabrik's own index, and
    /// `-latest` redirects to a dated file for hours before that file is published. A
    /// checksum that still mismatches after a completed download, a bad checksum file, no
    /// room and local I/O are not.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Fetch(error) => error.is_transient() || error.is_not_found(),
            Self::BadChecksumFile(_)
            | Self::Mismatch { .. }
            | Self::NoRoom(_)
            | Self::Io { .. } => false,
        }
    }
}

/// A verified local extract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    pub path: PathBuf,
    pub md5: String,
    /// `false` when the file on disk already matched and nothing was fetched.
    pub downloaded: bool,
}

/// `User-Agent` for every geocoder request.
pub fn user_agent() -> String {
    format!("planisphere/{}", env!("CARGO_PKG_VERSION"))
}

/// `GET url` for a small body (the index, a checksum).
pub async fn get_small(url: &str) -> Result<Vec<u8>, FetchError> {
    let agent = user_agent();
    fetch::get_limited(url, &[("user-agent", &agent)], SMALL_BODY, SMALL_TIMEOUT).await
}

/// The hex digest in an `md5sum`-style line (`<hex>  <file name>`), lower-cased.
pub fn parse_md5(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    let digest = text.split_whitespace().next()?;
    (digest.len() == 32 && digest.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| digest.to_ascii_lowercase())
}

/// Make `dest` hold the file at `url`, checked against `url.md5`. A file already on disk
/// with the published digest is kept; otherwise it is streamed to `dest.part` and renamed
/// into place once it verifies. A digest that changed mid-download (Geofabrik republished)
/// is re-checked once against a fresh `.md5`.
///
/// Before a download, the filesystem must hold the file (its `Content-Length`) and still
/// keep `reserve` free, or it fails with [`DownloadError::NoRoom`] having fetched nothing.
pub async fn fetch_verified(
    url: &str,
    dest: &Path,
    reserve: FreeSpace,
) -> Result<Local, DownloadError> {
    let checksum_url = format!("{url}.md5");
    let expected = published_md5(&checksum_url).await?;
    if let Some(actual) = file_md5(dest).await?
        && actual == expected
    {
        return Ok(Local { path: dest.to_owned(), md5: actual, downloaded: false });
    }
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let part = dest.with_extension("pbf.part");
    ensure_room(url, parent, &part, reserve).await?;
    tokio::fs::create_dir_all(parent).await.map_err(|source| io(parent, source))?;
    let agent = user_agent();
    let mut hasher = Md5::new();
    let result = fetch::download(url, &[("user-agent", &agent)], &part, IDLE_TIMEOUT, |chunk| {
        hasher.update(chunk);
    })
    .await;
    if let Err(error) = result {
        remove_quietly(&part).await;
        return Err(error.into());
    }
    let actual = hex(&hasher.finalize());
    if actual != expected && published_md5(&checksum_url).await? != actual {
        remove_quietly(&part).await;
        return Err(DownloadError::Mismatch { url: url.to_owned(), expected, actual });
    }
    tokio::fs::rename(&part, dest).await.map_err(|source| io(dest, source))?;
    Ok(Local { path: dest.to_owned(), md5: actual, downloaded: true })
}

/// Refuse a download that would leave less than `reserve` free in `dir`. A size the server
/// does not give counts as zero, and free space that cannot be read lets the download go
/// ahead (it then fails on a full disk and leaves no partial file); both are logged. A
/// `HEAD` that finds no file (404) or a source that is down ends it before any download:
/// the `GET` would fail the same way.
async fn ensure_room(
    url: &str,
    dir: &Path,
    part: &Path,
    reserve: FreeSpace,
) -> Result<(), DownloadError> {
    let agent = user_agent();
    let expected = match fetch::content_length(url, &[("user-agent", &agent)], SMALL_TIMEOUT).await
    {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            tracing::warn!(url, "no Content-Length for the extract: checking the reserve alone");
            0
        }
        Err(error) if error.is_transient() || error.is_not_found() => return Err(error.into()),
        Err(error) => {
            let error = crate::errors::chain(&error);
            tracing::warn!(
                url,
                error,
                "HEAD for the extract size failed: checking the reserve alone"
            );
            0
        }
    };
    let space = match space::probe(dir).await {
        Ok(space) => space,
        Err(error) => {
            tracing::warn!(dir = %dir.display(), error, "cannot read free space: downloading anyway");
            return Ok(());
        }
    };
    // `fetch::download` truncates a leftover partial file, so its space comes back.
    let reclaimable = tokio::fs::metadata(part).await.map_or(0, |m| m.len());
    space::check(dir, space, expected, reclaimable, reserve)?;
    tracing::debug!(dir = %dir.display(), expected, available = space.available, "room for the extract");
    Ok(())
}

async fn published_md5(url: &str) -> Result<String, DownloadError> {
    let body = get_small(url).await?;
    parse_md5(&body).ok_or_else(|| DownloadError::BadChecksumFile(url.to_owned()))
}

/// The md5 of `path`, or `None` when it does not exist. Reads in chunks off the runtime.
pub async fn file_md5(path: &Path) -> Result<Option<String>, DownloadError> {
    let owned = path.to_owned();
    let hashed = tokio::task::spawn_blocking(move || -> std::io::Result<Option<String>> {
        use std::io::Read as _;
        let mut file = match std::fs::File::open(&owned) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut hasher = Md5::new();
        let mut buf = vec![0_u8; 1 << 20];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                return Ok(Some(hex(&hasher.finalize())));
            }
            hasher.update(&buf[..n]);
        }
    })
    .await
    .map_err(|join| io(path, std::io::Error::other(join)))?;
    hashed.map_err(|source| io(path, source))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|b| [DIGITS[usize::from(b >> 4)], DIGITS[usize::from(b & 0x0f)]])
        .map(char::from)
        .collect()
}

fn io(path: &Path, source: std::io::Error) -> DownloadError {
    DownloadError::Io { path: path.to_owned(), source }
}

async fn remove_quietly(path: &Path) {
    if let Err(error) = tokio::fs::remove_file(path).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), %error, "could not remove partial download");
    }
}

#[cfg(test)]
mod tests;
