use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;
use crate::server::test_support::app;

#[test]
fn snapshot_reflects_counters_and_layers() {
    let app = app(resolve([candidate("tiles", "roads", &["integer"; 3], None)]));
    Stats::bump(&app.stats.tiles_ok);
    Stats::bump(&app.stats.tiles_ok);
    Stats::bump(&app.stats.rate_limited);
    app.stats.record_db(Duration::from_millis(4));
    app.stats.record_db(Duration::from_millis(2));

    let status = snapshot(&app);
    assert_eq!(status.circuit, "closed");
    assert_eq!((status.tiles.ok, status.tiles.rate_limited), (2, 1));
    assert_eq!(status.tiles.avg_db_ms, Some(3.0));
    assert_eq!(status.layers[0].function, "tiles.roads");
    assert_eq!(status.pool.max_size, 1);
}

#[test]
fn render_escapes_and_classifies() {
    let mut catalog = crate::server::test_support::catalog(resolve([candidate(
        "tiles",
        "r<b>",
        &["integer"; 3],
        None,
    )]));
    catalog.extensions = crate::extensions::classify(&crate::extensions::Catalog {
        rows: vec![("h3".into(), Some("4.2.3".into()), Some("4.2.3".into()))],
        current_database: "gis".into(),
        cron_database: Some("postgres".into()),
    });
    let app = crate::server::test_support::app_with(catalog);
    let mut status = snapshot(&app);
    let html = render(&status);
    assert!(html.starts_with(r#"<div id="status">"#), "patch target id");
    assert!(html.contains("r&lt;b&gt;") && !html.contains("r<b>"), "layer id escaped");
    assert!(html.contains(r#"class="card ok""#), "closed circuit is ok");
    assert!(html.contains(r#"<tr class="ext-installed"><td>h3</td>"#), "installed extension row");
    assert!(html.contains("&quot;postgres&quot;"), "pg_cron note escaped");

    status.circuit = "open";
    status.tiles.server_error = 1;
    let html = render(&status);
    assert!(html.contains(r#"class="card bad"><h2>database circuit"#));
    assert!(html.contains(r#"class="card bad"><h2>errors"#));
}

#[test]
fn formats_uptime() {
    for (secs, expected) in [(5, "5s"), (125, "2m 5s"), (7_380, "2h 3m")] {
        assert_eq!(format_uptime(secs), expected);
    }
}
