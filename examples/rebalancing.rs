//! Even out the weight across pallets after packing.
//!
//! Run it:
//!
//!     cargo run -p packvium-core --example rebalancing
//!
//! The packer opens as few containers as it can and fills the first one tightly. For two
//! pallets on a forklift, that is the wrong shape of answer: one pallet near its weight limit
//! and one nearly empty, when two pallets of similar weight are safer to lift, wrap and stack.
//!
//! `rebalance_json` is a separate, opt-in step you run on a finished packing. It moves one item
//! at a time from the heaviest container to a lighter one, and keeps a move only when the item
//! has a real place in its new container and the whole packing still passes the independent
//! validator. It never adds a container, never drops an item, and stops when no single move
//! narrows the gap (or after `max_moves`). It is greedy, so the result is better, not
//! necessarily the most even split possible.

use packvium_core::{pack_json, rebalance_json, validate_json};
use serde_json::{Value, json};

/// The bound on moves; the other engines default to the same 64.
const MAX_MOVES: usize = 64;

/// Counted work, not a clock, decides the plan (see `reproducibility.rs`); the time limit is a
/// fuse far above what the solve needs.
fn pallet_request(items: Value) -> Value {
    json!({
        "units": { "length": "mm" },
        "output": { "weight_unit": "kg" },
        "configuration": {
            "solver_profile": "balanced",
            "time_limit_ms": 60000,
            "effort_budget": { "max_restarts": 8 }
        },
        "items": items,
        "containers": [
            { "id": "pallet", "tare_weight": "25 kg", "max_payload": "300 kg",
              "inner_dimensions": { "length": "1200", "width": "800", "height": "1000" } }
        ]
    })
}

fn paint() -> Value {
    json!({ "id": "paint-20l", "quantity": 16, "weight": "24 kg", "keep_upright": true,
            "dimensions": { "length": "300", "width": "300", "height": "380" } })
}

fn brushes() -> Value {
    json!({ "id": "brush-case", "quantity": 10, "weight": "3 kg",
            "dimensions": { "length": "400", "width": "300", "height": "200" } })
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// `pallet#1 294 kg (21 items)`: a container's id already carries its number.
fn weights(containers: &Value) -> String {
    list(containers)
        .iter()
        .map(|container| {
            let kilograms = container["payload_weight"]["value"]
                .as_str()
                .unwrap_or_default();
            format!(
                "{} {} kg ({} items)",
                container["id"].as_str().unwrap_or_default(),
                one_decimal(kilograms),
                list(&container["placements"]).len()
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A decimal to at most one place, without a trailing `.0`: "294", "29.5".
fn one_decimal(value: &str) -> String {
    let number: f64 = value.parse().unwrap_or_default();
    let text = format!("{number:.1}");
    text.strip_suffix(".0").unwrap_or(&text).to_owned()
}

fn section(title: &str) {
    let rule = "=".repeat(78);
    println!("\n{rule}\n{title}\n{rule}");
}

/// Pack, then rebalance, returning the packed result and the rebalance answer.
fn pack_and_rebalance(request: &Value) -> Result<(Value, Value), Box<dyn std::error::Error>> {
    let packed = pack_json(&request.to_string())?;
    let rebalanced = rebalance_json(&request.to_string(), &packed, MAX_MOVES)?;
    Ok((
        serde_json::from_str(&packed)?,
        serde_json::from_str(&rebalanced)?,
    ))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // ------------------------------------------------------------------------------------
    section("1. As packed: as few pallets as possible, the first one full");

    let request = pallet_request(json!([paint(), brushes()]));
    let (result, rebalanced) = pack_and_rebalance(&request)?;
    println!("  {}", weights(&result["containers"]));

    // ------------------------------------------------------------------------------------
    section("2. Rebalanced");

    for step in list(&rebalanced["moves"]) {
        println!(
            "  moved {} from {} to {}",
            step["item_id"].as_str().unwrap_or_default(),
            step["from_container_id"].as_str().unwrap_or_default(),
            step["to_container_id"].as_str().unwrap_or_default()
        );
    }
    println!("  {}", weights(&rebalanced["containers"]));

    // The request is what the validator checks the new packing against: every item that was
    // asked for must still be accounted for, exactly once. The rebalanced containers stand in
    // for the packed ones in the same result. That result's `score` was computed for the
    // packing before the moves and `rebalance_json` returns none, so the validator's
    // recomputed score is expected to differ; every other rule must hold.
    let mut moved = result.clone();
    moved["containers"] = rebalanced["containers"].clone();
    let issues: Vec<_> = validate_json(&request.to_string(), &moved.to_string())?
        .into_iter()
        .filter(|issue| issue.code != "score_mismatch")
        .collect();
    println!("  still a valid packing: {}", issues.is_empty());
    for issue in &issues {
        println!("    {}: {}", issue.code, issue.detail);
    }
    println!(
        "
  Heavy items move first, because each one narrows the gap most. The paint stays
  upright in its new place and nothing is left resting on a gap where a moved can
  used to be -- a move that would do that is rejected, not made."
    );

    // ------------------------------------------------------------------------------------
    section("3. When there is nothing to improve");

    let (_, unchanged) = pack_and_rebalance(&pallet_request(json!([brushes()])))?;
    println!(
        "  {}  improved: {}",
        weights(&unchanged["containers"]),
        unchanged["improved"]
    );
    println!(
        "
  One pallet has nothing to balance against, and the result says so rather than
  inventing a second pallet. The same holds when every candidate move would break a
  rule: `moves` is empty and the packing comes back as it was."
    );
    Ok(())
}
