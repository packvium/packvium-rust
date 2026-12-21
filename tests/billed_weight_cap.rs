//!: `max_containers` caps the boxes the billed-weight ceiling charges, end to end.
//!
//! Three 1,000 mm boxes bill past 2^63 - 1 weight ticks together (divisor 1, in mm and lb), so
//! the request that could open all three is refused at admission; with a limit of one or two it
//! is admitted, packs into one box, and is valid by the independent validator. The admission
//! rules themselves, with their boundaries, are pinned beside the code in `request_errors.rs`.

use packvium_core::{PackError, pack_json};
use serde_json::{Value, json};

fn request(objective: &str, limit: Value) -> Value {
    let side = |size: &str| json!({"length": size, "width": size, "height": size});
    let mut container = json!({"id": "box", "quantity": 3, "inner_dimensions": side("1000")});
    if objective == "lowest_landed_cost" {
        container["rate_table"] =
            json!({"weight_brackets_g": [1000, 500_000_000_000_u64], "prices_minor": [500, 900]});
    }
    json!({
        "items": [{"id": "cube", "quantity": 3, "weight": "1000", "dimensions": side("100")}],
        "containers": [container],
        "configuration": {"solver_profile": "fast", "objective": objective, "max_containers": limit,
                          "dimensional_weight_divisor": 1, "dimensional_weight_length_unit": "mm",
                          "dimensional_weight_weight_unit": "lb"}
    })
}

#[test]
fn a_limit_below_the_boxes_the_stock_could_open_is_admitted_and_packs_in_one_box() {
    for objective in ["shipping_cost", "lowest_landed_cost"] {
        for limit in [1, 2] {
            let answer = pack_json(&request(objective, json!(limit)).to_string())
                .unwrap_or_else(|error| panic!("{objective} with {limit}: {error}"));
            let result: Value = serde_json::from_str(&answer).expect("a result document");
            assert_eq!(
                result["containers"].as_array().map(Vec::len),
                Some(1),
                "{objective} {limit}"
            );
            if objective == "shipping_cost" {
                assert_eq!(result["score"][1].as_i64(), Some(3_628_738_960_000_000_000));
            }
        }
    }
}

#[test]
fn a_limit_that_lets_three_boxes_open_is_still_refused_before_any_search() {
    for objective in ["shipping_cost", "lowest_landed_cost"] {
        for limit in [json!(3), json!(5), Value::Null] {
            match pack_json(&request(objective, limit.clone()).to_string()) {
                Err(PackError::InvalidRequest(error)) => {
                    assert_eq!(
                        (error.reason(), error.field()),
                        ("above_maximum", "/containers")
                    );
                }
                other => panic!("{objective} with {limit}: {other:?}"),
            }
        }
    }
}
