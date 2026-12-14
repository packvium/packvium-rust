//! Approved plan revisions as labelled evidence for historical evaluation.
//!
//! A revision records what differed from an approved plan. This module appends those
//! records to an [`OutcomeLedger`], where [`super::holdout`] already evaluates
//! recommendations on untouched history. It adds no second evaluator and no second store.
//!
//! - **Traceable.** Every event id is the decision, the SHA-256 of the revision that
//!   recorded it and the event's sequence, so the evidence names one hashed document.
//! - **Append-only.** Recording only calls [`OutcomeLedger::record`]; neither the plan nor
//!   the revision is changed, and re-recording a revision is idempotent.
//! - **Learning cannot reach a result.** No solver, validator or request reads the ledger.
//!
//! A revision takes no clock, so the integrator passes `recorded_at` from its own system.

use serde_json::Value;
use thiserror::Error;

use super::outcomes::{
    OutcomeError, OutcomeEvent, OutcomeEventSpec, OutcomeEventType, OutcomeLedger, Payload,
};
use crate::revisions::{FORMAT, RevisionError, RevisionErrorCode, digest};
use crate::value_text::text;

/// A revision that could not become ledger events, or events the ledger refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RevisionOutcomeError {
    /// Not a revision document, or one whose events are not the recorded exceptions.
    #[error(transparent)]
    Revision(#[from] RevisionError),
    /// An event the outcome model or the ledger refused.
    #[error(transparent)]
    Outcome(#[from] OutcomeError),
}

/// The ledger events one revision's exceptions become, in the revision's order. The root
/// records none. `O(n + b)` for `n` events in a revision of `b` canonical bytes.
pub fn revision_outcome_events(
    revision: &Value,
    decision_id: &str,
    recorded_at: i64,
) -> Result<Vec<OutcomeEvent>, RevisionOutcomeError> {
    if revision.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(not_a_revision(format!("not a {FORMAT} document")).into());
    }
    let digest = digest(revision)?;
    let events = revision["events"]
        .as_array()
        .ok_or_else(|| not_a_revision("a revision's events are a list".to_owned()))?;
    events
        .iter()
        .map(|event| {
            let (event_type, payload) = exception(event)?;
            Ok(OutcomeEvent::new(OutcomeEventSpec {
                event_id: format!("{decision_id}@{digest}#{}", text(&event["sequence"])),
                decision_id: decision_id.to_owned(),
                event_type,
                payload,
                recorded_at,
                supersedes: None,
            })?)
        })
        .collect()
}

/// Append one revision's exceptions to `ledger`, and return what the ledger holds for them.
/// `O(n log E)` beyond [`revision_outcome_events`] for a ledger of `E` events.
pub fn record_revision(
    ledger: &mut OutcomeLedger,
    revision: &Value,
    decision_id: &str,
    recorded_at: i64,
) -> Result<Vec<OutcomeEvent>, RevisionOutcomeError> {
    revision_outcome_events(revision, decision_id, recorded_at)?
        .into_iter()
        .map(|event| Ok(ledger.record(event)?.clone()))
        .collect()
}

fn not_a_revision(message: String) -> RevisionError {
    RevisionError::new(RevisionErrorCode::InvalidRevision, message)
}

/// The event type and payload one recorded exception becomes.
fn exception(event: &Value) -> Result<(OutcomeEventType, Payload), RevisionError> {
    let field = |name: &str, value: &Value| (name.to_owned(), value.clone());
    let placement = &event["placement"];
    Ok(match event["type"].as_str() {
        Some("item_missing") => (
            OutcomeEventType::ItemMissing,
            Payload::from([
                field("item_type", &event["item_type"]),
                field("quantity", &event["quantity"]),
            ]),
        ),
        Some("container_substituted") => (
            OutcomeEventType::ActualCarton,
            Payload::from([field("carton_id", &event["replacement"]["id"])]),
        ),
        // A lock is an operator deciding where an item goes instead of the plan, which is
        // what an override is -- and why holdout reports it against the baseline.
        Some("placement_locked") => (
            OutcomeEventType::OperatorOverride,
            Payload::from([field("reason_code", &Value::from("placement_locked"))]),
        ),
        Some("placement_verified") => (
            OutcomeEventType::PlacementVerified,
            Payload::from([
                field("item_type", &placement["item_type"]),
                field("container_type", &placement["container_type"]),
            ]),
        ),
        _ => {
            return Err(not_a_revision(format!(
                "an event of type {} is not a recorded exception",
                text(&event["type"])
            )));
        }
    })
}
