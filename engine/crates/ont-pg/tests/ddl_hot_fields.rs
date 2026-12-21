#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Unit tests for Wave 10 Track A `hot_fields` DDL generation, pack-version
//! guards (`F4-1`), scratch DB check (`N4-5`), zero-index-packer invariant
//! (`N4-7`), and `DdlState` transitions.
use ont_core::schema::Schema;
use ont_pg::ddl::{
    DdlMode, DdlState, HOT_PACK_FN_NAME, HOT_PACK_VERSION, ddl_digest, hot_column_expr,
    install_ddl, install_ddl_with_mode, leaf_index_specs, pack_function_sql, revoke_packer_sql,
};
use ont_pg::ddl_ops::{BACKUP_MAX_AGE_SECS, BACKUP_MAX_FUTURE_SKEW_SECS, is_scratch_db_name};

fn sample_schema() -> Schema {
    Schema::parse(
        br#"{
            "format": "ontology-schema/v1",
            "domain": "desk",
            "version": 1,
            "namespace": {"instance": "test", "account": "root"},
            "value_types": {
                "task_status": {"base": "string", "enum": ["open", "done"]}
            },
            "object_types": {
                "desk_task": {
                    "owner": "ontology",
                    "primary_key": {"from": "$action_id"},
                    "properties": {
                        "title": {"type": "string", "required": true},
                        "status": {"type": {"value_type": "task_status"}, "required": true},
                        "due": {"type": "integer", "required": false},
                        "urgent": {"type": "boolean", "required": false},
                        "owner": {"type": {"ref": "desk_person"}, "required": false},
                        "helpers": {"type": {"array": {"ref": "desk_person"}}, "required": false}
                    }
                },
                "desk_person": {
                    "owner": "ontology",
                    "primary_key": {"from": "$action_id"},
                    "properties": {
                        "name": {"type": "string", "required": true}
                    }
                }
            },
            "link_types": {
                "task_owner": {
                    "from": "desk_task",
                    "via": "owner",
                    "to": "desk_person",
                    "cardinality": "many_to_one",
                    "names": {"forward": "owner", "reverse": "tasks"}
                },
                "task_helpers": {
                    "from": "desk_task",
                    "via": "helpers",
                    "to": "desk_person",
                    "cardinality": "many_to_many",
                    "names": {"forward": "helpers", "reverse": "helping"}
                }
            }
        }"#,
    )
    .expect("valid sample schema")
}

#[test]
fn preserve_packer_never_emits_create_or_replace_on_packer_or_trigger_fn() {
    // spec: specs/ont/store-pg.md#R44
    let s = sample_schema();
    let ddl = install_ddl_with_mode(
        &s,
        "scratch",
        "ont_desk",
        Some("desk_reader"),
        DdlMode::HotFields {
            preserve_packer: true,
        },
    )
    .expect("hot ddl");
    for stmt in &ddl {
        let up = stmt.to_ascii_uppercase();
        if up.contains("CREATE OR REPLACE FUNCTION") {
            assert!(
                !stmt.contains("ont_pack_hot_fields") && !stmt.contains("ont_heads_hot_fields_fn"),
                "F4-1 violation: preserve_packer emitted CREATE OR REPLACE: {stmt}"
            );
        }
    }
    assert!(
        ddl.iter()
            .any(|x| x.contains("REVOKE ALL ON FUNCTION") && x.contains("ont_pack_hot_fields")),
        "packer revoke must remain present"
    );
    assert!(
        ddl.iter().any(|x| x.contains("SET STORAGE PLAIN")),
        "hot_fields STORAGE PLAIN guard must be emitted"
    );
}

#[test]
fn index_expressions_never_call_packer_function() {
    let s = sample_schema();
    let specs = leaf_index_specs(&s, "ont_desk", true).expect("leaf specs");
    assert!(!specs.is_empty());
    for spec in &specs {
        assert!(
            !spec.expr.contains(HOT_PACK_FN_NAME),
            "N4-7 violation: index {} references packer: {}",
            spec.canonical_name,
            spec.expr
        );
        assert!(spec.tag.starts_with("ont-idx:v2:"));
    }
}

#[test]
fn hot_column_expr_preserves_r12_boolean_cast_parity() {
    let s = sample_schema();
    let ty = &s.object_types["desk_task"].properties["urgent"].ty;
    let expr = hot_column_expr(&s, "urgent", ty);
    assert!(
        expr.starts_with("CAST(CAST((") && expr.ends_with(") AS boolean) AS integer)"),
        "expected R12 boolean cast parity: {expr}"
    );
}

#[test]
fn pack_function_uses_collate_c_and_empty_search_path() {
    let sqls = pack_function_sql("ont_desk").expect("pack sql");
    assert_eq!(sqls.len(), 2);
    assert!(sqls[0].contains("SET search_path = ''"));
    assert!(sqls[0].contains("IMMUTABLE STRICT PARALLEL SAFE"));
    assert!(sqls[0].contains("COLLATE \"C\""));
    assert!(sqls[0].contains("OPERATOR(pg_catalog.||)"));
    assert!(sqls[0].contains("OPERATOR(pg_catalog.->)"));
    assert!(sqls[0].contains("OPERATOR(pg_catalog.#>>)"));
    assert!(sqls[0].contains("OPERATOR(pg_catalog.-)"));
    assert!(sqls[0].contains("COALESCE("));
    assert!(!sqls[0].contains("pg_catalog.coalesce"));
    // W10C-N1: STRICT handles SQL NULL before entering body.
    assert!(!sqls[0].contains("p_fields IS NULL"));
    // W10C-F2: real ont-core::Id JSON shape.
    for field in [
        "object_type",
        "namespace",
        "instance",
        "account",
        "native_key",
    ] {
        assert!(
            sqls[0].contains(&format!("'{field}'")),
            "missing Id field {field} in packer v2 SQL"
        );
    }
    // W10C-F3: temporary v_pref_x_rem and no unsound failure-pruning.
    assert!(sqls[0].contains("v_pref_x_rem"));
    assert!(!sqls[0].contains("v_tier_failed"));
    // Single-source Rust constants interpolated into SQL.
    assert!(sqls[0].contains("CONSTANT integer := 2400;"));
    assert!(sqls[0].contains("CONSTANT integer := 512;"));
    assert!(sqls[0].contains("CONSTANT integer := 64;"));
    assert!(sqls[0].contains("CONSTANT integer := 256;"));
    assert!(sqls[1].contains("ont-pack:v2:"));
}

#[test]
fn revoke_packer_sql_revokes_public_and_reader() {
    let rev = revoke_packer_sql("ont_desk", Some("desk_reader")).expect("revoke");
    assert_eq!(rev.len(), 2);
    assert!(rev[0].contains("FROM PUBLIC"));
    assert!(rev[1].contains("FROM \"desk_reader\""));
}

#[test]
fn scratch_db_name_matches_ap_pg_pattern() {
    assert!(is_scratch_db_name("rehearse_w10_1"));
    assert!(is_scratch_db_name("rehearse_verify_12345_1797714000"));
    assert!(!is_scratch_db_name("corpus"));
    assert!(!is_scratch_db_name("work"));
    assert!(!is_scratch_db_name("rehearse_"));
    assert!(!is_scratch_db_name("rehearse_UPPER"));
    assert!(!is_scratch_db_name("rehearse-bad"));
    assert!(!is_scratch_db_name(&format!("rehearse_{}", "a".repeat(55))));
}

#[test]
fn ddl_state_round_trip_and_intermediate_guard() {
    for phase in [
        "backfilling",
        "validating_not_null",
        "swapping",
        "rolling_back",
    ] {
        let st = DdlState {
            format: "ont_ddl_state_v1".into(),
            ddl_digest: None,
            hot_pack_version: HOT_PACK_VERSION,
            schema_version: 57,
            schema_sha256: "a".repeat(64),
            reader_role: None,
            phase: phase.into(),
            backfill_mode: Some("null_only".into()),
            backfill_cursor: Some(("unit".into(), "k1".into())),
            needs_full_recompute: false,
            hold_auto_reactivate: false,
            rollback_reason: Some("pack_upgrade".into()),
            target_pack_version: Some(HOT_PACK_VERSION),
            updated_at: 1_797_714_000,
        };
        assert!(st.is_intermediate(), "{phase} must be intermediate");
        let raw = st.to_json().to_string();
        let parsed = DdlState::parse_comment(&raw).expect("parse back");
        assert_eq!(parsed, st);
    }
    // Backward compatibility: parse legacy v1 comment lacking rollback_reason & target_pack_version.
    let v1_raw = format!(
        r#"{{"format":"ont_ddl_state_v1","ddl_digest":"{}","hot_pack_version":1,"schema_version":57,"schema_sha256":"{}","reader_role":null,"phase":"active","backfill_mode":null,"backfill_cursor":null,"needs_full_recompute":false,"hold_auto_reactivate":false,"updated_at":1797714000}}"#,
        "b".repeat(64),
        "a".repeat(64)
    );
    let v1_parsed = DdlState::parse_comment(&v1_raw).expect("parse legacy v1 comment");
    assert_eq!(v1_parsed.hot_pack_version, 1);
    assert_eq!(v1_parsed.rollback_reason, None);
    assert_eq!(v1_parsed.target_pack_version, None);

    let active = DdlState {
        format: "ont_ddl_state_v1".into(),
        ddl_digest: Some("b".repeat(64)),
        hot_pack_version: HOT_PACK_VERSION,
        schema_version: 57,
        schema_sha256: "a".repeat(64),
        reader_role: None,
        phase: "active".into(),
        backfill_mode: None,
        backfill_cursor: None,
        needs_full_recompute: false,
        hold_auto_reactivate: false,
        rollback_reason: None,
        target_pack_version: None,
        updated_at: 1_797_714_000,
    };
    assert!(!active.is_intermediate());
    assert_eq!(BACKUP_MAX_FUTURE_SKEW_SECS, 60);
    assert_eq!(BACKUP_MAX_AGE_SECS, 21_600);
}

#[test]
fn ddl_digest_is_deterministic_and_mode_sensitive() {
    let s = sample_schema();
    let d_hot = ddl_digest(&s, &"a".repeat(64), "ont_desk", None, HOT_PACK_VERSION).unwrap();
    let d_hot2 = ddl_digest(&s, &"a".repeat(64), "ont_desk", None, HOT_PACK_VERSION).unwrap();
    let d_leg = ddl_digest(&s, &"a".repeat(64), "ont_desk", None, 0).unwrap();
    assert_eq!(d_hot, d_hot2);
    assert_ne!(d_hot, d_leg);
    // Legacy install_ddl works with explicit database parameter.
    let legacy = install_ddl(&s, "scratch", "ont_desk", None).unwrap();
    assert!(!legacy.iter().any(|x| x.contains("ont_pack_hot_fields")));
}

#[test]
fn install_ddl_forbids_kcpalantir_ro_as_reader_role_on_work() {
    let s = sample_schema();
    let err = install_ddl_with_mode(
        &s,
        "scratch",
        "work",
        Some("kcpalantir_ro"),
        DdlMode::HotFields {
            preserve_packer: false,
        },
    )
    .expect_err("must refuse kcpalantir_ro on work");
    assert_eq!(err.code, "store_failure");
}

#[test]
fn ddl_ops_enforces_w10c_f5_f6_f9_f11_guards() {
    let src = include_str!("../src/ddl_ops.rs");
    assert!(src.contains("pg_catalog.pg_get_statisticsobjdef(x.oid)"));
    assert!(!src.contains("pg_get_statisticsextdef"));
    assert!(src.contains("pg_rollback_held"));
    assert!(src.contains("pg_pack_version_downgrade"));
    assert!(src.contains("is_forward_intermediate"));
    assert!(src.contains("kcpalantir_ro must never be configured as reader_role on work"));
    assert!(src.contains("expected_hot_pack_version"));
    assert!(src.contains("pack_upgrade_required"));
    assert!(src.contains("pack_version_newer"));
}
