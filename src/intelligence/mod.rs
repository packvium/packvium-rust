//! The decision layer above the packer: whether a change is an improvement before it is
//! published (`docs/INTELLIGENCE-API.md`).
//!
//! Six modules, each depending only on the ones before it:
//!
//! | Module | What it holds |
//! | --- | --- |
//! | [`pareto`] | dominance and a per-profile Pareto report, never a blended score |
//! | [`simulation`] | version-pinned scenarios over an order corpus, compared order by order |
//! | [`recommendations`] | a proposal from paired evidence, and the explicit approval that publishes it |
//! | [`outcomes`] | an append-only ledger of what actually happened to each shipment |
//! | [`holdout`] | replaying a recommendation against history it was not derived from |
//! | [`revision_outcomes`] | a plan revision's recorded exceptions as ledger events |
//!
//! None of them reads a clock or the network, and none packs anything itself: packing and
//! validation reach them through caller-supplied closures, so the same inputs replay to the
//! same answer. Every message a refusal carries is the Python reference's, spelled with
//! Python's `repr` where the reference quotes a value. `examples/intelligence.rs` walks
//! through the first five.

pub mod holdout;
pub mod outcomes;
pub mod pareto;
pub mod recommendations;
pub mod revision_outcomes;
pub mod simulation;

use serde_json::Value;

use crate::value_text::repr;

/// Python's `repr(text)`, the spelling the reference's `{name!r}` interpolates.
fn quoted(text: &str) -> String {
    repr(&Value::String(text.to_owned()))
}

/// Python's `repr` of a list of strings, as `f"{sorted(names)}"` prints it. `O(n)`.
fn quoted_list<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    repr(&Value::Array(
        names
            .into_iter()
            .map(|name| Value::String(name.to_owned()))
            .collect(),
    ))
}
