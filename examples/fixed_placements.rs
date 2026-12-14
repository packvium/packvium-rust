//! Fixed placements: pack around what is already loaded.
//!
//!     cargo run --example fixed_placements
//!
//! Loading rarely starts from an empty van. A fridge is already strapped in against the
//! door, or an operator has locked a pallet where it stands, and the next solve must work
//! around it rather than move it.
//!
//! `fixed_placements` says so. Each entry names an item type, a container type and
//! instance, a position and an orientation. Those are the fields a result placement
//! reports, so a placement from an earlier result can be fixed by quoting it, its
//! `placement_id` included. Fixed items are real: they carry weight, count against payload
//! and can support what is stacked on them. They come back unmoved, marked `"fixed": true`.
//!
//! revisions.rs builds a full audit trail on top of this; here it is the field on its own.

use packvium_core::PackError;
use serde_json::{Value, json};

/// Counted work decides where the search stops; the wall clock is only a safety fuse.
fn configuration() -> Value {
    json!({ "effort_budget": { "max_candidates_evaluated": 1000000 }, "time_limit_ms": 60000 })
}

fn van() -> Value {
    json!({ "id": "van", "quantity": 1, "max_payload": "400 kg",
            "inner_dimensions": { "length": "2400", "width": "1400", "height": "1900" } })
}

fn fridge() -> Value {
    json!({ "id": "fridge", "quantity": 1, "weight": "80 kg", "keep_upright": true,
            "dimensions": { "length": "700", "width": "700", "height": "1800" } })
}

fn boxes() -> Value {
    json!({ "id": "box", "quantity": 6, "weight": "12 kg",
            "dimensions": { "length": "500", "width": "400", "height": "400" } })
}

fn request(items: Value, fixed: Option<Value>) -> Value {
    let mut request = json!({ "units": { "length": "mm" }, "configuration": configuration(),
                              "items": items, "containers": [van()] });
    if let Some(fixed) = fixed {
        request["fixed_placements"] = fixed;
    }
    request
}

fn pack(request: &Value) -> Result<Value, PackError> {
    let text = packvium_core::pack_json(&request.to_string())?;
    Ok(serde_json::from_str(&text)?)
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn print(result: &Value) {
    println!("  status {}", text(&result["status"]));
    for container in list(&result["containers"]) {
        for placement in list(&container["placements"]) {
            let position = &placement["position"];
            let fixed = if placement["fixed"] == true {
                "   fixed"
            } else {
                ""
            };
            println!(
                "    {:<11} at ({}, {}, {}) mm{fixed}",
                text(&placement["item_id"]),
                text(&position["x"]["value"]),
                text(&position["y"]["value"]),
                text(&position["z"]["value"])
            );
        }
    }
}

/// A refused fixed set is an `Err`: the request is wrong, not the search.
fn print_refusal(outcome: Result<Value, PackError>) {
    match outcome {
        Err(PackError::InvalidRequest(error)) => {
            println!("  {} at {}", error.reason(), error.field());
            println!("  {error}");
        }
        Err(other) => println!("  unexpected refusal: {other}"),
        Ok(_) => println!("  unexpectedly accepted"),
    }
}

fn section(title: &str) {
    let rule = "=".repeat(78);
    println!("\n{rule}\n{title}\n{rule}");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // ---------------------------------------------------------------------------------
    section("1. The fridge is already in, in the far corner");

    // `container_instance` counts from 1: this is the first van, reported as `van#1`.
    let strapped_in = json!({
        "item_type": "fridge", "container_type": "van", "container_instance": 1,
        "position": { "x": "1700", "y": "700", "z": "0" }, "orientation": "LWH"
    });
    print(&pack(&request(
        json!([fridge(), boxes()]),
        Some(json!([strapped_in.clone()])),
    ))?);
    println!("\n  The six boxes are placed around it. The fridge is exactly where it was put,");
    println!("  and its 80 kg counts against the van's payload like any other item.");

    // ---------------------------------------------------------------------------------
    section("2. Lock half of an earlier plan, then add a late order");

    // Solve once, as a morning plan.
    let morning = pack(&request(json!([fridge(), boxes()]), None))?;
    let loaded: Vec<Value> = list(&morning["containers"][0]["placements"])
        .iter()
        .take(4)
        .cloned()
        .collect();
    println!(
        "  morning plan: {} placed; {} are on the van when a late order arrives",
        morning["summary"]["packed_item_count"],
        loaded.len()
    );

    // Every result placement carries a `placement_id`: the canonical JSON of its
    // container, position in ticks, item type and orientation. It names one placement in a
    // result, so it is the key to store a lock under or to match a plan step to a box.
    println!(
        "  first placement's id: {}",
        text(&loaded[0]["placement_id"])
    );

    // A result placement already has every field a fixed placement needs. Quote them, the
    // id too: the engine checks that the id is the one those fields spell.
    let locked: Vec<Value> = loaded
        .iter()
        .map(|placement| {
            let axis = |name: &str| {
                let coordinate = &placement["position"][name];
                json!({ "value": coordinate["value"], "unit": coordinate["unit"] })
            };
            json!({
                "item_type": placement["item_type"],
                "container_type": "van",
                "container_instance": 1,
                "position": { "x": axis("x"), "y": axis("y"), "z": axis("z") },
                "orientation": placement["orientation"],
                "placement_id": placement["placement_id"],
            })
        })
        .collect();
    let late_order = json!({ "id": "late-box", "quantity": 3, "weight": "8 kg",
                             "dimensions": { "length": "400", "width": "400", "height": "300" } });
    print(&pack(&request(
        json!([fridge(), boxes(), late_order]),
        Some(json!(locked.clone())),
    ))?);
    println!("\n  The four loaded items keep their places; everything else, including the late");
    println!("  order, is planned around them.");

    // ---------------------------------------------------------------------------------
    section("3. A fixed set that cannot hold is refused before any search");

    // A box claimed to stand where the fridge already is. The request is wrong, not the
    // search, so this is an error rather than an item left out.
    print_refusal(pack(&request(
        json!([fridge(), boxes()]),
        Some(json!([
            strapped_in,
            { "item_type": "box", "container_type": "van",
              "position": { "x": "1500", "y": "700", "z": "0" }, "orientation": "LWH" }
        ])),
    )));

    // ---------------------------------------------------------------------------------
    section("4. A placement id that names another placement is refused");

    // The id is not a free-form label. Copy the fridge's id onto a box and the entry
    // contradicts itself, so it is refused at the id, before any search.
    let fridge_id = locked
        .iter()
        .find(|entry| entry["item_type"] == "fridge")
        .map(|entry| entry["placement_id"].clone())
        .unwrap_or(Value::Null);
    let mislabelled: Vec<Value> = locked
        .into_iter()
        .map(|mut entry| {
            if entry["item_type"] == "box" {
                entry["placement_id"] = fridge_id.clone();
            }
            entry
        })
        .collect();
    print_refusal(pack(&request(
        json!([fridge(), boxes()]),
        Some(json!(mislabelled)),
    )));
    Ok(())
}
