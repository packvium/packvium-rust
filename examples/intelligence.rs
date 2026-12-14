//! Prove a carton change is better before you publish it.
//!
//! Run it:
//!
//!     cargo run -p packvium-core --example intelligence
//!
//! Every other example asks the engine to pack one shipment. This one asks a different
//! question, the one that comes up when you already pack well and want to change something:
//! *is the new carton set actually an improvement, and how would I know?*
//!
//! Four functions answer it, and none of them returns a single blended number. A score that
//! folds cost and utilisation together can name a "winner" that is worse on the axis you
//! actually care about, so what you get back is a per-order Pareto report: which orders
//! improved, which regressed, and which genuinely traded one axis for another.
//!
//! Nothing here reads the clock or the network. The scenarios are pinned to catalog versions
//! you supply, so the same comparison replays to the same answer next year.

use std::error::Error;

use packvium_core::intelligence::holdout::{
    HoldoutError, OrderEvaluationArtifact, Replay, ValidationVerdict, evaluate_on_history,
};
use packvium_core::intelligence::outcomes::{
    OutcomeEvent, OutcomeEventSpec, OutcomeEventType, OutcomeLedger, Payload,
};
use packvium_core::intelligence::pareto::HigherIsBetter;
use packvium_core::intelligence::recommendations::{Evidence, propose_recommendation};
use packvium_core::intelligence::simulation::{
    OrderRunResult, OrderRunSpec, ScenarioError, ScenarioVersionPin, VersionPinSpec,
    compare_scenarios, run_scenario,
};
use serde_json::{Value, json};

// Two carton sets over the same five orders. You would measure these by packing each order
// twice; they are written out here so the example has nothing to hide.
//
// `cost_minor` is in cents and lower is better. `utilisation` is filled volume over container
// volume and higher is better. Order 5 is the interesting one: the proposed cartons cannot
// pack it at all.
type Measured = (f64, f64);
const MEASURED: [(&str, Measured, Option<Measured>); 5] = [
    ("order-1", (1240.0, 0.71), Some((1120.0, 0.76))),
    ("order-2", (980.0, 0.68), Some((910.0, 0.72))),
    ("order-3", (1500.0, 0.80), Some((1600.0, 0.83))),
    ("order-4", (2100.0, 0.64), Some((1890.0, 0.69))),
    ("order-5", (1350.0, 0.70), None),
];

/// Both directions are stated explicitly. There is no default, because guessing that
/// runtime or cost is "higher is better" would silently invert the whole report.
fn higher_is_better() -> HigherIsBetter {
    HigherIsBetter::from([
        ("cost_minor".to_owned(), false),
        ("utilisation".to_owned(), true),
    ])
}

/// A pin is what makes a comparison replayable: it names the catalog version each arm was
/// run against rather than whatever is current when you happen to run it.
fn catalog_pin(version: i64) -> Result<ScenarioVersionPin, ScenarioError> {
    ScenarioVersionPin::new(VersionPinSpec {
        catalog_version: Some(version),
        ..VersionPinSpec::default()
    })
}

fn measured_run(
    order_id: &str,
    measured: Option<Measured>,
) -> Result<OrderRunResult, ScenarioError> {
    OrderRunResult::new(match measured {
        None => OrderRunSpec {
            order_id: order_id.to_owned(),
            failure_reason: Some("no carton in the proposed set fits this order".to_owned()),
            ..OrderRunSpec::default()
        },
        Some((cost, utilisation)) => OrderRunSpec {
            order_id: order_id.to_owned(),
            succeeded: true,
            metrics: [
                ("cost_minor".to_owned(), cost),
                ("utilisation".to_owned(), utilisation),
            ]
            .into(),
            ..OrderRunSpec::default()
        },
    })
}

/// An evaluator for one arm. In your code this calls `pack_json`; here it replays the
/// measurements above so the example teaches the comparison and not the packing.
fn arm(
    treatment: bool,
) -> impl Fn(&str, &ScenarioVersionPin) -> Result<OrderRunResult, ScenarioError> {
    move |order_id, _| {
        let (_, baseline, proposed) = MEASURED
            .iter()
            .find(|(id, _, _)| *id == order_id)
            .copied()
            .expect("every order is measured");
        measured_run(order_id, if treatment { proposed } else { Some(baseline) })
    }
}

fn section(title: &str) {
    let rule = "=".repeat(78);
    println!("{rule}\n{title}\n{rule}\n");
}

// The ledger is append-only and records what actually happened to a shipment. Its timestamps
// are what a holdout split is made of.
//
// Each event type accepts a closed set of fields and nothing else -- `damage` takes a reason
// and a severity, not a carton id. A ledger that accepted arbitrary payloads would be a log;
// the point of this one is that a replay can rely on what it finds there.
fn history() -> Result<OutcomeLedger, Box<dyn Error>> {
    let shipped = |carton: &str| {
        (
            OutcomeEventType::ActualCarton,
            json!({"carton_id": carton, "catalog_version": 1}),
        )
    };
    let history = [
        ("order-1", 100, shipped("box-a")),
        ("order-2", 120, shipped("box-a")),
        ("shipment-101", 900, shipped("box-b")),
        ("shipment-102", 910, shipped("box-a")),
        ("shipment-103", 920, shipped("box-c")),
        ("shipment-104", 930, shipped("box-b")),
        // A real bad outcome under the carton that actually shipped. It is reported against
        // the baseline and never credited to the treatment, because it happened.
        (
            "shipment-104",
            940,
            (
                OutcomeEventType::Damage,
                json!({"reason_code": "crushed_corner", "severity": "minor"}),
            ),
        ),
    ];
    let mut ledger = OutcomeLedger::new();
    for (index, (decision_id, recorded_at, (event_type, payload))) in
        history.into_iter().enumerate()
    {
        let payload: Payload = serde_json::from_value(payload)?;
        ledger.record(OutcomeEvent::new(OutcomeEventSpec {
            event_id: format!("e{}", index + 1),
            decision_id: decision_id.to_owned(),
            event_type,
            payload,
            recorded_at,
            supersedes: None,
        })?)?;
    }
    Ok(ledger)
}

const REPLAY: [(&str, Measured, Measured); 4] = [
    ("shipment-101", (1400.0, 0.66), (1210.0, 0.73)),
    ("shipment-102", (1150.0, 0.74), (1180.0, 0.77)),
    // Cheaper under the proposed cartons -- and unstackable, which the validator catches.
    ("shipment-103", (1600.0, 0.62), (1050.0, 0.81)),
    ("shipment-104", (990.0, 0.69), (940.0, 0.71)),
];
const INVALID: [(&str, &str, &str); 1] = [("shipment-103", "treatment", "unsupported_item")];

/// Re-pack one historical decision under whichever carton set the pin names.
fn replay(
    baseline_pin: &ScenarioVersionPin,
) -> impl Fn(&str, &ScenarioVersionPin) -> Result<OrderEvaluationArtifact, HoldoutError> {
    move |decision_id, version_pin| {
        let name = if version_pin == baseline_pin {
            "baseline"
        } else {
            "treatment"
        };
        let (_, baseline, treatment) = REPLAY
            .iter()
            .find(|(id, _, _)| *id == decision_id)
            .copied()
            .expect("every held-out decision is replayed");
        let measured = if name == "baseline" {
            baseline
        } else {
            treatment
        };
        let run = measured_run(decision_id, Some(measured))?;
        // The request/result pair is what the validator is handed. It deliberately carries no
        // score, so nothing it decides can be influenced by how good the packing looked.
        OrderEvaluationArtifact::new(
            run,
            json!({"decision_id": decision_id}),
            json!({"arm": name}),
        )
    }
}

/// Your own independent check, run over the packing rather than over its score.
fn validator(request: &Value, result: &Value) -> Result<ValidationVerdict, HoldoutError> {
    let codes: Vec<String> = INVALID
        .iter()
        .filter(|(decision_id, arm, _)| {
            request["decision_id"] == *decision_id && result["arm"] == *arm
        })
        .map(|(_, _, code)| (*code).to_owned())
        .collect();
    ValidationVerdict::new(codes.is_empty(), codes)
}

fn main() -> Result<(), Box<dyn Error>> {
    let order_ids: Vec<&str> = MEASURED.iter().map(|(id, _, _)| *id).collect();
    let (baseline_pin, treatment_pin) = (catalog_pin(1)?, catalog_pin(2)?);

    section("1. Two scenarios, compared order by order");

    let baseline = run_scenario("current-cartons", &baseline_pin, &order_ids, arm(false))?;
    let treatment = run_scenario("proposed-cartons", &treatment_pin, &order_ids, arm(true))?;

    for report in compare_scenarios(&baseline, &treatment, &higher_is_better())? {
        match report.winner() {
            Some(winner) => println!("  {}: {winner}", report.profile()),
            None => println!(
                "  {}: no winner — {} are both Pareto-optimal",
                report.profile(),
                report.pareto_optimal().join(" and ")
            ),
        }
    }

    println!();
    println!("  order-3 has no winner because the trade-off is real: the proposed cartons cost");
    println!("  more and pack denser. A blended score would have picked one and hidden that.");
    println!();
    println!("  order-5 names `baseline` as winner for a duller reason — the proposed cartons");
    println!("  produced no answer there, so there was only one candidate to be optimal. That");
    println!("  is not a baseline win, and the next step is careful not to count it as one.");
    println!();

    section("2. A proposal, or an explicit refusal to make one");

    // The paired cohort is four orders out of five, so confidence is 0.8. Ask for more than
    // the evidence supports and you get `None` rather than a proposal with a caveat attached.
    let evidence = |minimum_confidence| Evidence {
        constraints: vec!["no placement the validator would reject".to_owned()],
        rollback_plan: "republish catalog version 1".to_owned(),
        minimum_cohort_size: 4,
        minimum_confidence,
    };
    let propose = |minimum_confidence| {
        propose_recommendation(
            "rec-cartons-2024",
            "adopt the proposed carton set",
            &baseline,
            &treatment,
            &evidence(minimum_confidence),
        )
    };
    let strict = propose(0.9)?;
    let strict = strict
        .as_ref()
        .map_or("None", |proposal| proposal.recommendation_id());
    println!("  minimum_confidence=0.9 -> {strict}");
    println!("  Four of five orders are comparable, so confidence is 0.80 and the bar is not");
    println!("  met. `None` is the whole answer: there is no low-confidence proposal to weigh.");
    println!();

    let recommendation = propose(0.75)?.ok_or("the evidence supports a proposal at 0.75")?;
    println!(
        "  minimum_confidence=0.75 -> {}",
        recommendation.recommendation_id()
    );
    println!(
        "  supported by: {}",
        recommendation.supporting_order_ids().join(", ")
    );
    println!("  confidence:   {:.2}", recommendation.confidence());
    for delta in recommendation.expected_deltas() {
        println!(
            "    {:<12} {:>8.3} -> {:>8.3}",
            delta.metric(),
            delta.baseline_mean(),
            delta.treatment_mean()
        );
    }
    println!();
    println!("  order-5 is absent from the supporting orders. A delta is a paired comparison,");
    println!("  so an order only one arm could pack contributes to neither mean.");
    println!();

    section("3. Replay against history the proposal has never seen");

    let ledger = history()?;
    let holdout = |decision_ids: &[&str], split_at| {
        let replay_of = Replay {
            decision_ids: decision_ids.iter().map(|id| (*id).to_owned()).collect(),
            baseline_pin: baseline_pin.clone(),
            treatment_pin: treatment_pin.clone(),
            higher_is_better: higher_is_better(),
        };
        evaluate_on_history(
            &recommendation,
            &ledger,
            &replay_of,
            replay(&baseline_pin),
            validator,
            split_at,
        )
    };
    let evaluation = holdout(
        &[
            "order-1",
            "order-2",
            "shipment-101",
            "shipment-102",
            "shipment-103",
            "shipment-104",
        ],
        500,
    )?;

    println!("  split_at=500 — required, with no default, because how much history is enough");
    println!("  is a claim about your business that this library cannot make for you.");
    println!();
    println!(
        "  training: {}",
        evaluation.training_decision_ids.join(", ")
    );
    println!("  held out: {}", evaluation.holdout_decision_ids.join(", "));
    println!();
    for decision in &evaluation.decisions {
        let note = if !decision.treatment_codes().is_empty() {
            format!(
                "  (treatment rejected: {})",
                decision.treatment_codes().join(", ")
            )
        } else if !decision.baseline_realised_risk().is_empty() {
            format!(
                "  (baseline actually suffered: {})",
                decision.baseline_realised_risk().join(", ")
            )
        } else {
            String::new()
        };
        println!(
            "    {:<14} {}{note}",
            decision.decision_id(),
            decision.verdict().as_str()
        );
    }
    println!();
    println!(
        "  improved {}, regressed {}, traded off {}, unpackable {}",
        evaluation.improved(),
        evaluation.regressed(),
        evaluation.traded_off(),
        evaluation.unpackable()
    );
    println!();
    println!("  shipment-104's note is negative evidence about the baseline, not a reason the");
    println!("  treatment won. Damage, returns, repacks and operator overrides happened under");
    println!("  the carton that actually shipped, so they are reported against that arm and");
    println!("  never credited to the one that was never tried.");
    println!();
    println!("  shipment-103 is the one to read twice. The proposed cartons packed it for 1050");
    println!("  against 1600 and denser besides — and the independent validator rejected the");
    println!("  placement, so it counts as a regression. There is no cost at which a packing");
    println!("  your validator refuses becomes an improvement; the metrics are discarded, not");
    println!("  discounted.");
    println!();

    section("4. A proposal cannot be scored on its own evidence");

    // Move the split earlier and order-1 -- which the recommendation cites -- lands in the
    // held-out set. That is marking your own homework, so it is refused rather than reported.
    match holdout(&["order-1", "shipment-101"], 50) {
        Err(refusal @ HoldoutError::SupportingEvidenceInHoldout(_)) => {
            println!("  refused: {refusal}")
        }
        other => return Err(format!("expected a refusal, got {other:?}").into()),
    }
    println!();
    println!("  The refusal is the feature. A holdout score is worth exactly as much as the");
    println!("  separation between the evidence that produced the proposal and the evidence");
    println!("  that tests it, and nothing else in the call can enforce that separation.");
    Ok(())
}
