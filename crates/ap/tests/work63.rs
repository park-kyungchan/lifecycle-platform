//! SQL behavior assertions for `work@63`:
//! `v3_host_restore` standing policies admit `units-closed-gt7d` and `deliver-reviews-gt7d`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use serde_json::{Value, json};
use std::process::Command;

const SCHEMA: &str = include_str!("../../../ontology/work.schema.json");
const FIVE_V3_CLASSES: &[&str] = &[
    "task-dirs",
    "evals-gt7d",
    "units-closed-gt7d",
    "deliver-reviews-gt7d",
    "corpus-releases-old",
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
        stdin
            .write_all(&serde_json::to_vec(payload).unwrap())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "python3 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn scope_args(profile: &str, classes: Value, grace_days: i64) -> Value {
    json!({
        "verification_profile": profile,
        "classes": serde_json::to_string(&classes).unwrap(),
        "grace_days": grace_days,
        "max_bytes_per_cycle": 1024,
        "max_bytes_per_day": 2048,
        "max_files_per_cycle": 10,
        "canary_max_age_days": 30,
        "allowed_recipient_keyids": serde_json::to_string(&json!(["0123456789ABCDEF"])).unwrap(),
    })
}

// spec: specs/ap/archive.md#R49
#[test]
fn work63_scope_valid_drive_classes() {
    let s: Value = serde_json::from_str(SCHEMA).unwrap();
    let scope_sql = s["functions"]["sql_policy_scope_valid"]["sql"]
        .as_str()
        .unwrap();

    let cases: Vec<(Value, &str)> = vec![
        (
            scope_args("v3_host_restore", json!(["units-closed-gt7d"]), 1),
            "ok",
        ),
        (
            scope_args("v3_host_restore", json!(["units-closed-gt7d"]), 7),
            "ok",
        ),
        (
            scope_args("v3_host_restore", json!(["deliver-reviews-gt7d"]), 1),
            "ok",
        ),
        (
            scope_args("v3_host_restore", json!(["deliver-reviews-gt7d"]), 7),
            "ok",
        ),
        (
            scope_args("v3_host_restore", json!(FIVE_V3_CLASSES), 1),
            "ok",
        ),
        (
            scope_args("v3_host_restore", json!(FIVE_V3_CLASSES), 7),
            "ok",
        ),
        (
            scope_args("v3_host_restore", json!(["codex-homes"]), 1),
            "upload_only_class",
        ),
        (
            scope_args("v1_ciphertext_proof", json!(["deliver-reviews-gt7d"]), 7),
            "upload_only_class",
        ),
        (
            scope_args("v2_pc_decrypt_attest", json!(["deliver-reviews-gt7d"]), 7),
            "upload_only_class",
        ),
        (
            scope_args("v3_host_restore", json!(FIVE_V3_CLASSES), 0),
            "v3_grace_too_short",
        ),
    ];

    let script = r#"
import datetime, json, sqlite3, sys
data = json.load(sys.stdin)
db = sqlite3.connect(":memory:")
db.create_function("ont_day", 1, lambda ts: datetime.datetime.fromtimestamp(int(ts), datetime.timezone.utc).strftime("%Y-%m-%d"))
got = [db.execute(data["scope_sql"], c).fetchone()[0] for c in data["cases"]]
print(json.dumps(got))
"#;
    let payload = json!({
        "scope_sql": scope_sql,
        "cases": cases.iter().map(|(c, _)| c).collect::<Vec<_>>(),
    });
    let res = run_py(script, &payload);
    let got = res.as_array().unwrap();
    for (i, ((args, want), actual)) in cases.iter().zip(got.iter()).enumerate() {
        assert_eq!(actual.as_str().unwrap(), *want, "scope case {i}: {args}");
    }
}

// spec: specs/ap/archive.md#R49
#[test]
fn work63_gate_deliver_reviews_gt7d() {
    let s: Value = serde_json::from_str(SCHEMA).unwrap();
    let gate_sql = s["functions"]["sql_auto_prune_gate_ok"]["sql"]
        .as_str()
        .unwrap();

    let script = r#"
import datetime, json, sqlite3, sys
data = json.load(sys.stdin)
db = sqlite3.connect(":memory:")
db.create_function("ont_day", 1, lambda ts: datetime.datetime.fromtimestamp(int(ts), datetime.timezone.utc).strftime("%Y-%m-%d"))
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
  ("pv3-with","active","enforce","2027-01-01T00:00:00Z",
   json.dumps(["task-dirs","deliver-reviews-gt7d"]),
   "v3_host_restore",1,1024,2048,10,"[]",json.dumps(["0123456789ABCDEF"]),30),
)
db.execute(
  "INSERT INTO object_standing_prune_policy VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
  ("pv3-without","active","enforce","2027-01-01T00:00:00Z",
   json.dumps(["task-dirs"]),
   "v3_host_restore",1,1024,2048,10,"[]",json.dumps(["0123456789ABCDEF"]),30),
)
for k, cls in (("td","task-dirs"),("dr","deliver-reviews-gt7d")):
  db.execute(
    "INSERT INTO object_offload_archive VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    (k,f"ap-archive:{cls}:{k}",cls,"restorable","a"*64,"rem","b"*32,100,"2026-11-01T00:00:00Z",100,1,
     "2026-11-01T00:00:00Z",None,None,None,0,"c"*64,"0123456789ABCDEF","d"*64),
  )
now = 1796083200  # 2026-12-01T00:00:00Z
def gate(pk, wt):
  return db.execute(data["gate_sql"], {"policy_key": pk, "archive_word_target": wt, "bytes_freed": 100, "now": now}).fetchone()[0]
print(json.dumps({
  "td_with": gate("pv3-with", "ap-archive:task-dirs:td"),
  "dr_with": gate("pv3-with", "ap-archive:deliver-reviews-gt7d:dr"),
  "dr_without": gate("pv3-without", "ap-archive:deliver-reviews-gt7d:dr"),
}))
"#;
    let res = run_py(script, &json!({ "gate_sql": gate_sql }));
    assert_eq!(res["td_with"].as_str().unwrap(), "ok");
    assert_eq!(
        res["dr_with"].as_str().unwrap(),
        res["td_with"].as_str().unwrap()
    );
    assert_eq!(res["dr_without"].as_str().unwrap(), "class_not_in_policy");
}
