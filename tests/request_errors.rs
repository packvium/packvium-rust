//! A malformed request is refused as one structured error: a code, a reason from a closed
//! set, the JSON Pointer of the bad value, and the same message the other engines give.
//!
//! The cross-engine contract is `conformance/request_errors/run.py`, which compares every
//! case with the Python reference; this suite pins representative reasons from outside
//! through `pack_json`, and the boundaries of what is and is not wrapped.

use packvium_core::{
    Container, Dimensions, Item, Length, PackError, PackingConfig, PackingRequest, RequestError,
    Weight, pack_json, pack_request,
};
use serde_json::{Value, json};

fn base() -> Value {
    json!({
        "items": [{ "id": "cube", "quantity": 2, "weight": "1000",
                    "dimensions": { "length": "100", "width": "100", "height": "100" } }],
        "containers": [{ "id": "box", "quantity": 2,
                         "inner_dimensions": { "length": "200", "width": "100", "height": "200" } }],
        "configuration": { "solver_profile": "fast" }
    })
}

/// One change that breaks one rule of the base request.
type Edit = fn(&mut Value);

fn refused(request: &Value) -> RequestError {
    match pack_json(&request.to_string()) {
        Err(PackError::InvalidRequest(error)) => error,
        Err(other) => panic!("refused, but not as a request error: {other}"),
        Ok(_) => panic!("{request} was admitted"),
    }
}

fn outcome(error: &RequestError) -> (&str, &str, &str, String) {
    (
        error.code(),
        error.reason(),
        error.field(),
        error.to_string(),
    )
}

#[test]
fn the_base_request_is_admitted() {
    pack_json(&base().to_string()).expect("the base request packs");
}

#[test]
fn the_error_carries_code_reason_field_and_detail() {
    let mut request = base();
    request["items"][0]["quantity"] = json!(0);
    let error = refused(&request);
    assert_eq!(error.code(), "invalid_request");
    assert_eq!(error.reason(), "below_minimum");
    assert_eq!(error.field(), "/items/0/quantity");
    assert_eq!(error.detail(), "must be at least 1");
    assert_eq!(
        error.to_string(),
        "invalid_request: /items/0/quantity: must be at least 1"
    );
}

#[test]
fn a_request_that_is_not_an_object_names_no_field() {
    let error = refused(&json!([base()]));
    assert_eq!(
        outcome(&error),
        (
            "invalid_request",
            "wrong_type",
            "",
            "invalid_request: must be an object".to_owned()
        )
    );
}

#[test]
fn representative_reasons_name_the_value_at_fault() {
    let cases: Vec<(Edit, &str, &str, &str)> = vec![
        (
            |r| {
                r.as_object_mut().unwrap().remove("items");
            },
            "missing_field",
            "/items",
            "is required",
        ),
        (
            |r| r["units"] = json!({ "length": "furlong" }),
            "invalid_unit",
            "/units/length",
            r#"has an unknown unit "furlong""#,
        ),
        (
            |r| r["containers"][0]["inner_dimensions"]["width"] = json!("-1"),
            "negative_measure",
            "/containers/0/inner_dimensions/width",
            "cannot be negative",
        ),
        (
            |r| r["items"][0]["dimensions"]["length"] = json!(10.5),
            "wrong_type",
            "/items/0/dimensions/length",
            "must be a measure",
        ),
        (
            |r| {
                r["configuration"]["top_k"] = json!(2);
                r["configuration"]["profile"] = json!("balanced");
            },
            "not_allowed",
            "/configuration/profile",
            "is not a known field",
        ),
        (
            |r| r["configuration"]["effort_budget"] = json!({"max_nodes": 1}),
            "not_allowed",
            "/configuration/effort_budget/max_nodes",
            "is not a known field",
        ),
        (
            |r| r["configuration"]["solver_profile"] = json!("fastest"),
            "not_allowed",
            "/configuration/solver_profile",
            r#"must be one of ["fast","balanced","quality","exact_small"]"#,
        ),
        (
            |r| r["items"][0]["quantity"] = json!(9_007_199_254_740_992_u64),
            "above_maximum",
            "/items/0/quantity",
            "must be at most 9007199254740991",
        ),
        (
            |r| r["items"][0]["minimum_support_ratio"] = json!(1.5),
            "above_maximum",
            "/items/0/minimum_support_ratio",
            "must be at most 1",
        ),
        (
            |r| r["configuration"]["effort_budget"] = json!({ "max_search_nodes": "100" }),
            "wrong_type",
            "/configuration/effort_budget/max_search_nodes",
            "must be an integer",
        ),
        (
            |r| r["containers"][0]["tag_limits"] = json!({ "a/b~c": 0 }),
            "below_minimum",
            "/containers/0/tag_limits/a~1b~0c",
            "must be at least 1",
        ),
    ];
    for (edit, reason, field, detail) in cases {
        let mut request = base();
        edit(&mut request);
        let error = refused(&request);
        assert_eq!(
            (error.reason(), error.field(), error.detail()),
            (reason, field, detail),
            "{request}"
        );
    }
}

#[test]
fn malformed_axles_are_refused_at_the_value_at_fault() {
    const AT: &str = "/containers/0/axles";
    let cases = [
        (
            json!({"position": "10"}),
            "wrong_type",
            AT.to_owned(),
            "must be a list",
        ),
        (
            json!([{"position": "10"}]),
            "invalid_value",
            AT.to_owned(),
            "must list exactly the front and the rear axle",
        ),
        (
            json!([{"position": "10"}, 20]),
            "wrong_type",
            format!("{AT}/1"),
            "must be an object",
        ),
        (
            json!([{}, {"position": "20"}]),
            "missing_field",
            format!("{AT}/0/position"),
            "is required",
        ),
        (
            json!([{"position": "10", "max_load": "-1"}, {"position": "20"}]),
            "negative_measure",
            format!("{AT}/0/max_load"),
            "cannot be negative",
        ),
        (
            json!([{"position": "10"}, {"position": "10"}]),
            "invalid_value",
            AT.to_owned(),
            "must place the front axle nearer the origin than the rear axle",
        ),
        (
            json!([{"position": "10"}, {"position": "201"}]),
            "invalid_value",
            AT.to_owned(),
            "must lie within inner_dimensions length",
        ),
    ];
    for (axles, reason, field, detail) in cases {
        let mut request = base();
        request["containers"][0]["axles"] = axles;
        let error = refused(&request);
        assert_eq!(
            (error.reason(), error.field(), error.detail()),
            (reason, field.as_str(), detail),
            "{request}"
        );
    }
}

#[test]
fn a_repeated_id_names_the_later_entry_once_every_entry_is_well_formed() {
    let mut request = base();
    let copy = request["items"][0].clone();
    request["items"].as_array_mut().unwrap().push(copy);
    let error = refused(&request);
    assert_eq!(
        (error.reason(), error.field(), error.detail()),
        ("duplicate_id", "/items/1/id", r#"repeats the id "cube""#)
    );
}

#[test]
fn tag_limits_are_checked_in_code_point_order() {
    let mut request = base();
    request["containers"][0]["tag_limits"] = json!({ "b": 0, "10": 0 });
    assert_eq!(refused(&request).field(), "/containers/0/tag_limits/10");
}

#[test]
fn units_are_checked_before_configuration_and_items() {
    let mut request = base();
    request["items"][0]["quantity"] = json!(0);
    request["configuration"]["time_limit_ms"] = json!(0);
    request["units"] = json!({ "length": 7 });
    assert_eq!(refused(&request).field(), "/units/length");
    request.as_object_mut().unwrap().remove("units");
    assert_eq!(refused(&request).field(), "/configuration/time_limit_ms");
}

#[test]
fn a_fixed_placement_refusal_keeps_its_message_and_gains_reason_and_field() {
    let mut request = base();
    request["fixed_placements"] = json!([{
        "item_type": "cube", "container_type": "box", "orientation": "LWH",
        "position": { "x": "0", "y": "-1" }
    }]);
    let error = refused(&request);
    assert_eq!(
        outcome(&error),
        (
            "invalid_fixed_placement",
            "malformed",
            "/fixed_placements/0/position/y",
            "invalid_fixed_placement: fixed_placements[0].position.y cannot be negative".to_owned()
        )
    );
    request["fixed_placements"][0]["position"] = json!({ "x": "ten" });
    assert_eq!(
        refused(&request).to_string(),
        "invalid_fixed_placement: fixed_placements[0].position.x is a measure"
    );
    request["fixed_placements"][0]["position"] = json!({ "x": "0" });
    request["fixed_placements"][0]["item_type"] = json!("crate");
    let error = refused(&request);
    assert_eq!(
        outcome(&error),
        (
            "invalid_fixed_placement",
            "cannot_hold",
            "/fixed_placements",
            r#"invalid_fixed_placement: unknown item type "crate""#.to_owned()
        )
    );
}

#[test]
fn an_empty_rotation_list_names_the_request_rule_it_breaks() {
    let mut request = base();
    request["items"][0]["allowed_rotations"] = json!([]);
    let error = refused(&request);
    assert_eq!(
        (error.code(), error.reason(), error.field()),
        (
            "invalid_request",
            "invalid_value",
            "/items/0/allowed_rotations"
        )
    );
    assert_eq!(
        error.detail(),
        "must allow at least one rotation after keep_upright"
    );
}

#[test]
fn an_unknown_objective_or_access_direction_is_refused_with_not_allowed_and_pointer() {
    let mut request = base();
    request["configuration"]["objective"] = json!("cheapest");
    let error = refused(&request);
    assert_eq!(
        (error.code(), error.reason(), error.field()),
        ("invalid_request", "not_allowed", "/configuration/objective")
    );

    let mut request = base();
    request["containers"][0]["access_directions"] = json!(["+w"]);
    let error = refused(&request);
    assert_eq!(
        (error.code(), error.reason(), error.field()),
        (
            "invalid_request",
            "not_allowed",
            "/containers/0/access_directions/0"
        )
    );

    let mut request = base();
    request["containers"][0]["access_directions"] = json!("+x");
    let error = refused(&request);
    assert_eq!(
        (error.code(), error.reason(), error.field()),
        (
            "invalid_request",
            "wrong_type",
            "/containers/0/access_directions"
        )
    );
}

#[test]
fn an_unsupported_feature_and_a_solver_precondition_are_not_relabelled() {
    let mut request = base();
    request["containers"][0]["pallet_overhang_limit"] = json!(10);
    request["containers"][0]["axles"] = json!([]);
    assert!(matches!(
        pack_json(&request.to_string()),
        Err(PackError::UnsupportedFeature(message))
            if message.contains("container.pallet_overhang_limit+axles")
    ));
    let mut request = base();
    request["configuration"]["objective"] = json!("lowest_landed_cost");
    request["configuration"]["dimensional_weight_divisor"] = json!(5000);
    assert!(matches!(
        pack_json(&request.to_string()),
        Err(PackError::InvalidInput(message)) if message.contains("requires a rate_table")
    ));
}

fn reason_and_field(edit: Edit) -> (String, String, String) {
    let mut request = base();
    edit(&mut request);
    let error = refused(&request);
    (
        error.reason().to_owned(),
        error.field().to_owned(),
        error.detail().to_owned(),
    )
}

#[test]
fn every_primitive_rule_names_its_reason() {
    let cases: [(Edit, &str, &str, &str); 12] = [
        (
            |r| r["items"][0]["quantity"] = json!(9_223_372_036_854_775_808_u64),
            "above_maximum",
            "/items/0/quantity",
            "must be at most 9007199254740991",
        ),
        (
            |r| r["items"][0]["quantity"] = json!(1e20),
            "above_maximum",
            "/items/0/quantity",
            "must be at most 9007199254740991",
        ),
        (
            |r| r["items"][0]["quantity"] = json!(-1e20),
            "below_minimum",
            "/items/0/quantity",
            "must be at least 1",
        ),
        (
            |r| r["items"][0]["quantity"] = json!(1.5),
            "wrong_type",
            "/items/0/quantity",
            "must be an integer",
        ),
        (
            |r| r["items"][0]["minimum_support_ratio"] = json!("half"),
            "wrong_type",
            "/items/0/minimum_support_ratio",
            "must be a number",
        ),
        (
            |r| r["configuration"]["minimum_support_ratio"] = json!(-0.5),
            "below_minimum",
            "/configuration/minimum_support_ratio",
            "must be at least 0",
        ),
        (
            |r| r["items"][0]["weight"] = json!(true),
            "wrong_type",
            "/items/0/weight",
            "must be a measure",
        ),
        (
            |r| r["items"][0]["weight"] = json!("heavy"),
            "wrong_type",
            "/items/0/weight",
            "must be a measure",
        ),
        (
            |r| r["items"][0]["weight"] = json!({ "unit": "kg" }),
            "wrong_type",
            "/items/0/weight",
            "must be a measure",
        ),
        (
            |r| r["items"][0]["weight"] = json!({ "value": "1", "unit": null }),
            "invalid_unit",
            "/items/0/weight",
            "has an unknown unit null",
        ),
        (
            |r| r["containers"][0]["id"] = json!(7),
            "wrong_type",
            "/containers/0/id",
            "must be a string",
        ),
        (
            |r| r["configuration"]["clearance"] = json!("-2"),
            "negative_measure",
            "/configuration/clearance",
            "cannot be negative",
        ),
    ];
    for (edit, reason, field, detail) in cases {
        assert_eq!(
            reason_and_field(edit),
            (reason.to_owned(), field.to_owned(), detail.to_owned())
        );
    }
}

#[test]
fn a_units_object_without_a_length_and_an_empty_fixed_list_are_accepted() {
    let mut request = base();
    request["units"] = json!({});
    request["fixed_placements"] = json!([]);
    assert!(pack_json(&request.to_string()).is_ok());
}

#[test]
fn a_fixed_coordinate_that_is_not_a_length_is_malformed() {
    for coordinate in [json!(1.5), json!({ "value": "1", "unit": 5 })] {
        let mut request = base();
        request["fixed_placements"] = json!([{ "item_type": "cube", "container_type": "box",
            "orientation": "LWH", "position": { "x": coordinate } }]);
        let error = refused(&request);
        assert_eq!(
            outcome(&error),
            (
                "invalid_fixed_placement",
                "malformed",
                "/fixed_placements/0/position/x",
                "invalid_fixed_placement: fixed_placements[0].position.x is a measure".to_owned()
            )
        );
    }
}

#[test]
fn malformed_stacking_groups_are_refused_by_name() {
    let cases: [(Edit, &str, &str, &str); 5] = [
        (
            |r| r["items"][0]["stacking_group"] = json!(7),
            "wrong_type",
            "/items/0/stacking_group",
            "must be a string",
        ),
        (
            |r| r["items"][0]["stacking_group"] = json!(""),
            "invalid_value",
            "/items/0/stacking_group",
            "must not be empty",
        ),
        (
            |r| r["items"][0]["accepts_stacking_groups"] = json!("A"),
            "wrong_type",
            "/items/0/accepts_stacking_groups",
            "must be a list",
        ),
        (
            |r| r["items"][0]["accepts_stacking_groups"] = json!(["A", 3]),
            "wrong_type",
            "/items/0/accepts_stacking_groups/1",
            "must be a string",
        ),
        (
            |r| r["items"][0]["accepts_stacking_groups"] = json!(["A", ""]),
            "invalid_value",
            "/items/0/accepts_stacking_groups/1",
            "must not be empty",
        ),
    ];
    for (edit, reason, field, detail) in cases {
        assert_eq!(
            reason_and_field(edit),
            (reason.to_owned(), field.to_owned(), detail.to_owned())
        );
    }
}

/// (audit D3): an output unit outside the schema's enum is refused, never copied into
/// the result as the label of a value converted to millimetres.
#[test]
fn an_unknown_output_unit_is_refused_rather_than_copied_through() {
    for (name, unit, allowed) in [
        ("length_unit", "furlong", r#"["mm","cm","m","in","ft"]"#),
        ("weight_unit", "stone", r#"["mg","g","kg","oz","lb"]"#),
    ] {
        let mut request = base();
        request["output"] = json!({ name: unit });
        let error = refused(&request);
        let field = format!("/output/{name}");
        assert_eq!(
            outcome(&error),
            (
                "invalid_request",
                "not_allowed",
                field.as_str(),
                format!("invalid_request: {field}: must be one of {allowed}")
            )
        );
    }
}

#[test]
fn a_nesting_height_not_below_the_height_is_refused_at_its_pointer() {
    for nesting in [json!("100"), json!({ "value": "11", "unit": "cm" })] {
        let mut request = base();
        request["items"][0]["nesting_height"] = nesting;
        let error = refused(&request);
        assert_eq!(
            (error.reason(), error.field(), error.detail()),
            (
                "invalid_value",
                "/items/0/nesting_height",
                "must be less than the item's height"
            )
        );
    }
}

/// With no output block, the result is in the request unit spelt as its code.
#[test]
fn without_an_output_block_the_result_is_in_the_request_unit_spelt_as_its_code() {
    for (unit, code) in [
        ("cm", "cm"),
        ("MM", "mm"),
        ("IN", "in"),
        ("Inches", "in"),
        ("millimeter", "mm"),
        ("tick", "mm"),
    ] {
        let mut request = base();
        request["units"] = json!({ "length": unit });
        let result: Value =
            serde_json::from_str(&pack_json(&request.to_string()).unwrap()).unwrap();
        assert_eq!(
            result["containers"][0]["inner_dimensions"]["length"]["unit"], code,
            "{unit}"
        );
    }
}

/// The reference's refusals for the configuration's billing units and a cut box's price.
#[test]
fn billing_units_and_a_negative_board_price_are_refused_as_the_reference_refuses_them() {
    let cases: Vec<(Edit, &str, &str, &str)> = vec![
        (
            |r| r["configuration"]["dimensional_weight_length_unit"] = json!("furlong"),
            "not_allowed",
            "/configuration/dimensional_weight_length_unit",
            r#"invalid_request: /configuration/dimensional_weight_length_unit: must be one of ["mm","cm","m","in","ft"]"#,
        ),
        (
            |r| r["configuration"]["dimensional_weight_weight_unit"] = json!("stone"),
            "not_allowed",
            "/configuration/dimensional_weight_weight_unit",
            r#"invalid_request: /configuration/dimensional_weight_weight_unit: must be one of ["mg","g","kg","oz","lb"]"#,
        ),
        (
            |r| {
                r["containers"][0]["made_to_measure"] = json!({
                    "minimum": { "length": "100", "width": "100", "height": "100" },
                    "increment": { "length": "50", "width": "50", "height": "50" },
                    "cost_per_square_metre_minor": -1
                })
            },
            "below_minimum",
            "/containers/0/made_to_measure/cost_per_square_metre_minor",
            "invalid_request: /containers/0/made_to_measure/cost_per_square_metre_minor: must be at least 0",
        ),
    ];
    for (edit, reason, field, message) in cases {
        let mut request = base();
        edit(&mut request);
        let error = refused(&request);
        assert_eq!(
            outcome(&error),
            ("invalid_request", reason, field, message.to_owned())
        );
    }
}

/// `"no"` used to be read as the field's default, so a typo packed as `stackable`.
#[test]
fn a_schema_boolean_refuses_anything_but_a_boolean() {
    for (field, pointer) in [
        ("keep_upright", "/items/0/keep_upright"),
        ("stackable", "/items/0/stackable"),
        ("must_be_on_floor", "/items/0/must_be_on_floor"),
    ] {
        for value in [json!("no"), json!(0), json!(1), json!([])] {
            let mut request = base();
            request["items"][0][field] = value;
            let error = refused(&request);
            assert_eq!(
                (error.reason(), error.field(), error.detail()),
                ("wrong_type", pointer, "must be a boolean")
            );
        }
        let mut request = base();
        request["items"][0][field] = Value::Null;
        pack_json(&request.to_string()).expect("null is the default");
    }
    let mut request = base();
    request["configuration"]["require_placement_coordinates"] = json!("false");
    assert_eq!(
        refused(&request).field(),
        "/configuration/require_placement_coordinates"
    );
}

#[test]
fn a_length_or_a_box_past_the_admission_ceiling_is_refused_where_it_is_spelled() {
    let too_long = "must be at most 9007199254740991 ticks";
    let cases: [(Edit, &str, &str, &str); 6] = [
        (
            |r| r["items"][0]["dimensions"]["length"] = json!(9_007_199_254_740_992_u64),
            "above_maximum",
            "/items/0/dimensions/length",
            too_long,
        ),
        (
            |r| r["items"][0]["dimensions"]["length"] = json!(-1e20),
            "negative_measure",
            "/items/0/dimensions/length",
            "cannot be negative",
        ),
        (
            |r| r["items"][0]["dimensions"]["length"] = json!(1e20),
            "above_maximum",
            "/items/0/dimensions/length",
            too_long,
        ),
        (
            |r| r["items"][0]["dimensions"]["length"] = json!(-9_007_199_254_740_992_i64),
            "negative_measure",
            "/items/0/dimensions/length",
            "cannot be negative",
        ),
        (
            |r| {
                let vast = json!({"value": "9007199254740991", "unit": "ticks"});
                r["containers"][0]["inner_dimensions"] =
                    json!({"length": vast, "width": vast, "height": vast});
            },
            "above_maximum",
            "/containers/0/inner_dimensions",
            "must enclose at most 10^30 cubic ticks",
        ),
        (
            |r| {
                let side = json!({"value": "10000000001", "unit": "ticks"});
                r["containers"][0]["inner_dimensions"] =
                    json!({"length": side, "width": side, "height": side});
            },
            "above_maximum",
            "/containers/0/inner_dimensions",
            "must enclose at most 10^30 cubic ticks",
        ),
    ];
    for (edit, reason, field, detail) in cases {
        let mut request = base();
        edit(&mut request);
        let error = refused(&request);
        assert_eq!(
            (error.reason(), error.field(), error.detail()),
            (reason, field, detail)
        );
    }
}

#[test]
fn a_side_of_zero_ticks_is_refused_where_it_is_spelled() {
    for (edit, field) in [
        (
            (|r| r["items"][0]["dimensions"]["width"] = json!("0")) as Edit,
            "/items/0/dimensions/width",
        ),
        (
            |r| r["containers"][0]["inner_dimensions"]["length"] = json!("0.00001"),
            "/containers/0/inner_dimensions/length",
        ),
    ] {
        let mut request = base();
        edit(&mut request);
        let error = refused(&request);
        assert_eq!(
            (error.reason(), error.field(), error.detail()),
            ("invalid_value", field, "must be positive")
        );
    }
}

#[test]
fn an_obstacle_and_each_of_its_boxes_lie_inside_the_container() {
    let pillar = |extra: Value| {
        let mut obstacle = json!({"id": "pillar", "origin": {"x": "150"},
            "dimensions": {"length": "10", "width": "10", "height": "10"}});
        obstacle
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        obstacle
    };
    for (obstacle, reason, field, detail) in [
        (
            pillar(json!({"origin": {"x": "195"}})),
            "invalid_value",
            "/containers/0/obstacles/0",
            "lies outside inner_dimensions",
        ),
        (
            pillar(json!({"additional_boxes": [{"origin": {"z": "195"},
                "dimensions": {"length": "10", "width": "10", "height": "10"}}]})),
            "invalid_value",
            "/containers/0/obstacles/0/additional_boxes/0",
            "lies outside inner_dimensions",
        ),
        (
            pillar(json!({"additional_boxes": {"origin": {}}})),
            "wrong_type",
            "/containers/0/obstacles/0/additional_boxes",
            "must be a list",
        ),
    ] {
        let mut request = base();
        request["containers"][0]["obstacles"] = json!([obstacle]);
        let error = refused(&request);
        assert_eq!(
            (error.reason(), error.field(), error.detail()),
            (reason, field, detail)
        );
    }
    let mut touching = base();
    touching["containers"][0]["obstacles"] = json!([pillar(json!({"origin": {"x": "190"},
        "additional_boxes": [{"dimensions": {"length": "10", "width": "10", "height": "10"}}]}))]);
    pack_json(&touching.to_string()).expect("an obstacle touching the far wall is admitted");
}

#[test]
fn null_obstacle_coordinates_default_to_zero() {
    for additional in [false, true] {
        for axis in ["x", "y", "z"] {
            let mut request = base();
            let mut box_ =
                json!({"origin": {}, "dimensions": {"length": "1", "width": "1", "height": "1"}});
            box_["origin"][axis] = Value::Null;
            let obstacle = if additional {
                json!({"id": "o", "dimensions": {"length": "1", "width": "1", "height": "1"}, "additional_boxes": [box_]})
            } else {
                box_["id"] = json!("o");
                box_
            };
            request["containers"][0]["obstacles"] = json!([obstacle]);
            pack_json(&request.to_string()).expect("a null optional coordinate means zero");
        }
    }
}

/// R19-01: a weight is at most `i64::MAX` ticks, read exactly even past `i128`; one written as a
/// JSON number past 2^53 - 1 is a string's job; and the request's total weight is bounded too.
#[test]
fn a_weight_past_a_signed_64_bit_integer_is_refused_at_its_pointer() {
    let detail = "must be at most 9223372036854775807 ticks";
    let cases: [(Value, (&str, &str, &str)); 6] = [
        (
            json!({ "value": "9223372036854775808", "unit": "ticks" }),
            ("above_maximum", "/items/0/weight", detail),
        ),
        (
            json!("1e40"),
            ("wrong_type", "/items/0/weight", "must be a measure"),
        ),
        (
            json!({ "value": "1000000000000000000000000000000000000000", "unit": "ticks" }),
            ("above_maximum", "/items/0/weight", detail),
        ),
        (
            json!({ "value": "-1000000000000000000000000000000000000000", "unit": "ticks" }),
            ("negative_measure", "/items/0/weight", "cannot be negative"),
        ),
        (
            json!({ "value": 9_007_199_254_740_993_u64, "unit": "ticks" }),
            (
                "invalid_value",
                "/items/0/weight",
                "must be written as a string past 9007199254740991",
            ),
        ),
        (
            json!({ "value": -9_007_199_254_740_993_i64, "unit": "ticks" }),
            ("negative_measure", "/items/0/weight", "cannot be negative"),
        ),
    ];
    for (weight, (reason, field, message)) in cases {
        let mut request = base();
        request["items"][0]["weight"] = weight.clone();
        let error = refused(&request);
        assert_eq!((error.reason(), error.field()), (reason, field), "{weight}");
        assert!(error.to_string().ends_with(message), "{weight}: {error}");
    }
}

#[test]
fn every_item_weight_times_its_quantity_and_the_heaviest_tare_fit_the_ceiling() {
    let mut request = base();
    request["items"][0]["weight"] = json!({ "value": (1_u64 << 62).to_string(), "unit": "ticks" });
    request["items"][0]["quantity"] = json!(2.0);
    let error = refused(&request);
    assert_eq!((error.reason(), error.field()), ("above_maximum", "/items"));
    assert!(
        error.to_string().ends_with(
            "must weigh at most 9223372036854775807 ticks in all, with the heaviest tare"
        )
    );
    request["items"][0]["weight"] =
        json!({ "value": ((1_u64 << 62) - 1).to_string(), "unit": "ticks" });
    request["containers"][0]["tare_weight"] = json!({ "value": "1", "unit": "ticks" });
    assert!(pack_json(&request.to_string()).is_ok());
    request["containers"][0]["tare_weight"] = json!({ "value": "2", "unit": "ticks" });
    assert_eq!(refused(&request).field(), "/items");
}

/// A whole JSON number past `i64::MAX` is still a number every engine reads, and past
/// 2^53 - 1 its ticks are past the length ceiling in any unit.
#[test]
fn a_length_past_i64_is_too_long_rather_than_unreadable() {
    let mut request = base();
    request["items"][0]["dimensions"]["length"] = json!(u64::MAX);
    let error = refused(&request);
    assert_eq!(error.reason(), "above_maximum");
    assert_eq!(error.field(), "/items/0/dimensions/length");
}

/// K1: the request door reads a measure exactly as the reference does -- an upper-case weight
/// unit is a weight, and a decimal past eighteen fractional digits is not a measure.
#[test]
fn a_measure_is_read_in_the_reference_grammar() {
    let mut request = base();
    request["items"][0]["weight"] = json!("1 G");
    pack_json(&request.to_string()).expect("1 G is a weight in grams");
    request["items"][0]["dimensions"]["length"] = json!("100.123456789012345678");
    pack_json(&request.to_string()).expect("eighteen fractional digits are read");

    for (length, field) in [
        ("1.1234567890123456789", "/items/0/dimensions/length"),
        ("100.", "/items/0/dimensions/length"),
        (".5", "/items/0/dimensions/length"),
        ("0x64", "/items/0/dimensions/length"),
    ] {
        let mut request = base();
        request["items"][0]["dimensions"]["length"] = json!(length);
        assert_eq!(
            outcome(&refused(&request)),
            (
                "invalid_request",
                "wrong_type",
                field,
                format!("invalid_request: {field}: must be a measure")
            ),
            "{length}"
        );
    }
}

/// A lattice of `count` distinct points, so a hull with that many vertices has a volume.
fn lattice(count: usize) -> Value {
    Value::Array(
        (0..count)
            .map(|n| json!({ "x": (n % 4).to_string(), "y": (n / 4 % 4).to_string(), "z": (n / 16).to_string() }))
            .collect(),
    )
}

fn hull_request(vertices: Value) -> Value {
    let mut request = base();
    request["items"][0]["shape_type"] = json!("convex_hull");
    request["items"][0]["hull_vertices"] = vertices;
    request
}

/// K3: 32 vertices are admitted and 33 are refused at admission, before any hull is built.
#[test]
fn a_hull_holds_at_most_thirty_two_vertices() {
    pack_json(&hull_request(lattice(32)).to_string()).expect("32 vertices are admitted");
    assert_eq!(
        outcome(&refused(&hull_request(lattice(33)))),
        (
            "invalid_request",
            "above_maximum",
            "/items/0/hull_vertices",
            "invalid_request: /items/0/hull_vertices: must have at most 32 vertices".to_owned()
        )
    );
}

/// The cap is read before any per-vertex rule: 33 entries that are not even points are over
/// the cap, and a value that is not a list reports its own type first.
#[test]
fn the_vertex_cap_comes_before_the_vertex_rules() {
    let junk = Value::Array(vec![json!("not a point"); 33]);
    assert_eq!(refused(&hull_request(junk)).reason(), "above_maximum");
    let error = refused(&hull_request(json!(33)));
    assert_eq!(
        (error.reason(), error.to_string()),
        (
            "wrong_type",
            "invalid_request: /items/0/hull_vertices: must be a list".to_owned()
        )
    );
}

/// The object door of `rebalance_json` shares the admission rule.
#[test]
fn rebalance_refuses_an_oversized_hull() {
    let request = hull_request(lattice(33)).to_string();
    match packvium_core::rebalance_json(&request, "{}", 1) {
        Err(PackError::InvalidRequest(error)) => {
            assert_eq!(error.reason(), "above_maximum");
            assert_eq!(error.field(), "/items/0/hull_vertices");
        }
        other => panic!("expected a request error, got {other:?}"),
    }
}

/// An integer literal longer than an `f64` holds is still answered by its sign, as
/// the reference answers it, and reading it costs time linear in its length.
#[test]
fn a_long_integer_literal_is_refused_by_its_sign_at_any_length() {
    let text = base().to_string();
    for digits in [21, 308, 309, 4_301, 1 << 20] {
        for (sign, reason) in [("", "above_maximum"), ("-", "below_minimum")] {
            let literal = format!("{sign}1{}", "0".repeat(digits - 1));
            let request = text.replacen(
                "\"quantity\":2,\"weight\"",
                &format!("\"quantity\":{literal},\"weight\""),
                1,
            );
            let started = std::time::Instant::now();
            let Err(PackError::InvalidRequest(error)) = pack_json(&request) else {
                panic!("{sign}{digits} digits must be refused as a request error");
            };
            assert_eq!(
                (error.reason(), error.field()),
                (reason, "/items/0/quantity"),
                "{sign}{digits} digits"
            );
            assert!(
                started.elapsed().as_secs_f64() < 2.0,
                "{sign}{digits} digits in linear time"
            );
        }
    }
}

#[test]
fn a_fraction_past_the_largest_double_is_refused_by_its_field_rule() {
    // Python reads it as an infinity: `wrong_type` for an integer, past a ratio's ceiling, and
    // the pointer-less `invalid_value` where no rule names it; serde reads no infinity at all.
    const ITEM_QUANTITY: &str = "\"quantity\":2,\"weight\"";
    let text = base().to_string();
    let megabyte = format!("1{}.5", "0".repeat(1 << 20));
    for (member, reason, pointer) in [
        (
            "\"quantity\":1e999".to_string(),
            "wrong_type",
            "/items/0/quantity",
        ),
        (
            "\"quantity\":-2.5e308".to_string(),
            "wrong_type",
            "/items/0/quantity",
        ),
        (
            format!("\"quantity\":{megabyte}"),
            "wrong_type",
            "/items/0/quantity",
        ),
        (
            "\"quantity\":1.7976931348623158e308".to_string(),
            "above_maximum",
            "/items/0/quantity",
        ),
        (
            "\"priority\":1e999,\"quantity\":2".to_string(),
            "invalid_value",
            "",
        ),
    ] {
        let request = text.replacen(ITEM_QUANTITY, &format!("{member},\"weight\""), 1);
        let shown = &member[..member.len().min(40)];
        let Err(PackError::InvalidRequest(error)) = pack_json(&request) else {
            panic!("{shown} must be refused as a request error");
        };
        assert_eq!(
            (error.reason(), error.field()),
            (reason, pointer),
            "{shown}"
        );
    }
}

#[test]
fn an_infinity_inside_metadata_packs_as_the_reference_does() {
    let mut request = base();
    request["metadata"] = serde_json::json!({"n": "MARK"});
    let text = request.to_string().replacen("\"MARK\"", "-1e999", 1);
    let result = pack_json(&text).expect("metadata is never read");
    assert!(
        !result.contains("562949953421311"),
        "the stand-in is never echoed"
    );
}

const UNITS_PAST_THE_CEILING: &str =
    "invalid_request: /items: must hold at most 1000000 units in all";

#[test]
fn units_past_the_ceiling_in_all_are_refused_before_any_solve() {
    let mut one = base();
    one["items"][0]["quantity"] = json!(1_000_001);
    let mut two = base();
    two["items"][0]["quantity"] = json!(600_000);
    let mut second = two["items"][0].clone();
    second["id"] = json!("second-cube");
    second["quantity"] = json!(400_001);
    two["items"].as_array_mut().expect("a list").push(second);
    for request in [one, two] {
        let error = refused(&request);
        assert_eq!(
            outcome(&error),
            (
                "invalid_request",
                "above_maximum",
                "/items",
                UNITS_PAST_THE_CEILING.to_owned()
            )
        );
    }
}

#[test]
fn a_typed_request_past_the_units_ceiling_is_refused_as_the_json_path_does() {
    let side = |millimetres: i64| Length(millimetres * Length::TICKS_PER_MM);
    let cube = Dimensions {
        length: side(100),
        width: side(100),
        height: side(100),
    };
    let box_ = Dimensions {
        length: side(200),
        width: side(100),
        height: side(200),
    };
    let request = PackingRequest {
        items: vec![
            Item::new("cube", cube, Weight(Weight::TICKS_PER_G), 600_000),
            Item::new("second-cube", cube, Weight(Weight::TICKS_PER_G), 400_001),
        ],
        containers: vec![Container::new("box", box_)],
        config: PackingConfig::default(),
        output_length_unit: "mm".into(),
        output_weight_unit: "g".into(),
        catalog_versions_used: Vec::new(),
        currency: None,
        fixed_placements: Vec::new(),
        fixed_containers: Vec::new(),
    };
    match pack_request(&request) {
        Err(PackError::InvalidRequest(error)) => {
            assert_eq!(error.to_string(), UNITS_PAST_THE_CEILING);
        }
        other => panic!("expected a request error, got {other:?}"),
    }
}

const BILLED_PAST_THE_CEILING: &str = "invalid_request: /containers: must bill at most 9223372036854775807 weight ticks in all across the containers the items can open";

/// A billing objective with a divisor of one, in millimetres and pounds: a 1,000 mm cube bills
/// about 3.6 x 10^18 weight ticks.
fn billed_in_mm_and_lb(side_mm: &str, containers: u64, items: u64) -> Value {
    let mut request = base();
    request["configuration"] = json!({
        "solver_profile": "fast", "objective": "shipping_cost", "dimensional_weight_divisor": 1,
        "dimensional_weight_length_unit": "mm", "dimensional_weight_weight_unit": "lb"});
    request["containers"][0]["quantity"] = json!(containers);
    request["containers"][0]["inner_dimensions"] =
        json!({"length": side_mm, "width": side_mm, "height": side_mm});
    request["items"][0]["quantity"] = json!(items);
    request
}

#[test]
fn a_billed_weight_past_the_ceiling_is_refused_before_any_solve() {
    for request in [
        billed_in_mm_and_lb("2000", 1, 2),
        billed_in_mm_and_lb("1000", 3, 3),
    ] {
        let error = refused(&request);
        assert_eq!(
            outcome(&error),
            (
                "invalid_request",
                "above_maximum",
                "/containers",
                BILLED_PAST_THE_CEILING.to_owned()
            )
        );
    }
}

#[test]
fn a_billed_weight_under_the_ceiling_or_without_a_billing_objective_is_admitted() {
    let under = billed_in_mm_and_lb("1000", 1, 2);
    assert!(pack_json(&under.to_string()).is_ok());
    let mut unbilled = billed_in_mm_and_lb("2000", 1, 2);
    unbilled["configuration"]["objective"] = json!("default");
    assert!(pack_json(&unbilled.to_string()).is_ok());
}

#[test]
fn a_typed_request_past_the_billed_weight_ceiling_is_refused_as_the_json_path_does() {
    let side = |millimetres: i64| Length(millimetres * Length::TICKS_PER_MM);
    let cube = |millimetres: i64| Dimensions {
        length: side(millimetres),
        width: side(millimetres),
        height: side(millimetres),
    };
    let mut container = Container::new("box", cube(2000));
    container.quantity = Some(1);
    let config = PackingConfig {
        objective: "shipping_cost".into(),
        dimensional_weight_divisor: Some(1),
        dimensional_weight_length_unit: "mm".into(),
        dimensional_weight_weight_unit: "lb".into(),
        ..PackingConfig::default()
    };
    let request = PackingRequest {
        items: vec![Item::new("cube", cube(100), Weight(Weight::TICKS_PER_G), 2)],
        containers: vec![container],
        config,
        output_length_unit: "mm".into(),
        output_weight_unit: "g".into(),
        catalog_versions_used: Vec::new(),
        currency: None,
        fixed_placements: Vec::new(),
        fixed_containers: Vec::new(),
    };
    match pack_request(&request) {
        Err(PackError::InvalidRequest(error)) => {
            assert_eq!(error.to_string(), BILLED_PAST_THE_CEILING);
        }
        other => panic!("expected a request error, got {other:?}"),
    }
}

#[test]
fn a_policy_that_is_not_an_object_is_a_malformed_request() {
    let mut request = base();
    request["policy"] = json!(5);
    let error = refused(&request);
    assert_eq!(
        (error.reason(), error.field(), error.detail()),
        ("invalid_value", "", "policy must be an object")
    );
}

#[test]
fn an_optional_field_stated_as_null_is_absent() {
    for edit in [
        (|r| r["policy"] = Value::Null) as Edit,
        |r| {
            r["policy"] = json!({"as_of": 0, "shipment": null, "rules": [{
                "id": "cold", "version": 1, "effective_at": 0, "priority": 0, "applies_to": null,
                "separate_tags": {"tag": "a", "from_tag": "b"}}]});
        },
        |r| {
            r["containers"][0]["axles"] = json!([{"position": "0", "max_load": null},
                                                  {"position": "10"}])
        },
        |r| {
            r["containers"][0]["made_to_measure"] = json!({
                "minimum": {"length": "100", "width": "100", "height": "100"},
                "increment": {"length": "100", "width": "100", "height": "100"},
                "tare_per_square_metre": null});
        },
    ] {
        let mut request = base();
        edit(&mut request);
        pack_json(&request.to_string()).unwrap_or_else(|error| panic!("{request}: {error}"));
    }
}

#[test]
fn a_whole_float_is_the_integer_it_spells() {
    let mut request = base();
    request["items"][0]["max_stacked_items"] = json!(2.0);
    request["items"][0]["stop_index"] = json!(1.0);
    request["configuration"]["dimensional_weight_divisor"] = json!(139.0);
    request["catalog_versions_used"] =
        json!([{"catalog_id": "c", "version": 2.0, "effective_at": 0.0, "resolved_at": 0}]);
    let answer: Value = serde_json::from_str(&pack_json(&request.to_string()).unwrap()).unwrap();
    assert_eq!(
        answer["catalog_versions_used"],
        json!([{"catalog_id": "c", "version": 2, "effective_at": 0, "resolved_at": 0}])
    );
}

#[test]
fn a_catalog_number_past_i64_is_refused_by_its_ceiling() {
    for version in [json!(9_223_372_036_854_775_808_u64), json!(1.0e30)] {
        let mut request = base();
        request["catalog_versions_used"] = json!([
            {"catalog_id": "c", "version": version, "effective_at": 0, "resolved_at": 0}]);
        let error = refused(&request);
        assert_eq!(
            (error.reason(), error.field(), error.detail()),
            (
                "invalid_value",
                "",
                "catalog_versions_used[0].version must be <= 9223372036854775807"
            )
        );
    }
}

#[test]
fn an_empty_list_an_empty_id_and_an_outer_size_below_the_inner_one_are_refused() {
    let smaller = json!({"length": "10", "width": "4000", "height": "4000"});
    let changes: [&dyn Fn(&mut Value); 5] = [
        &|request| request["items"] = json!([]),
        &|request| request["containers"] = json!([]),
        &|request| request["items"][0]["id"] = json!(""),
        &|request| request["containers"][0]["id"] = json!(""),
        &|request| request["containers"][0]["outer_dimensions"] = smaller.clone(),
    ];
    for change in changes {
        let mut request = base();
        change(&mut request);
        let error = refused(&request);
        assert_eq!(
            (error.code(), error.reason(), error.field()),
            ("invalid_request", "invalid_value", ""),
            "{request}"
        );
    }
}

#[test]
fn a_fraction_inside_a_measure_object_is_not_a_measure() {
    let mut request = base();
    request["items"][0]["weight"] = json!({"value": 1.5});
    let error = refused(&request);
    assert_eq!(
        (error.reason(), error.field(), error.detail()),
        ("wrong_type", "/items/0/weight", "must be a measure")
    );
    request["items"][0]["weight"] = json!({"value": 1.0});
    assert!(pack_json(&request.to_string()).is_ok());
}

#[test]
fn a_catalog_reference_number_no_engine_can_hold_is_refused_in_its_own_words() {
    for (version, detail) in [
        (json!(1.5), "catalog_versions_used[0].version must be >= 1"),
        (
            json!(1e19),
            "catalog_versions_used[0].version must be <= 9223372036854775807",
        ),
        (
            json!(u64::MAX),
            "catalog_versions_used[0].version must be <= 9223372036854775807",
        ),
    ] {
        let mut request = base();
        request["catalog_versions_used"] = json!([{
            "catalog_id": "items", "version": version, "effective_at": 0,
            "resolved_at": 0
        }]);
        let error = refused(&request);
        assert_eq!((error.reason(), error.detail()), ("invalid_value", detail));
    }
}
