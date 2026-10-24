//! OGC WMS 1.3.0 and 1.1.1 at `/wms`: `GetCapabilities`, `GetMap`, `GetFeatureInfo` and
//! `GetLegendGraphic`.
//!
//! WMS rules, unlike OGC API: parameter names are case-insensitive, unknown parameters are
//! ignored, and errors are XML `ServiceExceptionReport`s with HTTP 200 (as `MapServer` does),
//! except 503 while the database circuit is open and 500 for internal failures.
//! Axis order: `EPSG:4326` is lat,lon in 1.3.0 and lon,lat in 1.1.1; `CRS:84` is always lon,lat.

mod capabilities;
mod feature_info;
mod legend;

use std::collections::BTreeMap;
use std::sync::Arc;

use rama::http::headers::util::Seconds;
use rama::http::headers::{ContentType, HeaderMapExt, Host, RetryAfter};
use rama::http::service::web::extract::{Query, State, TypedHeader};
use rama::http::service::web::response::{Headers, IntoResponse};
use rama::http::{HeaderMap, Response, StatusCode};

use crate::markup::escape;
use crate::render::{self, Crs, ImageFormat, MapRequest};
use crate::server::{App, AppError, base_url};
use crate::style::Color;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    V111,
    V130,
}

impl Version {
    /// Highest supported version not above the requested one (§6.2); 1.3.0 when absent.
    fn negotiate(requested: Option<&str>) -> Self {
        let parsed = requested.map(|v| {
            v.split('.')
                .map(|p| p.trim().parse::<u32>().unwrap_or(0))
                .chain(std::iter::repeat(0))
                .take(3)
                .collect::<Vec<_>>()
        });
        match parsed.as_deref() {
            Some([1, minor, _]) if *minor < 3 => Self::V111,
            Some([major, ..]) if *major < 1 => Self::V111,
            _ => Self::V130,
        }
    }

    const fn invalid_crs(self) -> &'static str {
        match self {
            Self::V111 => "InvalidSRS",
            Self::V130 => "InvalidCRS",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct WmsError {
    pub code: Option<&'static str>,
    pub message: String,
    status: StatusCode,
    retry_after_secs: Option<u64>,
}

impl WmsError {
    fn new(code: Option<&'static str>, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), status: StatusCode::OK, retry_after_secs: None }
    }

    fn plain(message: impl Into<String>) -> Self {
        Self::new(None, message)
    }

    fn from_app(error: &AppError) -> Self {
        let message = error.to_string();
        match error {
            AppError::Unavailable { retry_after_secs, .. } => Self {
                status: StatusCode::SERVICE_UNAVAILABLE,
                retry_after_secs: Some(*retry_after_secs),
                ..Self::plain(message)
            },
            AppError::Render(_) => Self::plain(message),
            AppError::Unauthorized(_) => {
                Self { status: StatusCode::UNAUTHORIZED, ..Self::plain(message) }
            }
            _ => Self { status: StatusCode::INTERNAL_SERVER_ERROR, ..Self::plain(message) },
        }
    }

    fn into_response(self, version: Version) -> Response {
        let code = self.code.map(|c| format!(r#" code="{c}""#)).unwrap_or_default();
        let message = escape(&self.message);
        let (mime, body) = match version {
            Version::V130 => (
                "text/xml",
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<ServiceExceptionReport version="1.3.0" xmlns="http://www.opengis.net/ogc" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:schemaLocation="http://www.opengis.net/ogc http://schemas.opengis.net/wms/1.3.0/exceptions_1_3_0.xsd">
  <ServiceException{code}>{message}</ServiceException>
</ServiceExceptionReport>
"#
                ),
            ),
            Version::V111 => (
                "application/vnd.ogc.se_xml",
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE ServiceExceptionReport SYSTEM "http://schemas.opengis.net/wms/1.1.1/exception_1_1_1.dtd">
<ServiceExceptionReport version="1.1.1">
  <ServiceException{code}>{message}</ServiceException>
</ServiceExceptionReport>
"#
                ),
            ),
        };
        let content_type = ContentType::new(mime.parse().expect("static mime"));
        let mut response = (self.status, Headers((content_type,)), body).into_response();
        if let Some(secs) = self.retry_after_secs {
            response.headers_mut().typed_insert(RetryAfter::delay(Seconds::new(secs)));
        }
        response
    }
}

/// Parameter names lower-cased; values untouched (they are case-sensitive in WMS).
type Params = BTreeMap<String, String>;

fn normalise(raw: BTreeMap<String, String>) -> Params {
    raw.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect()
}

pub async fn handle(
    State(app): State<Arc<App>>,
    Query(raw): Query<BTreeMap<String, String>>,
    host: Option<TypedHeader<Host>>,
    headers: HeaderMap,
) -> Response {
    let params = normalise(raw);
    let version = Version::negotiate(
        params.get("version").or_else(|| params.get("wmtver")).map(String::as_str),
    );
    let request = params.get("request").map(String::as_str).unwrap_or_default();
    let versioned = params.contains_key("version") || params.contains_key("wmtver");
    let result = if request.eq_ignore_ascii_case("GetCapabilities")
        || request.eq_ignore_ascii_case("capabilities")
    {
        get_capabilities(&app, &params, version, host.as_ref())
    } else if !versioned && !request.is_empty() {
        // Only GetCapabilities may omit VERSION (WMS 1.3.0 §6.9.2).
        Err(WmsError::plain("missing VERSION parameter"))
    } else if request.eq_ignore_ascii_case("GetMap") || request.eq_ignore_ascii_case("map") {
        get_map(&app, &params, version, &headers).await
    } else if request.eq_ignore_ascii_case("GetFeatureInfo")
        || request.eq_ignore_ascii_case("feature_info")
    {
        feature_info::get_feature_info(&app, &params, version, &headers).await
    } else if request.eq_ignore_ascii_case("GetLegendGraphic") {
        legend::get_legend_graphic(&app, &params)
    } else if request.is_empty() {
        Err(WmsError::plain("missing REQUEST parameter"))
    } else {
        let code = (version == Version::V130).then_some("OperationNotSupported");
        Err(WmsError::new(code, format!("request {request:?} is not supported")))
    };
    result.unwrap_or_else(|e| e.into_response(version))
}

fn get_capabilities(
    app: &App,
    params: &Params,
    version: Version,
    host: Option<&TypedHeader<Host>>,
) -> Result<Response, WmsError> {
    let service = params.get("service").map(String::as_str).unwrap_or_default();
    service.eq_ignore_ascii_case("WMS").ok_or_else(|| WmsError::plain("SERVICE must be WMS"))?;
    let xml = capabilities::document(app, version, &base_url(app, host));
    let mime = match version {
        Version::V130 => "text/xml",
        Version::V111 => "application/vnd.ogc.wms_xml",
    };
    let content_type = ContentType::new(mime.parse().expect("static mime"));
    Ok((Headers((content_type,)), xml).into_response())
}

async fn get_map(
    app: &App,
    params: &Params,
    version: Version,
    headers: &HeaderMap,
) -> Result<Response, WmsError> {
    let catalog = app.catalog.snapshot();
    let request = parse_get_map(params, version, &catalog.layers, app.wms.max_size)?;
    // Every requested layer must be readable; the token (if any) is the same for all of them.
    let mut claims = None;
    for id in &request.layers {
        claims = catalog
            .authorize(headers, catalog.layers[id].meta.public)
            .map_err(|e| WmsError::from_app(&e))?
            .or(claims);
    }
    let mime = request.format.content_type();
    let cache = crate::server::cache_control(app, claims.as_ref());
    let png = render::render(app, catalog.clone(), request, app.wms.max_tiles, claims.as_ref())
        .await
        .map_err(|e| WmsError::from_app(&e))?;
    let content_type = ContentType::new(mime.parse().expect("static mime"));
    Ok(crate::server::vary(claims.as_ref(), (Headers((content_type, cache)), png).into_response()))
}

fn required<'a>(params: &'a Params, name: &str) -> Result<&'a str, WmsError> {
    params
        .get(name)
        .map(String::as_str)
        .ok_or_else(|| WmsError::plain(format!("missing {} parameter", name.to_ascii_uppercase())))
}

pub fn parse_get_map(
    params: &Params,
    version: Version,
    known: &BTreeMap<String, crate::layers::Layer>,
    max_size: u32,
) -> Result<MapRequest, WmsError> {
    let layers: Vec<String> =
        required(params, "layers")?.split(',').map(|l| l.trim().to_owned()).collect();
    for layer in &layers {
        known.get(layer).is_some_and(|l| l.meta.crs.is_earth()).ok_or_else(|| {
            WmsError::new(Some("LayerNotDefined"), format!("layer {layer:?} is not defined"))
        })?;
    }

    let styles = match (params.get("styles"), version) {
        (Some(styles), _) => styles.as_str(),
        (None, Version::V111) => "",
        (None, Version::V130) => return Err(WmsError::plain("missing STYLES parameter")),
    };
    if !styles.is_empty() {
        let styles: Vec<&str> = styles.split(',').map(str::trim).collect();
        (styles.len() == layers.len())
            .ok_or_else(|| WmsError::plain("STYLES must list one style per layer"))?;
        if let Some(bad) =
            styles.iter().find(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
        {
            return Err(WmsError::new(
                Some("StyleNotDefined"),
                format!("style {bad:?} is not defined"),
            ));
        }
    }

    let crs_name = params.get("crs").or_else(|| params.get("srs")).ok_or_else(|| {
        WmsError::plain(match version {
            Version::V130 => "missing CRS parameter",
            Version::V111 => "missing SRS parameter",
        })
    })?;
    let (crs, swap) = match crs_name.trim().to_ascii_uppercase().as_str() {
        "EPSG:3857" | "EPSG:900913" => (Crs::WebMercator, false),
        "EPSG:4326" => (Crs::LonLat, version == Version::V130),
        "CRS:84" => (Crs::LonLat, false),
        _ => {
            return Err(WmsError::new(
                Some(version.invalid_crs()),
                format!("CRS {crs_name:?} is not supported"),
            ));
        }
    };

    let values: Vec<f64> = required(params, "bbox")?
        .split(',')
        .map(|v| v.trim().parse::<f64>().ok().filter(|v| v.is_finite()))
        .collect::<Option<_>>()
        .ok_or_else(|| WmsError::plain("BBOX must be four numbers"))?;
    let [first, second, third, fourth] = values[..] else {
        return Err(WmsError::plain("BBOX must be four numbers"));
    };
    let bbox = if swap { [second, first, fourth, third] } else { [first, second, third, fourth] };
    (bbox[0] < bbox[2] && bbox[1] < bbox[3])
        .ok_or_else(|| WmsError::plain("BBOX minimum must be less than maximum on both axes"))?;

    let size = |name: &str| {
        required(params, name)?
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|v| (1..=max_size).contains(v))
            .ok_or_else(|| {
                WmsError::plain(format!("{} must be 1..={}", name.to_ascii_uppercase(), max_size))
            })
    };
    let (width, height) = (size("width")?, size("height")?);

    let format = required(params, "format")?;
    let format = ImageFormat::parse(format).ok_or_else(|| {
        WmsError::new(Some("InvalidFormat"), format!("format {format:?} is not supported"))
    })?;

    let transparent = match params.get("transparent").map(|t| t.trim().to_ascii_uppercase()) {
        None => false,
        Some(t) if t == "TRUE" => true,
        Some(t) if t == "FALSE" => false,
        Some(t) => {
            return Err(WmsError::plain(format!("TRANSPARENT must be TRUE or FALSE, got {t:?}")));
        }
    };
    let background = params
        .get("bgcolor")
        .map(|c| {
            let hex = c
                .trim()
                .strip_prefix("0x")
                .or_else(|| c.trim().strip_prefix("0X"))
                .filter(|h| h.len() == 6);
            hex.and_then(|h| Color::parse(&format!("#{h}")))
                .ok_or_else(|| WmsError::plain(format!("BGCOLOR must be 0xRRGGBB, got {c:?}")))
        })
        .transpose()?;

    // JPEG has no alpha channel: draw the background instead.
    let transparent = transparent && format != ImageFormat::Jpeg;
    Ok(MapRequest { crs, bbox, width, height, layers, transparent, background, format })
}

#[cfg(test)]
mod tests;
