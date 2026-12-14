//! Stacking groups: which kinds of goods may rest directly on which.
//!
//!     cargo run --example stacking_groups
//!
//! `stackable: false` says nothing may stand on an item. `max_top_load` says how much. A
//! warehouse rule is often a third kind: "a pallet of tins may carry tins or cartons, but
//! never a chemical drum". That is a rule about classes, not about weight.
//!
//! An item names its class in `stacking_group`. An item whose `accepts_stacking_groups` is
//! not empty carries only the classes it lists, on its own top face. Anything else is
//! refused there, and so is an item with no class at all. An empty list means no rule.
//!
//! The rule is checked per contact, not down the whole stack. What rests on the carton
//! above a pallet is the carton's business, not the pallet's.

use serde_json::{Value, json};

/// Counted work bounds the search, so the answer is the same on every host; the time limit
/// is only a safety fuse.
fn configuration() -> Value {
    json!({
        "time_limit_ms": 60000,
        // Full support, so nothing may perch half on a pallet and half on air.
        "minimum_support_ratio": 1,
        "effort_budget": {
            "max_candidates_evaluated": 1000000,
            "max_placement_attempts": 1000000,
            "max_search_nodes": 1000000
        }
    })
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// One bay of a rack: three floor positions, room for two levels.
fn bay() -> Value {
    json!([{ "id": "bay", "quantity": 1,
             "inner_dimensions": { "length": "320", "width": "100", "height": "210" } }])
}

/// The goods. `rule` is merged into the pallet, so both runs ship the same load.
fn goods(rule: Value) -> Value {
    let mut pallet = json!({ "id": "pallet", "quantity": 2, "weight": "40 kg",
        "stacking_group": "tins", "allowed_rotations": ["LWH"],
        "dimensions": { "length": "100", "width": "100", "height": "110" } });
    if let (Some(target), Some(extra)) = (pallet.as_object_mut(), rule.as_object()) {
        target.extend(extra.clone());
    }
    json!([
        pallet,
        // Cartons and drums carry nothing themselves, so only the pallet's rule matters.
        // Every item stays upright, so a pallet cannot be tipped over to dodge the rule.
        { "id": "carton", "quantity": 2, "weight": "10 kg", "stacking_group": "cartons",
          "stackable": false, "allowed_rotations": ["LWH"],
          "dimensions": { "length": "100", "width": "100", "height": "90" } },
        { "id": "drum", "quantity": 2, "weight": "20 kg", "stacking_group": "chemicals",
          "stackable": false, "allowed_rotations": ["LWH"],
          "dimensions": { "length": "100", "width": "100", "height": "100" } }
    ])
}

/// What stands on the floor and what stands on top of it, in floor order.
fn print_stacks(result: &Value) {
    for container in list(&result["containers"]) {
        let placements = list(&container["placements"]);
        let mut floor: Vec<&Value> = placements
            .iter()
            .filter(|placement| placement["position"]["z"]["ticks"] == 0)
            .collect();
        floor.sort_by_key(|placement| placement["position"]["x"]["ticks"].as_i64());
        for base in floor {
            let x = &base["position"]["x"]["ticks"];
            let above = placements
                .iter()
                .find(|placement| {
                    &placement["position"]["x"]["ticks"] == x
                        && placement["position"]["z"]["ticks"] != 0
                })
                .map_or("nothing", |placement| text(&placement["item_type"]));
            println!(
                "      at x = {:>3} mm: {:<7} carrying {above}",
                text(&base["position"]["x"]["value"]),
                text(&base["item_type"])
            );
        }
    }
    for unpacked in list(&result["unpacked_items"]) {
        println!(
            "      left out: {} -- {}",
            text(&unpacked["item_id"]),
            text(&unpacked["reason"])
        );
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for (label, rule) in [
        ("without the rule", json!({})),
        (
            "pallets carry only tins and cartons",
            json!({ "accepts_stacking_groups": ["tins", "cartons"] }),
        ),
    ] {
        let request = json!({
            "units": { "length": "mm" },
            "configuration": configuration(),
            "items": goods(rule),
            "containers": bay(),
        });
        let result: Value = serde_json::from_str(&packvium_core::pack_json(&request.to_string())?)?;
        println!("\n{label}");
        print_stacks(&result);
    }

    // The drum is not refused for its weight or its size. It is refused because of what
    // it is, and only where it would touch a pallet. A drum on the floor is fine.
    println!("\n  The bay holds five of the six either way. The rule decides which one stays");
    println!("  behind: the drums come off the pallets and the cartons go on. The last drum");
    println!("  has nowhere to stand, since the pallets refuse it and a carton carries nothing.");
    Ok(())
}
