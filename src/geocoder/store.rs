//! Address storage: schema setup, `COPY` into a staging table, per-country replace.

use rama::telemetry::tracing;
use sqlx::{PgConnection, Row};
use tokio::sync::mpsc;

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
    client: &mut PgConnection,
) -> Result<(Option<Extensions>, bool), sqlx::Error> {
    let row = sqlx::query(EXTENSIONS_SQL).fetch_one(client).await?;
    let postgis: Option<String> = row.try_get(0)?;
    let trgm = row.try_get(1)?;
    Ok((postgis.map(|postgis| Extensions { postgis, trgm }), row.try_get(2)?))
}

/// One session-level advisory lock per schema: concurrent syncs would race on the
/// replace. Released when the connection closes.
pub async fn try_lock(client: &mut PgConnection, schema: &str) -> Result<bool, sqlx::Error> {
    let key = format!("planisphere_geocoder:{schema}");
    let row = sqlx::query("SELECT pg_try_advisory_lock(hashtext($1))")
        .bind(key)
        .fetch_one(client)
        .await?;
    row.try_get(0)
}

/// Create what is missing and (re)install the functions, in one transaction.
pub async fn prepare(
    client: &mut PgConnection,
    schema: &str,
    ext: &Extensions,
) -> Result<(), sqlx::Error> {
    let mut tx = sqlx::Connection::begin(client).await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql::schema(schema, ext))).execute(&mut *tx).await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql::functions(schema, ext))).execute(&mut *tx).await?;
    tx.commit().await
}

/// Delete every country not in `keep`; returns `(country, rows deleted)`.
pub async fn prune(
    client: &mut PgConnection,
    schema: &str,
    keep: &[String],
) -> Result<Vec<(String, i64)>, sqlx::Error> {
    let s = sql::quote(schema);
    let mut tx = sqlx::Connection::begin(client).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "WITH gone AS (DELETE FROM {s}.addresses WHERE country <> ALL($1::text[]) \
         RETURNING country) \
         SELECT country::text, count(*) FROM gone GROUP BY 1 ORDER BY 1"
    )))
    .bind(keep)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {s}.streets WHERE country <> ALL($1::text[])"
    )))
    .bind(keep)
    .execute(&mut *tx)
    .await?;
    let sources = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {s}.sources WHERE country <> ALL($1::text[]) RETURNING country::text"
    )))
    .bind(keep)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut removed = rows
        .iter()
        .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
        .collect::<Result<Vec<(String, i64)>, sqlx::Error>>()?;
    for row in sources {
        let country: String = row.try_get(0)?;
        if !removed.iter().any(|(c, _)| *c == country) {
            removed.push((country, 0));
        }
    }
    Ok(removed)
}

/// A temporary staging table, dropped when `tx` ends.
pub async fn stage(tx: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        "CREATE TEMP TABLE geocoder_staging (osm_id bigint, housenumber text, street text, \
         postcode text, city text, lon double precision, lat double precision) ON COMMIT DROP",
    )
    .execute(tx)
    .await
    .map(drop)
}

/// Binary `COPY` every batch from `batches` into the staging table; returns the row count.
/// One batch is encoded and sent at a time, so memory stays flat. Dropping `batches` early
/// (on error) tells the reader to stop.
pub async fn copy(
    tx: &mut PgConnection,
    mut batches: mpsc::Receiver<Vec<Address>>,
) -> Result<u64, sqlx::Error> {
    let mut sink = tx.copy_in_raw("COPY geocoder_staging FROM STDIN (FORMAT binary)").await?;
    let mut buf = Vec::with_capacity(1 << 20);
    binary::header(&mut buf);
    while let Some(batch) = batches.recv().await {
        for address in &batch {
            binary::row(&mut buf, address);
        }
        if let Err(error) = sink.send(buf.as_slice()).await {
            return Err(abort(sink, error).await);
        }
        buf.clear();
    }
    binary::trailer(&mut buf);
    if let Err(error) = sink.send(buf.as_slice()).await {
        return Err(abort(sink, error).await);
    }
    sink.finish().await
}

/// End a failed `COPY` so the connection stays usable; `error` is what to report.
async fn abort(
    sink: sqlx::postgres::PgCopyIn<&mut PgConnection>,
    error: sqlx::Error,
) -> sqlx::Error {
    if let Err(abort) = sink.abort("geocoder sync failed").await {
        tracing::debug!(error = %abort, "COPY abort after a failed send");
    }
    error
}

/// `COPY ... (FORMAT binary)` encoding of [`Address`] rows, in the staging table's column
/// order: `int8, text, text, text, text, float8, float8`.
pub mod binary {
    use super::Address;

    const SIGNATURE: &[u8; 11] = b"PGCOPY\n\xff\r\n\0";
    const COLUMNS: i16 = 7;

    /// Signature, flags (no OIDs), no header extension.
    pub fn header(buf: &mut Vec<u8>) {
        buf.extend_from_slice(SIGNATURE);
        buf.extend_from_slice(&0_i32.to_be_bytes());
        buf.extend_from_slice(&0_i32.to_be_bytes());
    }

    pub fn row(buf: &mut Vec<u8>, a: &Address) {
        buf.extend_from_slice(&COLUMNS.to_be_bytes());
        field(buf, &a.osm_id.to_be_bytes());
        for text in [&a.housenumber, &a.street, &a.postcode, &a.city] {
            match text {
                Some(text) => field(buf, text.as_bytes()),
                None => buf.extend_from_slice(&(-1_i32).to_be_bytes()),
            }
        }
        field(buf, &a.lon.to_bits().to_be_bytes());
        field(buf, &a.lat.to_bits().to_be_bytes());
    }

    pub fn trailer(buf: &mut Vec<u8>) {
        buf.extend_from_slice(&(-1_i16).to_be_bytes());
    }

    /// Length-prefixed value. OSM tag values are far below 2 GiB.
    fn field(buf: &mut Vec<u8>, value: &[u8]) {
        let len = i32::try_from(value.len()).unwrap_or(i32::MAX);
        buf.extend_from_slice(&len.to_be_bytes());
        buf.extend_from_slice(value);
    }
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
    tx: &mut PgConnection,
    schema: &str,
    source: &Source<'_>,
) -> Result<(u64, Option<String>), sqlx::Error> {
    let s = sql::quote(schema);
    sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {s}.addresses WHERE country = $1::text")))
        .bind(source.country)
        .execute(&mut *tx)
        .await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO {s}.addresses (osm_id, country, housenumber, street, postcode, city, geom) \
                 SELECT osm_id, $1::text, housenumber, street, postcode, city, \
                        ST_SetSRID(ST_MakePoint(lon, lat), 4326)::geography \
                 FROM geocoder_staging"
    )))
    .bind(source.country)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {s}.streets WHERE country = $1::text")))
        .bind(source.country)
        .execute(&mut *tx)
        .await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO {s}.streets (country, street, addresses) \
         SELECT $1::text, street, count(*) FROM geocoder_staging \
         WHERE street IS NOT NULL GROUP BY street"
    )))
    .bind(source.country)
    .execute(&mut *tx)
    .await?;
    let count = i64::try_from(rows).unwrap_or(i64::MAX);
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "INSERT INTO {s}.sources (country, region, url, md5, source_date, address_count, loaded_at) \
                 VALUES ($1::text, $2, $3, $4, to_timestamp($5::bigint), $6, now()) \
                 ON CONFLICT (country) DO UPDATE SET region = EXCLUDED.region, url = EXCLUDED.url, \
                   md5 = EXCLUDED.md5, source_date = EXCLUDED.source_date, \
                   address_count = EXCLUDED.address_count, loaded_at = EXCLUDED.loaded_at \
                 RETURNING to_char(source_date AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')"
    )))
    .bind(source.country)
    .bind(source.region)
    .bind(source.url)
    .bind(source.md5)
    .bind(source.replication_timestamp)
    .bind(count)
    .fetch_one(&mut *tx)
    .await?;
    Ok((rows, row.try_get(0)?))
}

/// Tell a running `planisphere serve` to reload its catalog, so the functions just
/// installed are served without a restart (`LISTEN planisphere_reload`, see `reload.rs`).
pub async fn notify_reload(client: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_notify($1, $2)")
        .bind(crate::reload::CHANNEL)
        .bind(RELOAD_REASON)
        .execute(client)
        .await
        .map(drop)
}

/// The payload: `serve` logs it as the reload's reason.
pub const RELOAD_REASON: &str = "geocoder functions installed";

/// Refresh planner statistics after a load.
pub async fn analyze(client: &mut PgConnection, schema: &str) -> Result<(), sqlx::Error> {
    let s = sql::quote(schema);
    let analyze = format!("ANALYZE {s}.addresses, {s}.streets");
    sqlx::raw_sql(sqlx::AssertSqlSafe(analyze)).execute(client).await.map(drop)
}
