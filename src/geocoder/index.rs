//! Geofabrik's extract index: which `.osm.pbf` covers a country.
//!
//! Each feature's `iso3166-1:alpha2` is a string, comma-separated for extracts that span
//! several countries (`"SN,GM"`); an array is accepted too. Sub-regions carry only
//! `iso3166-2`, so a country code matches whole-country extracts.

use std::collections::BTreeMap;

use serde::Deserialize;

/// One downloadable extract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extract {
    /// Geofabrik region id (`luxembourg`, `us/puerto-rico`).
    pub id: String,
    pub name: String,
    pub pbf_url: String,
    /// Every country the extract covers.
    pub countries: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("parsing the Geofabrik index")]
    Parse(#[from] serde_json::Error),
    #[error("no Geofabrik extract for country {0}")]
    NotFound(String),
    #[error("no Geofabrik extract with id {id:?} (geocoder.extracts.{country})")]
    UnknownRegion { country: String, id: String },
    #[error(
        "country {country} matches several Geofabrik extracts ({}); choose one with \
         [geocoder.extracts] {country} = \"<id>\"",
        candidates.join(", ")
    )]
    Ambiguous { country: String, candidates: Vec<String> },
}

#[derive(Deserialize)]
struct Index {
    features: Vec<Feature>,
}

#[derive(Deserialize)]
struct Feature {
    properties: Properties,
}

#[derive(Deserialize)]
struct Properties {
    id: String,
    #[serde(default)]
    name: String,
    parent: Option<String>,
    #[serde(rename = "iso3166-1:alpha2")]
    alpha2: Option<Codes>,
    #[serde(default)]
    urls: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Codes {
    One(String),
    Many(Vec<String>),
}

impl Codes {
    fn list(&self) -> Vec<String> {
        let parts: Vec<&str> = match self {
            Self::One(joined) => joined.split(',').collect(),
            Self::Many(codes) => codes.iter().map(String::as_str).collect(),
        };
        parts.iter().map(|c| c.trim().to_ascii_uppercase()).filter(|c| !c.is_empty()).collect()
    }
}

impl Properties {
    fn extract(&self) -> Option<Extract> {
        Some(Extract {
            id: self.id.clone(),
            name: self.name.clone(),
            pbf_url: self.urls.get("pbf")?.clone(),
            countries: self.alpha2.as_ref().map(Codes::list).unwrap_or_default(),
        })
    }
}

/// The extract to load for `country`: `region` when the operator named one, else the
/// whole-country extract. Single-country extracts win over multi-country ones, and an
/// extract nested under another match loses to its parent.
pub fn resolve(index: &[u8], country: &str, region: Option<&str>) -> Result<Extract, IndexError> {
    let index: Index = serde_json::from_slice(index)?;
    let features = index.features.into_iter().map(|f| f.properties);
    if let Some(region) = region {
        return features.filter(|p| p.id == region).find_map(|p| p.extract()).ok_or_else(|| {
            IndexError::UnknownRegion { country: country.to_owned(), id: region.to_owned() }
        });
    }
    let matches: Vec<(Option<String>, Extract)> = features
        .filter_map(|p| p.extract().map(|e| (p.parent, e)))
        .filter(|(_, e)| e.countries.iter().any(|c| c == country))
        .collect();
    let fewest = matches.iter().map(|(_, e)| e.countries.len()).min();
    let narrowest: Vec<&(Option<String>, Extract)> =
        matches.iter().filter(|(_, e)| Some(e.countries.len()) == fewest).collect();
    let mut top: Vec<&Extract> = narrowest
        .iter()
        .filter(|(parent, _)| {
            parent.as_ref().is_none_or(|p| !narrowest.iter().any(|(_, e)| &e.id == p))
        })
        .map(|(_, e)| e)
        .collect();
    match top.len() {
        0 => Err(IndexError::NotFound(country.to_owned())),
        1 => Ok(top.remove(0).clone()),
        _ => Err(IndexError::Ambiguous {
            country: country.to_owned(),
            candidates: top.iter().map(|e| e.id.clone()).collect(),
        }),
    }
}

#[cfg(test)]
mod tests;
