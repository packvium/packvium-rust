//! The append-only outcome ledger (`packvium-python/tests/test_outcomes.py`).
//!
//! The distinction worth reading twice is `view_as_of` against `current_view`. Both fold the
//! same immutable events; only one of them is safe to reconstruct a past belief with.

use packvium_core::intelligence::outcomes::{
    OutcomeError, OutcomeEvent, OutcomeEventSpec, OutcomeEventType, OutcomeLedger, Payload,
};
use serde_json::json;

fn shipped_spec(event_id: &str, decision_id: &str, at: i64, carton: &str) -> OutcomeEventSpec {
    OutcomeEventSpec {
        event_id: event_id.into(),
        decision_id: decision_id.into(),
        event_type: OutcomeEventType::ActualCarton,
        payload: Payload::from([
            ("carton_id".to_owned(), json!(carton)),
            ("catalog_version".to_owned(), json!(1)),
        ]),
        recorded_at: at,
        supersedes: None,
    }
}

fn shipped(event_id: &str, decision_id: &str, at: i64) -> OutcomeEvent {
    OutcomeEvent::new(shipped_spec(event_id, decision_id, at, "box-a")).unwrap()
}

fn correction(event_id: &str, at: i64, carton: &str, supersedes: &str) -> OutcomeEvent {
    OutcomeEvent::new(OutcomeEventSpec {
        supersedes: Some(supersedes.into()),
        ..shipped_spec(event_id, "d1", at, carton)
    })
    .unwrap()
}

fn ids(events: &[&OutcomeEvent]) -> Vec<String> {
    events
        .iter()
        .map(|event| event.event_id().to_owned())
        .collect()
}

// ------------------------------------------------- recording is append-only and idempotent

#[test]
fn a_recorded_event_comes_back_for_its_decision() {
    let mut ledger = OutcomeLedger::new();
    ledger.record(shipped("e1", "d1", 100)).unwrap();
    assert_eq!(ids(&ledger.events_for_decision("d1")), ["e1"]);
}

#[test]
fn an_unknown_decision_has_an_empty_history_rather_than_raising() {
    assert!(
        OutcomeLedger::new()
            .events_for_decision("never-shipped")
            .is_empty()
    );
}

#[test]
fn recording_the_identical_event_twice_is_a_no_op() {
    let mut ledger = OutcomeLedger::new();
    let first: *const OutcomeEvent = ledger.record(shipped("e1", "d1", 100)).unwrap();
    let again: *const OutcomeEvent = ledger.record(shipped("e1", "d1", 100)).unwrap();
    assert!(std::ptr::eq(first, again));
    assert_eq!(ledger.events_for_decision("d1").len(), 1);
}

#[test]
fn reusing_an_event_id_for_different_content_is_refused() {
    let mut ledger = OutcomeLedger::new();
    ledger.record(shipped("e1", "d1", 100)).unwrap();
    let different = OutcomeEvent::new(shipped_spec("e1", "d1", 100, "box-b")).unwrap();
    let refused = ledger.record(different).unwrap_err();
    assert!(matches!(refused, OutcomeError::DuplicateEventMismatch(_)));
    assert_eq!(
        refused.to_string(),
        "event id 'e1' was already recorded with different content"
    );
}

#[test]
fn events_come_back_in_recorded_order() {
    let mut ledger = OutcomeLedger::new();
    for (index, at) in [300, 100, 200].into_iter().enumerate() {
        ledger
            .record(shipped(&format!("e{}", index + 1), "d1", at))
            .unwrap();
    }
    assert_eq!(ids(&ledger.events_for_decision("d1")), ["e1", "e2", "e3"]);
}

#[test]
fn decisions_are_kept_apart() {
    let mut ledger = OutcomeLedger::new();
    ledger.record(shipped("e1", "d1", 100)).unwrap();
    ledger.record(shipped("e2", "d2", 100)).unwrap();
    assert_eq!(ids(&ledger.events_for_decision("d1")), ["e1"]);
    assert_eq!(ids(&ledger.events_for_decision("d2")), ["e2"]);
}

// ------------------------------------------- a correction supersedes rather than overwrites

fn corrected() -> OutcomeLedger {
    let mut ledger = OutcomeLedger::new();
    ledger.record(shipped("e1", "d1", 100)).unwrap();
    ledger.record(correction("e2", 200, "box-b", "e1")).unwrap();
    ledger
}

#[test]
fn the_correction_replaces_the_original_in_the_current_view() {
    assert_eq!(ids(&corrected().current_view("d1")), ["e2"]);
}

#[test]
fn the_original_is_still_in_the_unfolded_history() {
    assert_eq!(ids(&corrected().events_for_decision("d1")), ["e1", "e2"]);
}

#[test]
fn superseding_an_event_the_ledger_has_never_seen_is_refused() {
    let refused = OutcomeLedger::new()
        .record(correction("e2", 200, "box-b", "ghost"))
        .unwrap_err();
    assert!(matches!(refused, OutcomeError::EventNotFound(_)));
    assert_eq!(
        refused.to_string(),
        "event 'e2' supersedes unknown event 'ghost'"
    );
}

#[test]
fn an_event_cannot_supersede_itself() {
    let refused = OutcomeEvent::new(OutcomeEventSpec {
        supersedes: Some("e1".into()),
        ..shipped_spec("e1", "d1", 100, "box-a")
    })
    .unwrap_err();
    assert_eq!(refused.to_string(), "an event cannot supersede itself");
}

// ------------------------------------------- time travel is narrower than the current view

fn ledger() -> OutcomeLedger {
    let mut ledger = OutcomeLedger::new();
    ledger.record(shipped("e1", "d1", 100)).unwrap();
    ledger.record(correction("e2", 300, "box-b", "e1")).unwrap();
    ledger
}

#[test]
fn before_anything_was_recorded_the_view_is_empty() {
    assert!(ledger().view_as_of("d1", 50).unwrap().is_empty());
}

#[test]
fn between_the_event_and_its_correction_the_original_still_stands() {
    let ledger = ledger();
    let view = ledger.view_as_of("d1", 200).unwrap();
    assert_eq!(ids(&view), ["e1"]);
    assert_eq!(view[0].payload()["carton_id"], "box-a");
}

#[test]
fn after_the_correction_the_correction_applies() {
    assert_eq!(ids(&ledger().view_as_of("d1", 400).unwrap()), ["e2"]);
}

#[test]
fn the_boundary_is_strictly_before() {
    assert!(ledger().view_as_of("d1", 100).unwrap().is_empty());
}

#[test]
fn the_current_view_disagrees_with_the_past_one_on_purpose() {
    let ledger = ledger();
    assert_eq!(ids(&ledger.view_as_of("d1", 200).unwrap()), ["e1"]);
    assert_eq!(ids(&ledger.current_view("d1")), ["e2"]);
}

#[test]
fn a_negative_instant_is_refused() {
    let refused = ledger().view_as_of("d1", -1).unwrap_err();
    assert_eq!(
        refused,
        OutcomeError::InvalidArgument("as-of time cannot be negative".into())
    );
}

// ---------------------------------------------- several event kinds on one decision

#[test]
fn a_shipment_and_its_damage_both_stand() {
    let mut ledger = OutcomeLedger::new();
    ledger.record(shipped("e1", "d1", 100)).unwrap();
    let damage = OutcomeEvent::new(OutcomeEventSpec {
        event_id: "e2".into(),
        decision_id: "d1".into(),
        event_type: OutcomeEventType::Damage,
        payload: Payload::from([
            ("reason_code".to_owned(), json!("crushed_corner")),
            ("severity".to_owned(), json!("minor")),
        ]),
        recorded_at: 200,
        supersedes: None,
    })
    .unwrap();
    ledger.record(damage).unwrap();
    let mut kinds: Vec<&str> = ledger
        .current_view("d1")
        .iter()
        .map(|event| event.event_type().as_str())
        .collect();
    kinds.sort();
    assert_eq!(kinds, ["actual_carton", "damage"]);
    let recorded = &ledger.events_for_decision("d1")[1];
    assert_eq!(
        (
            recorded.decision_id(),
            recorded.recorded_at(),
            recorded.supersedes()
        ),
        ("d1", 200, None)
    );
}

// --------------------------------------------------------- an event must name its decision

#[test]
fn an_event_without_a_decision_id_is_refused() {
    let refused = OutcomeEvent::new(shipped_spec("e1", "", 100, "box-a")).unwrap_err();
    assert_eq!(refused.to_string(), "decision_id is required");
}
