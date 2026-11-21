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

/// Schema, tables and indexes, created when missing. Street names are matched in
/// `streets`, one row per country and name: a trigram index there with `pg_trgm`, a
/// `lower(street)` one without. `addresses` only needs exact lookups on the names found.
pub fn schema(schema: &str, ext: &Extensions) -> String {
    let s = quote(schema);
    let street_index = ext.trgm.as_ref().map_or_else(
        || {
            format!(
                "CREATE INDEX IF NOT EXISTS streets_lower_idx ON {s}.streets \
                   (country, lower(street));"
            )
        },
        |trgm| {
            format!(
                "CREATE INDEX IF NOT EXISTS streets_trgm_idx ON {s}.streets \
                   USING gist (street {}.gist_trgm_ops);\n\
                 DROP INDEX IF EXISTS {s}.streets_lower_idx;",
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
CREATE INDEX IF NOT EXISTS addresses_country_city_idx ON {s}.addresses (country, lower(city));
CREATE INDEX IF NOT EXISTS addresses_country_street_idx ON {s}.addresses (country, street);
CREATE TABLE IF NOT EXISTS {s}.streets (
  country char(2) NOT NULL,
  street text NOT NULL,
  addresses integer NOT NULL,
  PRIMARY KEY (country, street)
);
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
-- Countries loaded before streets existed: fill them in once.
INSERT INTO {s}.streets (country, street, addresses)
SELECT a.country, a.street, count(*)
  FROM {s}.addresses a
 WHERE a.street IS NOT NULL
   AND a.country IN (SELECT o.country FROM {s}.sources o
                      WHERE NOT EXISTS (SELECT 1 FROM {s}.streets t WHERE t.country = o.country))
 GROUP BY 1, 2;
COMMENT ON TABLE {s}.addresses IS 'OpenStreetMap address nodes, one country per sync; written by planisphere geocoder sync';
COMMENT ON TABLE {s}.streets IS 'Distinct street names per country, matched before addresses are read';
COMMENT ON TABLE {s}.sources IS 'The extract each country was last loaded from';
-- Before 0.1.7 names were matched on addresses itself. Last: DROP INDEX locks out readers
-- until this transaction commits.
DROP INDEX IF EXISTS {s}.addresses_street_trgm_idx;
DROP INDEX IF EXISTS {s}.addresses_street_lower_idx;
"
    )
}

/// `address_search` and `address_reverse`, with their `"public": true` comments.
pub fn functions(schema: &str, ext: &Extensions) -> String {
    let s = quote(schema);
    let mut path = vec![s.clone(), quote(&ext.postgis)];
    let trgm = ext.trgm.as_deref().map(quote);
    let (name_ok, name_sim, street_names) = trgm.map_or_else(
        || {
            (
                "lower(d.street) = lower(v_street)".to_owned(),
                "1".to_owned(),
                format!(
                    "SELECT t.street, 1 AS sim FROM {s}.streets t \
                     WHERE t.country = v_country AND lower(t.street) = lower(v_street)"
                ),
            )
        },
        |t| {
            if !path.contains(&t) {
                path.push(t.clone());
            }
            (
                format!("d.street OPERATOR({t}.%) v_street"),
                format!("{t}.similarity(d.street, v_street)"),
                format!(
                    "SELECT t.street, {t}.similarity(t.street, v_street) AS sim FROM {s}.streets t \
                     WHERE t.country = v_country AND t.street OPERATOR({t}.%) v_street \
                     ORDER BY t.street OPERATOR({t}.<->) v_street, t.street LIMIT {WIDE_NAMES}"
                ),
            )
        },
    );
    path.push("pg_temp".to_owned());
    FUNCTIONS
        .replace("@scored@", SCORED)
        .replace("@search_path@", &path.join(", "))
        .replace("@name_ok@", &name_ok)
        .replace("@name_sim@", &name_sim)
        .replace("@street_names@", &street_names)
        .replace("@schema@", &s)
}

/// Street names the country-wide search reads addresses for. Only the most similar can
/// win there (bonuses for postcode and city were already earned in the narrower passes);
/// the rest break ties on the house number.
const WIDE_NAMES: usize = 10;

/// Best of the candidate rows `c` on the matched names `n`, scored like every pass.
/// `place` is always `double precision`: `best` is one record across passes and calls, and
/// PL/pgSQL keeps the type of its first value.
const SCORED: &str = "SELECT s.*, s.place + s.number AS score INTO cand
      FROM (SELECT c.*,
                   (n.sim
                    + CASE WHEN c.postcode = v_postcode THEN 0.5 ELSE 0 END
                    + CASE WHEN lower(c.city) = v_city THEN 0.25 ELSE 0 END)::double precision
                     AS place,
                   CASE WHEN regexp_replace(lower(c.housenumber), '\\s+', '', 'g') = v_number
                        THEN 1 ELSE 0 END AS number
              FROM c JOIN n ON n.street = c.street) s
     ORDER BY s.place DESC, s.number DESC, s.osm_id
     LIMIT 1;";

#[cfg(test)]
mod tests;
