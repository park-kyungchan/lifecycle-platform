//! Schema contract and FX-1..FX-7 gate assertions for `work@57`:
//! Top-3 PG17 hotspot rewrites (`sql_work_brief`, `sql_write_set_overlap`, `sql_wave_exceptions`)
//! and Ontology Decision Ladder (`D1` `sql_ontology_governance_metrics`, `D3` `objective_use_required`,
//! `D5` `sql_decisions_due`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use serde_json::Value;

const SCHEMA: &str = include_str!("../../../ontology/work.schema.json");

fn schema() -> Value {
    serde_json::from_str(SCHEMA).unwrap()
}

fn criteria_codes(s: &Value, action: &str) -> Vec<String> {
    s["action_types"][action]["submission_criteria"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["code"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn work57_counts_and_grants_contract() {
    let s = schema();
    assert!(s["version"].as_u64().unwrap() >= 57);
    assert_eq!(s["object_types"].as_object().unwrap().len(), 28);
    assert_eq!(s["action_types"].as_object().unwrap().len(), 104);

    let fns = s["functions"].as_object().unwrap();
    assert_eq!(fns.len(), 47);
    let sql_count = fns
        .values()
        .filter(|f| f.get("kind").and_then(Value::as_str) == Some("sql"))
        .count();
    let prog_count = fns.len() - sql_count;
    assert_eq!((sql_count, prog_count), (43, 4));

    let grants = s["grants"].as_array().unwrap();
    assert_eq!(grants.len(), 14);
    for g in grants {
        let is_base = g.get("role").is_none();
        let is_lead = g.get("role").and_then(Value::as_str) == Some("lead");
        let is_rule = g.get("role").and_then(Value::as_str) == Some("rule");
        if is_base || is_lead || is_rule {
            let list: Vec<&str> = g["functions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert!(list.contains(&"sql_ontology_governance_metrics"));
            assert!(list.contains(&"sql_decisions_due"));
            assert_eq!(list.len(), 47);
        }
    }
}

#[test]
fn work57_fx2_fx3_fx4_fx7_decisions_due_contract() {
    let s = schema();
    let actions = s["action_types"].as_object().unwrap();
    let dd = &s["functions"]["sql_decisions_due"];
    let sql = dd["sql"].as_str().unwrap();

    // FX-2: extract every quoted 'action:...' or 'workflow:...' recommended_action literal,
    // split on 'action:', '|', '->', and verify every action token exists in work@57.
    let mut literals = vec![];
    let mut rest = sql;
    while let Some(pos) = rest.find("'action:") {
        let after = &rest[pos + 1..];
        let end = after.find('\'').unwrap();
        literals.push(&after[..end]);
        rest = &after[end + 1..];
    }
    assert!(
        !sql.contains("workflow:"),
        "workflow: placeholder must be removed (FX-2)"
    );
    assert!(
        literals.len() >= 7,
        "expected >= 7 recommended_action literals, got {literals:?}"
    );
    for lit in literals {
        for part in lit.split("->") {
            let body = part.strip_prefix("action:").unwrap_or_else(|| {
                panic!("recommended_action segment must start with action:: {lit}");
            });
            for token in body.split('|') {
                assert!(
                    actions.contains_key(token),
                    "recommended_action token '{token}' from '{lit}' missing in work@57 action_types"
                );
            }
        }
    }

    // FX-3: fail-closed continuation when after_subject is set without kind.
    assert!(
        sql.contains(
            "(:after_subject IS NULL OR (:kind IS NOT NULL AND d.subject > :after_subject))"
        ),
        "sql_decisions_due must fail closed when after_subject lacks kind (FX-3)"
    );
    assert!(sql.contains("LIMIT 80"));

    // FX-4: all 5 arms truncate detail to 64 chars (whitespace-normalized check).
    let norm: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(
        norm.matches(", 1, 64 )").count() + norm.matches(", 1, 64)").count(),
        5
    );
    assert!(!norm.contains(", 1, 80"));

    // FX-7: suppression future-window policy frozen in description and SQL.
    let desc = dd["description"].as_str().unwrap();
    assert!(desc.contains("expiring_24h P3"));
    assert!(sql.contains("'expired_active '"));
    assert!(sql.contains("'expiring_24h '"));
    assert!(!sql.contains("starts_at"));

    // F1: ORDER BY branches on :kind IS NOT NULL so page 1 and continuation share identical order.
    assert!(sql.contains("CASE WHEN :kind IS NOT NULL THEN 0 ELSE d.priority END ASC"));
    assert!(sql.contains("CASE WHEN :kind IS NOT NULL THEN '' ELSE d.since_at END ASC"));
    assert!(!sql.contains("CASE WHEN :after_subject IS NOT NULL"));

    // F4: case-sensitive 'none:' prefix check (SQLite/PG parity).
    assert!(sql.contains("substr(u.use, 1, 5) != 'none:'"));
    assert!(!sql.contains("NOT LIKE 'none:%'"));

    // F14: NULL intent status does not drop use_owed rows.
    assert!(sql.contains("coalesce(i.status, '') NOT IN ('met', 'retired')"));
}

#[test]
fn work57_fx5_d1_governance_metrics_contract() {
    let s = schema();
    let d1 = &s["functions"]["sql_ontology_governance_metrics"];
    let sql = d1["sql"].as_str().unwrap();
    assert!(
        sql.contains("outcome, '') = 'landed'"),
        "D1 must match merge.outcome = 'landed' (FX-5)"
    );
    assert!(!sql.contains("outcome, '') = 'merged'"));
    assert!(sql.contains("outcome, '') = 'withdrawn'"));
    assert!(sql.contains("substr(u.use, 1, 5) != 'none:'"));
    assert!(sql.contains("substr(u.use, 1, 5) = 'none:'"));
    assert!(!sql.contains("LIKE 'none:%'"));
    assert!(sql.contains("THEN -1"));
    assert_eq!(d1["answer_bytes"], 16384);
}

#[test]
fn work57_fx6_ready_unit_objective_use_required_criterion() {
    let s = schema();
    let codes = criteria_codes(&s, "ready_unit");
    assert_eq!(
        &codes[..12],
        &[
            "unit_not_draft",
            "write_set_missing",
            "acceptance_missing",
            "tiers_missing",
            "dependency_dropped",
            "intent_not_open_for_units",
            "intent_differs",
            "intent_parameter_required",
            "page_digest_differs",
            "page_not_reviewed",
            "deferred",
            "objective_use_required",
        ]
    );
    let c = s["action_types"]["ready_unit"]["submission_criteria"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["code"] == "objective_use_required")
        .unwrap();
    let raw = c.to_string();
    assert!(raw.contains("\"none:\""));
    assert!(raw.contains("\"none: \""));
    assert!(raw.contains("$unit.lane"));
    assert!(raw.contains("objective"));
}
