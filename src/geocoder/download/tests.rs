//! Tests for [`download`](super), against a loopback server with one response per path.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

const PBF: &[u8] = include_bytes!("../testdata/addresses.osm.pbf");
/// No reserve: these tests are about fetching, not disk space.
const ROOM: FreeSpace = FreeSpace::Bytes(0);
/// A reserve no filesystem can keep once anything is written to it.
const NO_ROOM: FreeSpace = FreeSpace::Percent(100.0);

/// `(status, extra header lines, body)`.
type Reply = (u16, String, Vec<u8>);

/// One [`Reply`] per request path; every request is recorded.
#[derive(Clone, Default)]
struct Server {
    base: String,
    routes: Arc<Mutex<HashMap<String, Reply>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let server = Self {
            base: format!("http://{}", listener.local_addr().expect("addr")),
            ..Self::default()
        };
        let shared = server.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&request).to_lowercase();
                shared.requests.lock().unwrap().push(text.clone());
                let path = text.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let (status, headers, body) = shared
                    .routes
                    .lock()
                    .unwrap()
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| (404, String::new(), b"missing".to_vec()));
                let head = format!(
                    "HTTP/1.1 {status} X\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(head.as_bytes()).await.unwrap();
                if !text.starts_with("head ") {
                    socket.write_all(&body).await.unwrap();
                }
            }
        });
        server
    }

    fn route(&self, path: &str, status: u16, headers: &str, body: &[u8]) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_owned(), (status, headers.to_owned(), body.to_vec()));
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn hits(&self, path: &str) -> usize {
        self.count("get", path)
    }

    fn count(&self, method: &str, path: &str) -> usize {
        let line = format!("{method} {path} ");
        self.requests.lock().unwrap().iter().filter(|r| r.starts_with(&line)).count()
    }
}

fn md5_of(bytes: &[u8]) -> String {
    hex(&Md5::digest(bytes))
}

#[test]
fn parses_md5sum_lines() {
    let digest = "0123456789abcdef0123456789ABCDEF";
    assert_eq!(
        parse_md5(format!("{digest}  luxembourg-latest.osm.pbf\n").as_bytes()).as_deref(),
        Some("0123456789abcdef0123456789abcdef")
    );
    assert_eq!(parse_md5(digest.as_bytes()).as_deref(), Some(&*digest.to_ascii_lowercase()));
    for bad in [&b""[..], b"<html>moved</html>", b"0123456789abcdef  short", b"\xff\xfe"] {
        assert_eq!(parse_md5(bad), None, "{bad:?}");
    }
}

#[test]
fn user_agent_names_only_the_software() {
    assert_eq!(user_agent(), format!("planisphere/{}", env!("CARGO_PKG_VERSION")));
}

#[tokio::test]
async fn downloads_follows_redirects_verifies_and_then_skips() {
    let server = Server::start().await;
    let checksum = format!("{}  lu.osm.pbf\n", md5_of(PBF));
    server.route("/europe/lu.osm.pbf", 301, "location: /europe/lu/lu.osm.pbf\r\n", b"moved");
    server.route(
        "/europe/lu.osm.pbf.md5",
        302,
        &format!("location: {}\r\n", server.url("/europe/lu/lu.osm.pbf.md5")),
        b"",
    );
    server.route("/europe/lu/lu.osm.pbf", 200, "", PBF);
    server.route("/europe/lu/lu.osm.pbf.md5", 200, "", checksum.as_bytes());

    let dir = tempfile::TempDir::new().unwrap();
    let dest = dir.path().join("nested/luxembourg.osm.pbf");
    let local =
        fetch_verified(&server.url("/europe/lu.osm.pbf"), &dest, ROOM).await.expect("download");
    assert!(local.downloaded);
    assert_eq!(local.md5, md5_of(PBF));
    assert_eq!(std::fs::read(&dest).unwrap(), PBF);
    assert!(!dest.with_extension("pbf.part").exists());
    assert_eq!(server.hits("/europe/lu/lu.osm.pbf"), 1);

    let again =
        fetch_verified(&server.url("/europe/lu.osm.pbf"), &dest, ROOM).await.expect("cached");
    assert!(!again.downloaded, "matching file on disk is kept");
    assert_eq!(server.hits("/europe/lu/lu.osm.pbf"), 1, "no second download");

    let agent = format!("user-agent: planisphere/{}", env!("CARGO_PKG_VERSION"));
    let requests = server.requests.lock().unwrap().clone();
    assert!(requests.iter().all(|r| r.contains(&agent)), "{requests:?}");
    assert!(!requests.iter().any(|r| r.contains('@')), "no email address in any request");
}

#[tokio::test]
async fn a_changed_file_on_disk_is_replaced() {
    let server = Server::start().await;
    server.route("/x.osm.pbf", 200, "", PBF);
    server.route("/x.osm.pbf.md5", 200, "", md5_of(PBF).as_bytes());
    let dir = tempfile::TempDir::new().unwrap();
    let dest = dir.path().join("x.osm.pbf");
    std::fs::write(&dest, b"stale extract").unwrap();
    let local = fetch_verified(&server.url("/x.osm.pbf"), &dest, ROOM).await.expect("download");
    assert!(local.downloaded);
    assert_eq!(std::fs::read(&dest).unwrap(), PBF);
}

#[tokio::test]
async fn a_checksum_mismatch_keeps_nothing() {
    let server = Server::start().await;
    server.route("/x.osm.pbf", 200, "", PBF);
    server.route("/x.osm.pbf.md5", 200, "", md5_of(b"something else").as_bytes());
    let dir = tempfile::TempDir::new().unwrap();
    let dest = dir.path().join("x.osm.pbf");
    let error = fetch_verified(&server.url("/x.osm.pbf"), &dest, ROOM).await.unwrap_err();
    assert!(matches!(error, DownloadError::Mismatch { .. }), "{error}");
    assert!(!dest.exists() && !dest.with_extension("pbf.part").exists());
    assert_eq!(server.hits("/x.osm.pbf.md5"), 2, "re-checked once against a fresh checksum");
}

#[tokio::test]
async fn http_errors_and_bad_checksum_files_fail() {
    let server = Server::start().await;
    server.route("/gone.osm.pbf.md5", 200, "", md5_of(PBF).as_bytes());
    server.route("/html.osm.pbf.md5", 200, "", b"<html>not here</html>");
    let dir = tempfile::TempDir::new().unwrap();
    let dest = dir.path().join("x.osm.pbf");
    let error = fetch_verified(&server.url("/gone.osm.pbf"), &dest, ROOM).await.unwrap_err();
    assert!(matches!(error, DownloadError::Fetch(FetchError::Status { .. })), "{error}");
    assert!(!dest.with_extension("pbf.part").exists());
    let error = fetch_verified(&server.url("/html.osm.pbf"), &dest, ROOM).await.unwrap_err();
    assert!(matches!(error, DownloadError::BadChecksumFile(_)), "{error}");
    let error = fetch_verified(&server.url("/missing.osm.pbf"), &dest, ROOM).await.unwrap_err();
    assert!(matches!(error, DownloadError::Fetch(FetchError::Status { .. })), "{error}");
}

#[tokio::test]
async fn redirect_loops_stop() {
    let server = Server::start().await;
    server.route("/loop.md5", 302, "location: /loop.md5\r\n", b"");
    let error = get_small(&server.url("/loop.md5")).await.unwrap_err();
    assert!(matches!(error, FetchError::Redirects { .. }), "{error}");
}

#[tokio::test]
async fn plain_http_downloads_are_refused_off_loopback() {
    let dir = tempfile::TempDir::new().unwrap();
    let error = fetch_verified("http://download.example/x.osm.pbf", &dir.path().join("x"), ROOM)
        .await
        .unwrap_err();
    assert!(matches!(error, DownloadError::Fetch(FetchError::Scheme(_))), "{error}");
}

#[tokio::test]
async fn file_md5_of_a_missing_file_is_none() {
    let dir = tempfile::TempDir::new().unwrap();
    assert_eq!(file_md5(&dir.path().join("none")).await.unwrap(), None);
    let present = dir.path().join("some");
    std::fs::write(&present, PBF).unwrap();
    assert_eq!(file_md5(&present).await.unwrap(), Some(md5_of(PBF)));
}

#[tokio::test]
async fn a_download_that_would_eat_the_reserve_is_refused_before_it_starts() {
    let server = Server::start().await;
    server.route("/x.osm.pbf", 200, "", PBF);
    server.route("/x.osm.pbf.md5", 200, "", md5_of(PBF).as_bytes());
    let dir = tempfile::TempDir::new().unwrap();
    let dest = dir.path().join("nested/x.osm.pbf");
    let error = fetch_verified(&server.url("/x.osm.pbf"), &dest, NO_ROOM).await.unwrap_err();
    let DownloadError::NoRoom(shortage) = error else { panic!("not NoRoom: {error}") };
    assert_eq!(shortage.expected, PBF.len() as u64, "sized from the HEAD Content-Length");
    assert_eq!(shortage.reserve, NO_ROOM);
    assert!(shortage.to_string().contains("worker.vitals.min_free"), "{shortage}");
    assert_eq!(server.count("head", "/x.osm.pbf"), 1);
    assert_eq!(server.hits("/x.osm.pbf"), 0, "nothing downloaded");
    assert!(!dest.parent().unwrap().exists(), "nothing created");
}

#[tokio::test]
async fn an_extract_already_on_disk_needs_no_room() {
    let server = Server::start().await;
    server.route("/x.osm.pbf", 200, "", PBF);
    server.route("/x.osm.pbf.md5", 200, "", md5_of(PBF).as_bytes());
    let dir = tempfile::TempDir::new().unwrap();
    let dest = dir.path().join("x.osm.pbf");
    std::fs::write(&dest, PBF).unwrap();
    let local = fetch_verified(&server.url("/x.osm.pbf"), &dest, NO_ROOM).await.expect("kept");
    assert!(!local.downloaded);
    assert_eq!(server.count("head", "/x.osm.pbf"), 0, "no size check without a download");
}

#[tokio::test]
async fn a_missing_size_still_checks_the_reserve() {
    let server = Server::start().await;
    server.route("/x.osm.pbf", 405, "", b"");
    server.route("/x.osm.pbf.md5", 200, "", md5_of(PBF).as_bytes());
    let dir = tempfile::TempDir::new().unwrap();
    let dest = dir.path().join("x.osm.pbf");
    // HEAD is refused: the size is unknown, counted as zero, and the reserve still applies.
    let error = fetch_verified(&server.url("/x.osm.pbf"), &dest, NO_ROOM).await.unwrap_err();
    let DownloadError::NoRoom(shortage) = error else { panic!("not NoRoom: {error}") };
    assert_eq!(shortage.expected, 0);
}

#[tokio::test]
async fn latest_redirecting_to_an_unpublished_dated_file_downloads_nothing() {
    let server = Server::start().await;
    // As Geofabrik does for hours each morning: the checksum is there, `-latest` already
    // points at today's file, and today's file 404s until it is published.
    server.route("/fr-latest.osm.pbf", 307, "location: /fr-261121.osm.pbf\r\n", b"");
    server.route("/fr-latest.osm.pbf.md5", 200, "", md5_of(PBF).as_bytes());
    let dir = tempfile::TempDir::new().unwrap();
    let dest = dir.path().join("fr.osm.pbf");
    let error = fetch_verified(&server.url("/fr-latest.osm.pbf"), &dest, ROOM).await.unwrap_err();
    assert!(
        matches!(
            &error,
            DownloadError::Fetch(FetchError::Status { status, redirected: true, url })
                if status.as_u16() == 404 && url.ends_with("/fr-261121.osm.pbf")
        ),
        "{error:?}"
    );
    assert!(error.is_transient(), "{error}");
    assert_eq!(server.count("head", "/fr-latest.osm.pbf"), 1);
    assert_eq!(server.count("head", "/fr-261121.osm.pbf"), 1);
    assert_eq!(server.hits("/fr-latest.osm.pbf"), 0, "no download after a HEAD 404");
    assert_eq!(server.hits("/fr-261121.osm.pbf"), 0, "no download after a HEAD 404");
    assert!(!dest.exists() && !dest.with_extension("pbf.part").exists());
}

#[tokio::test]
async fn a_checksum_redirecting_to_an_unpublished_file_is_transient() {
    let server = Server::start().await;
    server.route("/fr-latest.osm.pbf.md5", 307, "location: /fr-261121.osm.pbf.md5\r\n", b"");
    let dir = tempfile::TempDir::new().unwrap();
    let error = fetch_verified(&server.url("/fr-latest.osm.pbf"), &dir.path().join("fr"), ROOM)
        .await
        .unwrap_err();
    assert!(error.is_transient(), "{error:?}");
}

#[tokio::test]
async fn a_source_that_is_down_is_transient_and_downloads_nothing() {
    let server = Server::start().await;
    server.route("/x.osm.pbf", 503, "", b"busy");
    server.route("/x.osm.pbf.md5", 200, "", md5_of(PBF).as_bytes());
    let dir = tempfile::TempDir::new().unwrap();
    let error =
        fetch_verified(&server.url("/x.osm.pbf"), &dir.path().join("x"), ROOM).await.unwrap_err();
    assert!(error.is_transient(), "{error:?}");
    assert_eq!(server.hits("/x.osm.pbf"), 0);
}

#[test]
fn transient_download_errors() {
    let status = |code: u16, redirected: bool| {
        DownloadError::Fetch(FetchError::Status {
            url: "https://download.example/x.osm.pbf".into(),
            status: rama::http::StatusCode::from_u16(code).unwrap(),
            redirected,
        })
    };
    // The URLs come from Geofabrik's index: a 404 is a file not published yet.
    assert!(status(404, false).is_transient() && status(404, true).is_transient());
    assert!(status(503, false).is_transient() && status(429, false).is_transient());
    assert!(!status(403, false).is_transient() && !status(410, true).is_transient());
    let timeout = FetchError::Timeout { url: "https://download.example/x".into(), secs: 120 };
    assert!(DownloadError::Fetch(timeout).is_transient(), "a stalled download");
    let mismatch =
        DownloadError::Mismatch { url: "u".into(), expected: "a".into(), actual: "b".into() };
    assert!(!mismatch.is_transient(), "a completed download that does not verify");
    assert!(!DownloadError::BadChecksumFile("u".into()).is_transient());
    let io = std::io::Error::from(std::io::ErrorKind::StorageFull);
    assert!(!DownloadError::Io { path: "/data/x".into(), source: io }.is_transient());
}
