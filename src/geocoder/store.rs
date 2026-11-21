//! Address storage: schema setup, `COPY` into a staging table, per-country replace.

use std::pin::pin;

use deadpool_postgres::{Client, Transaction};
use tokio::sync::mpsc;
use tokio_postgres::binary_copy::BinaryCopyInWriter;
use tokio_postgres::types::{ToSql, Type};

use super::extract::Address;
use super::sql::{self, Extensions};

const EXTENSIONS_SQL: &str = "\
SELECT (SELECT n.nspname::text FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace \
        WHERE e.extname = 'postgis'), \
       (SELECT n.nspname::text FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace \
        WHERE e.extname = 'pg_trgm'), \
       EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'pg_trgm')";

/// Installed extensions, and whether `pg_trgm` could be (for the log line).
pub async fn extensions(
    client: &Client,
) -> Result<(Option<Extensions>, bool), tokio_postgres::Error> {
    let row = client.query_one(EXTENSIONS_SQL, &[]).await?;
    let postgis: Option<String> = row.get(0);
    Ok((postgis.map(|postgis| Extensions { postgis, trgm: row.get(1) }), row.get(2)))
}

/// One session-level advisory lock per schema: concurrent syncs would race on the
/// replace. Released when the connection closes.
pub async fn try_lock(client: &Client, schema: &str) -> Result<bool, tokio_postgres::Error> {
    let key = format!("planisphere_geocoder:{schema}");
    let row = client.query_one("SELECT pg_try_advisory_lock(hashtext($1))", &[&key]).await?;
    Ok(row.get(0))
}

/// Create what is missing and (re)install the functions, in one transaction.
pub async fn prepare(
    client: &mut Client,
    schema: &str,
    ext: &Extensions,
) -> Result<(), tokio_postgres::Error> {
    let tx = client.transaction().await?;
    tx.batch_execute(&sql::schema(schema, ext)).await?;
    tx.batch_execute(&sql::functions(schema, ext)).await?;
    tx.commit().await
}

/// Delete every country not in `keep`; returns `(country, rows deleted)`.
pub async fn prune(
    client: &mut Client,
    schema: &str,
    keep: &[String],
) -> Result<Vec<(String, i64)>, tokio_postgres::Error> {
    let s = sql::quote(schema);
    let tx = client.transaction().await?;
    let rows = tx
        .query(
            &format!(
                "WITH gone AS (DELETE FROM {s}.addresses WHERE country <> ALL($1::text[]) \
                 RETURNING country) \
                 SELECT country::text, count(*) FROM gone GROUP BY 1 ORDER BY 1"
            ),
            &[&keep],
        )
        .await?;
    let sources = tx
        .query(
            &format!(
                "DELETE FROM {s}.sources WHERE country <> ALL($1::text[]) RETURNING country::text"
            ),
            &[&keep],
        )
        .await?;
    tx.commit().await?;
    let mut removed: Vec<(String, i64)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    for row in sources {
        let country: String = row.get(0);
        if !removed.iter().any(|(c, _)| *c == country) {
            removed.push((country, 0));
        }
    }
    Ok(removed)
}

/// A temporary staging table, dropped when `tx` ends.
pub async fn stage(tx: &Transaction<'_>) -> Result<(), tokio_postgres::Error> {
    tx.batch_execute(
        "CREATE TEMP TABLE geocoder_staging (osm_id bigint, housenumber text, street text, \
         postcode text, city text, lon double precision, lat double precision) ON COMMIT DROP",
    )
    .await
}

/// Binary `COPY` every batch from `batches` into the staging table; returns the row count.
/// Dropping `batches` early (on error) tells the reader to stop.
pub async fn copy(
    tx: &Transaction<'_>,
    mut batches: mpsc::Receiver<Vec<Address>>,
) -> Result<u64, tokio_postgres::Error> {
    let sink = tx.copy_in("COPY geocoder_staging FROM STDIN (FORMAT binary)").await?;
    let types =
        [Type::INT8, Type::TEXT, Type::TEXT, Type::TEXT, Type::TEXT, Type::FLOAT8, Type::FLOAT8];
    let mut writer = pin!(BinaryCopyInWriter::new(sink, &types));
    while let Some(batch) = batches.recv().await {
        for a in &batch {
            let row: [&(dyn ToSql + Sync); 7] =
                [&a.osm_id, &a.housenumber, &a.street, &a.postcode, &a.city, &a.lon, &a.lat];
            writer.as_mut().write(&row).await?;
        }
    }
    writer.finish().await
}

/// Where a country's rows came from.
pub struct Source<'a> {
    pub country: &'a str,
    pub region: &'a str,
    pub url: &'a str,
    pub md5: &'a str,
    /// Unix seconds.
    pub replication_timestamp: Option<i64>,
}

/// Swap the country's rows for the staged ones and record the source. Readers keep seeing
/// the old rows until `tx` commits. Returns the rows inserted and the source date (UTC).
pub async fn replace(
    tx: &Transaction<'_>,
    schema: &str,
    source: &Source<'_>,
) -> Result<(u64, Option<String>), tokio_postgres::Error> {
    let s = sql::quote(schema);
    tx.execute(&format!("DELETE FROM {s}.addresses WHERE country = $1::text"), &[&source.country])
        .await?;
    let rows = tx
        .execute(
            &format!(
                "INSERT INTO {s}.addresses (osm_id, country, housenumber, street, postcode, city, geom) \
                 SELECT osm_id, $1::text, housenumber, street, postcode, city, \
                        ST_SetSRID(ST_MakePoint(lon, lat), 4326)::geography \
                 FROM geocoder_staging"
            ),
            &[&source.country],
        )
        .await?;
    let count = i64::try_from(rows).unwrap_or(i64::MAX);
    let row = tx
        .query_one(
            &format!(
                "INSERT INTO {s}.sources (country, region, url, md5, source_date, address_count, loaded_at) \
                 VALUES ($1::text, $2, $3, $4, to_timestamp($5::bigint), $6, now()) \
                 ON CONFLICT (country) DO UPDATE SET region = EXCLUDED.region, url = EXCLUDED.url, \
                   md5 = EXCLUDED.md5, source_date = EXCLUDED.source_date, \
                   address_count = EXCLUDED.address_count, loaded_at = EXCLUDED.loaded_at \
                 RETURNING to_char(source_date AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')"
            ),
            &[
                &source.country,
                &source.region,
                &source.url,
                &source.md5,
                &source.replication_timestamp,
                &count,
            ],
        )
        .await?;
    Ok((rows, row.get(0)))
}

/// Refresh planner statistics after a load.
pub async fn analyze(client: &Client, schema: &str) -> Result<(), tokio_postgres::Error> {
    client.batch_execute(&format!("ANALYZE {}.addresses", sql::quote(schema))).await
}
