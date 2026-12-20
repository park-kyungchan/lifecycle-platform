//! Schema contract and refusal-code assertions for `work@56`:
//! `rs-pacing-policy`, `od-suppression`, and `offload_archive` (R25/R28/R29/R30/R35/R36/R39/R41).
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

// spec: specs/ap/archive.md#R39
#[test]
fn work56_pacing_suppression_archive_contract() {
    let s = schema();
    assert!(s["version"].as_u64().unwrap() >= 57);

    // Value types
    assert_eq!(s["value_types"]["daily_cap_pct_val"]["min"], 1);
    assert_eq!(s["value_types"]["daily_cap_pct_val"]["max"], 100);
    assert!(s["value_types"].get("suppression_scope").is_some());
    assert!(s["value_types"].get("suppression_status").is_some());
    assert!(s["value_types"].get("archive_state").is_some());
    assert!(s["value_types"].get("archive_class_kind").is_some());
    assert!(s["value_types"].get("md5_hex").is_some());

    // credit_pool reuses soft_used_pct/hard_used_pct/reserve_floor_pct and adds optional daily_cap_pct.
    let cp_props = s["object_types"]["credit_pool"]["properties"]
        .as_object()
        .unwrap();
    assert!(cp_props.contains_key("soft_used_pct"));
    assert!(cp_props.contains_key("hard_used_pct"));
    assert!(cp_props.contains_key("reserve_floor_pct"));
    assert_eq!(cp_props["daily_cap_pct"]["required"], false);
    assert_eq!(
        criteria_codes(&s, "upsert_credit_pool"),
        vec!["credit_pool_priority_negative"]
    );

    // MF-B / MF-C / SF-A / Nit on offload_archive
    let oa_props = s["object_types"]["offload_archive"]["properties"]
        .as_object()
        .unwrap();
    assert_eq!(oa_props["word_target"]["required"], true);
    assert_eq!(oa_props["dir_count"]["type"], "integer");
    assert_eq!(oa_props["unresolved_hold_count"]["type"], "integer");
    assert!(!oa_props.contains_key("dirs"));
    assert!(!oa_props.contains_key("unresolved_holds"));
    assert!(!oa_props.contains_key("remote_object"));
    assert!(oa_props.contains_key("remote_name"));

    let import_params = s["action_types"]["import_offload_archive"]["parameters"]
        .as_object()
        .unwrap();
    assert_eq!(import_params["archive"]["type"]["ref"], "offload_archive");
    assert_eq!(import_params["archive"]["required"], true);
    assert!(!import_params.contains_key("updated_at"));
    assert_eq!(
        s["action_types"]["import_offload_archive"]["rules"][0]["set"]["updated_at"],
        "$now"
    );

    // SF-A: prune and close bind to $archive.word_target with no free $target parameter.
    for action in ["prune_offload_archive", "close_offload_archive"] {
        let params = s["action_types"][action]["parameters"].as_object().unwrap();
        assert!(!params.contains_key("target"), "{action} must drop $target");
        let crit = s["action_types"][action]["submission_criteria"].to_string();
        assert!(
            crit.contains("$archive.word_target"),
            "{action} must bind $owner_word.target to $archive.word_target"
        );
    }

    // MF-A: sql_next_units keeps pool_hard/pool_soft and adds suppressed/pool_reserve/soft_busy.
    let nu_sql = s["functions"]["sql_next_units"]["sql"].as_str().unwrap();
    for needle in [
        "q.sup_key IS NOT NULL",
        "'suppressed'",
        "q.reserve_key IS NOT NULL",
        "'pool_reserve'",
        "'pool_hard'",
        "'pool_soft'",
        "u2.state='running'",
        "json_extract(u2.implementer,'$.runtime')",
    ] {
        assert!(nu_sql.contains(needle), "sql_next_units missing {needle}");
    }
    assert!(!nu_sql.contains("object_role"));
    assert!(!nu_sql.contains("in_progress"));

    // All new criterion codes present.
    assert_eq!(
        criteria_codes(&s, "set_suppression"),
        vec![
            "suppression_actor_denied",
            "suppression_window_invalid",
            "suppression_target_empty",
            "suppression_reason_empty",
        ]
    );
    assert_eq!(
        criteria_codes(&s, "end_suppression"),
        vec![
            "suppression_end_actor_denied",
            "suppression_not_active",
            "suppression_end_reason_empty",
        ]
    );
    assert_eq!(
        criteria_codes(&s, "import_offload_archive"),
        vec![
            "archive_import_actor_denied",
            "archive_word_target_empty",
            "archive_import_remote_proof",
            "archive_import_owner_word_required",
        ]
    );
    assert_eq!(
        criteria_codes(&s, "record_offload_archive"),
        vec![
            "archive_record_actor_denied",
            "archive_word_target_empty",
            "archive_record_state_forbidden",
            "archive_planned_non_rebuildable",
            "archive_verified_proof_missing",
            "archive_record_terminal_immutable",
            "archive_record_monotonic_order",
        ]
    );
    assert_eq!(
        criteria_codes(&s, "prune_offload_archive"),
        vec![
            "archive_prune_actor_denied",
            "archive_prune_precondition",
            "archive_prune_owner_word",
        ]
    );
    assert_eq!(
        criteria_codes(&s, "close_offload_archive"),
        vec![
            "archive_close_actor_denied",
            "archive_close_precondition",
            "archive_close_owner_word",
        ]
    );
}
