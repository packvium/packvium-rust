//!: under `lowest_cost` the box that seats the most pieces is not always the cheapest
//! plan. The greedy plan is built both ways -- pieces seated, then projected cost -- and the
//! cheaper kept, as the Python reference does. The lattice stands down for such requests.

use packvium_core::pack_json;
use serde_json::{Value, json};

fn request(profile: &str, cheap_cost: u64) -> String {
    json!({
        "units": { "length": "mm" },
        "configuration": { "solver_profile": profile, "objective": "lowest_cost",
                           "time_limit_ms": 60000,
                           "effort_budget": { "max_candidates_evaluated": 1000000 } },
        "items": [{ "id": "cube", "quantity": 8,
                    "dimensions": { "length": "100", "width": "100", "height": "100" } }],
        "containers": [
            { "id": "dear", "cost_minor": 1000,
              "inner_dimensions": { "length": "200", "width": "200", "height": "200" } },
            { "id": "cheap", "cost_minor": cheap_cost,
              "inner_dimensions": { "length": "200", "width": "200", "height": "100" } }
        ]
    })
    .to_string()
}

fn container_types(answer: &str) -> Vec<String> {
    let result: Value = serde_json::from_str(answer).expect("a result document");
    assert_eq!(result["unpacked_items"], json!([]));
    result["containers"]
        .as_array()
        .expect("containers")
        .iter()
        .map(|container| {
            container["container_type"]
                .as_str()
                .expect("a type")
                .to_owned()
        })
        .collect()
}

#[test]
fn lowest_cost_opens_two_cheap_boxes_rather_than_one_dear_one() {
    for profile in ["fast", "balanced", "quality"] {
        let answer = pack_json(&request(profile, 100)).expect("packs");
        assert_eq!(container_types(&answer), ["cheap", "cheap"], "{profile}");
    }
}

#[test]
fn same_priced_types_keep_the_one_plan_the_pieces_choose() {
    let answer = pack_json(&request("balanced", 1000)).expect("packs");
    assert_eq!(container_types(&answer), ["dear"]);
}

#[test]
fn a_cheaper_plan_a_budget_leaves_unfinished_is_never_dropped_in_silence() {
    for (profile, solver, budgets) in [
        ("fast", "extreme_points", 8..200),
        ("exact_small", "exact_small", 1..800),
    ] {
        let mut request: Value = serde_json::from_str(&request(profile, 100)).expect("a request");
        request["configuration"]["solvers"] = json!([solver]);
        request["configuration"]["exact_item_limit"] = json!(8);
        let mut found = [false; 2];
        for budget in budgets {
            request["configuration"]["effort_budget"] =
                json!({ "max_candidates_evaluated": budget });
            let answer = pack_json(&request.to_string()).expect("packs");
            let result: Value = serde_json::from_str(&answer).expect("a result document");
            let cheapest = result["unpacked_items"] == json!([])
                && container_types(&answer) == ["cheap", "cheap"];
            assert!(
                cheapest || result["termination"]["any_start_truncated"] == json!(true),
                "{solver} max_candidates_evaluated={budget}"
            );
            found[usize::from(cheapest)] = true;
        }
        assert_eq!(found, [true, true], "{solver}");
    }
}
