//! Serialization: the request as JSON text, the result as JSON text, and runners-up.
//!
//!     cargo run --example serialization
//!
//! Everything the engine can do is reachable through one JSON document, and that document
//! is the contract every Packvium engine reads: Python, PHP, JavaScript and this one. So a
//! request that arrives over HTTP, sits in a queue or is saved for later needs no mapping
//! layer: hand the text to `pack_json` and store the text it returns.
//!
//! The typed `pack_request` is the same solve without the text; nested.rs uses it. This
//! example uses the text form throughout, then shows `alternatives`, and ends with exactly
//! what is and is not refused.

use packvium_core::{PackError, pack_json};
use serde_json::Value;

/// As it might arrive in an HTTP body. Lengths and weights are decimal strings, so nothing
/// is lost to floating point on the way in or out.
const BODY: &str = r#"{
  "units": {"length": "mm"},
  "configuration": {
    "solver_profile": "quality",
    "alternatives": 3,
    "effort_budget": {"max_candidates_evaluated": 200000},
    "time_limit_ms": 60000
  },
  "items": [
    {"id": "lamp", "quantity": 3, "weight": "2 kg",
     "dimensions": {"length": "200", "width": "200", "height": "300"}},
    {"id": "book", "quantity": 6, "weight": "500 g",
     "dimensions": {"length": "210", "width": "140", "height": "30"}}
  ],
  "containers": [
    {"id": "small", "cost_minor": 300,
     "inner_dimensions": {"length": "400", "width": "300", "height": "300"}},
    {"id": "large", "cost_minor": 550,
     "inner_dimensions": {"length": "600", "width": "400", "height": "350"}}
  ]
}"#;

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn score(packing: &Value) -> String {
    let parts: Vec<String> = list(&packing["score"])
        .iter()
        .map(Value::to_string)
        .collect();
    format!("[{}]", parts.join(", "))
}

/// The text with every `duration_ms` number written as `0`. It is the run's wall clock, the
/// one number in a result that differs between two identical solves, so counting its
/// digits would make the length below a fact about the host.
fn without_durations(json: &str) -> String {
    const KEY: &str = "\"duration_ms\":";
    let mut out = String::with_capacity(json.len());
    let mut rest = json;
    while let Some(found) = rest.find(KEY) {
        let after = found + KEY.len();
        out.push_str(&rest[..after]);
        let tail = rest[after..].trim_start();
        let digits = tail.len() - tail.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        out.push('0');
        rest = &tail[digits..];
    }
    out.push_str(rest);
    out
}

/// The body with one edit applied, as text again.
fn variant(edit: impl FnOnce(&mut Value)) -> Result<String, serde_json::Error> {
    let mut request: Value = serde_json::from_str(BODY)?;
    edit(&mut request);
    Ok(request.to_string())
}

fn section(title: &str) {
    let rule = "=".repeat(78);
    println!("\n{rule}\n{title}\n{rule}");
}

fn json_in_json_out(packed: &str, result: &Value) {
    section("1. JSON in, JSON out");

    println!("  request  {} characters of text", BODY.len());
    println!(
        "  result   {} characters of text",
        without_durations(packed).len()
    );
    println!("  status   {}", text(&result["status"]));
    println!(
        "  score    {}  <- exact integers, compared left to right",
        score(result)
    );
    let opened: Vec<&str> = list(&result["containers"])
        .iter()
        .map(|container| text(&container["id"]))
        .collect();
    println!("  opened   {}", opened.join(", "));

    // Every measurement comes back in three forms: exact integer ticks, a decimal string
    // for people, and its unit. Keep `ticks` for arithmetic; show `value`.
    let first = &result["containers"][0]["placements"][0];
    println!("\n  one coordinate: {}", first["position"]["x"]);
}

fn alternatives(result: &Value) {
    section("2. alternatives: runners-up, already scored and validated");

    // The count includes the winner, so 3 asks for at most two runners-up. They come from
    // the portfolio's other starts, which is why this request asks for the `quality`
    // profile: a single-start profile has nothing else to rank. An empty list is normal.
    let runners_up = list(&result["alternatives"]);
    println!(
        "  asked for 3, got the winner and {} runner(s)-up",
        runners_up.len()
    );
    for (index, packing) in std::iter::once(result).chain(runners_up).enumerate() {
        let opened: Vec<&str> = list(&packing["containers"])
            .iter()
            .map(|container| text(&container["container_type"]))
            .collect();
        let label = if index == 0 {
            "winner".to_owned()
        } else {
            format!("#{index:<5}")
        };
        println!(
            "  {label}  score {}  {}",
            score(packing),
            opened.join(" + ")
        );
    }
    println!("\n  No runner-up scores better than the winner. Two can share a cost and still be");
    println!("  different arrangements. The list is this engine's own: another engine may");
    println!("  return different runners-up, or none, for the same request.");
}

fn refusals() -> Result<(), Box<dyn std::error::Error>> {
    section("3. What is refused, and what is not");

    // A key the engine does not recognise on an item is ignored. Misspell `keep_upright`
    // and the lamp may be laid on its side; nothing is refused. Check keys yourself if
    // typos in item fields matter.
    let typo: Value = serde_json::from_str(&pack_json(&variant(|request| {
        request["items"][0]["keep_uprght"] = Value::Bool(true);
    })?)?)?;
    println!(
        "  misspelled item field   -> {}; the misspelling was never read",
        text(&typo["status"])
    );

    // An unknown value where the engine has to choose a behaviour is refused.
    match pack_json(&variant(|request| {
        request["configuration"]["objective"] = Value::from("cheapest");
    })?) {
        Err(PackError::InvalidRequest(error)) => {
            println!("  unknown objective       -> {}: {error}", error.reason());
        }
        other => println!("  unknown objective       -> unexpected: {other:?}"),
    }

    // A field or combination this engine has not implemented is refused by name, so a
    // request written for a newer engine fails loudly instead of being half-honoured.
    match pack_json(&variant(|request| {
        let container = &mut request["containers"][0];
        container["pallet_overhang_limit"] = serde_json::json!({"length": "50", "width": "50"});
        container["axles"] = serde_json::json!([{"position": "0"}, {"position": "100"}]);
    })?) {
        Err(error @ PackError::UnsupportedFeature(_)) => {
            println!("  not implemented yet     -> {}", error.code());
            println!("                             {error}");
        }
        other => println!("  not implemented yet     -> unexpected: {other:?}"),
    }

    // And text that is not JSON at all never reaches the engine.
    if let Err(error) = pack_json("{\"items\": [") {
        println!("  not JSON                -> {}", error.code());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let packed = pack_json(BODY)?;
    let result: Value = serde_json::from_str(&packed)?;
    json_in_json_out(&packed, &result);
    alternatives(&result);
    refusals()
}
