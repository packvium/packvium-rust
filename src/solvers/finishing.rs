//! Finishing an order the effort budget cut.
//!
//! A budget spent choosing among container types leaves units behind that a few more placements
//! would ship. This step does not choose. It tops up the container opened last, then opens
//! further ones, trying at most `FINISHING_TYPES` types a round.
//!
//! An order of one item type for a box cut to measure is finished once more where that leaves
//! units, its boxes filled as a regular lattice: the search weighs every free corner
//! for each unit, so a small budget ends after a few dozen, where a lattice asks about one.
//!
//! It runs on the portfolio's best answer only, so an answer that packed everything is never
//! replaced, and each of the two passes spends at most one start's budget. That work is outside
//! the reported metrics, which stay within the caller's limits, and the answer still says
//! the budget stopped the search. A container its rate table cannot price is never kept: it
//! would turn a shippable answer into a refusal.
use super::exact::occupied_item_volume;
use super::extreme::{
    CandidateRanking, ContainerState, container_selection_key, score_solution, trial_container,
    try_pack_into, unpriceable_container,
};
use super::grid::{lattice_filled, lattice_fills};
use super::portfolio::sort_volume;
use crate::deadline::Deadline;
use crate::model::*;
use crate::solver::{CandidateScorer, PlacementConstraint};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Container types one round may try.
const FINISHING_TYPES: usize = 8;

/// How a pass fills one container.
#[derive(Clone, Copy)]
enum Filling {
    Search,
    Lattice,
}

/// `best` with its leftover units placed, when the effort budget cut it and the finished
/// order scores better; `best` as it is otherwise.
pub(super) fn finished_order(
    request: &PackingRequest,
    best: PackingResult,
    constraints: &[Arc<dyn PlacementConstraint>],
    scorers: &[Arc<dyn CandidateScorer>],
    deadline: &Deadline,
) -> PackingResult {
    if best.unpacked.is_empty()
        || !best.algorithm.effort_limit_reached
        || best.status == PackingStatus::InvalidResult
    {
        return best;
    }
    let mut greedy = request.clone();
    greedy.config.max_candidates_per_item = 1;
    greedy.config.container_plan_beam_width = 1;
    greedy.config.container_plan_node_limit = 1;
    let searched = finishing_pass(
        &greedy,
        best,
        constraints,
        scorers,
        deadline,
        Filling::Search,
    );
    let lattice_may_help =
        !searched.unpacked.is_empty() && constraints.is_empty() && scorers.is_empty();
    if !lattice_may_help || !lattice_fills(request) {
        return searched;
    }
    finishing_pass(
        &greedy,
        searched,
        constraints,
        scorers,
        deadline,
        Filling::Lattice,
    )
}

/// One pass over the leftovers of `best` under a fresh budget: the finished order where it
/// scores better, `best` as it is otherwise.
fn finishing_pass(
    request: &PackingRequest,
    best: PackingResult,
    constraints: &[Arc<dyn PlacementConstraint>],
    scorers: &[Arc<dyn CandidateScorer>],
    deadline: &Deadline,
    filling: Filling,
) -> PackingResult {
    let mut finishing = Finishing {
        request,
        filling,
        constraints,
        scorers,
        deadline: deadline.for_start(),
        metrics: SolverMetrics::default(),
        packed: best.containers.clone(),
        remaining: sort_volume(
            best.unpacked
                .iter()
                .map(|item| item.instance.clone())
                .collect(),
            &request.config.objective,
        ),
    };
    finishing.top_up_last();
    finishing.open_further();
    let Finishing {
        packed, remaining, ..
    } = finishing;

    let mut stated: BTreeMap<String, UnpackedItem> = best
        .unpacked
        .iter()
        .map(|item| (item.instance.id(), item.clone()))
        .collect();
    let unpacked = remaining
        .into_iter()
        .map(|unit| {
            stated
                .remove(&unit.id())
                .unwrap_or_else(|| UnpackedItem::new(unit, "effort_limit".into(), Vec::new()))
        })
        .collect::<Vec<_>>();
    let score = score_solution(&packed, &unpacked, &request.config);
    if score >= best.score {
        return best;
    }
    PackingResult {
        status: if unpacked.is_empty() {
            PackingStatus::Feasible
        } else {
            best.status
        },
        containers: packed,
        unpacked,
        score,
        ..best
    }
}

struct Finishing<'a> {
    request: &'a PackingRequest,
    filling: Filling,
    constraints: &'a [Arc<dyn PlacementConstraint>],
    scorers: &'a [Arc<dyn CandidateScorer>],
    deadline: Deadline,
    metrics: SolverMetrics,
    packed: Vec<PackedContainer>,
    remaining: Vec<ItemInstance>,
}

impl<'a> Finishing<'a> {
    /// Fills the container opened last again, with its own units and the leftovers: the budget
    /// may have stopped the search halfway through it. One holding fixed items stays as it is.
    fn top_up_last(&mut self) {
        if self.packed.len() <= self.request.fixed_containers.len() {
            return;
        }
        let Some(last) = self.packed.last().cloned() else {
            return;
        };
        let request = self.request;
        let Some(declared) = request
            .containers
            .iter()
            .find(|container| container.id == last.container.id)
        else {
            return;
        };
        let held = last.expand_placements();
        let held_count = held.len();
        let units = sort_volume(
            held.into_iter()
                .map(|placement| placement.instance)
                .chain(self.remaining.iter().cloned())
                .collect(),
            &request.config.objective,
        );
        if let Some((state, left)) = self.filled(declared, last.sequence, &units)
            && state.packed.placement_count() > held_count
        {
            self.packed.pop();
            self.packed.push(state.packed);
            self.remaining = left;
        }
    }

    /// One round per container, until nothing is left or nothing more opens. O(r) rounds for
    /// `r` leftover units, each at most `FINISHING_TYPES` trials.
    fn open_further(&mut self) {
        let maximum = self.request.config.max_containers.unwrap_or(usize::MAX);
        while !self.remaining.is_empty() && self.packed.len() < maximum {
            let units = std::mem::take(&mut self.remaining);
            let mut best = None;
            for container in self.types_worth_a_trial(&units) {
                let sequence = 1 + self
                    .packed
                    .iter()
                    .filter(|packed| packed.container.id == container.id)
                    .map(|packed| packed.sequence)
                    .max()
                    .unwrap_or(0);
                let Some((state, left)) = self.filled(container, sequence, &units) else {
                    continue;
                };
                let whole = left.is_empty();
                let key = container_selection_key(
                    &state,
                    left.len(),
                    units.len(),
                    &self.request.config,
                    false,
                );
                if best.as_ref().is_none_or(|(best_key, _, _)| key < *best_key) {
                    best = Some((key, state, left));
                }
                if whole {
                    break;
                }
            }
            let Some((_, state, left)) = best else {
                self.remaining = units;
                return;
            };
            self.packed.push(state.packed);
            self.remaining = left;
        }
    }

    /// One container's trial, or `None` once the step's own budget or the clock is spent, or
    /// where nothing fits or the container's rate table cannot price what does.
    fn filled(
        &mut self,
        container: &Container,
        sequence: usize,
        units: &[ItemInstance],
    ) -> Option<(ContainerState, Vec<ItemInstance>)> {
        let (request, constraints, scorers) = (self.request, self.constraints, self.scorers);
        let filling = self.filling;
        let deadline = &self.deadline;
        if deadline.expired() || deadline.effort_stops(request, &self.metrics) {
            return None;
        }
        let (state, left, _) = trial_container(
            container,
            sequence,
            units,
            request,
            deadline,
            &mut self.metrics,
            |container, sequence, items, metrics| match filling {
                Filling::Search => try_pack_into(
                    &container,
                    sequence,
                    items,
                    request,
                    constraints,
                    scorers,
                    CandidateRanking::FarCorner,
                    deadline,
                    metrics,
                ),
                Filling::Lattice => {
                    lattice_filled(container, sequence, items, request, deadline, metrics)
                }
            },
        );
        let kept = state.packed.placement_count() > 0
            && unpriceable_container(std::slice::from_ref(&state.packed), &request.config)
                .is_none();
        kept.then_some((state, left))
    }

    /// The cheapest types that could hold all of `units` by size, volume and weight, then the
    /// roomiest that could; where none could, the roomiest that hold any unit. No packing is
    /// tried here. For u units, b opened boxes, T types and d distinct items, with bounded
    /// eligibility checks, selection costs O(u log(d+1) + (b+T) log(T+1) + T*d).
    fn types_worth_a_trial(&self, units: &[ItemInstance]) -> Vec<&'a Container> {
        let request = self.request;
        let mut opened: BTreeMap<&str, usize> = BTreeMap::new();
        for packed in &self.packed {
            *opened.entry(packed.container.id.as_str()).or_default() += 1;
        }
        let mut seen = BTreeSet::new();
        let distinct = units
            .iter()
            .filter(|unit| seen.insert(unit.item.id.as_str()))
            .collect::<Vec<_>>();
        let volume = units
            .iter()
            .map(|unit| occupied_item_volume(&unit.item))
            .sum::<i128>();
        let weight = units
            .iter()
            .map(|unit| i128::from(unit.item.weight.0))
            .sum::<i128>();
        let could_hold_all = |container: &Container| {
            container.inner_dimensions.volume() >= volume
                && container
                    .max_payload
                    .is_none_or(|payload| i128::from(payload.0) >= weight)
                && distinct.iter().all(|unit| self.holds(container, unit))
        };

        let mut cheapest = request
            .containers
            .iter()
            .filter(|container| {
                container.quantity.is_none_or(|stock| {
                    opened.get(container.id.as_str()).copied().unwrap_or(0) < stock
                })
            })
            .collect::<Vec<_>>();
        let mut roomiest = cheapest.clone();
        cheapest.sort_by_key(|container| {
            (
                container.cost_minor,
                container.inner_dimensions.volume(),
                &container.id,
            )
        });
        roomiest.sort_by_key(|container| {
            (
                Reverse(container.inner_dimensions.volume()),
                container.cost_minor,
                &container.id,
            )
        });
        let mut chosen = cheapest
            .into_iter()
            .filter(|container| could_hold_all(container))
            .take(FINISHING_TYPES - 1)
            .collect::<Vec<_>>();
        if chosen.is_empty() {
            return roomiest
                .into_iter()
                .filter(|container| distinct.iter().any(|unit| self.holds(container, unit)))
                .take(FINISHING_TYPES)
                .collect();
        }
        if let Some(most_room) = roomiest
            .into_iter()
            .find(|container| could_hold_all(container))
            && chosen.iter().all(|container| container.id != most_room.id)
        {
            chosen.push(most_room);
        }
        chosen
    }

    fn holds(&self, container: &Container, unit: &ItemInstance) -> bool {
        let tags = &unit.item.eligible_container_tags;
        (tags.is_empty() || !tags.is_disjoint(&container.tags))
            && unit
                .item
                .dimensions
                .unique_rotations(&unit.item.allowed_rotations)
                .iter()
                .any(|(_, dimensions)| {
                    container.fits_alone(dimensions.expand(self.request.config.clearance))
                })
    }
}

#[cfg(test)]
mod tests {
    use crate::api::pack_json;
    use serde_json::{Value, json};

    const BUDGET: u64 = 200;

    /// Eight units and forty box types: more types than the budget can compare.
    fn order(profile: &str) -> Value {
        json!({
            "units": {"length": "mm"},
            "configuration": {
                "solver_profile": profile, "time_limit_ms": 60_000,
                "effort_budget": {"max_search_nodes": BUDGET}
            },
            "items": [
                unit("book", 3, [180, 130, 40]),
                unit("mug", 3, [110, 100, 90]),
                unit("lamp", 2, [190, 110, 100])
            ],
            "containers": (0..40).map(|index| json!({
                "id": format!("box-{index:02}"), "quantity": 4,
                "inner_dimensions": sides([200 + 6 * index, 160 + 4 * index, 120 + 3 * index])
            })).collect::<Vec<_>>()
        })
    }

    fn unit(id: &str, quantity: u32, edges: [u32; 3]) -> Value {
        json!({"id": id, "quantity": quantity, "dimensions": sides(edges)})
    }

    fn sides([length, width, height]: [u32; 3]) -> Value {
        json!({
            "length": length.to_string(), "width": width.to_string(), "height": height.to_string()
        })
    }

    fn solve(request: &Value) -> Value {
        let output = pack_json(&request.to_string()).expect("a cut order");
        serde_json::from_str(&output).expect("result JSON")
    }

    fn count(value: &Value) -> usize {
        value.as_array().expect("a list").len()
    }

    fn reasons(result: &Value) -> Vec<&str> {
        result["unpacked_items"]
            .as_array()
            .expect("a list")
            .iter()
            .filter_map(|unit| unit["reason"].as_str())
            .collect()
    }

    #[test]
    fn a_budget_spent_choosing_a_box_leaves_no_unit_behind() {
        for profile in ["fast", "balanced", "quality"] {
            let result = solve(&order(profile));
            assert_eq!(count(&result["unpacked_items"]), 0, "{profile}");
            let nodes = &result["algorithm"]["metrics"]["search_nodes_expanded"];
            assert!(nodes.as_u64().expect("a counter") <= BUDGET, "{profile}");
        }
    }

    #[test]
    fn the_answer_still_says_the_budget_stopped_it() {
        let result = solve(&order("fast"));
        assert_eq!(result["algorithm"]["effort_limit_reached"], true);
        assert_eq!(result["termination"]["code"], "effort_limit");
        assert_eq!(result["status"], "feasible");
    }

    #[test]
    fn a_box_count_limit_stops_the_finishing_step() {
        let mut request = order("fast");
        request["configuration"]["max_containers"] = json!(1);
        let result = solve(&request);
        assert_eq!(count(&result["containers"]), 1);
        assert!(!reasons(&result).is_empty());
        assert!(
            reasons(&result)
                .iter()
                .all(|reason| *reason == "effort_limit")
        );
    }

    #[test]
    fn two_runs_finish_the_order_the_same_way() {
        for profile in ["fast", "quality"] {
            let answer = || {
                let result = solve(&order(profile));
                ["containers", "unpacked_items", "score"].map(|field| result[field].clone())
            };
            assert_eq!(answer(), answer(), "{profile}");
        }
    }

    #[test]
    fn a_box_its_rate_table_cannot_price_is_not_opened() {
        // Opening it would end in a refusal where the cut answer was shippable.
        let mut sleeve = unit("sleeve", 5, [37, 99, 44]);
        let mut case = unit("case", 3, [163, 210, 90]);
        for item in [&mut sleeve, &mut case] {
            item["weight"] = json!({"value": "200", "unit": "g"});
        }
        case["allowed_rotations"] = json!(["LWH", "WLH"]);
        let result = solve(&json!({
            "units": {"length": "mm"},
            "configuration": {
                "solver_profile": "fast", "time_limit_ms": 60000,
                "effort_budget": {"max_search_nodes": 3},
                "objective": "lowest_landed_cost", "dimensional_weight_divisor": 139
            },
            "items": [sleeve, case],
            "containers": [
                {"id": "low-tariff", "quantity": 4, "inner_dimensions": sides([380, 254, 313]),
                 "rate_table": {"weight_brackets_g": [1500, 3000], "prices_minor": [386, 1039]}},
                {"id": "small", "inner_dimensions": sides([166, 177, 195]),
                 "rate_table": {"weight_brackets_g": [3000, 6000], "prices_minor": [620, 1455]}}
            ]
        }));
        let opened = result["containers"].as_array().expect("a list");
        assert!(
            opened
                .iter()
                .all(|container| container["container_type"] != "low-tariff")
        );
        assert_ne!(count(&result["unpacked_items"]), 0);
    }

    #[test]
    fn no_box_is_opened_past_its_stock() {
        let mut request = order("fast");
        for container in request["containers"].as_array_mut().expect("a list") {
            container["quantity"] = json!(1);
        }
        let result = solve(&request);
        let mut opened = result["containers"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|container| container["container_type"].to_string())
            .collect::<Vec<_>>();
        let total = opened.len();
        opened.sort();
        opened.dedup();
        assert_eq!(count(&result["unpacked_items"]), 0);
        assert_eq!(opened.len(), total);
    }

    /// The crate still has room: the step refills it first, and its own five nodes end there.
    #[test]
    fn a_budget_that_stops_mid_box_does_not_open_a_second_one() {
        let mut request = order("fast");
        request["configuration"]["effort_budget"]["max_search_nodes"] = json!(5);
        request["containers"] =
            json!([{"id": "crate", "inner_dimensions": sides([900, 900, 900])}]);
        let result = solve(&request);
        assert_eq!(count(&result["containers"]), 1);
        assert_ne!(count(&result["unpacked_items"]), 0);
    }

    /// No type holds them all, so the roomiest that hold any unit are tried.
    #[test]
    fn an_item_that_fits_no_box_stays_explained_and_the_rest_ship() {
        let mut request = order("fast");
        let items = request["items"].as_array_mut().expect("a list");
        items.push(unit("mast", 1, [5000, 10, 10]));
        let result = solve(&request);
        assert_eq!(reasons(&result), ["no_compatible_container_dimensions"]);
        assert_eq!(result["unpacked_items"][0]["item_id"], "mast#1");
    }

    /// 500 cubes and a machine that cuts a box for them: 80 mm holds 512.
    fn cubes(candidates: u64, profile: &str) -> Value {
        json!({
            "units": {"length": "mm"},
            "configuration": {
                "solver_profile": profile, "time_limit_ms": 60_000,
                "effort_budget": {"max_candidates_evaluated": candidates}
            },
            "items": [unit("cube", 500, [10, 10, 10])],
            "containers": [{
                "id": "cut", "inner_dimensions": sides([100, 100, 100]),
                "made_to_measure": {"minimum": sides([10, 10, 10]), "increment": sides([10, 10, 10])}
            }]
        })
    }

    fn placed(result: &Value) -> usize {
        result["containers"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|container| count(&container["placements"]))
            .sum()
    }

    #[test]
    fn one_item_type_costs_the_finishing_step_one_candidate_a_unit() {
        for profile in ["fast", "balanced", "quality"] {
            for (candidates, expected) in [(200, 200), (400, 400), (2_000, 500), (5_000, 500)] {
                let result = solve(&cubes(candidates, profile));
                assert_eq!(placed(&result), expected, "{profile} at {candidates}");
                let evaluated = result["algorithm"]["candidates_evaluated"].as_u64();
                assert!(evaluated.expect("a counter") <= candidates, "{profile}");
            }
        }
    }

    /// Two of the four orientations that fit hold 12 a box, the other two six.
    #[test]
    fn a_lattice_fill_turns_the_unit_to_the_orientation_that_holds_most() {
        let mut request = cubes(40, "fast");
        request["items"] = json!([unit("bar", 40, [30, 50, 100])]);
        request["containers"][0]["inner_dimensions"] = sides([100, 90, 200]);
        let result = solve(&request);
        assert_eq!(placed(&result), 40);
        assert_eq!(count(&result["containers"]), 4);
    }

    #[test]
    fn a_lattice_fill_opens_boxes_within_their_payload() {
        let mut request = cubes(2_000, "fast");
        request["items"][0]["weight"] = json!({"value": "10", "unit": "g"});
        request["containers"][0]["max_payload"] = json!({"value": "2000", "unit": "g"});
        let result = solve(&request);
        assert_eq!(placed(&result), 500);
        assert_eq!(count(&result["containers"]), 3);
    }

    #[test]
    fn the_lattice_pass_is_only_for_a_box_cut_to_measure_with_the_grid_enabled() {
        let mut stock = cubes(1_200, "fast");
        stock["items"][0]["quantity"] = json!(1_500);
        stock["containers"][0]
            .as_object_mut()
            .expect("a container")
            .remove("made_to_measure");
        assert_eq!(placed(&solve(&stock)), 1_200);

        let mut searched = cubes(400, "fast");
        searched["configuration"]["solvers"] = json!(["extreme_points"]);
        assert!(placed(&solve(&searched)) < 100);
    }

    /// The lattice cannot see a group, so the order stays with the search.
    #[test]
    fn an_order_with_a_rule_a_lattice_cannot_keep_is_not_laid_as_one() {
        let mut request = cubes(2_000, "fast");
        request["items"][0]["group"] = json!("set");
        assert_eq!(placed(&solve(&request)), 0);
    }
}
