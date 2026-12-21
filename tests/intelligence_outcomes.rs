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

fn missing(quantity: serde_json::Value) -> Result<OutcomeEvent, OutcomeError> {
    OutcomeEvent::new(OutcomeEventSpec {
        event_id: "e1".into(),
        decision_id: "d1".into(),
        event_type: OutcomeEventType::ItemMissing,
        payload: Payload::from([
            ("item_type".to_owned(), json!("cube")),
            ("quantity".to_owned(), quantity),
        ]),
        recorded_at: 100,
        supersedes: None,
    })
}

///, D-6: identical content is compared after the integer admission commerce and
/// revisions use, so `5` and `5.0` are one value and `-0.0` is `0`.
#[test]
fn a_whole_float_and_negative_zero_are_the_integers_they_are() {
    let mut ledger = OutcomeLedger::new();
    let first = ledger.record(missing(json!(5)).unwrap()).unwrap().clone();
    assert_eq!(*ledger.record(missing(json!(5.0)).unwrap()).unwrap(), first);
    let mut zero = OutcomeLedger::new();
    zero.record(missing(json!(0)).unwrap()).unwrap();
    zero.record(missing(json!(-0.0)).unwrap()).unwrap();
    assert_eq!(zero.events_for_decision("d1").len(), 1);
    let mut other = OutcomeLedger::new();
    other.record(missing(json!(5)).unwrap()).unwrap();
    assert!(other.record(missing(json!(5.5)).unwrap()).is_err());
}

/// replaces 's `a_float_past_the_exact_range_is_refused`: a float past the range is
/// admitted and kept exactly as given, its edge as the integer it is.
#[test]
fn a_float_past_the_exact_range_is_admitted_as_given() {
    for quantity in [
        9_007_199_254_740_992.0,
        -9_007_199_254_740_992.0,
        1e300,
        3_628_738_960_000_000_000.0,
    ] {
        let event = missing(json!(quantity)).unwrap();
        assert_eq!(event.payload()["quantity"].as_f64(), Some(quantity));
    }
    let edge = missing(json!(9_007_199_254_740_991_i64)).unwrap();
    assert_eq!(edge.payload()["quantity"], json!(9_007_199_254_740_991_i64));
}

fn chosen(score: serde_json::Value, event_id: &str) -> Result<OutcomeEvent, OutcomeError> {
    OutcomeEvent::new(OutcomeEventSpec {
        event_id: event_id.into(),
        decision_id: "d1".into(),
        event_type: OutcomeEventType::AlternativeChosen,
        payload: Payload::from([("objective_score".to_owned(), score)]),
        recorded_at: 0,
        supersedes: None,
    })
}

/// The second component of the score a packer really emits for one box under a billed-weight
/// objective, read from the engine's own answer as the integer it is.
fn one_box_score() -> i64 {
    let answer = packvium_core::pack_json(
        r#"{"items":[{"id":"cube","quantity":3,"weight":"1000","dimensions":{"length":"100","width":"100","height":"100"}}],
        "containers":[{"id":"box","quantity":1,"inner_dimensions":{"length":"1000","width":"1000","height":"1000"}}],
        "configuration":{"solver_profile":"fast","objective":"shipping_cost","max_containers":1,
        "dimensional_weight_divisor":1,"dimensional_weight_length_unit":"mm","dimensional_weight_weight_unit":"lb"}}"#,
    )
    .unwrap();
    let result: serde_json::Value = serde_json::from_str(&answer).unwrap();
    result["score"][1].as_i64().unwrap()
}

/// An integer past the range is exact, so a stored event keeps it as it was.
#[test]
fn an_integer_past_the_exact_range_replays_losslessly() {
    let score = one_box_score();
    assert_eq!(score, 3_628_738_960_000_000_000);
    for value in [
        9_007_199_254_740_992_i64,
        -9_007_199_254_740_992,
        9_007_199_254_740_993,
        -9_007_199_254_740_993,
        score,
        score + 1,
        i64::MAX,
        i64::MIN,
    ] {
        let event = chosen(json!(value), "e1").unwrap();
        assert_eq!(event.payload()["objective_score"], json!(value));
        assert_eq!(event.payload()["objective_score"].as_i64(), Some(value));
    }
    let largest = chosen(json!(u64::MAX), "e1").unwrap();
    assert_eq!(
        largest.payload()["objective_score"].as_u64(),
        Some(u64::MAX)
    );
}

#[test]
fn an_equal_repeat_of_a_big_score_is_idempotent_and_a_neighbour_is_a_mismatch() {
    let mut ledger = OutcomeLedger::new();
    let first = ledger
        .record(chosen(json!(3_628_738_960_000_000_000_i64), "e1").unwrap())
        .unwrap()
        .clone();
    assert_eq!(
        *ledger
            .record(chosen(json!(3_628_738_960_000_000_000_i64), "e1").unwrap())
            .unwrap(),
        first
    );
    for other in [3_628_738_960_000_000_001_i64, 3_628_738_959_999_999_999] {
        assert!(matches!(
            ledger.record(chosen(json!(other), "e1").unwrap()),
            Err(OutcomeError::DuplicateEventMismatch(_))
        ));
    }
    assert_eq!(ledger.events_for_decision("d1").len(), 1);
}

/// An integer and the float equal to it are one content; a neighbouring float is another.
#[test]
fn an_integer_and_the_equal_float_are_one_content_past_the_range() {
    for (integer, float) in [
        (
            json!(3_628_738_960_000_000_000_i64),
            json!(3_628_738_960_000_000_000.0),
        ),
        (json!(1_i64 << 60), json!((1_i64 << 60) as f64)),
        (json!(i64::MIN), json!(-9_223_372_036_854_775_808.0)),
        (json!(1_u64 << 63), json!(9_223_372_036_854_775_808.0)),
    ] {
        let mut ledger = OutcomeLedger::new();
        let first = ledger
            .record(chosen(integer.clone(), "e1").unwrap())
            .unwrap()
            .clone();
        assert_eq!(
            *ledger.record(chosen(float.clone(), "e1").unwrap()).unwrap(),
            first
        );
        let mut reversed = OutcomeLedger::new();
        reversed.record(chosen(float, "e1").unwrap()).unwrap();
        assert!(reversed.record(chosen(integer, "e1").unwrap()).is_ok());
        assert_eq!(ledger.events_for_decision("d1").len(), 1);
    }
    let mut ledger = OutcomeLedger::new();
    ledger
        .record(chosen(json!(i64::MAX), "e1").unwrap())
        .unwrap();
    for neighbour in [
        json!(3_628_738_960_000_000_512.0),
        json!(9_223_372_036_854_775_808.0),
    ] {
        assert!(matches!(
            ledger.record(chosen(neighbour, "e1").unwrap()),
            Err(OutcomeError::DuplicateEventMismatch(_))
        ));
    }
    let mut score = OutcomeLedger::new();
    score
        .record(chosen(json!(3_628_738_960_000_000_000_i64), "e1").unwrap())
        .unwrap();
    for neighbour in [3_628_738_960_000_000_512.0, 3_628_738_959_999_999_488.0] {
        assert!(matches!(
            score.record(chosen(json!(neighbour), "e1").unwrap()),
            Err(OutcomeError::DuplicateEventMismatch(_))
        ));
    }
}

/// A refused event, of any kind, leaves the ledger as it was.
#[test]
fn a_refused_event_leaves_the_ledger_unchanged() {
    let mut ledger = OutcomeLedger::new();
    ledger
        .record(chosen(json!(3_628_738_960_000_000_000_i64), "e1").unwrap())
        .unwrap();
    assert!(chosen(json!(3_628_738_960_000_000_000_i64), "").is_err());
    assert!(
        ledger
            .record(chosen(json!(3_628_738_960_000_000_001_i64), "e1").unwrap())
            .is_err()
    );
    let orphan = OutcomeEvent::new(OutcomeEventSpec {
        supersedes: Some("missing".into()),
        ..OutcomeEventSpec {
            event_id: "e3".into(),
            decision_id: "d1".into(),
            event_type: OutcomeEventType::AlternativeChosen,
            payload: Payload::from([(
                "objective_score".to_owned(),
                json!(3_628_738_960_000_000_000_i64),
            )]),
            recorded_at: 0,
            supersedes: None,
        }
    })
    .unwrap();
    assert!(ledger.record(orphan).is_err());
    assert_eq!(ids(&ledger.events_for_decision("d1")), ["e1"]);
}
