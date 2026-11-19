//! Tests for [`chaos`](super) tools and the faults they arm.

use std::assert_matches;
use std::collections::BTreeMap;

use breaker_machines::State;

use super::*;
use crate::db::DbError;
use crate::layers::resolve;
use crate::layers::test_support::candidate;
use crate::server::AppError;

#[test]
fn delay_needs_a_bounded_duration() {
    assert_eq!(
        fault(FaultKind::Delay, Some(250)).ok(),
        Some(Fault::Delay(Duration::from_millis(250)))
    );
    assert_matches!(fault(FaultKind::Delay, None), Err(ToolError::InvalidArguments(_)));
    assert_matches!(fault(FaultKind::Delay, Some(0)), Err(ToolError::InvalidArguments(_)));
    assert_matches!(
        fault(FaultKind::Delay, Some(MAX_DELAY_MS + 1)),
        Err(ToolError::InvalidArguments(_))
    );
    assert_eq!(fault(FaultKind::Raise, Some(5)).ok(), Some(Fault::Raise));
}

#[test]
fn percent_maps_to_millionths() {
    assert_eq!(fraction(100.0).ok(), Some(Fraction::ALL));
    assert_eq!(fraction(12.5).ok().map(Fraction::millionths), Some(125_000));
    assert_eq!(fraction(0.0).ok(), Some(Fraction::NONE));
    for bad in [-1.0, 100.1, f64::NAN] {
        assert_matches!(fraction(bad), Err(ToolError::InvalidArguments(_)), "{bad}");
    }
}

#[tokio::test]
async fn injected_failures_open_the_circuit_without_a_database() {
    let layer = resolve([candidate("tiles", "cities", &["integer"; 3], None)]).pop().unwrap();
    let app = crate::server::test_support::app(vec![layer.clone()]);
    app.chaos.arm(&layer.id, Fault::Raise, Fraction::ALL, Duration::from_mins(1)).expect("slot");
    let query = BTreeMap::new();
    let mut errors = Vec::new();
    for x in 0..8 {
        errors.push(app.tile(&layer, (3, x, 0), &query, None).await.expect_err("injected"));
    }
    // Through the tile cache a shared failure arrives as Internal, still a 500.
    assert!(errors[0].to_string().contains(&DbError::Injected.to_string()), "{:?}", errors[0]);
    assert_matches!(
        errors.last(),
        Some(AppError::Unavailable { reason: "circuit open", .. }),
        "five injected failures open the circuit: {errors:?}"
    );
    assert_eq!(app.breaker.state(), State::Open);
}

#[tokio::test]
async fn a_garbled_tile_is_served_in_place_of_the_real_one() {
    let layer = resolve([candidate("tiles", "cities", &["integer"; 3], None)]).pop().unwrap();
    let app = crate::server::test_support::app(vec![layer.clone()]);
    app.chaos.arm(&layer.id, Fault::Garble, Fraction::ALL, Duration::from_mins(1)).expect("slot");
    let body = app.tile(&layer, (0, 0, 0), &BTreeMap::new(), None).await.expect("garbled");
    assert_eq!(&body[..], crate::chaos::GARBLED);
}
