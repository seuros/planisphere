//! Tests for [`chaos`](super).

use super::*;

const MINUTE: Duration = Duration::from_mins(1);

#[tokio::test]
async fn disarmed_runs_every_query() {
    let chaos = Chaos::default();
    assert_eq!(chaos.before_query("cities").await, Outcome::Run);
    assert_eq!(chaos.report(), Vec::new());
}

#[tokio::test]
async fn an_armed_layer_fails_and_its_neighbours_run() {
    let chaos = Chaos::default();
    chaos.arm("cities", Fault::Raise, Fraction::ALL, MINUTE).expect("slot");
    assert_eq!(chaos.before_query("cities").await, Outcome::Fail);
    assert_eq!(chaos.before_query("streets").await, Outcome::Run);
}

#[tokio::test]
async fn a_share_reaches_about_that_many_queries() {
    let chaos = Chaos::default();
    chaos
        .arm("cities", Fault::Garble, Fraction::new(250_000).expect("share"), MINUTE)
        .expect("slot");
    let mut garbled = 0;
    for _ in 0..4000 {
        if chaos.before_query("cities").await == Outcome::Garble {
            garbled += 1;
        }
    }
    assert!((800..1200).contains(&garbled), "{garbled} of 4000 at 25%");
}

#[tokio::test]
async fn a_delay_waits_then_runs() {
    let chaos = Chaos::default();
    let delay = Duration::from_millis(30);
    chaos.arm("cities", Fault::Delay { ns: nanos(delay) }, Fraction::ALL, MINUTE).expect("slot");
    let started = Instant::now();
    assert_eq!(chaos.before_query("cities").await, Outcome::Run);
    assert!(started.elapsed() >= delay);
}

#[tokio::test]
async fn an_experiment_expires() {
    let chaos = Chaos::default();
    chaos.arm("cities", Fault::Raise, Fraction::ALL, Duration::from_millis(20)).expect("slot");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(chaos.before_query("cities").await, Outcome::Run);
    assert_eq!(chaos.report(), Vec::new());
}

#[test]
fn rearming_a_layer_replaces_its_experiment() {
    let chaos = Chaos::default();
    chaos.arm("cities", Fault::Raise, Fraction::ALL, MINUTE).expect("slot");
    chaos
        .arm(
            "cities",
            Fault::Delay { ns: 5_000_000 },
            Fraction::new(500_000).expect("share"),
            MINUTE,
        )
        .expect("slot");
    let report = chaos.report();
    assert_eq!(report.len(), 1);
    assert_eq!((report[0].fault, report[0].delay_ms), ("delay", Some(5)));
    assert!((report[0].percent - 50.0).abs() < f64::EPSILON);
}

#[test]
fn slots_run_out_then_free_up_on_disarm() {
    let chaos = Chaos::default();
    for i in 0..EXPERIMENTS {
        chaos.arm(&format!("layer{i}"), Fault::Raise, Fraction::ALL, MINUTE).expect("slot");
    }
    assert_eq!(chaos.arm("one_more", Fault::Raise, Fraction::ALL, MINUTE), Err(ChaosFull));
    assert_eq!(chaos.disarm(Some("layer0")), 1);
    chaos.arm("one_more", Fault::Raise, Fraction::ALL, MINUTE).expect("freed slot");
    assert_eq!(chaos.disarm(None), EXPERIMENTS);
    assert_eq!(chaos.report(), Vec::new());
}

#[test]
fn expired_experiments_give_their_slots_back() {
    let chaos = Chaos::default();
    for i in 0..EXPERIMENTS {
        chaos.arm(&format!("layer{i}"), Fault::Raise, Fraction::ALL, Duration::ZERO).expect("slot");
    }
    chaos.arm("fresh", Fault::Raise, Fraction::ALL, MINUTE).expect("expired slots are reused");
}
