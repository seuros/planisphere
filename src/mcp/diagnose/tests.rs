use super::*;

fn board(minzoom: u64, maxzoom: u64, bounds: [f64; 4]) -> Value {
    json!({
        "input": { "layer": "roads" },
        "layer": { "minzoom": minzoom, "maxzoom": maxzoom, "bounds": bounds, "source": "SELECT 1" },
    })
}

#[test]
fn probes_the_bounds_centre_at_three_depths() {
    // Paris-ish bounds, zoom 4..14.
    let b = board(4, 14, [2.2, 48.8, 2.5, 48.9]);
    let zxy = |d| {
        let a = probe_args(&b, d);
        (a["z"].as_u64().unwrap(), a["x"].as_u64().unwrap(), a["y"].as_u64().unwrap())
    };
    assert_eq!(zxy(Depth::Min), (4, 8, 5));
    assert_eq!(zxy(Depth::Mid).0, 9);
    assert_eq!(zxy(Depth::Max), (14, 8298, 5637), "checked against the slippy-map formula");
    assert_eq!(probe_args(&b, Depth::Min)["layer"], "roads");
}

#[test]
fn tolerates_missing_metadata() {
    let a = probe_args(&json!({ "input": { "layer": "x" } }), Depth::Max);
    assert_eq!((a["z"].as_u64(), a["x"].as_u64(), a["y"].as_u64()), (Some(0), Some(0), Some(0)));
    let inverted = probe_args(&board(9, 3, [0.0, 0.0, 1.0, 1.0]), Depth::Max);
    assert_eq!(inverted["z"], 9, "maxzoom below minzoom collapses to minzoom");
}

#[test]
fn prompt_reports_failed_probes() {
    let mut b = board(0, 2, [-180.0, -85.0, 180.0, 85.0]);
    b["probe_min"] = json!({ "tile": "0/0/0", "bytes": 120, "db_ms": 2.5 });
    let prompt = assessment_prompt(&b);
    assert!(prompt.contains("min tile \"0/0/0\" → 120 bytes in 2.5 ms"), "{prompt}");
    assert!(prompt.contains("mid failed") && prompt.contains("SELECT 1"));
}

#[test]
fn builds_a_valid_tree() {
    tool().expect("tree builds");
}
