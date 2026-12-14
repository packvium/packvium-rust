# Packvium for Rust

Deterministic 3D bin packing and cartonization with exact integer geometry. No `unsafe`
code, and five runtime dependencies: `serde`, `serde_json`, `sha2` (the digests that chain
plan revisions), `thiserror` and `web-time` (a clock that also works in WebAssembly).

Use it to pick the smallest carton for an order, build a pallet, load a shipping container,
or load a truck within its axle ratings and delivery-stop order. Every answer comes back as
coordinates and rotations for each item, with a reason for anything that did not fit.

> **Version 1.13.0: the public API is frozen.** Field names, status codes and the
> objective vector do not change without a major version. A minor release can still refuse a
> request an earlier one accepted, or return a different valid answer, so read
> [docs/UPGRADING.md](https://github.com/packvium/packvium-rust/blob/main/docs/UPGRADING.md) before you upgrade.
> Read [docs/GUARANTEES.md](https://github.com/packvium/packvium-rust/blob/main/docs/GUARANTEES.md)
> before relying on a result.

## Install

```sh
cargo add packvium
```

or, in `Cargo.toml`:

```toml
[dependencies]
packvium = "1.13"
```

The package is `packvium` in `Cargo.toml` and the library is `packvium_core` in code. That
is the crate's own name, kept stable across releases. Rust 1.88 or newer (edition 2024).

## Quick start

The crate speaks a JSON contract, one request in and one result out. It is the same contract
every Packvium package speaks, so a request built here packs the same way in Python, PHP or Node.js:

```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let request = r#"{
        "units": {"length": "mm"},
        "configuration": {
            "time_limit_ms": 60000,
            "effort_budget": {"max_search_nodes": 1000000}
        },
        "items": [
            {"id": "book", "quantity": 4, "weight": "650 g",
             "dimensions": {"length": "210", "width": "140", "height": "30"}}
        ],
        "containers": [
            {"id": "box", "inner_dimensions": {"length": "400", "width": "300", "height": "250"}}
        ]
    }"#;

    let result = packvium_core::pack_json(request)?;
    println!("{result}");
    Ok(())
}
```

The result is JSON text. Read it with `serde_json` into your own `#[derive(Deserialize)]`
structs, naming only the fields you use; [`basic.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/basic.rs)
does exactly that. Every length and weight comes back as exact integer `ticks` beside a
rendered decimal `value`: compute with the ticks, print the value.

## Using it in your project

Two examples are written the way application code is written, with your own product and
order types on one side and the library call in the middle. Start from the one closer to
what you are building.

| You are building | Start from | What it does |
| --- | --- | --- |
| A checkout or cart service | [`checkout.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/checkout.rs) | Maps a cart onto a request, picks the cheapest cartons, and reads the parcels back into a struct a handler can return. Two functions hold everything Packvium-specific. |
| A warehouse or fulfilment job | [`fulfilment.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/fulfilment.rs) | Runs an order from paid to labelled: a shipping rule picks the carrier service, the order is packed under its constraints, `validate_json` checks the plan, and every parcel is priced from a pinned tariff. |
| An HTTP endpoint that packs | [`errors.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/errors.rs) | Branches on a refused request by `code()`, `reason()` and `field()`. |
| A dock or driver screen | [`execution.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/execution.rs), [`trucking.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/trucking.rs) | Turns a result into a numbered work order, and loads a van by stop and axle rating. |

Rules that most projects need on day one:

- An item that does not fit is not an error. The result lists it in `unpacked_items` with a
  reason, and everything else is still packed.
- Support is not required by default: `minimum_support_ratio` is 0, so an item may rest on
  nothing above the container floor, and the result then says so in `warnings`
  (`unsupported_placements: N placement(s) rest on nothing above the container floor; ...`).
  To require support, set it above 0:
  `"configuration": {"minimum_support_ratio": 0.75}` for three quarters of the base.
- Set an `effort_budget` for any answer you store or show twice. See
  [Getting the same answer every time](#getting-the-same-answer-every-time).

## Errors

There are two kinds of failure, and only one of them is an `Err`.

A request that no engine may answer returns `PackError::InvalidRequest(RequestError)` before
anything is solved. It names the problem instead of describing it:

```rust
use packvium_core::PackError;

fn pack(request: &str) -> Result<String, String> {
    match packvium_core::pack_json(request) {
        Ok(result) => Ok(result),
        Err(PackError::InvalidRequest(error)) => {
            // error.code()   -> "invalid_request"
            // error.reason() -> "below_minimum"
            // error.field()  -> "/items/0/quantity", a JSON Pointer into your request
            // Display        -> "invalid_request: /items/0/quantity: must be at least 1"
            Err(format!("{} at {}: {error}", error.reason(), error.field()))
        }
        // `PackError` is `#[non_exhaustive]`, so keep a wildcard arm.
        Err(other) => Err(format!("{}: {other}", other.code())),
    }
}
```

`reason()` is one of `missing_field`, `wrong_type`, `below_minimum`, `above_maximum`,
`negative_measure`, `invalid_unit`, `duplicate_id`, `not_allowed` or `invalid_value`. A fixed
placement that is malformed or cannot hold has the code `invalid_fixed_placement` and the
reason `malformed`, `invalid_value` (a `placement_id` that is not the entry's own, or a signed
orientation on an item that is not a `convex_hull`) or `cannot_hold`. `detail()` gives the rule
in words.

Every `PackError` has `code()`, one closed string per kind of refusal: `invalid_request`,
`invalid_fixed_placement`, `invalid_input`, `unsupported_feature`, `unsupported_unit`,
`invalid_number`, `solution_failed_validation` or `time_limit`. Branch on the code, the reason
and the field, and show the message to a person. A request error's message is the same text
in every Packvium engine.

A request that breaks several rules reports the first one, in a fixed order that does not
depend on how the request was written: unsupported fields, then `units`, `output`,
`currency`, `configuration`, items, containers and fixed placements. [docs/ERRORS.md](https://github.com/packvium/packvium-rust/blob/main/docs/ERRORS.md#when-a-request-breaks-several-rules)
has the full order, and [every reason with its detail text](https://github.com/packvium/packvium-rust/blob/main/docs/ERRORS.md#reasons).

A request that is valid but does not fit completely is not an error. The result lists what was
left out, and why, in `unpacked_items`, and `packvium_core::explain_reason` turns each reason
code into a sentence.

## Checking a result

*New in 1.7.0.*

`validate_json` checks a result against the request it answers, from the JSON alone: geometry,
support and load, accounting, the result's facts and its score. It is the same reference
validator every Packvium package exports, so it returns the same issues, code and detail:

```rust
let result = packvium_core::pack_json(request)?;
let issues = packvium_core::validate_json(request, &result)?; // empty: valid
for issue in &issues {
    println!("{}: {}", issue.code, issue.detail); // e.g. collision: cube#1 with cube#2 in box#1
}
```

It shares no code with the solvers, so it judges any engine's result, not only this crate's. A
result without the documented shape is `Err(MalformedResult { kind, message })`.

## Getting the same answer every time

The same request gives the same placements: the only randomness is seeded from the request's
`seed`, and no result depends on hash-map order. The one way to lose that is the wall clock: `time_limit_ms` stops the search when a
clock says so, and how far a search gets in that time depends on the machine and its load.

To get the same answer on every run and every host, bound the search by counted work with
`configuration.effort_budget` (`max_candidates_evaluated`, `max_placement_attempts`,
`max_search_nodes`, `max_restarts`) and set `time_limit_ms` far above what that budget needs,
as a fuse against a genuine hang. A search stopped by the budget says `effort_limit` in
`termination.code` and is still reproducible; one stopped by the clock says `time_limit`, and
an operational artifact built from it records its replay as `not_guaranteed`. `seed` is part
of the request, so a different seed is a different, equally reproducible request.

`effort_limit` means the budget stopped work the search still had: a search that finishes on
exactly its budget reads `complete`, and `termination.any_start_truncated` says whether the
budget cut a start that might have won.

## Solver profiles

`configuration.solver_profile` sets how hard the search tries. A request that leaves it out
gets `balanced`, and `PackingConfig::default()` uses `balanced` with a `time_limit_ms` of 1000.

| Profile | Orderings tried | Searches |
| --- | --- | --- |
| `fast` | 1 | The extreme-point search, with no layer search |
| `balanced` | Up to 6 | Extreme points and layers |
| `quality` | At least 12 | Adds maximal spaces and homogeneous blocks |
| `exact_small` | Up to 4 | An exact search first, then extreme points and layers |

The ordering counts come from `multi_start_orders` (8 by default), capped or raised per
profile. The exact search runs under every profile when the order has at most
`exact_item_limit` items (7 by default). Only `exact_small` stops early, and only when that
search places everything in one container.

Homogeneous blocks run only under `quality`, or when `configuration.solvers` names solvers
explicitly. [GUIDE.md](https://github.com/packvium/packvium-rust/blob/main/docs/GUIDE.md#choosing-a-solver-profile)
compares the profiles across engines.

## Pricing a shipment

Packvium prices a shipment in two separate ways. The commerce API answers what a parcel costs
with one carrier under a published tariff. A container's `rate_table` lets the packer choose
the boxes whose carrier charge is lowest. They use different tariff shapes, and nothing
converts one into the other.

`packvium_core::commerce::quote_json` takes one JSON string holding the tariff document and
the request. This is the first quote in [`commerce.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/commerce.rs):

```rust
use packvium_core::commerce::quote_json;
use serde_json::json;

let input = json!({"document": document(), "request": {
    "carrier_id": "acme",
    "service_id": "ground",
    "tariff_version": 1,
    "zone": "zone-a",
    "actual_weight_g": 1200,
    "volume_mm3": 6_000_000,
    "requested_accessorials": ["liftgate"],
}});
let quote = quote_json(&input.to_string())?; // "status": "ok", "total_minor": 1258
```

To choose boxes by carrier charge, give every container a `rate_table` and pack with the
`lowest_landed_cost` objective. In [`objectives.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/objectives.rs)
the roomy box wins with a charge of 1500 in `score[1]`, although it bills heavier:

```rust
let configuration = json!({
    "objective": "lowest_landed_cost",
    "dimensional_weight_divisor": 5000,
    "dimensional_weight_length_unit": "cm",
    "dimensional_weight_weight_unit": "kg"
});
let containers = json!([
    {"id": "snug", "max_payload": "20 kg",
     "inner_dimensions": {"length": "300", "width": "300", "height": "300"},
     "rate_table": {"weight_brackets_g": [6000, 20000], "prices_minor": [2400, 3100]}},
    {"id": "roomy", "max_payload": "20 kg",
     "inner_dimensions": {"length": "400", "width": "400", "height": "400"},
     "rate_table": {"weight_brackets_g": [6000, 20000], "prices_minor": [900, 1500]}}
]);
```

[GUIDE.md](https://github.com/packvium/packvium-rust/blob/main/docs/GUIDE.md#pricing-a-shipment)
explains both models, and [docs/COMMERCE-API.md](https://github.com/packvium/packvium-rust/blob/main/docs/COMMERCE-API.md)
describes the tariff document and every result shape.

## Packaging that is not a rigid box

Three container fields change what "fits" means. Each is a field on
`packvium_core::Container` and a key of the same name in the JSON request.
[GUIDE.md](https://github.com/packvium/packvium-rust/blob/main/docs/GUIDE.md#packaging-that-is-not-a-rigid-box)
gives the rules and what each one refuses.

### Pallet overhang

`pallet_overhang_limit` is an `OverhangLimit { length, width }`: how far a load may pass the
deck at each end and at each side. Only the deck carries weight. Placements are measured from
the corner of the overhang zone, so the deck starts at (`length`, `width`). In
[`constraints.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/constraints.rs)
a 1250 x 850 mm crate is refused without the limit and placed with 50 mm each side.

### Bags

`deformable_boundary` is a `DeformableBoundary`: `FlatBag` for a two-sheet mailer, or
`GussetedBag { side_gusset_depth, bottom_gusset_depth, orientation }`. A bag with a bottom
gusset may stand on it (`BagOrientation::Standing`). In [`shapes.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/shapes.rs)
the flat mailer takes two books and the same mailer with 25 mm side gussets takes three.

### Boxes cut to size

`made_to_measure` is a `MadeToMeasure` with `minimum`, `increment`,
`cost_per_square_metre_minor`, `tare_per_square_metre` and `outer_allowance`. The container's
`inner_dimensions` is the largest box the machine can cut, and each packed container is the
box cut for its load. [`revisions.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/revisions.rs)
cuts a 210 x 210 x 110 mm box and then stocks it in the next revision.

## Revising a plan

`packvium_core::revisions` records what changed after a plan was approved and derives the
next request from it. Each revision names its parent by a SHA-256 digest, so the history can
be checked later. Each function returns JSON text, or a `RevisionError` with a `code()`:

- `root_revision_json(request)` makes the first revision from the original request.
- `derive_revision_json(parent, artifact, events)` records events against the approved
  artifact and derives the next request.
- `apply_events_json(request, events)` applies events to a request without making a revision.
- `stock_cut_boxes_json(request, artifact, revision)` turns boxes a machine already cut into
  stock containers.
- `verify_revision_chain_json(revisions, artifacts)` checks the chain. `artifacts` is optional.

An event is `item_missing`, `container_substituted`, `placement_locked` or
`placement_verified`, each with a `sequence` that continues the chain.
[`revisions.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/revisions.rs)
walks through a whole chain, and [GUIDE.md](https://github.com/packvium/packvium-rust/blob/main/docs/GUIDE.md#revising-a-plan)
lists every event's fields.

## Comparing a change before you publish it

`packvium_core::intelligence` answers "is the new carton set actually better?" without
returning one blended number: a per-order Pareto report (`pareto`), version-pinned scenarios
compared order by order (`simulation`), a proposal built only from orders both arms answered,
or none when the evidence is too thin (`recommendations`), an append-only outcome ledger
(`outcomes`), a holdout replay that refuses to score a proposal on its own evidence
(`holdout`), and plan revisions recorded as ledger events (`revision_outcomes`). Packing and
validation arrive as closures you supply, and nothing reads a clock. It is part of the Rust
API only; the C ABI and the Python, Node and WASM bindings do not expose it.
[`intelligence.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/intelligence.rs)
walks through it.

## Examples

Runnable, each a single file you can read top to bottom:

```bash
cargo run --example basic
```

| File | What it shows |
| --- | --- |
| [`checkout.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/checkout.rs) | A shop's checkout: a cart mapped onto a request and the parcels read back into typed structs, with the cheapest cartons chosen. |
| [`fulfilment.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/fulfilment.rs) | An order from paid to labelled: a policy rule picks the service, the order is packed under its constraints, `validate_json` checks the plan, and each parcel is priced from a pinned tariff. |
| [`basic.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/basic.rs) | An order into a carton, read back into typed structs; an item that cannot fit, and why. |
| [`constraints.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/constraints.rs) | Rotations and keep-upright, stacking limits and top load, support ratio and incompatible tags, each shown with and without the rule; a board that must rest on two supports (`ground_contact_rule`), a shelf rated in kg per square metre (`max_stack_density`), and a crate that fits a pallet only by overhanging its deck. |
| [`objectives.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/objectives.rs) | All seven objectives, the scenes where two of them pick different containers, the lower bound each result states, and a rate card priced in a declared currency. |
| [`stacking_groups.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/stacking_groups.rs) | Which kinds of goods may rest directly on which: `stacking_group` and `accepts_stacking_groups`, the same bay without and with the rule. |
| [`policy.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/policy.rs) | A versioned rulebook in the request's `policy` block: `separate_tags`, `require_container_tag`, a rule that `applies_to` one `facility`, and a refusal that cites the rule and its version. |
| [`fixed_placements.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/fixed_placements.rs) | Packing around what is already loaded: `fixed_placements` quoted from an earlier result by `placement_id`, and the two ways a fixed set is refused. |
| [`limits.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/limits.rs) | Space you cannot use and counts you may not exceed: obstacles, `max_items`, `tag_limits`, container stock and `max_containers`, pallet overhang, and flat, gusseted and standing bags. |
| [`serialization.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/serialization.rs) | JSON text in, JSON text out: exact ticks beside decimal values, `alternatives` as scored runners-up, and what is ignored versus refused. |
| [`extensions.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/extensions.rs) | `SolverRegistry`: a custom `PlacementConstraint` and `CandidateScorer`, what a rule in Rust code gives up against one in the request, and checking the result with `IndependentValidator`. |
| [`units.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/units.rs) | What you can type (fractions, inches, pounds), why nothing is a float, and exact fits. |
| [`errors.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/errors.rs) | Branching on a refused request with `code()`, `reason()` and `field()`, and why an item that does not fit is not an error. |
| [`trucking.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/trucking.rs) | A delivery van: stops unloaded in route order through a named door, and axle loads kept inside their ratings. |
| [`nested.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/nested.rs) | Mugs and plates into cartons, cartons onto a pallet, with the typed `PackingRequest` API and `pack_nested`; then `pack_nested_with`, whose wider beam finds the carton set the pallet can take. |
| [`execution.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/execution.rs) | A result turned into a numbered work order, with a safe loading order computed from the placed geometry. |
| [`reproducibility.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/reproducibility.rs) | `effort_budget` against `time_limit_ms`: the same answer on every run and every machine. |
| [`shapes.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/shapes.rs) | Items that are not their box: complementary wedges sharing one crate as `convex_hull`, two copies of one wedge paired by a signed rotation (`-L-W+H`), a cushion that compresses under load until the crush limit refuses it, a mailer that takes more books once it has side gussets, and a pouch that stands on its bottom gusset (`bottom_gusset_depth`, `BagOrientation::Standing`). |
| [`commerce.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/commerce.rs) | Rate a shipment, apply an eligibility rule, and pin a catalog version. |
| [`artifacts.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/artifacts.rs) | Hand a result to a system with no engine: one document with the plan, geometry and the request that produced it, exported as CSV and a printable HTML work order. Byte-identical to the other three engines. |
| [`revisions.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/revisions.rs) | Replan a half-loaded job: a missing item and a placement locked by its `placement_id`, recorded against the approved plan, a replan that keeps the locked item in place, and a hash-chained record that notices an edit (the same revision bytes as the other three engines); then a box cut to measure with a void-fill reserve, stocked at its cut size by the next revision. |
| [`rebalancing.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/rebalancing.rs) | Moving items between packed containers to even out their weight without breaking a rule. |
| [`intelligence.rs`](https://github.com/packvium/packvium-rust/blob/main/examples/intelligence.rs) | Whether a proposed carton set is actually better: a per-order Pareto comparison, a proposal withheld when the cohort is too thin, and a holdout replay. |

## What it covers

- Exact arithmetic. Length is measured in ticks of 1/16000 mm and weight in 1/8 µg, so no
  coordinate is a float and no placement depends on rounding.
- Constraints: weight and payload limits, permitted rotations, keep-upright, floor-only,
  non-stackable, stack-count and top-load limits, minimum support ratio, tag
  incompatibility, clearance and rectangular obstacles; a pallet load that may overhang its
  deck by `pallet_overhang_limit`, and flat and gusseted mailer bags. For vehicles: route
  order by `stop_index`, unloading doors by `access_directions`, and two-axle load limits.
- Items that are not boxes. A `convex_hull` item packs by its vertices and turns any of the
  24 proper rotations, so a chiral part can pair with its own half turn; a compressible
  item yields under load until its crush limit.
- Seven objectives: fewest containers, packaging cost, carrier-billable weight, carrier
  rate cards, open-dimension height, value kept and volume loaded. Each is a vector of
  exact integers.
- Several solvers, chosen by problem shape and profile: regular-grid, layer, extreme-point,
  maximal-space and bounded exact search.
- Every solution is re-validated by logic independent of the search. Unplaced items come
  back with a reason code.
- A proof, or the distance to one. Under every built-in objective a result states
  `optimality.lower_bound` (not for a made-to-measure container, nor for a bound past
  `2^53 - 1`). A complete result that attains it reports
  `optimal`, which proves no packing obeying the request's rules scores better; any other
  carries the gap to the bound (`gap_key`, `absolute_gap`, `relative_gap`).
- Multi-container and nested packing. A request splits across as many containers as it
  needs. `pack_nested` solves caller-defined levels (cartons, then pallets) in order. A
  level with no items of its own packs the previous level's containers, and the chain stops
  at the first level that cannot pack everything. `pack_nested_with(&request, k)` carries
  the `k` best chains from level to level, so the outermost level decides between carton
  sets.
- In-process extension points. `SolverRegistry` accepts your own `PlacementConstraint`,
  `CandidateScorer`, `ItemOrderStrategy` or `Solver` for a typed `PackingRequest`. They
  live in your process only: nothing about them travels in the JSON contract, so a rule
  every caller must honour belongs in the request as data instead.
- Every placement has an id. `placement_id` is the canonical JSON of its container,
  position, item type and orientation, so a fixed placement or a revision's lock can name
  exactly the box it means.
- Money in a declared currency. A request may carry `currency`, and each rate card its own
  `rate_table.currency`, which must agree; the result echoes it. It never enters the score.
- Work orders and portable artifacts. `execution::build_plan_json` turns a result into an
  operator's step list, with the loading order from `safe_loading_order`.
  `artifacts::build_artifact_json` wraps that plan with geometry, display values and the
  request that produced it, and `artifact_exports` writes it as canonical JSON, CSV or a
  self-contained HTML work order, byte for byte what the Python, PHP and JavaScript
  packages write.
- Items already in place, and replanning around them. A request's `fixed_placements` pins
  items to known positions before the solve: they keep their place, carry weight and
  support, and come back marked `fixed: true`. `revisions` records what changed on the dock
  (a missing item, a substituted container, a lock, a verification) as an append-only chain
  linked by SHA-256, and derives the request the next plan solves; a box already cut to
  measure comes back as a stock container at its cut size, so the replan does not cut it
  again.
- Carrier quotes, shipping rules and catalog versions through `packvium_core::commerce`.
- `#![forbid(unsafe_code)]`. The engine itself contains no `unsafe`.

## Documentation

| Document | Covers |
| --- | --- |
| [docs/GUARANTEES.md](https://github.com/packvium/packvium-rust/blob/main/docs/GUARANTEES.md) | What is promised and what is not. Start here. |
| [docs/PUBLIC-API.md](https://github.com/packvium/packvium-rust/blob/main/docs/PUBLIC-API.md) | Inputs, outputs and status semantics. |
| [docs/UNITS-AND-NUMERICS.md](https://github.com/packvium/packvium-rust/blob/main/docs/UNITS-AND-NUMERICS.md) | Units, accepted input forms, rounding policy. |
| [docs/COMMERCE-API.md](https://github.com/packvium/packvium-rust/blob/main/docs/COMMERCE-API.md) | Carrier rating, eligibility rules and catalog versions. |
| [docs/GUIDE.md](https://github.com/packvium/packvium-rust/blob/main/docs/GUIDE.md) | Solver profiles, pricing, packaging that is not a rigid box, and plan revisions. |
| [docs/ERRORS.md](https://github.com/packvium/packvium-rust/blob/main/docs/ERRORS.md) | Every refusal a malformed request gets, and how to handle it. |
| [docs/UPGRADING.md](https://github.com/packvium/packvium-rust/blob/main/docs/UPGRADING.md) | What each minor release changed that a caller can notice. |

The constraint reference and the benchmarks are at [packvium.com](https://packvium.com).

## The Packvium family

One request and result contract, implemented independently in four engines (Rust,
Python, PHP, JavaScript) and checked against each other on a shared fixture set: every
engine's answer is independently validated, and none may score below the agreed floor for
a fixture. Engines may return different, equally valid arrangements for the same request.
Pick the package for your stack; mixing them in one system is safe.

| Package | Install | Source |
| --- | --- | --- |
| Python: [`packvium`](https://pypi.org/project/packvium/) | `pip install packvium` | [packvium-python](https://github.com/packvium/packvium-python) |
| PHP: [`packvium/packvium`](https://packagist.org/packages/packvium/packvium) | `composer require packvium/packvium` | [packvium-php](https://github.com/packvium/packvium-php) |
| Rust: [`packvium`](https://crates.io/crates/packvium) | `packvium = "1.13"` | [packvium-rust](https://github.com/packvium/packvium-rust) |
| Node.js: [`@packvium/engine`](https://www.npmjs.com/package/@packvium/engine) | `npm install @packvium/engine` | [packvium-node](https://github.com/packvium/packvium-node) |
| Browser / WebAssembly: [`@packvium/browser`](https://www.npmjs.com/package/@packvium/browser) | `npm install @packvium/browser` | [packvium-wasm](https://github.com/packvium/packvium-wasm) |
| PHP FFI bridge: [`packvium/native-bridge`](https://packagist.org/packages/packvium/native-bridge) | `composer require packvium/native-bridge` | [packvium-php-bridge](https://github.com/packvium/packvium-php-bridge) |
| Python native selector: [`packvium-native`](https://pypi.org/project/packvium-native/) | `pip install 'packvium-native[native]'` | [packvium-python-adapter](https://github.com/packvium/packvium-python-adapter) |

## Contributing

See [CONTRIBUTING.md](https://github.com/packvium/packvium-rust/blob/main/CONTRIBUTING.md).
Security reports go through the process in
[SECURITY.md](https://github.com/packvium/packvium-rust/blob/main/SECURITY.md), not public issues.

## Citation

If Packvium supports your research, cite it as software. GitHub's **Cite this repository**
button reads [`CITATION.cff`](https://github.com/packvium/packvium-rust/blob/main/CITATION.cff), and
[`codemeta.json`](https://github.com/packvium/packvium-rust/blob/main/codemeta.json) carries the same record in
CodeMeta form.

```bibtex
@software{packvium_rust,
  author  = {{Packvium contributors}},
  title   = {Packvium for Rust},
  version = {1.13.0},
  license = {MIT},
  url     = {https://packvium.com}
}
```

## License

MIT. See [LICENSE](https://github.com/packvium/packvium-rust/blob/main/LICENSE).
