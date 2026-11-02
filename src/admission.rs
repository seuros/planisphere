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
//!
//! Waiters are served first come, first served (a fair semaphore): a new request never
//! takes a slot ahead of one already waiting, so every admitted query reports the wait
//! the queue really imposed and `CoDel` sees a standing queue for what it is.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use shed_machines::{Aimd, Bounds, Codel, Controller, Sample, Verdict};
use tokio::sync::Semaphore;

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
    /// Slots still to withhold after the limit dropped below what was handed out:
    /// `slots.available_permits() + in_flight - debt == limit`.
    debt: u32,
}

#[derive(Debug)]
pub struct Admission {
    state: Mutex<State>,
    slots: Semaphore,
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
        let initial = initial.clamp(1, ceiling);
        Self {
            state: Mutex::new(State {
                control: Aimd::new(Bounds::new(1, ceiling), initial),
                codel: Codel::new(ns(target), ns(interval)),
                in_flight: 0,
                debt: 0,
            }),
            slots: Semaphore::new(initial as usize),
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
    pub async fn acquire(&self) -> Result<Permit<'_>, Refused> {
        let enqueued = Instant::now();
        let Ok(Ok(slot)) = tokio::time::timeout(self.max_wait, self.slots.acquire()).await else {
            self.shed.fetch_add(1, Ordering::Relaxed);
            return Err(Refused::Timeout);
        };
        let sojourn = u64::try_from(enqueued.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let mut state = self.lock();
        if state.codel.admit(sojourn, self.now_ns()) == Verdict::Shed {
            drop(state);
            // Dropping the slot hands it straight to the next waiter.
            drop(slot);
            self.shed.fetch_add(1, Ordering::Relaxed);
            return Err(Refused::Shed);
        }
        slot.forget();
        state.in_flight += 1;
        let in_flight = state.in_flight;
        drop(state);
        Ok(Permit { admission: self, started: Instant::now(), in_flight, finished: false })
    }

    /// Return a finished query's slot, adjusted by however the limit moved.
    fn release(&self, sample: Option<Sample>) {
        let mut state = self.lock();
        let before = state.control.limit();
        if let Some(sample) = sample {
            state.control.observe(sample);
        }
        state.in_flight = state.in_flight.saturating_sub(1);
        let net = 1 + i64::from(state.control.limit()) - i64::from(before);
        let freed = if net < 0 {
            state.debt += u32::try_from(-net).unwrap_or(u32::MAX);
            0
        } else {
            let net = u32::try_from(net).unwrap_or(u32::MAX);
            let paid = net.min(state.debt);
            state.debt -= paid;
            net - paid
        };
        drop(state);
        if freed > 0 {
            self.slots.add_permits(freed as usize);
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
