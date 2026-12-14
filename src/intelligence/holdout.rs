//! Historical replay and holdout evaluation for a recommendation.
//!
//! `docs/INTELLIGENCE-API.md` is the contract. The question is whether a recommendation
//! *would have* improved past decisions, scored on a slice it was not derived from.
//!
//! **The split is by time, and the training view is as of that time.** A decision is held
//! out when its earliest recorded event is at or after `split_at`. A recommendation whose
//! supporting orders reach into the holdout is refused rather than scored: it would be citing
//! its own answer sheet.
//!
//! **Most of the ledger cannot be scored counterfactually.** It records what happened under
//! the carton that actually shipped. Damage, returns, repacks and operator overrides were
//! realised under a box the treatment did not choose, so they are carried as negative
//! evidence about the baseline and never as a predicted benefit of the treatment.
//!
//! **The validator runs unconditionally, before any metric is compared, and its verdict is
//! not an input to a score.** An arm the validator rejects has failed for that decision,
//! whatever it cost, and the validator is handed no score. That is the release gate "no
//! learned score can turn an invalid placement into an accepted one" as control flow.
//!
//! The aggregate is a count of decisions, never a mean delta.

use std::collections::BTreeSet;

use serde_json::Value;
use thiserror::Error;

use super::outcomes::{OutcomeEventType, OutcomeLedger};
use super::pareto::HigherIsBetter;
use super::recommendations::Recommendation;
use super::simulation::{
    OrderRunResult, OrderRunSpec, ScenarioError, ScenarioResult, ScenarioVersionPin,
    compare_scenarios,
};
use super::{quoted, quoted_list};

/// Ledger facts about something a human or the world did to the carton that actually
/// shipped. Under a different carton they may not have happened at all.
pub const NOT_COUNTERFACTUAL: [OutcomeEventType; 4] = [
    OutcomeEventType::Damage,
    OutcomeEventType::Return,
    OutcomeEventType::Repack,
    OutcomeEventType::OperatorOverride,
];

/// Every refusal this module makes. The message is the reference's, word for word.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HoldoutError {
    /// A value no evaluation can be built from: the reference's `ValueError`.
    #[error("{0}")]
    InvalidArgument(String),
    /// The recommendation cites a decision the split holds out: evaluated on the evidence it
    /// was derived from, it would measure how well it remembers, not whether it generalises.
    #[error("{0}")]
    SupportingEvidenceInHoldout(String),
    /// A replayed run did not form a scenario, or the per-decision report refused it.
    #[error(transparent)]
    Scenario(#[from] ScenarioError),
}

fn invalid<T>(message: impl Into<String>) -> Result<T, HoldoutError> {
    Err(HoldoutError::InvalidArgument(message.into()))
}

/// What the replay found for one held-out decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Verdict {
    Improved,
    Regressed,
    TradedOff,
    Unpackable,
}

impl Verdict {
    /// The reference's spelling, e.g. `traded_off`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Improved => "improved",
            Self::Regressed => "regressed",
            Self::TradedOff => "traded_off",
            Self::Unpackable => "unpackable",
        }
    }

    /// The verdict a stored spelling names, or a refusal for any other.
    pub fn parse(spelling: &str) -> Result<Self, HoldoutError> {
        [
            Self::Improved,
            Self::Regressed,
            Self::TradedOff,
            Self::Unpackable,
        ]
        .into_iter()
        .find(|verdict| verdict.as_str() == spelling)
        .ok_or_else(|| {
            HoldoutError::InvalidArgument(format!("unknown verdict {}", quoted(spelling)))
        })
    }
}

/// An independent validator's answer about one packing. Carries no score and no metric.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationVerdict {
    valid: bool,
    codes: Vec<String>,
}

impl ValidationVerdict {
    /// Refuses a valid verdict carrying rejection codes, and a rejection naming none.
    pub fn new(valid: bool, codes: Vec<String>) -> Result<Self, HoldoutError> {
        if valid && !codes.is_empty() {
            return invalid("a valid verdict cannot carry rejection codes");
        }
        if !valid && codes.is_empty() {
            return invalid("a rejection must say which rules it failed");
        }
        Ok(Self { valid, codes })
    }

    pub fn valid(&self) -> bool {
        self.valid
    }

    pub fn codes(&self) -> &[String] {
        &self.codes
    }
}

/// One arm's run of one decision, plus the request/result pair an independent check reads.
/// A run summary alone cannot be independently validated, so both are required.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderEvaluationArtifact {
    run: OrderRunResult,
    request: Value,
    result: Value,
}

impl OrderEvaluationArtifact {
    /// Refuses a missing (`null`) request or result.
    pub fn new(run: OrderRunResult, request: Value, result: Value) -> Result<Self, HoldoutError> {
        if request.is_null() || result.is_null() {
            return invalid(
                "a holdout artifact must carry the request/result pair the validator reads; \
                 a run summary alone cannot be independently validated",
            );
        }
        Ok(Self {
            run,
            request,
            result,
        })
    }

    pub fn run(&self) -> &OrderRunResult {
        &self.run
    }

    pub fn request(&self) -> &Value {
        &self.request
    }

    pub fn result(&self) -> &Value {
        &self.result
    }
}

/// The fields of a [`DecisionOutcome`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionOutcomeSpec {
    pub decision_id: String,
    pub verdict: Verdict,
    pub baseline_valid: bool,
    pub treatment_valid: bool,
    pub baseline_codes: Vec<String>,
    pub treatment_codes: Vec<String>,
    /// The not-counterfactual event types the baseline actually incurred, sorted.
    pub baseline_realised_risk: Vec<String>,
}

/// What the replay found for one held-out decision, retained rather than summarised: every
/// verdict keeps the validator codes behind it and the risk the baseline actually incurred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionOutcome {
    spec: DecisionOutcomeSpec,
}

impl DecisionOutcome {
    /// Refuses an unnamed decision, and an improvement whose treatment the validator
    /// rejected -- asserted at the type as well as by the control flow that produces it.
    pub fn new(spec: DecisionOutcomeSpec) -> Result<Self, HoldoutError> {
        if spec.decision_id.is_empty() {
            return invalid("decision_id is required");
        }
        if spec.verdict == Verdict::Improved && !spec.treatment_valid {
            return invalid(
                "a packing the validator rejected can never be recorded as an improvement",
            );
        }
        Ok(Self { spec })
    }

    pub fn decision_id(&self) -> &str {
        &self.spec.decision_id
    }

    pub fn verdict(&self) -> Verdict {
        self.spec.verdict
    }

    pub fn baseline_valid(&self) -> bool {
        self.spec.baseline_valid
    }

    pub fn treatment_valid(&self) -> bool {
        self.spec.treatment_valid
    }

    pub fn baseline_codes(&self) -> &[String] {
        &self.spec.baseline_codes
    }

    pub fn treatment_codes(&self) -> &[String] {
        &self.spec.treatment_codes
    }

    pub fn baseline_realised_risk(&self) -> &[String] {
        &self.spec.baseline_realised_risk
    }
}

/// The complete record of one holdout evaluation: `split_at`, both pins and every
/// per-decision verdict -- not just the counts -- so the run can be argued with.
#[derive(Debug, Clone, PartialEq)]
pub struct HoldoutEvaluation {
    pub recommendation_id: String,
    pub split_at: i64,
    pub baseline_pin: ScenarioVersionPin,
    pub treatment_pin: ScenarioVersionPin,
    pub training_decision_ids: Vec<String>,
    pub holdout_decision_ids: Vec<String>,
    pub decisions: Vec<DecisionOutcome>,
}

impl HoldoutEvaluation {
    fn count(&self, verdict: Verdict) -> usize {
        self.decisions
            .iter()
            .filter(|decision| decision.verdict() == verdict)
            .count()
    }

    pub fn improved(&self) -> usize {
        self.count(Verdict::Improved)
    }

    pub fn regressed(&self) -> usize {
        self.count(Verdict::Regressed)
    }

    pub fn traded_off(&self) -> usize {
        self.count(Verdict::TradedOff)
    }

    pub fn unpackable(&self) -> usize {
        self.count(Verdict::Unpackable)
    }
}

/// What a holdout evaluation compares: the decisions, the two pinned arms and the direction
/// of every compared axis. `split_at` stays a separate, required argument.
#[derive(Debug, Clone, PartialEq)]
pub struct Replay {
    pub decision_ids: Vec<String>,
    pub baseline_pin: ScenarioVersionPin,
    pub treatment_pin: ScenarioVersionPin,
    pub higher_is_better: HigherIsBetter,
}

/// Score `recommendation` against the decisions `split_at` holds out.
///
/// `evaluator(decision_id, pin)` re-runs one decision under one arm; `validator(request,
/// result)` is the separate, independent check of that packing, handed no score. An error
/// from either stops the evaluation and is returned unchanged. `split_at` has no default:
/// any default would be this library claiming how much history is enough for a business it
/// cannot see. A decision with no recorded events cannot be placed on either side of a split
/// by time and is refused.
///
/// For `D` decisions over a ledger of `E` events, `H` of them held out: `O(D e log E)` to
/// split, `O(S log S + H log H)` for the citation check over `S` supporting orders, then
/// `2H` evaluator and validator calls and `O(H (k + e log e))` for the reports and realised
/// risk. `O(D + S + H)` space beyond the callbacks' own.
pub fn evaluate_on_history<E, F, V>(
    recommendation: &Recommendation,
    ledger: &OutcomeLedger,
    replay: &Replay,
    mut evaluator: F,
    mut validator: V,
    split_at: i64,
) -> Result<HoldoutEvaluation, E>
where
    E: From<HoldoutError>,
    F: FnMut(&str, &ScenarioVersionPin) -> Result<OrderEvaluationArtifact, E>,
    V: FnMut(&Value, &Value) -> Result<ValidationVerdict, E>,
{
    if split_at < 0 {
        return Ok(invalid("split_at cannot be negative")?);
    }
    if replay.decision_ids.is_empty() {
        return Ok(invalid("at least one decision id is required")?);
    }
    let (training, holdout) = split(ledger, &replay.decision_ids, split_at)?;
    refuse_cited_holdout(recommendation, &holdout)?;

    let mut decisions = Vec::with_capacity(holdout.len());
    for decision_id in &holdout {
        let (baseline_run, baseline_verdict) = arm(
            decision_id,
            &replay.baseline_pin,
            &mut evaluator,
            &mut validator,
        )?;
        let (treatment_run, treatment_verdict) = arm(
            decision_id,
            &replay.treatment_pin,
            &mut evaluator,
            &mut validator,
        )?;
        let verdict = verdict_for(decision_id, &baseline_run, &treatment_run, replay)?;
        decisions.push(DecisionOutcome::new(DecisionOutcomeSpec {
            decision_id: decision_id.clone(),
            verdict,
            baseline_valid: baseline_verdict.valid,
            treatment_valid: treatment_verdict.valid,
            baseline_codes: baseline_verdict.codes,
            treatment_codes: treatment_verdict.codes,
            baseline_realised_risk: realised_risk(ledger, decision_id),
        })?);
    }

    Ok(HoldoutEvaluation {
        recommendation_id: recommendation.recommendation_id().to_owned(),
        split_at,
        baseline_pin: replay.baseline_pin.clone(),
        treatment_pin: replay.treatment_pin.clone(),
        training_decision_ids: training,
        holdout_decision_ids: holdout,
        decisions,
    })
}

type Split = (Vec<String>, Vec<String>);

/// Training and held-out decisions, each in the order given, by their earliest event.
fn split(
    ledger: &OutcomeLedger,
    decision_ids: &[String],
    split_at: i64,
) -> Result<Split, HoldoutError> {
    let (mut training, mut holdout) = (Vec::new(), Vec::new());
    for decision_id in decision_ids {
        let Some(earliest) = ledger
            .events_for_decision(decision_id)
            .iter()
            .map(|event| event.recorded_at())
            .min()
        else {
            return invalid(format!(
                "decision {} has no recorded events, so it cannot be split by time",
                quoted(decision_id)
            ));
        };
        let side = if earliest >= split_at {
            &mut holdout
        } else {
            &mut training
        };
        side.push(decision_id.clone());
    }
    Ok((training, holdout))
}

fn refuse_cited_holdout(
    recommendation: &Recommendation,
    holdout: &[String],
) -> Result<(), HoldoutError> {
    let held_out: BTreeSet<&str> = holdout.iter().map(String::as_str).collect();
    let cited: BTreeSet<&str> = recommendation
        .supporting_order_ids()
        .iter()
        .map(String::as_str)
        .filter(|order_id| held_out.contains(order_id))
        .collect();
    if cited.is_empty() {
        return Ok(());
    }
    Err(HoldoutError::SupportingEvidenceInHoldout(format!(
        "recommendation {} cites held-out decision(s) {}; it may not be scored on its own evidence",
        quoted(recommendation.recommendation_id()),
        quoted_list(cited)
    )))
}

/// The baseline's realised bad outcomes, as recorded and corrected. Negative evidence only.
fn realised_risk(ledger: &OutcomeLedger, decision_id: &str) -> Vec<String> {
    ledger
        .current_view(decision_id)
        .iter()
        .map(|event| event.event_type())
        .filter(|event_type| NOT_COUNTERFACTUAL.contains(event_type))
        .map(OutcomeEventType::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Run one arm and validate it. The verdict exists before any metric is read, and a
/// rejected arm's metrics are discarded rather than down-weighted: there is no cost at which
/// a rejected placement competes.
fn arm<E, F, V>(
    decision_id: &str,
    pin: &ScenarioVersionPin,
    evaluator: &mut F,
    validator: &mut V,
) -> Result<(OrderRunResult, ValidationVerdict), E>
where
    E: From<HoldoutError>,
    F: FnMut(&str, &ScenarioVersionPin) -> Result<OrderEvaluationArtifact, E>,
    V: FnMut(&Value, &Value) -> Result<ValidationVerdict, E>,
{
    let artifact = evaluator(decision_id, pin)?;
    let verdict = validator(&artifact.request, &artifact.result)?;
    if verdict.valid {
        return Ok((artifact.run, verdict));
    }
    let failed = OrderRunResult::new(OrderRunSpec {
        order_id: decision_id.to_owned(),
        failure_reason: Some(format!(
            "independent validation rejected the placement: {}",
            verdict.codes.join(", ")
        )),
        ..OrderRunSpec::default()
    })
    .map_err(HoldoutError::from)?;
    Ok((failed, verdict))
}

fn verdict_for(
    decision_id: &str,
    baseline_run: &OrderRunResult,
    treatment_run: &OrderRunResult,
    replay: &Replay,
) -> Result<Verdict, HoldoutError> {
    match (baseline_run.succeeded(), treatment_run.succeeded()) {
        (false, false) => return Ok(Verdict::Unpackable),
        (_, false) => return Ok(Verdict::Regressed),
        // The treatment packed a decision the baseline could not, and its packing passed the
        // validator: an improvement in the only sense available here.
        (false, true) => return Ok(Verdict::Improved),
        (true, true) => {}
    }
    // Both arms are valid, so the comparison is the forward path's per-order Pareto report:
    // one profile, two engines, never a blended delta.
    let scenario = |name: &str, pin: &ScenarioVersionPin, run: &OrderRunResult| {
        ScenarioResult::new(
            name,
            pin.clone(),
            vec![decision_id.to_owned()],
            vec![run.clone()],
        )
    };
    let reports = compare_scenarios(
        &scenario("baseline", &replay.baseline_pin, baseline_run)?,
        &scenario("treatment", &replay.treatment_pin, treatment_run)?,
        &replay.higher_is_better,
    )?;
    Ok(match reports.first().and_then(|report| report.winner()) {
        Some("treatment") => Verdict::Improved,
        Some("baseline") => Verdict::Regressed,
        _ => Verdict::TradedOff,
    })
}
