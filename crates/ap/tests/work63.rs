//! Schema contract and SQL behavior assertions for `work@63`:
//! `agy-homes` and `pg-ddl-backups`, 13-class `v3_host_restore` allowlist,
//! `grace_days >= 0` and v3-only caps, and `upload_only_class` skipped only for v3.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use serde_json::{Value, json};
use std::process::Command;

const SCHEMA: &str = include_str!("../../../ontology/work.schema.json");

const V3_CLASSES: &[&str] = &[
    "session-records",
    "task-dirs",
    "evals-gt7d",
    "units-closed-gt7d",
    "corpus-releases-old",
    "archive-cold",
    "pg-dumps-old",
    "agy-sessions",
    "codex-homes",
    "deliver-reviews-gt7d",
    "claude-homes",
    "agy-homes",
    "pg-ddl-backups",
];

fn run_py(script: &str, payload: &Value) -> Value {
    let mut child = Command::new("python3")
        .args(["-I", "-B", "-c", script])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(&serde_json::to_vec(payload).unwrap()).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "python3 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

// spec: specs/ap/archive.md#R49
#[test]
fn work63_schema_version_and_archive_class_enum() {
    let s: Value = serde_json::from_str(SCHEMA).unwrap();
    assert!(s["version"].as_u64().unwrap() >= 63);
    let cls: Vec<&str> = s["value_types"]["archive_class_kind"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(cls.len(), 16);
    assert!(cls.contains(&"agy-homes"));
    assert!(cls.contains(&"pg-ddl-backups"));
}

// spec: specs/ap/archive.md#R49
#[test]
fn work63_scope_valid_and_gate_behavior() {
    let s: Value = serde_json::from_str(SCHEMA).unwrap();
    let scope_sql = s["functions"]["sql_policy_scope_valid"]["sql"]
        .as_str()
        .unwrap();
    let gate_sql = s["functions"]["sql_auto_prune_gate_ok"]["sql"]
        .as_str()
        .unwrap();

    let kid = "0123456789ABCDEF";
    let mut scope_cases: Vec<(Value, &str)> = Vec::new();
    let mk_scope = |profile: &str,
                    classes: Value,
                    grace: i64,
                    cyc: i64,
                    day: i64,
                    files: i64,
                    canary: i64,
                    kids: Value| {
        json!({
            "verification_profile": profile,
            "classes": serde_json::to_string(&classes).unwrap(),
            "grace_days": grace,
            "max_bytes_per_cycle": cyc,
            "max_bytes_per_day": day,
            "max_files_per_cycle": files,
            "canary_max_age_days": canary,
            "allowed_recipient_keyids": serde_json::to_string(&kids).unwrap(),
        })
    };

    // New classes admitted for v3 and refused for v1/v2 with class_requires_v3.
    for cls in ["agy-homes", "pg-ddl-backups"] {
        scope_cases.push((
            mk_scope("v3_host_restore", json!([cls]), 0, 1024, 2048, 10, 30, json!([kid])),
            "ok",
        ));
        scope_cases.push((
            mk_scope("v1_ciphertext_proof", json!([cls]), 7, 1024, 2048, 10, 30, json!([kid])),
            "class_requires_v3",
        ));
        scope_cases.push((
            mk_scope("v2_pc_decrypt_attest", json!([cls]), 7, 1024, 2048, 10, 30, json!([kid])),
            "class_requires_v3",
        ));
    }
    // All 13 v3 classes admitted together; excluded three refused.
    scope_cases.push((
        mk_scope("v3_host_restore", json!(V3_CLASSES), 0, 1024, 2048, 10, 30, json!([kid])),
        "ok",
    ));
    for cls in ["ont-v2-frozen", "pg-hot-dumps-old", "rebuildable"] {
        scope_cases.push((
            mk_scope("v3_host_restore", json!([cls]), 0, 1024, 2048, 10, 30, json!([kid])),
            "class_not_allowed_for_v3",
        ));
    }
    // Grace days.
    scope_cases.push((
        mk_scope("v3_host_restore", json!(["agy-homes"]), 0, 1024, 2048, 10, 30, json!([kid])),
        "ok",
    ));
    scope_cases.push((
        mk_scope("v3_host_restore", json!(["agy-homes"]), -1, 1024, 2048, 10, 30, json!([kid])),
        "grace_negative",
    ));
    scope_cases.push((
        mk_scope("v1_ciphertext_proof", json!(["evals-gt7d"]), 0, 1024, 2048, 10, 30, json!([kid])),
        "v1_grace_too_short",
    ));
    scope_cases.push((
        mk_scope("v2_pc_decrypt_attest", json!(["task-dirs"]), 0, 1024, 2048, 10, 30, json!([kid])),
        "ok",
    ));
    scope_cases.push((
        mk_scope("v2_pc_decrypt_attest", json!(["task-dirs"]), -1, 1024, 2048, 10, 30, json!([kid])),
        "grace_negative",
    ));
    // Bounds at edge and one above for v3 alone.
    scope_cases.push((
        mk_scope("v3_host_restore", json!(["agy-homes"]), 0, 21_474_836_480, 68_719_476_736, 300_000, 30, json!([kid])),
        "ok",
    ));
    scope_cases.push((
        mk_scope("v3_host_restore", json!(["agy-homes"]), 0, 21_474_836_481, 68_719_476_736, 10, 30, json!([kid])),
        "bytes_cycle_out_of_bounds",
    ));
    scope_cases.push((
        mk_scope("v3_host_restore", json!(["agy-homes"]), 0, 1024, 68_719_476_737, 10, 30, json!([kid])),
        "bytes_day_out_of_bounds",
    ));
    scope_cases.push((
        mk_scope("v3_host_restore", json!(["agy-homes"]), 0, 1024, 2048, 300_001, 30, json!([kid])),
        "files_cycle_out_of_bounds",
    ));
    // Table of old calls with equal answers in 62 and 63.
    let old_calls: &[(&str, Value, i64, i64, i64, i64, i64, Value, &str)] = &[
        ("v1_ciphertext_proof", json!(["evals-gt7d"]), 7, 5_368_709_120, 10_737_418_240, 50_000, 30, json!([kid]), "ok"),
        ("v1_ciphertext_proof", json!(["evals-gt7d"]), 7, 5_368_709_121, 10_737_418_240, 10, 30, json!([kid]), "bytes_cycle_out_of_bounds"),
        ("v1_ciphertext_proof", json!(["evals-gt7d"]), 7, 1024, 10_737_418_241, 10, 30, json!([kid]), "bytes_day_out_of_bounds"),
        ("v1_ciphertext_proof", json!(["evals-gt7d"]), 7, 1024, 2048, 50_001, 30, json!([kid]), "files_cycle_out_of_bounds"),
        ("v1_ciphertext_proof", json!(["evals-gt7d"]), 6, 1024, 2048, 10, 30, json!([kid]), "v1_grace_too_short"),
        ("v1_ciphertext_proof", json!(["task-dirs"]), 7, 1024, 2048, 10, 30, json!([kid]), "class_a_requires_v2"),
        ("v1_ciphertext_proof", json!(["codex-homes"]), 7, 1024, 2048, 10, 30, json!([kid]), "upload_only_class"),
        ("v1_ciphertext_proof", json!(["claude-homes"]), 7, 1024, 2048, 10, 30, json!([kid]), "class_requires_v3"),
        ("v2_pc_decrypt_attest", json!(["task-dirs"]), 0, 5_368_709_120, 10_737_418_240, 50_000, 30, json!([kid]), "ok"),
        ("v2_pc_decrypt_attest", json!(["task-dirs"]), 0, 5_368_709_121, 10_737_418_240, 10, 30, json!([kid]), "bytes_cycle_out_of_bounds"),
        ("v2_pc_decrypt_attest", json!(["task-dirs"]), 0, 1024, 10_737_418_241, 10, 30, json!([kid]), "bytes_day_out_of_bounds"),
        ("v2_pc_decrypt_attest", json!(["task-dirs"]), 0, 1024, 2048, 50_001, 30, json!([kid]), "files_cycle_out_of_bounds"),
        ("v2_pc_decrypt_attest", json!(["codex-homes"]), 7, 1024, 2048, 10, 30, json!([kid]), "upload_only_class"),
        ("v2_pc_decrypt_attest", json!(["deliver-reviews-gt7d"]), 7, 1024, 2048, 10, 30, json!([kid]), "upload_only_class"),
        ("v2_pc_decrypt_attest", json!(["claude-homes"]), 7, 1024, 2048, 10, 30, json!([kid]), "class_requires_v3"),
        ("v2_pc_decrypt_attest", json!([]), 7, 1024, 2048, 10, 30, json!([kid]), "empty_classes"),
        ("v2_pc_decrypt_attest", json!(["task-dirs"]), 0, 1024, 2048, 10, 31, json!([kid]), "canary_age_out_of_bounds"),
        ("v2_pc_decrypt_attest", json!(["task-dirs"]), 0, 1024, 2048, 10, 30, json!([]), "empty_keyids"),
        ("v2_pc_decrypt_attest", json!(["task-dirs"]), 0, 1024, 2048, 10, 30, json!(["0000000000000000"]), "wildcard_keyid"),
    ];
    for (p, c, g, cyc, day, f, can, ks, want) in old_calls {
        scope_cases.push((
            mk_scope(p, c.clone(), *g, *cyc, *day, *f, *can, ks.clone()),
            want,
        ));
    }

    let script = r#"
import datetime, json, sqlite3, sys
data = json.load(sys.stdin)
db = sqlite3.connect(":memory:")
db.create_function("ont_day", 1, lambda ts: datetime.datetime.fromtimestamp(int(ts), datetime.timezone.utc).strftime("%Y-%m-%d"))
scope_got = [db.execute(data["scope_sql"], c).fetchone()[0] for c in data["scope_cases"]]
db.executescript("""
CREATE TABLE object_standing_prune_policy(
  _key TEXT, status TEXT, mode TEXT, expires_at TEXT, classes TEXT,
  verification_profile TEXT, grace_days INTEGER, max_bytes_per_cycle INTEGER,
  max_bytes_per_day INTEGER, max_files_per_cycle INTEGER, disregarded_holds TEXT,
  allowed_recipient_keyids TEXT, canary_max_age_days INTEGER
);
CREATE TABLE object_offload_archive(
  _key TEXT, word_target TEXT, archive_class TEXT, state TEXT, sha256 TEXT,
  remote_id TEXT, md5 TEXT, remote_bytes INTEGER, updated_at TEXT, bytes INTEGER,
  files INTEGER, verified_at TEXT, bytes_freed INTEGER, prune_policy_id TEXT,
  attestation_id TEXT, legacy_v2_only INTEGER, ciphertext_sha256 TEXT,
  recipient_keyid TEXT, pipeline_digest TEXT
);
CREATE TABLE object_hold(_key TEXT, status TEXT, subject TEXT);
CREATE TABLE object_restore_attestation(
  _key TEXT, kind TEXT, archive TEXT, archive_class TEXT, manifest_sha256 TEXT,
  ciphertext_sha256 TEXT, recipient_keyid TEXT, pipeline_digest TEXT,
  legacy_source INTEGER, recorded_at TEXT
);
""")
db.execute(
  "INSERT INTO object_standing_prune_policy VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
  ("pv3","active","enforce","2027-01-01T00:00:00Z",json.dumps(["codex-homes","deliver-reviews-gt7d"]),
   "v3_host_restore",0,21474836480,68719476736,300000,"[]",json.dumps(["0123456789ABCDEF"]),30),
)
db.execute(
  "INSERT INTO object_standing_prune_policy VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
  ("pv2","active","enforce","2027-01-01T00:00:00Z",json.dumps(["codex-homes","deliver-reviews-gt7d"]),
   "v2_pc_decrypt_attest",0,5368709120,10737418240,50000,"[]",json.dumps(["0123456789ABCDEF"]),30),
)
for k, cls in (("cx","codex-homes"),("dr","deliver-reviews-gt7d")):
  db.execute(
    "INSERT INTO object_offload_archive VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    (k,f"ap-archive:{cls}:{k}",cls,"restorable","a"*64,"rem","b"*32,100,"2026-12-01T00:00:00Z",100,1,
     "2026-12-01T00:00:00Z",None,None,None,0,None,None,None),
  )
now = 1796083200
gate_got = [
  db.execute(data["gate_sql"], {"policy_key": pk, "archive_word_target": wt, "bytes_freed": 100, "now": now}).fetchone()[0]
  for pk, wt in (
    ("pv3","ap-archive:codex-homes:cx"),
    ("pv3","ap-archive:deliver-reviews-gt7d:dr"),
    ("pv2","ap-archive:codex-homes:cx"),
    ("pv2","ap-archive:deliver-reviews-gt7d:dr"),
  )
]
print(json.dumps({"scope": scope_got, "gate": gate_got}))
"#;
    let payload = json!({
        "scope_sql": scope_sql,
        "gate_sql": gate_sql,
        "scope_cases": scope_cases.iter().map(|(c, _)| c).collect::<Vec<_>>(),
    });
    let res = run_py(script, &payload);
    let got_scope = res["scope"].as_array().unwrap();
    for (i, ((args, want), got)) in scope_cases.iter().zip(got_scope.iter()).enumerate() {
        assert_eq!(got.as_str().unwrap(), *want, "scope case {i}: {args}");
    }
    let got_gate: Vec<&str> = res["gate"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        got_gate,
        vec!["ok", "ok", "upload_only_class", "upload_only_class"]
    );
}
