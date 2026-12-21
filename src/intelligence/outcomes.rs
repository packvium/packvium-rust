//! First-party shipment-outcome and packing-exception events.
//!
//! Closing the operating loop -- which alternative was chosen, what carton was really used,
//! measured dimensions or weight, a repack, damage, a return, an operator override -- needs
//! an append-only ledger, not a mutable "decision" row a later event can quietly edit:
//!
//! * every event names the decision it is about and is keyed by its own `event_id`, so a
//!   duplicate delivery of the same event is idempotent ([`OutcomeLedger::record`]);
//! * a correction never rewrites an earlier event: it is a new event naming the one it
//!   supersedes, so [`OutcomeLedger::events_for_decision`] keeps everything ever recorded
//!   while [`OutcomeLedger::current_view`] folds corrections in;
//! * every payload is checked against a closed field list per event type
//!   ([`allowed_fields`]), so a free-text field that could carry a name or an address is a
//!   refusal at construction, never silently stored;
//! * nothing here reads, re-runs or overrides a packing's validation. It only appends facts
//!   *about* a decision some already-validated system produced.
//!
//! An in-memory reference of the contract, not a store: a deployment backs the ledger with
//! durable, truly append-only storage.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Number, Value};
use thiserror::Error;

use super::{quoted, quoted_list};
use crate::canonical_json::json_integer;

/// Every refusal this module makes. The message is the reference's, word for word.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OutcomeError {
    /// A value no event or view can be built from: the reference's `ValueError`.
    #[error("{0}")]
    InvalidArgument(String),
    /// A payload field outside its event type's closed vocabulary, or an unknown event type.
    /// This is the module's PII guard.
    #[error("{0}")]
    UnsupportedField(String),
    /// The same `event_id` was recorded again with different content.
    #[error("{0}")]
    DuplicateEventMismatch(String),
    /// A correction supersedes an event the ledger has never recorded.
    #[error("{0}")]
    EventNotFound(String),
}

fn invalid<T>(message: &str) -> Result<T, OutcomeError> {
    Err(OutcomeError::InvalidArgument(message.to_owned()))
}

/// What kind of fact an event records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OutcomeEventType {
    AlternativeChosen,
    ActualCarton,
    MeasuredDimensions,
    MeasuredWeight,
    Repack,
    Damage,
    Return,
    OperatorOverride,
    /// Recorded from an approved plan revision ([`super::revision_outcomes`]).
    ItemMissing,
    /// Recorded from an approved plan revision ([`super::revision_outcomes`]).
    PlacementVerified,
}

impl OutcomeEventType {
    /// Every event type, in the reference's declaration order.
    pub const ALL: [Self; 10] = [
        Self::AlternativeChosen,
        Self::ActualCarton,
        Self::MeasuredDimensions,
        Self::MeasuredWeight,
        Self::Repack,
        Self::Damage,
        Self::Return,
        Self::OperatorOverride,
        Self::ItemMissing,
        Self::PlacementVerified,
    ];

    /// The wire spelling, e.g. `actual_carton`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AlternativeChosen => "alternative_chosen",
            Self::ActualCarton => "actual_carton",
            Self::MeasuredDimensions => "measured_dimensions",
            Self::MeasuredWeight => "measured_weight",
            Self::Repack => "repack",
            Self::Damage => "damage",
            Self::Return => "return",
            Self::OperatorOverride => "operator_override",
            Self::ItemMissing => "item_missing",
            Self::PlacementVerified => "placement_verified",
        }
    }

    /// The event type a stored spelling names, or a refusal for one this ledger does not
    /// define -- the same guard the reference applies to a type it does not recognise.
    pub fn parse(spelling: &str) -> Result<Self, OutcomeError> {
        Self::ALL
            .into_iter()
            .find(|event_type| event_type.as_str() == spelling)
            .ok_or_else(|| {
                OutcomeError::UnsupportedField(format!(
                    "unsupported event type {}",
                    quoted(spelling)
                ))
            })
    }
}

/// The closed payload vocabulary of one event type, sorted. Deliberately narrow and
/// structured -- ids, numeric measurements, enumerated reason codes -- with no free-text
/// field a caller could use to smuggle in personal data. The match is exhaustive, so a new
/// event type does not compile until it declares its fields.
pub fn allowed_fields(event_type: OutcomeEventType) -> &'static [&'static str] {
    match event_type {
        OutcomeEventType::AlternativeChosen => &["alternative_index", "objective_score"],
        OutcomeEventType::ActualCarton => &["carton_id", "catalog_version"],
        OutcomeEventType::MeasuredDimensions => &["height_mm", "length_mm", "width_mm"],
        OutcomeEventType::MeasuredWeight => &["weight_g"],
        OutcomeEventType::Repack => &["new_carton_id", "reason_code"],
        OutcomeEventType::Damage => &["reason_code", "severity"],
        OutcomeEventType::Return => &["reason_code"],
        OutcomeEventType::OperatorOverride => &["operator_id", "reason_code"],
        OutcomeEventType::ItemMissing => &["item_type", "quantity"],
        OutcomeEventType::PlacementVerified => &["container_type", "item_type"],
    }
}

/// An event's payload, by field name.
pub type Payload = BTreeMap<String, Value>;

fn validate_payload(event_type: OutcomeEventType, payload: &Payload) -> Result<(), OutcomeError> {
    let allowed = allowed_fields(event_type);
    let unsupported: Vec<&str> = payload
        .keys()
        .map(String::as_str)
        .filter(|field| !allowed.contains(field))
        .collect();
    if unsupported.is_empty() {
        return Ok(());
    }
    Err(OutcomeError::UnsupportedField(format!(
        "event type {} does not support field(s) {}; allowed: {}",
        quoted(event_type.as_str()),
        quoted_list(unsupported),
        quoted_list(allowed.iter().copied())
    )))
}

/// The payload with every integral number within plus or minus 2^53 - 1 read as the integer it
/// is, so `5` and `5.0` are one value and `-0.0` is `0` (D-6, the admission commerce and
/// revisions use). A number past that range is kept as it was given, an integer as an integer
/// and a float as a float, and two numbers are one value when their exact values are equal
/// ([`same_value`]): nothing is rounded, clamped or refused for its size (the owner's
/// decision of 2026-12-19). `O(p)` for `p` payload fields.
fn admitted_payload(payload: &Payload) -> Payload {
    payload
        .iter()
        .map(|(name, value)| {
            (
                name.clone(),
                json_integer(value).map_or_else(|| value.clone(), Value::from),
            )
        })
        .collect()
}

/// Whether two JSON values are one value: two numbers when their exact mathematical values are
/// equal (an integer `2^60` equals the float `2.0 ** 60`, which `serde_json` calls different),
/// anything else as `serde_json` compares it.
fn same_value(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => same_number(a, b),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_value(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(name, x)| b.get(name).is_some_and(|y| same_value(x, y)))
        }
        _ => left == right,
    }
}

fn same_number(left: &Number, right: &Number) -> bool {
    match (left.is_f64(), right.is_f64()) {
        (false, false) => left == right,
        (true, true) => left.as_f64() == right.as_f64(),
        (true, false) => float_equals_integer(left.as_f64(), right),
        (false, true) => float_equals_integer(right.as_f64(), left),
    }
}

/// Whether a float is exactly the integer beside it. Every `i64` and `u64` fits an `i128`, and a
/// float below 2^127 converts to one without rounding once it is whole.
fn float_equals_integer(float: Option<f64>, integer: &Number) -> bool {
    let integer = integer
        .as_i64()
        .map(i128::from)
        .or_else(|| integer.as_u64().map(i128::from));
    float.is_some_and(|float| {
        float.is_finite()
            && float.fract() == 0.0
            && float.abs() < 2f64.powi(127)
            && integer == Some(float as i128)
    })
}

/// The fields of an [`OutcomeEvent`].
#[derive(Debug, Clone, PartialEq)]
pub struct OutcomeEventSpec {
    pub event_id: String,
    pub decision_id: String,
    pub event_type: OutcomeEventType,
    pub payload: Payload,
    pub recorded_at: i64,
    /// The `event_id` this event corrects, if it is a correction.
    pub supersedes: Option<String>,
}

/// One immutable fact about one decision. A correction is a *new* event whose `supersedes`
/// names this one's `event_id`.
#[derive(Debug, Clone)]
pub struct OutcomeEvent {
    spec: OutcomeEventSpec,
}

/// Identical content: every field equal, the payload by [`same_value`].
impl PartialEq for OutcomeEvent {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (&self.spec, &other.spec);
        a.event_id == b.event_id
            && a.decision_id == b.decision_id
            && a.event_type == b.event_type
            && a.recorded_at == b.recorded_at
            && a.supersedes == b.supersedes
            && a.payload.len() == b.payload.len()
            && a.payload
                .iter()
                .all(|(name, x)| b.payload.get(name).is_some_and(|y| same_value(x, y)))
    }
}

impl OutcomeEvent {
    /// Refuses an event without an id or a decision, one recorded before the epoch, one that
    /// supersedes itself, and a payload field its type does not define. `O(p)` for `p`
    /// payload fields.
    pub fn new(spec: OutcomeEventSpec) -> Result<Self, OutcomeError> {
        if spec.event_id.is_empty() {
            return invalid("event_id is required");
        }
        if spec.decision_id.is_empty() {
            return invalid("decision_id is required");
        }
        if spec.recorded_at < 0 {
            return invalid("recorded_at cannot be negative");
        }
        if spec.supersedes.as_deref() == Some(spec.event_id.as_str()) {
            return invalid("an event cannot supersede itself");
        }
        validate_payload(spec.event_type, &spec.payload)?;
        let payload = admitted_payload(&spec.payload);
        Ok(Self {
            spec: OutcomeEventSpec { payload, ..spec },
        })
    }

    pub fn event_id(&self) -> &str {
        &self.spec.event_id
    }

    pub fn decision_id(&self) -> &str {
        &self.spec.decision_id
    }

    pub fn event_type(&self) -> OutcomeEventType {
        self.spec.event_type
    }

    pub fn payload(&self) -> &Payload {
        &self.spec.payload
    }

    pub fn recorded_at(&self) -> i64 {
        self.spec.recorded_at
    }

    pub fn supersedes(&self) -> Option<&str> {
        self.spec.supersedes.as_deref()
    }
}

/// Append-only store of [`OutcomeEvent`]s, indexed by decision. Its public surface is
/// closed at `record`, `events_for_decision`, `view_as_of` and `current_view`.
#[derive(Debug, Default)]
pub struct OutcomeLedger {
    by_id: BTreeMap<String, OutcomeEvent>,
    by_decision: BTreeMap<String, Vec<String>>,
}

impl OutcomeLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append `event`, or return the one already recorded under its id when the content is
    /// identical (an idempotent duplicate delivery). The same id with different content, and
    /// a correction of an unknown event, are refused. `O(log E)` for `E` recorded events.
    pub fn record(&mut self, event: OutcomeEvent) -> Result<&OutcomeEvent, OutcomeError> {
        let event_id = event.event_id().to_owned();
        if let Some(existing) = self.by_id.get(&event_id) {
            if *existing != event {
                return Err(OutcomeError::DuplicateEventMismatch(format!(
                    "event id {} was already recorded with different content",
                    quoted(&event_id)
                )));
            }
            return Ok(&self.by_id[&event_id]);
        }
        if let Some(supersedes) = event.supersedes()
            && !self.by_id.contains_key(supersedes)
        {
            return Err(OutcomeError::EventNotFound(format!(
                "event {} supersedes unknown event {}",
                quoted(&event_id),
                quoted(supersedes)
            )));
        }
        self.by_decision
            .entry(event.decision_id().to_owned())
            .or_default()
            .push(event_id.clone());
        Ok(self.by_id.entry(event_id).or_insert(event))
    }

    /// The complete, unfolded history of one decision, in recorded order -- every event,
    /// including every one a later correction superseded. `O(e log E)` for its `e` events.
    pub fn events_for_decision(&self, decision_id: &str) -> Vec<&OutcomeEvent> {
        self.by_decision
            .get(decision_id)
            .map(|ids| ids.iter().map(|event_id| &self.by_id[event_id]).collect())
            .unwrap_or_default()
    }

    /// What was believed about one decision at time `at`: events recorded strictly before
    /// it, folded with only the corrections also recorded by then. [`Self::current_view`]
    /// cannot answer this -- it folds every correction ever recorded, so a holdout built on
    /// it would train on evidence that did not exist yet. `O(e log e)`.
    pub fn view_as_of(
        &self,
        decision_id: &str,
        at: i64,
    ) -> Result<Vec<&OutcomeEvent>, OutcomeError> {
        if at < 0 {
            return invalid("as-of time cannot be negative");
        }
        let known: Vec<&OutcomeEvent> = self
            .events_for_decision(decision_id)
            .into_iter()
            .filter(|event| event.recorded_at() < at)
            .collect();
        Ok(without_superseded(known))
    }

    /// The current, corrected understanding of one decision: every recorded event except
    /// those a later correction superseded. History itself is never discarded. `O(e log e)`.
    pub fn current_view(&self, decision_id: &str) -> Vec<&OutcomeEvent> {
        without_superseded(self.events_for_decision(decision_id))
    }
}

fn without_superseded(events: Vec<&OutcomeEvent>) -> Vec<&OutcomeEvent> {
    let superseded: BTreeSet<&str> = events.iter().filter_map(|e| e.supersedes()).collect();
    events
        .into_iter()
        .filter(|event| !superseded.contains(event.event_id()))
        .collect()
}

#[cfg(test)]
mod same_value_tests {
    use super::same_value;
    use serde_json::json;

    #[test]
    fn nested_values_are_compared_by_exact_number() {
        let big = 1_u64 << 60;
        assert!(same_value(
            &json!([big, {"a": 5}]),
            &json!([(big as f64), {"a": 5.0}])
        ));
        assert!(!same_value(&json!([big]), &json!([big, 1])));
        assert!(!same_value(&json!({"a": big}), &json!({"a": big + 1})));
        assert!(!same_value(&json!({"a": 1}), &json!({"b": 1})));
        assert!(!same_value(&json!({"a": 1}), &json!({"a": 1, "b": 2})));
    }

    #[test]
    fn two_floats_are_equal_only_when_their_values_are() {
        assert!(same_value(&json!(1.5), &json!(1.5)));
        assert!(!same_value(&json!(1.5), &json!(2.5)));
        assert!(!same_value(&json!(0.5), &json!(0)));
        assert!(same_value(&json!("x"), &json!("x")));
    }
}
