//! MCP tools arming [`crate::chaos`] experiments, in `chaos` builds only.

use rama::telemetry::tracing;
use std::sync::Arc;
use std::time::Duration;

use mcp_host::prelude::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::chaos::{Armed, Fault, Fraction};
use crate::server::App;

/// The longest a delay may stall one tile query.
const MAX_DELAY_MS: u64 = 300_000;
/// The longest an experiment may run.
const MAX_SECONDS: u64 = 3600;

pub struct ChaosTools {
    pub app: Arc<App>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FaultKind {
    /// The query fails like a lost connection: counts toward tripping the breaker.
    Raise,
    /// The query runs `delay_ms` late, holding its slot.
    Delay,
    /// The query succeeds with a body that is not a tile.
    Garble,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ArmParams {
    /// Layer id as listed by `list_layers`.
    layer: String,
    fault: FaultKind,
    /// Share of the layer's tile queries it reaches, 0 to 100.
    #[schemars(range(min = 0.0, max = 100.0))]
    percent: f64,
    /// How long it runs before expiring by itself.
    #[schemars(range(min = 1, max = 3600))]
    seconds: u64,
    /// Required for `delay`: how late each reached query runs.
    #[schemars(range(min = 1, max = 300_000))]
    delay_ms: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DisarmParams {
    /// The layer whose experiment ends; omit to end all of them.
    layer: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ChaosStatus {
    armed: Vec<Armed>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Disarmed {
    /// How many live experiments ended.
    ended: usize,
    armed: Vec<Armed>,
}

fn fault(kind: FaultKind, delay_ms: Option<u64>) -> Result<Fault, ToolError> {
    match (kind, delay_ms) {
        (FaultKind::Raise, _) => Ok(Fault::Raise),
        (FaultKind::Garble, _) => Ok(Fault::Garble),
        (FaultKind::Delay, Some(ms @ 1..=MAX_DELAY_MS)) => {
            Ok(Fault::Delay(Duration::from_millis(ms)))
        }
        (FaultKind::Delay, _) => Err(ToolError::InvalidArguments(format!(
            "delay needs delay_ms between 1 and {MAX_DELAY_MS}"
        ))),
    }
}

fn fraction(percent: f64) -> Result<Fraction, ToolError> {
    let invalid = || ToolError::InvalidArguments("percent must be between 0 and 100".to_owned());
    if !(0.0..=100.0).contains(&percent) {
        return Err(invalid());
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0..=100 scaled to 0..=1_000_000"
    )]
    let millionths = (percent * 10_000.0).round() as u32;
    Fraction::new(millionths).ok_or_else(invalid)
}

#[mcp_router]
impl ChaosTools {
    #[mcp_tool(name = "chaos_arm", destructive = true, output = "ChaosStatus")]
    /// Inject faults into one layer's tile queries for a while (hardening drills: watch the
    /// breaker, admission and clients react). Replaces the layer's current experiment.
    async fn chaos_arm(
        &self,
        _ctx: Ctx<'_>,
        params: Parameters<ArmParams>,
    ) -> Result<ChaosStatus, ToolError> {
        let ArmParams { layer, fault: kind, percent, seconds, delay_ms } = params.0;
        self.app
            .catalog
            .snapshot()
            .layer(&layer)
            .map_err(|e| ToolError::InvalidArguments(e.to_string()))?;
        if !(1..=MAX_SECONDS).contains(&seconds) {
            return Err(ToolError::InvalidArguments(format!(
                "seconds must be between 1 and {MAX_SECONDS}"
            )));
        }
        let fault = fault(kind, delay_ms)?;
        self.app
            .chaos
            .arm(&layer, fault, fraction(percent)?, Duration::from_secs(seconds))
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        tracing::warn!(layer, ?fault, percent, seconds, "chaos experiment armed");
        Ok(ChaosStatus { armed: self.app.chaos.report() })
    }

    #[mcp_tool(name = "chaos_disarm", idempotent = true, output = "Disarmed")]
    /// End one layer's fault-injection experiment, or all of them.
    async fn chaos_disarm(
        &self,
        _ctx: Ctx<'_>,
        params: Parameters<DisarmParams>,
    ) -> Result<Disarmed, ToolError> {
        let layer = params.0.layer;
        let ended = self.app.chaos.disarm(layer.as_deref());
        tracing::warn!(
            layer = layer.as_deref().unwrap_or("*"),
            ended,
            "chaos experiments disarmed"
        );
        Ok(Disarmed { ended, armed: self.app.chaos.report() })
    }

    #[mcp_tool(name = "chaos_status", read_only = true, idempotent = true, output = "ChaosStatus")]
    /// Live fault-injection experiments, by layer.
    async fn chaos_status(
        &self,
        _ctx: Ctx<'_>,
        _params: Parameters<crate::mcp::tools::NoParams>,
    ) -> Result<ChaosStatus, ToolError> {
        Ok(ChaosStatus { armed: self.app.chaos.report() })
    }
}

#[cfg(test)]
mod tests;
