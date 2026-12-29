#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Cutover freeze (`<store>/freeze.json`, H2 step 1) and soak schema-freeze
//! (`<store>/schema-freeze.json`, H11 a / H12 a) guards.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const FIXTURE: &[u8] = include_bytes!("fixtures/action-work.json");
const NOW: u64 = 1_766_000_000;

struct TempStore {
    root: PathBuf,
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl TempStore {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "ont-freeze-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("store")).unwrap();
        Self { root }
    }

    fn dir(&self) -> PathBuf {
        self.root.join("store")
    }

    fn write_schema(&self, name: &str, domain: &str, version: u64) -> String {
        let path = self.root.join(name);
        let schema = if domain == "work" {
            let mut s: Value = serde_json::from_slice(FIXTURE).unwrap();
            s["version"] = json!(version);
            s
        } else {
            json!({
                "format": "ontology-schema/v1",
                "domain": domain,
                "version": version,
                "namespace": {"instance": "vps://palantirkc", "account": "root"},
                "scope_keys": [],
                "value_types": {},
                "sources": {},
                "object_types": {
                    "item": {
                        "description": "An item in another domain.",
                        "owner": "ontology",
                        "primary_key": {"from": "$action_id"},
                        "title": "label",
                        "properties": {
                            "label": {"type": "string", "required": true}
                        }
                    }
                },
                "link_types": {},
                "action_types": {},
                "functions": {}
            })
        };
        std::fs::write(&path, serde_json::to_vec_pretty(&schema).unwrap()).unwrap();
        path.display().to_string()
    }

    fn run(&self, args: &[&str], body: &Value) -> ont::Outcome {
        let mut a: Vec<String> = vec![
            "--sql-store".into(),
            self.dir().display().to_string(),
            "--now".into(),
            NOW.to_string(),
        ];
        a.extend(args.iter().map(|s| s.to_string()));
        ont::run(&a, body.to_string().as_bytes(), 0, 0)
    }

    fn install_work_v1(&self) {
        let v1 = self.write_schema("work-v1.json", "work", 1);
        let out = self.run(&["schema", "install", &v1], &json!({}));
        assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    }

    fn probe_apply(&self, request_id: &str) -> ont::Outcome {
        self.run(
            &["action", "apply"],
            &json!({
                "action_type": "create_probe",
                "request_id": request_id,
                "parameters": {"kind": "k", "note": "n", "count": 1}
            }),
        )
    }

    fn probe_batch(&self, request_id: &str) -> ont::Outcome {
        self.run(
            &["action", "batch"],
            &json!({
                "request_id": request_id,
                "actions": [{
                    "action_type": "create_probe",
                    "request_id": format!("{request_id}-1"),
                    "parameters": {"kind": "k", "note": "n", "count": 1}
                }]
            }),
        )
    }
}

fn json_out(out: &ont::Outcome) -> Value {
    serde_json::from_str(out.stdout.trim())
        .unwrap_or_else(|_| panic!("invalid json: stdout={} stderr={}", out.stdout, out.stderr))
}

fn remove_any(path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
            std::fs::remove_dir_all(path).unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }
}

#[test]
fn absent_flags_allow_normal_reads_and_writes() {
    let t = TempStore::new();
    t.install_work_v1();

    let applied = t.probe_apply("req-normal-1");
    assert_eq!(applied.code, 0, "{} {}", applied.stdout, applied.stderr);
    assert_eq!(json_out(&applied)["status"], "ok");

    let described = t.run(&["describe"], &json!({}));
    assert_eq!(
        described.code, 0,
        "{} {}",
        described.stdout, described.stderr
    );

    let searched = t.run(&["search"], &json!({"object_type": "probe", "limit": 10}));
    assert_eq!(searched.code, 0, "{} {}", searched.stdout, searched.stderr);
    assert_eq!(
        json_out(&searched)["result"]["objects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn freeze_flag_allows_reads_and_backup_while_refusing_writes_without_logging() {
    let t = TempStore::new();
    t.install_work_v1();
    let applied = t.probe_apply("req-before-freeze");
    assert_eq!(applied.code, 0, "{} {}", applied.stdout, applied.stderr);
    let created_id = json_out(&applied)["result"]["edits"][0]["id"].clone();
    assert!(
        created_id.is_object(),
        "expected object id in edits: {}",
        applied.stdout
    );

    let work_bytes_before = std::fs::read(t.dir().join("work.sqlite")).unwrap();

    // Put freeze.json in place.
    std::fs::write(
        t.dir().join("freeze.json"),
        serde_json::to_vec(&json!({"reason": "cutover"})).unwrap(),
    )
    .unwrap();

    // Reads and backup stay available while frozen.
    for (args, body) in [
        (&["describe"][..], json!({})),
        (&["get"][..], json!({"id": created_id})),
        (
            &["search"][..],
            json!({"object_type": "probe", "limit": 10}),
        ),
        (
            &["around"][..],
            json!({"from": {"object_type": "note"}, "path": ["note_task"]}),
        ),
        (
            &["aggregate"][..],
            json!({"object_type": "probe", "group_by": [], "metrics": ["count"]}),
        ),
        (&["log"][..], json!({})),
        (&["backup"][..], json!({})),
    ] {
        let out = t.run(args, &body);
        assert_eq!(
            out.code, 0,
            "expected read/backup {:?} to pass while frozen: stdout={} stderr={}",
            args, out.stdout, out.stderr
        );
    }

    // Mutating operations refuse with store_frozen.
    let v2 = t.write_schema("work-v2.json", "work", 2);
    for (label, out) in [
        ("action apply", t.probe_apply("req-during-freeze")),
        ("action batch", t.probe_batch("batch-during-freeze")),
        ("index", t.run(&["index"], &json!({}))),
        (
            "schema install",
            t.run(&["schema", "install", &v2], &json!({})),
        ),
    ] {
        assert_eq!(
            out.code, 2,
            "{label} should refuse while frozen: {} {}",
            out.stdout, out.stderr
        );
        let ans = json_out(&out);
        assert_eq!(ans["status"], "refused", "{label}: {ans}");
        assert_eq!(ans["code"], "store_frozen", "{label}: {ans}");
    }

    // work.sqlite was not mutated (not even a refused action_log row).
    let work_bytes_after = std::fs::read(t.dir().join("work.sqlite")).unwrap();
    assert_eq!(work_bytes_before, work_bytes_after);

    // Removing freeze.json restores writes.
    std::fs::remove_file(t.dir().join("freeze.json")).unwrap();
    let resumed = t.probe_apply("req-after-unfreeze");
    assert_eq!(resumed.code, 0, "{} {}", resumed.stdout, resumed.stderr);
}

#[test]
fn empty_freeze_flag_still_blocks_writes_and_allows_reads() {
    let t = TempStore::new();
    t.install_work_v1();
    std::fs::write(t.dir().join("freeze.json"), b"").unwrap();

    assert_eq!(t.run(&["describe"], &json!({})).code, 0);
    let out = t.probe_apply("req-empty-freeze");
    assert_eq!(out.code, 2);
    assert_eq!(json_out(&out)["code"], "store_frozen");
}

#[test]
fn schema_freeze_allows_reads_applies_and_other_domains_while_never_auto_expiring() {
    let t = TempStore::new();
    t.install_work_v1();

    // Intentionally set until in the past (2020) — must NEVER auto-expire.
    std::fs::write(
        t.dir().join("schema-freeze.json"),
        serde_json::to_vec(&json!({
            "domains": ["work"],
            "until": "2020-01-01T00:00:00Z"
        }))
        .unwrap(),
    )
    .unwrap();

    // Reads and action applies work normally during soak.
    assert_eq!(t.run(&["describe"], &json!({})).code, 0);
    let applied = t.probe_apply("req-during-soak");
    assert_eq!(applied.code, 0, "{} {}", applied.stdout, applied.stderr);

    // schema install on frozen domain `work` is refused even past `until`.
    let v2 = t.write_schema("work-v2.json", "work", 2);
    let refused = t.run(&["schema", "install", &v2], &json!({}));
    assert_eq!(refused.code, 2, "{} {}", refused.stdout, refused.stderr);
    assert_eq!(json_out(&refused)["code"], "schema_frozen");

    // schema install on a non-frozen domain `other` succeeds.
    let other = t.write_schema("other-v1.json", "other", 1);
    let allowed = t.run(&["schema", "install", &other], &json!({}));
    assert_eq!(allowed.code, 0, "{} {}", allowed.stdout, allowed.stderr);

    // Removing schema-freeze.json unblocks schema install on `work`.
    std::fs::remove_file(t.dir().join("schema-freeze.json")).unwrap();
    let installed = t.run(&["schema", "install", &v2], &json!({}));
    assert_eq!(
        installed.code, 0,
        "{} {}",
        installed.stdout, installed.stderr
    );
}

#[test]
fn freeze_allows_validate_and_fn_without_mutating_sqlite_or_busy_jsonl() {
    use std::os::unix::fs::PermissionsExt;

    let t = TempStore::new();
    let mut schema: Value = serde_json::from_slice(FIXTURE).unwrap();
    schema["functions"] = json!({
        "probe_count": {
            "kind": "sql",
            "parameters": {},
            "returns": "integer",
            "sql": "SELECT count(*) FROM object_probe",
            "answer_bytes": 64
        }
    });
    schema["grants"][0]["functions"] = json!(["probe_count"]);
    let schema_path = t.root.join("work-fn-v1.json");
    std::fs::write(&schema_path, serde_json::to_vec_pretty(&schema).unwrap()).unwrap();
    let inst = t.run(
        &["schema", "install", &schema_path.display().to_string()],
        &json!({}),
    );
    assert_eq!(inst.code, 0, "{} {}", inst.stdout, inst.stderr);

    let applied = t.probe_apply("req-before-fn-freeze");
    assert_eq!(applied.code, 0, "{} {}", applied.stdout, applied.stderr);

    // Put an undecodable line in busy.jsonl (0600) to prove validate does not rewrite it while frozen.
    let busy_path = t.dir().join("busy.jsonl");
    let busy_before = b"not-json-line\n".to_vec();
    std::fs::write(&busy_path, &busy_before).unwrap();
    std::fs::set_permissions(&busy_path, std::fs::Permissions::from_mode(0o600)).unwrap();

    let work_bytes_before = std::fs::read(t.dir().join("work.sqlite")).unwrap();
    std::fs::write(t.dir().join("freeze.json"), b"{\"reason\":\"cutover\"}").unwrap();

    let val = t.run(
        &["action", "validate"],
        &json!({
            "action_type": "create_probe",
            "parameters": {"kind": "k", "note": "n", "count": 1}
        }),
    );
    assert_eq!(val.code, 0, "{} {}", val.stdout, val.stderr);
    assert_eq!(json_out(&val)["result"]["valid"], true);

    let fn_out = t.run(&["fn", "probe_count"], &json!({}));
    assert_eq!(fn_out.code, 0, "{} {}", fn_out.stdout, fn_out.stderr);
    assert_eq!(json_out(&fn_out)["answer"], 1);

    // Neither work.sqlite (no refused row, no fn_calls row) nor busy.jsonl changed.
    assert_eq!(
        std::fs::read(t.dir().join("work.sqlite")).unwrap(),
        work_bytes_before
    );
    assert_eq!(std::fs::read(&busy_path).unwrap(), busy_before);
}

#[test]
fn freeze_set_while_log_fn_calls_waits_commits_no_row() {
    use ont_sql::rusqlite::{Connection, OpenFlags};

    let t = TempStore::new();
    let mut schema: Value = serde_json::from_slice(FIXTURE).unwrap();
    schema["functions"] = json!({
        "probe_count": {
            "kind": "sql",
            "parameters": {},
            "returns": "integer",
            "sql": "SELECT count(*) FROM object_probe",
            "answer_bytes": 64
        }
    });
    schema["grants"][0]["functions"] = json!(["probe_count"]);
    let schema_path = t.root.join("work-fn-v1.json");
    std::fs::write(&schema_path, serde_json::to_vec_pretty(&schema).unwrap()).unwrap();
    assert_eq!(
        t.run(
            &["schema", "install", &schema_path.display().to_string()],
            &json!({}),
        )
        .code,
        0
    );
    assert_eq!(t.probe_apply("req-before-race").code, 0);

    let dir = t.dir();
    let holder =
        Connection::open_with_flags(dir.join("work.sqlite"), OpenFlags::SQLITE_OPEN_READ_WRITE)
            .unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let worker_dir = dir.clone();
    let handle = std::thread::spawn(move || {
        let args = vec![
            "--sql-store".to_string(),
            worker_dir.display().to_string(),
            "--now".to_string(),
            NOW.to_string(),
            "read".to_string(),
        ];
        let body = json!({
            "domain": "work",
            "reads": [{"op": "fn", "name": "probe_count", "request": {}}]
        })
        .to_string();
        ont::__with_read_hook(
            move |_| {
                let _ = tx.send(());
            },
            || ont::run(&args, body.as_bytes(), 0, 0),
        )
    });

    rx.recv().unwrap();
    // Wait until log_fn_calls has passed the pre-lock check_freeze and blocks on BEGIN IMMEDIATE.
    std::thread::sleep(std::time::Duration::from_millis(250));
    std::fs::write(dir.join("freeze.json"), b"{\"reason\":\"cutover\"}").unwrap();
    holder.execute_batch("ROLLBACK").unwrap();

    let out = handle.join().unwrap();
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    assert_eq!(json_out(&out)["answers"][0]["answer"]["answer"], 1);
    let logged: i64 = holder
        .query_row("SELECT count(*) FROM fn_calls", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        logged, 0,
        "fn_calls row committed after freeze.json appeared"
    );
}

#[test]
fn symlink_and_corrupt_freeze_flags_fail_closed() {
    let t = TempStore::new();
    t.install_work_v1();
    let v2 = t.write_schema("work-v2.json", "work", 2);
    let other = t.write_schema("other-v1.json", "other", 1);
    let target = t.root.join("target.json");
    std::fs::write(&target, b"{}").unwrap();

    let freeze = t.dir().join("freeze.json");
    // Symlink freeze.json -> store_path_is_symlink
    std::os::unix::fs::symlink(&target, &freeze).unwrap();
    let out = t.probe_apply("req-symlink-freeze");
    assert_eq!(out.code, 2, "{} {}", out.stdout, out.stderr);
    assert_eq!(json_out(&out)["code"], "store_path_is_symlink");
    remove_any(&freeze);

    // Corrupt, oversized, and directory freeze.json -> store_frozen
    let oversized = format!("{{\"pad\":\"{}\"}}", "x".repeat(4100));
    for (idx, kind) in ["corrupt", "oversized", "dir"].iter().enumerate() {
        match *kind {
            "corrupt" => std::fs::write(&freeze, b"{not json").unwrap(),
            "oversized" => std::fs::write(&freeze, oversized.as_bytes()).unwrap(),
            "dir" => std::fs::create_dir(&freeze).unwrap(),
            _ => unreachable!(),
        }
        let apply_out = t.probe_apply(&format!("req-bad-freeze-{idx}"));
        assert_eq!(apply_out.code, 2, "{kind}: {}", apply_out.stdout);
        assert_eq!(json_out(&apply_out)["code"], "store_frozen", "{kind}");

        let inst_out = t.run(&["schema", "install", &v2], &json!({}));
        assert_eq!(inst_out.code, 2, "{kind}: {}", inst_out.stdout);
        assert_eq!(json_out(&inst_out)["code"], "store_frozen", "{kind}");
        remove_any(&freeze);
    }

    let sfreeze = t.dir().join("schema-freeze.json");
    // Symlink schema-freeze.json -> store_path_is_symlink (even for non-frozen domain `other`)
    std::os::unix::fs::symlink(&target, &sfreeze).unwrap();
    let out = t.run(&["schema", "install", &other], &json!({}));
    assert_eq!(out.code, 2, "{} {}", out.stdout, out.stderr);
    assert_eq!(json_out(&out)["code"], "store_path_is_symlink");
    remove_any(&sfreeze);

    // Corrupt / missing domains / empty domains / invalid name / dup key / oversized / dir -> schema_frozen
    let bad_sfreeze_cases: Vec<(&str, Option<Vec<u8>>)> = vec![
        ("corrupt", Some(b"{bad".to_vec())),
        ("array", Some(b"[\"work\"]".to_vec())),
        (
            "missing_domains",
            Some(b"{\"until\":\"2099-01-01T00:00:00Z\"}".to_vec()),
        ),
        ("empty_domains", Some(b"{\"domains\":[]}".to_vec())),
        (
            "invalid_domain",
            Some(b"{\"domains\":[\"../evil\"]}".to_vec()),
        ),
        (
            "dup_key",
            Some(b"{\"domains\":[\"other\"],\"domains\":[\"work\"]}".to_vec()),
        ),
        (
            "non_string_until",
            Some(b"{\"domains\":[\"work\"],\"until\":123}".to_vec()),
        ),
        (
            "oversized",
            Some(
                format!(
                    "{{\"domains\":[\"work\"],\"reason\":\"{}\"}}",
                    "x".repeat(4100)
                )
                .into_bytes(),
            ),
        ),
        ("dir", None),
    ];
    for (name, content) in bad_sfreeze_cases {
        match content {
            Some(bytes) => std::fs::write(&sfreeze, bytes).unwrap(),
            None => std::fs::create_dir(&sfreeze).unwrap(),
        }
        // Fail closed even when installing a different domain `other`!
        let out = t.run(&["schema", "install", &other], &json!({}));
        assert_eq!(out.code, 2, "{name}: {} {}", out.stdout, out.stderr);
        assert_eq!(
            json_out(&out)["code"],
            "schema_frozen",
            "{name}: {}",
            out.stdout
        );
        remove_any(&sfreeze);
    }
}
