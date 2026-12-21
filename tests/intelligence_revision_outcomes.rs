//! Approved revisions feed historical evaluation without touching a plan (,
//! `packvium-python/tests/test_revision_outcomes.py`).

use packvium_core::artifacts::build_artifact_json;
use packvium_core::intelligence::holdout::{
    HoldoutError, OrderEvaluationArtifact, Replay, ValidationVerdict, Verdict, evaluate_on_history,
};
use packvium_core::intelligence::outcomes::{OutcomeError, OutcomeEventType, OutcomeLedger};
use packvium_core::intelligence::recommendations::{
    ExpectedDelta, Recommendation, RecommendationSpec,
};
use packvium_core::intelligence::revision_outcomes::{
    RevisionOutcomeError, record_revision, revision_outcome_events,
};
use packvium_core::intelligence::simulation::{
    OrderRunResult, OrderRunSpec, ScenarioVersionPin, VersionPinSpec,
};
use packvium_core::pack_json;
use packvium_core::revisions::{derive_revision_json, document_digest_json, root_revision_json};
use serde_json::{Value, json};

fn request() -> Value {
    json!({
        "items": [
            {"id": "cube", "quantity": 4, "weight": "1000",
             "dimensions": {"length": "100", "width": "100", "height": "100"}},
            {"id": "slab", "quantity": 1,
             "dimensions": {"length": "200", "width": "100", "height": "50"}}
        ],
        "containers": [
            {"id": "box", "quantity": 3,
             "inner_dimensions": {"length": "200", "width": "100", "height": "200"}},
            {"id": "crate", "inner_dimensions": {"length": "300", "width": "200", "height": "200"}}
        ],
        "configuration": {"solver_profile": "balanced", "minimum_support_ratio": 1.0},
        "output": {}
    })
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

fn artifact(request: &Value) -> String {
    let result = pack_json(&request.to_string()).expect("packs");
    build_artifact_json(&request.to_string(), &result, "{}").expect("artifact")
}

fn locked(kind: &str, sequence: i64) -> Value {
    json!({"sequence": sequence, "type": kind, "placement": {
        "item_type": "cube", "container_type": "box",
        "position": {"x": "0", "z": "0"}, "orientation": "LWH"}})
}

/// Root, then a lock and a missing cube, then a verified placement.
fn chain() -> Vec<Value> {
    let root = parse(&root_revision_json(&request().to_string()).unwrap());
    let events = json!([
        locked("placement_locked", 1),
        {"sequence": 2, "type": "item_missing", "item_type": "cube", "quantity": 1}
    ]);
    let first = parse(
        &derive_revision_json(
            &root.to_string(),
            &artifact(&root["request"]),
            &events.to_string(),
        )
        .unwrap(),
    );
    let events = json!([locked("placement_verified", 3)]);
    let second = parse(
        &derive_revision_json(
            &first.to_string(),
            &artifact(&first["request"]),
            &events.to_string(),
        )
        .unwrap(),
    );
    vec![root, first, second]
}

/// A result without its wall-clock fields, the only part a clock may change.
fn without_durations(value: Value) -> Value {
    match value {
        Value::Object(object) => object
            .into_iter()
            .filter(|(key, _)| key != "duration_ms")
            .map(|(key, item)| (key, without_durations(item)))
            .collect(),
        Value::Array(items) => items.into_iter().map(without_durations).collect(),
        other => other,
    }
}

fn pack(request: &Value) -> Value {
    parse(&pack_json(&request.to_string()).unwrap())
}

#[test]
fn each_exception_becomes_one_ledger_event_named_by_its_revision() {
    let revisions = chain();
    let events = revision_outcome_events(&revisions[1], "order-1", 500).unwrap();
    let digest = document_digest_json(&revisions[1].to_string()).unwrap();
    let ids: Vec<&str> = events.iter().map(|event| event.event_id()).collect();
    assert_eq!(
        ids,
        [format!("order-1@{digest}#1"), format!("order-1@{digest}#2")]
    );
    let types: Vec<OutcomeEventType> = events.iter().map(|event| event.event_type()).collect();
    assert_eq!(
        types,
        [
            OutcomeEventType::OperatorOverride,
            OutcomeEventType::ItemMissing
        ]
    );
    assert_eq!(
        Value::from_iter(events[1].payload().clone()),
        json!({"item_type": "cube", "quantity": 1})
    );
    assert_eq!(events[0].payload()["reason_code"], "placement_locked");
    assert_eq!(events[0].recorded_at(), 500);
}

#[test]
fn a_verified_placement_names_its_item_and_container() {
    let revisions = chain();
    let events = revision_outcome_events(&revisions[2], "order-1", 500).unwrap();
    assert_eq!(events[0].event_type(), OutcomeEventType::PlacementVerified);
    assert_eq!(
        Value::from_iter(events[0].payload().clone()),
        json!({"item_type": "cube", "container_type": "box"})
    );
}

#[test]
fn a_substituted_container_is_the_carton_that_actually_shipped() {
    let revisions = chain();
    let mut revision = revisions[1].clone();
    revision["events"] = json!([{"sequence": 4, "type": "container_substituted",
                                 "container_type": "box", "replacement": {"id": "crate-xl"}}]);
    let events = revision_outcome_events(&revision, "order-1", 500).unwrap();
    assert_eq!(events[0].event_type(), OutcomeEventType::ActualCarton);
    assert_eq!(events[0].payload()["carton_id"], "crate-xl");
}

#[test]
fn the_root_revision_records_nothing() {
    let revisions = chain();
    assert!(
        revision_outcome_events(&revisions[0], "order-1", 500)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_document_that_is_not_a_revision_is_refused() {
    let refused = revision_outcome_events(&json!({"events": []}), "order-1", 500).unwrap_err();
    let RevisionOutcomeError::Revision(error) = refused else {
        panic!("expected a revision error, got {refused:?}");
    };
    assert_eq!(error.code(), "invalid_revision");
    assert_eq!(error.message(), "not a packvium-plan-revision/v1 document");
}

#[test]
fn a_revision_whose_events_are_not_exceptions_is_refused() {
    let revisions = chain();
    // The revision reader's own admission refuses both before any event is derived.
    for (events, code) in [
        (json!("none"), "invalid_revision: "),
        (
            json!([{"sequence": 1, "type": "teleported"}]),
            "invalid_event: ",
        ),
    ] {
        let mut revision = revisions[1].clone();
        revision["events"] = events;
        let refused = revision_outcome_events(&revision, "order-1", 500).unwrap_err();
        assert!(matches!(refused, RevisionOutcomeError::Revision(_)));
        assert!(refused.to_string().starts_with(code));
    }
}

#[test]
fn an_event_the_outcome_model_refuses_is_returned_as_its_error() {
    let revisions = chain();
    let refused = revision_outcome_events(&revisions[1], "order-1", -1).unwrap_err();
    assert_eq!(
        refused,
        RevisionOutcomeError::Outcome(OutcomeError::InvalidArgument(
            "recorded_at cannot be negative".into()
        ))
    );
    assert_eq!(refused.to_string(), "recorded_at cannot be negative");
}

#[test]
fn recording_a_revision_twice_changes_nothing() {
    let revisions = chain();
    let mut ledger = OutcomeLedger::new();
    let first = record_revision(&mut ledger, &revisions[2], "order-1", 500).unwrap();
    let again = record_revision(&mut ledger, &revisions[2], "order-1", 500).unwrap();
    assert_eq!(first, again);
    assert_eq!(ledger.events_for_decision("order-1").len(), 1);
}

#[test]
fn recording_never_changes_the_revision_or_its_plan() {
    // Recording borrows the revision immutably, so this holds by type; asserted anyway.
    let revisions = chain();
    let before = revisions.clone();
    record_revision(&mut OutcomeLedger::new(), &revisions[1], "order-1", 500).unwrap();
    assert_eq!(revisions, before);
}

fn pin(catalog_version: i64) -> ScenarioVersionPin {
    ScenarioVersionPin::new(VersionPinSpec {
        catalog_version: Some(catalog_version),
        ..VersionPinSpec::default()
    })
    .unwrap()
}

#[test]
fn a_locked_placement_is_reported_against_the_baseline_in_holdout() {
    let revisions = chain();
    let mut ledger = OutcomeLedger::new();
    record_revision(&mut ledger, &revisions[1], "trained-1", 100).unwrap();
    record_revision(&mut ledger, &revisions[1], "held-1", 900).unwrap();
    record_revision(&mut ledger, &revisions[2], "held-1", 950).unwrap();

    let request = revisions[2]["request"].clone();
    let evaluator = |decision_id: &str, version_pin: &ScenarioVersionPin| {
        let cost = if *version_pin == pin(1) { 10.0 } else { 8.0 };
        let run = OrderRunResult::new(OrderRunSpec {
            order_id: decision_id.into(),
            succeeded: true,
            metrics: [("cost".to_owned(), cost)].into(),
            ..OrderRunSpec::default()
        })
        .map_err(HoldoutError::from)?;
        OrderEvaluationArtifact::new(run, request.clone(), pack(&request))
    };
    let validator = |_: &Value, result: &Value| {
        let warned = result["warnings"].as_array().is_none_or(|w| !w.is_empty());
        ValidationVerdict::new(
            !warned,
            if warned {
                vec!["warned".into()]
            } else {
                vec![]
            },
        )
    };
    let recommendation = Recommendation::new(RecommendationSpec {
        recommendation_id: "rec-1".into(),
        proposal: "cheaper cartons".into(),
        supporting_order_ids: vec!["trained-1".into()],
        expected_deltas: vec![ExpectedDelta::new("cost", 10.0, 8.0).unwrap()],
        confidence: 1.0,
        constraints: vec!["no rejected placement".into()],
        rollback_plan: "republish".into(),
    })
    .unwrap();
    let replay = Replay {
        decision_ids: vec!["trained-1".into(), "held-1".into()],
        baseline_pin: pin(1),
        treatment_pin: pin(2),
        higher_is_better: [("cost".to_owned(), false)].into(),
    };
    let evaluation =
        evaluate_on_history(&recommendation, &ledger, &replay, evaluator, validator, 800).unwrap();
    assert_eq!(evaluation.training_decision_ids, ["trained-1"]);
    assert_eq!(evaluation.decisions.len(), 1);
    let decision = &evaluation.decisions[0];
    assert_eq!(decision.verdict(), Verdict::Improved);
    assert_eq!(decision.baseline_realised_risk(), ["operator_override"]);
}

#[test]
fn the_ledger_cannot_change_a_packing() {
    let revisions = chain();
    let request = &revisions[2]["request"];
    let before = pack(request);
    record_revision(&mut OutcomeLedger::new(), &revisions[1], "order-1", 500).unwrap();
    let after = pack(request);
    assert_eq!(without_durations(before), without_durations(after));
}
