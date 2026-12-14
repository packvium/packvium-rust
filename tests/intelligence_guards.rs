//! Every refusal the intelligence surface makes, fired at least once
//! (`packvium-python/tests/test_intelligence_guards.py`).
//!
//! A guard is the one kind of code whose absence looks exactly like its presence: delete the
//! check and every test that supplies valid input still passes. So each test here builds one
//! value that is wrong in exactly one way and asserts the refusal and its message.

use packvium_core::intelligence::holdout::{
    DecisionOutcome, DecisionOutcomeSpec, HoldoutEvaluation, OrderEvaluationArtifact, Replay,
    ValidationVerdict, Verdict, evaluate_on_history,
};
use packvium_core::intelligence::outcomes::{
    OutcomeError, OutcomeEvent, OutcomeEventSpec, OutcomeEventType, OutcomeLedger, Payload,
    allowed_fields,
};
use packvium_core::intelligence::pareto::{CandidateResult, Metrics, ProfileReport};
use packvium_core::intelligence::recommendations::{
    ApprovalRecord, Evidence, ExpectedDelta, Recommendation, RecommendationError,
    RecommendationSpec, propose_recommendation,
};
use packvium_core::intelligence::simulation::{
    OrderRunResult, OrderRunSpec, ScenarioError, ScenarioResult, ScenarioVersionPin, VersionPinSpec,
};
use serde_json::json;

fn pin() -> ScenarioVersionPin {
    pin_of(VersionPinSpec {
        catalog_version: Some(1),
        ..VersionPinSpec::default()
    })
    .unwrap()
}

fn pin_of(spec: VersionPinSpec) -> Result<ScenarioVersionPin, ScenarioError> {
    ScenarioVersionPin::new(spec)
}

fn cost(value: f64) -> Metrics {
    [("cost".to_owned(), value)].into()
}

fn run(order_id: &str) -> OrderRunResult {
    OrderRunResult::new(OrderRunSpec {
        order_id: order_id.into(),
        succeeded: true,
        metrics: cost(10.0),
        ..OrderRunSpec::default()
    })
    .unwrap()
}

fn scenario(scenario_id: &str, runs: Vec<OrderRunResult>) -> ScenarioResult {
    let order_ids = runs.iter().map(|run| run.order_id().to_owned()).collect();
    ScenarioResult::new(scenario_id, pin(), order_ids, runs).unwrap()
}

fn message<T: std::fmt::Debug, E: std::fmt::Display>(result: Result<T, E>) -> String {
    result.expect_err("refused").to_string()
}

// ------------------------------------------------------- a version pin cannot be ambiguous

#[test]
fn a_version_number_below_one_is_refused() {
    let refused = pin_of(VersionPinSpec {
        catalog_version: Some(0),
        ..VersionPinSpec::default()
    });
    assert_eq!(message(refused), "version numbers must be positive");
}

#[test]
fn a_tariff_version_below_one_is_refused() {
    let refused = pin_of(VersionPinSpec {
        tariff_version: Some(-1),
        ..VersionPinSpec::default()
    });
    assert_eq!(message(refused), "version numbers must be positive");
}

#[test]
fn a_policy_pin_without_a_rule_id_is_refused() {
    let refused = pin_of(VersionPinSpec {
        policy_versions: vec![(String::new(), 2)],
        ..VersionPinSpec::default()
    });
    assert_eq!(
        message(refused),
        "policy version pins require a rule id and positive version"
    );
}

#[test]
fn a_policy_pin_with_a_non_positive_version_is_refused() {
    let refused = pin_of(VersionPinSpec {
        policy_versions: vec![("carrier-rules".into(), 0)],
        ..VersionPinSpec::default()
    });
    assert_eq!(
        message(refused),
        "policy version pins require a rule id and positive version"
    );
}

#[test]
fn the_same_policy_rule_cannot_be_pinned_twice() {
    let refused = pin_of(VersionPinSpec {
        policy_versions: vec![("carrier-rules".into(), 1), ("carrier-rules".into(), 2)],
        ..VersionPinSpec::default()
    });
    assert_eq!(
        message(refused),
        "a version pin cannot name the same policy rule twice"
    );
}

#[test]
fn an_empty_solver_version_is_refused_but_an_absent_one_is_not() {
    let refused = pin_of(VersionPinSpec {
        catalog_version: Some(1),
        solver_version: Some(String::new()),
        ..VersionPinSpec::default()
    });
    assert_eq!(
        message(refused),
        "solver_version must be non-empty when supplied"
    );
    assert_eq!(pin().solver_version(), None);
}

#[test]
fn a_pin_that_pins_nothing_is_refused() {
    assert_eq!(
        message(pin_of(VersionPinSpec::default())),
        "a version pin must set at least one of its fields"
    );
}

#[test]
fn policy_pins_are_kept_in_rule_order_whatever_order_they_were_written_in() {
    // Two pins naming the same versions are the same pin.
    let spec = |pins: &[(&str, i64)]| VersionPinSpec {
        policy_versions: pins.iter().map(|(id, v)| ((*id).to_owned(), *v)).collect(),
        tariff_version: Some(3),
        policy_version: Some(4),
        solver_version: Some("1.13.0".into()),
        ..VersionPinSpec::default()
    };
    let forward = pin_of(spec(&[("a", 1), ("b", 2)])).unwrap();
    let reverse = pin_of(spec(&[("b", 2), ("a", 1)])).unwrap();
    assert_eq!(forward, reverse);
    assert_eq!(
        forward.policy_versions(),
        [("a".to_owned(), 1), ("b".to_owned(), 2)]
    );
    assert_eq!(
        (
            forward.catalog_version(),
            forward.tariff_version(),
            forward.policy_version(),
            forward.solver_version()
        ),
        (None, Some(3), Some(4), Some("1.13.0"))
    );
}

// -------------------------------------------------------- a run cannot carry an unnamed number

#[test]
fn a_run_without_an_order_id_is_refused() {
    let refused = OrderRunResult::new(OrderRunSpec {
        succeeded: true,
        metrics: cost(1.0),
        ..OrderRunSpec::default()
    });
    assert_eq!(message(refused), "order_id is required");
}

#[test]
fn a_metric_with_an_empty_name_is_refused() {
    let refused = OrderRunResult::new(OrderRunSpec {
        order_id: "order-1".into(),
        succeeded: true,
        metrics: [(String::new(), 1.0)].into(),
        ..OrderRunSpec::default()
    });
    assert_eq!(message(refused), "metric names must be non-empty");
}

// ----------------------------------------------- a scenario must describe the corpus it ran

#[test]
fn a_scenario_without_an_id_is_refused() {
    let refused = ScenarioResult::new("", pin(), vec!["order-1".into()], vec![run("order-1")]);
    assert_eq!(message(refused), "scenario_id is required");
}

#[test]
fn a_scenario_over_no_orders_is_refused() {
    assert_eq!(
        message(ScenarioResult::new("s", pin(), vec![], vec![])),
        "order_ids cannot be empty"
    );
}

#[test]
fn runs_that_do_not_line_up_with_the_orders_are_refused() {
    let refused = ScenarioResult::new(
        "s",
        pin(),
        vec!["order-1".into(), "order-2".into()],
        vec![run("order-1")],
    );
    assert_eq!(
        message(refused),
        "runs must correspond 1:1 to order_ids, in the same order"
    );
}

#[test]
fn runs_in_a_different_order_than_the_ids_are_refused() {
    let refused = ScenarioResult::new(
        "s",
        pin(),
        vec!["order-1".into(), "order-2".into()],
        vec![run("order-2"), run("order-1")],
    );
    assert_eq!(
        message(refused),
        "runs must correspond 1:1 to order_ids, in the same order"
    );
}

// --------------------------------------------------------- a Pareto candidate cannot be anonymous

#[test]
fn a_candidate_without_a_profile_is_refused() {
    assert_eq!(
        message(CandidateResult::new("", "python", cost(1.0))),
        "profile is required"
    );
}

#[test]
fn a_candidate_without_an_engine_is_refused() {
    assert_eq!(
        message(CandidateResult::new("fast", "", cost(1.0))),
        "engine is required"
    );
}

#[test]
fn a_candidate_with_no_metrics_is_refused() {
    assert_eq!(
        message(CandidateResult::new("fast", "python", Metrics::new())),
        "metrics cannot be empty"
    );
}

// --------------------------------------------------- a profile report cannot contradict itself

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn a_report_without_a_profile_is_refused() {
    assert_eq!(
        message(ProfileReport::new("", names(&["python"]), vec![], None)),
        "profile is required"
    );
}

#[test]
fn a_winner_that_is_not_on_the_frontier_is_refused() {
    let refused = ProfileReport::new(
        "fast",
        names(&["python"]),
        names(&["php"]),
        Some("php".into()),
    );
    assert_eq!(
        message(refused),
        "winner, when set, must be one of the Pareto-optimal engines"
    );
}

#[test]
fn a_winner_alongside_a_genuine_trade_off_is_refused() {
    let refused = ProfileReport::new(
        "fast",
        names(&["php", "python"]),
        vec![],
        Some("python".into()),
    );
    assert_eq!(
        message(refused),
        "winner can only be set when exactly one candidate is Pareto-optimal"
    );
}

// ------------------------------------------------- a recommendation cannot be unaccountable

fn valid() -> RecommendationSpec {
    RecommendationSpec {
        recommendation_id: "rec-1".into(),
        proposal: "cheaper cartons".into(),
        supporting_order_ids: vec!["order-1".into()],
        expected_deltas: vec![ExpectedDelta::new("cost", 10.0, 8.0).unwrap()],
        confidence: 0.8,
        constraints: vec!["no placement the validator rejects".into()],
        rollback_plan: "republish v1".into(),
    }
}

fn refused_recommendation(spec: RecommendationSpec) -> String {
    message(Recommendation::new(spec))
}

#[test]
fn the_valid_shape_is_actually_valid() {
    assert_eq!(
        Recommendation::new(valid()).unwrap().recommendation_id(),
        "rec-1"
    );
}

#[test]
fn a_delta_on_an_unnamed_metric_is_refused() {
    assert_eq!(
        message(ExpectedDelta::new("", 1.0, 2.0)),
        "metric is required"
    );
}

#[test]
fn a_recommendation_without_an_id_is_refused() {
    let spec = RecommendationSpec {
        recommendation_id: String::new(),
        ..valid()
    };
    assert_eq!(
        refused_recommendation(spec),
        "recommendation_id is required"
    );
}

#[test]
fn a_recommendation_without_a_proposal_is_refused() {
    let spec = RecommendationSpec {
        proposal: String::new(),
        ..valid()
    };
    assert_eq!(refused_recommendation(spec), "proposal is required");
}

#[test]
fn a_recommendation_citing_no_orders_is_refused() {
    let spec = RecommendationSpec {
        supporting_order_ids: vec![],
        ..valid()
    };
    assert_eq!(
        refused_recommendation(spec),
        "a recommendation must cite at least one supporting order"
    );
}

#[test]
fn a_confidence_outside_zero_to_one_is_refused() {
    for confidence in [-0.1, 1.1, 4.0, f64::NAN] {
        let spec = RecommendationSpec {
            confidence,
            ..valid()
        };
        assert_eq!(
            refused_recommendation(spec),
            "confidence must be between 0 and 1"
        );
    }
}

#[test]
fn a_recommendation_stating_no_constraint_is_refused() {
    let spec = RecommendationSpec {
        constraints: vec![],
        ..valid()
    };
    assert_eq!(
        refused_recommendation(spec),
        "a recommendation must state at least one non-empty constraint"
    );
}

#[test]
fn a_recommendation_whose_only_constraint_is_blank_is_refused() {
    let spec = RecommendationSpec {
        constraints: vec![String::new()],
        ..valid()
    };
    assert_eq!(
        refused_recommendation(spec),
        "a recommendation must state at least one non-empty constraint"
    );
}

#[test]
fn a_recommendation_without_a_rollback_plan_is_refused() {
    let spec = RecommendationSpec {
        rollback_plan: String::new(),
        ..valid()
    };
    assert_eq!(
        refused_recommendation(spec),
        "a recommendation must state its rollback plan"
    );
}

// ------------------------------------------ an approval record cannot be backdated or unversioned

#[test]
fn an_approval_without_a_recommendation_is_refused() {
    assert_eq!(
        message(ApprovalRecord::new("", 1, 1)),
        "recommendation_id is required"
    );
}

#[test]
fn an_approval_before_the_epoch_is_refused() {
    assert_eq!(
        message(ApprovalRecord::new("rec-1", -1, 1)),
        "approved_at cannot be negative"
    );
}

#[test]
fn an_approval_naming_version_zero_is_refused() {
    assert_eq!(
        message(ApprovalRecord::new("rec-1", 1, 0)),
        "published_version must be positive"
    );
}

// --------------------------------------------- proposing from evidence that cannot support it

fn evidence(minimum_cohort_size: usize, minimum_confidence: f64) -> Evidence {
    Evidence {
        constraints: vec![],
        rollback_plan: "back".into(),
        minimum_cohort_size,
        minimum_confidence,
    }
}

#[test]
fn two_different_corpora_are_refused_rather_than_intersected() {
    let refused = propose_recommendation(
        "rec-1",
        "p",
        &scenario("b", vec![run("order-1")]),
        &scenario("t", vec![run("order-2")]),
        &evidence(1, 0.0),
    );
    assert!(matches!(
        refused,
        Err(RecommendationError::Scenario(
            ScenarioError::MismatchedOrderCorpus(_)
        ))
    ));
}

#[test]
fn a_non_positive_cohort_floor_is_refused() {
    let refused = propose_recommendation(
        "rec-1",
        "p",
        &scenario("b", vec![run("order-1")]),
        &scenario("t", vec![run("order-1")]),
        &evidence(0, 0.0),
    );
    assert_eq!(message(refused), "minimum_cohort_size must be positive");
}

#[test]
fn a_confidence_floor_outside_zero_to_one_is_refused() {
    for confidence in [-0.5, 1.5] {
        let refused = propose_recommendation(
            "rec-1",
            "p",
            &scenario("b", vec![run("order-1")]),
            &scenario("t", vec![run("order-1")]),
            &evidence(1, confidence),
        );
        assert_eq!(
            message(refused),
            "minimum_confidence must be between 0 and 1"
        );
    }
}

#[test]
fn arms_that_share_no_metric_produce_no_recommendation() {
    let only = |order_id: &str, name: &str, value: f64| {
        OrderRunResult::new(OrderRunSpec {
            order_id: order_id.into(),
            succeeded: true,
            metrics: [(name.to_owned(), value)].into(),
            ..OrderRunSpec::default()
        })
        .unwrap()
    };
    let proposal = propose_recommendation(
        "rec-1",
        "p",
        &scenario("b", vec![only("order-1", "cost", 10.0)]),
        &scenario("t", vec![only("order-1", "utilisation", 0.8)]),
        &evidence(1, 0.0),
    )
    .unwrap();
    assert!(proposal.is_none());
}

#[test]
fn a_proposal_whose_evidence_states_no_constraint_is_refused() {
    // Enough paired evidence, so the proposal is built -- and refused for what it omits.
    let refused = propose_recommendation(
        "rec-1",
        "p",
        &scenario("b", vec![run("order-1")]),
        &scenario("t", vec![run("order-1")]),
        &evidence(1, 0.0),
    );
    assert_eq!(
        message(refused),
        "a recommendation must state at least one non-empty constraint"
    );
}

// --------------------------------------------------------- a ledger event cannot be malformed

fn weight_event(event_id: &str, recorded_at: i64) -> OutcomeEventSpec {
    OutcomeEventSpec {
        event_id: event_id.into(),
        decision_id: "d1".into(),
        event_type: OutcomeEventType::MeasuredWeight,
        payload: Payload::from([("weight_g".to_owned(), json!(100))]),
        recorded_at,
        supersedes: None,
    }
}

#[test]
fn an_event_without_an_id_is_refused() {
    assert_eq!(
        message(OutcomeEvent::new(weight_event("", 1))),
        "event_id is required"
    );
}

#[test]
fn an_event_recorded_before_the_epoch_is_refused() {
    assert_eq!(
        message(OutcomeEvent::new(weight_event("e1", -1))),
        "recorded_at cannot be negative"
    );
}

#[test]
fn a_view_at_a_negative_instant_is_refused() {
    assert_eq!(
        message(OutcomeLedger::new().view_as_of("d1", -1)),
        "as-of time cannot be negative"
    );
}

#[test]
fn a_field_the_event_type_does_not_define_is_refused() {
    let cases = [
        (
            OutcomeEventType::Damage,
            vec![("carton_id", json!("box-a"))],
            "event type 'damage' does not support field(s) ['carton_id']; \
             allowed: ['reason_code', 'severity']",
        ),
        (
            OutcomeEventType::MeasuredWeight,
            vec![("weight_g", json!(1)), ("severity", json!("high"))],
            "event type 'measured_weight' does not support field(s) ['severity']; \
             allowed: ['weight_g']",
        ),
        (
            OutcomeEventType::Return,
            vec![("operator_id", json!("op-7"))],
            "event type 'return' does not support field(s) ['operator_id']; \
             allowed: ['reason_code']",
        ),
    ];
    for (event_type, payload, expected) in cases {
        let refused = OutcomeEvent::new(OutcomeEventSpec {
            event_type,
            payload: payload
                .into_iter()
                .map(|(field, value)| (field.to_owned(), value))
                .collect(),
            ..weight_event("e1", 1)
        })
        .unwrap_err();
        assert!(matches!(refused, OutcomeError::UnsupportedField(_)));
        assert_eq!(refused.to_string(), expected);
    }
}

// ------------------------------------------------------ every event type declares its fields

#[test]
fn no_event_type_is_missing_from_the_allowed_set() {
    // The match in `allowed_fields` is exhaustive, so an undeclared type cannot compile;
    // what can still go wrong is a type declaring nothing.
    for event_type in OutcomeEventType::ALL {
        assert!(!allowed_fields(event_type).is_empty(), "{event_type:?}");
    }
}

#[test]
fn the_allowed_set_declares_nothing_that_is_not_an_event_type() {
    let spelled: Vec<&str> = OutcomeEventType::ALL
        .into_iter()
        .map(OutcomeEventType::as_str)
        .collect();
    assert_eq!(
        spelled,
        [
            "alternative_chosen",
            "actual_carton",
            "measured_dimensions",
            "measured_weight",
            "repack",
            "damage",
            "return",
            "operator_override",
            "item_missing",
            "placement_verified"
        ]
    );
    for event_type in OutcomeEventType::ALL {
        assert_eq!(
            OutcomeEventType::parse(event_type.as_str()).unwrap(),
            event_type
        );
        let fields = allowed_fields(event_type);
        assert!(
            fields.windows(2).all(|pair| pair[0] < pair[1]),
            "{fields:?}"
        );
    }
}

#[test]
fn an_undeclared_event_type_is_refused_rather_than_waved_through() {
    let refused = OutcomeEventType::parse("delivered").unwrap_err();
    assert!(matches!(refused, OutcomeError::UnsupportedField(_)));
    assert_eq!(refused.to_string(), "unsupported event type 'delivered'");
}

// --------------------------------------------- a validation verdict cannot contradict itself

#[test]
fn a_valid_verdict_carrying_rejection_codes_is_refused() {
    assert_eq!(
        message(ValidationVerdict::new(
            true,
            vec!["unsupported_item".into()]
        )),
        "a valid verdict cannot carry rejection codes"
    );
}

#[test]
fn a_rejection_naming_no_rule_is_refused() {
    assert_eq!(
        message(ValidationVerdict::new(false, vec![])),
        "a rejection must say which rules it failed"
    );
}

// ----------------------------------------------- a decision outcome cannot misreport its arm

fn decided(decision_id: &str, verdict: Verdict, treatment_valid: bool) -> DecisionOutcomeSpec {
    DecisionOutcomeSpec {
        decision_id: decision_id.into(),
        verdict,
        baseline_valid: true,
        treatment_valid,
        baseline_codes: vec![],
        treatment_codes: if treatment_valid {
            vec![]
        } else {
            vec!["unstable".into()]
        },
        baseline_realised_risk: vec![],
    }
}

#[test]
fn a_decision_without_an_id_is_refused() {
    assert_eq!(
        message(DecisionOutcome::new(decided("", Verdict::Improved, true))),
        "decision_id is required"
    );
}

#[test]
fn a_verdict_outside_the_four_is_refused() {
    assert_eq!(
        message(Verdict::parse("better")),
        "unknown verdict 'better'"
    );
}

#[test]
fn an_improvement_whose_treatment_was_rejected_is_refused() {
    assert_eq!(
        message(DecisionOutcome::new(decided(
            "d1",
            Verdict::Improved,
            false
        ))),
        "a packing the validator rejected can never be recorded as an improvement"
    );
}

#[test]
fn each_of_the_four_verdicts_is_accepted() {
    for verdict in [
        Verdict::Improved,
        Verdict::Regressed,
        Verdict::TradedOff,
        Verdict::Unpackable,
    ] {
        let outcome = DecisionOutcome::new(decided("d1", verdict, true)).unwrap();
        assert_eq!(outcome.verdict(), verdict);
    }
}

// ----------------------------------------------- the holdout tally counts every verdict

#[test]
fn all_four_counters_report_their_own_verdict() {
    let decisions = [
        ("a", Verdict::Improved),
        ("b", Verdict::Regressed),
        ("c", Verdict::TradedOff),
        ("d", Verdict::Unpackable),
    ]
    .into_iter()
    .map(|(id, verdict)| DecisionOutcome::new(decided(id, verdict, true)).unwrap())
    .collect();
    let evaluation = HoldoutEvaluation {
        recommendation_id: "rec-1".into(),
        split_at: 10,
        baseline_pin: pin(),
        treatment_pin: pin(),
        training_decision_ids: vec![],
        holdout_decision_ids: names(&["a", "b", "c", "d"]),
        decisions,
    };
    assert_eq!(
        (
            evaluation.improved(),
            evaluation.regressed(),
            evaluation.traded_off(),
            evaluation.unpackable()
        ),
        (1, 1, 1, 1)
    );
}

// ----------------------------------------------- replay refuses an unanswerable request

fn evaluate(decision_ids: &[&str], split_at: i64) -> String {
    let recommendation = Recommendation::new(RecommendationSpec {
        recommendation_id: "rec-1".into(),
        proposal: "p".into(),
        rollback_plan: "back".into(),
        confidence: 1.0,
        ..valid()
    })
    .unwrap();
    let replay = Replay {
        decision_ids: names(decision_ids),
        baseline_pin: pin(),
        treatment_pin: pin(),
        higher_is_better: [("cost".to_owned(), false)].into(),
    };
    message(evaluate_on_history(
        &recommendation,
        &OutcomeLedger::new(),
        &replay,
        |_, _| -> Result<OrderEvaluationArtifact, _> { unreachable!("never evaluated") },
        |_, _| ValidationVerdict::new(true, vec![]),
        split_at,
    ))
}

#[test]
fn a_negative_split_is_refused() {
    assert_eq!(evaluate(&["d1"], -1), "split_at cannot be negative");
}

#[test]
fn an_empty_decision_list_is_refused() {
    assert_eq!(evaluate(&[], 10), "at least one decision id is required");
}

#[test]
fn a_decision_with_no_recorded_events_is_refused() {
    assert_eq!(
        evaluate(&["never-shipped"], 10),
        "decision 'never-shipped' has no recorded events, so it cannot be split by time"
    );
}
