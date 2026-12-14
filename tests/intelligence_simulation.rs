//! Scenario runs and the order-by-order comparison built from them
//! (`packvium-python/tests/test_simulation.py`).
//!
//! The comparison's one rule: a scenario is compared **per order**, never as a blended delta.

use std::cell::RefCell;
use std::collections::BTreeMap;

use packvium_core::intelligence::pareto::{HigherIsBetter, ProfileReport};
use packvium_core::intelligence::simulation::{
    OrderRunResult, OrderRunSpec, ScenarioError, ScenarioResult, ScenarioVersionPin,
    VersionPinSpec, compare_scenarios, run_scenario,
};

fn pin(catalog_version: i64) -> ScenarioVersionPin {
    ScenarioVersionPin::new(VersionPinSpec {
        catalog_version: Some(catalog_version),
        ..VersionPinSpec::default()
    })
    .unwrap()
}

fn directions() -> HigherIsBetter {
    [("cost".to_owned(), false), ("utilisation".to_owned(), true)].into()
}

fn run_of(spec: OrderRunSpec) -> Result<OrderRunResult, ScenarioError> {
    OrderRunResult::new(spec)
}

fn costing(order_id: &str, cost: f64) -> OrderRunResult {
    run_of(OrderRunSpec {
        order_id: order_id.into(),
        succeeded: true,
        metrics: [("cost".to_owned(), cost)].into(),
        ..OrderRunSpec::default()
    })
    .unwrap()
}

/// `None` means the arm could not pack that order.
type Table = BTreeMap<&'static str, Option<(f64, f64)>>;

fn table(rows: &[(&'static str, Option<(f64, f64)>)]) -> Table {
    rows.iter().copied().collect()
}

/// An evaluator that replays a table.
fn arm(
    table: Table,
) -> impl FnMut(&str, &ScenarioVersionPin) -> Result<OrderRunResult, ScenarioError> {
    move |order_id, _| {
        run_of(match table[order_id] {
            None => OrderRunSpec {
                order_id: order_id.into(),
                failure_reason: Some("no carton fits".into()),
                ..OrderRunSpec::default()
            },
            Some((cost, utilisation)) => OrderRunSpec {
                order_id: order_id.into(),
                succeeded: true,
                metrics: [
                    ("cost".to_owned(), cost),
                    ("utilisation".to_owned(), utilisation),
                ]
                .into(),
                ..OrderRunSpec::default()
            },
        })
    }
}

fn scenario(
    name: &str,
    orders: &[&str],
    rows: &[(&'static str, Option<(f64, f64)>)],
) -> ScenarioResult {
    run_scenario(name, &pin(1), orders, arm(table(rows))).unwrap()
}

// --------------------------------------------------------------------- running a scenario

#[test]
fn every_order_is_evaluated_in_the_given_sequence() {
    let seen = RefCell::new(Vec::new());
    let result = run_scenario("s", &pin(1), &["b", "a", "c"], |order_id, _| {
        seen.borrow_mut().push(order_id.to_owned());
        Ok::<_, ScenarioError>(costing(order_id, 1.0))
    })
    .unwrap();
    assert_eq!(seen.into_inner(), ["b", "a", "c"]);
    assert_eq!(result.order_ids(), ["b", "a", "c"]);
}

#[test]
fn the_pin_reaches_the_evaluator_unchanged() {
    let mut seen = Vec::new();
    run_scenario("s", &pin(1), &["a"], |order_id, version_pin| {
        seen.push(version_pin.clone());
        Ok::<_, ScenarioError>(costing(order_id, 1.0))
    })
    .unwrap();
    assert_eq!(seen, [pin(1)]);
}

#[test]
fn the_same_arguments_reproduce_an_equal_result() {
    let rows = [("a", Some((10.0, 0.7))), ("b", Some((12.0, 0.8)))];
    assert_eq!(
        scenario("s", &["a", "b"], &rows),
        scenario("s", &["a", "b"], &rows)
    );
}

#[test]
fn a_failed_order_is_carried_rather_than_dropped() {
    let result = scenario("s", &["a", "b"], &[("a", Some((10.0, 0.7))), ("b", None)]);
    let succeeded: Vec<bool> = result
        .runs()
        .iter()
        .map(OrderRunResult::succeeded)
        .collect();
    assert_eq!(succeeded, [true, false]);
    assert_eq!(result.runs()[1].failure_reason(), Some("no carton fits"));
}

#[test]
fn an_evaluator_error_stops_the_run_and_is_returned_unchanged() {
    let refused = run_scenario("s", &pin(1), &["a", "b"], |order_id, _| {
        if order_id == "b" {
            return Err(ScenarioError::InvalidArgument("evaluator broke".into()));
        }
        Ok(costing(order_id, 1.0))
    })
    .unwrap_err();
    assert_eq!(refused.to_string(), "evaluator broke");
}

#[test]
fn an_empty_corpus_is_refused_after_running() {
    let refused = run_scenario::<&str, ScenarioError, _>("s", &pin(1), &[], |order_id, _| {
        Ok(costing(order_id, 1.0))
    })
    .unwrap_err();
    assert_eq!(refused.to_string(), "order_ids cannot be empty");
}

#[test]
fn metrics_are_read_only_once_the_run_exists() {
    // The run hands out a shared reference only; a caller's copy cannot reach it.
    let run = costing("a", 1.0);
    let mut copy = run.metrics().clone();
    copy.insert("cost".into(), 2.0);
    assert_eq!(run.metrics()["cost"], 1.0);
}

// ------------------------------------------------------------------ a run guards its claims

#[test]
fn a_succeeded_run_must_report_a_metric() {
    let refused = run_of(OrderRunSpec {
        order_id: "a".into(),
        succeeded: true,
        ..OrderRunSpec::default()
    })
    .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "a succeeded run must report at least one metric"
    );
}

#[test]
fn a_failed_run_must_say_why() {
    for failure_reason in [None, Some(String::new())] {
        let refused = run_of(OrderRunSpec {
            order_id: "a".into(),
            failure_reason,
            ..OrderRunSpec::default()
        })
        .unwrap_err();
        assert_eq!(
            refused.to_string(),
            "a failed run must record a failure_reason"
        );
    }
}

#[test]
fn a_non_finite_metric_is_refused_at_the_run() {
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let refused = run_of(OrderRunSpec {
            order_id: "a".into(),
            succeeded: true,
            metrics: [("cost".to_owned(), value)].into(),
            ..OrderRunSpec::default()
        })
        .unwrap_err();
        assert_eq!(
            refused,
            ScenarioError::InvalidArgument("metric values must be finite".into())
        );
    }
}

#[test]
fn a_run_keeps_its_raw_artifact() {
    let run = run_of(OrderRunSpec {
        order_id: "a".into(),
        succeeded: true,
        metrics: [("cost".to_owned(), 1.0)].into(),
        artifact: serde_json::json!({"carton": "box-a"}),
        ..OrderRunSpec::default()
    })
    .unwrap();
    assert_eq!(run.artifact()["carton"], "box-a");
    assert_eq!(costing("a", 1.0).artifact(), &serde_json::Value::Null);
}

// ------------------------------------------------------------- comparing two scenarios

type Rows = [(&'static str, Option<(f64, f64)>)];

fn pair(baseline: &Rows, treatment: &Rows) -> (ScenarioResult, ScenarioResult) {
    (
        scenario("base", &["a", "b"], baseline),
        scenario("treat", &["a", "b"], treatment),
    )
}

fn by_profile(reports: Vec<ProfileReport>) -> BTreeMap<String, ProfileReport> {
    reports
        .into_iter()
        .map(|report| (report.profile().to_owned(), report))
        .collect()
}

#[test]
fn one_report_per_order() {
    let (base, treat) = pair(
        &[("a", Some((10.0, 0.7))), ("b", Some((12.0, 0.8)))],
        &[("a", Some((8.0, 0.9))), ("b", Some((11.0, 0.85)))],
    );
    let reports = compare_scenarios(&base, &treat, &directions()).unwrap();
    let profiles: Vec<&str> = reports.iter().map(ProfileReport::profile).collect();
    assert_eq!(profiles, ["a", "b"]);
}

#[test]
fn a_dominant_arm_is_named_per_order() {
    let (base, treat) = pair(
        &[("a", Some((10.0, 0.7))), ("b", Some((12.0, 0.8)))],
        &[("a", Some((8.0, 0.9))), ("b", Some((14.0, 0.6)))],
    );
    let reports = by_profile(compare_scenarios(&base, &treat, &directions()).unwrap());
    assert_eq!(reports["a"].winner(), Some("treatment"));
    assert_eq!(reports["b"].winner(), Some("baseline"));
}

#[test]
fn a_real_trade_off_on_one_order_leaves_that_order_without_a_winner() {
    let (base, treat) = pair(
        &[("a", Some((10.0, 0.7))), ("b", Some((12.0, 0.8)))],
        &[("a", Some((8.0, 0.9))), ("b", Some((14.0, 0.9)))],
    );
    let reports = by_profile(compare_scenarios(&base, &treat, &directions()).unwrap());
    assert_eq!(reports["a"].winner(), Some("treatment"));
    assert_eq!(reports["b"].winner(), None);
    assert_eq!(reports["b"].pareto_optimal(), ["baseline", "treatment"]);
}

#[test]
fn an_order_only_one_arm_could_pack_reports_that_arm_alone() {
    let (base, treat) = pair(
        &[("a", Some((10.0, 0.7))), ("b", Some((12.0, 0.8)))],
        &[("a", Some((8.0, 0.9))), ("b", None)],
    );
    let reports = by_profile(compare_scenarios(&base, &treat, &directions()).unwrap());
    assert_eq!(reports["b"].pareto_optimal(), ["baseline"]);
    // Named winner, and not a win: there was only one candidate to be optimal.
    assert_eq!(reports["b"].winner(), Some("baseline"));
}

#[test]
fn an_order_neither_arm_could_pack_produces_no_report() {
    let (base, treat) = pair(
        &[("a", Some((10.0, 0.7))), ("b", None)],
        &[("a", Some((8.0, 0.9))), ("b", None)],
    );
    let reports = compare_scenarios(&base, &treat, &directions()).unwrap();
    let profiles: Vec<&str> = reports.iter().map(ProfileReport::profile).collect();
    assert_eq!(profiles, ["a"]);
}

#[test]
fn two_different_corpora_are_refused_rather_than_intersected() {
    let base = scenario(
        "base",
        &["a", "b"],
        &[("a", Some((10.0, 0.7))), ("b", Some((12.0, 0.8)))],
    );
    let treat = scenario(
        "treat",
        &["a", "c"],
        &[("a", Some((8.0, 0.9))), ("c", Some((9.0, 0.9)))],
    );
    let refused = compare_scenarios(&base, &treat, &directions()).unwrap_err();
    assert!(matches!(refused, ScenarioError::MismatchedOrderCorpus(_)));
    assert_eq!(
        refused.to_string(),
        "baseline and treatment must have run the identical order corpus, in the same order"
    );
}

#[test]
fn the_same_orders_in_a_different_sequence_are_refused() {
    let base = scenario(
        "base",
        &["a", "b"],
        &[("a", Some((10.0, 0.7))), ("b", Some((12.0, 0.8)))],
    );
    let treat = scenario(
        "treat",
        &["b", "a"],
        &[("a", Some((8.0, 0.9))), ("b", Some((11.0, 0.9)))],
    );
    assert!(matches!(
        compare_scenarios(&base, &treat, &directions()),
        Err(ScenarioError::MismatchedOrderCorpus(_))
    ));
}

#[test]
fn the_arms_may_be_pinned_to_different_catalog_versions() {
    let base = scenario("base", &["a"], &[("a", Some((10.0, 0.7)))]);
    let treat = ScenarioResult::new(
        "treat",
        pin(2),
        vec!["a".into()],
        vec![
            run_of(OrderRunSpec {
                order_id: "a".into(),
                succeeded: true,
                metrics: [("cost".to_owned(), 8.0), ("utilisation".to_owned(), 0.9)].into(),
                ..OrderRunSpec::default()
            })
            .unwrap(),
        ],
    )
    .unwrap();
    let reports = compare_scenarios(&base, &treat, &directions()).unwrap();
    assert_eq!(reports[0].winner(), Some("treatment"));
    assert_eq!(treat.version_pin().catalog_version(), Some(2));
    assert_eq!(treat.scenario_id(), "treat");
}

#[test]
fn a_comparison_the_report_refuses_is_returned_as_its_error() {
    let (base, treat) = pair(
        &[("a", Some((10.0, 0.7))), ("b", Some((12.0, 0.8)))],
        &[("a", Some((8.0, 0.9))), ("b", Some((11.0, 0.85)))],
    );
    let refused = compare_scenarios(&base, &treat, &HigherIsBetter::new()).unwrap_err();
    assert!(matches!(refused, ScenarioError::Pareto(_)));
    assert_eq!(
        refused.to_string(),
        "higher_is_better must name at least one metric axis"
    );
}

// --------------------------------------------------- a scenario reports its own confidence

fn mixed() -> ScenarioResult {
    scenario(
        "s",
        &["a", "b", "c", "d"],
        &[
            ("a", Some((10.0, 0.7))),
            ("b", None),
            ("c", Some((12.0, 0.8))),
            ("d", Some((9.0, 0.9))),
        ],
    )
}

#[test]
fn the_counts_partition_the_runs() {
    let result = mixed();
    assert_eq!((result.succeeded_count(), result.failed_count()), (3, 1));
    assert_eq!(
        result.succeeded_count() + result.failed_count(),
        result.runs().len()
    );
}

#[test]
fn confidence_is_the_usable_share() {
    assert_eq!(mixed().confidence(), 0.75);
}

#[test]
fn a_wholly_successful_scenario_has_full_confidence() {
    let result = scenario("s", &["a"], &[("a", Some((10.0, 0.7)))]);
    assert_eq!(result.confidence(), 1.0);
    assert_eq!(result.failed_count(), 0);
}

#[test]
fn a_wholly_failed_scenario_has_no_confidence() {
    let result = scenario("s", &["a"], &[("a", None)]);
    assert_eq!(result.confidence(), 0.0);
    assert_eq!(result.succeeded_count(), 0);
}

// ------------------------------------------------------------- reaching one order's run

#[test]
fn the_run_for_a_known_order_comes_back() {
    let result = scenario(
        "s",
        &["a", "b"],
        &[("a", Some((10.0, 0.7))), ("b", Some((12.0, 0.8)))],
    );
    assert_eq!(result.raw_artifact("b").unwrap().metrics()["cost"], 12.0);
}

#[test]
fn an_unknown_order_is_refused_by_name() {
    let result = scenario("s", &["a"], &[("a", Some((10.0, 0.7)))]);
    let refused = result.raw_artifact("zzz").unwrap_err();
    assert!(matches!(refused, ScenarioError::UnknownOrder(_)));
    assert_eq!(refused.to_string(), "no run recorded for order 'zzz'");
}
