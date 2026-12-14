//! Scenario simulation and what-if comparison.
//!
//! A scenario runs a fixed order corpus against one *version pin* -- an explicit, recorded
//! set of catalog, tariff and policy versions -- and records what happened, order by order,
//! without mutating anything those registries hold. Two scenarios (baseline and treatment)
//! compare only when they ran the *identical* order corpus; the comparison itself is a
//! Pareto report ([`super::pareto`]), never a single blended number.
//!
//! This module does not price, validate or pack anything: [`run_scenario`] takes the
//! evaluator as a closure the caller supplies. Given a deterministic evaluator, a scenario is
//! reproducible purely from its own recorded pin and order ids.

use serde_json::Value;
use thiserror::Error;

use super::pareto::{CandidateResult, HigherIsBetter, Metrics, ParetoError, generate_report};
use super::quoted;

/// What [`compare_scenarios`] returns, so a caller can name it from here.
pub use super::pareto::ProfileReport;

/// Every refusal this module makes. The message is the reference's, word for word.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScenarioError {
    /// A value no scenario can be built from: the reference's `ValueError`.
    #[error("{0}")]
    InvalidArgument(String),
    /// Baseline and treatment did not run the identical order corpus, in the same order:
    /// comparing them would not isolate the effect of the version pin.
    #[error("{0}")]
    MismatchedOrderCorpus(String),
    /// [`ScenarioResult::raw_artifact`] was asked for an order the scenario did not run.
    #[error("{0}")]
    UnknownOrder(String),
    /// The Pareto report refused the comparison.
    #[error(transparent)]
    Pareto(#[from] ParetoError),
}

fn invalid<T>(message: &str) -> Result<T, ScenarioError> {
    Err(ScenarioError::InvalidArgument(message.to_owned()))
}

/// The fields of a [`ScenarioVersionPin`], each `None` when that registry was not consulted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionPinSpec {
    pub catalog_version: Option<i64>,
    pub tariff_version: Option<i64>,
    pub policy_version: Option<i64>,
    /// `(rule_id, version)` pins for individual policy rules, in any order.
    pub policy_versions: Vec<(String, i64)>,
    pub solver_version: Option<String>,
}

/// The exact, recorded configuration one scenario ran against. Every field is an explicit
/// version, never "current", so a stored [`ScenarioResult`] replays the same however far the
/// registries' histories have grown since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioVersionPin {
    spec: VersionPinSpec,
}

impl ScenarioVersionPin {
    /// Refuses a pin that pins nothing, a version below one, an unnamed or repeated policy
    /// rule, and an empty solver version. Policy pins are kept sorted, so the order a caller
    /// wrote them in cannot make two equal pins differ. `O(r log r)` for `r` policy pins.
    pub fn new(mut spec: VersionPinSpec) -> Result<Self, ScenarioError> {
        let numeric = [
            spec.catalog_version,
            spec.tariff_version,
            spec.policy_version,
        ];
        if numeric.iter().all(Option::is_none)
            && spec.solver_version.is_none()
            && spec.policy_versions.is_empty()
        {
            return invalid("a version pin must set at least one of its fields");
        }
        if numeric.iter().flatten().any(|version| *version <= 0) {
            return invalid("version numbers must be positive");
        }
        if spec
            .policy_versions
            .iter()
            .any(|(rule_id, version)| rule_id.is_empty() || *version <= 0)
        {
            return invalid("policy version pins require a rule id and positive version");
        }
        spec.policy_versions.sort();
        if spec
            .policy_versions
            .windows(2)
            .any(|pair| pair[0].0 == pair[1].0)
        {
            return invalid("a version pin cannot name the same policy rule twice");
        }
        if spec.solver_version.as_deref() == Some("") {
            return invalid("solver_version must be non-empty when supplied");
        }
        Ok(Self { spec })
    }

    pub fn catalog_version(&self) -> Option<i64> {
        self.spec.catalog_version
    }

    pub fn tariff_version(&self) -> Option<i64> {
        self.spec.tariff_version
    }

    pub fn policy_version(&self) -> Option<i64> {
        self.spec.policy_version
    }

    /// The per-rule pins, sorted by rule id.
    pub fn policy_versions(&self) -> &[(String, i64)] {
        &self.spec.policy_versions
    }

    pub fn solver_version(&self) -> Option<&str> {
        self.spec.solver_version.as_deref()
    }
}

/// The fields of an [`OrderRunResult`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrderRunSpec {
    pub order_id: String,
    pub succeeded: bool,
    /// Pareto axes the caller's evaluator measured; this module never invents one.
    pub metrics: Metrics,
    pub failure_reason: Option<String>,
    /// The raw artifact, retained in full; `Value::Null` when there is none.
    pub artifact: Value,
}

/// One order's outcome under one version pin.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderRunResult {
    spec: OrderRunSpec,
}

impl OrderRunResult {
    /// Refuses a run without an order id, a success without a metric, a failure without a
    /// reason, an unnamed metric and a non-finite one -- stricter than the Pareto module,
    /// because a *measurement* of infinite cost is a broken evaluator. `O(k)` for `k` metrics.
    pub fn new(spec: OrderRunSpec) -> Result<Self, ScenarioError> {
        if spec.order_id.is_empty() {
            return invalid("order_id is required");
        }
        if spec.succeeded && spec.metrics.is_empty() {
            return invalid("a succeeded run must report at least one metric");
        }
        if !spec.succeeded && spec.failure_reason.as_deref().is_none_or(str::is_empty) {
            return invalid("a failed run must record a failure_reason");
        }
        if spec.metrics.keys().any(String::is_empty) {
            return invalid("metric names must be non-empty");
        }
        if spec.metrics.values().any(|value| !value.is_finite()) {
            return invalid("metric values must be finite");
        }
        Ok(Self { spec })
    }

    pub fn order_id(&self) -> &str {
        &self.spec.order_id
    }

    pub fn succeeded(&self) -> bool {
        self.spec.succeeded
    }

    pub fn metrics(&self) -> &Metrics {
        &self.spec.metrics
    }

    pub fn failure_reason(&self) -> Option<&str> {
        self.spec.failure_reason.as_deref()
    }

    pub fn artifact(&self) -> &Value {
        &self.spec.artifact
    }
}

/// The complete, immutable record of one scenario run: which pin, which orders (the corpus
/// itself, not just its length), and every order's raw outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct ScenarioResult {
    scenario_id: String,
    version_pin: ScenarioVersionPin,
    order_ids: Vec<String>,
    runs: Vec<OrderRunResult>,
}

impl ScenarioResult {
    /// Refuses an unnamed scenario, an empty corpus, and runs that do not correspond 1:1 to
    /// the order ids in the same order. `O(o)` for `o` orders.
    pub fn new(
        scenario_id: impl Into<String>,
        version_pin: ScenarioVersionPin,
        order_ids: Vec<String>,
        runs: Vec<OrderRunResult>,
    ) -> Result<Self, ScenarioError> {
        let scenario_id = scenario_id.into();
        if scenario_id.is_empty() {
            return invalid("scenario_id is required");
        }
        if order_ids.is_empty() {
            return invalid("order_ids cannot be empty");
        }
        if !runs
            .iter()
            .map(OrderRunResult::order_id)
            .eq(order_ids.iter())
        {
            return invalid("runs must correspond 1:1 to order_ids, in the same order");
        }
        Ok(Self {
            scenario_id,
            version_pin,
            order_ids,
            runs,
        })
    }

    pub fn scenario_id(&self) -> &str {
        &self.scenario_id
    }

    pub fn version_pin(&self) -> &ScenarioVersionPin {
        &self.version_pin
    }

    pub fn order_ids(&self) -> &[String] {
        &self.order_ids
    }

    pub fn runs(&self) -> &[OrderRunResult] {
        &self.runs
    }

    /// `O(o)`.
    pub fn succeeded_count(&self) -> usize {
        self.runs.iter().filter(|run| run.succeeded()).count()
    }

    /// `O(o)`.
    pub fn failed_count(&self) -> usize {
        self.runs.len() - self.succeeded_count()
    }

    /// The fraction of orders that produced a usable outcome, always computed rather than
    /// left for each caller to derive. `O(o)`.
    pub fn confidence(&self) -> f64 {
        self.succeeded_count() as f64 / self.runs.len() as f64
    }

    /// The run recorded for `order_id`, or a refusal naming it. `O(o)`.
    pub fn raw_artifact(&self, order_id: &str) -> Result<&OrderRunResult, ScenarioError> {
        self.runs
            .iter()
            .find(|run| run.order_id() == order_id)
            .ok_or_else(|| {
                ScenarioError::UnknownOrder(format!(
                    "no run recorded for order {}",
                    quoted(order_id)
                ))
            })
    }
}

/// Run every order in `order_ids` through `evaluator` under `version_pin`, in order. Given a
/// deterministic evaluator, the same arguments reproduce an equal [`ScenarioResult`]. An
/// evaluator's error stops the run and is returned unchanged.
///
/// `O(o)` evaluator calls and `O(o)` space for `o` orders.
pub fn run_scenario<S, E, F>(
    scenario_id: &str,
    version_pin: &ScenarioVersionPin,
    order_ids: &[S],
    mut evaluator: F,
) -> Result<ScenarioResult, E>
where
    S: AsRef<str>,
    E: From<ScenarioError>,
    F: FnMut(&str, &ScenarioVersionPin) -> Result<OrderRunResult, E>,
{
    let runs = order_ids
        .iter()
        .map(|order_id| evaluator(order_id.as_ref(), version_pin))
        .collect::<Result<Vec<_>, E>>()?;
    let order_ids = order_ids
        .iter()
        .map(|order_id| order_id.as_ref().to_owned())
        .collect();
    Ok(ScenarioResult::new(
        scenario_id,
        version_pin.clone(),
        order_ids,
        runs,
    )?)
}

/// Refuse two scenarios that did not run the identical corpus, in the same order. `O(o)`.
pub(crate) fn require_same_corpus(
    baseline: &ScenarioResult,
    treatment: &ScenarioResult,
) -> Result<(), ScenarioError> {
    if baseline.order_ids != treatment.order_ids {
        return Err(ScenarioError::MismatchedOrderCorpus(
            "baseline and treatment must have run the identical order corpus, in the same order"
                .to_owned(),
        ));
    }
    Ok(())
}

/// Compare two scenarios order by order through the Pareto report -- never one blended
/// delta. Each order is its own profile, with "baseline" and "treatment" as its two engines;
/// an arm that failed an order has no metrics and is left out of that order's report.
///
/// Both arms' runs are paired positionally in one pass, which the corpus check makes exact:
/// `O(o k)` time and space outside the report for `o` orders of `k` metrics, plus the
/// report's own two-candidate profiles.
pub fn compare_scenarios(
    baseline: &ScenarioResult,
    treatment: &ScenarioResult,
    higher_is_better: &HigherIsBetter,
) -> Result<Vec<ProfileReport>, ScenarioError> {
    require_same_corpus(baseline, treatment)?;
    let mut candidates = Vec::with_capacity(2 * baseline.runs.len());
    for (base_run, treat_run) in baseline.runs.iter().zip(&treatment.runs) {
        for (engine, run) in [("baseline", base_run), ("treatment", treat_run)] {
            if run.succeeded() {
                candidates.push(CandidateResult::new(
                    run.order_id(),
                    engine,
                    run.metrics().clone(),
                )?);
            }
        }
    }
    Ok(generate_report(&candidates, higher_is_better)?)
}
