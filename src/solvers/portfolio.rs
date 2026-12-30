use super::extreme::{
    CandidateRanking, explain_unfit, pack_order_ranked, ranks_by_volume, score_solution,
};
use super::finishing::finished_order;
use super::{
    pack_block_beam_start, pack_block_start, pack_exact_one, pack_homogeneous_blocks,
    pack_layer_order, pack_maximal_order, pack_order, supports_block_start, try_grid,
    unpriceable_container,
};
use crate::bounds;
use crate::deadline::Deadline;
use crate::error::PackResult;
use crate::model::*;
use crate::solver::{CandidateScorer, ItemOrderStrategy, PlacementConstraint};
use crate::validation::partial_groups;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::Arc;

/// The most `items x containers` a block start after a complete lattice may scan.
/// Every container a start opens walks the items still left, so 10,000 items at six a box
/// cost seconds there; past this the lattice's own answer stands.
const BLOCK_START_SCAN_LIMIT: usize = 2_000_000;

/// Whether the portfolio also starts the block beam. Off in every build but one
/// compiled with `RUSTFLAGS="--cfg packvium_block_beam"`: an experiment with no key in the
/// request, because switching it on moves answers and has to land in every engine at once.
const BLOCK_BEAM_START: bool = cfg!(packvium_block_beam);

pub fn solve_portfolio(
    request: &PackingRequest,
    constraints: &[Arc<dyn PlacementConstraint>],
    scorers: &[Arc<dyn CandidateScorer>],
    custom_orders: &[Arc<dyn ItemOrderStrategy>],
) -> PackResult<PackingResult> {
    let deadline = Deadline::new(request.config.time_limit_ms.max(1));
    solve_portfolio_with_deadline(request, constraints, scorers, custom_orders, &deadline)
}

pub(crate) fn solve_portfolio_with_deadline(
    request: &PackingRequest,
    constraints: &[Arc<dyn PlacementConstraint>],
    scorers: &[Arc<dyn CandidateScorer>],
    custom_orders: &[Arc<dyn ItemOrderStrategy>],
    deadline: &Deadline,
) -> PackResult<PackingResult> {
    // Fixed placements are admitted once, here, so every start and every caller of the
    // registry -- not only the JSON API -- is refused the same way before any search.
    let admitted;
    let request = if request.fixed_placements.is_empty() || !request.fixed_containers.is_empty() {
        request
    } else {
        admitted = PackingRequest {
            fixed_containers: crate::fixed::admit(request)?,
            ..request.clone()
        };
        &admitted
    };
    let best = run_portfolio(request, constraints, scorers, custom_orders, deadline)?;
    Ok(finished_order(
        request,
        best,
        constraints,
        scorers,
        deadline,
    ))
}

/// Every start the profile plans, and the best answer among them.
fn run_portfolio(
    request: &PackingRequest,
    constraints: &[Arc<dyn PlacementConstraint>],
    scorers: &[Arc<dyn CandidateScorer>],
    custom_orders: &[Arc<dyn ItemOrderStrategy>],
    deadline: &Deadline,
) -> PackResult<PackingResult> {
    let enabled = |name: &str| {
        request.config.solvers.is_empty()
            || request.config.solvers.iter().any(|solver| solver == name)
    };
    let explicit_selection = !request.config.solvers.is_empty();
    let instances = request.free_instances();
    if request
        .config
        .solvers
        .iter()
        .any(|solver| solver == "exact_small")
        && instances.len() > request.config.exact_item_limit
    {
        return Err(crate::error::PackError::InvalidInput(
            "exact-small item limit exceeded".into(),
        ));
    }
    // The grid solver derives a lattice in closed form and has no candidate-level
    // extension seam. Letting it run with a registered hard constraint would make the
    // registry return a complete result before the constraint-aware solvers are reached
    //, and a registered scorer would never rank a single candidate of a one-type
    // load. A custom order cannot matter there: every instance is the same item. The
    // emptiness checks are O(1) time/O(1) space; ordinary requests keep the O(r + n) fast
    // path, while extension-bearing requests deliberately use a solver capable of
    // evaluating every candidate.
    let grid_result = if enabled("grid") {
        let lattice = if constraints.is_empty() && scorers.is_empty() {
            try_grid(request, deadline)
        } else {
            None
        };
        lattice.or_else(|| {
            (explicit_selection
                && request.config.solvers.len() == 1
                && request.config.solvers[0] == "grid")
                .then(|| {
                    pack_order(
                        request,
                        &instances,
                        constraints,
                        scorers,
                        "grid:fallback",
                        deadline,
                    )
                })
        })
    } else {
        None
    };
    let restart_limit = request
        .config
        .effort_budget
        .and_then(|budget| budget.max_restarts)
        .unwrap_or(usize::MAX);
    // A complete lattice leaves at most the added block start to run, the one start that can
    // fill the strip a lattice leaves, and so does any lattice under `fast`.
    if !explicit_selection
        && let Some(grid) = grid_result.as_ref()
        && (grid.complete() || request.config.profile == SolverProfile::Fast)
    {
        let block_start_may_improve = restart_limit > 1
            && supports_block_start(request, constraints)
            && !(grid.complete()
                && lattice_settles(request, grid, instances.len(), BLOCK_START_SCAN_LIMIT));
        if !block_start_may_improve {
            return Ok(finalize_single_start(grid.clone(), deadline.expired()));
        }
        let mut results = vec![grid.clone()];
        let tied = (!deadline.expired())
            .then(|| pack_block_start(request, &instances, deadline))
            .and_then(|block| push_if_strictly_better(&mut results, block));
        return Ok(rank_portfolio(
            request,
            results,
            tied.into_iter().collect(),
            2,
            deadline,
        ));
    }
    let exact_preflight = if enabled("exact_small")
        && usize::from(grid_result.is_some()) < restart_limit
        && request.config.profile == SolverProfile::ExactSmall
        && instances.len() <= request.config.exact_item_limit
    {
        pack_exact_one(request, &instances, constraints, scorers, deadline)
    } else {
        None
    };
    // Only a one-container answer ends the portfolio here: past the first container the
    // exact search continues greedily, which proves nothing against the other starts.
    if let Some(result) = exact_preflight.as_ref()
        && result.complete()
        && result.containers.len() <= 1
        && unpriceable_container(&result.containers, &request.config).is_none()
    {
        return Ok(finalize_single_start(result.clone(), deadline.expired()));
    }

    let target = match request.config.profile {
        SolverProfile::Fast => 1,
        SolverProfile::Balanced => request.config.multi_start_orders.min(6),
        SolverProfile::Quality => request.config.multi_start_orders.max(12),
        SolverProfile::ExactSmall => request.config.multi_start_orders.min(4),
    };
    // Every solver run is a started record and counts against `max_restarts`, so each one
    // draws on this budget. The grid and preflight runs above have already been made.
    let mut runs_left = restart_limit
        .saturating_sub(usize::from(grid_result.is_some()))
        .saturating_sub(usize::from(exact_preflight.is_some()));
    let needed = target.min(restart_limit);

    // Small items first places the most pieces; large items first fills the most space.
    // The objective decides which family gets the early, fully funded starts.
    let built_in_generators: &[OrderGenerator] = if request.config.profile == SolverProfile::Quality
    {
        if ranks_by_volume(&request.config) {
            &[
                ("volume", sort_volume),
                ("base_area", sort_base),
                ("longest_edge", sort_edge),
                ("weight", sort_weight),
                ("constrained", sort_constrained),
                ("small_edge", sort_small_edge),
                ("small_volume", sort_small_volume),
            ]
        } else {
            &[
                ("small_edge", sort_small_edge),
                ("small_volume", sort_small_volume),
                ("volume", sort_volume),
                ("base_area", sort_base),
                ("longest_edge", sort_edge),
                ("weight", sort_weight),
                ("constrained", sort_constrained),
            ]
        }
    } else {
        &[
            ("volume", sort_volume),
            ("base_area", sort_base),
            ("longest_edge", sort_edge),
            ("weight", sort_weight),
            ("constrained", sort_constrained),
        ]
    };

    let staged_plan_search = request.config.profile == SolverProfile::Quality
        && request.config.container_plan_beam_width > 1;
    let orders = distinct_start_orders(
        &instances,
        built_in_generators,
        custom_orders,
        needed,
        &request.config,
        OrderIdentity::of(request, constraints, scorers, staged_plan_search),
    );
    let per_order = if request.config.profile == SolverProfile::Quality
        && instances.iter().all(|item| item.item.group.is_none())
    {
        2
    } else {
        1
    };
    let block_start = adds_block_start(request, &instances, constraints);
    let own_planned_start_count = orders.len() * per_order
        + if staged_plan_search { 2 } else { 0 }
        + usize::from(block_start)
        + usize::from(
            enabled("homogeneous_blocks")
                && (explicit_selection || request.config.profile == SolverProfile::Quality),
        )
        + usize::from(!matches!(request.config.profile, SolverProfile::Fast))
        + usize::from(instances.len() <= request.config.exact_item_limit);
    // The residual start needs a restart beyond the profile's own starts.
    let residual_order = (adds_residual_start(request)
        && enabled("extreme_points")
        && own_planned_start_count + usize::from(grid_result.is_some()) < restart_limit)
        .then(|| orders.own.first().cloned())
        .flatten();
    let planned_before_beam = own_planned_start_count + usize::from(residual_order.is_some());
    let block_beam_start = BLOCK_BEAM_START
        && planned_before_beam + usize::from(grid_result.is_some()) < restart_limit
        && adds_block_beam_start(request, &instances, constraints);
    let planned_start_count =
        (planned_before_beam + usize::from(block_beam_start)).min(restart_limit);

    let order_solvers = order_solvers(request, &instances);
    let order_runs = if enabled("extreme_points") || enabled("maximal_spaces") {
        orders.len() * order_solvers.len()
    } else {
        0
    };
    // Run before the orders but budgeted after them, so it needs a run they leave over.
    let block_result = if enabled("homogeneous_blocks")
        && (explicit_selection || request.config.profile == SolverProfile::Quality)
        && !deadline.expired()
        && runs_left > order_runs
    {
        pack_homogeneous_blocks(request, &instances, constraints, deadline).or_else(|| {
            (explicit_selection
                && request.config.solvers.len() == 1
                && request.config.solvers[0] == "homogeneous_blocks")
                .then(|| {
                    // The profile's first start order, the one Python's order-insensitive
                    // block solver falls back on: request order would let the caller's
                    // listing decide the answer.
                    let first_order = orders.own.first().map_or(&instances, |(_, order)| order);
                    pack_order(
                        request,
                        first_order,
                        constraints,
                        scorers,
                        "homogeneous_blocks:fallback",
                        deadline,
                    )
                })
        })
    } else {
        None
    };
    runs_left = runs_left.saturating_sub(usize::from(block_result.is_some()));
    // Run early because it takes a fraction of a second where the orders can take the whole
    // deadline, and only where a restart budget covers every start planned beside it.
    let block_beam_result = (block_beam_start && !deadline.expired()).then(|| {
        let first = orders.own.first().filter(|_| custom_orders.is_empty());
        run_block_beam(request, &instances, built_in_generators[0], first, deadline)
    });
    runs_left = runs_left.saturating_sub(usize::from(block_beam_result.is_some()));
    let mut residual_result = None;
    let (mut results, replacement_results) = if enabled("extreme_points")
        || enabled("maximal_spaces")
    {
        if staged_plan_search {
            let mut greedy_request = request.clone();
            greedy_request.config.max_candidates_per_item = 1;
            greedy_request.config.container_plan_beam_width = 1;
            greedy_request.config.container_plan_node_limit = 1;
            let greedy_orders = orders
                .all()
                .into_iter()
                .map(|(name, order)| (format!("{name}:greedy"), order))
                .collect();
            let (mut staged, replacement_greedy) = split_own(
                run_orders(
                    &greedy_request,
                    constraints,
                    scorers,
                    greedy_orders,
                    &order_solvers,
                    runs_left,
                    deadline,
                ),
                orders.own.len(),
            );
            // The beam refines the best of the profile's own orders, so a replacement can add
            // its greedy answer but never take the refinement away from the order that had it.
            let mut beam_runs = runs_left.saturating_sub(staged.len() + replacement_greedy.len());
            for (name, order) in best_greedy_orders(&staged, &orders.own, QUALITY_BEAM_REFINEMENTS)
            {
                if deadline.expired() || beam_runs == 0 {
                    break;
                }
                let refined = run_one_order(
                    request,
                    constraints,
                    scorers,
                    format!("{name}:beam"),
                    order.clone(),
                    &order_solvers[..order_solvers.len().min(beam_runs)],
                    deadline,
                );
                beam_runs = beam_runs.saturating_sub(refined.len());
                staged.extend(refined);
            }
            (staged, replacement_greedy)
        } else {
            let (per_order, residual) = run_orders_with_residual(
                request,
                constraints,
                scorers,
                orders.all(),
                &order_solvers,
                runs_left,
                residual_order,
                deadline,
            );
            residual_result = residual;
            split_own(per_order, orders.own.len())
        }
    } else {
        (Vec::new(), Vec::new())
    };
    runs_left = runs_left.saturating_sub(results.len() + replacement_results.len());
    results.extend(block_result);
    if let Some(grid) = grid_result {
        results.push(grid);
    }
    if enabled("layer")
        && (explicit_selection || !matches!(request.config.profile, SolverProfile::Fast))
        && !deadline.expired()
        && runs_left > 0
    {
        runs_left -= 1;
        results.push(pack_layer_order(
            request,
            &instances,
            constraints,
            scorers,
            deadline,
        ));
    }
    if enabled("exact_small")
        && instances.len() <= request.config.exact_item_limit
        && !deadline.expired()
        && (exact_preflight.is_some() || runs_left > 0)
    {
        // A preflight answer drew its run when it was made.
        let preflighted = exact_preflight.is_some();
        let exact_result = if let Some(preflight) = exact_preflight {
            Some(preflight)
        } else {
            pack_exact_one(request, &instances, constraints, scorers, deadline)
        };
        if let Some(result) = exact_result {
            results.push(result);
        } else if explicit_selection
            && request.config.solvers.len() == 1
            && !request.fixed_containers.is_empty()
        {
            // The exhaustive search fills one container from empty; with fixed containers
            // it stands down, and an explicit selection still gets an answer.
            results.push(pack_order(
                request,
                &instances,
                constraints,
                scorers,
                "exact_small:fallback",
                deadline,
            ));
        }
        if !preflighted {
            runs_left = runs_left.saturating_sub(1);
        }
    }
    // Last, so a restart budget drops it first and the profile's own starts keep theirs.
    let mut tied_block_start = None;
    if block_start && !deadline.expired() && runs_left > 0 {
        let result = pack_block_start(request, &instances, deadline);
        tied_block_start = push_if_strictly_better(&mut results, result);
    }
    let (replacement_winners, outranked_replacements) =
        outright_winners(replacement_results, &results);
    results.extend(replacement_winners);
    // The residual start must beat the profile's starts and their replacement winners.
    let tied_residual_start =
        residual_result.and_then(|result| push_if_strictly_better(&mut results, result));
    // The beam has the lowest priority and must beat every answer retained above.
    let tied_block_beam_start =
        block_beam_result.and_then(|result| push_if_strictly_better(&mut results, result));

    if explicit_selection {
        results.sort_by_key(|result| {
            let base = result
                .algorithm
                .solver
                .split(':')
                .next()
                .unwrap_or_default();
            request
                .config
                .solvers
                .iter()
                .position(|name| name == base)
                .unwrap_or(usize::MAX)
        });
    }

    if results.is_empty() {
        let timed_out = deadline.expired();
        let unpacked = instances
            .iter()
            .cloned()
            .map(|instance| {
                let structural_reason = explain_unfit(request, &instance);
                let reason = if timed_out
                    && !matches!(
                        structural_reason.as_str(),
                        "no_compatible_container_dimensions"
                            | "payload_exceeded"
                            | "rotation_restricted"
                    ) {
                    "time_limit".into()
                } else {
                    structural_reason
                };
                UnpackedItem::new(instance, reason, Vec::new())
            })
            .collect::<Vec<_>>();
        let all_rejections_proven = unpacked.iter().all(|item| item.proof.level == "proven");
        let status = if timed_out {
            PackingStatus::TimeLimit
        } else if all_rejections_proven {
            PackingStatus::Infeasible
        } else {
            PackingStatus::BestFound
        };
        // Containers holding fixed items are part of every answer, this one included.
        let containers = request.fixed_containers.clone();
        let score = score_solution(&containers, &unpacked, &request.config);
        results.push(PackingResult {
            status,
            containers,
            unpacked,
            algorithm: AlgorithmReport {
                profile: request.config.profile.as_str().into(),
                solver: "portfolio".into(),
                time_limit_reached: timed_out,
                ..Default::default()
            },
            score,
            warnings: vec!["no solver produced a placement".into()],
            alternatives: Vec::new(),
            feasibility: None,
            termination: None,
            optimality: None,
            objective: request.config.objective.clone(),
            catalog_versions_used: Vec::new(),
            currency: None,
        });
    }
    // A replacement or added start that only tied still ran: it keeps its record and loses
    // its answer.
    let answerless = outranked_replacements
        .into_iter()
        .chain(tied_block_start)
        .chain(tied_residual_start)
        .chain(tied_block_beam_start)
        .collect();
    Ok(rank_portfolio(
        request,
        results,
        answerless,
        planned_start_count,
        deadline,
    ))
}

/// The portfolio's answer from what its starts returned: the best of `results`, with the
/// others as alternatives. `answerless` ran and is recorded but offers no answer.
/// O(k log k + k*n) for `k` starts over `n` placements.
fn rank_portfolio(
    request: &PackingRequest,
    mut results: Vec<PackingResult>,
    answerless: Vec<PackingResult>,
    planned_start_count: usize,
    deadline: &Deadline,
) -> PackingResult {
    let global_deadline_reached = deadline.expired();
    let actual_signatures = results.iter().map(signature).collect::<Vec<_>>();
    let mut start_records = results
        .iter()
        .chain(&answerless)
        .enumerate()
        .map(|(index, result)| StartRecord {
            id: format!("{}#{}", result.algorithm.solver, index + 1),
            started: true,
            completed: !result.algorithm.time_limit_reached
                && !result.algorithm.effort_limit_reached,
            truncated: result.algorithm.time_limit_reached || result.algorithm.effort_limit_reached,
            selected: false,
            global_deadline_reached,
        })
        .collect::<Vec<_>>();
    if global_deadline_reached {
        for index in start_records.len()..planned_start_count {
            start_records.push(StartRecord {
                id: format!("not_started_due_to_global_deadline#{}", index + 1),
                started: false,
                completed: false,
                truncated: false,
                selected: false,
                global_deadline_reached: true,
            });
        }
    }
    mark_partial_groups(request, &mut results);
    // An invalid packing ranks behind every valid one, whatever it scores.
    let invalid = |result: &PackingResult| result.status == PackingStatus::InvalidResult;
    results.sort_by(|left, right| {
        invalid(left)
            .cmp(&invalid(right))
            .then_with(|| left.score.cmp(&right.score))
            .then_with(|| left.algorithm.solver.cmp(&right.algorithm.solver))
    });
    results.dedup_by(|left, right| signature(left) == signature(right));
    apply_portfolio_termination(
        &mut results,
        &start_records,
        &actual_signatures,
        global_deadline_reached,
    );
    let mut best = results
        .first()
        .cloned()
        .expect("portfolio always contains at least one result");
    // The sentinel is a search device, never an answer -- alternatives included. A
    // runner-up whose tariff cannot price it is dropped before the slice, so the caller
    // still receives up to top_k-1 usable packings when priceable runners exist beyond
    // an unpriceable one (review).
    let best_is_invalid = invalid(&best);
    best.alternatives = results
        .into_iter()
        .skip(1)
        .filter(|result| best_is_invalid || !invalid(result))
        .filter(|result| unpriceable_container(&result.containers, &request.config).is_none())
        .take(request.config.top_k.saturating_sub(1))
        .collect();
    best
}

/// Marks every answer that leaves a group partly packed. Groups are placed whole, so only
/// a fixed member can split one, and a request without fixed placements costs O(1).
fn mark_partial_groups(request: &PackingRequest, results: &mut [PackingResult]) {
    if request.fixed_containers.is_empty() {
        return;
    }
    for result in results {
        let partial = partial_groups(request, &result.containers);
        if partial.is_empty() {
            continue;
        }
        result.status = PackingStatus::InvalidResult;
        result.warnings.extend(
            partial
                .into_iter()
                .map(|detail| format!("group_partial: {detail}")),
        );
    }
}

/// Whether the profile adds the block solver to its own starts.
///
/// Single-type blocks fill a carton load in milliseconds where a per-item search spends
/// its whole budget, so the low-latency profiles run them as one more start and let the
/// score decide. One item type gets it under every profile but `quality`, which runs the
/// block solver itself: a single lattice per container is not always the densest packing,
/// and the strip it leaves can hold turned copies. Only where the lattice can
/// express the whole request. O(n) time, O(1) space.
fn adds_block_start(
    request: &PackingRequest,
    instances: &[ItemInstance],
    constraints: &[Arc<dyn PlacementConstraint>],
) -> bool {
    let adds = match request.config.profile {
        SolverProfile::Fast | SolverProfile::Balanced => true,
        SolverProfile::ExactSmall => !spans_item_types(instances),
        SolverProfile::Quality => false,
    };
    adds && request.config.solvers.is_empty()
        && shares_one_ordering_lead(instances, &request.config.objective)
        && supports_block_start(request, constraints)
}

/// Whether the block beam may end the portfolio where it is switched on: under the block
/// start's conditions, for `quality` and for `balanced` under `maximum_volume`, the searches
/// that are given time to look for a denser load. O(n) time, O(1) space.
fn adds_block_beam_start(
    request: &PackingRequest,
    instances: &[ItemInstance],
    constraints: &[Arc<dyn PlacementConstraint>],
) -> bool {
    let adds = match request.config.profile {
        SolverProfile::Quality => true,
        SolverProfile::Balanced => ranks_by_volume(&request.config),
        SolverProfile::Fast | SolverProfile::ExactSmall => false,
    };
    adds && request.config.solvers.is_empty()
        && shares_one_ordering_lead(instances, &request.config.objective)
        && supports_block_start(request, constraints)
}

/// The block beam over the first built-in order, whose final key is the textual instance id:
/// Python consumes copies in that order. `first` is the portfolio's own first start, reused
/// where it is that order, without another sort. A shuffle can replace it during
/// deduplication and permute copies within a type.
fn run_block_beam(
    request: &PackingRequest,
    instances: &[ItemInstance],
    (name, sort): OrderGenerator,
    first: Option<&StartOrder>,
    deadline: &Deadline,
) -> PackingResult {
    let mut result = match first {
        Some((kept, order)) if !kept.starts_with("shuffle-") => {
            pack_block_beam_start(request, order, deadline)
        }
        _ => {
            let sorted = sort(instances.to_vec(), &request.config.objective);
            pack_block_beam_start(request, &sorted, deadline)
        }
    };
    result.algorithm.solver = format!("block_beam:{name}");
    result
}

/// Whether `balanced` adds one extreme-point start ranked by the reference key.
///
/// Every own start ranks by the far corner, which can seat an item along the wall it is
/// shortest against and strand the row beside it; Python's residual key keeps that row
/// whole. On the 343 `balanced` conformance fixtures this one start, on the profile's first
/// order, strictly beat the whole portfolio on four and changed no other answer, since a
/// tie or worse keeps the own answer (measured 2026-11-24). `balanced` only: `fast` is
/// latency-bound and `quality` runs its own staged search. Off for an explicit solver list, a container-plan beam and a single-order
/// request, whose answers the caller pinned to their own search. O(1).
fn adds_residual_start(request: &PackingRequest) -> bool {
    request.config.profile == SolverProfile::Balanced
        && request.config.multi_start_orders > 1
        && request.config.solvers.is_empty()
        && request.config.container_plan_beam_width <= 1
}

fn spans_item_types(instances: &[ItemInstance]) -> bool {
    instances
        .split_first()
        .is_some_and(|(first, rest)| rest.iter().any(|item| item.item.id != first.item.id))
}

/// A lattice takes whichever type fills best; it cannot honour a caller's say over which
/// item goes first, so it stays out unless every item leads alike.
fn shares_one_ordering_lead(instances: &[ItemInstance], objective: &str) -> bool {
    instances.split_first().is_none_or(|(first, rest)| {
        let lead = ordering_lead(first, objective);
        rest.iter()
            .all(|item| ordering_lead(item, objective) == lead)
    })
}

/// Whether the search ends at a complete lattice answer.
///
/// It does where the score attains the request's lower bound on every position before the
/// geometric tie-breaks; without a bound nothing is proven. It also ends where the block
/// start would scan past `scan_limit`, which settles the time and not the question.
/// O(n log n) for the bound.
fn lattice_settles(
    request: &PackingRequest,
    lattice: &PackingResult,
    items: usize,
    scan_limit: usize,
) -> bool {
    items.saturating_mul(lattice.containers.len()) > scan_limit
        || bounds::for_request(request).is_some_and(|bound| {
            bounds::attains_before_geometry(&request.config.objective, &lattice.score, &bound)
        })
}

/// Adds `candidate` to `results` only where it beats every one of them, and returns it
/// otherwise, so that its start is still recorded.
fn push_if_strictly_better(
    results: &mut Vec<PackingResult>,
    candidate: PackingResult,
) -> Option<PackingResult> {
    if strictly_beats_all(&candidate, results) {
        results.push(candidate);
        None
    } else {
        Some(candidate)
    }
}

/// The added block start is there to improve an answer, not to replace an equal one: on a
/// tie the ranking falls to the solver name, which would hand the result to a lattice that
/// knows nothing of the orderings the profile's own starts honour.
fn strictly_beats_all(candidate: &PackingResult, own: &[PackingResult]) -> bool {
    own.iter().all(|result| candidate.score < result.score)
}

fn finalize_single_start(
    mut result: PackingResult,
    global_deadline_reached: bool,
) -> PackingResult {
    let truncated = result.algorithm.time_limit_reached || result.algorithm.effort_limit_reached;
    let starts = [StartRecord {
        id: result.algorithm.solver.clone(),
        started: true,
        completed: !truncated,
        truncated,
        selected: true,
        global_deadline_reached,
    }];
    result.algorithm.time_limit_reached =
        result.algorithm.time_limit_reached || global_deadline_reached;
    if result.algorithm.time_limit_reached {
        result.algorithm.effort_limit_reached = false;
    }
    result.termination = Some(aggregate_termination(
        &starts,
        result.status == PackingStatus::InvalidResult,
    ));
    result
}

/// How many greedy orders the `quality` staged search refines with the full beam.
/// One, as in Python: against 1.6.0's two fixed-order beams it lost no answer on the 22 pinned
/// `quality` runs and the 67 BR1-BR7 instances, at 56% of the CPU; two refinements cost 77%.
const QUALITY_BEAM_REFINEMENTS: usize = 1;

/// The `count` orders whose greedy extreme-point answer ranked best, best first, ranked as the
/// portfolio ranks its own results (score, then start name). Python refines the best greedy
/// ordering found (`best:beam`). Rust refined the first two orders whatever they scored, so on a
/// mixed order the two full-width beams could start from the weakest orderings in the profile.
/// Orders that produced no greedy answer follow in profile order, so the count is unchanged.
fn best_greedy_orders<'a>(
    greedy: &[PackingResult],
    orders: &'a [(String, Vec<ItemInstance>)],
    count: usize,
) -> Vec<&'a (String, Vec<ItemInstance>)> {
    let mut ranked: Vec<&PackingResult> = greedy
        .iter()
        .filter(|result| result.algorithm.solver.starts_with("extreme_points:"))
        .collect();
    ranked.sort_by(|left, right| {
        left.score
            .cmp(&right.score)
            .then_with(|| left.algorithm.solver.cmp(&right.algorithm.solver))
    });
    let mut chosen: Vec<&(String, Vec<ItemInstance>)> = Vec::with_capacity(count);
    for result in ranked {
        let Some(name) = result
            .algorithm
            .solver
            .strip_prefix("extreme_points:")
            .and_then(|rest| rest.strip_suffix(":greedy"))
        else {
            continue;
        };
        if let Some(order) = orders.iter().find(|(order_name, _)| order_name == name)
            && !chosen.iter().any(|(chosen_name, _)| chosen_name == name)
        {
            chosen.push(order);
        }
        if chosen.len() == count {
            return chosen;
        }
    }
    for order in orders {
        if chosen.len() == count {
            break;
        }
        if !chosen
            .iter()
            .any(|(chosen_name, _)| chosen_name == &order.0)
        {
            chosen.push(order);
        }
    }
    chosen
}

fn apply_portfolio_termination(
    results: &mut [PackingResult],
    records: &[StartRecord],
    actual_signatures: &[String],
    global_deadline_reached: bool,
) {
    for result in results.iter_mut() {
        let result_signature = signature(result);
        let selected_index = actual_signatures
            .iter()
            .enumerate()
            .find_map(|(index, candidate)| {
                (candidate == &result_signature
                    && records[index]
                        .id
                        .starts_with(&format!("{}#", result.algorithm.solver)))
                .then_some(index)
            })
            .or_else(|| {
                actual_signatures
                    .iter()
                    .position(|candidate| candidate == &result_signature)
            })
            .expect("every retained result came from a recorded start");
        let mut selected_records = records.to_vec();
        selected_records[selected_index].selected = true;
        result.algorithm.time_limit_reached =
            result.algorithm.time_limit_reached || global_deadline_reached;
        if result.algorithm.time_limit_reached {
            result.algorithm.effort_limit_reached = false;
        }
        result.termination = Some(aggregate_termination(
            &selected_records,
            result.status == PackingStatus::InvalidResult,
        ));
    }
}

/// `run_orders`, and beside them the `LeastResidual` start on `residual`, its own order.
///
/// On threads it runs alongside the own starts, so it adds one start of work but no wall
/// time while a core is free; in sequence it runs after them. O(1) beyond the starts.
#[allow(clippy::too_many_arguments)]
fn run_orders_with_residual(
    request: &PackingRequest,
    constraints: &[Arc<dyn PlacementConstraint>],
    scorers: &[Arc<dyn CandidateScorer>],
    orders: Vec<(String, Vec<ItemInstance>)>,
    solvers: &[OrderSolver],
    run_limit: usize,
    residual: Option<StartOrder>,
    deadline: &Deadline,
) -> (Vec<Vec<PackingResult>>, Option<PackingResult>) {
    let run_residual = |(name, order): StartOrder| {
        (!deadline.expired()).then(|| {
            pack_order_ranked(
                request,
                &order,
                constraints,
                scorers,
                &format!("extreme_points:{name}:least_residual"),
                CandidateRanking::LeastResidual,
                deadline,
            )
        })
    };
    #[cfg(not(target_arch = "wasm32"))]
    if request.config.parallel
        && let Some(residual) = residual.clone()
    {
        return std::thread::scope(|scope| {
            let handle = scope.spawn(|| run_residual(residual));
            let own = run_orders(
                request,
                constraints,
                scorers,
                orders,
                solvers,
                run_limit,
                deadline,
            );
            let residual = handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            (own, residual)
        });
    }
    let own = run_orders(
        request,
        constraints,
        scorers,
        orders,
        solvers,
        run_limit,
        deadline,
    );
    (own, residual.and_then(run_residual))
}

/// Each order's answers, in order; a start the deadline skipped ends the list early.
///
/// The first `run_limit` solver runs are made, shared out before any starts, so the threaded
/// and sequential paths cut the same ones. O(o) beyond the runs for `o` orders.
fn run_orders(
    request: &PackingRequest,
    constraints: &[Arc<dyn PlacementConstraint>],
    scorers: &[Arc<dyn CandidateScorer>],
    orders: Vec<(String, Vec<ItemInstance>)>,
    solvers: &[OrderSolver],
    run_limit: usize,
    deadline: &Deadline,
) -> Vec<Vec<PackingResult>> {
    let mut unshared = run_limit;
    let orders = orders
        .into_iter()
        .map(|order| {
            let share = solvers.len().min(unshared);
            unshared -= share;
            (order, &solvers[..share])
        })
        .collect::<Vec<_>>();
    #[cfg(not(target_arch = "wasm32"))]
    if request.config.parallel && orders.len() > 1 {
        return std::thread::scope(|scope| {
            let handles = orders
                .into_iter()
                .map(|((name, order), share)| {
                    scope.spawn(move || {
                        run_one_order(request, constraints, scorers, name, order, share, deadline)
                    })
                })
                .collect::<Vec<_>>();
            // A panicking start is re-raised, the first in start order, exactly as the
            // sequential loop below would raise it: dropping it would let the others
            // answer for a search that did not run.
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        });
    }

    orders
        .into_iter()
        .take_while(|_| !deadline.expired())
        .map(|((name, order), share)| {
            run_one_order(request, constraints, scorers, name, order, share, deadline)
        })
        .collect()
}

/// The answers of the profile's own `own` orders, then those of the replacements after them.
fn split_own(
    mut per_order: Vec<Vec<PackingResult>>,
    own: usize,
) -> (Vec<PackingResult>, Vec<PackingResult>) {
    let replacements = per_order.split_off(own.min(per_order.len()));
    (
        per_order.into_iter().flatten().collect(),
        replacements.into_iter().flatten().collect(),
    )
}

/// One solver run an order gets.
#[derive(Clone, Copy)]
enum OrderSolver {
    ExtremePoints,
    MaximalSpaces,
    MaximalFallback,
}

/// The runs every order of this request gets, in the order they are made. O(n) time.
fn order_solvers(request: &PackingRequest, instances: &[ItemInstance]) -> Vec<OrderSolver> {
    let enabled = |solver: &str| {
        request.config.solvers.is_empty()
            || request.config.solvers.iter().any(|name| name == solver)
    };
    let mut solvers = Vec::new();
    if enabled("extreme_points") {
        solvers.push(OrderSolver::ExtremePoints);
    }
    if enabled("maximal_spaces")
        && (request.config.profile == SolverProfile::Quality || !request.config.solvers.is_empty())
        && instances.iter().all(|item| item.item.group.is_none())
        // The maximal-space walk opens the first container in a static order and never
        // consults a tariff, so under `lowest_landed_cost` it can commit to the one
        // container the caller cannot buy -- and its unpriceable packings were exactly
        // what leaked the sentinel through `alternatives`. Like the lattice (
        // precedent), it stands down for this objective; an explicit pin falls back to
        // the money-ranked greedy below, the way `grid:fallback` does (review).
        && request.config.objective != "lowest_landed_cost"
    {
        solvers.push(OrderSolver::MaximalSpaces);
    }
    // An explicit `maximal_spaces` pin under `lowest_landed_cost` still deserves an
    // answer: the money-ranked greedy stands in, so the pin refuses nothing a priceable
    // container could ship. Duplicates of an `extreme_points` run dedup by signature.
    if enabled("maximal_spaces")
        && !request.config.solvers.is_empty()
        && request.config.objective == "lowest_landed_cost"
    {
        solvers.push(OrderSolver::MaximalFallback);
    }
    solvers
}

fn run_one_order(
    request: &PackingRequest,
    constraints: &[Arc<dyn PlacementConstraint>],
    scorers: &[Arc<dyn CandidateScorer>],
    name: String,
    order: Vec<ItemInstance>,
    solvers: &[OrderSolver],
    deadline: &Deadline,
) -> Vec<PackingResult> {
    let greedy = |solver_name: String| {
        pack_order(
            request,
            &order,
            constraints,
            scorers,
            &solver_name,
            deadline,
        )
    };
    solvers
        .iter()
        .take_while(|_| !deadline.expired())
        .map(|solver| match solver {
            OrderSolver::ExtremePoints => greedy(format!("extreme_points:{name}")),
            OrderSolver::MaximalSpaces => {
                pack_maximal_order(request, &order, constraints, scorers, deadline)
            }
            OrderSolver::MaximalFallback => greedy(format!("maximal_spaces:fallback:{name}")),
        })
        .collect()
}

/// The keys every built-in item ordering starts with.
///
/// Priority is a preference, not a guarantee: it leads so a caller can bias the search,
/// but ties (the default, priority 0 for all items) fall through to the strategy's own
/// key unchanged. Under `maximum_value` the objective's second key is the value left
/// behind (docs/OBJECTIVE.md), so the most valuable item takes first refusal on the
/// space -- behind an explicit priority bias, ahead of the strategy's own key. An
/// undeclared value is zero, so a request that never sets `value` orders exactly as it
/// did before this key existed.
pub(crate) fn ordering_lead(
    item: &ItemInstance,
    objective: &str,
) -> (Reverse<i32>, Reverse<usize>) {
    let value = if objective == "maximum_value" {
        item.item.value.unwrap_or(0)
    } else {
        0
    };
    (Reverse(item.item.priority), Reverse(value))
}

/// A named start order: the portfolio builds only as many as the profile runs.
type OrderGenerator = (
    &'static str,
    fn(Vec<ItemInstance>, &str) -> Vec<ItemInstance>,
);

pub(super) fn sort_volume(mut values: Vec<ItemInstance>, objective: &str) -> Vec<ItemInstance> {
    values.sort_by_cached_key(|item| {
        (
            ordering_lead(item, objective),
            Reverse(item.item.dimensions.volume()),
            item.id(),
        )
    });
    values
}

fn sort_small_edge(mut values: Vec<ItemInstance>, objective: &str) -> Vec<ItemInstance> {
    values.sort_by_cached_key(|item| {
        (
            ordering_lead(item, objective),
            item.item.dimensions.longest_edge(),
            item.item.dimensions.volume(),
            item.id(),
        )
    });
    values
}

fn sort_small_volume(mut values: Vec<ItemInstance>, objective: &str) -> Vec<ItemInstance> {
    values.sort_by_cached_key(|item| {
        (
            ordering_lead(item, objective),
            item.item.dimensions.volume(),
            item.item.dimensions.longest_edge(),
            item.id(),
        )
    });
    values
}

fn sort_base(mut values: Vec<ItemInstance>, objective: &str) -> Vec<ItemInstance> {
    values.sort_by_cached_key(|item| {
        (
            ordering_lead(item, objective),
            Reverse(item.item.dimensions.base_area()),
            Reverse(item.item.dimensions.volume()),
            item.id(),
        )
    });
    values
}

fn sort_edge(mut values: Vec<ItemInstance>, objective: &str) -> Vec<ItemInstance> {
    values.sort_by_cached_key(|item| {
        (
            ordering_lead(item, objective),
            Reverse(item.item.dimensions.longest_edge()),
            Reverse(item.item.dimensions.volume()),
            item.id(),
        )
    });
    values
}

fn sort_weight(mut values: Vec<ItemInstance>, objective: &str) -> Vec<ItemInstance> {
    values.sort_by_cached_key(|item| {
        (
            ordering_lead(item, objective),
            Reverse(item.item.weight.0),
            Reverse(item.item.dimensions.volume()),
            item.id(),
        )
    });
    values
}

fn sort_constrained(mut values: Vec<ItemInstance>, objective: &str) -> Vec<ItemInstance> {
    values.sort_by_cached_key(|item| {
        (
            ordering_lead(item, objective),
            item.item.allowed_rotations.len(),
            Reverse(item.item.must_be_on_floor),
            Reverse(item.item.minimum_support_ratio.to_bits()),
            item.id(),
        )
    });
    values
}

/// A named start order, as the extreme-point and maximal-space starts consume it.
type StartOrder = (String, Vec<ItemInstance>);

/// The profile's start orders, no two of which are one start (see `OrderIdentity`).
struct StartOrders {
    /// The distinct orders among those the profile always ran.
    own: Vec<StartOrder>,
    /// Neighbours of those orders, run in the starts a repeat freed. Their answers count only
    /// where they win outright.
    replacements: Vec<StartOrder>,
}

impl StartOrders {
    fn len(&self) -> usize {
        self.own.len() + self.replacements.len()
    }

    fn all(&self) -> Vec<StartOrder> {
        self.own.iter().chain(&self.replacements).cloned().collect()
    }
}

/// What makes two start orders one start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OrderIdentity {
    /// The item behind each position. No rule the search consults tells two instances of one
    /// item apart, so relabelling them relabels the answer and changes nothing else.
    ItemTypes,
    /// Each instance. Some rule can tell instances apart, so only an exact repeat is one start.
    Instances,
}

impl OrderIdentity {
    /// `ItemTypes` only where it is provably sound (second review). A registered
    /// scorer, or a constraint that does not declare itself blind to instances, receives the
    /// `ItemInstance` and may read its `sequence`: an order that only relabels instances can
    /// then pack differently. So can a per-start beam: its ties fall to placement signatures
    /// that carry the sequence. The `quality` staged search is exempt, because its starts are
    /// greedy and its beam refines only the best of the own orders, which this choice keeps.
    /// A custom order strategy only proposes an order and never sees the search, so it changes
    /// nothing here. O(c) time for `c` registered constraints, O(1) space.
    fn of(
        request: &PackingRequest,
        constraints: &[Arc<dyn PlacementConstraint>],
        scorers: &[Arc<dyn CandidateScorer>],
        staged_plan_search: bool,
    ) -> Self {
        let per_start_beam = request.config.container_plan_beam_width > 1 && !staged_plan_search;
        if per_start_beam
            || !scorers.is_empty()
            || constraints
                .iter()
                .any(|constraint| constraint.distinguishes_instances())
        {
            Self::Instances
        } else {
            Self::ItemTypes
        }
    }

    /// The item behind each position, and its instance where that can decide how it packs.
    /// O(n) time and space.
    fn key(self, order: &[ItemInstance]) -> Vec<(String, Option<usize>)> {
        order
            .iter()
            .map(|instance| {
                let sequence = (self == Self::Instances).then_some(instance.sequence);
                (instance.item.id.clone(), sequence)
            })
            .collect()
    }
}

/// The profile's start orders, no two of which are one start under `identity`.
///
/// Under `OrderIdentity::ItemTypes` instances of one item are interchangeable, so two orders
/// with one item-type sequence pack alike and the second only repeats the first. Under
/// `OrderIdentity::Instances` only an exact repeat is dropped. On a small mixed request the
/// built-in sorts often agree (the largest volume, base and edge are one item) and a short
/// shuffle repeats them too, so a profile could spend most of its starts on one order; Python
/// already skips a repeat. The profile's own orders are the first `needed` candidates it always
/// drew -- built-in sorts, custom orders, then seeded shuffles named by their position. A
/// repeat among them keeps the smaller name, the one whose answer won the tie when the repeat
/// still ran, so the own starts answer exactly as before.
///
/// Each repeat frees a start for a neighbour of an own order: one instance swapped with the
/// next where their item types differ, the smallest change that gives a new type sequence,
/// taken order by order and position by position. A neighbour keeps the order nearly sorted,
/// so it costs about what the start it replaces did, where a fresh shuffle of a large request
/// costs several times more. At most `max(32, 16 * needed)` neighbours are examined, and the
/// start count never grows.
///
/// O((needed + c) * n log k) time for `c <= max(32, 16 * needed)` neighbours and `k <= needed`
/// kept orders (one key comparison is O(n)), on top of the O(g * n log n) built-in and custom
/// orders and O(n) per shuffle; O(k * n) space for the kept orders and their keys.
fn distinct_start_orders(
    instances: &[ItemInstance],
    built_in_generators: &[OrderGenerator],
    custom_orders: &[Arc<dyn ItemOrderStrategy>],
    needed: usize,
    config: &PackingConfig,
    identity: OrderIdentity,
) -> StartOrders {
    let sorted = built_in_generators.iter().map(|&(name, sort_fn)| {
        (
            name.to_owned(),
            sort_fn(instances.to_vec(), &config.objective),
        )
    });
    let custom = custom_orders.iter().map(|custom| {
        let mut values = instances.to_vec();
        custom.order(&mut values);
        (custom.name().to_owned(), values)
    });
    let first_shuffle = built_in_generators.len() + custom_orders.len();
    let shuffles = (first_shuffle..).map(|index| {
        let index = index as u64;
        (
            format!("shuffle-{index}"),
            deterministic_shuffle(
                instances.to_vec(),
                shuffle_seed(config.seed) ^ index.wrapping_mul(0x9E37_79B9_7F4A_7C15),
            ),
        )
    });
    let mut seen: BTreeMap<Vec<(String, Option<usize>)>, usize> = BTreeMap::new();
    let mut own: Vec<StartOrder> = Vec::with_capacity(needed);
    for (name, order) in sorted.chain(custom).chain(shuffles).take(needed) {
        match seen.entry(identity.key(&order)) {
            Entry::Occupied(kept) => {
                let kept = &mut own[*kept.get()];
                if name < kept.0 {
                    *kept = (name, order);
                }
            }
            Entry::Vacant(slot) => {
                slot.insert(own.len());
                own.push((name, order));
            }
        }
    }
    let swaps = own.iter().flat_map(|(name, order)| {
        type_boundaries(order).map(move |index| {
            let mut swapped = order.clone();
            swapped.swap(index, index + 1);
            (format!("{name}+swap-{index}"), swapped)
        })
    });
    let mut replacements = Vec::new();
    for (name, order) in swaps.take(32.max(needed.saturating_mul(16))) {
        if own.len() + replacements.len() >= needed {
            break;
        }
        if seen.insert(identity.key(&order), usize::MAX).is_none() {
            replacements.push((name, order));
        }
    }
    StartOrders { own, replacements }
}

/// Every position whose item type differs from the next one's, in order.
fn type_boundaries(order: &[ItemInstance]) -> impl Iterator<Item = usize> + '_ {
    order
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0].item.id != pair[1].item.id)
        .map(|(index, _)| index)
}

/// A replacement start's answers that win outright, and those that do not.
///
/// A replacement exists only because a repeat freed its start, so it may improve the answer
/// but never replace an equal one: on a tie the ranking falls to the solver name, which would
/// hand the result to a neighbour over the order the profile's own start honoured. The same rule
/// as the added block start. O(a * s) score comparisons for `a` replacement answers and `s`
/// own answers.
fn outright_winners(
    replacement_results: Vec<PackingResult>,
    own: &[PackingResult],
) -> (Vec<PackingResult>, Vec<PackingResult>) {
    replacement_results
        .into_iter()
        .partition(|result| strictly_beats_all(result, own))
}

/// The seed's residue modulo `SEED_MODULUS`, never negative: what Python's `%` and PHP's
/// corrected remainder keep, so a seed and its residue draw the same orders.
fn shuffle_seed(seed: i64) -> u64 {
    seed.rem_euclid(SEED_MODULUS).unsigned_abs()
}

fn deterministic_shuffle(mut values: Vec<ItemInstance>, mut state: u64) -> Vec<ItemInstance> {
    for index in (1..values.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        values.swap(index, swap_index(state, index));
    }
    values
}

/// Partner index for position `index` in [`deterministic_shuffle`]'s Fisher-Yates pass.
///
/// The modulo must be taken in `u64` and only then narrowed. Reducing the 64-bit
/// xorshift state to `usize` first discards its top 32 bits on a 32-bit target, so
/// wasm32 drew a different permutation from every 64-bit target and packed the same
/// request differently -- one source, two answers. The result is always below
/// `index + 1`, so narrowing it afterwards is lossless on every target.
fn swap_index(state: u64, index: usize) -> usize {
    (state % (index as u64 + 1)) as usize
}

fn signature(result: &PackingResult) -> String {
    result
        .containers
        .iter()
        .map(|container| {
            format!(
                "{}:{}",
                container.container.id,
                container
                    .placements
                    .iter()
                    .map(|placement| format!(
                        "{}@{},{},{}:{}",
                        placement.instance.id(),
                        placement.position.x,
                        placement.position.y,
                        placement.position.z,
                        placement.rotation.as_str()
                    ))
                    .collect::<Vec<_>>()
                    .join("|")
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

#[cfg(test)]
mod tests {
    use super::{lattice_settles, shuffle_seed, swap_index};
    use crate::api::pack_json;
    use crate::deadline::Deadline;
    use crate::solvers::try_grid;
    use serde_json::{Value, json};

    /// Python's `seed % 2**31` and PHP's corrected remainder: a seed and its residue are
    /// one seed, and a negative one is never replaced by a default.
    #[test]
    fn a_seed_steers_the_shuffle_by_its_residue_as_python_reduces_it() {
        assert_eq!(shuffle_seed(-7), 2_147_483_641);
        assert_eq!(shuffle_seed(2_147_483_641), 2_147_483_641);
        assert_eq!(shuffle_seed(-7 - (1 << 31)), 2_147_483_641);
        assert_eq!(shuffle_seed(42 + (1 << 31)), shuffle_seed(42));
        assert_eq!(shuffle_seed(i64::MIN), 0);
    }

    /// Counted work is the stopping contract; the time limit is only a fuse, so no
    /// start is ever skipped for the clock and every run reports the same starts.
    fn solve(configuration: Value, items: Value, containers: Value) -> Value {
        let mut configuration = configuration;
        configuration["time_limit_ms"] = json!(300_000);
        let max_restarts = configuration
            .get("effort_budget")
            .and_then(|b| b.get("max_restarts").cloned());
        let mut budget = json!({
            "max_candidates_evaluated": 1_000_000,
            "max_placement_attempts": 1_000_000,
            "max_search_nodes": 1_000_000
        });
        if let Some(restarts) = max_restarts {
            budget["max_restarts"] = restarts;
        }
        configuration["effort_budget"] = budget;
        let request = json!({
            "units": {"length": "mm"},
            "configuration": configuration,
            "items": items,
            "containers": containers
        });
        let output = pack_json(&request.to_string()).expect("block start scene");
        serde_json::from_str(&output).expect("result JSON")
    }

    fn carton(id: &str, width: u32, height: u32) -> Value {
        json!({"id": id, "dimensions": {
            "length": "350", "width": width.to_string(), "height": height.to_string()
        }})
    }

    fn four_similar_cartons() -> Value {
        json!([
            carton("b1", 250, 140),
            carton("b2", 250, 140),
            carton("b3", 230, 130),
            carton("b4", 250, 140)
        ])
    }

    fn carton_box() -> Value {
        json!([{"id": "box", "inner_dimensions": {"length": "600", "width": "400", "height": "250"}}])
    }

    fn weighted_cube(id: &str, grams: u32) -> Value {
        json!({"id": id, "weight": {"value": grams.to_string(), "unit": "g"},
               "dimensions": {"length": "100", "width": "100", "height": "100"}})
    }

    /// The solver behind each recorded start, in the order the starts ran.
    fn start_solvers(result: &Value) -> Vec<String> {
        result["termination"]["starts"]
            .as_array()
            .expect("start records")
            .iter()
            .map(|start| {
                let id = start["id"].as_str().expect("start id");
                id.split([':', '#']).next().unwrap_or_default().to_owned()
            })
            .collect()
    }

    fn block_starts(result: &Value) -> usize {
        start_solvers(result)
            .iter()
            .filter(|solver| *solver == "homogeneous_blocks")
            .count()
    }

    fn score(result: &Value) -> Vec<i64> {
        result["score"]
            .as_array()
            .expect("score vector")
            .iter()
            .map(|part| part.as_i64().expect("integer score part"))
            .collect()
    }

    fn without_durations(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(key, _)| *key != "duration_ms")
                    .map(|(key, inner)| (key.clone(), without_durations(inner)))
                    .collect(),
            ),
            Value::Array(values) => Value::Array(values.iter().map(without_durations).collect()),
            other => other.clone(),
        }
    }

    #[test]
    fn fast_and_balanced_end_with_one_block_start_where_the_lattice_can_express_the_request() {
        for profile in ["fast", "balanced"] {
            let result = solve(
                json!({"solver_profile": profile}),
                four_similar_cartons(),
                carton_box(),
            );
            let solvers = start_solvers(&result);
            assert_eq!(block_starts(&result), 1, "{profile}: {solvers:?}");
            // Only the least-residual start that `balanced` plans after it may follow.
            let last_but_residual = result["termination"]["starts"]
                .as_array()
                .expect("start records")
                .iter()
                .map(|start| start["id"].as_str().expect("start id"))
                .rfind(|id| !id.contains(":least_residual#"))
                .expect("a start");
            assert!(
                last_but_residual.starts_with("homogeneous_blocks#"),
                "{profile}: {solvers:?}"
            );
        }
    }

    #[test]
    fn the_block_start_brings_four_similar_cartons_into_one_box() {
        // With the exhaustive search switched off, the per-item starts need a second box
        // for these four cartons; the lattice does not.
        let own = solve(
            json!({"solver_profile": "balanced", "exact_item_limit": 1, "solvers": ["extreme_points", "layer"]}),
            four_similar_cartons(),
            carton_box(),
        );
        let improved = solve(
            json!({"solver_profile": "balanced", "exact_item_limit": 1}),
            four_similar_cartons(),
            carton_box(),
        );
        assert_eq!(own["summary"]["container_count"], 2, "{own}");
        assert!(score(&improved) < score(&own));
        assert_eq!(improved["summary"]["container_count"], 1);
        assert_eq!(improved["summary"]["unpacked_item_count"], 0);
        assert_eq!(improved["algorithm"]["solver"], "homogeneous_blocks");
        for alternative in improved["alternatives"].as_array().unwrap() {
            assert!(score(&improved) < score(alternative));
        }
    }

    #[test]
    fn the_block_start_never_makes_a_balanced_answer_worse() {
        // Here the profile's own exhaustive start already finds the one-box answer.
        let result = solve(
            json!({"solver_profile": "balanced"}),
            four_similar_cartons(),
            carton_box(),
        );
        assert_eq!(result["summary"]["container_count"], 1);
        assert_eq!(result["summary"]["unpacked_item_count"], 0);
        assert_ne!(result["algorithm"]["solver"], "homogeneous_blocks");
    }

    #[test]
    fn a_block_start_that_only_ties_keeps_its_record_and_loses_its_answer() {
        let cubes = json!([weighted_cube("light", 1), weighted_cube("heavy", 3)]);
        let tower = json!([{"id": "box", "inner_dimensions": {"length": "100", "width": "100", "height": "200"}}]);
        let tied = solve(json!({"solver_profile": "fast"}), cubes, tower.clone());
        // A priority keeps the block start out, and the two cubes in the same order.
        let mut heavy_first = weighted_cube("heavy", 3);
        heavy_first["priority"] = json!(1);
        let own = solve(
            json!({"solver_profile": "fast"}),
            json!([weighted_cube("light", 1), heavy_first]),
            tower,
        );

        assert_eq!(block_starts(&own), 0);
        assert_eq!(
            start_solvers(&tied).last().map(String::as_str),
            Some("homogeneous_blocks")
        );
        assert_eq!(tied["algorithm"]["solver"], own["algorithm"]["solver"]);
        assert_eq!(score(&tied), score(&own));
        assert_eq!(
            tied["containers"][0]["placements"],
            own["containers"][0]["placements"]
        );
        assert!(
            tied["alternatives"]
                .as_array()
                .unwrap()
                .iter()
                .all(|alternative| alternative["algorithm"]["solver"] != "homogeneous_blocks")
        );
    }

    #[test]
    fn the_block_start_stays_out_where_the_lattice_cannot_honour_the_request() {
        let mut prioritised = carton("first", 250, 140);
        prioritised["priority"] = json!(5);
        let mut rest = carton("rest", 230, 130);
        rest["quantity"] = json!(3);
        let mut floor_only = carton("floor", 250, 140);
        floor_only["must_be_on_floor"] = json!(true);
        let scenes = [
            (
                json!({"solver_profile": "balanced", "solvers": ["extreme_points"]}),
                four_similar_cartons(),
            ),
            (
                json!({"solver_profile": "balanced"}),
                json!([prioritised, rest]),
            ),
            (
                json!({"solver_profile": "balanced"}),
                json!([floor_only, carton("free", 230, 130)]),
            ),
            (
                json!({"solver_profile": "balanced", "minimum_support_ratio": 0.5}),
                four_similar_cartons(),
            ),
        ];
        for (configuration, items) in scenes {
            let result = solve(configuration.clone(), items, carton_box());
            assert_eq!(block_starts(&result), 0, "{configuration}");
        }
    }

    /// Six lie flat in this box as one lattice, and seven with two turned into the strip
    /// it leaves.
    fn strip_load(quantity: usize) -> (Value, Value) {
        (
            json!([{"id": "carton", "quantity": quantity,
                    "dimensions": {"length": "100", "width": "200", "height": "200"}}]),
            json!([{"id": "box",
                    "inner_dimensions": {"length": "500", "width": "300", "height": "200"}}]),
        )
    }

    fn start_names(result: &Value) -> Vec<String> {
        result["termination"]["starts"]
            .as_array()
            .expect("start records")
            .iter()
            .map(|start| start["id"].as_str().expect("start id").to_string())
            .collect()
    }

    #[test]
    fn a_complete_lattice_that_attains_the_bound_ends_the_search() {
        let (items, containers) = strip_load(6);
        for profile in ["fast", "balanced", "quality"] {
            let result = solve(
                json!({"solver_profile": profile}),
                items.clone(),
                containers.clone(),
            );
            assert_eq!(start_names(&result), ["grid"], "{profile}");
        }
    }

    #[test]
    fn a_lattice_above_the_bound_leaves_only_the_block_start_to_run() {
        let (items, containers) = strip_load(14);
        for profile in ["fast", "balanced", "quality", "exact_small"] {
            for coordinates in [true, false] {
                let configuration = json!({"solver_profile": profile,
                                           "require_placement_coordinates": coordinates});
                let result = solve(configuration, items.clone(), containers.clone());
                assert_eq!(
                    start_names(&result),
                    ["grid#1", "homogeneous_blocks#2"],
                    "{profile}"
                );
                assert_eq!(result["summary"]["container_count"], 2, "{profile}");
                assert_eq!(result["algorithm"]["solver"], "homogeneous_blocks");
            }
        }
    }

    #[test]
    fn a_restart_budget_of_one_leaves_the_lattice_alone() {
        let (items, containers) = strip_load(14);
        let result = solve(
            json!({"effort_budget": {"max_restarts": 1}}),
            items,
            containers,
        );
        assert_eq!(start_names(&result), ["grid"]);
        assert_eq!(result["summary"]["container_count"], 3);
    }

    #[test]
    fn an_incomplete_lattice_is_completed_by_the_block_start_under_fast() {
        let (items, mut containers) = strip_load(7);
        containers[0]["quantity"] = json!(1);
        let result = solve(json!({"solver_profile": "fast"}), items, containers);
        assert_eq!(result["summary"]["unpacked_item_count"], 0);
        assert_eq!(result["algorithm"]["solver"], "homogeneous_blocks");
    }

    #[test]
    fn a_lattice_answer_stands_where_a_block_start_would_scan_too_much() {
        for coordinates in [true, false] {
            let (items, containers) = strip_load(14);
            let request = crate::api::request_from_json(&json!({
                "units": {"length": "mm"}, "items": items, "containers": containers,
                "configuration": {"require_placement_coordinates": coordinates}
            }))
            .expect("a valid request");
            let deadline = Deadline::new(request.config.time_limit_ms);
            let lattice = try_grid(&request, &deadline).expect("a lattice");
            assert!(!lattice_settles(&request, &lattice, 14, 14 * 3));
            assert!(lattice_settles(&request, &lattice, 14, 14 * 3 - 1));
        }
    }

    #[test]
    fn quality_keeps_its_own_single_block_start() {
        let result = solve(
            json!({"solver_profile": "quality"}),
            four_similar_cartons(),
            carton_box(),
        );
        let solvers = start_solvers(&result);
        assert_eq!(block_starts(&result), 1, "{solvers:?}");
        assert_ne!(
            solvers.last().map(String::as_str),
            Some("homogeneous_blocks")
        );
    }

    #[test]
    fn the_block_beam_is_off_and_joins_only_the_searches_for_density() {
        assert_eq!(super::BLOCK_BEAM_START, cfg!(packvium_block_beam));
        let joins = |configuration: Value| {
            let payload = json!({"units": {"length": "mm"}, "configuration": configuration,
                "items": [carton("a", 40, 30), carton("b", 50, 20)],
                "containers": carton_box()});
            let request = crate::api::request_from_json(&payload).expect("a valid request");
            super::adds_block_beam_start(&request, &request.free_instances(), &[])
        };
        assert!(joins(json!({"solver_profile": "quality"})));
        assert!(joins(
            json!({"solver_profile": "balanced", "objective": "maximum_volume"})
        ));
        for configuration in [
            json!({"solver_profile": "balanced"}),
            json!({"solver_profile": "fast", "objective": "maximum_volume"}),
            json!({"solver_profile": "quality", "minimum_support_ratio": 0.5}),
            json!({"solver_profile": "quality", "solvers": ["extreme_points"]}),
        ] {
            assert!(!joins(configuration.clone()), "{configuration}");
        }
    }

    #[test]
    fn the_block_beam_reads_the_built_in_order_whatever_start_came_first() {
        let payload = json!({"units": {"length": "mm"},
            "configuration": {"solver_profile": "quality", "time_limit_ms": 60_000},
            "items": four_similar_cartons(), "containers": carton_box()});
        let request = crate::api::request_from_json(&payload).expect("a valid request");
        let instances = request.free_instances();
        let sorted = super::sort_volume(instances.clone(), &request.config.objective);
        let mut reversed = sorted.clone();
        reversed.reverse();
        let kept = ("volume".into(), sorted);
        let shuffled = ("shuffle-1".into(), reversed);
        let [kept, shuffled, none] = [Some(&kept), Some(&shuffled), None].map(|first| {
            super::run_block_beam(
                &request,
                &instances,
                ("volume", super::sort_volume),
                first,
                &Deadline::new(60_000),
            )
        });
        assert_eq!(kept.algorithm.solver, "block_beam:volume");
        assert!(!kept.containers.is_empty());
        for other in [&shuffled, &none] {
            assert_eq!(kept.algorithm.solver, other.algorithm.solver);
            assert_eq!(
                format!("{:?}", kept.containers),
                format!("{:?}", other.containers)
            );
        }
    }

    #[cfg(packvium_block_beam)]
    #[test]
    fn the_beam_uses_the_reference_copy_order_for_placements_and_leftovers() {
        // Same winning request as packvium-python/tests/test_block_beam.py.
        for (profile, boxes, count) in [
            ("balanced", 1, 108),
            ("quality", 1, 110),
            ("quality", 2, 218),
        ] {
            let items = [(108, 76, 30, 40), (110, 43, 25, 33), (92, 81, 55, 39)]
                .into_iter()
                .enumerate()
                .map(|(i, (length, width, height, quantity))| {
                    json!({
                        "id": format!("carton-{i}"), "quantity": quantity * boxes, "weight": 100,
                        "dimensions": {"length": length, "width": width, "height": height}
                    })
                })
                .collect::<Vec<_>>();
            let request = json!({
                "items": items,
                "containers": [{"id": "truck", "quantity": boxes,
                    "inner_dimensions": {"length": 587, "width": 233, "height": 220}}],
                "configuration": {"solver_profile": profile, "objective": "maximum_volume",
                    "multi_start_orders": 1, "time_limit_ms": 60_000,
                    "effort_budget": {"max_candidates_evaluated": 3000, "max_search_nodes": 20_000}}
            });
            let result: Value =
                serde_json::from_str(&pack_json(&request.to_string()).unwrap()).unwrap();
            let placed = result["containers"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|c| c["placements"].as_array().unwrap())
                .collect::<Vec<_>>();
            if boxes == 2 {
                assert!(
                    result["unpacked_items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|u| u["reason"] == "effort_limit")
                );
            }
            assert_eq!(placed.len(), count);
            for (i, quantity) in [40, 33, 39].into_iter().enumerate() {
                let kind = format!("carton-{i}");
                let copies = |piece: &&Value| piece["item_type"] == kind;
                let placed_ids = placed
                    .iter()
                    .copied()
                    .filter(copies)
                    .map(|piece| piece["item_id"].as_str().unwrap())
                    .collect::<Vec<_>>();
                let mut expected = (1..=quantity * boxes).collect::<Vec<_>>();
                expected.sort_by_cached_key(|n| n.to_string());
                // The wire contract orders leftovers numerically after the beam chooses them.
                expected[placed_ids.len()..].sort_unstable();
                let mut ids = placed_ids;
                ids.extend(
                    result["unpacked_items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(copies)
                        .map(|piece| piece["item_id"].as_str().unwrap()),
                );
                let expected = expected
                    .into_iter()
                    .map(|n| format!("{kind}#{n}"))
                    .collect::<Vec<_>>();
                assert_eq!(ids, expected);
            }
            assert_eq!(result["algorithm"]["solver"], "block_beam:volume");
        }
    }

    #[cfg(packvium_block_beam)]
    #[test]
    fn the_block_beam_leaves_the_last_restart_to_least_residual() {
        let mut configuration = json!({
            "solver_profile": "balanced",
            "objective": "maximum_volume"
        });
        let run = |configuration| {
            let result = solve(configuration, four_similar_cartons(), carton_box());
            result["termination"]["starts"]
                .as_array()
                .expect("start records")
                .iter()
                .map(|start| start["id"].as_str().expect("start id").to_owned())
                .collect::<Vec<_>>()
        };
        let full = run(configuration.clone());
        let has_residual =
            |starts: &[String]| starts.iter().any(|id| id.contains(":least_residual#"));
        let has_beam = |starts: &[String]| starts.iter().any(|id| id.starts_with("block_beam"));
        assert!(has_residual(&full) && has_beam(&full), "{full:?}");

        configuration["effort_budget"] = json!({"max_restarts": full.len() - 1});
        let limited = run(configuration);
        assert!(has_residual(&limited) && !has_beam(&limited), "{limited:?}");
    }

    #[test]
    fn the_block_start_answers_the_same_request_the_same_way() {
        for profile in ["fast", "balanced"] {
            let run = || {
                without_durations(&solve(
                    json!({"solver_profile": profile, "exact_item_limit": 1}),
                    four_similar_cartons(),
                    carton_box(),
                ))
            };
            let first = run();
            assert_eq!(first["algorithm"]["solver"], "homogeneous_blocks");
            assert_eq!(first, run());
        }
    }

    /// Regression,: the shuffle partner is a property of the seed alone, never of
    /// the pointer width of the target the core happens to be compiled for. The second
    /// assertion is what gives the first its teeth -- it shows this very state answers
    /// differently once the top 32 bits are dropped, so a target-width-dependent
    /// implementation cannot pass both.
    #[test]
    fn the_shuffle_partner_does_not_depend_on_pointer_width() {
        let state = 0x1234_5678_9abc_def0_u64;

        for index in 1..64_usize {
            assert_eq!(swap_index(state, index) as u64, state % (index as u64 + 1));
        }

        let truncated = u64::from(state as u32);
        assert_ne!(state % 7, truncated % 7);
    }

    #[test]
    fn no_restart_budget_is_ever_exceeded() {
        let mixed = json!([
            {"id": "h", "quantity": 2, "tags": ["hz"],
             "dimensions": {"length": "10", "width": "10", "height": "10"}},
            {"id": "p", "quantity": 2,
             "dimensions": {"length": "7", "width": "7", "height": "7"}}
        ]);
        // One item type that the lattice cannot finish: the grid and the orders both run.
        let overflow = json!([{"id": "a", "quantity": 9,
                               "dimensions": {"length": "20", "width": "20", "height": "20"}}]);
        let grouped = json!([
            {"id": "g", "quantity": 2, "group": "set",
             "dimensions": {"length": "10", "width": "10", "height": "10"}},
            {"id": "p", "quantity": 3,
             "dimensions": {"length": "7", "width": "7", "height": "7"}}
        ]);
        let container = json!([{"id": "box", "quantity": 1,
                                "inner_dimensions": {"length": "40", "width": "40", "height": "40"}}]);
        let settings = [
            json!({"solver_profile": "fast"}),
            json!({"solver_profile": "balanced"}),
            json!({"solver_profile": "quality"}),
            json!({"solver_profile": "exact_small"}),
            json!({"solver_profile": "quality", "container_plan_beam_width": 2}),
            json!({"solver_profile": "quality", "objective": "lowest_cost"}),
            json!({"solver_profile": "balanced",
                   "solvers": ["maximal_spaces", "layer", "homogeneous_blocks"]}),
        ];
        for items in [&mixed, &overflow, &grouped] {
            for setting in &settings {
                for restarts in 1..=12 {
                    let mut configuration = setting.clone();
                    configuration["effort_budget"] = json!({"max_restarts": restarts});
                    let result = solve(configuration, items.clone(), container.clone());
                    let started = result["termination"]["starts"]
                        .as_array()
                        .expect("start records")
                        .iter()
                        .filter(|start| start["started"] == json!(true))
                        .count();
                    assert!(
                        (1..=restarts).contains(&started),
                        "{setting} max_restarts={restarts} {items}: {started} runs"
                    );
                    assert_eq!(result["termination"]["code"], "complete", "{setting}");
                }
            }
        }
    }

    #[test]
    fn a_single_restart_is_the_profiles_first_run() {
        let items = json!([
            {"id": "h", "quantity": 2,
             "dimensions": {"length": "10", "width": "10", "height": "10"}},
            {"id": "p", "quantity": 2,
             "dimensions": {"length": "7", "width": "7", "height": "7"}}
        ]);
        let container = json!([{"id": "box",
                                "inner_dimensions": {"length": "40", "width": "40", "height": "40"}}]);
        for (profile, solver) in [
            ("balanced", "extreme_points"),
            ("quality", "extreme_points"),
            ("exact_small", "exact_small"),
        ] {
            let configuration =
                json!({"solver_profile": profile, "effort_budget": {"max_restarts": 1}});
            let result = solve(configuration, items.clone(), container.clone());
            assert_eq!(start_solvers(&result), [solver], "{profile}");
            assert_eq!(result["complete"], json!(true), "{profile}");
        }
    }

    #[test]
    fn an_explicit_grid_solver_falls_back_without_mixing_nested_item_types() {
        let request = r#"{
            "units":{"length":"mm"},
            "configuration":{
                "solver_profile":"fast",
                "solvers":["grid"],
                "time_limit_ms":300000
            },
            "items":[
                {
                    "id":"a",
                    "dimensions":{"length":"100","width":"100","height":"100"},
                    "allowed_rotations":["LWH"],
                    "nesting_height":"40"
                },
                {
                    "id":"b",
                    "dimensions":{"length":"100","width":"100","height":"100"},
                    "allowed_rotations":["LWH"],
                    "nesting_height":"40"
                }
            ],
            "containers":[{
                "id":"cell",
                "quantity":2,
                "inner_dimensions":{"length":"100","width":"100","height":"160"}
            }]
        }"#;

        let output = pack_json(request).expect("explicit grid fallback request");
        let result: serde_json::Value = serde_json::from_str(&output).unwrap();

        assert_eq!(result["complete"], true);
        assert_eq!(result["algorithm"]["solver"], "grid:fallback");
        assert_eq!(result["summary"]["container_count"], 2);
        assert!(
            result["containers"]
                .as_array()
                .unwrap()
                .iter()
                .all(|container| {
                    container["placements"].as_array().unwrap().len() == 1
                        && container["placements"][0]["top_load"]["ticks"] == 0
                })
        );
    }

    #[test]
    fn the_block_solver_fallback_packs_the_same_whichever_way_the_items_are_listed() {
        // A stacking group sends the block solver to its fallback. Packed in request order,
        // the slab listed first was left out and only the four cubes were placed.
        let slab = json!({"id": "a", "dimensions": {"length": "100", "width": "100", "height": "50"},
                          "allowed_rotations": ["LWH"], "stacking_group": "A",
                          "accepts_stacking_groups": ["A"]});
        let cubes = json!({"id": "b", "quantity": 4, "stacking_group": "B",
                           "dimensions": {"length": "50", "width": "50", "height": "50"}});
        let crate_box = json!([{"id": "crate", "quantity": 1, "inner_dimensions":
                                {"length": "100", "width": "100", "height": "100"}}]);
        let configuration = json!({"solver_profile": "quality", "solvers": ["homogeneous_blocks"],
                                   "multi_start_orders": 1});
        for items in [json!([slab, cubes]), json!([cubes, slab])] {
            let result = solve(configuration.clone(), items, crate_box.clone());
            assert_eq!(result["algorithm"]["solver"], "homogeneous_blocks:fallback");
            assert_eq!(result["summary"]["packed_item_count"], 5);
            assert_eq!(result["summary"]["container_count"], 1);
        }
    }

    #[test]
    fn fast_profile_limits_starts_to_one() {
        let result = solve(
            json!({"solver_profile": "fast", "solvers": ["extreme_points"]}),
            four_similar_cartons(),
            carton_box(),
        );
        let starts = result["termination"]["starts"].as_array().expect("starts");
        assert_eq!(starts.len(), 1);
        let id = starts[0]["id"].as_str().expect("start id");
        assert!(
            id.contains("volume"),
            "fast profile start must use volume order: {id}"
        );
    }

    #[test]
    fn effort_budget_max_restarts_limits_start_orders() {
        let result = solve(
            json!({
                "solver_profile": "balanced",
                "multi_start_orders": 6,
                "solvers": ["extreme_points"],
                "effort_budget": {"max_restarts": 2}
            }),
            four_similar_cartons(),
            carton_box(),
        );
        let starts = result["termination"]["starts"].as_array().expect("starts");
        assert!(
            starts.len() <= 2,
            "max_restarts must cap starts: {starts:?}"
        );
    }

    /// Regression (conformance `regression-stacking-under`): volume, base area and longest
    /// edge all put `wide, wide, tall, tall, small`, and so did the one shuffle, so `balanced`
    /// spent four of its six starts on one order and shipped two boxes. Only an order that
    /// leads with one `wide` then a `tall` fits all five in the widebox, which Python finds;
    /// a freed start runs the base-area order with its first `wide` and `tall` swapped.
    #[test]
    fn balanced_never_spends_two_starts_on_one_item_type_order() {
        let items = json!([
            {"id": "wide", "quantity": 2, "stackable": false,
             "dimensions": {"length": "83", "width": "75", "height": "54"},
             "weight": {"value": "473", "unit": "g"}},
            {"id": "tall", "quantity": 2, "group": "a",
             "dimensions": {"length": "56", "width": "24", "height": "68"},
             "weight": {"value": "271", "unit": "g"}},
            {"id": "small", "stackable": false, "minimum_support_ratio": 0.75,
             "dimensions": {"length": "45", "width": "24", "height": "33"},
             "weight": {"value": "479", "unit": "g"}}
        ]);
        let containers = json!([
            {"id": "tallbox", "quantity": 2, "cost_minor": 390,
             "inner_dimensions": {"length": "100", "width": "136", "height": "203"}},
            {"id": "widebox", "cost_minor": 74,
             "inner_dimensions": {"length": "100", "width": "148", "height": "136"}}
        ]);
        let result = solve(
            json!({"solver_profile": "balanced", "clearance": "2", "minimum_support_ratio": 0.5}),
            items,
            containers,
        );

        assert_eq!(score(&result)[..4], [0, 1, 74, 557_470]);
        assert_eq!(
            result["algorithm"]["solver"],
            "extreme_points:base_area+swap-1"
        );
        let starts = result["termination"]["starts"]
            .as_array()
            .expect("start records")
            .iter()
            .map(|start| start["id"].as_str().expect("start id").to_owned())
            .collect::<Vec<_>>();
        for repeated in ["volume", "longest_edge", "shuffle-5"] {
            assert!(
                starts
                    .iter()
                    .all(|id| !id.starts_with(&format!("extreme_points:{repeated}#"))),
                "{repeated} repeats the base-area order: {starts:?}"
            );
        }
    }

    /// Regression (conformance `regression-cumulative-weight-never-exceeds-max-payload`): the
    /// far corner stands the second carton beside the first along the 480 mm wall, which
    /// leaves no floor for a third, so every own start packs four where five fit by weight.
    /// The added start ranks by the reference key, keeps the floor row whole, and wins. The
    /// tags keep the request past the exact search's item limit and off the uniform grid.
    #[test]
    fn balanced_adds_a_least_residual_start_that_wins_outright() {
        let items = json!([{"id": "carton", "quantity": 6,
                            "dimensions": {"length": "165", "width": "160", "height": "262"},
                            "weight": {"value": "5375", "unit": "g"}},
                           {"id": "tag", "quantity": 3,
                            "dimensions": {"length": "20", "width": "20", "height": "20"},
                            "weight": {"value": "10", "unit": "g"}}]);
        let containers = json!([{"id": "box", "quantity": 1,
                                 "inner_dimensions": {"length": "376", "width": "480", "height": "336"},
                                 "max_payload": {"value": "31500", "unit": "g"}}]);
        let result = solve(
            json!({"solver_profile": "balanced"}),
            items.clone(),
            containers.clone(),
        );

        assert_eq!(result["summary"]["packed_item_count"], 8);
        let solver = result["algorithm"]["solver"].as_str().expect("solver");
        assert!(solver.ends_with(":least_residual"), "{solver}");
        let own = solve(
            json!({"solver_profile": "balanced", "solvers": ["extreme_points"]}),
            items,
            containers,
        );
        assert_eq!(own["summary"]["packed_item_count"], 7);
    }

    /// A tie keeps the profile's own answer, and the start that only tied keeps its record;
    /// `fast`, an explicit solver list and a single order never add it.
    #[test]
    fn a_least_residual_start_that_only_ties_keeps_the_own_answer() {
        let ids = |result: &Value| {
            result["termination"]["starts"]
                .as_array()
                .expect("start records")
                .iter()
                .map(|start| start["id"].as_str().expect("start id").to_owned())
                .collect::<Vec<_>>()
        };
        let residual = |result: &Value| ids(result).iter().any(|id| id.contains(":least_residual"));
        let balanced = solve(
            json!({"solver_profile": "balanced"}),
            four_similar_cartons(),
            carton_box(),
        );
        assert!(residual(&balanced), "{:?}", ids(&balanced));
        assert!(
            !balanced["algorithm"]["solver"]
                .as_str()
                .expect("solver")
                .contains(":least_residual")
        );
        for configuration in [
            json!({"solver_profile": "fast"}),
            json!({"solver_profile": "balanced", "solvers": ["extreme_points"]}),
            json!({"solver_profile": "balanced", "multi_start_orders": 1}),
            json!({"solver_profile": "quality"}),
        ] {
            let result = solve(configuration.clone(), four_similar_cartons(), carton_box());
            assert!(!residual(&result), "{configuration}: {:?}", ids(&result));
        }
    }

    #[test]
    fn portfolio_order_strategies_tie_break_deterministically_by_id() {
        use super::{
            sort_base, sort_constrained, sort_edge, sort_small_edge, sort_small_volume,
            sort_volume, sort_weight,
        };
        use crate::api::request_from_json;

        let req = request_from_json(&json!({
            "units": {"length": "mm"},
            "items": [
                {"id": "item_b", "dimensions": {"length": "100", "width": "100", "height": "100"}},
                {"id": "item_a", "dimensions": {"length": "100", "width": "100", "height": "100"}}
            ],
            "containers": [{"id": "c", "inner_dimensions": {"length": "200", "width": "200", "height": "200"}}]
        }))
        .expect("valid request");

        let items = req.instances();
        for sort_fn in [
            sort_volume,
            sort_small_edge,
            sort_small_volume,
            sort_base,
            sort_edge,
            sort_weight,
            sort_constrained,
        ] {
            let sorted = sort_fn(items.clone(), "default");
            assert_eq!(sorted[0].item.id, "item_a");
            assert_eq!(sorted[1].item.id, "item_b");
        }
    }

    fn result_named(solver: &str, score: i128) -> crate::model::PackingResult {
        crate::model::PackingResult {
            status: crate::model::PackingStatus::BestFound,
            containers: Vec::new(),
            unpacked: Vec::new(),
            algorithm: crate::model::AlgorithmReport {
                solver: solver.into(),
                ..Default::default()
            },
            score: vec![score],
            warnings: Vec::new(),
            alternatives: Vec::new(),
            feasibility: None,
            termination: None,
            optimality: None,
            objective: "default".into(),
            catalog_versions_used: Vec::new(),
            currency: None,
        }
    }

    #[test]
    fn the_refined_orders_are_the_best_greedy_ones_then_profile_order() {
        let orders = ["volume", "edge", "base"]
            .map(|name| (name.to_owned(), Vec::new()))
            .to_vec();
        let greedy = [
            result_named("extreme_points:base:greedy", 2),
            // Neither an extreme-point greedy start nor a known order: both are passed over.
            result_named("extreme_points:edge:beam", 0),
            result_named("maximal_spaces:volume:greedy", 0),
            result_named("extreme_points:unknown:greedy", 1),
        ];
        let names = |count| {
            super::best_greedy_orders(&greedy, &orders, count)
                .into_iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(1), ["base"]);
        // Too few greedy answers to fill the count: the rest follow in profile order.
        assert_eq!(names(2), ["base", "volume"]);
        assert_eq!(names(5), ["base", "volume", "edge"]);
    }

    #[test]
    fn a_single_start_cut_off_by_the_clock_reports_the_clock_not_the_budget() {
        let mut result = result_named("grid", 0);
        result.algorithm.time_limit_reached = true;
        result.algorithm.effort_limit_reached = true;
        let finished = super::finalize_single_start(result, false);
        assert!(finished.algorithm.time_limit_reached);
        assert!(!finished.algorithm.effort_limit_reached);
        let termination = finished.termination.expect("termination");
        assert_eq!(termination.attributes["winning_start_truncated"], true);
    }
}
