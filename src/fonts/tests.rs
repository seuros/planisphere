//! Tests for [`fonts`](super).

use rama::http::body::util::BodyExt as _;

use super::*;
use crate::server::test_support::app;

async fn get(fontstack: &str, range: &str) -> (StatusCode, Option<String>, Vec<u8>) {
    let app = Arc::new(app(Vec::new()));
    let response =
        glyphs(State(app), Path(GlyphPath { fontstack: fontstack.into(), range: range.into() }))
            .await;
    let status = response.status();
    let mime = response.headers().get("content-type").map(|v| v.to_str().unwrap_or("").to_owned());
    let body = response.into_body().collect().await.expect("body").to_bytes().to_vec();
    (status, mime, body)
}

#[tokio::test]
async fn serves_any_fontstack_from_the_label_font() {
    let (status, mime, body) = get("Open Sans Regular,Arial Unicode MS Regular", "0-255").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mime.as_deref(), Some("application/x-protobuf"));
    assert!(body.windows(5).any(|w| w == b"0-255"));
    assert!(body.windows(14).any(|w| w == b"Open Sans Regu"), "the requested name is echoed");
    assert!(body.len() > 20_000, "a range of SDF bitmaps: {} bytes", body.len());
}

#[tokio::test]
async fn rejects_malformed_ranges() {
    let (status, _, _) = get("Noto Sans", "5-260").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
