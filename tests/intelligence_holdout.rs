//! Replaying a recommendation against history it has not seen
//! (`packvium-python/tests/test_holdout.py`).
//!
//! A packing the injected validator rejects is that arm's failure **at any cost**. And a
//! recommendation may not be scored on the evidence that produced it.

use std::collections::{BTreeMap, BTreeSet};

use packvium_core::intelligence::holdout::{
    HoldoutError, HoldoutEvaluation, OrderEvaluationArtifact, Replay, ValidationVerdict, Verdict,
    evaluate_on_history,
};
use packvium_core::intelligence::outcomes::{
    OutcomeEvent, OutcomeEventSpec, OutcomeEventType, OutcomeLedger, Payload,
};
use packvium_core::intelligence::recommendations::{
    ExpectedDelta, Recommendation, RecommendationSpec,
};
use packvium_core::intelligence::simulation::{
    OrderRunResult, OrderRunSpec, ScenarioError, ScenarioVersionPin, VersionPinSpec,
};
use serde_json::{Value, json};

fn pin(catalog_version: i64) -> ScenarioVersionPin {
    ScenarioVersionPin::new(VersionPinSpec {
        catalog_version: Some(catalog_version),
        ..VersionPinSpec::default()
    })
    .unwrap()
}

fn recommendation(supporting: &[&str]) -> Recommendation {
    Recommendation::new(RecommendationSpec {
        recommendation_id: "rec-1".into(),
        proposal: "cheaper cartons".into(),
        supporting_order_ids: supporting.iter().map(|id| (*id).to_owned()).collect(),
        expected_deltas: vec![ExpectedDelta::new("cost", 10.0, 8.0).unwrap()],
        confidence: 1.0,
        constraints: vec!["no rejected placement".into()],
        rollback_plan: "republish version 1".into(),
    })
    .unwrap()
}

/// `(decision_id, recorded_at)` shipments, or damage when the third field is set.
fn ledger_with(events: &[(&str, i64, bool)]) -> OutcomeLedger {
    let mut ledger = OutcomeLedger::new();
    for (index, (decision_id, at, damage)) in events.iter().enumerate() {
        let (event_type, payload) = if *damage {
            (
                OutcomeEventType::Damage,
                Payload::from([
                    ("reason_code".to_owned(), json!("crushed_corner")),
                    ("severity".to_owned(), json!("minor")),
                ]),
            )
        } else {
            (
                OutcomeEventType::ActualCarton,
                Payload::from([
                    ("carton_id".to_owned(), json!("box-a")),
                    ("catalog_version".to_owned(), json!(1)),
                ]),
            )
        };
        let event = OutcomeEvent::new(OutcomeEventSpec {
            event_id: format!("e{}", index + 1),
            decision_id: (*decision_id).into(),
            event_type,
            payload,
            recorded_at: *at,
            supersedes: None,
        })
        .unwrap();
        ledger.record(event).unwrap();
    }
    ledger
}

fn shipments(decisions: &[(&str, i64)]) -> OutcomeLedger {
    let events: Vec<(&str, i64, bool)> =
        decisions.iter().map(|(id, at)| (*id, *at, false)).collect();
    ledger_with(&events)
}

/// `{decision_id: {arm: (cost, utilisation)}}`.
type Table = BTreeMap<&'static str, [(f64, f64); 2]>;

fn arm_name(version_pin: &ScenarioVersionPin) -> &'static str {
    if *version_pin == pin(1) {
        "baseline"
    } else {
        "treatment"
    }
}

struct Run<'a> {
    table: Table,
    ledger: &'a OutcomeLedger,
    invalid: &'a [(&'a str, &'a str)],
    decision_ids: &'a [&'a str],
    split_at: i64,
    supporting: &'a [&'a str],
}

impl<'a> Run<'a> {
    fn new(table: Table, ledger: &'a OutcomeLedger, decision_ids: &'a [&'a str]) -> Self {
        Self {
            table,
            ledger,
            invalid: &[],
            decision_ids,
            split_at: 500,
            supporting: &["trained-1"],
        }
    }

    fn evaluate(&self) -> Result<HoldoutEvaluation, HoldoutError> {
        let replay = Replay {
            decision_ids: self
                .decision_ids
                .iter()
                .map(|id| (*id).to_owned())
                .collect(),
            baseline_pin: pin(1),
            treatment_pin: pin(2),
            higher_is_better: [("cost".to_owned(), false), ("utilisation".to_owned(), true)].into(),
        };
        let evaluator = |decision_id: &str, version_pin: &ScenarioVersionPin| {
            let arm = arm_name(version_pin);
            let (cost, utilisation) = self.table[decision_id][usize::from(arm == "treatment")];
            let run = OrderRunResult::new(OrderRunSpec {
                order_id: decision_id.into(),
                succeeded: true,
                metrics: [
                    ("cost".to_owned(), cost),
                    ("utilisation".to_owned(), utilisation),
                ]
                .into(),
                ..OrderRunSpec::default()
            })
            .map_err(HoldoutError::from)?;
            OrderEvaluationArtifact::new(
                run,
                json!({"decision_id": decision_id}),
                json!({"arm": arm}),
            )
        };
        let validator = |request: &Value, result: &Value| {
            let pair = (request["decision_id"].as_str(), result["arm"].as_str());
            if self
                .invalid
                .iter()
                .any(|(d, a)| pair == (Some(*d), Some(*a)))
            {
                return ValidationVerdict::new(false, vec!["unsupported_item".into()]);
            }
            ValidationVerdict::new(true, vec![])
        };
        evaluate_on_history(
            &recommendation(self.supporting),
            self.ledger,
            &replay,
            evaluator,
            validator,
            self.split_at,
        )
    }
}

fn both(baseline: (f64, f64), treatment: (f64, f64)) -> [(f64, f64); 2] {
    [baseline, treatment]
}

fn two_decisions() -> Table {
    Table::from([
        ("trained-1", both((10.0, 0.7), (8.0, 0.8))),
        ("held-1", both((10.0, 0.7), (8.0, 0.8))),
    ])
}

// -------------------------------------------------------- the split is by recorded time

#[test]
fn decisions_recorded_before_the_split_are_training() {
    let ledger = shipments(&[("trained-1", 100), ("held-1", 900)]);
    let result = Run::new(two_decisions(), &ledger, &["trained-1", "held-1"])
        .evaluate()
        .unwrap();
    assert_eq!(result.training_decision_ids, ["trained-1"]);
    assert_eq!(result.holdout_decision_ids, ["held-1"]);
}

#[test]
fn only_held_out_decisions_are_scored() {
    let ledger = shipments(&[("trained-1", 100), ("held-1", 900)]);
    let result = Run::new(two_decisions(), &ledger, &["trained-1", "held-1"])
        .evaluate()
        .unwrap();
    let scored: Vec<&str> = result.decisions.iter().map(|d| d.decision_id()).collect();
    assert_eq!(scored, ["held-1"]);
}

#[test]
fn the_split_uses_the_earliest_event_for_a_decision() {
    let ledger = ledger_with(&[("held-1", 100, false), ("held-1", 900, true)]);
    let table = Table::from([("held-1", both((10.0, 0.7), (8.0, 0.8)))]);
    let result = Run {
        supporting: &["other"],
        ..Run::new(table, &ledger, &["held-1"])
    }
    .evaluate()
    .unwrap();
    assert_eq!(result.training_decision_ids, ["held-1"]);
    assert!(result.decisions.is_empty());
}

#[test]
fn a_decision_with_no_recorded_events_is_refused() {
    let ledger = OutcomeLedger::new();
    let refused = Run::new(Table::new(), &ledger, &["never-shipped"])
        .evaluate()
        .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "decision 'never-shipped' has no recorded events, so it cannot be split by time"
    );
}

#[test]
fn a_negative_split_is_refused() {
    let ledger = shipments(&[("held-1", 900)]);
    let refused = Run {
        split_at: -1,
        ..Run::new(Table::new(), &ledger, &["held-1"])
    }
    .evaluate()
    .unwrap_err();
    assert_eq!(
        refused,
        HoldoutError::InvalidArgument("split_at cannot be negative".into())
    );
}

#[test]
fn an_empty_decision_list_is_refused() {
    let ledger = OutcomeLedger::new();
    let refused = Run::new(Table::new(), &ledger, &[]).evaluate().unwrap_err();
    assert_eq!(refused.to_string(), "at least one decision id is required");
}

// ------------------------------------------ a proposal cannot be scored on its own evidence

#[test]
fn a_cited_decision_in_the_holdout_is_refused_by_name() {
    let ledger = shipments(&[("trained-1", 900)]);
    let refused = Run::new(two_decisions(), &ledger, &["trained-1"])
        .evaluate()
        .unwrap_err();
    assert!(matches!(
        refused,
        HoldoutError::SupportingEvidenceInHoldout(_)
    ));
    assert_eq!(
        refused.to_string(),
        "recommendation 'rec-1' cites held-out decision(s) ['trained-1']; \
         it may not be scored on its own evidence"
    );
}

#[test]
fn the_same_decision_on_the_training_side_is_fine() {
    let ledger = shipments(&[("trained-1", 100)]);
    let result = Run::new(two_decisions(), &ledger, &["trained-1"])
        .evaluate()
        .unwrap();
    assert_eq!(result.training_decision_ids, ["trained-1"]);
}

// `test_the_refusal_is_a_holdout_error` is a subclass check; here the refusal is a variant of
// `HoldoutError`, which `a_cited_decision_in_the_holdout_is_refused_by_name` matches on.

// --------------------------------------------------------------- the verdict per decision

fn outcome(
    baseline: (f64, f64),
    treatment: (f64, f64),
    invalid: &[(&str, &str)],
) -> packvium_core::intelligence::holdout::DecisionOutcome {
    let ledger = shipments(&[("held-1", 900)]);
    let table = Table::from([("held-1", both(baseline, treatment))]);
    let mut result = Run {
        invalid,
        ..Run::new(table, &ledger, &["held-1"])
    }
    .evaluate()
    .unwrap();
    result.decisions.remove(0)
}

#[test]
fn better_on_every_axis_is_an_improvement() {
    assert_eq!(
        outcome((10.0, 0.7), (8.0, 0.9), &[]).verdict(),
        Verdict::Improved
    );
}

#[test]
fn worse_on_every_axis_is_a_regression() {
    assert_eq!(
        outcome((8.0, 0.9), (10.0, 0.7), &[]).verdict(),
        Verdict::Regressed
    );
}

#[test]
fn cheaper_but_sparser_is_a_trade_off_rather_than_a_win() {
    assert_eq!(
        outcome((10.0, 0.9), (8.0, 0.7), &[]).verdict(),
        Verdict::TradedOff
    );
}

#[test]
fn identical_metrics_are_a_trade_off_rather_than_a_win() {
    assert_eq!(
        outcome((10.0, 0.8), (10.0, 0.8), &[]).verdict(),
        Verdict::TradedOff
    );
}

#[test]
fn a_rejected_treatment_is_a_regression_however_cheap_it_was() {
    let decided = outcome((16.0, 0.6), (10.0, 0.9), &[("held-1", "treatment")]);
    assert_eq!(decided.verdict(), Verdict::Regressed);
    assert!(!decided.treatment_valid());
    assert_eq!(decided.treatment_codes(), ["unsupported_item"]);
}

#[test]
fn a_rejected_baseline_leaves_a_valid_treatment_an_improvement() {
    let decided = outcome((8.0, 0.9), (10.0, 0.7), &[("held-1", "baseline")]);
    assert_eq!(decided.verdict(), Verdict::Improved);
    assert!(!decided.baseline_valid());
    assert_eq!(decided.baseline_codes(), ["unsupported_item"]);
}

#[test]
fn both_arms_rejected_is_unpackable_rather_than_a_tie() {
    let decided = outcome(
        (10.0, 0.7),
        (8.0, 0.9),
        &[("held-1", "baseline"), ("held-1", "treatment")],
    );
    assert_eq!(decided.verdict(), Verdict::Unpackable);
}

// ----------------------------------- realised risk is reported against the arm that shipped

#[test]
fn recorded_damage_is_attached_to_the_baseline() {
    let ledger = ledger_with(&[("held-1", 900, false), ("held-1", 950, true)]);
    let table = Table::from([("held-1", both((10.0, 0.7), (8.0, 0.9)))]);
    let result = Run::new(table, &ledger, &["held-1"]).evaluate().unwrap();
    assert_eq!(result.decisions[0].baseline_realised_risk(), ["damage"]);
}

#[test]
fn a_clean_history_carries_no_realised_risk() {
    let ledger = shipments(&[("held-1", 900)]);
    let table = Table::from([("held-1", both((10.0, 0.7), (8.0, 0.9)))]);
    let result = Run::new(table, &ledger, &["held-1"]).evaluate().unwrap();
    assert!(result.decisions[0].baseline_realised_risk().is_empty());
}

// ----------------------------------------------------------------------------- the tally

#[test]
fn each_verdict_is_counted_once() {
    let table = Table::from([
        ("up", both((10.0, 0.7), (8.0, 0.9))),
        ("down", both((8.0, 0.9), (10.0, 0.7))),
        ("sideways", both((10.0, 0.9), (8.0, 0.7))),
    ]);
    let ledger = shipments(&[("up", 900), ("down", 910), ("sideways", 920)]);
    let result = Run::new(table, &ledger, &["up", "down", "sideways"])
        .evaluate()
        .unwrap();
    assert_eq!(
        (
            result.improved(),
            result.regressed(),
            result.traded_off(),
            result.unpackable()
        ),
        (1, 1, 1, 0)
    );
}

#[test]
fn the_evaluation_records_both_pins_it_compared() {
    let ledger = shipments(&[("held-1", 900)]);
    let table = Table::from([("held-1", both((10.0, 0.7), (8.0, 0.9)))]);
    let result = Run::new(table, &ledger, &["held-1"]).evaluate().unwrap();
    assert_eq!(result.baseline_pin, pin(1));
    assert_eq!(result.treatment_pin, pin(2));
    assert_eq!(result.split_at, 500);
    assert_eq!(result.recommendation_id, "rec-1");
}

// ---------------------------------------------- callbacks and runs the replay cannot use

#[test]
fn an_evaluator_error_stops_the_evaluation_and_is_returned_unchanged() {
    let ledger = shipments(&[("held-1", 900)]);
    let replay = Replay {
        decision_ids: vec!["held-1".into()],
        baseline_pin: pin(1),
        treatment_pin: pin(2),
        higher_is_better: [("cost".to_owned(), false)].into(),
    };
    let refused = evaluate_on_history(
        &recommendation(&["trained-1"]),
        &ledger,
        &replay,
        |_, _| Err(HoldoutError::InvalidArgument("evaluator broke".into())),
        |_, _| ValidationVerdict::new(true, vec![]),
        500,
    )
    .unwrap_err();
    assert_eq!(refused.to_string(), "evaluator broke");
}

#[test]
fn a_run_for_another_decision_is_refused_rather_than_compared() {
    // The replay pairs each decision's two arms; a run naming a different order cannot pair.
    let ledger = shipments(&[("held-1", 900)]);
    let replay = Replay {
        decision_ids: vec!["held-1".into()],
        baseline_pin: pin(1),
        treatment_pin: pin(2),
        higher_is_better: [("cost".to_owned(), false)].into(),
    };
    let refused = evaluate_on_history(
        &recommendation(&["trained-1"]),
        &ledger,
        &replay,
        |_, _| {
            let run = OrderRunResult::new(OrderRunSpec {
                order_id: "someone-else".into(),
                succeeded: true,
                metrics: [("cost".to_owned(), 1.0)].into(),
                ..OrderRunSpec::default()
            })
            .map_err(HoldoutError::from)?;
            OrderEvaluationArtifact::new(run, json!({}), json!({}))
        },
        |_, _| ValidationVerdict::new(true, vec![]),
        500,
    )
    .unwrap_err();
    assert!(matches!(
        refused,
        HoldoutError::Scenario(ScenarioError::InvalidArgument(_))
    ));
    assert_eq!(
        refused.to_string(),
        "runs must correspond 1:1 to order_ids, in the same order"
    );
}

#[test]
fn a_failed_treatment_run_the_validator_accepted_is_a_regression() {
    let ledger = shipments(&[("held-1", 900)]);
    let replay = Replay {
        decision_ids: vec!["held-1".into()],
        baseline_pin: pin(1),
        treatment_pin: pin(2),
        higher_is_better: [("cost".to_owned(), false)].into(),
    };
    let result = evaluate_on_history(
        &recommendation(&["trained-1"]),
        &ledger,
        &replay,
        |decision_id: &str, version_pin: &ScenarioVersionPin| {
            let spec = if arm_name(version_pin) == "baseline" {
                OrderRunSpec {
                    order_id: decision_id.into(),
                    succeeded: true,
                    metrics: [("cost".to_owned(), 1.0)].into(),
                    ..OrderRunSpec::default()
                }
            } else {
                OrderRunSpec {
                    order_id: decision_id.into(),
                    failure_reason: Some("no carton fits".into()),
                    ..OrderRunSpec::default()
                }
            };
            let run = OrderRunResult::new(spec).map_err(HoldoutError::from)?;
            OrderEvaluationArtifact::new(run, json!({}), json!({}))
        },
        |_, _| ValidationVerdict::new(true, vec![]),
        500,
    )
    .unwrap();
    assert_eq!(result.decisions[0].verdict(), Verdict::Regressed);
    assert!(result.decisions[0].treatment_valid());
}

// ------------------------------------------------ the artifact carries what the validator reads

fn summary() -> OrderRunResult {
    OrderRunResult::new(OrderRunSpec {
        order_id: "d1".into(),
        succeeded: true,
        metrics: [("cost".to_owned(), 1.0)].into(),
        ..OrderRunSpec::default()
    })
    .unwrap()
}

#[test]
fn a_complete_artifact_is_accepted() {
    let artifact =
        OrderEvaluationArtifact::new(summary(), json!({"a": 1}), json!({"b": 2})).unwrap();
    assert_eq!(artifact.run().order_id(), "d1");
    assert_eq!(
        (artifact.request(), artifact.result()),
        (&json!({"a": 1}), &json!({"b": 2}))
    );
}

#[test]
fn an_artifact_without_the_pair_is_refused() {
    for (request, result) in [
        (Value::Null, json!({"b": 2})),
        (json!({"a": 1}), Value::Null),
    ] {
        let refused = OrderEvaluationArtifact::new(summary(), request, result).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "a holdout artifact must carry the request/result pair the validator reads; \
             a run summary alone cannot be independently validated"
        );
    }
}

#[test]
fn every_verdict_spells_and_parses_as_the_reference_does() {
    let spellings: BTreeSet<&str> = [
        Verdict::Improved,
        Verdict::Regressed,
        Verdict::TradedOff,
        Verdict::Unpackable,
    ]
    .into_iter()
    .map(|verdict| {
        assert_eq!(Verdict::parse(verdict.as_str()).unwrap(), verdict);
        verdict.as_str()
    })
    .collect();
    assert_eq!(
        spellings,
        BTreeSet::from(["improved", "regressed", "traded_off", "unpackable"])
    );
}

#[test]
fn a_treatment_arm_error_after_a_good_baseline_is_returned_unchanged() {
    let ledger = shipments(&[("held-1", 900)]);
    let replay = Replay {
        decision_ids: vec!["held-1".into()],
        baseline_pin: pin(1),
        treatment_pin: pin(2),
        higher_is_better: [("cost".to_owned(), false)].into(),
    };
    let refused = evaluate_on_history(
        &recommendation(&["trained-1"]),
        &ledger,
        &replay,
        |decision_id, version_pin| {
            if arm_name(version_pin) == "treatment" {
                return Err(HoldoutError::InvalidArgument("treatment broke".into()));
            }
            let run = OrderRunResult::new(OrderRunSpec {
                order_id: decision_id.into(),
                succeeded: true,
                metrics: [("cost".to_owned(), 1.0)].into(),
                ..OrderRunSpec::default()
            })?;
            OrderEvaluationArtifact::new(run, json!({}), json!({}))
        },
        |_, _| ValidationVerdict::new(true, vec![]),
        500,
    )
    .unwrap_err();
    assert_eq!(refused.to_string(), "treatment broke");
}

#[test]
fn a_validation_verdict_reads_back_what_it_was_given() {
    let verdict = ValidationVerdict::new(false, vec!["unsupported_item".into()]).unwrap();
    assert!(!verdict.valid());
    assert_eq!(verdict.codes(), ["unsupported_item".to_owned()]);
}
