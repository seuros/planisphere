//! SQL the sync runs: idempotent DDL and the lookup functions, for one schema.

/// Where the extensions the geocoder builds on live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extensions {
    pub postgis: String,
    /// `None` when `pg_trgm` is not installed: street matching is then exact
    /// (case-insensitive) instead of fuzzy.
    pub trgm: Option<String>,
}

const FUNCTIONS: &str = include_str!("functions.sql");

/// `"name"`, with embedded quotes doubled.
pub fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Schema, tables and indexes, created when missing. The street index follows the
/// installed extensions: a trigram index with `pg_trgm`, a `lower(street)` one without.
pub fn schema(schema: &str, ext: &Extensions) -> String {
    let s = quote(schema);
    let street_index = ext.trgm.as_ref().map_or_else(
        || {
            format!(
                "CREATE INDEX IF NOT EXISTS addresses_street_lower_idx ON {s}.addresses \
                   (country, lower(street));"
            )
        },
        |trgm| {
            format!(
                "CREATE INDEX IF NOT EXISTS addresses_street_trgm_idx ON {s}.addresses \
                   USING gin (street {}.gin_trgm_ops);\n\
                 DROP INDEX IF EXISTS {s}.addresses_street_lower_idx;",
                quote(trgm)
            )
        },
    );
    let geography = format!("{}.geography", quote(&ext.postgis));
    format!(
        "CREATE SCHEMA IF NOT EXISTS {s};
CREATE TABLE IF NOT EXISTS {s}.addresses (
  osm_id bigint NOT NULL,
  country char(2) NOT NULL,
  housenumber text,
  street text,
  postcode text,
  city text,
  geom {geography}(Point, 4326) NOT NULL,
  PRIMARY KEY (country, osm_id)
);
CREATE INDEX IF NOT EXISTS addresses_geom_idx ON {s}.addresses USING gist (geom);
CREATE INDEX IF NOT EXISTS addresses_country_postcode_idx ON {s}.addresses (country, postcode);
{street_index}
CREATE TABLE IF NOT EXISTS {s}.sources (
  country char(2) PRIMARY KEY,
  region text NOT NULL,
  url text NOT NULL,
  md5 text NOT NULL,
  source_date timestamptz,
  address_count bigint NOT NULL,
  loaded_at timestamptz NOT NULL DEFAULT now()
);
COMMENT ON TABLE {s}.addresses IS 'OpenStreetMap address nodes, one country per sync; written by planisphere geocoder sync';
COMMENT ON TABLE {s}.sources IS 'The extract each country was last loaded from';
"
    )
}

/// `address_search` and `address_reverse`, with their `"public": true` comments.
pub fn functions(schema: &str, ext: &Extensions) -> String {
    let s = quote(schema);
    let mut path = vec![s.clone(), quote(&ext.postgis)];
    let trgm = ext.trgm.as_deref().map(quote);
    let (street_match, street_score, street_equals) = trgm.map_or_else(
        || {
            (
                "lower(a.street) = lower(v_street)".to_owned(),
                "1".to_owned(),
                "lower(a.street) = lower(best.street)".to_owned(),
            )
        },
        |t| {
            if !path.contains(&t) {
                path.push(t.clone());
            }
            (
                format!("a.street OPERATOR({t}.%) v_street"),
                format!("{t}.similarity(a.street, v_street)"),
                "a.street = best.street".to_owned(),
            )
        },
    );
    path.push("pg_temp".to_owned());
    FUNCTIONS
        .replace("@search_path@", &path.join(", "))
        .replace("@street_match@", &street_match)
        .replace("@street_score@", &street_score)
        .replace("@street_equals@", &street_equals)
        .replace("@schema@", &s)
}

#[cfg(test)]
mod tests;
