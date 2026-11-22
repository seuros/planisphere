//! Live tests for the geocoder's SQL: the narrowing passes of `address_search`, the
//! `streets` table and the reload notification. They need a Postgres 18 with `PostGIS` and
//! `pg_trgm` in `$PLANISPHERE_TEST_DATABASE_URL`:
//! `cargo nextest run --run-ignored all geocoder::tests`.

use std::time::Duration;

use serde_json::{Value, json};
use sqlx::postgres::PgListener;

use super::*;
use crate::config::Config;

const LIVE: &str = "PLANISPHERE_TEST_DATABASE_URL";

/// A schema of its own, functions installed, the fixture country `ZZ` loaded through the
/// same staging, `COPY` and swap as a real sync. Dropped by [`Fixture::drop_schema`].
struct Fixture {
    schema: String,
    conn: PgConnection,
}

/// `(osm_id, housenumber, street, postcode, city)`.
const ROWS: &[(i64, &str, &str, &str, &str)] = &[
    (1, "348", "Rue Marcel Paul", "45770", "Saran"),
    (2, "12", "Rue Marcel Paul", "45770", "Saran"),
    (3, "348", "Rue Marcel Paul", "92000", "Nanterre"),
    (4, "5", "Rue Marcelin Berthelot", "45770", "Saran"),
    (5, "101", "Avenue des Champs-Élysées", "75008", "Paris"),
    (6, "103", "Avenue des Champs-Élysées", "75008", "Paris"),
    (7, "1", "Grande Rue", "10000", "Troyes"),
];

impl Fixture {
    async fn new() -> Self {
        let url = std::env::var(LIVE)
            .unwrap_or_else(|_| panic!("set {LIVE} to a Postgres 18 with PostGIS and pg_trgm"));
        let schema = format!("planisphere_geocoder_test_{:08x}", rand::random::<u32>());
        let config = Config::parse(&format!(
            "listen = \"127.0.0.1:1\"\n[database]\nurl = \"{url}\"\n\
             [geocoder]\ncountries = []\nschema = \"{schema}\"\n"
        ))
        .expect("config");
        let pool = crate::db::pool(&config.database, None).await.expect("pool");
        let geocoder = config.geocoder.as_ref().expect("geocoder");
        sync(geocoder, &config.functions, &pool, crate::config::DOWNLOAD_MARGIN)
            .await
            .expect("install");

        let mut conn = pool.get().await.expect("connection").detach();
        let batch: Vec<extract::Address> = ROWS
            .iter()
            .map(|&(osm_id, number, street, postcode, city)| extract::Address {
                osm_id,
                housenumber: Some(number.to_owned()),
                street: Some(street.to_owned()),
                postcode: Some(postcode.to_owned()),
                city: Some(city.to_owned()),
                lon: 2.0 + f64::from(u8::try_from(osm_id).expect("small id")) / 1000.0,
                lat: 48.0,
            })
            .collect();
        let mut tx = sqlx::Connection::begin(&mut conn).await.expect("begin");
        store::stage(&mut tx).await.expect("stage");
        let (sender, receiver) = mpsc::channel(1);
        sender.send(batch).await.expect("send");
        drop(sender);
        store::copy(&mut tx, receiver).await.expect("copy");
        let source = store::Source {
            country: "ZZ",
            region: "zz",
            url: "-",
            md5: "-",
            replication_timestamp: None,
        };
        store::replace(&mut tx, &schema, &source).await.expect("replace");
        tx.commit().await.expect("commit");
        store::analyze(&mut conn, &schema).await.expect("analyze");
        Self { schema, conn }
    }

    async fn search(&mut self, params: Value) -> Value {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT {}.address_search($1)",
            sql::quote(&self.schema)
        )))
        .bind(params)
        .fetch_one(&mut self.conn)
        .await
        .expect("address_search")
    }

    async fn drop_schema(mut self) {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA {} CASCADE",
            sql::quote(&self.schema)
        )))
        .execute(&mut self.conn)
        .await
        .expect("cleanup");
    }
}

fn hit(found: &Value) -> (Option<i64>, &str, f64) {
    (
        found["matched"]["osm_id"].as_i64(),
        found["precision"].as_str().unwrap_or("none"),
        found["score"].as_f64().unwrap_or(-1.0),
    )
}

#[tokio::test]
#[ignore = "needs a Postgres 18 with PostGIS and pg_trgm in $PLANISPHERE_TEST_DATABASE_URL"]
async fn search_narrows_by_postcode_city_or_country() {
    let mut f = Fixture::new().await;
    let cases = [
        // Postcode pass: the same street in another postcode never competes.
        (
            json!({"country": "ZZ", "street": "rue Marcel Paul", "housenumber": "348", "postcode": "45770"}),
            (Some(1), "address", 2.5),
        ),
        // A misspelt street still matches inside the postcode, and stops there.
        (
            json!({"country": "ZZ", "street": "rue Marcel Pol", "housenumber": "348", "postcode": "45770"}),
            (Some(1), "address", 2.132),
        ),
        // City pass.
        (
            json!({"country": "ZZ", "street": "avenue des Champs-Élysées", "housenumber": "101", "city": "Paris"}),
            (Some(5), "address", 2.25),
        ),
        // Country-wide pass.
        (
            json!({"country": "ZZ", "street": "Grande Rue", "housenumber": "1"}),
            (Some(7), "address", 2.0),
        ),
        // A street missing from the postcode is found country-wide, without the bonus.
        (
            json!({"country": "ZZ", "street": "Grande Rue", "housenumber": "1", "postcode": "45770"}),
            (Some(7), "address", 2.0),
        ),
        // A weak match inside the postcode (similarity 0.34 + 0.5) loses to the exact
        // street elsewhere (1.0), as a full scan would decide.
        (
            json!({"country": "ZZ", "street": "Rue Marcelin Berthelot", "housenumber": "5", "postcode": "92000"}),
            (Some(4), "address", 2.0),
        ),
        // The same with the city instead of the postcode.
        (
            json!({"country": "ZZ", "street": "Rue Marcelin Berthelot", "housenumber": "5", "city": "Nanterre"}),
            (Some(4), "address", 2.0),
        ),
    ];
    for (params, expected) in cases {
        let found = f.search(params.clone()).await;
        assert_eq!(hit(&found), expected, "{params} -> {found}");
    }
    f.drop_schema().await;
}

#[tokio::test]
#[ignore = "needs a Postgres 18 with PostGIS and pg_trgm in $PLANISPHERE_TEST_DATABASE_URL"]
async fn search_keeps_street_and_postcode_precision() {
    let mut f = Fixture::new().await;
    let street =
        f.search(json!({"country": "ZZ", "street": "Rue Marcel Paul", "postcode": "45770"})).await;
    assert_eq!(street["precision"], "street", "{street}");
    assert_eq!(street["matched"]["postcode"], "45770", "{street}");
    assert_eq!(street["matched"]["street"], "Rue Marcel Paul", "{street}");
    let postcode =
        f.search(json!({"country": "ZZ", "postcode": "75008", "housenumber": "999"})).await;
    assert_eq!(postcode["precision"], "postcode", "{postcode}");
    let none = f.search(json!({"country": "ZZ", "street": "Zzyzx Boulevard"})).await;
    assert_eq!(none, json!({}));
    f.drop_schema().await;
}

#[tokio::test]
#[ignore = "needs a Postgres 18 with PostGIS and pg_trgm in $PLANISPHERE_TEST_DATABASE_URL"]
async fn streets_follow_loads_and_are_backfilled() {
    let mut f = Fixture::new().await;
    let s = sql::quote(&f.schema);
    let count = format!("SELECT count(*) FROM {s}.streets WHERE country = 'ZZ'");
    let streets: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count.clone()))
        .fetch_one(&mut f.conn)
        .await
        .expect("count");
    assert_eq!(streets, 4, "one row per distinct name");

    // A country loaded before the streets table existed.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DELETE FROM {s}.streets")))
        .execute(&mut f.conn)
        .await
        .expect("empty streets");
    let (ext, _) = store::extensions(&mut f.conn).await.expect("extensions");
    store::prepare(&mut f.conn, &f.schema, &ext.expect("postgis")).await.expect("prepare");
    let streets: i64 =
        sqlx::query_scalar(sqlx::AssertSqlSafe(count)).fetch_one(&mut f.conn).await.expect("count");
    assert_eq!(streets, 4, "backfilled from addresses");

    let pruned = store::prune(&mut f.conn, &f.schema, &[]).await.expect("prune");
    assert_eq!(pruned, [("ZZ".to_owned(), 7)]);
    let left: i64 =
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {s}.streets")))
            .fetch_one(&mut f.conn)
            .await
            .expect("count");
    assert_eq!(left, 0, "pruned with the country");
    f.drop_schema().await;
}

#[tokio::test]
#[ignore = "needs a Postgres 18 with PostGIS and pg_trgm in $PLANISPHERE_TEST_DATABASE_URL"]
async fn installing_the_functions_tells_serve_to_reload() {
    let url = std::env::var(LIVE).unwrap_or_else(|_| panic!("set {LIVE}"));
    let mut listener = PgListener::connect(&url).await.expect("listener");
    listener.listen(crate::reload::CHANNEL).await.expect("listen");
    let f = Fixture::new().await;
    // A database with the DDL event trigger (sql/planisphere-reload.sql) also notifies on
    // the fixture's own CREATE SCHEMA; wait for the sync's reason among them.
    let found = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let note = listener.recv().await.expect("notification");
            if note.payload() == store::RELOAD_REASON {
                break note;
            }
        }
    })
    .await
    .expect("the sync's reload notification within 10 s");
    assert_eq!(found.channel(), crate::reload::CHANNEL);
    f.drop_schema().await;
}

// ---- the run's verdict: no database needed ----

fn loaded(country: &str) -> Loaded {
    Loaded {
        country: country.to_owned(),
        region: country.to_ascii_lowercase(),
        source_date: None,
        rows: 1,
        downloaded: true,
        nodes: 1,
        elapsed: Duration::ZERO,
    }
}

fn short() -> Setback {
    Setback::NoRoom(space::Shortage {
        dir: "/data/geocoder".into(),
        expected: 5 << 30,
        available: 4 << 30,
        total: 29 << 30,
        reserve: FreeSpace::Bytes(2 << 30),
    })
}

fn not_found(country: &str) -> GeocoderError {
    GeocoderError::Download(download::DownloadError::Fetch(FetchError::Status {
        url: format!("https://download.example/{country}-261121.osm.pbf"),
        status: rama::http::StatusCode::NOT_FOUND,
        redirected: true,
    }))
}

#[test]
fn country_errors_are_classified() {
    assert!(matches!(Setback::of("FR", not_found("fr")), Setback::SourceUnavailable(s)
        if s.starts_with("FR: ") && s.contains("fr-261121.osm.pbf: HTTP 404")));
    let stalled = GeocoderError::Download(download::DownloadError::Fetch(FetchError::Timeout {
        url: "https://download.example/fr.osm.pbf".into(),
        secs: 120,
    }));
    assert!(matches!(Setback::of("FR", stalled), Setback::SourceUnavailable(_)));
    let mismatch = GeocoderError::Download(download::DownloadError::Mismatch {
        url: "u".into(),
        expected: "a".into(),
        actual: "b".into(),
    });
    assert!(matches!(Setback::of("FR", mismatch), Setback::Failed));
    let unknown = GeocoderError::Resolve(index::IndexError::NotFound("XX".into()));
    assert!(matches!(Setback::of("XX", unknown), Setback::Failed));
    let ambiguous = GeocoderError::Resolve(index::IndexError::Ambiguous {
        country: "PF".into(),
        candidates: vec!["a".into(), "b".into()],
    });
    assert!(matches!(Setback::of("PF", ambiguous), Setback::Failed));
    assert!(matches!(Setback::of("FR", GeocoderError::NoPostgis), Setback::Failed));
    let room = GeocoderError::Download(download::DownloadError::NoRoom(match short() {
        Setback::NoRoom(shortage) => shortage,
        _ => unreachable!(),
    }));
    assert!(matches!(Setback::of("FR", room), Setback::NoRoom(_)));
}

#[test]
fn a_run_without_setbacks_succeeds() {
    let done = verdict(vec![loaded("LU")], Vec::new(), 1).expect("ok");
    assert_eq!(done.len(), 1);
}

#[test]
fn a_run_where_every_failure_is_transient_is_deferred() {
    let setbacks = vec![Setback::of("FR", not_found("fr"))];
    let error = verdict(vec![loaded("LU")], setbacks, 2).unwrap_err();
    let GeocoderError::SourceUnavailable { sources, total } = &error else { panic!("{error}") };
    assert_eq!((sources.len(), *total), (1, 2));
    let message = error.to_string();
    assert!(
        message.contains("not published the extract yet") && message.contains("try again later")
    );
    assert!(message.contains("(1 of 2 countries)") && message.contains("FR: "), "{message}");

    // Short of disk space beside it: still deferred, not failed.
    let setbacks = vec![Setback::of("FR", not_found("fr")), short()];
    assert!(matches!(
        verdict(Vec::new(), setbacks, 2),
        Err(GeocoderError::SourceUnavailable { .. })
    ));
}

#[test]
fn a_run_with_any_real_failure_fails() {
    let setbacks = vec![Setback::of("FR", not_found("fr")), Setback::Failed];
    let error = verdict(vec![loaded("LU")], setbacks, 3).unwrap_err();
    assert!(matches!(error, GeocoderError::Failed { failed: 2, total: 3 }), "{error}");
    let setbacks = vec![short(), Setback::Failed];
    assert!(matches!(verdict(Vec::new(), setbacks, 2), Err(GeocoderError::Failed { .. })));
}

#[test]
fn a_run_short_only_of_space_is_no_room() {
    let error = verdict(Vec::new(), vec![short(), short()], 2).unwrap_err();
    assert!(
        matches!(error, GeocoderError::NoRoom { ref shortages, total: 2 } if shortages.len() == 2)
    );
}
