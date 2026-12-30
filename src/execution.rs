//! An execution plan derived from an already validated packing result.
//!
//! `docs/EXECUTION-PLAN.md` is the contract. A packing result answers *what goes where*; an
//! operator needs *what to do first, and why this carton*. This module turns the first into
//! the second and is built so that it cannot do anything else: it calls no solver, holds no
//! registry and reads no clock, so the same request and result yield the same plan forever.
//!
//! ```
//! let result = r#"{"status":"feasible","objective":"default","score":[0,1],
//!   "containers":[],"unpacked_items":[],"alternatives":[]}"#;
//! let plan = packvium_core::execution::build_plan_json(result, "{}").unwrap();
//! assert!(plan.contains("\"format\":\"packvium-execution-plan/v1\""));
//! ```
//!
//! Held to byte-identical output with `packvium.execution` and `Packvium\Execution\Plan`, and
//! written in the RFC 8785 canonical form the operational artifact shares. Until 1.3.0 this
//! was `serde_json`'s compact writer: the same bytes for every golden plan, but not for a key
//! outside the Basic Multilingual Plane or an integral float, where the adapters disagreed.
//!
//! Two rules do the work, and both are about not quietly becoming a decision-maker.
//! Authoritative solver facts and human text are separated in the *output* under `facts`
//! and `presentation`, and every presentation string names the fields it came from. A
//! placement is referenced by what the cross-language contract promises -- container index,
//! `item_type`, `orientation` and `position.*.ticks` -- and never by `item_id`, which
//! `conformance/canonical.py` drops as "an instance count rather than a semantic property".

use serde_json::{Map, Value, json};

use crate::{canonical_json, value_text};

/// The plan's own format tag. Not the packing schema's version, and it does not move with
/// it: a result can gain fields without changing what a plan says.
pub const FORMAT: &str = "packvium-execution-plan/v1";

/// What a `score` index means is a property of the request's objective, which this adapter
/// does not know. Naming an index it cannot explain would be inventing meaning.
pub const UNNAMED_AXIS: &str = "unnamed objective axis";

/// The adapter was handed something it cannot describe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionPlanError(pub String);

impl std::fmt::Display for ExecutionPlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ExecutionPlanError {}

type PlanResult<T> = Result<T, ExecutionPlanError>;

fn fail<T>(message: impl Into<String>) -> PlanResult<T> {
    Err(ExecutionPlanError(message.into()))
}

/// The refusal every engine gives for a field the reference is built from, named by its path
/// inside the placement, so a null axis and a missing tick each name the field that is wrong.
fn missing(path: &str) -> ExecutionPlanError {
    ExecutionPlanError(format!(
        "placement is missing a field the reference is built from: '{path}'"
    ))
}

/// `holder[key]`, refused when absent. O(1) expected.
fn field<'a>(holder: &'a Map<String, Value>, key: &str, path: &str) -> PlanResult<&'a Value> {
    holder.get(key).ok_or_else(|| missing(path))
}

/// `value` when it is a JSON object; a null or any other value is missing. O(1).
fn object<'a>(value: &'a Value, path: &str) -> PlanResult<&'a Map<String, Value>> {
    value.as_object().ok_or_else(|| missing(path))
}

/// A score entry or a coordinate in ticks, refused unless it is an exact integer. The reader
/// keeps a literal with a fraction or an exponent a float; a whole one (`12.0`) is that
/// integer, because JavaScript cannot tell the two apart once the text is parsed. A
/// refused value is spelled as the reference's `str()` spells it. O(1).
fn exact_integer(value: &Value, what: &str) -> PlanResult<i64> {
    // `as_i64` is `None` for a float, a boolean, a string and a null alike.
    value
        .as_i64()
        .or_else(|| canonical_json::json_integer(value))
        .map_or_else(|| not_an_exact_integer(value, what), Ok)
}

fn not_an_exact_integer<T>(value: &Value, what: &str) -> PlanResult<T> {
    fail(format!(
        "{what} must be an exact integer, got {}",
        value_text::repr(&Value::String(value_text::text(value)))
    ))
}

/// A result's or an alternative's score: absent or null reads as empty, a list as its exact
/// integers, and anything else is refused rather than read as empty. O(n) in the entries.
fn scores(value: Option<&Value>) -> PlanResult<Vec<i64>> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(entries)) => entries
            .iter()
            .map(|entry| exact_integer(entry, "score"))
            .collect(),
        Some(_) => fail("score must be a list of exact integers"),
    }
}

/// A reference two languages agree on, for one placement in one container. Checked in the
/// reference's order: the placement, `position`, `item_type`, `orientation`, then each axis
/// and its `ticks`, so a placement broken twice is refused for the same field in every engine.
pub(crate) fn placement_reference(container_index: usize, placement: &Value) -> PlanResult<Value> {
    let placement = object(placement, "placement")?;
    let position = object(field(placement, "position", "position")?, "position")?;
    let item_type = field(placement, "item_type", "item_type")?;
    let orientation = field(placement, "orientation", "orientation")?;
    let mut ticks = Map::new();
    for axis in ["x", "y", "z"] {
        let path = format!("position.{axis}");
        let holder = object(field(position, axis, &path)?, &path)?;
        let path = format!("{path}.ticks");
        // `ticks` is the exact integer; `value`, which the same `exactScalar` also carries, is
        // a rendering, and a reference built on it would depend on how a number was printed.
        let number = exact_integer(field(holder, "ticks", &path)?, &path)?;
        ticks.insert(axis.to_string(), json!(number));
    }
    Ok(json!({
        "container_index": container_index,
        "item_type": item_type.clone(),
        "orientation": orientation.clone(),
        "position_ticks": Value::Object(ticks),
    }))
}

/// Whether a plan's placement references copy the result's `placement_id` (1.10). The
/// operational artifact v1 is closed, so the plan it embeds omits them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlacementIds {
    Copied,
    Omitted,
}

/// `placement_reference` plus the result placement's `placement_id` (1.10), copied rather
/// than derived, when the result carries one. A canonical projection (a golden) has no ids,
/// so its plan keeps the bytes it always had.
fn step_reference(
    container_index: usize,
    placement: &Value,
    ids: PlacementIds,
) -> PlanResult<Value> {
    let mut reference = placement_reference(container_index, placement)?;
    let identifier = match (ids, placement.get("placement_id")) {
        (PlacementIds::Omitted, _) | (_, None) => return Ok(reference),
        (PlacementIds::Copied, Some(identifier)) => identifier,
    };
    if identifier.as_str().is_none_or(str::is_empty) {
        return fail(format!(
            "placement_id {} is not a non-empty string",
            value_text::repr(identifier)
        ));
    }
    reference["placement_id"] = identifier.clone();
    Ok(reference)
}

/// The operator sequence for one container, or an honest absence of one.
///
/// The engines compute a loading order from geometry this adapter never sees, so it is
/// injected. Falling back to the order placements happen to appear in would present an
/// artifact of how the solver walked its candidates as a safe order to lift boxes in.
fn steps(
    container_index: usize,
    placements: &[Value],
    loading_order: Option<&[i64]>,
    ids: PlacementIds,
) -> PlanResult<(String, Vec<Value>)> {
    let Some(order) = loading_order else {
        let mut listed = Vec::with_capacity(placements.len());
        for placement in placements {
            listed.push(json!({"placement": step_reference(container_index, placement, ids)?}));
        }
        return Ok(("unavailable".to_string(), listed));
    };
    let mut sorted: Vec<i64> = order.to_vec();
    sorted.sort_unstable();
    let expected: Vec<i64> = (0..placements.len() as i64).collect();
    if sorted != expected {
        return Err(not_a_permutation(container_index, placements.len()));
    }
    let mut ordered = Vec::with_capacity(order.len());
    for (step, index) in order.iter().enumerate() {
        ordered.push(json!({
            "sequence": step + 1,
            "placement": step_reference(container_index, &placements[*index as usize], ids)?,
        }));
    }
    Ok(("loading".to_string(), ordered))
}

/// An injected order as indices. An entry that is not an integer is refused rather than
/// dropped: dropping it could turn `[0, "1"]` into a permutation of one placement.
fn loading_order(
    container_index: usize,
    value: &Value,
    placement_count: usize,
) -> PlanResult<Vec<i64>> {
    value
        .as_array()
        .and_then(|entries| {
            entries
                .iter()
                .map(Value::as_i64)
                .collect::<Option<Vec<i64>>>()
        })
        .ok_or_else(|| not_a_permutation(container_index, placement_count))
}

fn not_a_permutation(container_index: usize, placement_count: usize) -> ExecutionPlanError {
    ExecutionPlanError(format!(
        "loading order for container {container_index} is not a permutation of its {placement_count} placements"
    ))
}

/// The first index at which two score vectors differ, and by how much.
///
/// Never a blended number. The portfolio compared these lexicographically, so the first
/// differing index *is* the decision; weighting the vector would replace a decision that
/// was made with one that was not.
fn first_difference(winner: &[i64], loser: &[i64]) -> PlanResult<Value> {
    for (index, (chosen, other)) in winner.iter().zip(loser).enumerate() {
        if chosen != other {
            let difference = i128::from(*other) - i128::from(*chosen);
            // Beyond i64 a difference is beyond 2^53 - 1 as well, and the writer refuses it.
            let held = i64::try_from(difference).unwrap_or(if difference < 0 {
                i64::MIN
            } else {
                i64::MAX
            });
            return Ok(json!({
                "index": index,
                "winner": chosen,
                "alternative": other,
                "difference": held,
            }));
        }
    }
    if winner.len() != loser.len() {
        return fail("score vectors of different length cannot be compared lexicographically");
    }
    Ok(Value::Null)
}

fn alternative(index: usize, winner_score: &[i64], value: &Value) -> PlanResult<Value> {
    let score = scores(value.get("score"))?;
    let difference = first_difference(winner_score, &score)?;
    let summary = if difference.is_null() {
        "This option scored identically to the chosen one on every objective axis; \
         the score does not record why one was taken."
            .to_string()
    } else {
        format!(
            "This option differs first at objective axis {} ({UNNAMED_AXIS}): chosen {}, this {}.",
            difference["index"],
            value_text::text(&difference["winner"]),
            value_text::text(&difference["alternative"])
        )
    };
    Ok(json!({
        "facts": {
            "alternative_index": index,
            "score": score,
            "status": value.get("status").cloned().unwrap_or(Value::Null),
            "first_difference": difference,
        },
        // Deliberately not "it lost because it is taller". The solver recorded a score, not
        // a cause; naming a cause would be a claim nothing in the result supports.
        "presentation": {
            "summary": summary,
            "cites": ["score", "alternatives[].score"],
        },
    }))
}

/// Derive the execution plan for one validated result.
///
/// `result_json` is a packing result document; `loading_orders_json` maps a container index,
/// as a decimal string key, to the engine-computed order its placements load in. Both are
/// strings for the same reason the commerce entry points take one: this is the shape the
/// conformance harness can drive over a pipe.
pub fn build_plan_json(result_json: &str, loading_orders_json: &str) -> PlanResult<String> {
    // Read exactly, not with `serde_json`'s best-effort float parser: a float read one ULP
    // off is written back as different digits.
    let result = match canonical_json::parse(result_json) {
        Ok(value) => value,
        Err(error) => return fail(format!("result is not valid JSON: {}", error.message)),
    };
    let orders = match canonical_json::parse(loading_orders_json) {
        Ok(value) => value,
        Err(error) => {
            return fail(format!(
                "loading orders are not valid JSON: {}",
                error.message
            ));
        }
    };
    let plan = build_plan(&result, &orders, PlacementIds::Copied)?;
    canonical_json::to_canonical_string(&plan).or_else(|error| {
        fail(format!(
            "the plan has no canonical spelling: {}",
            error.message
        ))
    })
}

/// The plan for one parsed result; the operational artifact wraps exactly this.
///
/// O(P + U + A·S) for P placements, U unplaced items and A alternatives of S score terms, plus
/// O(L log L) to check a loading order of length L is a permutation.
pub(crate) fn build_plan(result: &Value, orders: &Value, ids: PlacementIds) -> PlanResult<Value> {
    if result.get("status").is_none_or(Value::is_null) {
        return fail("a result without a status is not a validated result");
    }

    let empty = Vec::new();
    let containers = result
        .get("containers")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let winner_score = scores(result.get("score"))?;

    let mut plan_containers = Vec::with_capacity(containers.len());
    for (index, container) in containers.iter().enumerate() {
        let placements = container
            .get("placements")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let order = match orders.get(index.to_string()) {
            // An explicit null is no order, as a missing entry is.
            None | Some(Value::Null) => None,
            Some(value) => Some(loading_order(index, value, placements.len())?),
        };
        let (kind, listed) = steps(index, placements, order.as_deref(), ids)?;
        plan_containers.push(json!({
            "container_index": index,
            "facts": {
                "container_type": container.get("container_type").cloned().unwrap_or(Value::Null),
                "placement_count": placements.len(),
                "volume_utilization": container.get("volume_utilization").cloned().unwrap_or(Value::Null),
            },
            "order": kind,
            "steps": listed,
        }));
    }

    let mut unplaced = Vec::new();
    for item in result
        .get("unpacked_items")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
    {
        let level = item.pointer("/proof/level").cloned().unwrap_or(Value::Null);
        let reason = item.get("reason").cloned().unwrap_or(Value::Null);
        let details = match item.get("details") {
            None | Some(Value::Null) => json!([]),
            Some(details) => details.clone(),
        };
        // Spelled as the reference interpolates them, so a missing reason reads `None` in
        // every engine instead of vanishing in one.
        let summary = format!(
            "Not packed: {} ({}).",
            value_text::text(&reason),
            value_text::text(&level)
        );
        unplaced.push(json!({
            "facts": {
                "item_type": item.get("item_type").cloned().unwrap_or(Value::Null),
                "reason": reason,
                // Carried through unchanged. Softening `observed` into "could not fit"
                // would turn an honest limit into a false certainty.
                "proof_level": level,
                "details": details,
            },
            "presentation": {
                "summary": summary,
                "cites": ["unpacked_items[].reason", "unpacked_items[].proof.level"],
            },
        }));
    }

    let mut alternatives = Vec::new();
    for (index, value) in result
        .get("alternatives")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
        .iter()
        .enumerate()
    {
        alternatives.push(alternative(index, &winner_score, value)?);
    }

    let plan = json!({
        "format": FORMAT,
        "objective": result.get("objective").cloned().unwrap_or(Value::Null),
        "facts": {
            "status": result["status"].clone(),
            "score": winner_score,
            "feasibility": result.get("feasibility").cloned().unwrap_or(Value::Null),
            "optimality": result.get("optimality").cloned().unwrap_or(Value::Null),
            "container_count": containers.len(),
        },
        "containers": plan_containers,
        // Often empty, and not for one reason. Four produce an empty list: the `fast`
        // profile runs a single solver, stops the start loop once the grid lattice
        // packs everything, only one start completed, or `alternatives: 1` -- the cap
        // counts the winner. Measured over the corpus, 165 of 399 requests do carry one,
        // so this is not the rare case an earlier draft of this comment claimed.
        // An empty list is well-formed and is never an error.
        "alternatives": alternatives,
        "unplaced": unplaced,
    });
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar(ticks: i64) -> String {
        format!(
            r#"{{"ticks":{ticks},"value":"{}","unit":"mm"}}"#,
            ticks / 16000
        )
    }

    fn placement(item_type: &str, x: i64) -> String {
        format!(
            r#"{{"item_id":"{item_type}#{x}","item_type":"{item_type}","orientation":"LWH",
               "position":{{"x":{},"y":{},"z":{}}},
               "dimensions":{{"length":{},"width":{},"height":{}}},
               "support_ratio":1.0,"top_load":0}}"#,
            scalar(x),
            scalar(0),
            scalar(0),
            scalar(1600000),
            scalar(1600000),
            scalar(1600000),
        )
    }

    fn result() -> String {
        format!(
            r#"{{"status":"feasible","objective":"default","score":[0,1,0,0,1000000],
               "feasibility":{{"code":"feasible"}},"optimality":{{"code":"not_proven"}},
               "containers":[{{"id":"box#1","container_type":"box","volume_utilization":0.5,
                 "placements":[{},{}]}}],
               "unpacked_items":[],"alternatives":[]}}"#,
            placement("cube", 0),
            placement("cube", 1600000),
        )
    }

    fn plan(orders: &str) -> Value {
        serde_json::from_str(&build_plan_json(&result(), orders).unwrap()).unwrap()
    }

    #[test]
    fn without_an_injected_order_the_plan_says_so() {
        let plan = plan("{}");
        let container = &plan["containers"][0];
        assert_eq!(container["order"], "unavailable");
        // Every placement is still listed; no step numbers, because array position is an
        // artifact of candidate iteration.
        assert_eq!(container["steps"].as_array().unwrap().len(), 2);
        assert!(container["steps"][0].get("sequence").is_none());
    }

    #[test]
    fn an_injected_order_is_used_verbatim() {
        let plan = plan(r#"{"0":[1,0]}"#);
        let container = &plan["containers"][0];
        assert_eq!(container["order"], "loading");
        assert_eq!(container["steps"][0]["sequence"], 1);
        // Step 1 is the placement the caller put first, not the one the result listed first.
        assert_eq!(
            container["steps"][0]["placement"]["position_ticks"]["x"],
            1600000
        );
    }

    #[test]
    fn an_order_that_is_not_a_permutation_is_refused() {
        let error = build_plan_json(&result(), r#"{"0":[0,0]}"#).unwrap_err();
        assert!(error.0.contains("permutation"), "{}", error.0);
    }

    #[test]
    fn the_placement_reference_does_not_use_item_id() {
        let placement: Value = serde_json::from_str(&placement("cube", 0)).unwrap();
        let reference = placement_reference(0, &placement).unwrap();
        assert!(reference.get("item_id").is_none());
        let keys: Vec<&String> = reference.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "container_index",
                "item_type",
                "orientation",
                "position_ticks"
            ]
        );
    }

    #[test]
    fn the_placement_reference_reads_ticks_and_not_the_rendered_value() {
        let mut placement: Value = serde_json::from_str(&placement("cube", 12345)).unwrap();
        placement["position"]["x"]["value"] = json!("wrong");
        let reference = placement_reference(0, &placement).unwrap();
        assert_eq!(reference["position_ticks"]["x"], 12345);
    }

    #[test]
    fn a_placement_it_cannot_reference_is_refused() {
        let mut placement: Value = serde_json::from_str(&placement("cube", 0)).unwrap();
        placement.as_object_mut().unwrap().remove("orientation");
        let error = placement_reference(0, &placement).unwrap_err();
        assert!(error.0.contains("missing a field"), "{}", error.0);
    }

    #[test]
    fn the_loss_is_the_first_differing_index_and_never_a_blend() {
        let with_alternative = result().replace(
            r#""alternatives":[]"#,
            r#""alternatives":[{"status":"feasible","score":[0,2,0,0,900000]}]"#,
        );
        let plan: Value =
            serde_json::from_str(&build_plan_json(&with_alternative, "{}").unwrap()).unwrap();
        let facts = &plan["alternatives"][0]["facts"];
        assert_eq!(facts["first_difference"]["index"], 1);
        assert_eq!(facts["first_difference"]["difference"], 1);
        assert!(facts.get("total").is_none() && facts.get("weighted").is_none());
    }

    #[test]
    fn the_sentence_names_an_axis_and_claims_no_cause() {
        let with_alternative = result().replace(
            r#""alternatives":[]"#,
            r#""alternatives":[{"status":"feasible","score":[0,2,0,0,900000]}]"#,
        );
        let plan: Value =
            serde_json::from_str(&build_plan_json(&with_alternative, "{}").unwrap()).unwrap();
        let summary = plan["alternatives"][0]["presentation"]["summary"]
            .as_str()
            .unwrap();
        assert!(summary.contains("axis 1"), "{summary}");
        for causal in ["because", "due to", "caused"] {
            assert!(!summary.to_lowercase().contains(causal), "{summary}");
        }
    }

    #[test]
    fn score_vectors_of_different_length_are_refused() {
        let with_alternative = result().replace(
            r#""alternatives":[]"#,
            r#""alternatives":[{"score":[0,1]}]"#,
        );
        let error = build_plan_json(&with_alternative, "{}").unwrap_err();
        assert!(error.0.contains("different length"), "{}", error.0);
    }

    #[test]
    fn an_unpacked_item_keeps_its_proof_level_unsoftened() {
        let with_unpacked = result().replace(
            r#""unpacked_items":[]"#,
            r#""unpacked_items":[{"item_id":"ladder#1","item_type":"ladder",
               "reason":"no_container_fits","details":["too long"],
               "proof":{"level":"observed","observations":[{"code":"too_long"}]}}]"#,
        );
        let plan: Value =
            serde_json::from_str(&build_plan_json(&with_unpacked, "{}").unwrap()).unwrap();
        assert_eq!(plan["unplaced"][0]["facts"]["proof_level"], "observed");
        // The level appears in the sentence too: a reader must not be told "cannot fit"
        // when the engine only observed that it did not.
        let summary = plan["unplaced"][0]["presentation"]["summary"]
            .as_str()
            .unwrap();
        assert!(summary.contains("observed"), "{summary}");
    }

    #[test]
    fn a_result_without_a_status_is_not_a_validated_result() {
        let error = build_plan_json(r#"{"containers":[]}"#, "{}").unwrap_err();
        assert!(error.0.contains("validated result"), "{}", error.0);
    }

    #[test]
    fn the_same_input_produces_the_same_bytes() {
        assert_eq!(
            build_plan_json(&result(), "{}"),
            build_plan_json(&result(), "{}")
        );
        // RFC 8785: keys sorted by UTF-16 code unit, no whitespace.
        let plan = build_plan_json(&result(), "{}").unwrap();
        assert!(plan.starts_with(r#"{"alternatives":"#), "{plan}");
        assert!(!plan.contains(", "), "{plan}");
    }

    #[test]
    fn the_plan_is_written_in_rfc_8785_canonical_form() {
        let spelled = result()
            .replace(r#""volume_utilization":0.5"#, r#""volume_utilization":1.0"#)
            .replace(r#""objective":"default""#, "\"objective\":\"a\u{2028}b\"");
        let plan = build_plan_json(&spelled, "{}").unwrap();
        assert!(plan.contains(r#""volume_utilization":1}"#), "{plan}");
        assert!(plan.contains("\"objective\":\"a\u{2028}b\""), "{plan}");
    }

    /// The result with `score` spelled as `score` (JSON text), refused with its message.
    fn refused_for_score(score: &str) -> String {
        let spelled = result().replace(
            r#""score":[0,1,0,0,1000000]"#,
            &format!(r#""score":{score}"#),
        );
        build_plan_json(&spelled, "{}").unwrap_err().0
    }

    #[test]
    fn a_score_that_is_not_a_list_is_refused_rather_than_read_as_empty() {
        for score in [r#""12""#, "5", r#"{"a":1}"#, "true"] {
            assert_eq!(
                refused_for_score(score),
                "score must be a list of exact integers",
                "{score}"
            );
        }
    }

    #[test]
    fn a_score_term_that_is_not_an_exact_integer_is_refused_as_the_reference_spells_it() {
        // Python's `str()` of the term, quoted: a float past the exact range is still a float.
        for (score, got) in [
            ("[0,1,0,1.5,1000000]", "'1.5'"),
            ("[0,1,0,0,9007199254740992.0]", "'9007199254740992.0'"),
            ("[0,1,0,0,1e16]", "'1e+16'"),
            ("[true,1,0,0,1000000]", "'True'"),
            ("[0,false,0,0,1000000]", "'False'"),
            (r#"[0,"1",0,0,1000000]"#, "'1'"),
            ("[0,null,0,0,1000000]", "'None'"),
            (r#"[0,"it's",0,0,1000000]"#, r#""it's""#),
        ] {
            assert_eq!(
                refused_for_score(score),
                format!("score must be an exact integer, got {got}"),
                "{score}"
            );
        }
    }

    #[test]
    fn a_null_score_reads_as_empty_and_an_alternative_score_is_checked_too() {
        let plan: Value = serde_json::from_str(
            &build_plan_json(
                &result().replace(r#""score":[0,1,0,0,1000000]"#, r#""score":null"#),
                "{}",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(plan["facts"]["score"], json!([]));
        let with_alternative = result().replace(
            r#""alternatives":[]"#,
            r#""alternatives":[{"score":[0,"x",0,0,1000000]}]"#,
        );
        let error = build_plan_json(&with_alternative, "{}").unwrap_err();
        assert_eq!(error.0, "score must be an exact integer, got 'x'");
    }

    #[test]
    fn a_difference_beyond_i64_is_held_at_its_bound_for_the_writer_to_refuse() {
        let below = first_difference(&[i64::MAX], &[i64::MIN]).unwrap();
        assert_eq!(below["difference"], json!(i64::MIN));
        let above = first_difference(&[i64::MIN], &[i64::MAX]).unwrap();
        assert_eq!(above["difference"], json!(i64::MAX));
    }

    #[test]
    fn a_result_whose_status_is_null_is_not_a_validated_result() {
        let error = build_plan_json(r#"{"status":null,"containers":[]}"#, "{}").unwrap_err();
        assert!(error.0.contains("validated result"), "{}", error.0);
    }

    #[test]
    fn a_null_order_is_no_order_and_a_non_integer_entry_is_refused() {
        assert_eq!(
            plan(r#"{"0":null}"#)["containers"][0]["order"],
            "unavailable"
        );
        let error = build_plan_json(&result(), r#"{"0":[1,"0"]}"#).unwrap_err();
        assert!(error.0.contains("permutation"), "{}", error.0);
    }

    #[test]
    fn an_unpacked_item_without_a_reason_is_summarised_as_the_reference_writes_it() {
        let with_unpacked = result().replace(
            r#""unpacked_items":[]"#,
            r#""unpacked_items":[{"item_type":"ladder","details":null}]"#,
        );
        let plan: Value =
            serde_json::from_str(&build_plan_json(&with_unpacked, "{}").unwrap()).unwrap();
        let unplaced = &plan["unplaced"][0];
        assert_eq!(
            unplaced["presentation"]["summary"],
            "Not packed: None (None)."
        );
        assert_eq!(unplaced["facts"]["details"], json!([]));
    }

    #[test]
    fn the_error_prints_its_own_message() {
        let error = ExecutionPlanError("a placement must be an object".to_string());
        assert_eq!(error.to_string(), "a placement must be an object");
    }

    #[test]
    fn a_placement_that_is_not_an_object_is_refused() {
        let error = placement_reference(0, &json!("cube")).unwrap_err();
        assert_eq!(
            error.0,
            "placement is missing a field the reference is built from: 'placement'"
        );
    }

    #[test]
    fn each_malformed_placement_is_refused_for_the_field_the_reference_names() {
        let missing = |path: &str| {
            format!("placement is missing a field the reference is built from: '{path}'")
        };
        let ticks = |got: &str| format!("position.x.ticks must be an exact integer, got {got}");
        for (pointer, value, message) in [
            ("/position/x/ticks", Some(json!(12.7)), ticks("'12.7'")),
            (
                "/position/x/ticks",
                Some(json!(9007199254740992.0)),
                ticks("'9007199254740992.0'"),
            ),
            ("/position/x/ticks", Some(json!("12")), ticks("'12'")),
            ("/position/x/ticks", Some(json!(true)), ticks("'True'")),
            ("/position/x/ticks", Some(Value::Null), ticks("'None'")),
            ("/position/x/ticks", None, missing("position.x.ticks")),
            ("/position/y", Some(Value::Null), missing("position.y")),
            ("/position/y", Some(json!([0])), missing("position.y")),
            ("/position/z", None, missing("position.z")),
            ("/position", Some(Value::Null), missing("position")),
            ("/item_type", None, missing("item_type")),
            ("/orientation", None, missing("orientation")),
        ] {
            let mut placement: Value = serde_json::from_str(&placement("cube", 0)).unwrap();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            let holder = placement
                .pointer_mut(parent)
                .and_then(Value::as_object_mut)
                .unwrap();
            match value {
                Some(value) => holder.insert(key.to_string(), value),
                None => holder.remove(key),
            };
            let error = placement_reference(0, &placement).unwrap_err();
            assert_eq!(error.0, message, "{pointer}");
        }
    }

    #[test]
    fn a_placement_broken_twice_is_refused_for_the_field_the_reference_checks_first() {
        // `position` before `item_type`, and each axis before the next one's.
        let mut placement: Value = serde_json::from_str(&placement("cube", 0)).unwrap();
        let object = placement.as_object_mut().unwrap();
        object.remove("item_type");
        object.insert("position".to_string(), Value::Null);
        let error = placement_reference(0, &placement).unwrap_err();
        assert!(error.0.ends_with("'position'"), "{}", error.0);
    }

    #[test]
    fn a_placement_without_exact_ticks_is_refused_and_the_path_is_named() {
        let mut placement: Value = serde_json::from_str(&placement("cube", 0)).unwrap();
        placement["position"]["x"]
            .as_object_mut()
            .unwrap()
            .remove("ticks");
        let error = placement_reference(0, &placement).unwrap_err();
        assert!(error.0.contains("position.x.ticks"), "{}", error.0);
    }

    #[test]
    fn an_alternative_with_the_same_score_says_so_and_has_no_first_difference() {
        let with_alternative = result().replace(
            r#""alternatives":[]"#,
            r#""alternatives":[{"status":"feasible","score":[0,1,0,0,1000000]}]"#,
        );
        let plan: Value =
            serde_json::from_str(&build_plan_json(&with_alternative, "{}").unwrap()).unwrap();
        let alternative = &plan["alternatives"][0];
        assert_eq!(alternative["facts"]["first_difference"], Value::Null);
        let summary = alternative["presentation"]["summary"].as_str().unwrap();
        assert!(summary.contains("scored identically"), "{summary}");
    }

    #[test]
    fn text_that_is_not_json_is_refused_for_either_input() {
        let error = build_plan_json("{", "{}").unwrap_err();
        assert!(error.0.contains("result is not valid JSON"), "{}", error.0);
        let error = build_plan_json(&result(), "{").unwrap_err();
        assert!(
            error.0.contains("loading orders are not valid JSON"),
            "{}",
            error.0
        );
    }

    #[test]
    fn a_plan_with_a_number_no_engine_holds_exactly_is_refused() {
        let beyond = result().replace(
            r#""score":[0,1,0,0,1000000]"#,
            r#""score":[0,1,0,0,9007199254740993]"#,
        );
        let error = build_plan_json(&beyond, "{}").unwrap_err();
        assert!(error.0.contains("no canonical spelling"), "{}", error.0);
    }
}
