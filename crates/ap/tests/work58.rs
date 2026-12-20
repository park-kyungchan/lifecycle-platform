//! Schema contract assertions for `work@58`:
//! Additive cold-offload extension appending `ont-v2-frozen` and `pg-hot-dumps-old`
//! to `value_types.archive_class_kind.enum` (`9 -> 11` values, `"base": "string"`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use serde_json::Value;

const SCHEMA: &str = include_str!("../../../ontology/work.schema.json");

// spec: specs/ap/archive.md#R5
#[test]
fn work58_archive_class_kind_enum_contract() {
    let s: Value = serde_json::from_str(SCHEMA).unwrap();
    assert!(s["version"].as_u64().unwrap() >= 58);

    let vt = &s["value_types"]["archive_class_kind"];
    assert_eq!(vt["base"], "string");
    let got: Vec<&str> = vt["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for expected in [
        "session-records",
        "task-dirs",
        "rebuildable",
        "evals-gt7d",
        "units-closed-gt7d",
        "corpus-releases-old",
        "archive-cold",
        "pg-dumps-old",
        "agy-sessions",
        "ont-v2-frozen",
        "pg-hot-dumps-old",
    ] {
        assert!(
            got.contains(&expected),
            "missing archive_class_kind {expected}"
        );
    }
}
