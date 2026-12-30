//! `Item::new` and `Container::new`, `RateTable::new` and typed axles.
//!
//! Each promises that every field it does not take holds the value a JSON request gets when
//! it leaves that field out. Comparing the two structs field by field would only restate the
//! constructor, so the promise is checked where it matters: the same scene, built once with
//! the constructors and once as JSON that omits every optional field, packs identically.

use packvium_core::{
    Axle, Container, Dimensions, EffortBudget, HullShape, Item, LatticeSummary, Length,
    PackingConfig, PackingRequest, RateTable, Weight, pack_json, pack_request,
};
use serde_json::{Value, json};

const MM: i64 = Length::TICKS_PER_MM;

fn millimetres(length: i64, width: i64, height: i64) -> Dimensions {
    Dimensions {
        length: Length(length * MM),
        width: Length(width * MM),
        height: Length(height * MM),
    }
}

fn configuration() -> PackingConfig {
    PackingConfig {
        time_limit_ms: 60_000,
        effort_budget: Some(EffortBudget {
            max_search_nodes: Some(100_000),
            ..EffortBudget::default()
        }),
        ..PackingConfig::default()
    }
}

#[test]
fn constructed_item_and_container_pack_like_json_that_omits_every_optional_field() {
    let request = PackingRequest {
        items: vec![
            Item::new(
                "book",
                millimetres(210, 140, 30),
                Weight(650 * Weight::TICKS_PER_G),
                4,
            ),
            Item::new(
                "mug",
                millimetres(120, 90, 100),
                Weight(350 * Weight::TICKS_PER_G),
                2,
            ),
        ],
        containers: vec![Container::new("carton", millimetres(400, 300, 250))],
        config: configuration(),
        output_length_unit: "mm".into(),
        output_weight_unit: "g".into(),
        catalog_versions_used: Vec::new(),
        currency: None,
        fixed_placements: Vec::new(),
        fixed_containers: Vec::new(),
    };
    let typed = pack_request(&request)
        .expect("the typed scene packs")
        .to_json("mm", "g", false);

    let text = json!({
        "units": { "length": "mm" },
        "configuration": { "time_limit_ms": 60000, "effort_budget": { "max_search_nodes": 100000 } },
        "items": [
            { "id": "book", "quantity": 4, "weight": "650",
              "dimensions": { "length": "210", "width": "140", "height": "30" } },
            { "id": "mug", "quantity": 2, "weight": "350",
              "dimensions": { "length": "120", "width": "90", "height": "100" } }
        ],
        "containers": [
            { "id": "carton", "inner_dimensions": { "length": "400", "width": "300", "height": "250" } }
        ]
    })
    .to_string();
    let parsed: Value =
        serde_json::from_str(&pack_json(&text).expect("the JSON scene packs")).expect("JSON");

    assert_eq!(typed["containers"], parsed["containers"]);
    assert_eq!(typed["unpacked_items"], parsed["unpacked_items"]);
    assert_eq!(parsed["unpacked_items"], json!([]));
}

#[test]
fn struct_update_syntax_overrides_one_field_and_keeps_the_rest() {
    let fragile = Item {
        stackable: false,
        ..Item::new("vase", millimetres(100, 100, 100), Weight(0), 1)
    };
    assert!(!fragile.stackable);
    assert_eq!(fragile.quantity, 1);
    assert_eq!(fragile.allowed_rotations.len(), 6);

    let priced = Container {
        cost_minor: 120,
        ..Container::new("carton", millimetres(400, 300, 250))
    };
    assert_eq!(priced.cost_minor, 120);
    assert_eq!(priced.quantity, None);
    assert!(!priced.is_flat_bag());
}

fn grams(weight: i64) -> Weight {
    Weight(weight * Weight::TICKS_PER_G)
}

/// A priced trailer: with three crates aboard the rear axle would carry 3.6 kg.
fn priced_trailer(rate_table: RateTable, axles: [Axle; 2]) -> PackingRequest {
    PackingRequest {
        items: vec![Item::new(
            "crate",
            millimetres(200, 200, 200),
            grams(4_000),
            3,
        )],
        containers: vec![Container {
            rate_table: Some(rate_table),
            axles: Some(axles),
            ..Container::new("trailer", millimetres(1000, 200, 200))
        }],
        config: PackingConfig {
            objective: "lowest_landed_cost".into(),
            dimensional_weight_divisor: Some(5000),
            ..configuration()
        },
        output_length_unit: "mm".into(),
        output_weight_unit: "g".into(),
        catalog_versions_used: Vec::new(),
        currency: None,
        fixed_placements: Vec::new(),
        fixed_containers: Vec::new(),
    }
}

fn tariff() -> RateTable {
    RateTable {
        minimum_charge_minor: 650,
        fuel_surcharge_permille: 78,
        ..RateTable::new(vec![5_000, 10_000, 30_000], vec![890, 1_240, 2_050])
    }
}

fn axles() -> [Axle; 2] {
    [
        Axle {
            position: Length(0),
            max_load: None,
        },
        Axle {
            position: Length(1000 * MM),
            max_load: Some(grams(3_000)),
        },
    ]
}

#[test]
fn a_typed_rate_table_and_axles_pack_like_their_json() {
    let typed = pack_request(&priced_trailer(tariff(), axles()))
        .expect("the typed trailer packs")
        .to_json("mm", "g", false);
    let text = json!({
        "units": { "length": "mm" },
        "configuration": { "time_limit_ms": 60000, "effort_budget": { "max_search_nodes": 100000 },
                           "objective": "lowest_landed_cost", "dimensional_weight_divisor": 5000 },
        "items": [{ "id": "crate", "quantity": 3, "weight": "4000",
                    "dimensions": { "length": "200", "width": "200", "height": "200" } }],
        "containers": [{
            "id": "trailer",
            "inner_dimensions": { "length": "1000", "width": "200", "height": "200" },
            "axles": [{ "position": "0" }, { "position": "1000", "max_load": "3000" }],
            "rate_table": { "weight_brackets_g": [5000, 10000, 30000],
                            "prices_minor": [890, 1240, 2050],
                            "minimum_charge_minor": 650, "fuel_surcharge_permille": 78 }
        }]
    })
    .to_string();
    let parsed: Value =
        serde_json::from_str(&pack_json(&text).expect("the JSON trailer packs")).expect("JSON");

    for part in ["containers", "unpacked_items", "score"] {
        assert_eq!(typed[part], parsed[part], "{part}");
    }
    let loosened = [
        axles()[0],
        Axle {
            max_load: None,
            ..axles()[1]
        },
    ];
    let unlimited = pack_request(&priced_trailer(tariff(), loosened))
        .expect("the unlimited trailer packs")
        .to_json("mm", "g", false);
    assert_ne!(
        (&typed["containers"], &typed["unpacked_items"]),
        (&unlimited["containers"], &unlimited["unpacked_items"]),
        "the rear axle's limit decides this scene"
    );
}

/// `charge_minor` would read each of these as a price, so admission refuses them first.
#[test]
fn a_typed_rate_table_the_json_path_refuses_is_refused() {
    let table = RateTable::new;
    for (rate_table, expected) in [
        (table(vec![], vec![]), "at least one weight bracket"),
        (table(vec![5, 10], vec![1]), "must be the same length"),
        (table(vec![10, 5], vec![1, 2]), "strictly ascending"),
        (table(vec![5, 5], vec![1, 2]), "strictly ascending"),
        (
            table(vec![0], vec![1]),
            "/containers/0/rate_table/weight_brackets_g/0: must be at least 1",
        ),
        (
            table(vec![5, 10], vec![1, -1]),
            "/containers/0/rate_table/prices_minor/1: must be at least 0",
        ),
        (
            RateTable {
                minimum_charge_minor: -1,
                ..tariff()
            },
            "/containers/0/rate_table/minimum_charge_minor: must be at least 0",
        ),
        (
            RateTable {
                fuel_surcharge_permille: -1,
                ..tariff()
            },
            "/containers/0/rate_table/fuel_surcharge_permille: must be at least 0",
        ),
        (
            table(vec![(1 << 53) - 1, 1 << 53], vec![1, 2]),
            "/containers/0/rate_table/weight_brackets_g/1: must be at most 9007199254740991",
        ),
        (
            RateTable {
                fuel_surcharge_permille: 1 << 53,
                ..table(vec![30000], vec![0])
            },
            "/containers/0/rate_table/fuel_surcharge_permille: must be at most 9007199254740991",
        ),
    ] {
        let refusal = pack_request(&priced_trailer(rate_table, axles()))
            .expect_err(expected)
            .to_string();
        assert!(refusal.contains(expected), "{refusal}");
    }
}

#[test]
fn a_typed_axle_with_a_negative_limit_is_refused() {
    let mut negative = axles();
    negative[1].max_load = Some(Weight(-1));
    let refusal = pack_request(&priced_trailer(tariff(), negative))
        .expect_err("a negative axle limit")
        .to_string();
    assert!(
        refusal.contains("axle max_load cannot be negative"),
        "{refusal}"
    );
}

/// The types of two result fields can be written in a caller's own signatures.
#[test]
fn the_shape_types_of_a_result_can_be_named() {
    fn volume(shape: &HullShape) -> i128 {
        shape.volume
    }
    fn count(summary: Option<&LatticeSummary>) -> usize {
        summary.map_or(0, |summary| summary.count)
    }
    assert_eq!(volume(&HullShape::box_shape(2, 3, 4)), 24);
    assert_eq!(count(None), 0);
}
