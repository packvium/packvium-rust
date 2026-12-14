//! Policy: business rules carried in the request, versioned and cited.
//!
//!     cargo run --example policy
//!
//! `incompatible_tags` and `eligible_container_tags` are rules written onto each item. A
//! shipping desk rarely thinks that way. It has a rulebook: "hazmat never travels with
//! food", "frozen goods go in a reefer", "at Seattle, hazmat ships only in a vented tote".
//! The `policy` block carries that rulebook beside the order, so it is the same in every
//! service that packs, and every refusal it causes names the rule and its version.
//!
//! A rule takes effect at `effective_at` (milliseconds since 1970) and is read as of
//! `policy.as_of`. Pass a fixed `as_of`, never the current time, so the same request
//! always reads the same rulebook. `applies_to` limits a rule to shipments whose facts
//! match `policy.shipment`: the facility, customer, carrier or service.

use serde_json::{Value, json};

/// 2024-01-01T00:00:00Z. Every rule below takes effect then, and the rulebook is read then.
const JANUARY_2024: i64 = 1_704_067_200_000;

/// Counted work bounds the search, so the answer is the same on every host; the time limit
/// is only a safety fuse.
fn configuration() -> Value {
    json!({
        "time_limit_ms": 60000,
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

/// `priority` decides which rule a refusal cites when several would prove it.
fn rule(id: &str, version: u32, priority: u32, body: Value) -> Value {
    let mut rule = json!({ "id": id, "version": version, "priority": priority,
                           "effective_at": JANUARY_2024 });
    if let (Some(target), Some(extra)) = (rule.as_object_mut(), body.as_object()) {
        target.extend(extra.clone());
    }
    rule
}

/// The rulebook, read for a shipment leaving `facility`.
fn policy(facility: &str) -> Value {
    json!({
        "as_of": JANUARY_2024,
        "shipment": { "facility": facility, "carrier": "acme" },
        "rules": [
            // Compiles to the same check as `incompatible_tags`, for every item at once.
            rule("hazmat-food-segregation", 3, 100,
                 json!({ "separate_tags": { "tag": "hazmat", "from_tag": "food" } })),
            // Compiles to the same check as `eligible_container_tags`.
            rule("cold-chain", 1, 50,
                 json!({ "require_container_tag": { "item_tag": "frozen",
                                                    "container_tag": "reefer" } })),
            // Only at Seattle. Elsewhere this rule does not take part at all.
            rule("sea1-vented-hazmat", 2, 20,
                 json!({ "applies_to": { "facility": "SEA1" },
                         "require_container_tag": { "item_tag": "hazmat",
                                                    "container_tag": "vented" } }))
        ]
    })
}

fn order() -> Value {
    let cube = json!({ "length": "200", "width": "200", "height": "200" });
    json!([
        { "id": "bleach", "quantity": 1, "weight": "2 kg", "tags": ["hazmat"],
          "dimensions": cube },
        { "id": "peas", "quantity": 1, "weight": "1 kg", "tags": ["food", "frozen"],
          "dimensions": cube },
        { "id": "flour", "quantity": 1, "weight": "1 kg", "tags": ["food"],
          "dimensions": cube }
    ])
}

/// Two kinds of tote, plenty of each. Neither is vented.
fn totes() -> Value {
    let inside = json!({ "length": "600", "width": "400", "height": "400" });
    json!([
        { "id": "tote", "cost_minor": 100, "inner_dimensions": inside },
        { "id": "reefer-tote", "cost_minor": 400, "tags": ["reefer"],
          "inner_dimensions": inside }
    ])
}

fn print_result(result: &Value) {
    for container in list(&result["containers"]) {
        let contents: Vec<&str> = list(&container["placements"])
            .iter()
            .map(|placement| text(&placement["item_type"]))
            .collect();
        println!("    {:<14} {}", text(&container["id"]), contents.join(", "));
    }
    for unpacked in list(&result["unpacked_items"]) {
        println!(
            "    left out: {} -- {}",
            text(&unpacked["item_id"]),
            text(&unpacked["reason"])
        );
        // A policy refusal says which rule, at which version, proved the item unplaceable.
        for detail in list(&unpacked["details"]) {
            println!("      {}", text(detail));
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for (label, rules) in [
        ("no policy", Value::Null),
        ("policy, shipped from LAX2", policy("LAX2")),
        ("policy, shipped from SEA1", policy("SEA1")),
    ] {
        let mut request = json!({
            "units": { "length": "mm" },
            "configuration": configuration(),
            "items": order(),
            "containers": totes(),
        });
        if !rules.is_null() {
            request["policy"] = rules;
        }
        let result: Value = serde_json::from_str(&packvium_core::pack_json(&request.to_string())?)?;
        println!("\n{label}");
        print_result(&result);
    }

    // Without a policy all three share the cheap tote. From LAX2 the bleach is kept away
    // from the food and the peas ride in a reefer. From SEA1 the Seattle rule joins in,
    // no tote on offer is vented, and the bleach stays behind with the rule that says so.
    println!("\n  The order and the totes never changed. Only the rulebook and the facility did.");
    Ok(())
}
