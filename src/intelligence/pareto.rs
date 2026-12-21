//! A Pareto report over caller-supplied results, one per profile.
//!
//! "A single blended score hides the trade-off": a report that turns utilisation, runtime
//! and container count into one weighted number can name a "winner" that is worse on the one
//! axis a caller actually cares about. This module never computes such a number. A result
//! **dominates** another only if it is no worse on every named axis and strictly better on
//! at least one; the report per profile is the set of results nothing else dominates (the
//! Pareto frontier), not a ranking.
//!
//! When exactly one result survives as non-dominated, that is the named winner. When more
//! than one survives -- a genuine trade-off -- the report says so (`winner()` is `None`,
//! `pareto_optimal()` lists all of them) rather than breaking the tie with an arbitrary or
//! blended pick.
//!
//! Scope: pure report generation over metrics the caller supplies. A candidate the caller's
//! validator disqualified must be excluded before it reaches this module.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

use super::{quoted, quoted_list};

/// One candidate's measurements, by axis name. Ordered, so no hash order can leak out.
pub type Metrics = BTreeMap<String, f64>;

/// The direction of every compared axis: `true` when a higher value is better. There is no
/// default direction, since guessing wrong would silently invert the whole report.
pub type HigherIsBetter = BTreeMap<String, bool>;

/// Every refusal this module makes. The message is the reference's, word for word.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParetoError {
    /// An argument no report can be built from: the reference's `ValueError`.
    #[error("{0}")]
    InvalidArgument(String),
    /// Two compared candidates do not report every axis `higher_is_better` names. A missing
    /// axis would silently drop out of the dominance comparison rather than being caught.
    #[error("{0}")]
    InconsistentAxes(String),
    /// A metric is `NaN`, which cannot take part in a dominance comparison: both
    /// `>` and `<` are false for it, so the axis would silently count as equal. Infinities
    /// are allowed, deliberately: they are ends of the number line, not holes in it.
    #[error("{0}")]
    NonFiniteMetric(String),
    /// One profile carries more than one result for the same engine.
    #[error("{0}")]
    DuplicateEngine(String),
}

/// Refuse a `NaN` in one candidate's metrics, naming the candidate. Every finite metric is
/// admitted whatever its magnitude, and compared as the `f64` it is (the owner's decision
/// of 2026-12-19: no range refusal). `O(axes)`.
fn refuse_nan(metrics: &Metrics, location: &str) -> Result<(), ParetoError> {
    for (axis, value) in metrics {
        if value.is_nan() {
            return Err(ParetoError::NonFiniteMetric(format!(
                "{location}: metric {} is NaN and cannot be compared",
                quoted(axis)
            )));
        }
    }
    Ok(())
}

/// One engine's result on one profile, already validated by the caller.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateResult {
    profile: String,
    engine: String,
    metrics: Metrics,
}

impl CandidateResult {
    /// Refuses an empty profile, engine or metric set, and a `NaN` metric -- at construction,
    /// so an invalid candidate cannot exist and the report inherits the guarantee. `O(axes)`.
    pub fn new(
        profile: impl Into<String>,
        engine: impl Into<String>,
        metrics: Metrics,
    ) -> Result<Self, ParetoError> {
        let (profile, engine) = (profile.into(), engine.into());
        if profile.is_empty() {
            return invalid("profile is required");
        }
        if engine.is_empty() {
            return invalid("engine is required");
        }
        if metrics.is_empty() {
            return invalid("metrics cannot be empty");
        }
        refuse_nan(&metrics, &format!("{engine} on profile {profile}"))?;
        Ok(Self {
            profile,
            engine,
            metrics,
        })
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn engine(&self) -> &str {
        &self.engine
    }

    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }
}

/// One profile's Pareto frontier. `winner()` is set only when exactly one candidate survived
/// as non-dominated; a genuine multi-way trade-off leaves it `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileReport {
    profile: String,
    pareto_optimal: Vec<String>,
    dominated: Vec<String>,
    winner: Option<String>,
}

impl ProfileReport {
    /// Refuses a report that contradicts itself: a winner off the frontier, or a winner
    /// beside a trade-off. `O(f)` for a frontier of `f` engines.
    pub fn new(
        profile: impl Into<String>,
        pareto_optimal: Vec<String>,
        dominated: Vec<String>,
        winner: Option<String>,
    ) -> Result<Self, ParetoError> {
        let profile = profile.into();
        if profile.is_empty() {
            return invalid("profile is required");
        }
        if let Some(winner) = &winner {
            if !pareto_optimal.contains(winner) {
                return invalid("winner, when set, must be one of the Pareto-optimal engines");
            }
            if pareto_optimal.len() != 1 {
                return invalid(
                    "winner can only be set when exactly one candidate is Pareto-optimal",
                );
            }
        }
        Ok(Self {
            profile,
            pareto_optimal,
            dominated,
            winner,
        })
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    /// The non-dominated engines, sorted by code point.
    pub fn pareto_optimal(&self) -> &[String] {
        &self.pareto_optimal
    }

    /// The dominated engines, sorted by code point.
    pub fn dominated(&self) -> &[String] {
        &self.dominated
    }

    pub fn winner(&self) -> Option<&str> {
        self.winner.as_deref()
    }
}

fn invalid<T>(message: &str) -> Result<T, ParetoError> {
    Err(ParetoError::InvalidArgument(message.to_owned()))
}

/// Whether `a` dominates `b`: no worse on every axis in `higher_is_better`, and strictly
/// better on at least one. A missing axis or a `NaN` on either side is refused rather than
/// silently compared; infinities compare as the ends of the number line.
///
/// `O(d log k)` time for `d` named axes over maps of `k` metrics, `O(d)` space.
pub fn dominates(
    a: &Metrics,
    b: &Metrics,
    higher_is_better: &HigherIsBetter,
) -> Result<bool, ParetoError> {
    let missing: BTreeSet<&str> = higher_is_better
        .keys()
        .filter(|axis| !a.contains_key(*axis) || !b.contains_key(*axis))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return Err(ParetoError::InconsistentAxes(format!(
            "missing metric axis/axes: {}",
            quoted_list(missing)
        )));
    }
    // Public and handed bare maps, so it cannot rely on `CandidateResult` having checked.
    refuse_nan(a, "left candidate")?;
    refuse_nan(b, "right candidate")?;
    let mut at_least_as_good = true;
    let mut strictly_better_somewhere = false;
    for (axis, higher_wins) in higher_is_better {
        let (left, right) = (a[axis], b[axis]);
        let (better, worse) = if *higher_wins {
            (left > right, left < right)
        } else {
            (left < right, left > right)
        };
        at_least_as_good &= !worse;
        strictly_better_somewhere |= better;
    }
    Ok(at_least_as_good && strictly_better_somewhere)
}

/// One `ProfileReport` per distinct profile among `candidates`, sorted by profile name.
/// `higher_is_better` must name every compared axis; it has no default.
///
/// Per profile of `n` candidates over `d` axes: `O(n log n)` time for two axes (a sort and
/// one sweep), `O(n^2 d)` otherwise, as in the reference; `O(n d)` space.
pub fn generate_report(
    candidates: &[CandidateResult],
    higher_is_better: &HigherIsBetter,
) -> Result<Vec<ProfileReport>, ParetoError> {
    if higher_is_better.is_empty() {
        return invalid("higher_is_better must name at least one metric axis");
    }
    let mut by_profile: BTreeMap<&str, Vec<&CandidateResult>> = BTreeMap::new();
    for candidate in candidates {
        by_profile
            .entry(&candidate.profile)
            .or_default()
            .push(candidate);
    }
    by_profile
        .into_iter()
        .map(|(profile, group)| profile_report(profile, &group, higher_is_better))
        .collect()
}

fn profile_report(
    profile: &str,
    group: &[&CandidateResult],
    higher_is_better: &HigherIsBetter,
) -> Result<ProfileReport, ParetoError> {
    let engines: BTreeSet<&str> = group.iter().map(|c| c.engine.as_str()).collect();
    if engines.len() != group.len() {
        return Err(ParetoError::DuplicateEngine(format!(
            "profile {} has more than one result for the same engine",
            quoted(profile)
        )));
    }
    let optimal = pareto_frontier(group, higher_is_better)?;
    let (mut pareto_optimal, mut dominated) = (Vec::new(), Vec::new());
    for (candidate, is_optimal) in group.iter().zip(optimal) {
        let names = if is_optimal {
            &mut pareto_optimal
        } else {
            &mut dominated
        };
        names.push(candidate.engine.clone());
    }
    pareto_optimal.sort();
    dominated.sort();
    let winner = match pareto_optimal.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    };
    ProfileReport::new(profile, pareto_optimal, dominated, winner)
}

/// Whether each candidate is on the frontier, in input order.
fn pareto_frontier(
    group: &[&CandidateResult],
    higher_is_better: &HigherIsBetter,
) -> Result<Vec<bool>, ParetoError> {
    // A candidate missing an axis takes the public comparison path, so the refusal names
    // the same pair the reference's does.
    let complete = group.iter().all(|candidate| {
        higher_is_better
            .keys()
            .all(|axis| candidate.metrics.contains_key(axis))
    });
    if group.len() < 2 || !complete {
        return pairwise_frontier(group, higher_is_better);
    }
    // Every axis turned into lower-is-better, so one comparison direction serves all.
    let vectors: Vec<Vec<f64>> = group
        .iter()
        .map(|candidate| {
            higher_is_better
                .iter()
                .map(|(axis, higher)| {
                    let value = candidate.metrics[axis];
                    if *higher { -value } else { value }
                })
                .collect()
        })
        .collect();
    if higher_is_better.len() == 2 {
        return Ok(two_axis_frontier(&vectors));
    }
    Ok(vectors
        .iter()
        .map(|vector| {
            !vectors.iter().any(|other| {
                other != vector && other.iter().zip(vector).all(|(left, right)| left <= right)
            })
        })
        .collect())
}

fn pairwise_frontier(
    group: &[&CandidateResult],
    higher_is_better: &HigherIsBetter,
) -> Result<Vec<bool>, ParetoError> {
    let mut optimal = Vec::with_capacity(group.len());
    for (index, candidate) in group.iter().enumerate() {
        let mut is_dominated = false;
        for (other_index, other) in group.iter().enumerate() {
            if other_index != index
                && dominates(&other.metrics, &candidate.metrics, higher_is_better)?
            {
                is_dominated = true;
                break;
            }
        }
        optimal.push(!is_dominated);
    }
    Ok(optimal)
}

/// The two-axis frontier in one sweep over the candidates sorted by `(x, y)`: a group of
/// equal `x` survives only at its smallest `y`, and only if that `y` beats every earlier
/// group's. `NaN` is refused upstream, so `partial_cmp` is total here, and it keeps `-0.0`
/// equal to `0.0` as the reference's comparison does. `O(n log n)`.
fn two_axis_frontier(vectors: &[Vec<f64>]) -> Vec<bool> {
    let mut ordered: Vec<usize> = (0..vectors.len()).collect();
    ordered.sort_by(|left, right| {
        vectors[*left]
            .partial_cmp(&vectors[*right])
            .unwrap_or(Ordering::Equal)
    });
    let mut optimal = vec![false; vectors.len()];
    let mut best_y: Option<f64> = None;
    let mut position = 0;
    while position < ordered.len() {
        let (x, y) = (vectors[ordered[position]][0], vectors[ordered[position]][1]);
        let survives = best_y.is_none_or(|best| y < best);
        let mut end = position;
        while end < ordered.len() && vectors[ordered[end]][0] == x {
            if survives && vectors[ordered[end]][1] == y {
                optimal[ordered[end]] = true;
            }
            end += 1;
        }
        if survives {
            best_y = Some(y);
        }
        position = end;
    }
    optimal
}
