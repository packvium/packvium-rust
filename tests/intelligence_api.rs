//! The exported simulation and recommendations API (,
//! `packvium-python/tests/test_intelligence_api.py`).
//!
//! Packaging, not behaviour: the surface `docs/INTELLIGENCE-API.md` names is reachable from
//! outside the crate, and the structural guarantees it states hold at the signature. The
//! reference's workspace-shim identity tests have no counterpart: this crate has one
//! definition of each name and no shim in front of it.

use packvium_core::commerce::catalog::{CatalogRegistry, Snapshot};
use packvium_core::commerce::policy::PolicyRegistry;
use packvium_core::intelligence::holdout::{
    DecisionOutcome, DecisionOutcomeSpec, HoldoutError, HoldoutEvaluation, Verdict,
    evaluate_on_history,
};
use packvium_core::intelligence::outcomes::{OutcomeEvent, OutcomeEventType, OutcomeLedger};
use packvium_core::intelligence::pareto;
use packvium_core::intelligence::recommendations::{
    ApprovalRecord, Evidence, ExpectedDelta, PolicyChange, Recommendation, RecommendationError,
    approve, approve_catalog, approve_policy, propose_recommendation,
};
use packvium_core::intelligence::revision_outcomes::{record_revision, revision_outcome_events};
use packvium_core::intelligence::simulation::{
    self, OrderRunResult, OrderRunSpec, ScenarioError, ScenarioResult, ScenarioVersionPin,
    VersionPinSpec, compare_scenarios, run_scenario,
};

#[test]
fn simulation_exports_the_scenario_surface() {
    let _: fn(VersionPinSpec) -> Result<ScenarioVersionPin, ScenarioError> =
        ScenarioVersionPin::new;
    let _: fn(OrderRunSpec) -> Result<OrderRunResult, ScenarioError> = OrderRunResult::new;
    let _: fn(&'static str, ScenarioVersionPin, Vec<String>, Vec<OrderRunResult>) -> _ =
        ScenarioResult::new;
    let _ = run_scenario::<
        &str,
        ScenarioError,
        fn(&str, &ScenarioVersionPin) -> Result<OrderRunResult, ScenarioError>,
    >;
    let _: fn(
        &ScenarioResult,
        &ScenarioResult,
        &pareto::HigherIsBetter,
    ) -> Result<Vec<pareto::ProfileReport>, ScenarioError> = compare_scenarios;
}

#[test]
fn recommendations_exports_the_proposal_surface() {
    let _: fn(&'static str, f64, f64) -> _ = ExpectedDelta::new;
    let _ = Recommendation::new;
    let _: fn(&'static str, i64, i64) -> _ = ApprovalRecord::new;
    let _ = approve::<RecommendationError, fn() -> Result<i64, RecommendationError>>;
    let _: fn(&Recommendation, &mut CatalogRegistry, Snapshot, i64, i64) -> _ = approve_catalog;
    let _: fn(&Recommendation, &mut PolicyRegistry, PolicyChange, i64) -> _ = approve_policy;
}

#[test]
fn the_comparison_type_a_caller_receives_is_importable() {
    // `compare_scenarios` returns `ProfileReport`, so the type is part of a public signature
    // and is named from the simulation module as well as from its own.
    let report: simulation::ProfileReport =
        pareto::ProfileReport::new("order-1", vec!["baseline".into()], vec![], None).unwrap();
    assert_eq!(report.profile(), "order-1");
}

#[test]
fn the_ledger_and_the_replay_are_both_importable() {
    let _ = evaluate_on_history::<
        HoldoutError,
        fn(&str, &ScenarioVersionPin) -> Result<_, HoldoutError>,
        fn(&serde_json::Value, &serde_json::Value) -> Result<_, HoldoutError>,
    >;
    let _ = HoldoutEvaluation::improved;
    let _ = OutcomeLedger::record;
    let _ = OutcomeEvent::new;
    let _ = OutcomeEventType::ALL;
    let _ = revision_outcome_events;
    let _ = record_revision;
}

#[test]
fn the_validator_gate_survives_the_move() {
    let refused = DecisionOutcome::new(DecisionOutcomeSpec {
        decision_id: "d1".into(),
        verdict: Verdict::Improved,
        baseline_valid: true,
        treatment_valid: false,
        baseline_codes: vec![],
        treatment_codes: vec!["unsupported_overhang".into()],
        baseline_realised_risk: vec![],
    })
    .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("never be recorded as an improvement")
    );
}

#[test]
fn a_proposal_is_handed_no_registry() {
    // The whole signature: two scenarios and the evidence floors. No parameter can carry a
    // registry, so the proposal path cannot reach a mutation even by mistake.
    let _: Propose = propose_recommendation;
}

/// `propose_recommendation`'s whole signature.
type Proposal = Result<Option<Recommendation>, RecommendationError>;
type Propose = fn(&str, &str, &ScenarioResult, &ScenarioResult, &Evidence) -> Proposal;

#[test]
fn a_recommendation_cannot_exist_without_a_rollback_plan() {
    // The evidence's rollback plan has no meaningful default: left empty, the proposal is
    // refused rather than built.
    let pin = ScenarioVersionPin::new(VersionPinSpec {
        catalog_version: Some(1),
        ..VersionPinSpec::default()
    })
    .unwrap();
    let run = OrderRunResult::new(OrderRunSpec {
        order_id: "a".into(),
        succeeded: true,
        metrics: [("cost".to_owned(), 1.0)].into(),
        ..OrderRunSpec::default()
    })
    .unwrap();
    let scenario = ScenarioResult::new("s", pin, vec!["a".into()], vec![run]).unwrap();
    let evidence = Evidence {
        constraints: vec!["c".into()],
        minimum_cohort_size: 1,
        ..Evidence::default()
    };
    let refused =
        propose_recommendation("rec-1", "p", &scenario, &scenario, &evidence).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "a recommendation must state its rollback plan"
    );
}
