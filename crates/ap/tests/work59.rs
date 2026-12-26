//! Schema contract and refusal criterion assertions for `work@59` (Wave 19B):
//! Standing prune policy lifecycle, split V1/V2 Gate 2, legacy V2-only rules,
//! store-stamped `$now` fields, scope-digest `owner_word` bindings, and least-privilege roles.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use serde_json::Value;

const SCHEMA: &str = include_str!("../../../ontology/work.schema.json");

// spec: specs/ap/archive.md#R48
#[test]
fn work59_enums_and_objects_contract() {
    let s: Value = serde_json::from_str(SCHEMA).unwrap();
    assert!(s["version"].as_u64().unwrap() >= 59);

    let act_enum: Vec<&str> = s["value_types"]["act_class"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(act_enum.contains(&"standing_policy_grant"));
    assert!(act_enum.contains(&"standing_policy_enforce"));
    assert_eq!(act_enum.len(), 8);

    let cls_enum: Vec<&str> = s["value_types"]["archive_class_kind"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(cls_enum.len(), 16);
    assert!(cls_enum.contains(&"codex-homes"));
    assert!(cls_enum.contains(&"deliver-reviews-gt7d"));
    assert!(cls_enum.contains(&"claude-homes"));
    assert!(cls_enum.contains(&"agy-homes"));
    assert!(cls_enum.contains(&"pg-ddl-backups"));

    let oa_props = s["object_types"]["offload_archive"]["properties"]
        .as_object()
        .unwrap();
    for field in [
        "verified_at",
        "ciphertext_sha256",
        "recipient_keyid",
        "pipeline_digest",
        "prune_policy_id",
        "attestation_id",
    ] {
        assert!(
            oa_props.contains_key(field),
            "missing offload_archive.{field}"
        );
    }
    // SF-15: verification_profile must not be duplicated on offload_archive.
    assert!(!oa_props.contains_key("verification_profile"));

    assert!(s["object_types"].get("standing_prune_policy").is_some());
    assert!(s["object_types"].get("restore_attestation").is_some());
}

// spec: specs/ap/archive.md#R48
// spec: specs/ap/archive.md#R49
#[test]
fn work59_submission_criteria_and_refusal_codes() {
    let s: Value = serde_json::from_str(SCHEMA).unwrap();
    let actions = &s["action_types"];

    let expect_codes = |action: &str, codes: &[&str]| {
        let got: Vec<&str> = actions[action]["submission_criteria"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["code"].as_str().unwrap())
            .collect();
        for code in codes {
            assert!(
                got.contains(code),
                "action {action} missing refusal criterion {code}: {got:?}"
            );
        }
    };

    // MF-3: grant always dry_run, store-stamped granted_at, no client timestamp params.
    let grant_params = actions["grant_standing_prune_policy"]["parameters"]
        .as_object()
        .unwrap();
    assert!(!grant_params.contains_key("granted_at"));
    assert!(!grant_params.contains_key("mode"));
    expect_codes(
        "grant_standing_prune_policy",
        &[
            "policy_grant_actor_denied",
            "policy_already_exists",
            "policy_scope_invalid",
            "policy_expiry_out_of_bounds",
            "policy_min_passes_invalid",
            "policy_grant_word_invalid",
        ],
    );

    let promote_params = actions["promote_standing_prune_policy"]["parameters"]
        .as_object()
        .unwrap();
    assert!(!promote_params.contains_key("promoted_at"));
    expect_codes(
        "promote_standing_prune_policy",
        &[
            "policy_promote_actor_denied",
            "policy_promote_precondition",
            "policy_promote_expired",
            "policy_burnin_not_met",
            "policy_enforce_word_invalid",
        ],
    );

    let revoke_params = actions["revoke_standing_prune_policy"]["parameters"]
        .as_object()
        .unwrap();
    assert!(!revoke_params.contains_key("revoked_at"));
    expect_codes(
        "revoke_standing_prune_policy",
        &["policy_revoke_actor_denied", "policy_revoke_precondition"],
    );

    let attest_params = actions["record_restore_attestation"]["parameters"]
        .as_object()
        .unwrap();
    assert!(!attest_params.contains_key("recorded_at"));
    expect_codes(
        "record_restore_attestation",
        &[
            "attestation_actor_denied",
            "attestation_archive_mismatch",
            "attestation_ciphertext_mismatch",
            "attestation_wildcard_keyid",
            "attestation_legacy_flag_invalid",
        ],
    );

    let canary_params = actions["record_key_canary"]["parameters"]
        .as_object()
        .unwrap();
    assert!(!canary_params.contains_key("recorded_at"));
    expect_codes(
        "record_key_canary",
        &["canary_actor_denied", "canary_wildcard_keyid"],
    );

    // SF-7: verified_at is stamped strictly by store $now (no client parameter).
    let stamp_params = actions["stamp_offload_verified_at"]["parameters"]
        .as_object()
        .unwrap();
    assert!(!stamp_params.contains_key("verified_at"));
    expect_codes(
        "stamp_offload_verified_at",
        &["stamp_verified_actor_denied", "stamp_verified_precondition"],
    );

    expect_codes(
        "auto_prune_offload_archive",
        &["auto_prune_actor_denied", "auto_prune_gate_refused"],
    );

    expect_codes(
        "close_offload_archive",
        &[
            "archive_close_actor_denied",
            "archive_close_precondition",
            "archive_close_owner_word",
        ],
    );

    // MF-2: split V1 Gate 2 in SQL must never accept key_canary for pipeline proof.
    let gate_sql = s["functions"]["sql_auto_prune_gate_ok"]["sql"]
        .as_str()
        .unwrap();
    assert!(gate_sql.contains("pipeline_digest_unverified"));
    assert!(gate_sql.contains("canary_expired"));
    assert!(gate_sql.contains("legacy_requires_v2"));
    assert!(gate_sql.contains("verified_at_missing"));
    assert!(gate_sql.contains("r.kind = 'archive_v2'"));
    assert!(gate_sql.contains("active_hold_blocks_prune"));

    // Class-A classes must be V2-only inside sql_policy_scope_valid.
    let scope_sql = s["functions"]["sql_policy_scope_valid"]["sql"]
        .as_str()
        .unwrap();
    for cls in [
        "ont-v2-frozen",
        "task-dirs",
        "corpus-releases-old",
        "session-records",
        "codex-homes",
        "deliver-reviews-gt7d",
    ] {
        assert!(scope_sql.contains(cls), "Class-A missing {cls}");
    }
    assert!(scope_sql.contains("class_a_requires_v2"));
    assert!(scope_sql.contains("v1_grace_too_short"));
    assert!(scope_sql.contains("wildcard_keyid"));

    // R25 ack binding in sql_policy_word_target.
    let wt_sql = s["functions"]["sql_policy_word_target"]["sql"]
        .as_str()
        .unwrap();
    assert!(wt_sql.contains(":v1-r25-ack"));

    // Record-service-pass burn-in check.
    let burn_sql = s["functions"]["sql_policy_burnin_ready"]["sql"]
        .as_str()
        .unwrap();
    assert!(burn_sql.contains("ap-disk-auto-prune.service"));
    assert!(burn_sql.contains("259200"));
}

// spec: specs/ap/roles.md#R2
#[test]
fn work59_least_privilege_roles_exclude_watch() {
    let s: Value = serde_json::from_str(SCHEMA).unwrap();
    let grants = s["grants"].as_array().unwrap();
    let find_actions = |role: &str| -> Vec<&str> {
        grants
            .iter()
            .find(|g| g.get("role").and_then(Value::as_str) == Some(role))
            .unwrap()["actions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect()
    };

    let watch = find_actions("watch");
    assert!(!watch.contains(&"auto_prune_offload_archive"));
    assert!(!watch.contains(&"stamp_offload_verified_at"));
    assert!(!watch.contains(&"record_restore_attestation"));
    assert!(!watch.contains(&"record_key_canary"));

    let prune_runner = find_actions("prune_runner");
    assert!(prune_runner.contains(&"auto_prune_offload_archive"));
    assert!(prune_runner.contains(&"stamp_offload_verified_at"));
    assert!(prune_runner.contains(&"close_offload_archive"));
    assert!(prune_runner.contains(&"revoke_standing_prune_policy"));
    assert!(prune_runner.contains(&"record_service_pass"));
    assert!(!prune_runner.contains(&"record_restore_attestation"));
    assert!(!prune_runner.contains(&"grant_standing_prune_policy"));
    assert!(!prune_runner.contains(&"promote_standing_prune_policy"));

    let attest_verifier = find_actions("attest_verifier");
    assert_eq!(
        attest_verifier,
        vec!["record_key_canary", "record_restore_attestation"]
    );
}
