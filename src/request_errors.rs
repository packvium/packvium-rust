//! The request schema's rules, checked over the raw JSON before any model is built.
//!
//! A caller who sends a malformed request needs to know which value is wrong and why, in a
//! form a program can branch on, and the four engines must say it identically. So the first
//! violation is refused as a [`RequestError`] naming a reason from a closed set and the JSON
//! Pointer of the value, in the order every engine walks: units, output, currency,
//! configuration, items, containers. The Python reference (`packvium/request_errors.py`) is the source of truth for
//! every rule, pointer and text here; a cross-engine suite holds this engine to it.

use crate::canonical_json::{MAX_EXACT_MAGNITUDE, json_integer, json_spelling, spell_names};
use crate::error::RequestError;
use crate::fixed::unknown_keys;
use crate::geometry::Rotation;
use crate::hull;
use crate::made_to_measure::MadeToMeasure;
use crate::model::RateTable;
use crate::units::{MeasureKind, Overflowed, measure_ticks, overflowed_measure};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

type Checked<T = ()> = Result<T, RequestError>;

const SOLVER_PROFILES: [&str; 4] = ["fast", "balanced", "quality", "exact_small"];
const OBJECTIVES: [&str; 7] = [
    "default",
    "lowest_cost",
    "shipping_cost",
    "lowest_landed_cost",
    "open_dimension_height",
    "maximum_value",
    "maximum_volume",
];
const ACCESS_DIRECTIONS: [&str; 6] = ["+x", "-x", "+y", "-y", "+z", "-z"];
// The schema's closed vocabularies, each refused as `not_allowed` like the two above.
const SOLVERS: [&str; 6] = [
    "grid",
    "extreme_points",
    "homogeneous_blocks",
    "layer",
    "maximal_spaces",
    "exact_small",
];
const LENGTH_UNITS: [&str; 5] = ["mm", "cm", "m", "in", "ft"];
const WEIGHT_UNITS: [&str; 5] = ["mg", "g", "kg", "oz", "lb"];
const GROUND_CONTACT_RULES: [&str; 4] = ["free", "covered", "single", "multiple"];
const SHAPE_TYPES: [&str; 3] = ["rigid_cuboid", "convex_hull", "compressible"];
const CONFIGURATION_INTEGERS: [(&str, i64); 11] = [
    ("time_limit_ms", 1),
    ("alternatives", 1),
    ("max_containers", 1),
    ("exact_item_limit", 1),
    ("multi_start_orders", 1),
    ("max_candidates_per_item", 1),
    ("max_candidate_points", 16),
    ("container_plan_beam_width", 1),
    ("container_plan_node_limit", 1),
    ("dimensional_weight_divisor", 1),
    // D-5: a seed is any exact integer, so its floor is the range's own.
    ("seed", -(MAX_EXACT_MAGNITUDE as i64)),
];
const EFFORT_LIMITS: [&str; 4] = [
    "max_candidates_evaluated",
    "max_placement_attempts",
    "max_search_nodes",
    "max_restarts",
];
/// Every key the request schema's `configuration` declares; it sets `additionalProperties: false`.
const CONFIGURATION_FIELDS: [&str; 20] = [
    "alternatives",
    "clearance",
    "container_plan_beam_width",
    "container_plan_node_limit",
    "dimensional_weight_divisor",
    "dimensional_weight_length_unit",
    "dimensional_weight_weight_unit",
    "effort_budget",
    "exact_item_limit",
    "max_candidate_points",
    "max_candidates_per_item",
    "max_containers",
    "minimum_support_ratio",
    "multi_start_orders",
    "objective",
    "require_placement_coordinates",
    "seed",
    "solver_profile",
    "solvers",
    "time_limit_ms",
];
const SIDES: [&str; 3] = ["length", "width", "height"];
/// The admission ceiling every engine refuses past: a length is a tick count
/// every engine holds exactly, JavaScript's `Number` included, and a box encloses no more than
/// the bound path can sum, so `volume x 10^6` stays inside `i128`.
const MAX_LENGTH_TICKS: u64 = MAX_EXACT_MAGNITUDE;
const MAX_VOLUME_TICKS3: i128 = 10_i128.pow(30);
/// A weight, and every item's weight times its quantity plus the heaviest tare, fit an `i64`,
/// which is how the search adds a container's payload (R19-01).
const MAX_WEIGHT_TICKS: u64 = i64::MAX as u64;
/// Every engine solves one instance per unit and lists each unpacked one, so the request's units
/// in all are capped where every engine can still answer (owner decision, 2026-12-16).
pub(crate) const MAX_ITEM_UNITS: i128 = 1_000_000;
/// The item fields the request schema types `boolean`, in schema order.
const ITEM_TAG_LISTS: [&str; 3] = ["tags", "incompatible_tags", "eligible_container_tags"];
const ITEM_BOOLEANS: [&str; 3] = ["keep_upright", "stackable", "must_be_on_floor"];
const AXES: [&str; 3] = ["x", "y", "z"];

/// Refuse the request with its first violation, or return the request's length unit.
///
/// O(n log n) in the size of the request: one pass over every value, plus the id sets.
pub(crate) fn check_request(data: &Value) -> Checked<&str> {
    let request = object(data, "")?;
    let unit = check_units(request.get("units"))?;
    check_output(request.get("output"))?;
    optional(request, "currency", "", currency_code)?;
    let currency = present(request.get("currency")).and_then(Value::as_str);
    check_configuration(request.get("configuration"), unit)?;
    let items = required_list(request, "items", "")?;
    for (index, raw) in items.iter().enumerate() {
        check_item(raw, &join("/items", &index.to_string()), unit)?;
    }
    require_unique_ids(items, "items")?;
    let containers = required_list(request, "containers", "")?;
    for (index, raw) in containers.iter().enumerate() {
        check_container(
            raw,
            &join("/containers", &index.to_string()),
            unit,
            currency,
        )?;
    }
    require_unique_ids(containers, "containers")?;
    total_weight(items, containers, unit)?;
    total_money(items, containers, unit)?;
    total_item_units(items.iter().map(|item| {
        present(item.get("quantity"))
            .and_then(json_integer)
            .map_or(1, i128::from)
    }))?;
    total_billed(request.get("configuration"), items, containers, unit)?;
    Ok(unit)
}

/// The objectives whose score bills a container at its dimensional weight.
pub(crate) const BILLING_OBJECTIVES: [&str; 2] = ["shipping_cost", "lowest_landed_cost"];

/// The largest box a carrier can measure for one container, in ticks: per axis the larger of
/// its declared outer size and its inner size, a pallet's footprint widened by twice its
/// overhang limit. Shared with the typed request path. O(1).
pub(crate) fn billable_box(
    inner: [i128; 3],
    outer: Option<[i128; 3]>,
    overhang: [i128; 2],
) -> [u128; 3] {
    let frame = [
        inner[0] + 2 * overhang[0],
        inner[1] + 2 * overhang[1],
        inner[2],
    ];
    let side = |axis: usize| {
        outer
            .map_or(frame[axis], |outer| outer[axis].max(frame[axis]))
            .max(0) as u128
    };
    [side(0), side(1), side(2)]
}

/// `floor(L * W * H * per_weight / (per_length^3 * divisor))`, held at `MAX_WEIGHT_TICKS + 1`
/// once it is larger: the admission rule needs no more, and the exact quotient of an admitted
/// box can pass any native integer. O(1): 64 halvings over 256-bit products.
pub(crate) fn capped_dimensional_weight(
    box_: [u128; 3],
    divisor: i128,
    length_unit: &str,
    weight_unit: &str,
) -> i128 {
    let (per_length, per_weight) = crate::model::dimensional_weight_units(length_unit, weight_unit);
    let denominator = (per_length as u128).pow(3) * divisor.max(1) as u128;
    let numerator = wide_product(box_[0] * box_[1], box_[2] * per_weight as u128);
    let cap = u128::from(MAX_WEIGHT_TICKS) + 1;
    if wide_product(cap, denominator) <= numerator {
        return cap as i128;
    }
    // The quotient is below `cap`, so the largest `q` with `q * denominator <= numerator`.
    let (mut low, mut high) = (0_u128, cap);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if wide_product(middle, denominator) <= numerator {
            low = middle;
        } else {
            high = middle;
        }
    }
    low as i128
}

/// The exact 256-bit product of two `u128`s, as `(high, low)` halves, which order as the product.
fn wide_product(left: u128, right: u128) -> (u128, u128) {
    const HALF: u32 = 64;
    const MASK: u128 = u64::MAX as u128;
    let (left_high, left_low) = (left >> HALF, left & MASK);
    let (right_high, right_low) = (right >> HALF, right & MASK);
    let low_low = left_low * right_low;
    let high_low = left_high * right_low;
    let low_high = left_low * right_high;
    let cross = (low_low >> HALF) + (high_low & MASK) + (low_high & MASK);
    let low = (low_low & MASK) | (cross << HALF);
    let high = left_high * right_high + (high_low >> HALF) + (low_high >> HALF) + (cross >> HALF);
    (high, low)
}

/// The most weight a billing score can sum, against `MAX_WEIGHT_TICKS`. Each container is
/// `(quantity, its billable box's dimensional weight plus its tare)`; an opened container bills
/// at most that or its tare plus what it carries, so every item's weight is added once. At most
/// `item_count` containers open, and at most `max_containers` when the request sets one
///, the dearest types first, up to their quantity. Shared with the typed request
/// path. `O(c log c)` for `c` containers, `O(1)` extra space for the cap.
pub(crate) fn total_billed_weight(
    item_count: i128,
    item_weight: i128,
    containers: &[(Option<i128>, i128)],
    max_containers: Option<i128>,
) -> Checked {
    let mut ordered = containers.to_vec();
    ordered.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    let mut remaining = max_containers.map_or(item_count, |cap| item_count.min(cap));
    let mut total = item_weight;
    for (quantity, billed) in &ordered {
        if remaining <= 0 {
            break;
        }
        let opened = quantity.map_or(remaining, |quantity| quantity.min(remaining));
        total = total.saturating_add(opened.saturating_mul(*billed));
        remaining -= opened;
    }
    if total > i128::from(MAX_WEIGHT_TICKS) {
        return Err(RequestError::new(
            "above_maximum",
            "/containers",
            format!(
                "must bill at most {MAX_WEIGHT_TICKS} weight ticks in all across the containers the items can open"
            ),
        ));
    }
    Ok(())
}

fn total_billed(
    configuration: Option<&Value>,
    items: &[Value],
    containers: &[Value],
    unit: &str,
) -> Checked {
    let Some(configuration) = present(configuration) else {
        return Ok(());
    };
    let text = |name: &str, default: &'static str| {
        present(configuration.get(name))
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_owned()
    };
    let divisor = present(configuration.get("dimensional_weight_divisor")).and_then(json_integer);
    let Some(divisor) = divisor else {
        return Ok(());
    };
    if !BILLING_OBJECTIVES.contains(&text("objective", "default").as_str()) {
        return Ok(());
    }
    let (length_unit, weight_unit) = (
        text("dimensional_weight_length_unit", "in"),
        text("dimensional_weight_weight_unit", "lb"),
    );
    let weight = |holder: &Value, name: &str| {
        present(holder.get(name))
            .and_then(|value| measure_ticks(value, "g", MeasureKind::Weight).ok())
            .unwrap_or(0)
    };
    let length = |value: Option<&Value>| {
        value
            .and_then(|value| measure_ticks(value, unit, MeasureKind::Length).ok())
            .unwrap_or(0)
    };
    let (mut item_count, mut item_weight) = (0_i128, 0_i128);
    for item in items {
        let quantity = present(item.get("quantity"))
            .and_then(json_integer)
            .map_or(1, i128::from);
        item_count += quantity;
        item_weight = item_weight.saturating_add(weight(item, "weight").saturating_mul(quantity));
    }
    let stock: Vec<(Option<i128>, i128)> = containers
        .iter()
        .map(|container| {
            let Some(map) = container.as_object() else {
                return (None, 0);
            };
            let outer = present(map.get("outer_dimensions"))
                .map(|sides| SIDES.map(|side| length(sides.get(side))));
            let overhang = present(map.get("pallet_overhang_limit")).map_or([0, 0], |limit| {
                [length(limit.get("length")), length(limit.get("width"))]
            });
            let box_ = billable_box(inner_ticks(map, unit), outer, overhang);
            let quantity = present(map.get("quantity"))
                .and_then(json_integer)
                .map(i128::from);
            let billed =
                capped_dimensional_weight(box_, i128::from(divisor), &length_unit, &weight_unit)
                    + heaviest_tare(map, unit);
            (quantity, billed)
        })
        .collect();
    let cap = present(configuration.get("max_containers"))
        .and_then(json_integer)
        .map(i128::from);
    total_billed_weight(item_count, item_weight, &stock, cap)
}

/// The items' quantities in all against `MAX_ITEM_UNITS`, checked before any solver makes one
/// instance per unit. Stops at the first quantity that passes it. Shared with the typed request
/// path. O(items).
pub(crate) fn total_item_units(quantities: impl IntoIterator<Item = i128>) -> Checked {
    let mut total = 0_i128;
    for quantity in quantities {
        total = total.saturating_add(quantity);
        if total > MAX_ITEM_UNITS {
            return Err(RequestError::new(
                "above_maximum",
                "/items",
                format!("must hold at most {MAX_ITEM_UNITS} units in all"),
            ));
        }
    }
    Ok(())
}

/// The most one container of this type can weigh empty, in ticks: its declared tare, and with a
/// machine the board of its largest box as well. `O(1)`.
fn heaviest_tare(container: &Map<String, Value>, unit: &str) -> i128 {
    let ticks = |value: Option<&Value>| {
        present(value)
            .and_then(|value| measure_ticks(value, "g", MeasureKind::Weight).ok())
            .unwrap_or(0)
    };
    let declared = ticks(container.get("tare_weight"));
    let Some(machine) = present(container.get("made_to_measure")) else {
        return declared;
    };
    MadeToMeasure {
        minimum: [0; 3],
        increment: [1; 3],
        cost_per_square_metre_minor: 0,
        tare_per_square_metre: ticks(machine.get("tare_per_square_metre")) as i64,
        outer_allowance: [0; 3],
    }
    .largest_box_tare(
        inner_ticks(container, unit).map(|side| side as i64),
        declared as i64,
    )
}

/// Every item's weight times its quantity, plus the heaviest tare, against `MAX_WEIGHT_TICKS`:
/// no container's gross weight can pass it. A made-to-measure container's tare is its largest
/// box's. Each value was admitted above. O(items + containers).
fn total_weight(items: &[Value], containers: &[Value], unit: &str) -> Checked {
    let ticks = |holder: &Value, name: &str| {
        present(holder.get(name))
            .and_then(|value| measure_ticks(value, "g", MeasureKind::Weight).ok())
            .unwrap_or(0)
    };
    let heaviest_tare = containers
        .iter()
        .filter_map(Value::as_object)
        .map(|container| heaviest_tare(container, unit))
        .max()
        .unwrap_or(0);
    let total = items.iter().fold(heaviest_tare, |total, item| {
        let quantity = present(item.get("quantity"))
            .and_then(json_integer)
            .map_or(1, i128::from);
        total.saturating_add(ticks(item, "weight").saturating_mul(quantity))
    });
    if total > i128::from(MAX_WEIGHT_TICKS) {
        return Err(RequestError::new(
            "above_maximum",
            "/items",
            format!("must weigh at most {MAX_WEIGHT_TICKS} ticks in all, with the heaviest tare"),
        ));
    }
    Ok(())
}

/// M3: the most money the containers `item_count` items can open could sum to in a packing
/// score, against `MAX_EXACT_MAGNITUDE` -- container cost first, then the landed charge. Each
/// container is `(quantity, dearest cost_minor, dearest landed charge)`. Shared with the typed
/// request path. `O(c log c)` for `c` containers.
pub(crate) fn total_money_minor(
    item_count: i128,
    containers: &[(Option<i128>, i128, i128)],
) -> Checked {
    type Select = fn(&(Option<i128>, i128, i128)) -> i128;
    let kinds: [(Select, &str); 2] = [
        (|entry| entry.1, "must cost"),
        (|entry| entry.2, "must bill"),
    ];
    for (select, message) in kinds {
        let mut ordered = containers.to_vec();
        ordered.sort_by_key(|entry| std::cmp::Reverse(select(entry)));
        let mut remaining = item_count;
        let mut total = 0_i128;
        for entry in &ordered {
            if remaining <= 0 {
                break;
            }
            let opened = entry
                .0
                .map_or(remaining, |quantity| quantity.min(remaining));
            total = total.saturating_add(opened.saturating_mul(select(entry)));
            remaining -= opened;
        }
        if total > i128::from(MAX_EXACT_MAGNITUDE) {
            return Err(RequestError::new(
                "above_maximum",
                "/containers",
                format!(
                    "{message} at most {MAX_EXACT_MAGNITUDE} minor units in all across the containers the items can open"
                ),
            ));
        }
    }
    Ok(())
}

fn total_money(items: &[Value], containers: &[Value], unit: &str) -> Checked {
    let item_count = items
        .iter()
        .map(|item| {
            present(item.get("quantity"))
                .and_then(json_integer)
                .map_or(1, i128::from)
        })
        .fold(0_i128, i128::saturating_add);
    let stock = containers
        .iter()
        .map(|container| {
            let map = container.as_object();
            let fee = map
                .and_then(|map| present(map.get("cost_minor")))
                .and_then(json_integer)
                .unwrap_or(0);
            let cost = match map.and_then(|map| present(map.get("made_to_measure"))) {
                Some(machine) => {
                    let price = present(machine.get("cost_per_square_metre_minor"))
                        .and_then(json_integer)
                        .unwrap_or(0);
                    let inner = map.map_or([0, 0, 0], |map| inner_ticks(map, unit));
                    MadeToMeasure {
                        minimum: [0; 3],
                        increment: [1; 3],
                        cost_per_square_metre_minor: price,
                        tare_per_square_metre: 0,
                        outer_allowance: [0; 3],
                    }
                    .largest_box_cost_minor(
                        [inner[0] as i64, inner[1] as i64, inner[2] as i64],
                        fee,
                    )
                }
                None => i128::from(fee),
            };
            let landed = map
                .and_then(|map| present(map.get("rate_table")))
                .and_then(Value::as_object)
                .map_or(0, |table| {
                    let integer_of = |name: &str| {
                        present(table.get(name))
                            .and_then(json_integer)
                            .map_or(0, i128::from)
                    };
                    present(table.get("prices_minor"))
                        .and_then(Value::as_array)
                        .and_then(|prices| prices.iter().filter_map(json_integer).max())
                        .map_or(0, |top| {
                            top_bracket_landed_minor(
                                i128::from(top),
                                integer_of("minimum_charge_minor"),
                                integer_of("fuel_surcharge_permille"),
                            )
                        })
                });
            let quantity = map
                .and_then(|map| present(map.get("quantity")))
                .and_then(json_integer)
                .map(i128::from);
            (quantity, cost, landed)
        })
        .collect::<Vec<_>>();
    total_money_minor(item_count, &stock)
}

/// `base` extended by one RFC 6901 reference token, escaping `~` and `/` in it.
pub(crate) fn join(base: &str, part: &str) -> String {
    format!("{base}/{}", part.replace('~', "~0").replace('/', "~1"))
}

// ------------------------------------------------------------------------------ the rules

fn check_units(raw: Option<&Value>) -> Checked<&str> {
    let Some(raw) = present(raw) else {
        return Ok("mm");
    };
    let units = object(raw, "/units")?;
    // `{"length": "cm", "weight": "kg"}` used to read every bare weight as grams.
    known_fields(units, "/units", &["length"])?;
    let Some(length) = present(units.get("length")) else {
        return Ok("mm");
    };
    match length.as_str() {
        Some(unit) if MeasureKind::Length.knows_unit(unit) => Ok(unit),
        _ => Err(unknown_unit("/units/length", length)),
    }
}

fn check_output(raw: Option<&Value>) -> Checked {
    let Some(raw) = present(raw) else {
        return Ok(());
    };
    let output = object(raw, "/output")?;
    optional(output, "length_unit", "/output", |value, field| {
        one_of(value, field, &LENGTH_UNITS)
    })?;
    optional(output, "weight_unit", "/output", |value, field| {
        one_of(value, field, &WEIGHT_UNITS)
    })
}

fn check_configuration(raw: Option<&Value>, unit: &str) -> Checked {
    let Some(raw) = present(raw) else {
        return Ok(());
    };
    let configuration = object(raw, "/configuration")?;
    let at = "/configuration";
    known_fields(configuration, at, &CONFIGURATION_FIELDS)?;
    optional(configuration, "solver_profile", at, |value, field| {
        one_of(value, field, &SOLVER_PROFILES)
    })?;
    optional(configuration, "objective", at, |value, field| {
        one_of(value, field, &OBJECTIVES)
    })?;
    optional(configuration, "solvers", at, |value, field| {
        each_one_of(value, field, &SOLVERS)
    })?;
    optional(
        configuration,
        "dimensional_weight_length_unit",
        at,
        |value, field| one_of(value, field, &LENGTH_UNITS),
    )?;
    optional(
        configuration,
        "dimensional_weight_weight_unit",
        at,
        |value, field| one_of(value, field, &WEIGHT_UNITS),
    )?;
    for (name, minimum) in CONFIGURATION_INTEGERS {
        optional(configuration, name, at, |value, field| {
            integer(value, field, minimum)
        })?;
    }
    optional(
        configuration,
        "minimum_support_ratio",
        at,
        |value, field| ratio(value, field, Some(1)),
    )?;
    optional(configuration, "clearance", at, |value, field| {
        measure(value, field, MeasureKind::Length, unit)
    })?;
    optional(configuration, "require_placement_coordinates", at, boolean)?;
    let Some(effort) = present(configuration.get("effort_budget")) else {
        return Ok(());
    };
    let at = "/configuration/effort_budget";
    let budget = object(effort, at)?;
    known_fields(budget, at, &EFFORT_LIMITS)?;
    for name in EFFORT_LIMITS {
        optional(budget, name, at, |value, field| integer(value, field, 1))?;
    }
    Ok(())
}

fn check_item(raw: &Value, at: &str, unit: &str) -> Checked {
    let item = object(raw, at)?;
    required_string(item, "id", at)?;
    optional(item, "quantity", at, |value, field| {
        integer(value, field, 1)
    })?;
    dimensions(
        required(item, "dimensions", at)?,
        &join(at, "dimensions"),
        unit,
    )?;
    for name in ["weight", "max_top_load"] {
        optional(item, name, at, |value, field| {
            measure(value, field, MeasureKind::Weight, "g")
        })?;
    }
    optional(item, "nesting_height", at, |value, field| {
        measure(value, field, MeasureKind::Length, unit)?;
        nesting_below_height(value, field, item, unit)
    })?;
    for (name, minimum) in [
        ("max_stacked_items", 1),
        ("stop_index", 0),
        ("value", 0),
        ("max_compression_pressure_kpa", 0),
    ] {
        optional(item, name, at, |value, field| {
            integer(value, field, minimum)
        })?;
    }
    optional(item, "minimum_support_ratio", at, |value, field| {
        ratio(value, field, Some(1))
    })?;
    optional(item, "compression_ratio", at, |value, field| {
        ratio(value, field, None)
    })?;
    optional(item, "stacking_group", at, stacking_group_name)?;
    optional(item, "accepts_stacking_groups", at, |value, field| {
        for (index, name) in list(value, field)?.iter().enumerate() {
            stacking_group_name(name, &join(field, &index.to_string()))?;
        }
        Ok(())
    })?;
    let hull = item.get("shape_type").and_then(Value::as_str) == Some("convex_hull");
    optional(item, "allowed_rotations", at, |value, field| {
        allowed_rotations(value, field, hull)
    })?;
    optional(item, "ground_contact_rule", at, |value, field| {
        one_of(value, field, &GROUND_CONTACT_RULES)
    })?;
    optional(item, "shape_type", at, |value, field| {
        one_of(value, field, &SHAPE_TYPES)
    })?;
    optional(item, "hull_vertices", at, hull_vertex_count)?;
    for name in ITEM_TAG_LISTS {
        optional(item, name, at, tag_list)?;
    }
    for name in ITEM_BOOLEANS {
        optional(item, name, at, boolean)?;
    }
    if let Some(listed) = item.get("allowed_rotations").and_then(Value::as_array) {
        let upright = item.get("keep_upright").and_then(Value::as_bool) == Some(true);
        if !listed.iter().any(|code| {
            !upright
                || code
                    .as_str()
                    .and_then(Rotation::from_code)
                    .is_some_and(Rotation::is_upright)
        }) {
            return Err(RequestError::new(
                "invalid_value",
                join(at, "allowed_rotations"),
                "must allow at least one rotation after keep_upright",
            ));
        }
    }
    Ok(())
}

/// Only the count: the cap exists so no per-vertex work runs on an oversized hull. O(1).
fn hull_vertex_count(value: &Value, field: &str) -> Checked {
    if list(value, field)?.len() > hull::MAXIMUM_VERTICES {
        return Err(RequestError::new(
            "above_maximum",
            field,
            hull::TOO_MANY_VERTICES,
        ));
    }
    Ok(())
}

/// Only JSON `true`/`false`: reading anything else as its default would pack `"no"` as if
/// the field were absent. O(1).
fn boolean(value: &Value, field: &str) -> Checked {
    if value.is_boolean() {
        return Ok(());
    }
    Err(wrong_type(field, "must be a boolean"))
}

/// A nested copy sinks by less than its own height, or it would vanish into the one below
///. Both measures have passed their own rules already. O(1).
fn nesting_below_height(
    value: &Value,
    field: &str,
    item: &Map<String, Value>,
    unit: &str,
) -> Checked {
    let ticks = |value: &Value| measure_ticks(value, unit, MeasureKind::Length).ok();
    let height = item
        .get("dimensions")
        .and_then(|sides| sides.get("height"))
        .and_then(ticks);
    match (ticks(value), height) {
        (Some(nesting), Some(height)) if nesting >= height => Err(RequestError::new(
            "invalid_value",
            field,
            "must be less than the item's height",
        )),
        _ => Ok(()),
    }
}

fn stacking_group_name(value: &Value, field: &str) -> Checked {
    match value.as_str() {
        None => Err(wrong_type(field, "must be a string")),
        Some("") => Err(RequestError::new(
            "invalid_value",
            field,
            "must not be empty",
        )),
        Some(_) => Ok(()),
    }
}

fn check_container(raw: &Value, at: &str, unit: &str, currency: Option<&str>) -> Checked {
    let container = object(raw, at)?;
    required_string(container, "id", at)?;
    optional(container, "quantity", at, |value, field| {
        integer(value, field, 1)
    })?;
    let inner = required(container, "inner_dimensions", at)?;
    dimensions(inner, &join(at, "inner_dimensions"), unit)?;
    optional(container, "outer_dimensions", at, |value, field| {
        dimensions(value, field, unit)
    })?;
    for name in ["tare_weight", "max_payload", "max_stack_density"] {
        optional(container, name, at, |value, field| {
            measure(value, field, MeasureKind::Weight, "g")
        })?;
    }
    optional(container, "max_items", at, |value, field| {
        integer(value, field, 1)
    })?;
    optional(container, "cost_minor", at, |value, field| {
        integer(value, field, 0)
    })?;
    optional(container, "void_fill_reserve_ratio", at, |value, field| {
        ratio(value, field, Some(1))
    })?;
    optional(container, "access_directions", at, access_directions)?;
    optional(container, "tag_limits", at, tag_limits)?;
    optional(container, "tags", at, tag_list)?;
    optional(container, "rate_table", at, |value, field| {
        rate_table(value, field, currency)
    })?;
    optional(container, "obstacles", at, |value, field| {
        obstacles(value, field, unit, inner_ticks(container, unit))
    })?;
    optional(container, "deformable_boundary", at, |value, field| {
        deformable_boundary(container, value, field, at, unit)
    })?;
    optional(container, "made_to_measure", at, |value, field| {
        made_to_measure(container, value, field, at, unit)
    })?;
    optional(container, "pallet_overhang_limit", at, |value, field| {
        pallet_overhang_limit(container, value, field, unit)
    })?;
    optional(container, "axles", at, |value, field| {
        axles(value, field, unit, inner_ticks(container, unit)[0])
    })
}

/// The front and the rear axle, in that order, on the container's own length. Run last of the
/// container fields, so an existing error always wins. `O(1)`.
fn axles(raw: &Value, field: &str, unit: &str, length: i128) -> Checked {
    let entries = list(raw, field)?;
    let invalid = |detail: &str| Err(RequestError::new("invalid_value", field, detail));
    if entries.len() != 2 {
        return invalid("must list exactly the front and the rear axle");
    }
    let mut positions = [0; 2];
    for (index, entry) in entries.iter().enumerate() {
        let at = join(field, &index.to_string());
        let axle = object(entry, &at)?;
        let position = required(axle, "position", &at)?;
        let position_at = join(&at, "position");
        measure(position, &position_at, MeasureKind::Length, unit)?;
        optional(axle, "max_load", &at, |value, field| {
            measure(value, field, MeasureKind::Weight, "g")
        })?;
        positions[index] = measure_ticks(position, unit, MeasureKind::Length)
            .map_err(|_| wrong_type(&position_at, "must be a measure"))?;
    }
    let [front, rear] = positions;
    if front >= rear {
        return invalid("must place the front axle nearer the origin than the rear axle");
    }
    if rear > length {
        return invalid("must lie within inner_dimensions length");
    }
    Ok(())
}

/// The two axes `pallet_overhang_limit` requires, in the order they are checked.
const PALLET_OVERHANG_FIELDS: [&str; 2] = ["length", "width"];

/// Both axes, each a non-negative length, then the solving frame
/// `(L + 2l, W + 2w, H)` held to the ceiling of any box. Run after every other container
/// field. `O(1)`.
fn pallet_overhang_limit(
    container: &Map<String, Value>,
    raw: &Value,
    field: &str,
    unit: &str,
) -> Checked {
    let limit = object(raw, field)?;
    known_fields(limit, field, &PALLET_OVERHANG_FIELDS)?;
    for axis in PALLET_OVERHANG_FIELDS {
        let value = required(limit, axis, field)?;
        measure(value, &join(field, axis), MeasureKind::Length, unit)?;
    }
    let overhang = |axis: &str| {
        limit
            .get(axis)
            .and_then(|value| measure_ticks(value, unit, MeasureKind::Length).ok())
            .unwrap_or(0)
    };
    let inner = inner_ticks(container, unit);
    box_ticks(
        [
            inner[0] + 2 * overhang("length"),
            inner[1] + 2 * overhang("width"),
            inner[2],
        ],
        field,
    )
}

/// A box's sides in ticks, held to the admission ceiling as the request spells them: each
/// side, then what they enclose. `O(1)`.
fn box_ticks(sides: [i128; 3], at: &str) -> Checked {
    for (side, ticks) in SIDES.into_iter().zip(sides) {
        if ticks > i128::from(MAX_LENGTH_TICKS) {
            return Err(too_long(&join(at, side)));
        }
    }
    if sides
        .iter()
        .try_fold(1_i128, |volume, side| volume.checked_mul(*side))
        .is_none_or(|volume| volume > MAX_VOLUME_TICKS3)
    {
        return Err(RequestError::new(
            "above_maximum",
            at,
            "must enclose at most 10^30 cubic ticks",
        ));
    }
    Ok(())
}

/// Every key the request schema's `made_to_measure` declares; it sets `additionalProperties: false`.
const MADE_TO_MEASURE_FIELDS: [&str; 5] = [
    "cost_per_square_metre_minor",
    "increment",
    "minimum",
    "outer_allowance",
    "tare_per_square_metre",
];

/// The made-to-measure block's shape top to bottom, then each axis's four rules,
/// then the price ceiling. Run after every other container field, so an existing error
/// always wins. `O(1)`.
fn made_to_measure(
    container: &Map<String, Value>,
    raw: &Value,
    field: &str,
    at: &str,
    unit: &str,
) -> Checked {
    let machine = object(raw, field)?;
    known_fields(machine, field, &MADE_TO_MEASURE_FIELDS)?;
    for name in ["minimum", "increment"] {
        required(machine, name, field)?;
    }
    for name in ["minimum", "increment", "outer_allowance"] {
        optional(machine, name, field, |value, at| {
            sides(value, at, unit, false)
        })?;
    }
    optional(
        machine,
        "cost_per_square_metre_minor",
        field,
        |value, at| integer(value, at, 0),
    )?;
    optional(machine, "tare_per_square_metre", field, |value, at| {
        measure(value, at, MeasureKind::Weight, "g")
    })?;
    if present(container.get("outer_dimensions")).is_some() {
        return Err(RequestError::new(
            "not_allowed",
            join(at, "outer_dimensions"),
            "cannot be combined with made_to_measure",
        ));
    }
    let ticks = |name: &str, map: &Map<String, Value>| -> [i64; 3] {
        let sides = map.get(name).and_then(Value::as_object);
        std::array::from_fn(|axis| {
            sides
                .and_then(|sides| sides.get(SIDES[axis]))
                .and_then(|side| measure_ticks(side, unit, MeasureKind::Length).ok())
                // A length past `i64` is refused when the model is built.
                .map_or(0, |ticks| i64::try_from(ticks).unwrap_or(i64::MAX))
        })
    };
    let inner = ticks("inner_dimensions", container);
    let minimum = ticks("minimum", machine);
    let increment = ticks("increment", machine);
    for (axis, side) in SIDES.into_iter().enumerate() {
        let invalid = |name: &str, detail: &str| {
            Err(RequestError::new(
                "invalid_value",
                join(&join(field, name), side),
                detail,
            ))
        };
        if minimum[axis] == 0 {
            return invalid("minimum", "must be positive");
        }
        if increment[axis] == 0 {
            return invalid("increment", "must be positive");
        }
        if minimum[axis] > inner[axis] {
            return invalid("minimum", "exceeds inner_dimensions");
        }
        if (inner[axis] - minimum[axis]) % increment[axis] != 0 {
            return invalid(
                "increment",
                "does not divide inner_dimensions minus minimum",
            );
        }
    }
    let price = present(machine.get("cost_per_square_metre_minor"))
        .and_then(json_integer)
        .unwrap_or(0);
    let fee = present(container.get("cost_minor"))
        .and_then(json_integer)
        .unwrap_or(0);
    let largest = MadeToMeasure {
        minimum,
        increment,
        cost_per_square_metre_minor: price,
        tare_per_square_metre: 0,
        outer_allowance: [0, 0, 0],
    }
    .largest_box_cost_minor(inner, fee);
    if largest > i128::from(MAX_EXACT_MAGNITUDE) {
        return Err(RequestError::new(
            "invalid_value",
            join(field, "cost_per_square_metre_minor"),
            format!("prices the largest box above {MAX_EXACT_MAGNITUDE}"),
        ));
    }
    Ok(())
}

/// The kinds `deformable_boundary` admits; `gusseted_bag` since 1.10.
const DEFORMABLE_BOUNDARY_KINDS: [&str; 2] = ["flat_bag", GUSSETED_BAG];
const GUSSETED_BAG: &str = "gusseted_bag";
/// The keys a gusseted bag's boundary may carry (1.10 side gusset; 1.11 bottom gusset and
/// orientation).
const GUSSETED_BAG_FIELDS: [&str; 4] = [
    "bottom_gusset_depth",
    "kind",
    "orientation",
    "side_gusset_depth",
];
/// How a gusseted bag may be packed.
const BAG_ORIENTATIONS: [&str; 2] = ["flat", STANDING];
const STANDING: &str = "standing";
/// Container fields a flat bag refuses, in reporting order (docs/DEFORMABLE-CONTAINERS.md).
const BAG_EXCLUSIONS: [&str; 8] = [
    "obstacles",
    "axles",
    "access_directions",
    "max_stack_density",
    "outer_dimensions",
    "void_fill_reserve_ratio",
    "made_to_measure",
    "pallet_overhang_limit",
];

/// The boundary object top to bottom -- kind, unknown keys, the gussets, the orientation --
/// then the container fields a bag refuses. `O(1)`.
fn deformable_boundary(
    container: &Map<String, Value>,
    raw: &Value,
    field: &str,
    at: &str,
    unit: &str,
) -> Checked {
    let boundary = object(raw, field)?;
    let kind = required(boundary, "kind", field)?;
    one_of(kind, &join(field, "kind"), &DEFORMABLE_BOUNDARY_KINDS)?;
    let gusseted = kind.as_str() == Some(GUSSETED_BAG);
    let known: &[&str] = if gusseted {
        &GUSSETED_BAG_FIELDS
    } else {
        &["kind"]
    };
    known_fields(boundary, field, known)?;
    if gusseted {
        gusseted_bag(container, boundary, field, unit)?;
    }
    for name in BAG_EXCLUSIONS {
        if set_beside_a_bag(name, present(container.get(name))) {
            return Err(RequestError::new(
                "not_allowed",
                join(at, name),
                "cannot be combined with deformable_boundary",
            ));
        }
    }
    Ok(())
}

/// The side gusset, then the bottom one, each a positive length within its fold; with
/// neither, the side gusset is reported missing as in 1.10. Then the orientation, and a
/// standing bag's bottom gusset. `O(1)`.
fn gusseted_bag(
    container: &Map<String, Value>,
    boundary: &Map<String, Value>,
    field: &str,
    unit: &str,
) -> Checked {
    let side = present(boundary.get("side_gusset_depth"));
    let bottom = present(boundary.get("bottom_gusset_depth"));
    if side.is_none() && bottom.is_none() {
        required(boundary, "side_gusset_depth", field)?;
    }
    let inner = inner_ticks(container, unit);
    if let Some(side) = side {
        gusset_depth(
            side,
            &join(field, "side_gusset_depth"),
            inner[1],
            "exceeds inner_dimensions width",
            unit,
        )?;
    }
    if let Some(bottom) = bottom {
        gusset_depth(
            bottom,
            &join(field, "bottom_gusset_depth"),
            2 * inner[0],
            "exceeds twice inner_dimensions length",
            unit,
        )?;
    }
    let Some(orientation) = present(boundary.get("orientation")) else {
        return Ok(());
    };
    one_of(orientation, &join(field, "orientation"), &BAG_ORIENTATIONS)?;
    if orientation.as_str() == Some(STANDING) && bottom.is_none() {
        return Err(RequestError::new(
            "missing_field",
            join(field, "bottom_gusset_depth"),
            "is required when orientation is standing",
        ));
    }
    Ok(())
}

/// A length, positive once read in ticks, and no deeper than its fold allows.
fn gusset_depth(value: &Value, field: &str, deepest: i128, too_deep: &str, unit: &str) -> Checked {
    measure(value, field, MeasureKind::Length, unit)?;
    let depth = measure_ticks(value, unit, MeasureKind::Length).unwrap_or(0);
    if depth == 0 {
        return Err(RequestError::new(
            "invalid_value",
            field,
            "must be positive",
        ));
    }
    if depth > deepest {
        return Err(RequestError::new("invalid_value", field, too_deep));
    }
    Ok(())
}

/// An empty obstacle list and a zero reserve change nothing, so only they are let through.
fn set_beside_a_bag(name: &str, value: Option<&Value>) -> bool {
    match (name, value) {
        (_, None) => false,
        ("obstacles", Some(value)) => value.as_array().is_some_and(|list| !list.is_empty()),
        ("void_fill_reserve_ratio", Some(value)) => value.as_f64().is_some_and(|ratio| ratio > 0.0),
        _ => true,
    }
}

fn dimensions(raw: &Value, at: &str, unit: &str) -> Checked {
    sides(raw, at, unit, true)
}

/// A box's three sides, each a measure; a box that holds or is something has no empty side
///, while a made-to-measure step states its own rule for zero.
fn sides(raw: &Value, at: &str, unit: &str, positive: bool) -> Checked {
    let sides = object(raw, at)?;
    let mut volume = Some(1_i128);
    for side in SIDES {
        let value = required(sides, side, at)?;
        let field = join(at, side);
        measure(value, &field, MeasureKind::Length, unit)?;
        let ticks = measure_ticks(value, unit, MeasureKind::Length).ok();
        if positive && ticks == Some(0) {
            return Err(RequestError::new(
                "invalid_value",
                field,
                "must be positive",
            ));
        }
        volume = volume
            .zip(ticks)
            .and_then(|(volume, ticks)| volume.checked_mul(ticks));
    }
    if volume.is_none_or(|volume| volume > MAX_VOLUME_TICKS3) {
        return Err(RequestError::new(
            "above_maximum",
            at,
            "must enclose at most 10^30 cubic ticks",
        ));
    }
    Ok(())
}

/// Tags in code-point order, the one order all four engines can share: JavaScript lists
/// integer-like keys first, so insertion order is not it. `serde_json::Map` is a `BTreeMap`
/// (the `preserve_order` feature is off), and UTF-8 byte order is code-point order.
fn tag_limits(raw: &Value, at: &str) -> Checked {
    for (tag, limit) in object(raw, at)? {
        integer(limit, &join(at, tag), 1)?;
    }
    Ok(())
}

fn rate_table(raw: &Value, at: &str, currency: Option<&str>) -> Checked {
    let table = object(raw, at)?;
    for (name, minimum) in [("weight_brackets_g", 1), ("prices_minor", 0)] {
        let Some(values) = present(table.get(name)) else {
            continue;
        };
        let listed = join(at, name);
        for (index, value) in list(values, &listed)?.iter().enumerate() {
            integer(value, &join(&listed, &index.to_string()), minimum)?;
        }
    }
    for name in ["minimum_charge_minor", "fuel_surcharge_permille"] {
        optional(table, name, at, |value, field| integer(value, field, 0))?;
    }
    optional(table, "currency", at, |value, field| {
        rate_table_currency(currency_text(value, field)?, field, currency)
    })?;
    let integer_of = |name: &str| {
        present(table.get(name))
            .and_then(json_integer)
            .map_or(0, i128::from)
    };
    let top_price = present(table.get("prices_minor"))
        .and_then(Value::as_array)
        .and_then(|prices| prices.iter().filter_map(json_integer).max());
    match top_price {
        Some(top) => rate_table_ceiling(
            i128::from(top),
            integer_of("minimum_charge_minor"),
            integer_of("fuel_surcharge_permille"),
            at,
        ),
        None => Ok(()),
    }
}

/// M1: the dearest landed cost a table can quote -- its top price or minimum charge, plus the
/// fuel surcharge on it -- stays within 2^53 - 1, in exact arithmetic, so no engine rounds it
/// and `charge_minor` cannot overflow. A property of the table, whatever the objective.
/// Shared with the typed request path. O(1).
pub(crate) fn top_bracket_landed_minor(
    top_price: i128,
    minimum_charge: i128,
    fuel_permille: i128,
) -> i128 {
    let base = top_price.max(minimum_charge);
    base + (base * fuel_permille + 999) / 1000
}

/// The range of a typed table's integers, which `rate_table` checks on the JSON path. O(brackets).
pub(crate) fn rate_table_integers(table: &RateTable, at: &str) -> Checked {
    for (name, values, minimum) in [
        ("weight_brackets_g", &table.weight_brackets_g, 1),
        ("prices_minor", &table.prices_minor, 0),
    ] {
        let listed = join(at, name);
        for (index, value) in values.iter().enumerate() {
            exact_integer(*value, &join(&listed, &index.to_string()), minimum)?;
        }
    }
    for (name, value) in [
        ("minimum_charge_minor", table.minimum_charge_minor),
        ("fuel_surcharge_permille", table.fuel_surcharge_permille),
    ] {
        exact_integer(value, &join(at, name), 0)?;
    }
    Ok(())
}

pub(crate) fn rate_table_ceiling(
    top_price: i128,
    minimum_charge: i128,
    fuel_permille: i128,
    field: &str,
) -> Checked {
    if top_bracket_landed_minor(top_price, minimum_charge, fuel_permille)
        <= i128::from(MAX_EXACT_MAGNITUDE)
    {
        return Ok(());
    }
    Err(RequestError::new(
        "above_maximum",
        field,
        format!(
            "must price its top bracket at most {MAX_EXACT_MAGNITUDE} minor units with the fuel surcharge"
        ),
    ))
}

fn currency_code(value: &Value, field: &str) -> Checked {
    currency_shape(currency_text(value, field)?, field)
}

fn currency_text<'a>(value: &'a Value, field: &str) -> Checked<&'a str> {
    value
        .as_str()
        .ok_or_else(|| wrong_type(field, "must be a string"))
}

/// An ISO 4217 shape, `^[A-Z]{3}$`, with no code list: the engines never convert, so a code
/// they do not know is still one they can echo. ASCII capitals only. O(1).
pub(crate) fn currency_shape(code: &str, field: &str) -> Checked {
    if code.len() == 3 && code.bytes().all(|letter| letter.is_ascii_uppercase()) {
        return Ok(());
    }
    Err(RequestError::new(
        "invalid_value",
        field,
        "must be three capital letters (ISO 4217)",
    ))
}

/// A rate table prices in the request's currency or says nothing: a table in another one
/// would be ranked as though its minor units were the request's. Shared with the typed
/// request path. O(1).
pub(crate) fn rate_table_currency(code: &str, field: &str, currency: Option<&str>) -> Checked {
    currency_shape(code, field)?;
    let Some(currency) = currency else {
        return Err(RequestError::new(
            "missing_field",
            "/currency",
            "is required when a rate_table declares a currency",
        ));
    };
    if code == currency {
        return Ok(());
    }
    Err(RequestError::new(
        "not_allowed",
        field,
        format!(
            "must equal the request currency {}",
            json_spelling(&Value::from(currency))
        ),
    ))
}

fn obstacles(raw: &Value, at: &str, unit: &str, inner: [i128; 3]) -> Checked {
    for (index, entry) in list(raw, at)?.iter().enumerate() {
        let here = join(at, &index.to_string());
        let obstacle = object(entry, &here)?;
        placed_box(obstacle, &here, unit, inner)?;
        if let Some(extra) = present(obstacle.get("additional_boxes")) {
            let boxes = join(&here, "additional_boxes");
            for (position, part) in list(extra, &boxes)?.iter().enumerate() {
                let part_at = join(&boxes, &position.to_string());
                placed_box(object(part, &part_at)?, &part_at, unit, inner)?;
            }
        }
    }
    Ok(())
}

/// An optional `origin` and required `dimensions`: an obstacle, or one more box of it
///, whose measures are read in the request's unit like every other length, and
/// which lies inside the container.
fn placed_box(entry: &Map<String, Value>, here: &str, unit: &str, inner: [i128; 3]) -> Checked {
    let origin = present(entry.get("origin"));
    if let Some(origin) = origin {
        let origin_at = join(here, "origin");
        let point = object(origin, &origin_at)?;
        for axis in AXES {
            optional(point, axis, &origin_at, |value, field| {
                measure(value, field, MeasureKind::Length, unit)
            })?;
        }
    }
    let sides = required(entry, "dimensions", here)?;
    dimensions(sides, &join(here, "dimensions"), unit)?;
    let ticks = |value: Option<&Value>| {
        value.map_or(0, |value| {
            measure_ticks(value, unit, MeasureKind::Length).unwrap_or(0)
        })
    };
    for (index, axis) in AXES.iter().enumerate() {
        let start = ticks(origin.and_then(|origin| present(origin.get(*axis))));
        if start + ticks(sides.get(SIDES[index])) > inner[index] {
            return Err(RequestError::new(
                "invalid_value",
                here,
                "lies outside inner_dimensions",
            ));
        }
    }
    Ok(())
}

/// A container's inner sides in ticks, already checked by the time its obstacles are.
fn inner_ticks(container: &Map<String, Value>, unit: &str) -> [i128; 3] {
    SIDES.map(|side| {
        container
            .get("inner_dimensions")
            .and_then(|sides| sides.get(side))
            .and_then(|value| measure_ticks(value, unit, MeasureKind::Length).ok())
            .unwrap_or(0)
    })
}

/// Checked once every entry is well formed, so the later of two equal ids is the one named.
fn require_unique_ids(entries: &[Value], key: &str) -> Checked {
    let mut seen = BTreeSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let id = entry["id"].as_str().unwrap_or_default();
        if !seen.insert(id) {
            return Err(RequestError::new(
                "duplicate_id",
                format!("/{key}/{index}/id"),
                format!("repeats the id {}", json_spelling(&entry["id"])),
            ));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------ primitives

/// What `integer` accepts, for a value that is already an integer.
fn exact_integer(value: i64, field: &str, minimum: i64) -> Checked {
    if value < minimum {
        Err(below_minimum(field, minimum))
    } else if value.unsigned_abs() > MAX_EXACT_MAGNITUDE {
        Err(past_exact_magnitude(field))
    } else {
        Ok(())
    }
}

fn past_exact_magnitude(field: &str) -> RequestError {
    RequestError::new(
        "above_maximum",
        field,
        format!("must be at most {MAX_EXACT_MAGNITUDE}"),
    )
}

fn integer(value: &Value, field: &str, minimum: i64) -> Checked {
    match json_integer(value) {
        Some(number) if number < minimum => Err(below_minimum(field, minimum)),
        Some(_) => Ok(()),
        None => Err(non_integer(value, field, minimum)),
    }
}

/// A whole number past 2^53 - 1 is out of range, not mistyped: say which way it is out.
fn non_integer(value: &Value, field: &str, minimum: i64) -> RequestError {
    let Value::Number(number) = value else {
        return wrong_type(field, "must be an integer");
    };
    let below = if let Some(integer) = number.as_i64() {
        integer < minimum
    } else if number.is_u64() {
        false
    } else {
        let float = number.as_f64().unwrap_or(f64::NAN);
        if !float.is_finite() || float.fract() != 0.0 {
            return wrong_type(field, "must be an integer");
        }
        float < minimum as f64
    };
    if below {
        below_minimum(field, minimum)
    } else {
        past_exact_magnitude(field)
    }
}

fn ratio(value: &Value, field: &str, maximum: Option<i64>) -> Checked {
    let Some(number) = value.as_f64() else {
        return Err(wrong_type(field, "must be a number"));
    };
    if number < 0.0 {
        return Err(below_minimum(field, 0));
    }
    match maximum {
        Some(maximum) if number > maximum as f64 => Err(RequestError::new(
            "above_maximum",
            field,
            format!("must be at most {maximum}"),
        )),
        _ => Ok(()),
    }
}

/// The schema closes this object: a key it does not name is refused, never ignored. The first
/// unknown key in code-point order is named, the order every engine can share.
fn known_fields(map: &Map<String, Value>, at: &str, known: &[&str]) -> Checked {
    match unknown_keys(map, known).first() {
        Some(key) => Err(RequestError::new(
            "not_allowed",
            join(at, key),
            "is not a known field",
        )),
        None => Ok(()),
    }
}

fn one_of(value: &Value, field: &str, allowed: &[&str]) -> Checked {
    if value.as_str().is_some_and(|item| allowed.contains(&item)) {
        return Ok(());
    }
    Err(RequestError::new(
        "not_allowed",
        field,
        format!("must be one of {}", spell_names(allowed)),
    ))
}

/// A list of tags, each a string; an empty tag is a tag like any other. O(len(raw)).
fn tag_list(raw: &Value, at: &str) -> Checked {
    for (index, tag) in list(raw, at)?.iter().enumerate() {
        if !tag.is_string() {
            return Err(wrong_type(
                &join(at, &index.to_string()),
                "must be a string",
            ));
        }
    }
    Ok(())
}

fn each_one_of(raw: &Value, at: &str, allowed: &[&str]) -> Checked {
    for (index, value) in list(raw, at)?.iter().enumerate() {
        one_of(value, &join(at, &index.to_string()), allowed)?;
    }
    Ok(())
}

/// Each code from the item's vocabulary (1.10): all 24 for a hull, the six legacy codes for
/// anything else, where a signed code is a rule broken rather than an unknown word. The shape
/// is read as written, so a shape no engine knows is not a hull. O(len(raw)).
fn allowed_rotations(raw: &Value, at: &str, hull: bool) -> Checked {
    for (index, value) in list(raw, at)?.iter().enumerate() {
        if let Some((reason, detail)) = orientation_refusal(value, hull, "") {
            return Err(RequestError::new(
                reason,
                join(at, &index.to_string()),
                detail,
            ));
        }
    }
    Ok(())
}

/// Why `value` cannot orient an item of this shape, as `(reason, detail)`, or `None` when it
/// can. `place` names the value inside the detail, the way a fixed placement or a revision
/// event words its own refusals; empty, the detail is the bare rule. Shared by every field
/// that names a requested item's orientation. O(1).
pub(crate) fn orientation_refusal(
    value: &Value,
    hull: bool,
    place: &str,
) -> Option<(&'static str, String)> {
    let reason = Rotation::refusal_reason(value.as_str(), hull)?;
    let rule = if reason == "invalid_value" {
        Rotation::SIGNED_NEEDS_A_HULL.to_owned()
    } else {
        format!(
            "must be one of {}",
            spell_names(&Rotation::vocabulary_codes(hull))
        )
    };
    let detail = match (place.is_empty(), reason) {
        (true, _) => rule,
        (false, "invalid_value") => format!("{place}: {rule}"),
        (false, _) => format!("{place} {rule}"),
    };
    Some((reason, detail))
}

fn access_directions(raw: &Value, at: &str) -> Checked {
    each_one_of(raw, at, &ACCESS_DIRECTIONS)
}

/// A measure is an integer, a string or `{value, unit}`, in a known unit, and never negative;
/// a length is at most `MAX_LENGTH_TICKS` and a weight at most `MAX_WEIGHT_TICKS`.
fn measure(value: &Value, field: &str, kind: MeasureKind, unit: &str) -> Checked {
    let length = kind == MeasureKind::Length;
    match value {
        Value::Number(_) | Value::String(_) => {}
        Value::Object(map) => require_measure_unit(map, field, kind, unit)?,
        _ => return Err(wrong_type(field, "must be a measure")),
    }
    let amount = value.get("value").unwrap_or(value);
    // A fraction in binary floating point is not the decimal the caller wrote, bare or
    // inside a measure object.
    if amount.is_f64() && json_integer(amount).is_none() && whole_beyond_exact(amount).is_none() {
        return Err(wrong_type(field, "must be a measure"));
    }
    // Past 2^53 - 1 a JSON number is the same whole number to every engine however its parser
    // stored it, and its ticks are past the ceiling in every unit.
    if length && let Some(negative) = whole_beyond_exact(amount) {
        return Err(if negative {
            negative_measure(field)
        } else {
            too_long(field)
        });
    }
    // Past 2^53 - 1 JavaScript has already rounded a JSON number before it reads it, so a
    // weight that large is written as a string, which every engine reads exactly.
    if !length && let Some(negative) = whole_beyond_exact(amount) {
        return Err(if negative {
            negative_measure(field)
        } else {
            RequestError::new(
                "invalid_value",
                field,
                format!("must be written as a string past {MAX_EXACT_MAGNITUDE}"),
            )
        });
    }
    let ceiling = if length {
        MAX_LENGTH_TICKS
    } else {
        MAX_WEIGHT_TICKS
    };
    match measure_ticks(value, unit, kind) {
        Ok(ticks) if ticks < 0 => Err(negative_measure(field)),
        Ok(ticks) if ticks > i128::from(ceiling) => Err(beyond(field, kind)),
        Ok(_) => Ok(()),
        Err(_) => match overflowed_measure(value, unit, kind, ceiling) {
            Overflowed::Negative => Err(negative_measure(field)),
            Overflowed::Beyond => Err(beyond(field, kind)),
            Overflowed::Unreadable => Err(wrong_type(field, "must be a measure")),
        },
    }
}

fn beyond(field: &str, kind: MeasureKind) -> RequestError {
    match kind {
        MeasureKind::Length => too_long(field),
        MeasureKind::Weight => RequestError::new(
            "above_maximum",
            field,
            format!("must be at most {MAX_WEIGHT_TICKS} ticks"),
        ),
    }
}

/// `Some(is negative)` for a whole JSON number past 2^53 - 1.
fn whole_beyond_exact(value: &Value) -> Option<bool> {
    let Value::Number(number) = value else {
        return None;
    };
    let beyond = if let Some(integer) = number.as_i64() {
        integer.unsigned_abs() > MAX_EXACT_MAGNITUDE
    } else if let Some(integer) = number.as_u64() {
        integer > MAX_EXACT_MAGNITUDE
    } else {
        let float = number.as_f64()?;
        float.is_finite() && float.fract() == 0.0 && float.abs() > MAX_EXACT_MAGNITUDE as f64
    };
    beyond.then(|| number.as_f64().is_some_and(|float| float < 0.0))
}

fn negative_measure(field: &str) -> RequestError {
    RequestError::new("negative_measure", field, "cannot be negative")
}

fn too_long(field: &str) -> RequestError {
    RequestError::new(
        "above_maximum",
        field,
        format!("must be at most {MAX_LENGTH_TICKS} ticks"),
    )
}

fn require_measure_unit(
    map: &Map<String, Value>,
    field: &str,
    kind: MeasureKind,
    unit: &str,
) -> Checked {
    if !map.contains_key("value") {
        return Err(wrong_type(field, "must be a measure"));
    }
    let default = Value::String(unit.to_owned());
    // Present-but-null is a stated unit, and not one anybody knows.
    let stated = map.get("unit").unwrap_or(&default);
    match stated.as_str() {
        Some(stated) if kind.knows_unit(stated) => Ok(()),
        _ => Err(unknown_unit(field, stated)),
    }
}

// ------------------------------------------------------------------------------ plumbing

/// Absent and JSON `null` are the same: the field's default.
fn present(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

fn optional(
    container: &Map<String, Value>,
    name: &str,
    at: &str,
    check: impl FnOnce(&Value, &str) -> Checked,
) -> Checked {
    match present(container.get(name)) {
        Some(value) => check(value, &join(at, name)),
        None => Ok(()),
    }
}

fn required<'a>(container: &'a Map<String, Value>, name: &str, at: &str) -> Checked<&'a Value> {
    present(container.get(name))
        .ok_or_else(|| RequestError::new("missing_field", join(at, name), "is required"))
}

fn required_list<'a>(
    container: &'a Map<String, Value>,
    name: &str,
    at: &str,
) -> Checked<&'a [Value]> {
    list(required(container, name, at)?, &join(at, name))
}

fn required_string(container: &Map<String, Value>, name: &str, at: &str) -> Checked {
    if required(container, name, at)?.is_string() {
        return Ok(());
    }
    Err(wrong_type(&join(at, name), "must be a string"))
}

fn object<'a>(value: &'a Value, field: &str) -> Checked<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| wrong_type(field, "must be an object"))
}

fn list<'a>(value: &'a Value, field: &str) -> Checked<&'a [Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| wrong_type(field, "must be a list"))
}

fn wrong_type(field: &str, detail: &str) -> RequestError {
    RequestError::new("wrong_type", field, detail)
}

fn below_minimum(field: &str, minimum: i64) -> RequestError {
    RequestError::new(
        "below_minimum",
        field,
        format!("must be at least {minimum}"),
    )
}

fn unknown_unit(field: &str, stated: &Value) -> RequestError {
    RequestError::new(
        "invalid_unit",
        field,
        format!("has an unknown unit {}", json_spelling(stated)),
    )
}

#[cfg(test)]
mod billed_weight_tests {
    use super::*;
    use crate::units::Length;

    #[test]
    fn the_wide_product_is_exact_past_128_bits() {
        assert_eq!(wide_product(u128::MAX, u128::MAX), (u128::MAX - 1, 1));
        assert_eq!(wide_product(1 << 64, 1 << 64), (1, 0));
        assert_eq!(wide_product(3, 5), (0, 15));
    }

    #[test]
    fn a_dimensional_weight_is_exact_when_its_product_passes_any_native_integer() {
        let side = 1_u128 << 53;
        // floor(2^159 * 8000 / (4876800^3 * (2^53 - 1))), computed with arbitrary-precision integers.
        let ticks = capped_dimensional_weight([side, side, side], (1 << 53) - 1, "ft", "mg");
        assert_eq!(ticks, 5_595_832_308_294_361);
    }

    #[test]
    fn a_dimensional_weight_past_the_ceiling_is_held_just_above_it() {
        let side = 1000 * Length::TICKS_PER_MM as u128;
        assert_eq!(
            capped_dimensional_weight([side, side, side], 1, "mm", "lb"),
            3_628_738_960_000_000_000
        );
        let twice = 2 * side;
        assert_eq!(
            capped_dimensional_weight([twice, twice, twice], 1, "mm", "lb"),
            i128::from(MAX_WEIGHT_TICKS) + 1
        );
    }
}

/// and at admission alone: nothing here packs, so a million units are only ever
/// a number in a quantity field.
#[cfg(test)]
mod admission_ceiling_tests {
    use super::*;
    use serde_json::json;

    fn units(quantities: &[u64]) -> Value {
        let items: Vec<Value> = quantities
            .iter()
            .enumerate()
            .map(|(index, quantity)| {
                json!({"id": format!("cube-{index}"), "quantity": quantity, "weight": "1000",
                       "dimensions": {"length": "100", "width": "100", "height": "100"}})
            })
            .collect();
        json!({"items": items,
               "containers": [{"id": "box", "inner_dimensions": {"length": "200", "width": "200", "height": "200"}}],
               "configuration": {"solver_profile": "fast"}})
    }

    fn split(total: u64, lines: u64) -> Vec<u64> {
        (0..lines)
            .map(|line| total / lines + u64::from(line < total % lines))
            .collect()
    }

    #[test]
    fn a_total_at_or_below_the_units_ceiling_is_admitted_as_one_line_or_many() {
        for total in [999_999, 1_000_000] {
            for lines in [1, 2, 3] {
                assert!(check_request(&units(&split(total, lines))).is_ok());
            }
        }
    }

    #[test]
    fn a_total_one_past_the_units_ceiling_is_refused_at_items() {
        for lines in [1, 2, 3] {
            let error = check_request(&units(&split(1_000_001, lines))).unwrap_err();
            assert_eq!(
                (error.reason(), error.field(), error.to_string()),
                (
                    "above_maximum",
                    "/items",
                    "invalid_request: /items: must hold at most 1000000 units in all".to_owned()
                )
            );
        }
    }

    #[test]
    fn the_units_scan_stops_at_the_row_that_passes_the_ceiling() {
        let mut seen = Vec::new();
        let rows = [600_000_i128, 400_001, 1, 1]
            .into_iter()
            .inspect(|row| seen.push(*row));
        assert!(total_item_units(rows).is_err());
        assert_eq!(seen, [600_000, 400_001]);
    }

    fn billed(boxes: &[(u64, Option<u64>)], objective: &str, limit: Option<u64>) -> Value {
        let side = |size: u64| json!({"length": size.to_string(), "width": size.to_string(), "height": size.to_string()});
        let containers: Vec<Value> = boxes
            .iter()
            .enumerate()
            .map(|(index, (size, stock))| {
                let mut entry = json!({"id": format!("box-{index}"), "inner_dimensions": side(*size)});
                if let Some(stock) = stock {
                    entry["quantity"] = json!(stock);
                }
                if objective == "lowest_landed_cost" {
                    entry["rate_table"] = json!({"weight_brackets_g": [1000, 500_000_000_000_u64], "prices_minor": [500, 900]});
                }
                entry
            })
            .collect();
        json!({"items": [{"id": "cube", "quantity": 3, "weight": "1000", "dimensions": side(100)}],
               "containers": containers,
               "configuration": {"solver_profile": "fast", "objective": objective, "dimensional_weight_divisor": 1,
                                 "dimensional_weight_length_unit": "mm", "dimensional_weight_weight_unit": "lb",
                                 "max_containers": limit}})
    }

    fn is_billed_refusal(request: &Value) -> bool {
        check_request(request)
            .is_err_and(|error| error.field() == "/containers" && error.reason() == "above_maximum")
    }

    #[test]
    fn a_limit_below_the_boxes_the_stock_could_open_charges_only_that_many() {
        for objective in ["shipping_cost", "lowest_landed_cost"] {
            for limit in [1, 2] {
                assert!(check_request(&billed(&[(1000, Some(3))], objective, Some(limit))).is_ok());
            }
            for limit in [Some(3), Some(5), None] {
                assert!(is_billed_refusal(&billed(
                    &[(1000, Some(3))],
                    objective,
                    limit
                )));
            }
        }
        assert!(check_request(&billed(&[(1000, None)], "shipping_cost", Some(1))).is_ok());
        assert!(is_billed_refusal(&billed(
            &[(1000, None)],
            "shipping_cost",
            Some(3)
        )));
        assert!(is_billed_refusal(&billed(
            &[(1000, None)],
            "shipping_cost",
            None
        )));
    }

    #[test]
    fn the_dearest_types_are_charged_first_whatever_the_catalogue_order() {
        for order in [
            [(1300, Some(1)), (1000, Some(3))],
            [(1000, Some(3)), (1300, Some(1))],
        ] {
            assert!(check_request(&billed(&order, "shipping_cost", Some(1))).is_ok());
            assert!(is_billed_refusal(&billed(&order, "shipping_cost", Some(2))));
        }
        assert!(is_billed_refusal(&billed(
            &[(1000, Some(3)), (2000, Some(1))],
            "shipping_cost",
            Some(1)
        )));
        assert!(is_billed_refusal(&billed(
            &[(2000, Some(3))],
            "shipping_cost",
            Some(1)
        )));
    }

    #[test]
    fn the_total_stops_exactly_at_the_ceiling() {
        let ceiling = i128::from(MAX_WEIGHT_TICKS);
        assert!(total_billed_weight(3, 0, &[(None, ceiling)], Some(1)).is_ok());
        assert!(total_billed_weight(3, 0, &[(Some(3), ceiling / 2)], Some(2)).is_ok());
        assert!(total_billed_weight(3, 1, &[(None, ceiling)], Some(1)).is_err());
        assert!(total_billed_weight(3, 0, &[(Some(3), ceiling / 2 + 1)], Some(2)).is_err());
        assert!(total_billed_weight(3, 0, &[(Some(3), ceiling / 2 + 1)], None).is_err());
    }
}
