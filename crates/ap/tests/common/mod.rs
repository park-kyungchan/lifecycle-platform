#![allow(
    dead_code,
    clippy::expect_used,
    reason = "shared test helper module used selectively by integration tests"
)]

use serde_json::Value;

/// Dynamically reads the current `work.schema.json` version so integration tests
/// that assert against the live schema do not hardcode a stale version literal.
pub fn current_work_schema_version() -> u64 {
    let raw = include_str!("../../../../ontology/work.schema.json");
    let schema: Value =
        serde_json::from_str(raw).expect("ontology/work.schema.json must be valid JSON");
    schema["version"]
        .as_u64()
        .expect("ontology/work.schema.json must have integer version")
}
