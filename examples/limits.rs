//! Limits: space you cannot use, and counts you may not exceed.
//!
//!     cargo run --example limits
//!
//! Not every limit is a dimension or a weight. A van has wheel arches, a tote conveyor
//! rejects a tote with too many pieces in it, a carrier caps lithium batteries per
//! package, and the shelf holds only so many cartons. Each is a field in the request:
//!
//! - `obstacles` on a container, with `additional_boxes` for a shape made of several boxes;
//! - `max_items` on a container: pieces per container, whatever their size;
//! - `tag_limits` on a container: pieces carrying a given tag, per container;
//! - `quantity` on a container, and `configuration.max_containers`: how many may be opened;
//! - `pallet_overhang_limit` on a pallet: how far a load may pass the deck's edges;
//! - `deformable_boundary` on a mailer: a flat or gusseted bag, bounded by its film.
//!
//! The first three change *where* things go. The next two decide what happens when there
//! is nowhere left, and there the answer is an item left out, never an error. The last two
//! move the edge of the container itself.

use serde_json::{Value, json};

fn solve(
    items: &Value,
    containers: Value,
    extra: Value,
) -> Result<Value, packvium_core::PackError> {
    // Counted work decides where the search stops; the wall clock is only a safety fuse.
    let mut configuration =
        json!({ "effort_budget": { "max_candidates_evaluated": 1000000 }, "time_limit_ms": 60000 });
    merge(&mut configuration, &extra);
    let request = json!({ "units": { "length": "mm" }, "configuration": configuration,
                          "items": items, "containers": containers });
    let text = packvium_core::pack_json(&request.to_string())?;
    Ok(serde_json::from_str(&text)?)
}

/// `target` with the fields of `extra` added or replaced, like a JavaScript object spread.
fn merge(target: &mut Value, extra: &Value) {
    if let (Some(target), Some(extra)) = (target.as_object_mut(), extra.as_object()) {
        target.extend(extra.clone());
    }
}

fn with(base: &Value, extra: Value) -> Value {
    let mut merged = base.clone();
    merge(&mut merged, &extra);
    merged
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn summarize(label: &str, result: &Value) {
    let counts: Vec<String> = list(&result["containers"])
        .iter()
        .map(|container| list(&container["placements"]).len().to_string())
        .collect();
    println!(
        "  {label:<26} {} container(s) holding [{}], {} left out",
        counts.len(),
        counts.join(", "),
        list(&result["unpacked_items"]).len()
    );
    for unpacked in list(&result["unpacked_items"]) {
        println!(
            "      {:<11} {}",
            text(&unpacked["item_id"]),
            text(&unpacked["reason"])
        );
    }
}

fn section(title: &str) {
    let rule = "=".repeat(78);
    println!("\n{rule}\n{title}\n{rule}");
}

fn obstacles() -> Result<(), packvium_core::PackError> {
    section("1. Obstacles: wheel arches in the load space");

    // Two arches, 400 long, 300 wide and 300 high, one against each side wall. They are
    // one obstacle made of two boxes: `origin` and `dimensions` give the first, and each
    // entry in `additional_boxes` adds another. Nothing may overlap any of them.
    let arches = json!({
        "id": "wheel-arches",
        "origin": { "x": "800", "y": "0", "z": "0" },
        "dimensions": { "length": "400", "width": "300", "height": "300" },
        "additional_boxes": [
            { "origin": { "x": "800", "y": "900", "z": "0" },
              "dimensions": { "length": "400", "width": "300", "height": "300" } }
        ]
    });
    let van = json!({ "id": "van", "quantity": 1,
                      "inner_dimensions": { "length": "1600", "width": "1200", "height": "800" } });
    let crates = json!([{ "id": "crate", "quantity": 12, "weight": "10 kg",
                          "dimensions": { "length": "400", "width": "400", "height": "400" } }]);

    for (label, container) in [
        ("flat floor", van.clone()),
        (
            "with wheel arches",
            with(&van, json!({ "obstacles": [arches] })),
        ),
    ] {
        let result = solve(&crates, json!([container]), json!({}))?;
        let floor: Vec<&Value> = list(&result["containers"][0]["placements"])
            .iter()
            .filter(|placement| placement["position"]["z"]["ticks"] == 0)
            .collect();
        println!(
            "  {label:<18} {} crates, {} of them on the floor",
            result["summary"]["packed_item_count"],
            floor.len()
        );
        for placement in floor {
            let position = &placement["position"];
            println!(
                "      at x = {:>4}, y = {:>4} mm",
                text(&position["x"]["value"]),
                text(&position["y"]["value"])
            );
        }
    }
    println!("\n  The arches take two floor positions. One crate squeezes between them at");
    println!("  y = 300, and the other two go on top: all twelve still ship.");
    Ok(())
}

fn tote() -> Value {
    json!({ "id": "tote", "cost_minor": 100,
            "inner_dimensions": { "length": "600", "width": "400", "height": "400" } })
}

fn battery() -> Value {
    json!({ "id": "battery", "quantity": 5, "weight": "900 g", "tags": ["lithium"],
            "dimensions": { "length": "150", "width": "100", "height": "80" } })
}

fn counts() -> Result<(), packvium_core::PackError> {
    section("2. Counts per container: max_items and tag_limits");

    let jars = json!([{ "id": "jar", "quantity": 6, "weight": "500 g",
                        "dimensions": { "length": "100", "width": "100", "height": "150" } }]);
    summarize(
        "six jars, no count limit",
        &solve(&jars, json!([tote()]), json!({}))?,
    );
    summarize(
        "six jars, max_items: 4",
        &solve(
            &jars,
            json!([with(&tote(), json!({ "max_items": 4 }))]),
            json!({}),
        )?,
    );

    // A tag limit counts only the pieces carrying that tag; the chargers ride along freely.
    let batteries = json!([
        battery(),
        { "id": "charger", "quantity": 2, "weight": "200 g",
          "dimensions": { "length": "100", "width": "100", "height": "50" } }
    ]);
    summarize(
        "lithium: 2 per tote",
        &solve(
            &batteries,
            json!([with(&tote(), json!({ "tag_limits": { "lithium": 2 } }))]),
            json!({}),
        )?,
    );
    Ok(())
}

fn running_out() -> Result<(), packvium_core::PackError> {
    section("3. Running out of containers");

    let lithium_only = json!([battery()]);
    let limited = with(&tote(), json!({ "tag_limits": { "lithium": 2 } }));
    summarize(
        "unlimited totes",
        &solve(&lithium_only, json!([limited.clone()]), json!({}))?,
    );
    summarize(
        "only 2 totes in stock",
        &solve(
            &lithium_only,
            json!([with(&limited, json!({ "quantity": 2 }))]),
            json!({}),
        )?,
    );
    summarize(
        "max_containers: 2",
        &solve(
            &lithium_only,
            json!([limited]),
            json!({ "max_containers": 2 }),
        )?,
    );

    println!("\n  `quantity` is stock of one container type; `max_containers` caps the whole");
    println!("  answer across every type. Either way one battery is left out, the result says");
    println!(
        "  so, and `pack_json` returns `Ok`: a limit reached is an answer, not a bad request."
    );
    println!("  Which instance stays behind, and the reason code it is given, is the search's");
    println!("  own account and can differ between engines; that one is left out does not.");
    Ok(())
}

fn overhang() -> Result<(), packvium_core::PackError> {
    section("4. A load that overhangs its pallet");

    // A crate 50 mm longer and wider than the deck. Without a limit it does not go on at
    // all. `pallet_overhang_limit` lets the load pass the deck by the stated length at each
    // end and width at each side. Positions are measured from the corner of that overhang
    // zone, so the deck starts at x = 50, y = 50 here, and the crate centred on it sits at
    // (25, 25).
    let pallet = json!({ "id": "pallet", "max_payload": "1000 kg",
                         "inner_dimensions": { "length": "1200", "width": "800", "height": "1000" } });
    let load = json!([
        { "id": "crate", "quantity": 1, "weight": "10 kg", "allowed_rotations": ["LWH"],
          "dimensions": { "length": "1250", "width": "850", "height": "400" } },
        { "id": "carton", "quantity": 4, "weight": "5 kg",
          "dimensions": { "length": "400", "width": "300", "height": "200" } }
    ]);
    let support = json!({ "minimum_support_ratio": 0.75 });
    summarize(
        "deck only",
        &solve(&load, json!([pallet.clone()]), support.clone())?,
    );
    let overhung = solve(
        &load,
        json!([with(
            &pallet,
            json!({ "pallet_overhang_limit": { "length": "50", "width": "50" } })
        )]),
        support,
    )?;
    summarize("50 mm overhang allowed", &overhung);

    let deck = &overhung["containers"][0];
    let side = |dimensions: &Value| {
        format!(
            "{} x {}",
            text(&dimensions["length"]["value"]),
            text(&dimensions["width"]["value"])
        )
    };
    if let Some(crate_on_deck) = list(&deck["placements"])
        .iter()
        .find(|placement| placement["item_type"] == "crate")
    {
        println!(
            "      crate at ({}, {}), support_ratio {}: only the deck bears weight",
            text(&crate_on_deck["position"]["x"]["value"]),
            text(&crate_on_deck["position"]["y"]["value"]),
            text(&crate_on_deck["support_ratio"])
        );
    }
    println!(
        "      declared {} mm, achieved {} mm",
        side(&deck["inner_dimensions"]),
        side(&deck["achieved_dimensions"])
    );
    println!(
        "\n  The pallet reports its declared size and the size the load reached. It is billed,"
    );
    println!("  and handed up a nested level, at the larger of the two. A load the deck holds is");
    println!("  never overhung.");
    Ok(())
}

fn bags() -> Result<(), packvium_core::PackError> {
    section("5. Flat and gusseted bags");

    // A mailer bag is bounded by its film, not by rigid walls: the film that wraps round a
    // thicker load is film the load cannot spread across, so the load's width plus its
    // thickness may not pass the bag's flat width (and its length plus thickness, the flat
    // length). A side gusset is film folded into each edge; it opens by `side_gusset_depth`
    // and the width rule becomes `load width + thickness <= flat width + gusset`.
    let pouch = |boundary: Value| {
        json!([{ "id": "pouch", "quantity": 1, "deformable_boundary": boundary,
                 "inner_dimensions": { "length": "300", "width": "150", "height": "100" } }])
    };
    let books = json!([{ "id": "book", "quantity": 4, "weight": "300 g",
                         "allowed_rotations": ["LWH"],
                         "dimensions": { "length": "200", "width": "100", "height": "20" } }]);
    summarize(
        "flat bag",
        &solve(&books, pouch(json!({ "kind": "flat_bag" })), json!({}))?,
    );
    summarize(
        "25 mm side gusset",
        &solve(
            &books,
            pouch(json!({ "kind": "gusseted_bag", "side_gusset_depth": "25" })),
            json!({}),
        )?,
    );
    println!("\n  The flat bag closes over two books; the gusset takes a third.");

    // A bottom gusset is film folded into the base. Opened, it lets the bag stand up:
    // `"orientation": "standing"` packs it in a W x H x L frame whose floor is the opened
    // bottom, so the bag's length becomes its height. Jars that must stay upright are
    // 140 mm tall and the bag is only 120 mm thick lying flat, so flat it takes none.
    // Standing, both jars go in side by side: the side gusset widens the floor loop to
    // a + b <= W + G, and the bottom gusset the girth loop to 2(b + c) <= 2L + K.
    let stand_up = |orientation: &str| {
        json!([{ "id": "stand-up-pouch", "quantity": 1,
                 "deformable_boundary": { "kind": "gusseted_bag", "side_gusset_depth": "80",
                                          "bottom_gusset_depth": "120",
                                          "orientation": orientation },
                 "inner_dimensions": { "length": "300", "width": "200", "height": "120" } }])
    };
    let upright_jars = json!([{ "id": "jar", "quantity": 2, "weight": "400 g",
                                "keep_upright": true,
                                "dimensions": { "length": "90", "width": "90", "height": "140" } }]);
    println!();
    summarize(
        "gusseted, lying flat",
        &solve(&upright_jars, stand_up("flat"), json!({}))?,
    );
    let standing = solve(&upright_jars, stand_up("standing"), json!({}))?;
    summarize("gusseted, standing", &standing);
    let bag = &standing["containers"][0];
    let size = |dimensions: &Value| {
        format!(
            "{} x {} x {}",
            text(&dimensions["length"]["value"]),
            text(&dimensions["width"]["value"]),
            text(&dimensions["height"]["value"])
        )
    };
    println!(
        "      declared {} mm, achieved {} mm",
        size(&bag["inner_dimensions"]),
        size(&bag["achieved_dimensions"])
    );
    println!("\n  `inner_dimensions` still echoes the declared L x W x H. Placements and");
    println!("  `achieved_dimensions` are in the standing frame, so 140 is the jars' height up");
    println!("  the bag. `standing` without `bottom_gusset_depth` is refused as a bad request.");
    Ok(())
}

fn main() -> Result<(), packvium_core::PackError> {
    obstacles()?;
    counts()?;
    running_out()?;
    overhang()?;
    bags()
}
