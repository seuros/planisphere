//! Admission control for tile queries: how many run at once, and who waits.
//!
//! A map view asks for 20–40 tiles at once and `MapLibre` does not retry a refused tile,
//! so bursts must wait rather than bounce. Two control loops from shed-machines decide:
//!
//! - **AIMD** moves the concurrency limit: up by one when a saturated query succeeds,
//!   down to three quarters on overload (pool wait timeout, statement timeout, lost
//!   connection). Latency itself is no signal here: layers legitimately differ a
//!   hundredfold, so a latency-based controller would read a slow layer as a queue.
//! - **`CoDel`** watches how long queries waited for a slot. A burst passes; a queue that
//!   stays above target for a whole interval starts shedding (503 with Retry-After).
//!   Nothing waits longer than `max_wait`.

use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use shed_machines::{Aimd, Bounds, Codel, Controller, Sample, Verdict};
use tokio::sync::Notify;

/// `AppError::Unavailable` reason for a refused tile query (503 with Retry-After).
pub const SHED_REASON: &str = "tile queue backed up";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("tile queue has been backed up too long")]
    Shed,
    #[error("no tile query slot within the maximum wait")]
    Timeout,
}

#[derive(Debug)]
struct State {
    control: Aimd,
    codel: Codel,
    in_flight: u32,
}

#[derive(Debug)]
pub struct Admission {
    state: Mutex<State>,
    released: Notify,
    epoch: Instant,
    max_wait: Duration,
    shed: AtomicU64,
}

/// Admission state for `/status`, MCP and metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct AdmissionStatus {
    pub limit: u32,
    pub in_flight: u32,
    pub shed: u64,
}

impl Admission {
    /// `initial` and `ceiling` bound the concurrency limit; `target`/`interval` are
    /// `CoDel`'s; `max_wait` caps any one wait.
    pub fn new(
        initial: u32,
        ceiling: u32,
        target: Duration,
        interval: Duration,
        max_wait: Duration,
    ) -> Self {
        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        let ceiling = ceiling.max(1);
        Self {
            state: Mutex::new(State {
                control: Aimd::new(Bounds::new(1, ceiling), initial.clamp(1, ceiling)),
                codel: Codel::new(ns(target), ns(interval)),
                in_flight: 0,
            }),
            released: Notify::new(),
            epoch: Instant::now(),
            max_wait,
            shed: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now_ns(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Wait for a slot, or be refused.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the wakeup must be registered before the lock is released"
    )]
    pub async fn acquire(&self) -> Result<Permit<'_>, Refused> {
        let enqueued = Instant::now();
        loop {
            let mut released = pin!(self.released.notified());
            {
                let mut state = self.lock();
                if state.in_flight < state.control.limit() {
                    let sojourn = u64::try_from(enqueued.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    if state.codel.admit(sojourn, self.now_ns()) == Verdict::Shed {
                        drop(state);
                        self.shed.fetch_add(1, Ordering::Relaxed);
                        // The slot is still free: pass on the wakeup that brought us here,
                        // or the next waiter sleeps until its timeout.
                        self.released.notify_one();
                        return Err(Refused::Shed);
                    }
                    state.in_flight += 1;
                    let in_flight = state.in_flight;
                    return Ok(Permit {
                        admission: self,
                        started: Instant::now(),
                        in_flight,
                        finished: false,
                    });
                }
                // Registered before the lock is released, so no release goes unnoticed.
                released.as_mut().enable();
            }
            let Some(remaining) =
                self.max_wait.checked_sub(enqueued.elapsed()).filter(|r| !r.is_zero())
            else {
                self.shed.fetch_add(1, Ordering::Relaxed);
                return Err(Refused::Timeout);
            };
            let _ = tokio::time::timeout(remaining, released).await;
        }
    }

    fn release(&self, sample: Option<Sample>) {
        let grew = {
            let mut state = self.lock();
            let before = state.control.limit();
            if let Some(sample) = sample {
                state.control.observe(sample);
            }
            state.in_flight = state.in_flight.saturating_sub(1);
            state.control.limit() > before
        };
        self.released.notify_one();
        if grew {
            // The extra slot is free now too.
            self.released.notify_one();
        }
    }

    pub fn status(&self) -> AdmissionStatus {
        let state = self.lock();
        AdmissionStatus {
            limit: state.control.limit(),
            in_flight: state.in_flight,
            shed: self.shed.load(Ordering::Relaxed),
        }
    }
}

/// A running tile query's slot. [`Permit::finish`] reports how it went; dropping it
/// unfinished (a cancelled request) frees the slot without teaching the controller.
#[derive(Debug)]
pub struct Permit<'a> {
    admission: &'a Admission,
    started: Instant,
    in_flight: u32,
    finished: bool,
}

impl Permit<'_> {
    pub fn finish(mut self, overloaded: bool) {
        let rtt = u64::try_from(self.started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let sample = if overloaded {
            Sample::overload(rtt, self.in_flight)
        } else {
            Sample::ok(rtt, self.in_flight)
        };
        self.finished = true;
        self.admission.release(Some(sample));
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.admission.release(None);
        }
    }
}

#[cfg(test)]
mod tests;
