//! `GetLegendGraphic` (the SLD extension both QGIS and web clients use): `LAYER`, `FORMAT`,
//! optional `STYLE`, `WIDTH`/`HEIGHT` (swatch size), `SCALE`, `TRANSPARENT`, `BGCOLOR`.
//! Advertised per layer through `LegendURL`, which both capabilities schemas allow.

use std::fmt::Write as _;

use rama::http::Response;
use rama::http::headers::ContentType;
use rama::http::service::web::response::{Headers, IntoResponse};

use super::{Params, Version, WmsError, required};
use crate::layers::Layer;
use crate::markup::escape;
use crate::render::legend;
use crate::render::{HALF_WORLD, ImageFormat};
use crate::server::App;
use crate::style::Color;

/// Swatch size when `WIDTH`/`HEIGHT` are absent (`GeoServer`'s default too).
const SWATCH_PX: u32 = 20;
const MAX_SWATCH_PX: u32 = 64;
/// OGC standardized rendering pixel, as in the capabilities scale denominators.
const PIXEL_METRES: f64 = 0.000_28;
/// Legend zoom when `SCALE` is absent: a city-level view, clamped to the layer's range.
const DEFAULT_ZOOM: f64 = 10.0;

pub struct LegendRequest {
    pub layer: String,
    pub format: ImageFormat,
    pub zoom: f64,
    pub swatch: (u32, u32),
    pub background: Option<Color>,
}

/// `MapLibre` zoom shown at a WMS scale denominator.
pub fn scale_to_zoom(scale: f64) -> f64 {
    (2.0 * HALF_WORLD / (512.0 * scale * PIXEL_METRES)).log2()
}

fn default_zoom(layer: &Layer) -> f64 {
    DEFAULT_ZOOM.clamp(f64::from(layer.meta.minzoom), f64::from(layer.meta.maxzoom))
}

pub fn parse(
    params: &Params,
    known: &std::collections::BTreeMap<String, Layer>,
) -> Result<LegendRequest, WmsError> {
    let id = required(params, "layer")?.trim();
    let layer = known.get(id).filter(|l| l.meta.crs.is_earth()).ok_or_else(|| {
        WmsError::new(Some("LayerNotDefined"), format!("layer {id:?} is not defined"))
    })?;
    if let Some(style) = params.get("style").map(|s| s.trim())
        && !style.is_empty()
        && !style.eq_ignore_ascii_case("default")
    {
        return Err(WmsError::new(
            Some("StyleNotDefined"),
            format!("style {style:?} is not defined"),
        ));
    }
    let format = required(params, "format")?;
    let format = ImageFormat::parse(format).ok_or_else(|| {
        WmsError::new(Some("InvalidFormat"), format!("format {format:?} is not supported"))
    })?;
    let size = |name: &str| {
        let invalid = || {
            WmsError::plain(format!("{} must be 1..={MAX_SWATCH_PX}", name.to_ascii_uppercase()))
        };
        params.get(name).map_or(Ok(SWATCH_PX), |v| {
            v.trim()
                .parse::<u32>()
                .ok()
                .filter(|v| (1..=MAX_SWATCH_PX).contains(v))
                .ok_or_else(invalid)
        })
    };
    let zoom = match params.get("scale") {
        None => default_zoom(layer),
        Some(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(scale_to_zoom)
            .ok_or_else(|| WmsError::plain("SCALE must be a positive number"))?,
    };
    let transparent =
        params.get("transparent").is_some_and(|t| t.trim().eq_ignore_ascii_case("true"))
            && format != ImageFormat::Jpeg;
    let background = match params.get("bgcolor") {
        Some(c) => Some(
            c.trim()
                .strip_prefix("0x")
                .or_else(|| c.trim().strip_prefix("0X"))
                .filter(|h| h.len() == 6)
                .and_then(|h| Color::parse(&format!("#{h}")))
                .ok_or_else(|| WmsError::plain(format!("BGCOLOR must be 0xRRGGBB, got {c:?}")))?,
        ),
        None => Some(Color::WHITE),
    }
    .filter(|_| !transparent);
    Ok(LegendRequest {
        layer: layer.id.clone(),
        format,
        zoom,
        swatch: (size("width")?, size("height")?),
        background,
    })
}

/// The legend image, or `None` when nothing in the style draws the layer at that zoom.
pub fn image(app: &App, request: &LegendRequest) -> Result<Option<Vec<u8>>, WmsError> {
    let catalog = app.catalog.snapshot();
    let entries = legend::entries(&catalog.style, &request.layer, request.zoom);
    if entries.is_empty() {
        return Ok(None);
    }
    #[expect(clippy::cast_precision_loss, reason = "swatch sizes are small")]
    let swatch = (request.swatch.0 as f32, request.swatch.1 as f32);
    let pixmap = legend::draw(&entries, &app.font, swatch, request.background)
        .ok_or_else(|| WmsError::plain("legend is too large to draw"))?;
    crate::render::encode::encode(&pixmap, request.format)
        .map(Some)
        .map_err(|e| WmsError::plain(e.to_string()))
}

pub fn get_legend_graphic(app: &App, params: &Params) -> Result<Response, WmsError> {
    let catalog = app.catalog.snapshot();
    let request = parse(params, &catalog.layers)?;
    let content_type =
        ContentType::new(request.format.content_type().parse().expect("static mime"));
    match image(app, &request)? {
        Some(bytes) => Ok((Headers((content_type,)), bytes).into_response()),
        None => {
            Err(WmsError::plain(format!("no style layer draws {:?} at this scale", request.layer)))
        }
    }
}

/// `<LegendURL>` for a layer's default style, empty when the style draws nothing for it.
pub fn legend_url(app: &App, layer: &Layer, base: &str, version: Version) -> String {
    let request = LegendRequest {
        layer: layer.id.clone(),
        format: ImageFormat::Png,
        zoom: default_zoom(layer),
        swatch: (SWATCH_PX, SWATCH_PX),
        background: Some(Color::WHITE),
    };
    let catalog = app.catalog.snapshot();
    let entries = legend::entries(&catalog.style, &layer.id, request.zoom);
    #[expect(clippy::cast_precision_loss, reason = "swatch sizes are small")]
    let swatch = (SWATCH_PX as f32, SWATCH_PX as f32);
    let Some(pixmap) =
        (!entries.is_empty()).then(|| legend::draw(&entries, &app.font, swatch, None)).flatten()
    else {
        return String::new();
    };
    let version = match version {
        Version::V130 => "1.3.0",
        Version::V111 => "1.1.1",
    };
    let href = escape(&format!(
        "{base}/wms?SERVICE=WMS&REQUEST=GetLegendGraphic&VERSION={version}&FORMAT=image/png&LAYER={}",
        query_escape(&layer.id)
    ));
    let mut out = String::new();
    write!(
        out,
        r#"<LegendURL width="{}" height="{}"><Format>image/png</Format><OnlineResource xmlns:xlink="http://www.w3.org/1999/xlink" xlink:type="simple" xlink:href="{href}"/></LegendURL>"#,
        pixmap.width(),
        pixmap.height()
    )
    .expect("writing to a String");
    out
}

/// Percent-encode everything but RFC 3986 unreserved characters.
fn query_escape(value: &str) -> String {
    value.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            write!(out, "%{b:02X}").expect("writing to a String");
        }
        out
    })
}

#[cfg(test)]
mod tests;
