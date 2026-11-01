//! `GET /fonts/{fontstack}/{start}-{end}.pbf`: `MapLibre` glyph ranges generated from the
//! label font (`[wms] font`, else the bundled Noto Sans), whatever the fontstack is called.
//! Point a style's `glyphs` at `<base>/fonts/{fontstack}/{range}.pbf`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use rama::http::headers::{CacheControl, ContentType};
use rama::http::service::web::extract::{Path, State};
use rama::http::service::web::response::{Headers, IntoResponse};
use rama::http::{Response, StatusCode};
use serde::Deserialize;

use crate::render::glyphs::{self, SdfGlyph};
use crate::server::App;

/// Glyph ranges change only with the font, which is fixed for the process.
const MAX_AGE_SECS: u64 = 86_400;

/// Ranges already rendered, by start codepoint.
#[derive(Debug, Default)]
pub struct GlyphCache(Mutex<HashMap<u32, Arc<Vec<SdfGlyph>>>>);

impl GlyphCache {
    fn get_or_render(&self, app: &App, start: u32) -> Arc<Vec<SdfGlyph>> {
        if let Some(found) = self.0.lock().unwrap_or_else(PoisonError::into_inner).get(&start) {
            return Arc::clone(found);
        }
        let rendered = Arc::new(glyphs::range(app.font.arc(), start));
        let mut cache = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(cache.entry(start).or_insert(rendered))
    }
}

#[derive(Debug, Deserialize)]
pub struct GlyphPath {
    fontstack: String,
    range: String,
}

pub async fn glyphs(
    State(app): State<Arc<App>>,
    Path(GlyphPath { fontstack, range }): Path<GlyphPath>,
) -> Response {
    let start = match glyphs::parse_range(&range) {
        Ok(start) => start,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    let rendered = {
        let app = Arc::clone(&app);
        tokio::task::spawn_blocking(move || app.glyph_cache.get_or_render(&app, start)).await
    };
    let Ok(rendered) = rendered else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "glyph rendering failed").into_response();
    };
    let body = glyphs::encode(&fontstack, start, &rendered);
    let content_type = ContentType::new("application/x-protobuf".parse().expect("static mime"));
    let cache = CacheControl::new().with_public().with_max_age_seconds(MAX_AGE_SECS);
    (Headers((content_type, cache)), body).into_response()
}

#[cfg(test)]
mod tests;
