//! Dominance and the report built from it (`packvium-python/tests/test_pareto.py`).
//!
//! The module's one job: never collapse a trade-off into a single number. A result dominates
//! another only when it is no worse on every named axis and strictly better on at least one,
//! and when two results survive that, the report says so instead of picking.

use packvium_core::intelligence::pareto::{
    CandidateResult, HigherIsBetter, Metrics, ParetoError, ProfileReport, dominates,
    generate_report,
};

fn metrics(pairs: &[(&str, f64)]) -> Metrics {
    pairs
        .iter()
        .map(|(axis, value)| ((*axis).to_owned(), *value))
        .collect()
}

fn directions(pairs: &[(&str, bool)]) -> HigherIsBetter {
    pairs
        .iter()
        .map(|(axis, higher)| ((*axis).to_owned(), *higher))
        .collect()
}

/// Cost is cheaper-is-better, utilisation is higher-is-better.
fn cost_and_utilisation() -> HigherIsBetter {
    directions(&[("cost", false), ("utilisation", true)])
}

fn cu(cost: f64, utilisation: f64) -> Metrics {
    metrics(&[("cost", cost), ("utilisation", utilisation)])
}

fn candidate(engine: &str, cost: f64, utilisation: f64) -> CandidateResult {
    candidate_in("balanced", engine, cost, utilisation)
}

fn candidate_in(profile: &str, engine: &str, cost: f64, utilisation: f64) -> CandidateResult {
    CandidateResult::new(profile, engine, cu(cost, utilisation)).unwrap()
}

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn refusal_message(result: Result<bool, ParetoError>) -> String {
    result.expect_err("refused").to_string()
}

// ------------------------------------------------------------------------------ dominance

#[test]
fn better_on_both_axes_dominates() {
    assert!(dominates(&cu(8.0, 0.9), &cu(10.0, 0.7), &cost_and_utilisation()).unwrap());
}

#[test]
fn worse_on_both_axes_does_not() {
    assert!(!dominates(&cu(12.0, 0.6), &cu(10.0, 0.7), &cost_and_utilisation()).unwrap());
}

#[test]
fn a_genuine_trade_off_dominates_in_neither_direction() {
    let (cheap, dense) = (cu(8.0, 0.6), cu(12.0, 0.9));
    assert!(!dominates(&cheap, &dense, &cost_and_utilisation()).unwrap());
    assert!(!dominates(&dense, &cheap, &cost_and_utilisation()).unwrap());
}

#[test]
fn identical_metrics_dominate_in_neither_direction() {
    let same = cu(10.0, 0.8);
    assert!(!dominates(&same, &same.clone(), &cost_and_utilisation()).unwrap());
}

#[test]
fn equal_on_one_axis_and_better_on_the_other_dominates() {
    assert!(dominates(&cu(10.0, 0.9), &cu(10.0, 0.8), &cost_and_utilisation()).unwrap());
}

#[test]
fn direction_is_read_from_the_map_rather_than_guessed() {
    let (low, high) = (metrics(&[("cost", 8.0)]), metrics(&[("cost", 12.0)]));
    assert!(dominates(&low, &high, &directions(&[("cost", false)])).unwrap());
    assert!(dominates(&high, &low, &directions(&[("cost", true)])).unwrap());
}

#[test]
fn an_axis_missing_from_either_side_is_refused() {
    let only_cost = |cost| metrics(&[("cost", cost)]);
    for (left, right) in [
        (only_cost(8.0), cu(10.0, 0.7)),
        (cu(8.0, 0.9), only_cost(10.0)),
    ] {
        let refused = dominates(&left, &right, &cost_and_utilisation()).unwrap_err();
        assert!(matches!(refused, ParetoError::InconsistentAxes(_)));
        assert_eq!(
            refused.to_string(),
            "missing metric axis/axes: ['utilisation']"
        );
    }
}

#[test]
fn an_axis_absent_from_the_direction_map_is_simply_not_compared() {
    assert!(
        dominates(
            &metrics(&[("cost", 8.0), ("weight", 99.0)]),
            &metrics(&[("cost", 10.0), ("weight", 1.0)]),
            &directions(&[("cost", false)])
        )
        .unwrap()
    );
}

#[test]
fn a_nan_on_either_side_is_refused_rather_than_counted_equal() {
    let cheaper = directions(&[("cost", false)]);
    let (nan, one) = (metrics(&[("cost", f64::NAN)]), metrics(&[("cost", 1.0)]));
    assert_eq!(
        refusal_message(dominates(&nan, &one, &cheaper)),
        "left candidate: metric 'cost' is NaN and cannot be compared"
    );
    let refused = dominates(&one, &nan, &cheaper).unwrap_err();
    assert!(matches!(refused, ParetoError::NonFiniteMetric(_)));
    assert_eq!(
        refused.to_string(),
        "right candidate: metric 'cost' is NaN and cannot be compared"
    );
}

#[test]
fn infinities_compare_as_the_ends_of_the_number_line() {
    let cheaper = directions(&[("cost", false)]);
    let (five, inf) = (
        metrics(&[("cost", 5.0)]),
        metrics(&[("cost", f64::INFINITY)]),
    );
    assert!(dominates(&five, &inf, &cheaper).unwrap());
    assert!(!dominates(&inf, &five, &cheaper).unwrap());
    assert!(!dominates(&inf, &inf, &cheaper).unwrap());
}

// ----------------------------------------------------------------------------- the report

#[test]
fn one_dominant_candidate_becomes_the_named_winner() {
    let reports = generate_report(
        &[candidate("python", 10.0, 0.7), candidate("php", 8.0, 0.9)],
        &cost_and_utilisation(),
    )
    .unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].winner(), Some("php"));
    assert_eq!(reports[0].pareto_optimal(), names(&["php"]));
    assert_eq!(reports[0].dominated(), names(&["python"]));
}

#[test]
fn a_trade_off_leaves_no_winner_and_lists_both() {
    let reports = generate_report(
        &[candidate("python", 8.0, 0.6), candidate("php", 12.0, 0.9)],
        &cost_and_utilisation(),
    )
    .unwrap();
    assert_eq!(reports[0].winner(), None);
    assert_eq!(reports[0].pareto_optimal(), names(&["php", "python"]));
    assert!(reports[0].dominated().is_empty());
}

#[test]
fn a_single_candidate_is_optimal_by_default() {
    let reports =
        generate_report(&[candidate("python", 10.0, 0.7)], &cost_and_utilisation()).unwrap();
    assert_eq!(reports[0].pareto_optimal(), names(&["python"]));
    assert_eq!(reports[0].winner(), Some("python"));
}

#[test]
fn three_candidates_split_into_frontier_and_dominated() {
    let reports = generate_report(
        &[
            candidate("cheap", 8.0, 0.6),
            candidate("dense", 12.0, 0.9),
            candidate("worse", 14.0, 0.5),
        ],
        &cost_and_utilisation(),
    )
    .unwrap();
    assert_eq!(reports[0].pareto_optimal(), names(&["cheap", "dense"]));
    assert_eq!(reports[0].dominated(), names(&["worse"]));
    assert_eq!(reports[0].winner(), None);
}

#[test]
fn each_profile_gets_its_own_report_sorted_by_name() {
    let reports = generate_report(
        &[
            candidate_in("quality", "python", 10.0, 0.7),
            candidate_in("fast", "php", 8.0, 0.9),
        ],
        &cost_and_utilisation(),
    )
    .unwrap();
    let profiles: Vec<&str> = reports.iter().map(ProfileReport::profile).collect();
    assert_eq!(profiles, ["fast", "quality"]);
}

#[test]
fn frontier_and_dominated_are_each_sorted() {
    let forward = generate_report(
        &[candidate("zeta", 8.0, 0.6), candidate("alpha", 12.0, 0.9)],
        &cost_and_utilisation(),
    )
    .unwrap();
    let reverse = generate_report(
        &[candidate("alpha", 12.0, 0.9), candidate("zeta", 8.0, 0.6)],
        &cost_and_utilisation(),
    )
    .unwrap();
    assert_eq!(forward[0].pareto_optimal(), reverse[0].pareto_optimal());
    assert_eq!(forward[0].pareto_optimal(), names(&["alpha", "zeta"]));
}

#[test]
fn no_candidates_produces_no_reports() {
    assert!(
        generate_report(&[], &cost_and_utilisation())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn two_results_for_one_engine_in_one_profile_are_refused() {
    let refused = generate_report(
        &[
            candidate("python", 10.0, 0.7),
            candidate("python", 8.0, 0.9),
        ],
        &cost_and_utilisation(),
    )
    .unwrap_err();
    assert!(matches!(refused, ParetoError::DuplicateEngine(_)));
    assert_eq!(
        refused.to_string(),
        "profile 'balanced' has more than one result for the same engine"
    );
}

#[test]
fn an_empty_direction_map_is_refused() {
    let refused =
        generate_report(&[candidate("python", 10.0, 0.7)], &HigherIsBetter::new()).unwrap_err();
    assert_eq!(
        refused,
        ParetoError::InvalidArgument("higher_is_better must name at least one metric axis".into())
    );
}

#[test]
fn a_nan_candidate_cannot_reach_the_frontier() {
    // Refused when the candidate is built, so it never reaches a report at all.
    let refused = CandidateResult::new("balanced", "broken", cu(f64::NAN, f64::NAN)).unwrap_err();
    assert_eq!(
        refused,
        ParetoError::NonFiniteMetric(
            "broken on profile balanced: metric 'cost' is NaN and cannot be compared".into()
        )
    );
}

#[test]
fn a_candidate_missing_an_axis_is_refused_by_the_report() {
    // The report's own path for incomplete candidates names the missing axis, as `dominates`
    // does, rather than ranking on what is there.
    let partial = CandidateResult::new("balanced", "php", metrics(&[("cost", 8.0)])).unwrap();
    let refused = generate_report(
        &[candidate("python", 10.0, 0.7), partial],
        &cost_and_utilisation(),
    )
    .unwrap_err();
    assert_eq!(
        refused,
        ParetoError::InconsistentAxes("missing metric axis/axes: ['utilisation']".into())
    );
}

// ------------------------------------------------------------- the report guards its claims

#[test]
fn a_winner_must_be_on_the_frontier() {
    let refused = ProfileReport::new(
        "fast",
        names(&["php"]),
        names(&["python"]),
        Some("python".into()),
    )
    .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "winner, when set, must be one of the Pareto-optimal engines"
    );
}

#[test]
fn a_winner_cannot_be_named_when_two_survive() {
    let refused = ProfileReport::new(
        "fast",
        names(&["php", "python"]),
        vec![],
        Some("php".into()),
    )
    .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "winner can only be set when exactly one candidate is Pareto-optimal"
    );
}

#[test]
fn no_winner_alongside_a_frontier_of_two_is_well_formed() {
    let report = ProfileReport::new("fast", names(&["php", "python"]), vec![], None).unwrap();
    assert_eq!(report.winner(), None);
}

// ------------------------------------------------------------------------ the fast paths

/// A fixed linear congruential sequence: the scenes are the same on every run and host.
struct Scenes(u64);

impl Scenes {
    fn below(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % bound as u64) as usize
    }
}

#[test]
fn prepared_frontiers_match_independent_pairwise_comparison() {
    // The exact range's own edges: an integral metric past them is refused (D-6).
    let values = [
        f64::NEG_INFINITY,
        -9_007_199_254_740_991.0,
        -1.0,
        -0.0,
        0.0,
        1.0,
        9_007_199_254_740_991.0,
        f64::INFINITY,
    ];
    let mut scenes = Scenes(914);
    for dimension in [1, 2, 3, 5] {
        for scene in 0..30 {
            let directions: HigherIsBetter = (0..dimension)
                .map(|axis| (format!("axis{axis}"), scenes.below(2) == 1))
                .collect();
            let candidates: Vec<CandidateResult> = (0..2 + scene * 2)
                .map(|index| {
                    let metrics = directions
                        .keys()
                        .map(|axis| (axis.clone(), values[scenes.below(values.len())]))
                        .collect();
                    CandidateResult::new("p", index.to_string(), metrics).unwrap()
                })
                .collect();
            let mut expected: Vec<String> = candidates
                .iter()
                .enumerate()
                .filter(|(index, candidate)| {
                    !candidates.iter().enumerate().any(|(other_index, other)| {
                        other_index != *index
                            && dominates(other.metrics(), candidate.metrics(), &directions).unwrap()
                    })
                })
                .map(|(_, candidate)| candidate.engine().to_owned())
                .collect();
            expected.sort();
            let reports = generate_report(&candidates, &directions).unwrap();
            assert_eq!(reports.len(), 1);
            assert_eq!(reports[0].pareto_optimal(), expected);
            let mut rest: Vec<String> = candidates
                .iter()
                .map(|candidate| candidate.engine().to_owned())
                .filter(|engine| !expected.contains(engine))
                .collect();
            rest.sort();
            assert_eq!(reports[0].dominated(), rest);
            let reversed: Vec<CandidateResult> = candidates.iter().rev().cloned().collect();
            assert_eq!(generate_report(&reversed, &directions).unwrap(), reports);
        }
    }
}

#[test]
fn a_candidate_reads_back_its_profile() {
    assert_eq!(candidate_in("bulky", "rust", 1.0, 0.5).profile(), "bulky");
}

///, the owner's decision of 2026-12-19: every finite metric is admitted as given. Replaces
/// 's `a_metric_outside_the_exact_range_is_refused_by_value`, which pinned the refusal.
#[test]
fn every_finite_metric_is_admitted_as_given() {
    for value in [
        9_007_199_254_740_992.0,
        -9_007_199_254_740_992.0,
        1e300,
        3_628_738_960_000_000_000.0,
        9_007_199_254_740_991.0,
        -9_007_199_254_740_991.0,
        0.5,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        let candidate =
            CandidateResult::new("p", "e", Metrics::from([("cost".to_owned(), value)])).unwrap();
        assert_eq!(candidate.metrics()["cost"], value);
    }
}

/// Metrics are `f64`, so every pair compares by the exact value it holds, including past 2^53.
#[test]
fn values_past_the_range_are_ordered_by_exact_value() {
    let directions = std::collections::BTreeMap::from([("cost".to_owned(), false)]);
    let at = |value: f64| Metrics::from([("cost".to_owned(), value)]);
    for (smaller, larger) in [
        (9_007_199_254_740_991.0, 9_007_199_254_740_992.0),
        (9_007_199_254_740_992.0, 9_007_199_254_740_994.0),
        (-9_007_199_254_740_994.0, -9_007_199_254_740_992.0),
        (3_628_738_960_000_000_000.0, 3_628_738_960_000_000_512.0),
        (9_007_199_254_740_991.0, 3_628_738_960_000_000_000.0),
        (1e300, f64::INFINITY),
        (f64::NEG_INFINITY, -1e300),
    ] {
        assert!(dominates(&at(smaller), &at(larger), &directions).unwrap());
        assert!(!dominates(&at(larger), &at(smaller), &directions).unwrap());
        assert!(!dominates(&at(larger), &at(larger), &directions).unwrap());
    }
}
