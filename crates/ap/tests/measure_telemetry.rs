//! Integration tests for Unit p1-w3-telemetry-adhoc:
//! - Honest per-field nullable token telemetry (zero fake 0 writes, cache_creation -> cache_write_tokens)
//! - Canonical Key::Session run identity across adhoc attempts[] and native transcripts
//! - Bidirectional order-independence (sidecar_then_native for NULL and partial stored tokens
//!   even when native.ended_at <= existing.ended_at; native_then_sidecar with 0 duplicates)
//! - measure_run pricing Some(v) only and messages=1, usd_micros=0 for unmeasured runs
//! - Zero secret/PII leakage across ingested runs
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests fail by panicking"
)]
use ap::host::{Answer, Reply, System};
use ap::measure;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static NEXT: AtomicU32 = AtomicU32::new(0);
const NEON: &str = "gemini-4-neon-high";
const STORE: &str = "/scratch/telemetry.sqlite";

fn epoch(t: &str) -> u64 {
    ap::watch::epoch(t).unwrap()
}
fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type": kind, "namespace": {"instance": "vps://test", "account": "root"}, "native_key": key})
}
fn hex32(runtime: &str, session: &str, record: &str) -> String {
    let d = Sha256::digest(format!("{runtime}:{session}:{record}").as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect::<String>()[..32].to_owned()
}
fn touch(path: &std::path::Path, at: &str) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(UNIX_EPOCH + Duration::from_secs(epoch(at)))
        .unwrap();
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "ap-measure-telemetry-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(std::fs::canonicalize(&p).unwrap())
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn path(&self, name: &str) -> String {
        self.at(name).to_str().unwrap().to_owned()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Fake {
    wall: u64,
    env: Vec<(String, String)>,
    objects: BTreeMap<(String, String), Value>,
    requests: BTreeMap<String, (Value, Value)>,
    applies: Vec<(String, String, Value)>,
    policy: Option<PathBuf>,
    made: u32,
}

impl Fake {
    fn new(dir: &Scratch) -> Self {
        let policy_path = dir.at("policy.json");
        std::fs::write(
            &policy_path,
            json!({
                "models": {"allowed": [NEON, "claude-opus-5-5", "gpt-6.2-sol"]},
                "accounts": {"agy": [dir.path("agy/a")]},
            })
            .to_string(),
        )
        .unwrap();
        let mut objects = BTreeMap::new();
        objects.insert(("host".into(), "local".into()), json!({}));
        objects.insert(("account".into(), "a".into()), json!({}));
        objects.insert(("account".into(), ".codex".into()), json!({}));
        Self {
            wall: epoch("2026-11-20T12:00:00Z"),
            env: vec![
                ("HOME".into(), dir.path("home")),
                ("AP_DOOR_LOG".into(), dir.path("door.jsonl")),
                ("AP_CHECKS_LOG".into(), dir.path("checks.jsonl")),
            ],
            objects,
            requests: BTreeMap::new(),
            applies: vec![],
            policy: Some(policy_path),
            made: 0,
        }
    }

    fn put(&mut self, kind: &str, key: &str, fields: Value) {
        self.objects.insert((kind.into(), key.into()), fields);
    }

    fn runs_for_session(&self, session: &str) -> Vec<(String, &Value)> {
        self.objects
            .iter()
            .filter(|((k, _), f)| k == "run" && f["session"] == session)
            .map(|((_, id), f)| (id.clone(), f))
            .collect()
    }

    fn apply_action(&mut self, input: &Value) -> Answer {
        let action = input["action_type"].as_str().unwrap().to_owned();
        let rid = input["request_id"].as_str().unwrap().to_owned();
        let p = &input["parameters"];
        if let Some((old_p, edits)) = self.requests.get(&rid) {
            if old_p == p {
                let edits = edits.clone();
                return self.ok(json!({"outcome": "already_applied", "edits": edits}));
            }
            return reply(&json!({"status": "refused", "code": "idempotency_conflict"}));
        }
        self.applies.push((action.clone(), rid.clone(), p.clone()));
        let key = match action.as_str() {
            "record_session" => {
                self.made += 1;
                let k = format!("act-run-{}", self.made);
                let mut f = p.clone();
                f["state"] = json!("session");
                self.put("run", &k, f);
                k
            }
            "extend_session" => {
                let k = p["run"]["native_key"].as_str().unwrap().to_owned();
                let f = self.objects.get_mut(&("run".into(), k.clone())).unwrap();
                for (name, val) in p.as_object().unwrap() {
                    if name != "run" {
                        f[name] = val.clone();
                    }
                }
                k
            }
            "measure_run" => {
                let k = p["run"]["native_key"].as_str().unwrap().to_owned();
                let f = self.objects.get_mut(&("run".into(), k.clone())).unwrap();
                for (name, val) in p.as_object().unwrap() {
                    if name != "run" {
                        f[name] = val.clone();
                    }
                }
                f["measured_at"] = json!("2026-11-20T12:00:00Z");
                k
            }
            other => panic!("unexpected action {other}"),
        };
        let change = if action == "record_session" {
            "initial"
        } else {
            "update"
        };
        let edits = json!([{"object_type": "run", "id": oid("run", &key), "change": change}]);
        self.requests.insert(rid, (p.clone(), edits.clone()));
        self.ok(json!({"outcome": "applied", "edits": edits}))
    }

    fn ok(&self, result: Value) -> Answer {
        let v = json!({
            "status": "ok",
            "now": self.wall,
            "schema": {"work": {"version": 19}},
            "result": result,
        });
        reply(&v)
    }
}

fn reply(v: &Value) -> Answer {
    let bytes = serde_json::to_vec(v).unwrap();
    Ok(Reply {
        success: v["status"] == "ok",
        exit: Some(if v["status"] == "ok" { 0 } else { 2 }),
        stdout: bytes.clone(),
        bytes,
    })
}

impl System for Fake {
    fn wall(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.wall)
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.clone()
    }
    fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
        assert_eq!(program, "ont");
        match args[0].as_str() {
            "search" => {
                let kind = input["object_type"].as_str().unwrap();
                let all = input["where"]["all"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let mut rows = vec![];
                for ((k, key), f) in &self.objects {
                    if k != kind {
                        continue;
                    }
                    let matched = all.iter().all(|c| match (c.get("eq"), c.get("in")) {
                        (Some(e), _) => f[e[0].as_str().unwrap()] == e[1],
                        (_, Some(i)) => i[1]
                            .as_array()
                            .unwrap()
                            .contains(&f[i[0].as_str().unwrap()]),
                        _ => true,
                    });
                    if !matched {
                        continue;
                    }
                    let mut fields = serde_json::Map::new();
                    for (fk, fv) in f.as_object().unwrap() {
                        fields.insert(fk.clone(), json!({"kind": "value", "value": fv}));
                    }
                    rows.push(json!({"id": oid(kind, key), "head": {"fields": fields}}));
                }
                self.ok(json!({
                    "basis": {"qualified": true},
                    "objects": rows,
                    "continuation": Value::Null,
                }))
            }
            "action" => self.apply_action(input),
            other => panic!("unexpected ont verb {other}"),
        }
    }
}

fn base_args(dir: &Scratch, since: &str, adhoc_dir: &std::path::Path) -> Vec<OsString> {
    let accounts = dir.at("accounts");
    let work = dir.at("work");
    let plats = dir.at("plats");
    let _ = std::fs::create_dir_all(&accounts);
    let _ = std::fs::create_dir_all(&work);
    let _ = std::fs::create_dir_all(&plats);
    let _ = std::fs::create_dir_all(adhoc_dir);
    let _ = std::fs::File::create(dir.at("empty.tsv"));
    [
        "sessions",
        "--since",
        since,
        "--accounts",
        &accounts.to_string_lossy(),
        "--work-root",
        &work.to_string_lossy(),
        "--platforms-root",
        &plats.to_string_lossy(),
        "--adhoc-dir",
        &adhoc_dir.to_string_lossy(),
        "--store",
        STORE,
        "--no-checks",
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

fn write_agy_transcript(dir: &Scratch, conv: &str, lines: &[Value], mtime: &str) {
    let path = dir.at(&format!(
        "agy/a/.gemini/antigravity-cli/brain/{conv}/.system_generated/logs/transcript_full.jsonl"
    ));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut text = String::new();
    for l in lines {
        text.push_str(&l.to_string());
        text.push('\n');
    }
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    touch(&path, mtime);
}

#[test]
fn attempts_canonical_vs_synthetic_keys_nullable_tokens_and_no_fake_zeros() {
    let dir = Scratch::new();
    let mut f = Fake::new(&dir);
    let adhoc = dir.at("adhoc");
    std::fs::create_dir_all(&adhoc).unwrap();

    // Multi-attempt sidecar:
    // - attempt 1: no native session (null), unsupported_by_cli (all null tokens) -> Key::Session("trace-a:attempt-1")
    // - attempt 2: native session "conv-partial", partial tokens (input + cache_creation only) -> Key::Session("conv-partial")
    // - dry_run sidecar must be skipped completely.
    std::fs::write(
        adhoc.join("trace-a.run.json"),
        json!({
            "trace_id": "trace-a",
            "task_class": "review",
            "runtime": "agy",
            "role": "adhoc_review",
            "model": NEON,
            "account": "a",
            "session": "conv-partial",
            "started_at": "2026-11-19T10:00:00Z",
            "ended_at": "2026-11-19T10:02:00Z",
            "duration_seconds": 120,
            "exit_code": 0,
            "dry_run": false,
            "tokens": {"input": 400, "output": null, "cache_read": null, "cache_creation": 50},
            "token_telemetry_status": "partial",
            "attempts": [
                {
                    "attempt_id": "trace-a:attempt-1",
                    "runtime": "codex",
                    "model": "gpt-6.2-sol",
                    "account": ".codex",
                    "session": null,
                    "exit_code": 1,
                    "duration_seconds": 30,
                    "tokens": {"input": null, "output": null, "cache_read": null, "cache_creation": null},
                    "token_telemetry_status": "unsupported_by_cli"
                },
                {
                    "attempt_id": "trace-a:attempt-2",
                    "runtime": "agy",
                    "model": NEON,
                    "account": "a",
                    "session": "conv-partial",
                    "exit_code": 0,
                    "duration_seconds": 90,
                    "tokens": {"input": 400, "output": null, "cache_read": null, "cache_creation": 50},
                    "token_telemetry_status": "partial"
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
    // Dry run must be ignored.
    std::fs::write(
        adhoc.join("dry.run.json"),
        json!({
            "trace_id": "trace-dry",
            "runtime": "agy",
            "model": NEON,
            "started_at": "2026-11-19T10:00:00Z",
            "ended_at": "2026-11-19T10:00:00Z",
            "dry_run": true,
            "tokens": {"input": null, "output": null, "cache_read": null, "cache_creation": null},
            "token_telemetry_status": "missing",
            "attempts": []
        })
        .to_string(),
    )
    .unwrap();

    // Attempt with session == trace_id (no native CLI session) must key under attempt_id.
    std::fs::write(
        adhoc.join("trace-eq.run.json"),
        json!({
            "trace_id": "trace-eq",
            "runtime": "codex",
            "model": "gpt-6.2-sol",
            "account": ".codex",
            "session": "trace-eq",
            "started_at": "2026-11-19T11:00:00Z",
            "ended_at": "2026-11-19T11:01:00Z",
            "exit_code": 0,
            "dry_run": false,
            "tokens": {"input": null, "output": null, "cache_read": null, "cache_creation": null},
            "token_telemetry_status": "unsupported_by_cli",
            "attempts": [
                {
                    "attempt_id": "trace-eq:attempt-1",
                    "runtime": "codex",
                    "model": "gpt-6.2-sol",
                    "account": ".codex",
                    "session": "trace-eq",
                    "exit_code": 0,
                    "duration_seconds": 60,
                    "tokens": {"input": null, "output": null, "cache_read": null, "cache_creation": null},
                    "token_telemetry_status": "unsupported_by_cli"
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let (line, status) = measure::run(&mut f, &base_args(&dir, "2026-11-18", &adhoc)).unwrap();
    assert_eq!(status, 0, "{line}");
    assert_eq!(line["runs"]["recorded"], 3, "{line}");
    assert_eq!(line["failed"], json!({}));

    // Verify unmeasured attempt 1: keyed by attempt_id, ZERO *_tokens params emitted, messages=1, usd_micros=0.
    let r1 = f.runs_for_session("trace-a:attempt-1");
    assert_eq!(r1.len(), 1);
    for tok_key in [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
    ] {
        assert!(
            r1[0].1.get(tok_key).is_none(),
            "must never fabricate fake 0 for {tok_key}: {}",
            r1[0].1
        );
    }
    let days1 = r1[0].1["days"].as_array().unwrap();
    assert_eq!(days1[0]["messages"], 1);
    assert_eq!(days1[0]["usd_micros"], 0);

    // Verify partial attempt 2: keyed by native session, only input_tokens & cache_write_tokens emitted.
    let r2 = f.runs_for_session("conv-partial");
    assert_eq!(r2.len(), 1);
    assert_eq!(r2[0].1["input_tokens"], 400);
    assert_eq!(r2[0].1["cache_write_tokens"], 50);
    assert!(r2[0].1.get("output_tokens").is_none(), "{}", r2[0].1);
    assert!(r2[0].1.get("cache_read_tokens").is_none(), "{}", r2[0].1);
    // Request ID uses canonical base = hex32(runtime, session, "").
    let expected_rid = format!("measure-{}", hex32("agy", "conv-partial", ""));
    assert!(
        f.applies
            .iter()
            .any(|(a, rid, _)| a == "record_session" && rid == &expected_rid),
        "expected {expected_rid} in {:?}",
        f.applies
    );

    // Verify session == trace_id keyed under attempt_id.
    assert_eq!(f.runs_for_session("trace-eq:attempt-1").len(), 1);
    assert!(f.runs_for_session("trace-eq").is_empty());
    assert!(f.runs_for_session("trace-dry").is_empty());
}

#[test]
fn sidecar_then_native_backfills_null_and_partial_even_when_native_ended_at_is_earlier() {
    for (label, side_tokens) in [
        (
            "null",
            json!({"input": null, "output": null, "cache_read": null, "cache_creation": null}),
        ),
        (
            "partial",
            json!({"input": 200, "output": null, "cache_read": null, "cache_creation": null}),
        ),
    ] {
        let dir = Scratch::new();
        let mut f = Fake::new(&dir);
        let conv = format!("conv-backfill-{label}");
        f.put(
            "intent",
            "intent-bf",
            json!({"lead_session": conv, "status": "active"}),
        );
        let adhoc = dir.at("adhoc");
        std::fs::create_dir_all(&adhoc).unwrap();
        let secret = "SECRET_PROMPT_LEAK_GUARD_XYZ";
        // Sidecar has ended_at LATER than native transcript (10:10 > 10:05).
        std::fs::write(
            adhoc.join("side.run.json"),
            json!({
                "trace_id": format!("tr-{label}"),
                "runtime": "agy",
                "model": NEON,
                "account": "a",
                "session": conv,
                "started_at": "2026-11-19T10:00:00Z",
                "ended_at": "2026-11-19T10:10:00Z",
                "exit_code": 0,
                "dry_run": false,
                "prompt": secret,
                "tokens": side_tokens,
                "token_telemetry_status": if label == "null" { "missing" } else { "partial" },
                "attempts": [{
                    "attempt_id": format!("tr-{label}:attempt-1"),
                    "runtime": "agy",
                    "model": NEON,
                    "account": "a",
                    "session": conv,
                    "exit_code": 0,
                    "duration_seconds": 600,
                    "tokens": side_tokens,
                    "token_telemetry_status": if label == "null" { "missing" } else { "partial" }
                }]
            })
            .to_string(),
        )
        .unwrap();

        // Pass 1: sidecar only.
        let (l1, s1) = measure::run(&mut f, &base_args(&dir, "2026-11-18", &adhoc)).unwrap();
        assert_eq!(s1, 0, "{label}: {l1}");
        assert_eq!(f.runs_for_session(&conv).len(), 1, "{label}");
        let stored_before = f.runs_for_session(&conv)[0].1.clone();
        if label == "null" {
            assert!(
                stored_before.get("input_tokens").is_none(),
                "{stored_before}"
            );
        } else {
            assert_eq!(stored_before["input_tokens"], 200);
            assert!(
                stored_before.get("output_tokens").is_none(),
                "{stored_before}"
            );
        }

        // Pass 2: native transcript arrives with earlier ended_at (10:05 <= 10:10) and full authoritative tokens.
        write_agy_transcript(
            &dir,
            &conv,
            &[json!({
                "type": "PLANNER_RESPONSE",
                "model": NEON,
                "created_at": "2026-11-19T10:05:00Z",
                "input_tokens": 1200,
                "output_tokens": 300,
                "cache_read_tokens": 500,
                "content": secret,
            })],
            "2026-11-19T10:05:01Z",
        );
        let (l2, s2) = measure::run(&mut f, &base_args(&dir, "2026-11-18", &adhoc)).unwrap();
        assert_eq!(s2, 0, "{label}: {l2}");
        assert_eq!(l2["runs"]["recorded"], 0, "{label}: zero duplicates: {l2}");
        assert_eq!(
            l2["runs"]["extended"], 1,
            "{label}: must extend_session: {l2}"
        );
        assert_eq!(l2["runs"]["measured"], 1, "{label}: must measure_run: {l2}");

        let runs = f.runs_for_session(&conv);
        assert_eq!(runs.len(), 1, "{label}: 0 duplicate run records");
        let after = runs[0].1;
        // ended_at = max(existing.ended_at, native.ended_at) = 10:10:00Z.
        assert_eq!(after["ended_at"], "2026-11-19T10:10:00Z", "{label}");
        assert_eq!(after["input_tokens"], 1200, "{label}: authoritative native");
        assert_eq!(after["output_tokens"], 300, "{label}");
        assert_eq!(after["cache_read_tokens"], 500, "{label}");
        assert_eq!(after["cache_write_tokens"], 0, "{label}");
        assert!(!after.to_string().contains(secret), "no secret leakage");

        // Pass 3: idempotent (no duplicate extend_session or record_session).
        let (l3, s3) = measure::run(&mut f, &base_args(&dir, "2026-11-18", &adhoc)).unwrap();
        assert_eq!(s3, 0, "{label}: {l3}");
        assert_eq!(l3["runs"]["recorded"], 0, "{label}: {l3}");
        assert_eq!(l3["runs"]["extended"], 0, "{label}: {l3}");
    }
}

#[test]
fn native_then_sidecar_produces_zero_duplicates_and_preserves_native_tokens() {
    let dir = Scratch::new();
    let mut f = Fake::new(&dir);
    let conv = "conv-native-first";
    f.put(
        "intent",
        "intent-nf",
        json!({"lead_session": conv, "status": "active"}),
    );
    let adhoc = dir.at("adhoc");
    std::fs::create_dir_all(&adhoc).unwrap();

    // Pass 1: native transcript only.
    write_agy_transcript(
        &dir,
        conv,
        &[json!({
            "type": "PLANNER_RESPONSE",
            "model": NEON,
            "created_at": "2026-11-19T09:00:00Z",
            "input_tokens": 900,
            "output_tokens": 150,
            "cache_read_tokens": 400,
        })],
        "2026-11-19T09:00:01Z",
    );
    let (l1, s1) = measure::run(&mut f, &base_args(&dir, "2026-11-18", &adhoc)).unwrap();
    assert_eq!(s1, 0, "{l1}");
    assert_eq!(f.runs_for_session(conv).len(), 1);
    assert_eq!(f.runs_for_session(conv)[0].1["input_tokens"], 900);

    // Pass 2: sidecar arrives later with partial/null tokens.
    std::fs::write(
        adhoc.join("later.run.json"),
        json!({
            "trace_id": "tr-nf",
            "runtime": "agy",
            "model": NEON,
            "account": "a",
            "session": conv,
            "started_at": "2026-11-19T08:59:00Z",
            "ended_at": "2026-11-19T09:05:00Z",
            "exit_code": 0,
            "dry_run": false,
            "tokens": {"input": 10, "output": null, "cache_read": null, "cache_creation": null},
            "token_telemetry_status": "partial",
            "attempts": [{
                "attempt_id": "tr-nf:attempt-1",
                "runtime": "agy",
                "model": NEON,
                "account": "a",
                "session": conv,
                "exit_code": 0,
                "duration_seconds": 360,
                "tokens": {"input": 10, "output": null, "cache_read": null, "cache_creation": null},
                "token_telemetry_status": "partial"
            }]
        })
        .to_string(),
    )
    .unwrap();
    let (l2, s2) = measure::run(&mut f, &base_args(&dir, "2026-11-18", &adhoc)).unwrap();
    assert_eq!(s2, 0, "{l2}");
    assert_eq!(l2["runs"]["recorded"], 0, "0 duplicates: {l2}");
    assert_eq!(l2["runs"]["extended"], 0, "native preserved: {l2}");
    let runs = f.runs_for_session(conv);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].1["input_tokens"], 900);
    assert_eq!(runs[0].1["output_tokens"], 150);
    assert_eq!(runs[0].1["cache_read_tokens"], 400);
    assert_eq!(runs[0].1["cache_write_tokens"], 0);
}
