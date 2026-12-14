//! Carton-catalog and rule-change recommendations.
//!
//! A recommendation proposes a carton or rule change, backed by a baseline-versus-treatment
//! comparison over a real order cohort: which orders support it, what changed and by how
//! much per metric, how confident that evidence is, what bounds it, and how to undo it. It is
//! never an automatic mutation: [`propose_recommendation`] is handed no registry, and only
//! an explicit [`approve`], [`approve_catalog`] or [`approve_policy`] call can publish.
//!
//! "Recommendations with insufficient evidence are suppressed": a cohort too small or too
//! unreliable makes [`propose_recommendation`] return `Ok(None)` -- not an error a caller
//! might mishandle, and not a `Recommendation` with a misleadingly low confidence attached.

use std::collections::BTreeMap;

use thiserror::Error;

use super::simulation::{ScenarioError, ScenarioResult, require_same_corpus};
use crate::commerce::catalog::{CatalogRegistry, Snapshot};
use crate::commerce::policy::{PolicyAction, PolicyRegistry, PolicyScope, Predicate, Rule};

/// Every refusal this module makes. The message is the reference's, word for word.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RecommendationError {
    /// A value no recommendation can be built from: the reference's `ValueError`.
    #[error("{0}")]
    InvalidArgument(String),
    /// The two scenarios ran different corpora.
    #[error(transparent)]
    Scenario(#[from] ScenarioError),
}

fn invalid<T>(message: &str) -> Result<T, RecommendationError> {
    Err(RecommendationError::InvalidArgument(message.to_owned()))
}

/// One metric's change from baseline to treatment, averaged over the orders both scenarios
/// succeeded on.
#[derive(Debug, Clone, PartialEq)]
pub struct ExpectedDelta {
    metric: String,
    baseline_mean: f64,
    treatment_mean: f64,
}

impl ExpectedDelta {
    pub fn new(
        metric: impl Into<String>,
        baseline_mean: f64,
        treatment_mean: f64,
    ) -> Result<Self, RecommendationError> {
        let metric = metric.into();
        if metric.is_empty() {
            return invalid("metric is required");
        }
        Ok(Self {
            metric,
            baseline_mean,
            treatment_mean,
        })
    }

    pub fn metric(&self) -> &str {
        &self.metric
    }

    pub fn baseline_mean(&self) -> f64 {
        self.baseline_mean
    }

    pub fn treatment_mean(&self) -> f64 {
        self.treatment_mean
    }

    /// Treatment minus baseline, signed: whether negative is good depends on the axis, which
    /// this type deliberately does not know.
    pub fn delta(&self) -> f64 {
        self.treatment_mean - self.baseline_mean
    }
}

/// The fields of a [`Recommendation`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecommendationSpec {
    pub recommendation_id: String,
    pub proposal: String,
    pub supporting_order_ids: Vec<String>,
    pub expected_deltas: Vec<ExpectedDelta>,
    pub confidence: f64,
    pub constraints: Vec<String>,
    pub rollback_plan: String,
}

/// One reviewable proposal. Existing is never itself a mutation.
#[derive(Debug, Clone, PartialEq)]
pub struct Recommendation {
    spec: RecommendationSpec,
}

impl Recommendation {
    /// Refuses a proposal without an id, a proposal text, a supporting order, an expected
    /// delta, a confidence in `[0, 1]`, a non-empty constraint or a rollback plan: a proposal
    /// that cannot state how to undo itself cannot exist. `O(c)` for `c` constraints.
    pub fn new(spec: RecommendationSpec) -> Result<Self, RecommendationError> {
        if spec.recommendation_id.is_empty() {
            return invalid("recommendation_id is required");
        }
        if spec.proposal.is_empty() {
            return invalid("proposal is required");
        }
        if spec.supporting_order_ids.is_empty() {
            return invalid("a recommendation must cite at least one supporting order");
        }
        if spec.expected_deltas.is_empty() {
            return invalid("a recommendation must report at least one expected delta");
        }
        if !(0.0..=1.0).contains(&spec.confidence) {
            return invalid("confidence must be between 0 and 1");
        }
        if spec.constraints.is_empty() || spec.constraints.iter().any(String::is_empty) {
            return invalid("a recommendation must state at least one non-empty constraint");
        }
        if spec.rollback_plan.is_empty() {
            return invalid("a recommendation must state its rollback plan");
        }
        Ok(Self { spec })
    }

    pub fn recommendation_id(&self) -> &str {
        &self.spec.recommendation_id
    }

    pub fn proposal(&self) -> &str {
        &self.spec.proposal
    }

    pub fn supporting_order_ids(&self) -> &[String] {
        &self.spec.supporting_order_ids
    }

    /// Sorted by metric name.
    pub fn expected_deltas(&self) -> &[ExpectedDelta] {
        &self.spec.expected_deltas
    }

    pub fn confidence(&self) -> f64 {
        self.spec.confidence
    }

    pub fn constraints(&self) -> &[String] {
        &self.spec.constraints
    }

    pub fn rollback_plan(&self) -> &str {
        &self.spec.rollback_plan
    }
}

/// The immutable record of one approval: which recommendation, when, and which registry
/// version publishing it produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRecord {
    recommendation_id: String,
    approved_at: i64,
    published_version: i64,
}

impl ApprovalRecord {
    pub fn new(
        recommendation_id: impl Into<String>,
        approved_at: i64,
        published_version: i64,
    ) -> Result<Self, RecommendationError> {
        let recommendation_id = recommendation_id.into();
        if recommendation_id.is_empty() {
            return invalid("recommendation_id is required");
        }
        if approved_at < 0 {
            return invalid("approved_at cannot be negative");
        }
        if published_version <= 0 {
            return invalid("published_version must be positive");
        }
        Ok(Self {
            recommendation_id,
            approved_at,
            published_version,
        })
    }

    pub fn recommendation_id(&self) -> &str {
        &self.recommendation_id
    }

    pub fn approved_at(&self) -> i64 {
        self.approved_at
    }

    pub fn published_version(&self) -> i64 {
        self.published_version
    }
}

/// What a proposal must state, and how much evidence it needs. Both floors are required:
/// what counts as "enough evidence" is a product decision this module does not make.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Evidence {
    pub constraints: Vec<String>,
    pub rollback_plan: String,
    pub minimum_cohort_size: usize,
    pub minimum_confidence: f64,
}

/// Build a [`Recommendation`] from a baseline/treatment comparison, or `Ok(None)` when the
/// paired cohort is smaller than `minimum_cohort_size`, its share of the corpus is below
/// `minimum_confidence`, or no metric was measured by both arms.
///
/// A delta is a paired comparison: only orders both arms succeeded on contribute, to both
/// means, so asymmetric failures cannot manufacture an improvement out of cohort mix. Means
/// sum left to right, as the reference's `sum()` does, so they are the same doubles.
///
/// `O(o k log k)` time and `O(o k)` space for `o` orders of at most `k` common metrics.
pub fn propose_recommendation(
    recommendation_id: &str,
    proposal: &str,
    baseline: &ScenarioResult,
    treatment: &ScenarioResult,
    evidence: &Evidence,
) -> Result<Option<Recommendation>, RecommendationError> {
    require_same_corpus(baseline, treatment)?;
    if evidence.minimum_cohort_size == 0 {
        return invalid("minimum_cohort_size must be positive");
    }
    if !(0.0..=1.0).contains(&evidence.minimum_confidence) {
        return invalid("minimum_confidence must be between 0 and 1");
    }
    let mut paired: BTreeMap<&str, (Vec<f64>, Vec<f64>)> = BTreeMap::new();
    let mut supporting_order_ids = Vec::new();
    for (baseline_run, treatment_run) in baseline.runs().iter().zip(treatment.runs()) {
        if !baseline_run.succeeded() || !treatment_run.succeeded() {
            continue;
        }
        supporting_order_ids.push(baseline_run.order_id().to_owned());
        for (metric, baseline_value) in baseline_run.metrics() {
            if let Some(treatment_value) = treatment_run.metrics().get(metric) {
                let (baseline_values, treatment_values) = paired.entry(metric).or_default();
                baseline_values.push(*baseline_value);
                treatment_values.push(*treatment_value);
            }
        }
    }

    // Evidence size is the paired cohort, not the number of orders either arm attempted.
    let comparable_count = supporting_order_ids.len();
    let confidence = comparable_count as f64 / baseline.order_ids().len() as f64;
    if comparable_count < evidence.minimum_cohort_size || confidence < evidence.minimum_confidence {
        return Ok(None);
    }
    if paired.is_empty() {
        return Ok(None); // no metric both sides produced -- nothing to recommend from
    }
    let expected_deltas = paired
        .into_iter()
        .map(|(metric, (baseline_values, treatment_values))| {
            ExpectedDelta::new(metric, mean(&baseline_values), mean(&treatment_values))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Recommendation::new(RecommendationSpec {
        recommendation_id: recommendation_id.to_owned(),
        proposal: proposal.to_owned(),
        supporting_order_ids,
        expected_deltas,
        confidence,
        constraints: evidence.constraints.clone(),
        rollback_plan: evidence.rollback_plan.clone(),
    })
    .map(Some)
}

fn mean(values: &[f64]) -> f64 {
    values.iter().fold(0.0, |total, value| total + value) / values.len() as f64
}

/// A registry append cannot be taken back, so a time the record would refuse is refused first.
fn require_approval_time(approved_at: i64) -> Result<(), RecommendationError> {
    if approved_at < 0 {
        return invalid("approved_at cannot be negative");
    }
    Ok(())
}

/// The only path from a [`Recommendation`] to a registry change: calls `publish` exactly
/// once and records the version it returns. A `publish` error is returned unchanged.
pub fn approve<E, F>(
    recommendation: &Recommendation,
    at: i64,
    publish: F,
) -> Result<ApprovalRecord, E>
where
    E: From<RecommendationError>,
    F: FnOnce() -> Result<i64, E>,
{
    require_approval_time(at)?;
    let published_version = publish()?;
    Ok(ApprovalRecord::new(
        recommendation.recommendation_id(),
        at,
        published_version,
    )?)
}

/// Publish an approved catalog proposal through the real append-only registry. `O(1)`.
pub fn approve_catalog(
    recommendation: &Recommendation,
    registry: &mut CatalogRegistry,
    snapshot: Snapshot,
    approved_at: i64,
    effective_at: i64,
) -> Result<ApprovalRecord, RecommendationError> {
    require_approval_time(approved_at)?;
    registry.publish(
        snapshot,
        effective_at,
        approved_at,
        format!(
            "approved recommendation {}",
            recommendation.recommendation_id()
        ),
    );
    // Publishing appends one version, so the newest is the one this approval produced.
    let version = registry.versions().len() as i64;
    ApprovalRecord::new(recommendation.recommendation_id(), approved_at, version)
}

/// One policy rule an approval publishes.
#[derive(Debug, Clone)]
pub struct PolicyChange {
    pub rule_id: String,
    pub scope: PolicyScope,
    pub action: PolicyAction,
    pub predicates: Vec<Predicate>,
    pub priority: i64,
    pub effective_at: i64,
}

/// Publish an approved policy proposal through the real append-only registry. `O(log r)`
/// for `r` rule ids.
pub fn approve_policy(
    recommendation: &Recommendation,
    registry: &mut PolicyRegistry,
    change: PolicyChange,
    approved_at: i64,
) -> Result<ApprovalRecord, RecommendationError> {
    require_approval_time(approved_at)?;
    let version = registry.publish(Rule {
        rule_id: change.rule_id,
        version: 0,
        scope: change.scope,
        action: change.action,
        predicates: change.predicates,
        priority: change.priority,
        effective_at: change.effective_at,
        reason: format!(
            "approved recommendation {}",
            recommendation.recommendation_id()
        ),
    });
    ApprovalRecord::new(recommendation.recommendation_id(), approved_at, version)
}
