//! Tests for [`admission`](super).

use std::sync::Arc;

use super::*;

const MS: Duration = Duration::from_millis(1);

fn gate(
    initial: u32,
    ceiling: u32,
    target: Duration,
    interval: Duration,
    max_wait: Duration,
) -> Arc<Admission> {
    Arc::new(Admission::new(initial, ceiling, target, interval, max_wait).expect("valid gate"))
}

#[tokio::test]
async fn slots_within_the_limit_are_immediate() {
    let gate = gate(2, 8, 50 * MS, 500 * MS, 2000 * MS);
    let a = gate.acquire().await.expect("slot");
    let b = gate.acquire().await.expect("slot");
    assert_eq!(gate.status().in_flight, 2);
    drop(a);
    b.finish(false);
    assert_eq!(
        gate.status(),
        AdmissionStatus { limit: 3, in_flight: 0, shed: 0 },
        "b ran saturated: +1"
    );
}

#[tokio::test]
async fn a_burst_waits_for_a_slot() {
    let gate = gate(1, 1, 50 * MS, 500 * MS, 2000 * MS);
    let held = gate.acquire().await.expect("slot");
    let waiter = tokio::spawn({
        let gate = Arc::clone(&gate);
        async move { gate.acquire().await.map(|p| p.finish(false)).is_ok() }
    });
    tokio::time::sleep(20 * MS).await;
    assert!(!waiter.is_finished(), "waiting, not refused");
    held.finish(false);
    assert!(waiter.await.expect("task"), "admitted once the slot freed");
}

#[tokio::test]
async fn nobody_waits_past_the_maximum() {
    let gate = gate(1, 1, 50 * MS, 500 * MS, 30 * MS);
    let _held = gate.acquire().await.expect("slot");
    assert_eq!(gate.acquire().await.err(), Some(Refused::Timeout));
    assert_eq!(gate.status().shed, 1);
}

#[tokio::test]
async fn a_standing_queue_is_shed_then_recovers() {
    // One slot, target 2 ms over a 20 ms interval. Ten requests arrive together and each
    // admitted one holds the slot 10 ms, so every later one waits well past target.
    let gate = gate(1, 1, 2 * MS, 20 * MS, 2000 * MS);
    let started = Instant::now();
    let held = gate.acquire().await.expect("slot");
    let waiters: Vec<_> = (0..10)
        .map(|_| {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move {
                let permit = gate.acquire().await?;
                tokio::time::sleep(10 * MS).await;
                permit.finish(false);
                Ok::<_, Refused>(())
            })
        })
        .collect();
    tokio::time::sleep(10 * MS).await;
    held.finish(false);
    let mut verdicts = Vec::new();
    for waiter in waiters {
        verdicts.push(waiter.await.expect("task"));
    }
    assert!(verdicts.contains(&Err(Refused::Shed)), "{verdicts:?}");
    assert!(
        verdicts.iter().filter(|v| v.is_ok()).count() >= 2,
        "a burst still passes: {verdicts:?}"
    );
    // A shed waiter hands its wakeup on: nobody is left asleep until the 2 s maximum.
    assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
    // Once the backlog is gone, a request that does not wait is admitted again.
    assert!(gate.acquire().await.is_ok());
}

#[tokio::test]
async fn overload_cuts_the_limit_and_saturated_success_grows_it() {
    let gate = gate(8, 64, 50 * MS, 500 * MS, 2000 * MS);
    gate.acquire().await.expect("slot").finish(true);
    assert_eq!(gate.status().limit, 6, "three quarters of 8");
    // Not saturated (1 of 6 in flight): the limit holds.
    gate.acquire().await.expect("slot").finish(false);
    assert_eq!(gate.status().limit, 6);
}

#[tokio::test]
async fn a_newcomer_never_takes_a_slot_ahead_of_a_waiter() {
    let gate = gate(1, 1, 50 * MS, 500 * MS, 2000 * MS);
    let held = gate.acquire().await.expect("slot");
    let waiter = tokio::spawn({
        let gate = Arc::clone(&gate);
        async move { gate.acquire().await.map(|p| p.finish(false)).is_ok() }
    });
    tokio::time::sleep(10 * MS).await;
    held.finish(false);
    // The freed slot already belongs to the waiter; the newcomer queues behind it.
    let newcomer = gate.acquire().await.expect("slot after the waiter");
    assert!(waiter.is_finished(), "the waiter ran first");
    assert!(waiter.await.expect("task"));
    newcomer.finish(false);
}

#[tokio::test]
async fn a_cut_while_every_slot_is_busy_is_withheld_from_later_releases() {
    let gate = gate(4, 4, 50 * MS, 500 * MS, 30 * MS);
    let mut permits = Vec::new();
    for _ in 0..4 {
        permits.push(gate.acquire().await.expect("slot"));
    }
    permits.pop().expect("permit").finish(true);
    assert_eq!(gate.status(), AdmissionStatus { limit: 3, in_flight: 3, shed: 0 });
    // Three run, three allowed: the overloaded query's slot went back to the cut.
    assert_eq!(gate.acquire().await.err(), Some(Refused::Timeout));
    drop(permits.pop());
    let fourth = gate.acquire().await.expect("a released slot is handed on");
    assert_eq!(gate.status().in_flight, 3);
    drop(fourth);
    drop(permits);
    assert_eq!(gate.status().in_flight, 0);
}
