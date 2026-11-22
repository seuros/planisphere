//! Tests for [`worker`](super). The live ones need a Postgres 18 with `PostGIS` in
//! `$PLANISPHERE_TEST_DATABASE_URL`: `cargo nextest run --run-ignored all worker::`.

use std::time::Duration;

use std::fmt::Write as _;

use md5::{Digest as _, Md5};
use sqlx::Row as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

const BASE: &str = "listen = \"127.0.0.1:1\"\n[database]\nurl = \"postgres://localhost/gis\"\n";

fn config(extra: &str) -> Config {
    Config::parse(&format!("{BASE}{extra}")).expect("valid config")
}

#[test]
fn declares_nothing_without_geocoder_countries() {
    assert_eq!(schedules(&config("")).len(), 0);
    assert_eq!(schedules(&config("[geocoder]\ncountries = []\n")).len(), 0);
}

#[test]
fn declares_the_geocoder_sync_with_its_limits() {
    let specs = schedules(&config("[geocoder]\ncountries = [\"LU\"]\n"));
    let [spec] = specs.as_slice() else { panic!("one schedule: {specs:?}") };
    assert_eq!(spec.key(), "planisphere.geocoder.sync");
    // ScheduleSpec exposes only its key; its Debug form shows what will be stored.
    let shown = format!("{spec:?}");
    for part in [
        r#"queue: "planisphere""#,
        r#"task: "planisphere.geocoder.sync""#,
        r#"expr: "20 4 * * *""#,
        r#"timezone: "UTC""#,
        "max_attempts: Some(3)",
        "max_interruptions: Some(1)",
        "expire_seconds: Some(28800)",
    ] {
        assert!(shown.contains(part), "{part} in {shown}");
    }
}

#[test]
fn schedule_key_and_queue_follow_the_config() {
    let config = config(
        "[geocoder]\ncountries = [\"LU\"]\n[worker]\nqueue = \"maps\"\nowner = \"tiles-eu\"\n\
         [worker.geocoder_sync]\ncron = \"0 2 * * 0\"\ntimezone = \"Europe/Paris\"\n\
         job_timeout_secs = 60\nexpire_seconds = 120\nmax_attempts = 1\nmax_interruptions = 0\n",
    );
    let specs = schedules(&config);
    let [spec] = specs.as_slice() else { panic!("one schedule: {specs:?}") };
    assert_eq!(spec.key(), "tiles-eu.geocoder.sync");
    let shown = format!("{spec:?}");
    for part in [
        r#"queue: "maps""#,
        r#"expr: "0 2 * * 0""#,
        r#"timezone: "Europe/Paris""#,
        "max_attempts: Some(1)",
        "max_interruptions: Some(0)",
        "expire_seconds: Some(120)",
    ] {
        assert!(shown.contains(part), "{part} in {shown}");
    }
}

#[tokio::test]
async fn work_that_finishes_is_returned() {
    let (_stop, mut stopped) = watch::channel(false);
    let out = finish_unless_stopped(async { 7 }, &mut stopped, Duration::ZERO).await;
    assert_eq!(out, Some(7));
}

#[tokio::test]
async fn work_finishing_within_the_grace_is_kept() {
    let (stop, mut stopped) = watch::channel(false);
    let work = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        "done"
    };
    let signal = async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        stop.send_replace(true);
    };
    let (out, ()) =
        tokio::join!(finish_unless_stopped(work, &mut stopped, Duration::from_secs(5)), signal);
    assert_eq!(out, Some("done"));
}

#[tokio::test]
async fn work_outliving_the_grace_is_dropped() {
    let (stop, mut stopped) = watch::channel(false);
    stop.send_replace(true);
    let out = finish_unless_stopped(
        std::future::pending::<()>(),
        &mut stopped,
        Duration::from_millis(20),
    )
    .await;
    assert_eq!(out, None);
}

#[tokio::test]
async fn work_runs_on_when_nobody_can_signal() {
    let (stop, mut stopped) = watch::channel(false);
    drop(stop);
    let work = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        1
    };
    assert_eq!(finish_unless_stopped(work, &mut stopped, Duration::ZERO).await, Some(1));
}

#[test]
fn passing_failures_are_deferred_and_real_ones_are_not() {
    let unavailable =
        GeocoderError::SourceUnavailable { sources: vec!["FR: 404".into()], total: 1 };
    assert_eq!(deferral(&unavailable), Some(Duration::from_hours(1)));
    let no_room = GeocoderError::NoRoom { shortages: Vec::new(), total: 1 };
    assert_eq!(deferral(&no_room), Some(Duration::from_hours(1)));
    assert_eq!(deferral(&GeocoderError::Busy("s".into())), Some(Duration::from_mins(15)));
    assert_eq!(deferral(&GeocoderError::Failed { failed: 1, total: 1 }), None);
    assert_eq!(deferral(&GeocoderError::NoPostgis), None);
}

// ---- live: a real Postgres 18 with PostGIS ----

const LIVE: &str = "PLANISPHERE_TEST_DATABASE_URL";

fn live_url() -> String {
    std::env::var(LIVE).unwrap_or_else(|_| panic!("set {LIVE} to a Postgres 18 with PostGIS"))
}

/// Names no other test run uses, so live tests share one database.
fn unique(prefix: &str) -> String {
    format!("{prefix}_{:08x}", rand::random::<u32>())
}

async fn jobs_queue(url: &str) -> Queue {
    let pool =
        stampeded::connect(PgPoolOptions::new().max_connections(4), url).await.expect("pool");
    stampeded::schema::migrate(&pool).await.expect("migrate");
    Queue::new(pool)
}

/// `(owner, queue, task, cron_expr, max_attempts, max_interruptions, expire_seconds)`.
type Stored = (Option<String>, String, String, Option<String>, i16, i16, i32);

async fn stored(queue: &Queue, key: &str) -> Option<Stored> {
    sqlx::query_as(
        "SELECT owner, queue, task, cron_expr, max_attempts, max_interruptions, expire_seconds \
         FROM stampeded_schedules WHERE key = $1",
    )
    .bind(key)
    .fetch_optional(queue.pool())
    .await
    .expect("schedule row")
}

#[tokio::test]
#[ignore = "needs a Postgres 18 in $PLANISPHERE_TEST_DATABASE_URL"]
async fn schedules_are_owned_and_other_owners_are_left_alone() {
    let url = live_url();
    let queue = jobs_queue(&url).await;
    let owner = unique("planisphere_test");
    let other = unique("other_owner");
    let other_key = format!("{other}.nightly");
    queue
        .sync_schedules(
            &other,
            &[ScheduleSpec::cron(&other_key, "elsewhere", "report", "0 3 * * *")],
        )
        .await
        .expect("other owner's schedule");

    let mut config = config("[geocoder]\ncountries = [\"LU\"]\n");
    config.worker.owner.clone_from(&owner);
    let key = geocoder_schedule_key(&owner);

    let changes = declare(&queue, &config.worker, &schedules(&config)).await.expect("declare");
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!((changes[0].key.as_str(), changes[0].change.as_str()), (key.as_str(), "created"));
    let row = stored(&queue, &key).await.expect("stored");
    assert_eq!(
        row,
        (
            Some(owner.clone()),
            "planisphere".to_owned(),
            GEOCODER_SYNC_TASK.to_owned(),
            Some("20 4 * * *".to_owned()),
            3,
            1,
            28_800
        )
    );

    // Unchanged: nothing written. Countries gone: the owner's schedule is pruned.
    let again = declare(&queue, &config.worker, &schedules(&config)).await.expect("again");
    assert_eq!(again, []);
    config.geocoder = None;
    let pruned = declare(&queue, &config.worker, &schedules(&config)).await.expect("prune");
    assert_eq!(pruned.len(), 1);
    assert_eq!(pruned[0].change.as_str(), "removed");
    assert_eq!(stored(&queue, &key).await, None);

    let theirs = stored(&queue, &other_key).await.expect("other owner's row survives");
    assert_eq!(theirs.0.as_deref(), Some(other.as_str()));
    queue.sync_schedules(&other, &[]).await.expect("cleanup");
}

#[tokio::test]
#[ignore = "needs a Postgres 18 in $PLANISPHERE_TEST_DATABASE_URL"]
async fn a_key_held_by_another_owner_is_refused() {
    let queue = jobs_queue(&live_url()).await;
    let squatter = unique("squatter");
    let mut config = config("[geocoder]\ncountries = [\"LU\"]\n");
    config.worker.owner = unique("planisphere_test");
    let key = geocoder_schedule_key(&config.worker.owner);
    queue
        .sync_schedules(&squatter, &[ScheduleSpec::cron(&key, "x", "y", "0 3 * * *")])
        .await
        .expect("squat");
    let error = declare(&queue, &config.worker, &schedules(&config)).await.unwrap_err();
    assert!(format!("{error:#}").contains(&config.worker.owner), "{error:#}");
    queue.sync_schedules(&squatter, &[]).await.expect("cleanup");
}

#[tokio::test]
#[ignore = "needs a Postgres 18 with PostGIS in $PLANISPHERE_TEST_DATABASE_URL"]
async fn a_finished_sync_releases_its_schema_lock() {
    let url = live_url();
    let schema = unique("planisphere_geocoder_test");
    // Without the detach, the pooled session would keep holding the lock after a sync.
    let config = Config::parse(&format!(
        "listen = \"127.0.0.1:1\"\n[database]\nurl = \"{url}\"\npool_size = 1\n\
         [geocoder]\ncountries = []\nschema = \"{schema}\"\n"
    ))
    .expect("config");
    let geocoder = config.geocoder.as_ref().expect("geocoder");
    let pool = crate::db::pool(&config.database, None).await.expect("pool");
    for _ in 0..2 {
        geocoder::sync(geocoder, &config.functions, &pool, crate::config::DOWNLOAD_MARGIN)
            .await
            .expect("sync");
    }
    let other = sqlx::PgPool::connect(&url).await.expect("other session");
    let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtext($1))")
        .bind(format!("planisphere_geocoder:{schema}"))
        .fetch_one(&other)
        .await
        .expect("try lock");
    assert!(free, "the sync's session still holds the schema lock");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA \"{schema}\" CASCADE")))
        .execute(&other)
        .await
        .expect("cleanup");
}

/// Serves a one-country Geofabrik index, the test extract and its checksum on loopback.
async fn geofabrik() -> String {
    serve_geofabrik(true).await
}

/// [`geofabrik`], or with `published` false the morning before a release: the extract
/// 307-redirects to a dated file that 404s.
async fn serve_geofabrik(published: bool) -> String {
    const PBF: &[u8] = include_bytes!("../geocoder/testdata/addresses.osm.pbf");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let index = serde_json::json!({"type": "FeatureCollection", "features": [{
        "type": "Feature", "geometry": null,
        "properties": {"id": "luxembourg", "name": "Luxembourg", "iso3166-1:alpha2": "LU",
                       "parent": "europe", "urls": {"pbf": format!("{base}/lu.osm.pbf")}}
    }]});
    let mut md5 = String::new();
    for byte in Md5::digest(PBF) {
        write!(md5, "{byte:02x}").expect("hex");
    }
    md5.push_str("  lu.osm.pbf\n");
    let extract = if published {
        (200, String::new(), PBF.to_vec())
    } else {
        (307, "location: /lu-261121.osm.pbf\r\n".to_owned(), Vec::new())
    };
    let routes = [
        ("/index.json", (200, String::new(), index.to_string().into_bytes())),
        ("/lu.osm.pbf", extract),
        ("/lu.osm.pbf.md5", (200, String::new(), md5.into_bytes())),
    ];
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let text = String::from_utf8_lossy(&request).into_owned();
            let path = text.split_whitespace().nth(1).unwrap_or("/");
            let (status, headers, body) = routes
                .iter()
                .find(|(route, _)| *route == path)
                .map_or((404, "", b"missing".as_slice()), |(_, (status, headers, body))| {
                    (*status, headers.as_str(), body.as_slice())
                });
            let head = format!(
                "HTTP/1.1 {status} X\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            if !text.starts_with("HEAD ") {
                let _ = socket.write_all(body).await;
            }
        }
    });
    base
}

#[tokio::test]
#[ignore = "needs a Postgres 18 with PostGIS in $PLANISPHERE_TEST_DATABASE_URL"]
async fn the_worker_runs_a_fired_schedule_and_loads_addresses() {
    let url = live_url();
    let base = geofabrik().await;
    let data = tempfile::TempDir::new().expect("data dir");
    let schema = unique("planisphere_geocoder_test");
    let owner = unique("planisphere_test");
    let queue_name = unique("planisphere_test");
    let config = Config::parse(&format!(
        "listen = \"127.0.0.1:1\"\n[database]\nurl = \"{url}\"\n\
         [functions]\nschemas = [\"{schema}\"]\n\
         [geocoder]\ncountries = [\"LU\"]\nschema = \"{schema}\"\ndata_dir = \"{}\"\n\
         index_url = \"{base}/index.json\"\n\
         [worker]\nqueue = \"{queue_name}\"\nowner = \"{owner}\"\nshutdown_grace_secs = 5\n",
        data.path().display()
    ))
    .expect("config");

    let (stop, stopped) = watch::channel(false);
    let worker = tokio::spawn({
        let config = std::sync::Arc::new(config);
        async move { run_until(&config, stopped).await }
    });

    let queue = jobs_queue(&url).await;
    let key = geocoder_schedule_key(&owner);
    let deadline = Instant::now() + Duration::from_secs(30);
    while stored(&queue, &key).await.is_none() {
        assert!(Instant::now() < deadline, "the worker never declared its schedule");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    sqlx::query("UPDATE stampeded_schedules SET next_run_at = now() WHERE key = $1")
        .bind(&key)
        .execute(queue.pool())
        .await
        .expect("fire now");

    let state = loop {
        let row = sqlx::query(
            "SELECT state::text AS state, attempt, last_error FROM stampeded_jobs \
             WHERE queue = $1 AND task = $2 ORDER BY inserted_at DESC LIMIT 1",
        )
        .bind(&queue_name)
        .bind(GEOCODER_SYNC_TASK)
        .fetch_optional(queue.pool())
        .await
        .expect("job row");
        let state: Option<String> = row.as_ref().map(|r| r.get("state"));
        if matches!(state.as_deref(), Some("completed" | "discarded")) {
            let error: Option<String> = row.as_ref().and_then(|r| r.get("last_error"));
            break (state, error);
        }
        assert!(Instant::now() < deadline, "no finished job yet: {state:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(state, (Some("completed".to_owned()), None));

    let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM \"{schema}\".addresses WHERE country = 'LU'"
    )))
    .fetch_one(queue.pool())
    .await
    .expect("count");
    assert!(rows > 0, "no LU rows loaded");

    stop.send_replace(true);
    worker.await.expect("worker task").expect("worker ran");
    queue.sync_schedules(&owner, &[]).await.expect("cleanup schedule");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA \"{schema}\" CASCADE")))
        .execute(queue.pool())
        .await
        .expect("cleanup schema");
}

#[tokio::test]
#[ignore = "needs a Postgres 18 with PostGIS in $PLANISPHERE_TEST_DATABASE_URL"]
async fn a_worker_short_of_disk_space_claims_nothing() {
    let url = live_url();
    let data = tempfile::TempDir::new().expect("data dir");
    // Not there yet: the worker creates it before the first probe.
    let data_dir = data.path().join("geocoder");
    let owner = unique("planisphere_test");
    let queue_name = unique("planisphere_test");
    let config = Config::parse(&format!(
        "listen = \"127.0.0.1:1\"\n[database]\nurl = \"{url}\"\n\
         [geocoder]\ncountries = [\"LU\"]\ndata_dir = \"{}\"\n\
         index_url = \"http://127.0.0.1:1/index.json\"\n\
         [worker]\nqueue = \"{queue_name}\"\nowner = \"{owner}\"\nshutdown_grace_secs = 1\n\
         [worker.vitals]\nmin_free = \"1000000TiB\"\nprobe_interval_secs = 1\n",
        data_dir.display()
    ))
    .expect("config");

    let queue = jobs_queue(&url).await;
    queue.create_queue(&queue_name).await.expect("queue partition");
    let job = queue
        .enqueue(stampeded::NewJob::new(&queue_name, GEOCODER_SYNC_TASK))
        .await
        .expect("enqueue")
        .expect("not deduplicated");

    let (stop, stopped) = watch::channel(false);
    let worker = tokio::spawn({
        let config = std::sync::Arc::new(config);
        async move { run_until(&config, stopped).await }
    });

    let deadline = Instant::now() + Duration::from_secs(30);
    let vitals = loop {
        let vitals: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT metadata->'vitals' FROM stampeded_workers WHERE $1 = ANY(queues)",
        )
        .bind(&queue_name)
        .fetch_optional(queue.pool())
        .await
        .expect("worker row")
        .flatten();
        if let Some(vitals) = vitals {
            break vitals;
        }
        assert!(!worker.is_finished(), "the worker stopped: {:?}", worker.await);
        assert!(Instant::now() < deadline, "the worker never recorded its vitals");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(data_dir.is_dir(), "data_dir created before probing");
    assert_eq!(vitals["admitting"], false, "{vitals}");
    assert_eq!(vitals["phase"], "warning", "{vitals}");
    let vital = vitals["vital"].as_str().expect("holding vital");
    assert!(vital.starts_with("disk:") && vital.ends_with("geocoder"), "{vital}");

    // Several claim rounds and probes later, the job is still waiting.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (state, attempt): (String, i16) =
        sqlx::query_as("SELECT state::text, attempt FROM stampeded_jobs WHERE id = $1")
            .bind(job)
            .fetch_one(queue.pool())
            .await
            .expect("job row");
    assert_eq!((state.as_str(), attempt), ("available", 0), "a paused worker claims nothing");

    stop.send_replace(true);
    worker.await.expect("worker task").expect("worker ran");
    sqlx::query("DELETE FROM stampeded_jobs WHERE id = $1")
        .bind(job)
        .execute(queue.pool())
        .await
        .expect("cleanup job");
    queue.sync_schedules(&owner, &[]).await.expect("cleanup schedule");
}

#[tokio::test]
#[ignore = "needs a Postgres 18 with PostGIS in $PLANISPHERE_TEST_DATABASE_URL"]
async fn a_sync_without_room_for_the_extract_downloads_nothing() {
    let url = live_url();
    let base = geofabrik().await;
    let data = tempfile::TempDir::new().expect("data dir");
    let schema = unique("planisphere_geocoder_test");
    let config = Config::parse(&format!(
        "listen = \"127.0.0.1:1\"\n[database]\nurl = \"{url}\"\n\
         [geocoder]\ncountries = [\"LU\"]\nschema = \"{schema}\"\ndata_dir = \"{}\"\n\
         index_url = \"{base}/index.json\"\n",
        data.path().display()
    ))
    .expect("config");
    let geocoder = config.geocoder.as_ref().expect("geocoder");
    let pool = crate::db::pool(&config.database, None).await.expect("pool");
    let error =
        geocoder::sync(geocoder, &config.functions, &pool, stampeded::FreeSpace::Percent(100.0))
            .await
            .unwrap_err();
    let GeocoderError::NoRoom { shortages, total } = &error else { panic!("not NoRoom: {error}") };
    assert_eq!((shortages.len(), *total), (1, 1));
    assert!(shortages[0].expected > 0, "sized from the extract's Content-Length");
    assert_eq!(std::fs::read_dir(data.path()).expect("data dir").count(), 0, "nothing written");

    let other = sqlx::PgPool::connect(&url).await.expect("cleanup session");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA \"{schema}\" CASCADE")))
        .execute(&other)
        .await
        .expect("cleanup schema");
}

#[tokio::test]
#[ignore = "needs a Postgres 18 with PostGIS in $PLANISPHERE_TEST_DATABASE_URL"]
async fn an_extract_not_published_yet_defers_the_job_by_an_hour() {
    let url = live_url();
    let base = serve_geofabrik(false).await;
    let data = tempfile::TempDir::new().expect("data dir");
    let schema = unique("planisphere_geocoder_test");
    let owner = unique("planisphere_test");
    let queue_name = unique("planisphere_test");
    let config = Config::parse(&format!(
        "listen = \"127.0.0.1:1\"\n[database]\nurl = \"{url}\"\n\
         [functions]\nschemas = [\"{schema}\"]\n\
         [geocoder]\ncountries = [\"LU\"]\nschema = \"{schema}\"\ndata_dir = \"{}\"\n\
         index_url = \"{base}/index.json\"\n\
         [worker]\nqueue = \"{queue_name}\"\nowner = \"{owner}\"\nshutdown_grace_secs = 5\n",
        data.path().display()
    ))
    .expect("config");

    let queue = jobs_queue(&url).await;
    queue.create_queue(&queue_name).await.expect("queue partition");
    let job = queue
        .enqueue(stampeded::NewJob::new(&queue_name, GEOCODER_SYNC_TASK))
        .await
        .expect("enqueue")
        .expect("not deduplicated");

    let (stop, stopped) = watch::channel(false);
    let worker = tokio::spawn({
        let config = std::sync::Arc::new(config);
        async move { run_until(&config, stopped).await }
    });

    let deadline = Instant::now() + Duration::from_secs(30);
    let (state, attempt, delay_secs, error) = loop {
        let row: (String, i16, f64, Option<String>) = sqlx::query_as(
            "SELECT state::text, attempt, \
                    extract(epoch FROM scheduled_at - now())::float8, last_error \
               FROM stampeded_jobs WHERE id = $1",
        )
        .bind(job)
        .fetch_one(queue.pool())
        .await
        .expect("job row");
        if row.0 != "available" && row.0 != "claimed" && row.0 != "executing" {
            break row;
        }
        assert!(!worker.is_finished(), "the worker stopped: {:?}", worker.await);
        assert!(Instant::now() < deadline, "the job never finished its attempt: {row:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!((state.as_str(), attempt), ("retryable", 1), "{error:?}");
    assert!((3_500.0..=3_600.0).contains(&delay_secs), "retried in an hour, not {delay_secs}s");
    let error = error.expect("last_error");
    assert!(error.contains("try again later") && error.contains("lu-261121.osm.pbf"), "{error}");
    assert_eq!(std::fs::read_dir(data.path()).expect("data dir").count(), 0, "nothing downloaded");

    stop.send_replace(true);
    worker.await.expect("worker task").expect("worker ran");
    sqlx::query("DELETE FROM stampeded_jobs WHERE id = $1")
        .bind(job)
        .execute(queue.pool())
        .await
        .expect("cleanup job");
    queue.sync_schedules(&owner, &[]).await.expect("cleanup schedule");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA \"{schema}\" CASCADE")))
        .execute(queue.pool())
        .await
        .expect("cleanup schema");
}
