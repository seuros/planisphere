//! Tests for [`hot`](super).

use super::*;

#[test]
fn the_most_requested_tiles_rise_to_the_top() {
    let hot = HotTiles::default();
    // A long tail of 2000 tiles seen once, and two tiles everyone wants.
    for i in 0..2000u32 {
        hot.record("cities", (12, i, i));
    }
    for _ in 0..500 {
        hot.record("cities", (0, 0, 0));
    }
    for _ in 0..300 {
        hot.record("hexbins", (3, 4, 2));
    }
    let report = hot.report(2);
    assert_eq!(report.sampled, 2800);
    let top: Vec<_> = report.tiles.iter().map(|t| (t.layer.as_str(), t.z, t.x, t.y)).collect();
    assert_eq!(top, [("cities", 0, 0, 0), ("hexbins", 3, 4, 2)]);
    let first = &report.tiles[0];
    assert!(first.count >= 500 && first.count - first.overestimate <= 500, "{first:?}");
}
