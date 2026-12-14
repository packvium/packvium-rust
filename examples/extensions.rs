//! Extension points: rules the request has no field for.
//!
//!     cargo run --example extensions
//!
//! Most packing rules are already fields on an item or a container; constraints.rs shows
//! them. This example is about the rules that are not, and it comes with an honest warning
//! about what you give up by writing one.
//!
//! **An extension point is an in-process, one-language interface.** A custom rule has no
//! representation in the JSON request, so an engine driven over JSON cannot see it, and the
//! cross-engine test suite cannot check that four engines agree about it. Use one to
//! specialise one application in Rust. A rule every caller must obey belongs in the
//! request as data instead: a `policy` rule, a tag, or a field.
//!
//! `SolverRegistry` is the Rust extension point. It holds four kinds of plug-in:
//!
//! - `PlacementConstraint`: may this item go at this point, in this rotation?
//! - `CandidateScorer`: of the allowed points, which first? Lower ranks first.
//! - `ItemOrderStrategy`: one more start order for the multi-start search.
//! - `Solver`: a whole solver, tried before the built-in ones.
//!
//! `registry.solve(&request)` runs the search with them. It is the search alone:
//! `pack_request` and `pack_json` also check the request first and re-check the answer
//! afterwards, and a registry does neither. So check the request yourself, and run
//! `IndependentValidator` on the result, as below.

use std::collections::BTreeSet;
use std::sync::Arc;

use packvium_core::{
    Candidate, CandidateScorer, ConstraintDecision, Container, Dimensions, EffortBudget,
    IndependentValidator, Item, ItemInstance, Length, PackResult, PackingConfig, PackingRequest,
    PackingResult, PlacementConstraint, Point, Rotation, SolverContext, SolverRegistry, Weight,
    pack_request,
};
use serde_json::json;

const MM: i64 = Length::TICKS_PER_MM;

// ---------------------------------------------------------------------------------
// A custom placement constraint. `max_top_load` caps what may rest on an item and
// `must_be_on_floor` pins one to the bottom, but neither says "nothing fragile above
// waist height, because that is where it gets knocked off a trolley". That is a real
// warehouse rule with no field, so it is a constraint.
//
// A constraint answers about one candidate position. It never searches. It is asked many
// thousands of times per solve, so keep it O(1) in the number of placements where you
// can. This one is: it reads the candidate's z and the item's tags, nothing else.
// ---------------------------------------------------------------------------------
struct FragileHeightLimit {
    /// Ticks, the engine's exact integer length: `Point` carries ticks too.
    limit: i64,
    tag: &'static str,
}

impl PlacementConstraint for FragileHeightLimit {
    fn evaluate(
        &self,
        _context: &SolverContext<'_>,
        item: &ItemInstance,
        point: Point,
        _rotation: Rotation,
        _dimensions: Dimensions,
    ) -> ConstraintDecision {
        if !item.item.tags.contains(self.tag) || point.z <= self.limit {
            return ConstraintDecision::allow();
        }
        ConstraintDecision::reject("fragile_too_high")
    }

    // The answer depends on the item's tags, never on which copy of it this is. Saying so
    // lets the search drop start orders that differ only in which copy goes first.
    fn distinguishes_instances(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------------
// A custom candidate scorer. The built-in ranking fills the floor first, layer by layer.
// A van loaded for several stops is often built in walls instead: fill the cab end from
// floor to roof, then the next slice, so the rear stays clear for the next pickup.
//
// The scores of every registered scorer are added, and the sum leads the ranking; the
// built-in order only breaks its ties. Lower ranks first, so a candidate whose far edge
// is nearer the cab (x = 0) wins, whatever its height.
// ---------------------------------------------------------------------------------
struct WallBuilding;

impl CandidateScorer for WallBuilding {
    fn score(
        &self,
        _context: &SolverContext<'_>,
        _item: &ItemInstance,
        candidate: &Candidate,
    ) -> i128 {
        i128::from(candidate.position.x + candidate.dimensions.length.0)
    }
}

fn length(text: &str) -> PackResult<Length> {
    Length::parse(&json!(text), "mm")
}

fn weight(text: &str) -> PackResult<Weight> {
    Weight::parse(&json!(text), "kg")
}

fn size(length_mm: &str, width_mm: &str, height_mm: &str) -> PackResult<Dimensions> {
    Ok(Dimensions {
        length: length(length_mm)?,
        width: length(width_mm)?,
        height: length(height_mm)?,
    })
}

fn tagged(item: Item, tag: &str) -> Item {
    Item {
        tags: BTreeSet::from([tag.to_owned()]),
        ..item
    }
}

/// Counted work bounds the search, so the answer is the same on every host; the time limit
/// is only a safety fuse.
fn request(items: Vec<Item>, containers: Vec<Container>) -> PackingRequest {
    PackingRequest {
        items,
        containers,
        config: PackingConfig {
            time_limit_ms: 60_000,
            effort_budget: Some(EffortBudget {
                max_candidates_evaluated: Some(1_000_000),
                max_placement_attempts: Some(1_000_000),
                max_search_nodes: Some(1_000_000),
                ..EffortBudget::default()
            }),
            ..PackingConfig::default()
        },
        output_length_unit: "mm".into(),
        output_weight_unit: "kg".into(),
        catalog_versions_used: Vec::new(),
        currency: None,
        fixed_placements: Vec::new(),
        fixed_containers: Vec::new(),
    }
}

/// The registry skips the engine's own last check, so make it here. A plug-in that
/// breaks a built-in rule would otherwise hand back a plan nobody can load.
fn checked(request: &PackingRequest, result: PackingResult) -> PackingResult {
    let report = IndependentValidator.validate(request, &result);
    println!(
        "  independent validation: {}",
        if report.valid { "valid" } else { "INVALID" }
    );
    result
}

fn millimetres(ticks: i64) -> i64 {
    ticks / MM
}

fn heights_of(result: &PackingResult, item_id: &str) -> Vec<i64> {
    let mut heights: Vec<i64> = result
        .containers
        .iter()
        .flat_map(|container| &container.placements)
        .filter(|placement| placement.instance.item.id == item_id)
        .map(|placement| millimetres(placement.position.z))
        .collect();
    heights.sort_unstable();
    heights
}

fn fragile_goods() -> PackResult<()> {
    // The column is only as wide as one crate, so it has to grow upwards and the rule has
    // something to refuse. A rule that never fires teaches nothing.
    let items = vec![
        Item::new("crate", size("400", "400", "300")?, weight("12")?, 3),
        // Upright, so a vase cannot be turned on its side to slip under the limit.
        Item {
            allowed_rotations: vec![Rotation::Lwh, Rotation::Wlh],
            ..tagged(
                Item::new("vase", size("400", "400", "200")?, weight("2")?, 2),
                "fragile",
            )
        },
    ];
    let column = Container {
        max_payload: Some(weight("200")?),
        quantity: Some(1),
        ..Container::new("column", size("400", "400", "1300")?)
    };
    let request = request(items, vec![column]);

    println!("fragile_too_high -- nothing fragile above 400 mm");
    let unrestricted = pack_request(&request)?;
    println!(
        "  without the rule: vases at {:?} mm",
        heights_of(&unrestricted, "vase")
    );

    let registry = SolverRegistry::default().with_constraint(Arc::new(FragileHeightLimit {
        limit: 400 * MM,
        tag: "fragile",
    }));
    let restricted = checked(&request, registry.solve(&request)?);
    println!(
        "  with the rule:    vases at {:?} mm, {} left behind",
        heights_of(&restricted, "vase"),
        restricted.unpacked.len()
    );
    for unpacked in &restricted.unpacked {
        println!(
            "      left behind: {} -- {}",
            unpacked.instance.id(),
            unpacked.reason
        );
    }
    println!("  Every point above 400 mm is refused to a vase, so the search stands the vases");
    println!("  on the floor and the crates on top of them. Nothing had to stay behind.");
    Ok(())
}

fn wall_building() -> PackResult<()> {
    // Six slots, three along the van and two high. Four parcels leave two empty. They are
    // two kinds on purpose: a load of one kind can be laid out by a closed-form grid that
    // never ranks candidates, and so never consults a scorer.
    let items = vec![
        Item::new("carton", size("300", "300", "300")?, weight("10")?, 2),
        Item::new("crate", size("300", "300", "300")?, weight("15")?, 2),
    ];
    let van = Container {
        max_payload: Some(weight("500")?),
        quantity: Some(1),
        ..Container::new("van", size("900", "300", "600")?)
    };
    let request = request(items, vec![van]);

    println!("\nwall building -- the cab is at x = 0, the doors at x = 900 mm");
    let layered = checked(&request, pack_request(&request)?);
    let registry = SolverRegistry::default().with_scorer(Arc::new(WallBuilding));
    let walls = checked(&request, registry.solve(&request)?);
    for (label, result) in [("default", &layered), ("walls", &walls)] {
        let mut spots: Vec<(i64, i64)> = result
            .containers
            .iter()
            .flat_map(|container| &container.placements)
            .map(|placement| {
                (
                    millimetres(placement.position.x),
                    millimetres(placement.position.z),
                )
            })
            .collect();
        spots.sort_unstable();
        let rear_clear = 900 - spots.iter().map(|(x, _)| x + 300).max().unwrap_or(0);
        let listed: Vec<String> = spots.iter().map(|(x, z)| format!("({x}, {z})")).collect();
        println!(
            "  {label:<8} parcels at (x, z) {}; {rear_clear} mm clear at the doors",
            listed.join(" ")
        );
    }
    Ok(())
}

fn main() -> PackResult<()> {
    fragile_goods()?;
    wall_building()?;

    println!();
    println!("Neither rule above exists in the JSON request. Hand the same order to");
    println!("pack_json, or to the Python, PHP or JavaScript engine, and you get the");
    println!("unrestricted answer. That is why a rule everyone must obey belongs in the");
    println!("request as data, not in a plug-in.");
    Ok(())
}
