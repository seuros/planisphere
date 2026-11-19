//! Fault injection for hardening, compiled only into `chaos` debug builds. Experiments armed
//! per layer (MCP `chaos_arm`) make its tile queries fail, stall or return garbage. They run
//! inside the admission gate and the circuit breaker, which react as they would to a real
//! fault: a failure counts toward tripping the breaker and cuts the concurrency limit, a
//! stall holds its query slot so waits build up and `CoDel` sheds.
//!
//! Every experiment expires. A garbled tile is cached like a real one until it is evicted
//! or the catalog reloads.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};
use std::time::{Duration, Instant};

use rogue_machines::{Decision, Draw, EXPERIMENTS, Experiment, PER_MILLION, Rogue, Slot};
pub use rogue_machines::{Fault, Fraction};
use serde::Serialize;

/// The body a [`Fault::Garble`] serves instead of the tile.
pub const GARBLED: &[u8] = b"rogue-machines: garbled tile";

#[cfg(not(debug_assertions))]
compile_error!("the chaos feature injects faults into tile queries: debug builds only");

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("chaos holds live experiments for at most {EXPERIMENTS} layers")]
pub struct ChaosFull;

/// What a tile query does instead of, or before, running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Run,
    Fail,
    Garble,
}

#[derive(Debug, Default)]
struct Lab {
    rogue: Rogue,
    slots: HashMap<String, Slot>,
}

#[derive(Debug)]
pub struct Chaos {
    lab: RwLock<Lab>,
    epoch: Instant,
    draws: AtomicU64,
}

/// A live experiment, for `chaos_status`.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct Armed {
    pub layer: String,
    /// `raise`, `delay` or `garble`.
    pub fault: &'static str,
    /// Extra time before the query runs, for `delay`.
    pub delay_ms: Option<u64>,
    /// Share of the layer's tile queries it reaches.
    pub percent: f64,
    pub expires_in_ms: u64,
}

impl Default for Chaos {
    fn default() -> Self {
        Self { lab: RwLock::default(), epoch: Instant::now(), draws: AtomicU64::new(0) }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl Chaos {
    fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    /// A draw below `PER_MILLION`: splitmix64 over a counter, enough to spread faults.
    fn draw(&self) -> Option<Draw> {
        let mut z = self.draws.fetch_add(1, Ordering::Relaxed).wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        Draw::new(u32::try_from((z ^ (z >> 31)) % u64::from(PER_MILLION)).ok()?)
    }

    /// Make `fraction` of `layer`'s tile queries suffer `fault` for the next `duration`,
    /// replacing any experiment already on that layer.
    pub fn arm(
        &self,
        layer: &str,
        fault: Fault,
        fraction: Fraction,
        duration: Duration,
    ) -> Result<(), ChaosFull> {
        let now = self.now();
        let mut lab = self.lab.write().unwrap_or_else(PoisonError::into_inner);
        let Lab { rogue, slots } = &mut *lab;
        let slot = if let Some(&slot) = slots.get(layer) {
            slot
        } else {
            slots.retain(|_, slot| rogue.active(*slot, now).is_some());
            (0..EXPERIMENTS)
                .filter_map(Slot::new)
                .find(|slot| !slots.values().any(|used| used == slot))
                .ok_or(ChaosFull)?
        };
        slots.insert(layer.to_owned(), slot);
        rogue.arm(slot, Experiment::new(fault, fraction, now.saturating_add(duration)));
        drop(lab);
        Ok(())
    }

    /// End `layer`'s experiment, or every one; returns how many were live.
    pub fn disarm(&self, layer: Option<&str>) -> usize {
        let now = self.now();
        let mut lab = self.lab.write().unwrap_or_else(PoisonError::into_inner);
        let Lab { rogue, slots } = &mut *lab;
        let ended = slots
            .iter()
            .filter(|(name, slot)| {
                layer.is_none_or(|l| l == name.as_str()) && rogue.active(**slot, now).is_some()
            })
            .count();
        if let Some(layer) = layer {
            if let Some(slot) = slots.remove(layer) {
                rogue.disarm(slot);
            }
        } else {
            slots.clear();
            rogue.disarm_all();
        }
        drop(lab);
        ended
    }

    /// Run before `layer`'s tile query: waits out a delay, or says to fail or garble.
    pub async fn before_query(&self, layer: &str) -> Outcome {
        let decision = {
            let lab = self.lab.read().unwrap_or_else(PoisonError::into_inner);
            if !lab.rogue.any_armed() {
                return Outcome::Run;
            }
            let Some(&slot) = lab.slots.get(layer) else {
                return Outcome::Run;
            };
            // The modulo keeps every draw in range.
            let Some(draw) = self.draw() else { return Outcome::Run };
            lab.rogue.decide(slot, self.now(), draw)
        };
        match decision {
            Decision::Pass => Outcome::Run,
            Decision::Inject(Fault::Raise) => Outcome::Fail,
            Decision::Inject(Fault::Garble) => Outcome::Garble,
            Decision::Inject(Fault::Delay(delay)) => {
                tokio::time::sleep(delay).await;
                Outcome::Run
            }
        }
    }

    /// Live experiments, by layer.
    pub fn report(&self) -> Vec<Armed> {
        let now = self.now();
        let lab = self.lab.read().unwrap_or_else(PoisonError::into_inner);
        let mut armed: Vec<Armed> = lab
            .slots
            .iter()
            .filter_map(|(layer, &slot)| {
                let experiment = lab.rogue.active(slot, now)?;
                let (fault, delay_ms) = match experiment.fault {
                    Fault::Raise => ("raise", None),
                    Fault::Delay(delay) => ("delay", Some(millis(delay))),
                    Fault::Garble => ("garble", None),
                };
                Some(Armed {
                    layer: layer.clone(),
                    fault,
                    delay_ms,
                    percent: f64::from(experiment.fraction.millionths()) / 10_000.0,
                    expires_in_ms: millis(experiment.expires_at.saturating_sub(now)),
                })
            })
            .collect();
        drop(lab);
        armed.sort_by(|a, b| a.layer.cmp(&b.layer));
        armed
    }
}

#[cfg(test)]
mod tests;
