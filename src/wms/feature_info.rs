//! `GetFeatureInfo`: the map request part of `GetMap`, plus `QUERY_LAYERS`, `I`/`J`
//! (`X`/`Y` in 1.1.1), `INFO_FORMAT` and `FEATURE_COUNT`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use rama::http::headers::ContentType;
use rama::http::service::web::response::{Headers, IntoResponse};
use rama::http::{HeaderMap, Response};
use serde_json::{Value as Json, json};

use super::{Params, Version, WmsError, parse_get_map, required};
use crate::layers::Layer;
use crate::markup::escape;
use crate::render::query::{self, Hit, QueryRequest};
use crate::server::App;

/// Upper bound on `FEATURE_COUNT`, so one click cannot dump a whole tile.
const MAX_FEATURE_COUNT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoFormat {
    Plain,
    Html,
    Json,
    GeoJson,
    Xml,
}

impl InfoFormat {
    pub const ALL: [Self; 5] = [Self::Plain, Self::Html, Self::Json, Self::GeoJson, Self::Xml];

    pub const fn mime(self) -> &'static str {
        match self {
            Self::Plain => "text/plain",
            Self::Html => "text/html",
            Self::Json => "application/json",
            Self::GeoJson => "application/geo+json",
            Self::Xml => "text/xml",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|f| f.mime() == value)
    }
}

pub fn parse(
    params: &Params,
    version: Version,
    known: &BTreeMap<String, Layer>,
    max_size: u32,
) -> Result<(QueryRequest, InfoFormat), WmsError> {
    // FORMAT belongs to the map request part, but clients often drop it here.
    let mut map_params = params.clone();
    map_params.entry("format".to_owned()).or_insert_with(|| "image/png".to_owned());
    let map = parse_get_map(&map_params, version, known, max_size)?;

    let layers: Vec<String> =
        required(params, "query_layers")?.split(',').map(|l| l.trim().to_owned()).collect();
    for layer in &layers {
        known.contains_key(layer).ok_or_else(|| {
            WmsError::new(Some("LayerNotDefined"), format!("query layer {layer:?} is not defined"))
        })?;
        map.layers.contains(layer).ok_or_else(|| {
            WmsError::new(
                Some("LayerNotQueryable"),
                format!("query layer {layer:?} is not in LAYERS"),
            )
        })?;
    }

    let format = required(params, "info_format")?;
    let format = InfoFormat::parse(format).ok_or_else(|| {
        WmsError::new(Some("InvalidFormat"), format!("INFO_FORMAT {format:?} is not supported"))
    })?;

    let feature_count = match params.get("feature_count") {
        None => 1,
        Some(n) => n
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| WmsError::plain("FEATURE_COUNT must be a positive integer"))?
            .min(MAX_FEATURE_COUNT),
    };

    let (column, row) = match version {
        Version::V130 => ("i", "j"),
        Version::V111 => ("x", "y"),
    };
    let point = |name: &str, size: u32| {
        required(params, name)?.trim().parse::<u32>().ok().filter(|v| *v < size).ok_or_else(|| {
            let message = format!("{} must be 0..{size}", name.to_ascii_uppercase());
            match version {
                Version::V130 => WmsError::new(Some("InvalidPoint"), message),
                Version::V111 => WmsError::plain(message),
            }
        })
    };
    let (i, j) = (point(column, map.width)?, point(row, map.height)?);
    Ok((QueryRequest { map, layers, i, j, feature_count }, format))
}

pub async fn get_feature_info(
    app: &App,
    params: &Params,
    version: Version,
    headers: &HeaderMap,
) -> Result<Response, WmsError> {
    let catalog = app.catalog.snapshot();
    let (request, format) = parse(params, version, &catalog.layers, app.wms.max_size)?;
    let mut claims = None;
    for id in &request.map.layers {
        claims = catalog
            .authorize(headers, catalog.layers[id].meta.public)
            .map_err(|e| WmsError::from_app(&e))?
            .or(claims);
    }
    let cache = crate::server::cache_control(app, claims.as_ref());
    let hits = query::query(app, catalog.clone(), &request, claims.as_ref())
        .await
        .map_err(|e| WmsError::from_app(&e))?;
    let body = render(format, &request.layers, &hits);
    let content_type =
        ContentType::new(format!("{}; charset=utf-8", format.mime()).parse().expect("static mime"));
    Ok(crate::server::vary(claims.as_ref(), (Headers((content_type, cache)), body).into_response()))
}

pub fn render(format: InfoFormat, layers: &[String], hits: &[Hit]) -> String {
    fn of<'a>(hits: &'a [Hit], layer: &'a str) -> impl Iterator<Item = &'a Hit> {
        hits.iter().filter(move |h| h.layer == layer)
    }
    match format {
        InfoFormat::Json | InfoFormat::GeoJson => json!({
            "type": "FeatureCollection",
            "features": hits.iter().map(|h| json!({
                "type": "Feature",
                "id": h.id,
                "layer": h.layer,
                "source_layer": h.source_layer,
                "properties": h.properties,
                "geometry": h.geometry,
            })).collect::<Vec<_>>(),
        })
        .to_string(),
        InfoFormat::Plain => {
            let mut out = String::new();
            for layer in layers {
                writeln!(out, "Layer '{layer}'").expect("writing to a String");
                for (n, hit) in of(hits, layer).enumerate() {
                    writeln!(
                        out,
                        "  Feature {}:",
                        hit.id.map_or_else(|| n.to_string(), |id| id.to_string())
                    )
                    .expect("writing to a String");
                    for (key, value) in &hit.properties {
                        writeln!(out, "    {key} = {}", plain(value)).expect("writing to a String");
                    }
                }
            }
            out
        }
        InfoFormat::Html => {
            let mut out = String::from(
                "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>Feature info</title></head><body>\n",
            );
            for layer in layers {
                let hits: Vec<_> = of(hits, layer).collect();
                writeln!(out, "<h2>{}</h2>", escape(layer)).expect("writing to a String");
                if hits.is_empty() {
                    out.push_str("<p>No features.</p>\n");
                }
                for hit in hits {
                    out.push_str("<table>");
                    for (key, value) in &hit.properties {
                        write!(
                            out,
                            "<tr><th>{}</th><td>{}</td></tr>",
                            escape(key),
                            escape(&plain(value))
                        )
                        .expect("writing to a String");
                    }
                    out.push_str("</table>\n");
                }
            }
            out.push_str("</body></html>\n");
            out
        }
        InfoFormat::Xml => {
            let mut out =
                String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<FeatureInfoResponse>\n");
            for layer in layers {
                writeln!(out, "  <Layer name=\"{}\">", escape(layer)).expect("writing to a String");
                for hit in of(hits, layer) {
                    let id = hit.id.map(|id| format!(" id=\"{id}\"")).unwrap_or_default();
                    writeln!(out, "    <Feature{id}>").expect("writing to a String");
                    for (key, value) in &hit.properties {
                        writeln!(
                            out,
                            "      <Attribute name=\"{}\" value=\"{}\"/>",
                            escape(key),
                            escape(&plain(value))
                        )
                        .expect("writing to a String");
                    }
                    out.push_str("    </Feature>\n");
                }
                out.push_str("  </Layer>\n");
            }
            out.push_str("</FeatureInfoResponse>\n");
            out
        }
    }
}

fn plain(value: &Json) -> String {
    match value {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests;
