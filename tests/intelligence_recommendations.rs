//! Proposing a change, and the single route from a proposal to a published one
//! (`packvium-python/tests/test_recommendations.py`).
//!
//! A proposal is built from a **paired** comparison, so an order only one arm could pack
//! contributes to neither mean. And a `Recommendation` is never itself a mutation: it is
//! handed no registry, and the only path to one is an explicit approval call.

use packvium_core::commerce::catalog::{CatalogRegistry, Snapshot};
use packvium_core::commerce::policy::{
    PolicyAction, PolicyOperator, PolicyRegistry, PolicyScope, Predicate,
};
use packvium_core::intelligence::recommendations::{
    ApprovalRecord, Evidence, ExpectedDelta, PolicyChange, Recommendation, RecommendationError,
    RecommendationSpec, approve, approve_catalog, approve_policy, propose_recommendation,
};
use packvium_core::intelligence::simulation::{
    OrderRunResult, OrderRunSpec, ScenarioError, ScenarioResult, ScenarioVersionPin, VersionPinSpec,
};
use serde_json::json;

const CONSTRAINT: &str = "no placement the validator rejects";
const ROLLBACK: &str = "republish catalog version 1";

fn pin() -> ScenarioVersionPin {
    ScenarioVersionPin::new(VersionPinSpec {
        catalog_version: Some(1),
        ..VersionPinSpec::default()
    })
    .unwrap()
}

fn run(order_id: &str, metrics: &[(&str, f64)]) -> OrderRunResult {
    OrderRunResult::new(OrderRunSpec {
        order_id: order_id.into(),
        succeeded: true,
        metrics: metrics
            .iter()
            .map(|(name, value)| ((*name).to_owned(), *value))
            .collect(),
        ..OrderRunSpec::default()
    })
    .unwrap()
}

fn failed(order_id: &str) -> OrderRunResult {
    OrderRunResult::new(OrderRunSpec {
        order_id: order_id.into(),
        failure_reason: Some("no carton fits".into()),
        ..OrderRunSpec::default()
    })
    .unwrap()
}

/// `None` means the arm could not pack that order.
fn scenario(name: &str, rows: &[(&str, Option<(f64, f64)>)]) -> ScenarioResult {
    let runs = rows
        .iter()
        .map(|(order_id, measured)| match measured {
            None => failed(order_id),
            Some((cost, utilisation)) => {
                run(order_id, &[("cost", *cost), ("utilisation", *utilisation)])
            }
        })
        .collect();
    let order_ids = rows
        .iter()
        .map(|(order_id, _)| (*order_id).to_owned())
        .collect();
    ScenarioResult::new(name, pin(), order_ids, runs).unwrap()
}

fn single(name: &str, run: OrderRunResult) -> ScenarioResult {
    ScenarioResult::new(name, pin(), vec![run.order_id().to_owned()], vec![run]).unwrap()
}

fn evidence(minimum_cohort_size: usize, minimum_confidence: f64) -> Evidence {
    Evidence {
        constraints: vec![CONSTRAINT.into()],
        rollback_plan: ROLLBACK.into(),
        minimum_cohort_size,
        minimum_confidence,
    }
}

fn propose_with(
    baseline: &ScenarioResult,
    treatment: &ScenarioResult,
    evidence: &Evidence,
) -> Result<Option<Recommendation>, RecommendationError> {
    propose_recommendation("rec-1", "cheaper cartons", baseline, treatment, evidence)
}

fn propose(baseline: &ScenarioResult, treatment: &ScenarioResult) -> Option<Recommendation> {
    propose_with(baseline, treatment, &evidence(1, 0.0)).unwrap()
}

fn means(recommendation: &Recommendation) -> Vec<(String, f64, f64)> {
    recommendation
        .expected_deltas()
        .iter()
        .map(|delta| {
            (
                delta.metric().to_owned(),
                delta.baseline_mean(),
                delta.treatment_mean(),
            )
        })
        .collect()
}

// ----------------------------------------------------- a proposal from paired evidence

#[test]
fn the_deltas_are_the_means_of_the_paired_orders() {
    let proposal = propose(
        &scenario("b", &[("a", Some((10.0, 0.6))), ("b", Some((20.0, 0.8)))]),
        &scenario("t", &[("a", Some((8.0, 0.7))), ("b", Some((16.0, 0.9)))]),
    )
    .unwrap();
    assert_eq!(
        means(&proposal),
        [
            ("cost".to_owned(), 15.0, 12.0),
            ("utilisation".to_owned(), 0.7, 0.8)
        ]
    );
}

#[test]
fn deltas_are_sorted_by_metric_name() {
    let proposal = propose(
        &scenario("b", &[("a", Some((10.0, 0.6)))]),
        &scenario("t", &[("a", Some((8.0, 0.7)))]),
    )
    .unwrap();
    let metrics: Vec<&str> = proposal
        .expected_deltas()
        .iter()
        .map(ExpectedDelta::metric)
        .collect();
    assert_eq!(metrics, ["cost", "utilisation"]);
}

#[test]
fn an_order_only_one_arm_packed_is_excluded_from_both_means() {
    let proposal = propose(
        &scenario("b", &[("a", Some((10.0, 0.6))), ("b", Some((100.0, 0.1)))]),
        &scenario("t", &[("a", Some((8.0, 0.7))), ("b", None)]),
    )
    .unwrap();
    assert_eq!(proposal.supporting_order_ids(), ["a"]);
    assert_eq!(proposal.expected_deltas()[0].baseline_mean(), 10.0);
}

#[test]
fn confidence_is_the_paired_share_of_the_whole_corpus() {
    let full = Some((10.0, 0.6));
    let proposal = propose(
        &scenario("b", &[("a", full), ("b", full), ("c", full), ("d", full)]),
        &scenario(
            "t",
            &[
                ("a", Some((8.0, 0.7))),
                ("b", Some((8.0, 0.7))),
                ("c", Some((8.0, 0.7))),
                ("d", None),
            ],
        ),
    )
    .unwrap();
    assert_eq!(proposal.confidence(), 0.75);
}

#[test]
fn only_metrics_both_arms_reported_become_deltas() {
    let proposal = propose(
        &single("b", run("a", &[("cost", 10.0), ("weight", 5.0)])),
        &single("t", run("a", &[("cost", 8.0), ("volume", 3.0)])),
    )
    .unwrap();
    let metrics: Vec<&str> = proposal
        .expected_deltas()
        .iter()
        .map(ExpectedDelta::metric)
        .collect();
    assert_eq!(metrics, ["cost"]);
}

#[test]
fn a_proposal_carries_what_it_was_asked_to_state() {
    let proposal = propose(
        &scenario("b", &[("a", Some((10.0, 0.6)))]),
        &scenario("t", &[("a", Some((8.0, 0.7)))]),
    )
    .unwrap();
    assert_eq!(proposal.recommendation_id(), "rec-1");
    assert_eq!(proposal.proposal(), "cheaper cartons");
    assert_eq!(proposal.constraints(), [CONSTRAINT]);
    assert_eq!(proposal.rollback_plan(), ROLLBACK);
}

// ------------------------------------------------------- withheld rather than hedged

#[test]
fn a_cohort_below_the_floor_produces_nothing() {
    let proposal = propose_with(
        &scenario("b", &[("a", Some((10.0, 0.6)))]),
        &scenario("t", &[("a", Some((8.0, 0.7)))]),
        &evidence(2, 0.0),
    )
    .unwrap();
    assert!(proposal.is_none());
}

#[test]
fn a_confidence_below_the_floor_produces_nothing() {
    let proposal = propose_with(
        &scenario("b", &[("a", Some((10.0, 0.6))), ("b", Some((10.0, 0.6)))]),
        &scenario("t", &[("a", Some((8.0, 0.7))), ("b", None)]),
        &evidence(1, 0.9),
    )
    .unwrap();
    assert!(proposal.is_none());
}

#[test]
fn arms_that_share_no_metric_produce_nothing() {
    assert!(
        propose(
            &single("b", run("a", &[("cost", 10.0)])),
            &single("t", run("a", &[("utilisation", 0.9)])),
        )
        .is_none()
    );
}

#[test]
fn two_different_corpora_are_refused() {
    let refused = propose_with(
        &scenario("b", &[("a", Some((10.0, 0.6)))]),
        &scenario("t", &[("z", Some((8.0, 0.7)))]),
        &evidence(1, 0.0),
    )
    .unwrap_err();
    assert!(matches!(
        refused,
        RecommendationError::Scenario(ScenarioError::MismatchedOrderCorpus(_))
    ));
}

// ------------------------------------------------- publishing is a separate explicit act

fn recommendation() -> Recommendation {
    Recommendation::new(RecommendationSpec {
        recommendation_id: "rec-1".into(),
        proposal: "cheaper cartons".into(),
        supporting_order_ids: vec!["a".into()],
        expected_deltas: vec![ExpectedDelta::new("cost", 10.0, 8.0).unwrap()],
        confidence: 1.0,
        constraints: vec![CONSTRAINT.into()],
        rollback_plan: ROLLBACK.into(),
    })
    .unwrap()
}

#[test]
fn approve_calls_the_injected_publisher_exactly_once() {
    let mut calls = 0;
    let record = approve(&recommendation(), 1_000, || {
        calls += 1;
        Ok::<_, RecommendationError>(7)
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(record, ApprovalRecord::new("rec-1", 1_000, 7).unwrap());
    assert_eq!(
        (
            record.recommendation_id(),
            record.approved_at(),
            record.published_version()
        ),
        ("rec-1", 1_000, 7)
    );
}

#[test]
fn a_publisher_error_is_returned_unchanged() {
    let refused = approve(&recommendation(), 1_000, || {
        Err(RecommendationError::InvalidArgument(
            "registry offline".into(),
        ))
    })
    .unwrap_err();
    assert_eq!(refused.to_string(), "registry offline");
}

#[test]
fn a_publisher_reporting_no_version_is_refused() {
    let refused =
        approve(&recommendation(), 1_000, || Ok::<_, RecommendationError>(0)).unwrap_err();
    assert_eq!(refused.to_string(), "published_version must be positive");
}

#[test]
fn a_catalog_approval_publishes_through_the_real_registry() {
    let mut registry = CatalogRegistry::new("cartons".into());
    let record = approve_catalog(
        &recommendation(),
        &mut registry,
        Snapshot::default(),
        1_000,
        2_000,
    )
    .unwrap();
    assert_eq!(record.published_version(), 1);
    assert_eq!(record.recommendation_id(), "rec-1");
    let published = &registry.versions()[0];
    assert_eq!(
        (published.published_at, published.effective_at),
        (1_000, 2_000)
    );
    assert_eq!(published.note, "approved recommendation rec-1");
}

#[test]
fn a_second_catalog_approval_appends_a_new_version() {
    let mut registry = CatalogRegistry::new("cartons".into());
    let first = approve_catalog(
        &recommendation(),
        &mut registry,
        Snapshot::default(),
        1_000,
        2_000,
    )
    .unwrap();
    let second = approve_catalog(
        &recommendation(),
        &mut registry,
        Snapshot::default(),
        3_000,
        4_000,
    )
    .unwrap();
    assert_eq!(
        (first.published_version(), second.published_version()),
        (1, 2)
    );
}

#[test]
fn a_policy_approval_publishes_a_versioned_rule() {
    let mut registry = PolicyRegistry::new();
    let change = PolicyChange {
        rule_id: "no-hazmat-air".into(),
        scope: PolicyScope::Hazmat,
        action: PolicyAction::Reject,
        predicates: vec![Predicate {
            scope: PolicyScope::Hazmat,
            field: "class".into(),
            operator: PolicyOperator::Equals,
            value: json!("1.4"),
        }],
        priority: 10,
        effective_at: 2_000,
    };
    let record = approve_policy(&recommendation(), &mut registry, change, 1_000).unwrap();
    assert_eq!(record.published_version(), 1);
    assert_eq!(record.recommendation_id(), "rec-1");
    let rule = registry.version("no-hazmat-air", 1).unwrap();
    assert_eq!(rule.reason, "approved recommendation rec-1");
    assert_eq!(rule.effective_at, 2_000);
}

// A registry append cannot be taken back, so the time is checked before anything publishes.
#[test]
fn a_negative_approval_time_publishes_nothing() {
    let mut calls = 0;
    let refused = approve(&recommendation(), -1, || {
        calls += 1;
        Ok::<_, RecommendationError>(7)
    })
    .unwrap_err();
    assert_eq!(
        (refused.to_string(), calls),
        ("approved_at cannot be negative".to_owned(), 0)
    );

    let mut catalogs = CatalogRegistry::new("cartons".into());
    let refused = approve_catalog(
        &recommendation(),
        &mut catalogs,
        Snapshot::default(),
        -1,
        2_000,
    )
    .unwrap_err();
    assert_eq!(refused.to_string(), "approved_at cannot be negative");
    assert!(catalogs.versions().is_empty());

    let mut policies = PolicyRegistry::new();
    let change = PolicyChange {
        rule_id: "no-hazmat-air".into(),
        scope: PolicyScope::Hazmat,
        action: PolicyAction::Reject,
        predicates: Vec::new(),
        priority: 10,
        effective_at: 2_000,
    };
    let refused = approve_policy(&recommendation(), &mut policies, change, -1).unwrap_err();
    assert_eq!(refused.to_string(), "approved_at cannot be negative");
    assert!(policies.version("no-hazmat-air", 1).is_err());
}

// `a_proposal_is_handed_no_registry_of_its_own` is held by the signature itself:
// `propose_recommendation` takes two scenarios and an `Evidence`, and a call that passed a
// registry would not compile. `intelligence_api.rs` pins that signature.

// ------------------------------------------------------------------------- the delta itself

#[test]
fn delta_is_treatment_minus_baseline() {
    let cheaper = ExpectedDelta::new("cost", 10.0, 8.0).unwrap();
    let denser = ExpectedDelta::new("utilisation", 0.7, 0.9).unwrap();
    assert_eq!(cheaper.delta(), -2.0);
    assert!((denser.delta() - 0.2).abs() < 1e-12);
}

#[test]
fn a_recommendation_must_report_at_least_one_delta() {
    let refused = Recommendation::new(RecommendationSpec {
        recommendation_id: "rec-1".into(),
        proposal: "p".into(),
        supporting_order_ids: vec!["a".into()],
        expected_deltas: vec![],
        confidence: 1.0,
        constraints: vec![CONSTRAINT.into()],
        rollback_plan: ROLLBACK.into(),
    })
    .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "a recommendation must report at least one expected delta"
    );
}
