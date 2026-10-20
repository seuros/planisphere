//! `diagnose_layer`: a behavior-tree tool over the plain tools. It describes the layer,
//! probes the tile at the centre of its bounds at min, middle and max zoom in parallel, then
//! asks the client's model for an assessment when the client supports sampling.
//! Each step goes through the session's own tool calls, so the circuit breaker and
//! visibility apply exactly as if the client had called them one by one.

use std::time::Duration;

use mcp_host::bt::{BuildError, Call, Node, Sample, Step, Threshold, TreeTool};
use serde_json::{Value, json};

use crate::render::{Crs, HALF_WORLD};

#[derive(Debug, Clone, Copy)]
enum Depth {
    Min,
    Mid,
    Max,
}

pub fn tool() -> Result<TreeTool, BuildError> {
    let probe = |depth: Depth, key: &'static str| -> Node<_> {
        // A failing probe is part of the diagnosis, not a reason to stop.
        Node::from(
            Step::from(
                Call::new("probe_tile")
                    .args_from(move |board| probe_args(board, depth))
                    .store_as(key),
            )
            .with_id(key),
        )
        .force_success()
    };
    let root = Node::sequence([
        Step::from(
            Call::new("describe_layer")
                .args_from(|board| json!({ "layer": board["input"]["layer"] }))
                .store_as("layer"),
        )
        .with_id("layer")
        .into(),
        Node::parallel(
            [
                probe(Depth::Min, "probe_min"),
                probe(Depth::Mid, "probe_mid"),
                probe(Depth::Max, "probe_max"),
            ],
            Threshold::All,
            Threshold::Count(1),
        ),
        // Optional: clients without sampling still get the steps above.
        Node::from(
            Step::from(
                Sample::prompt_from(assessment_prompt)
                    .with_system("You review PostGIS vector tile functions. Be concrete and brief.")
                    .with_max_tokens(400)
                    .store_as("assessment"),
            )
            .with_id("assessment"),
        )
        .force_success(),
    ])
    .timeout(Duration::from_secs(90));

    Ok(TreeTool::new("diagnose_layer", root)?
        .with_description(
            "Diagnose one tile layer: its metadata and SQL, tile size and database time at its \
             minimum, middle and maximum zoom, and (if the client supports sampling) a model \
             assessment of the function.",
        )
        .with_input_schema(json!({
            "type": "object",
            "properties": { "layer": { "type": "string", "description": "Layer id from list_layers" } },
            "required": ["layer"],
        })))
}

/// `probe_tile` arguments for the tile covering the centre of the layer's bounds.
fn probe_args(board: &Value, depth: Depth) -> Value {
    let layer = &board["layer"];
    let zoom = |key: &str| u8::try_from(layer[key].as_u64().unwrap_or(0).min(24)).unwrap_or(0);
    let (min, max) = (zoom("minzoom"), zoom("maxzoom").max(zoom("minzoom")));
    let z = match depth {
        Depth::Min => min,
        Depth::Mid => min + (max - min) / 2,
        Depth::Max => max,
    };
    let bound = |i: usize, default: f64| layer["bounds"][i].as_f64().unwrap_or(default);
    let lon = bound(0, -180.0).midpoint(bound(2, 180.0));
    let lat = bound(1, -85.0).midpoint(bound(3, 85.0));
    let (x, y) = tile_at(lon, lat, z);
    json!({ "layer": board["input"]["layer"], "z": z, "x": x, "y": y })
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0..2^z")]
fn tile_at(lon: f64, lat: f64, z: u8) -> (u32, u32) {
    let (mx, my) = Crs::LonLat.crs_to_mercator(lon, lat);
    let n = f64::from(1u32 << z);
    let span = 2.0 * HALF_WORLD / n;
    let clamp = |v: f64| v.floor().clamp(0.0, n - 1.0) as u32;
    (clamp((mx + HALF_WORLD) / span), clamp((HALF_WORLD - my) / span))
}

fn assessment_prompt(board: &Value) -> String {
    let probe = |key: &str| {
        let p = &board[key];
        if p.is_null() {
            "failed".to_owned()
        } else {
            format!(
                "tile {} → {} bytes in {:.1} ms",
                p["tile"],
                p["bytes"],
                p["db_ms"].as_f64().unwrap_or(0.0)
            )
        }
    };
    format!(
        "Layer {layer} (zoom {minz}–{maxz}).\nProbes: min {min}; mid {mid}; max {max}.\n\
         Function source:\n{source}\n\n\
         Point out index use, low-zoom cost, missing simplification or feature limits, and \
         anything that will not scale. Three bullet points at most.",
        layer = board["input"]["layer"],
        minz = board["layer"]["minzoom"],
        maxz = board["layer"]["maxzoom"],
        min = probe("probe_min"),
        mid = probe("probe_mid"),
        max = probe("probe_max"),
        source = board["layer"]["source"].as_str().unwrap_or("(unavailable)"),
    )
}

#[cfg(test)]
mod tests;
