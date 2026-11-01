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
fn summaries_report_digest_quantiles() {
    let timings = LayerTimings::default();
    assert_eq!(timings.summary("roads"), None);
    // 1..=1000 ms, once each: the quantiles are the values themselves.
    for ms in 1..=1000 {
        timings.observe("roads", Duration::from_millis(ms));
    }
    let s = timings.summary("roads").expect("observed");
    assert_eq!(s.count, 1000);
    assert!((s.mean_ms - 500.5).abs() < 0.01, "{}", s.mean_ms);
    assert!((s.p50_ms - 500.0).abs() < 10.0, "{}", s.p50_ms);
    assert!((s.p95_ms - 950.0).abs() < 10.0, "{}", s.p95_ms);
    assert!((s.p99_ms - 990.0).abs() < 5.0, "{}", s.p99_ms);
    assert!((s.max_ms - 1000.0).abs() < f64::EPSILON);
    // Past the largest Prometheus bucket (5 s) the digest still answers.
    timings.observe("slow", Duration::from_secs(12));
    assert!((timings.summary("slow").expect("observed").p99_ms - 12_000.0).abs() < 1.0);
}
