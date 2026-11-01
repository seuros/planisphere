use super::*;
use crate::server::test_support::app;

#[test]
fn histogram_buckets_are_cumulative() {
    let h = Histogram::default();
    for ms in [0.5, 3.0, 3.0, 40.0, 9_000.0] {
        h.observe(Duration::from_secs_f64(ms / 1000.0));
    }
    let mut out = String::new();
    h.write(&mut out, "x", "layer=\"a\"");
    let value = |series: &str| -> u64 {
        out.lines()
            .find(|l| l.starts_with(series))
            .and_then(|l| l.rsplit(' ').next())
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("{series} in\n{out}"))
    };
    assert_eq!(value("x_bucket{layer=\"a\",le=\"0.001\"}"), 1);
    assert_eq!(value("x_bucket{layer=\"a\",le=\"0.005\"}"), 3);
    assert_eq!(value("x_bucket{layer=\"a\",le=\"0.05\"}"), 4);
    assert_eq!(value("x_bucket{layer=\"a\",le=\"5\"}"), 4, "9 s is above the last finite bucket");
    assert_eq!(value("x_bucket{layer=\"a\",le=\"+Inf\"}"), 5);
    assert_eq!(value("x_count{layer=\"a\"}"), 5);
}

#[test]
fn renders_valid_exposition() {
    let app = app(Vec::new());
    app.timings.observe("roads", Duration::from_millis(12));
    app.timings.observe("we\"ird", Duration::from_millis(1));
    let text = render(&crate::status::snapshot(&app), &app.timings);
    for needle in [
        "# TYPE planisphere_tiles_total counter",
        "planisphere_tiles_total{outcome=\"ok\"} 0",
        "planisphere_cache_requests_total{result=\"hit\"} 0",
        "planisphere_database_circuit_open 0",
        "planisphere_tile_db_seconds_count{layer=\"roads\"} 1",
        "layer=\"we\\\"ird\"",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in\n{text}");
    }
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let (series, value) = line.rsplit_once(' ').expect("series value");
        assert!(value.parse::<f64>().is_ok(), "{line}");
        assert!(series.starts_with("planisphere_"), "{line}");
    }
}

#[test]
fn summaries_estimate_quantiles_from_buckets() {
    let h = Histogram::default();
    assert_eq!(h.summary(), None);
    // 90 fast tiles (≤ 5 ms bucket), 9 at 40 ms (≤ 50 ms), one of 7 s (past every bucket).
    for _ in 0..90 {
        h.observe(Duration::from_millis(4));
    }
    for _ in 0..9 {
        h.observe(Duration::from_millis(40));
    }
    h.observe(Duration::from_secs(7));
    let s = h.summary().expect("observed");
    assert_eq!(s.count, 100);
    assert_eq!((s.p50_ms, s.p95_ms), (Some(5.0), Some(50.0)));
    assert_eq!(s.p99_ms, Some(50.0), "the 99th of 100 is still a 40 ms tile");
    assert!((s.mean_ms - 77.2).abs() < 0.01, "{}", s.mean_ms);
    h.observe(Duration::from_secs(7));
    assert_eq!(h.summary().expect("observed").p99_ms, None, "beyond the largest bucket");
}
