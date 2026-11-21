//! Address nodes out of an `.osm.pbf` extract.
//!
//! Only nodes for now: a node is kept when it has `addr:housenumber` or `addr:postcode`.
//! Ways and relations (building outlines carrying an address) are not read yet.

use std::path::Path;

use osmpbf::{BlobDecode, BlobReader, Element};

/// One address point, ready for `COPY`.
#[derive(Debug, Clone, PartialEq)]
pub struct Address {
    pub osm_id: i64,
    pub housenumber: Option<String>,
    pub street: Option<String>,
    /// Trimmed and upper-cased, so lookups compare with `=` on an index.
    pub postcode: Option<String>,
    pub city: Option<String>,
    pub lon: f64,
    pub lat: f64,
}

/// What a pass over an extract saw.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    /// `osmosis_replication_timestamp` from the file header (Unix seconds): the data's age.
    pub replication_timestamp: Option<i64>,
    pub nodes: u64,
    pub addresses: u64,
}

/// The address carried by a node's tags, if it has a house number or a postcode.
pub fn address<'a>(
    osm_id: i64,
    lon: f64,
    lat: f64,
    tags: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<Address> {
    let mut found =
        Address { osm_id, housenumber: None, street: None, postcode: None, city: None, lon, lat };
    for (key, value) in tags {
        let slot = match key {
            "addr:housenumber" => &mut found.housenumber,
            "addr:street" => &mut found.street,
            "addr:postcode" => &mut found.postcode,
            "addr:city" => &mut found.city,
            _ => continue,
        };
        let value = value.trim();
        if !value.is_empty() {
            *slot = Some(value.to_owned());
        }
    }
    found.postcode = found.postcode.map(|p| p.to_uppercase());
    (found.housenumber.is_some() || found.postcode.is_some()).then_some(found)
}

/// Stream the addresses in `path` to `sink`, `batch` at a time. `sink` returns `false` to
/// stop early (its consumer went away). Blocking: run it off the async runtime.
pub fn read(
    path: &Path,
    batch: usize,
    mut sink: impl FnMut(Vec<Address>) -> bool,
) -> Result<Summary, osmpbf::Error> {
    let mut summary = Summary::default();
    let mut pending = Vec::with_capacity(batch);
    for blob in BlobReader::from_path(path)? {
        match blob?.decode()? {
            BlobDecode::OsmHeader(header) => {
                summary.replication_timestamp = header.osmosis_replication_timestamp();
            }
            BlobDecode::OsmData(block) => {
                block.for_each_element(|element| {
                    let found = match element {
                        Element::Node(n) => {
                            summary.nodes += 1;
                            address(n.id(), n.lon(), n.lat(), n.tags())
                        }
                        Element::DenseNode(n) => {
                            summary.nodes += 1;
                            address(n.id(), n.lon(), n.lat(), n.tags())
                        }
                        Element::Way(_) | Element::Relation(_) => None,
                    };
                    if let Some(found) = found {
                        pending.push(found);
                    }
                });
                if pending.len() >= batch {
                    summary.addresses += pending.len() as u64;
                    if !sink(std::mem::replace(&mut pending, Vec::with_capacity(batch))) {
                        return Ok(summary);
                    }
                }
            }
            BlobDecode::Unknown(_) => {}
        }
    }
    if !pending.is_empty() {
        summary.addresses += pending.len() as u64;
        sink(pending);
    }
    Ok(summary)
}

#[cfg(test)]
mod tests;
