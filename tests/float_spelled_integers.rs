//! An integer field written as a float is read as the integer it spells, exactly, even at
//! the edge of the exact range. Without correctly rounded parsing `9007199254740991.0` was
//! read one below, so a seed at the edge steered other starts than in the six other engines.

use packvium_core::pack_json;
use serde_json::Value;

fn echoed_seed(seed: &str) -> Value {
    let request = format!(
        r#"{{"items":[{{"id":"a","dimensions":{{"length":"10","width":"10","height":"10"}}}}],
            "containers":[{{"id":"b","inner_dimensions":{{"length":"20","width":"20","height":"20"}}}}],
            "configuration":{{"seed":{seed}}}}}"#
    );
    let result: Value = serde_json::from_str(&pack_json(&request).expect("packs")).expect("json");
    result["algorithm"]["seed"].clone()
}

#[test]
fn the_seed_edges_written_as_floats_are_read_exactly() {
    for (spelling, read) in [
        ("9007199254740991.0", 9_007_199_254_740_991_i64),
        ("-9007199254740991.0", -9_007_199_254_740_991),
        ("90071992547409910e-1", 9_007_199_254_740_991),
        ("7.0", 7),
    ] {
        assert_eq!(echoed_seed(spelling), Value::from(read), "{spelling}");
    }
}
