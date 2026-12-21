//! `ap policy check` against a fake host (`specs/ap/policy.md` R12 to R16): the fake answers the one
//! read of the file and refuses every program call; nothing here touches the host's policy file.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::host::{Answer, Failure, System};
use ap::policy::{Refusal, check};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const PATH: &str = "/scratch/policy.json";

struct Fake {
    file: Option<Result<Vec<u8>, ErrorKind>>,
    reads: Cell<u32>,
    calls: Vec<String>,
}
impl Fake {
    fn with(bytes: &[u8]) -> Self {
        Fake {
            file: Some(Ok(bytes.to_vec())),
            reads: Cell::new(0),
            calls: vec![],
        }
    }
    fn json(v: &Value) -> Self {
        Self::with(v.to_string().as_bytes())
    }
}
impl System for Fake {
    fn call(&mut self, program: &str, _: &[String], _: &Value, _: u64) -> Answer {
        self.calls.push(program.to_owned());
        Err(Failure {
            code: "process_failed",
            field: program.to_owned(),
            detail: Value::Null,
        })
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        assert_eq!(path, PATH, "a reader read another path");
        self.reads.set(self.reads.get() + 1);
        match &self.file {
            Some(Ok(b)) => Ok(b.clone()),
            Some(Err(k)) => Err((*k).into()),
            None => Err(ErrorKind::NotFound.into()),
        }
    }
    fn policy_file(&self) -> Option<PathBuf> {
        Some(PATH.into())
    }
}

/// The shape of the host's policy file: every member any reader reads.
fn host() -> Value {
    json!({
        "models": {"allowed": ["claude-opus-4-1", "sonnet"], "never": ["muse-spark-*"]},
        "accounts": {
            "claude": ["/root/.claude"],
            "claude/sonnet": ["/root/.claude-a", "/root/.claude-b"]
        },
        "quota": {"slice": "agents.slice", "busy_limit": 95, "margin": 5, "floor": 60, "ceiling": 170},
        "units": {"directory": "/var/lib/units", "timeouts": {"implementer": 3600}},
        "reviews": {"runtime": "claude", "model": "opus", "account": "/root/.claude", "task": "t"},
        "repositories": {
            "park-kyungchan/lifecycle-platform": {"clone": "/srv/lifecycle-platform"},
            "park-kyungchan/other": {"clone": "/srv/other"}
        },
        "work": {"slots": 3, "slice": "agents.slice", "prefix": "ap-unit", "pages": 2, "page_prefix": "ap-page"},
        "hosts": {"pc": {"ssh": "u@pc", "work": "/home/u/work/ap-checks", "busy_load": 0.75}},
        "writer": {"model": "opus", "effort": "high", "permission_mode": "auto", "directory": "/var/lib/pages"},
        "api": {"key_file": "/etc/agent-platform/credentials/anthropic-api-key",
            "stops_usd": {"standard": 160, "soak": 185}, "day_cap_usd": 40,
            "jobs": {
                "drift": {"cap_usd": 60, "models": ["claude-sonnet-5-5", "claude-opus-5-5"], "max_tokens": 8000, "max_requests": 100},
                "merge-review": {"cap_usd": 45, "models": ["claude-opus-5-5", "claude-fable-5-2"], "max_tokens": 8000, "max_requests": 100},
                "mining": {"cap_usd": 18, "models": ["claude-sonnet-5-5", "claude-fable-5-2"], "max_tokens": 8000, "max_requests": 400},
                "evals": {"cap_usd": 39, "models": ["claude-haiku-5-5", "claude-sonnet-5-5", "claude-opus-5-5", "claude-fable-5-2"], "max_tokens": 8000, "max_requests": 300}}},
        "store_url": "http://100.95.133.99:7432",
        "routing": routing()
    })
}

/// A routing map of the form of `specs/ap/routing.md` R1, invented.
fn routing() -> Value {
    json!({"order": [["claude", "claude-haiku-5-5"], ["claude", "claude-sonnet-5-5"], ["claude", "claude-opus-5-5"]],
        "large_lines": 400,
        "map": {
            "default": {"small": {"implementer": ["claude", "claude-haiku-5-5"], "verifier": ["claude", "claude-sonnet-5-5"]},
                "large": {"implementer": ["claude", "claude-sonnet-5-5"], "verifier": ["claude", "claude-sonnet-5-5"]}},
            "schema": {"small": {"implementer": ["claude", "claude-opus-5-5"], "verifier": ["claude", "claude-opus-5-5"]},
                "large": {"implementer": ["claude", "claude-opus-5-5"], "verifier": ["claude", "claude-opus-5-5"]}}},
        "bar": {"rate": 0.4, "window_days": 28, "min_merged": 3}})
}

/// The refusal of the host's shape with `member` set to `value`: (reader, code, field, detail).
fn refused(member: &str, value: Value) -> (Option<&'static str>, String, String, Value) {
    let mut p = host();
    p[member] = value;
    let fake = Fake::json(&p);
    let Refusal { reader, failure } = check(&fake, None).unwrap_err();
    assert_eq!(fake.reads.get(), 1, "the file is read once");
    assert!(fake.calls.is_empty());
    (
        reader,
        failure.code.to_owned(),
        failure.field,
        failure.detail,
    )
}
fn policy_invalid(
    reader: &'static str,
    detail: &str,
) -> (Option<&'static str>, String, String, Value) {
    (
        Some(reader),
        "policy_invalid".into(),
        "policy".into(),
        json!(detail),
    )
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/policy.md#R13
// spec: specs/ap/policy.md#R16
#[test]
fn r12_the_host_shape_passes_every_reader_after_one_read() {
    let bytes = host().to_string();
    let fake = Fake::with(bytes.as_bytes());
    let answer = check(&fake, None).unwrap();
    let digest = format!("{:x}", Sha256::digest(bytes.as_bytes()));
    assert_eq!(
        answer,
        json!({"status": "ok", "path": PATH, "sha256": digest,
            "readers": ["models", "quota", "units", "reviews", "repositories", "work", "check", "writer", "client", "routing", "quota_routing", "measure", "merge", "roles", "ontology", "scheduling"]})
    );
    assert_eq!(fake.reads.get(), 1);
    assert!(fake.calls.is_empty());
    // A file without the optional members passes as well: only `models` and `accounts` are required.
    let mut p = host();
    for m in [
        "quota",
        "units",
        "reviews",
        "repositories",
        "work",
        "hosts",
        "writer",
        "api",
        "store_url",
    ] {
        p.as_object_mut().unwrap().remove(m);
    }
    assert_eq!(check(&Fake::json(&p), None).unwrap()["status"], "ok");
    // The PC's optional memory bound is taken by the reader `check`.
    let mut p = host();
    p["hosts"]["pc"]["min_available_mb"] = json!(4096);
    assert_eq!(check(&Fake::json(&p), None).unwrap()["status"], "ok");
    // The stage account of a look on the PC: `stages` with `ssh` and `work` passes every reader.
    let mut p = host();
    p["hosts"]["pc"]["stages"] = json!({"ssh": "stage@pc", "work": "/home/stage/work"});
    assert_eq!(check(&Fake::json(&p), None).unwrap()["status"], "ok");
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/check.md#R16
#[test]
fn a_stages_member_that_lacks_work_is_refused_by_the_reader_check() {
    let pc = json!({"ssh": "u@pc", "work": "/w", "busy_load": 0.5, "stages": {"ssh": "stage@pc"}});
    let (reader, code, field, detail) = refused("hosts", json!({ "pc": pc }));
    assert_eq!(
        (reader, code.as_str(), field.as_str()),
        (Some("check"), "policy_invalid", "policy")
    );
    assert!(
        detail.as_str().unwrap().starts_with("hosts.pc.stages"),
        "{detail}"
    );
}

// spec: specs/ap/policy.md#R14
#[test]
fn r14_one_planted_fault_per_reader_is_refused_by_that_reader() {
    assert_eq!(
        refused("models", json!({"allowed": [], "never": []})),
        policy_invalid(
            "models",
            "models.allowed is not an array of the allowed length"
        )
    );
    assert_eq!(
        refused("accounts", json!({"claude": ["relative"]})),
        policy_invalid("models", "accounts.claude holds an entry of the wrong form")
    );
    assert_eq!(
        refused("quota", json!({"slice": "bad"})),
        policy_invalid(
            "quota",
            "quota.slice is not a slice name of a-z0-9 and .slice"
        )
    );
    assert_eq!(
        refused("units", json!({"timeouts": {"reviewer": 3600}})),
        policy_invalid(
            "units",
            "units.timeouts.reviewer is not a timeout of 1 to 86,400 seconds"
        )
    );
    assert_eq!(
        refused("reviews", json!({"bogus": 1})),
        policy_invalid("reviews", "reviews.bogus is not a member of reviews")
    );
    assert_eq!(
        refused("repositories", json!({"a/b": {"clone": "/x"}, "c/d": {}})),
        (
            Some("repositories"),
            "repository_not_mapped".into(),
            "repository".into(),
            Value::Null
        )
    );
    assert_eq!(
        refused("repositories", json!(["a/b"])),
        policy_invalid("repositories", "repositories is not an object")
    );
    assert_eq!(
        refused("repositories", json!({"a/b": {"clone": "relative"}})),
        policy_invalid(
            "repositories",
            "repositories.a/b.clone is not an absolute path"
        )
    );
    assert_eq!(
        refused("work", json!({"slots": 0})),
        policy_invalid("work", "work.slots is not an integer from 1 to 16")
    );
    assert_eq!(
        refused(
            "hosts",
            json!({"pc": {"ssh": "nobody", "work": "/w", "busy_load": 0.5}})
        ),
        policy_invalid("check", "hosts.pc.ssh is not user@host")
    );
    assert_eq!(
        refused(
            "hosts",
            json!({"pc": {"ssh": "u@pc", "work": "/w", "busy_load": 0.5, "min_available_mb": -1}})
        ),
        policy_invalid(
            "check",
            "hosts.pc.min_available_mb is not a whole number from 0 to 1048576"
        )
    );
    assert_eq!(
        refused(
            "writer",
            json!({"model": "opus", "effort": "high", "permission_mode": "auto", "timeout_seconds": 0})
        ),
        policy_invalid(
            "writer",
            "writer.timeout_seconds is not 1 to 86,400 seconds"
        )
    );
    assert_eq!(
        refused("store_url", json!("http://127.0.0.1:7432")),
        policy_invalid("client", "store_url is not http://<tailnet-ip>:<port>")
    );
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/policy.md#R13
// spec: specs/ap/policy.md#R19
#[test]
fn r19_store_url_is_validated_by_client_after_api() {
    for valid in [
        "http://100.64.0.1:1",
        "http://100.95.133.99:7432",
        "http://100.127.255.254:65535",
        "http://[fd7a:115c:a1e0::1]:7432",
        "http://[fd7a:115c:a1e0:ab12::34cd]:80",
    ] {
        let mut p = host();
        p["store_url"] = json!(valid);
        let ans = check(&Fake::json(&p), None).unwrap();
        assert_eq!(ans["status"], "ok", "{valid}");
    }
    for bad in [
        json!(7432),
        json!(null),
        json!(true),
        json!(["http://100.95.133.99:7432"]),
        json!({"url": "http://100.95.133.99:7432"}),
        json!(""),
        json!("http://127.0.0.1:7432"),
        json!("http://0.0.0.0:7432"),
        json!("http://100.63.255.255:7432"),
        json!("http://100.128.0.0:7432"),
        json!("https://100.95.133.99:7432"),
        json!("http://vps.ts.net:7432"),
        json!("http://100.95.133.99:7432/v1"),
        json!("http://100.95.133.99:7432?x=1"),
        json!("http://100.95.133.99:7432#frag"),
        json!("http://user@100.95.133.99:7432"),
        json!("http://100.95.133.99:0"),
        json!("http://100.95.133.99:65536"),
        json!("http://100.95.133.99:07432"),
        json!("http://[::1]:7432"),
        json!("http://[fd7a:115c:a1e1::1]:7432"),
        json!("http://100.95.133.99:7432 "),
        json!("http://100.95.133.99:7432\n"),
    ] {
        let (reader, code, field, detail) = refused("store_url", bad.clone());
        assert_eq!(
            (reader, code.as_str(), field.as_str()),
            (Some("client"), "policy_invalid", "policy"),
            "{bad}"
        );
        assert!(
            detail.as_str().unwrap().starts_with("store_url"),
            "{bad}: {detail}"
        );
    }
    // `client` runs after `writer`: a fault in both `writer` and `store_url` is refused by `writer`.
    let mut p = host();
    p["writer"] = json!("bad");
    p["store_url"] = json!("http://127.0.0.1:7432");
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("writer"));
}

// spec: specs/ap/policy.md#R17
// spec: specs/ap/policy.md#R18
// spec: specs/ap/policy.md#R12
#[test]
fn api_key_accounts_of_each_form() {
    let stage = "/etc/agent-platform/credentials/anthropic-stage-key";
    let batch = "/etc/agent-platform/credentials/anthropic-api-key";
    let plain = check(&Fake::json(&host()), None).unwrap();
    // A valid member, five entries at most, answers as the same file without it: the same readers.
    let mut p = host();
    p["api_key_accounts"] = json!({"/root/.claude-api": stage});
    let with = check(&Fake::json(&p), None).unwrap();
    assert_eq!(with["readers"], plain["readers"]);
    assert_eq!(with["status"], "ok");
    // A key of the member need not be listed in `accounts`; a key under another name is no fault.
    p["api_key_accounts"] = json!({
        "/root/.claude": stage, "/a": stage, "/b": stage, "/c": "/etc/agent-platform/credentials/x", "/d": stage});
    assert_eq!(
        check(&Fake::json(&p), None).unwrap()["readers"],
        plain["readers"]
    );
    // Without the member `api`, the batch key's name is any other.
    let mut q = host();
    q.as_object_mut().unwrap().remove("api");
    q["api_key_accounts"] = json!({"/root/.claude-api": batch});
    assert_eq!(check(&Fake::json(&q), None).unwrap()["status"], "ok");
    // Each other form is `policy_invalid` of the reader `models`, its detail beginning with the member
    // or the entry.
    let first = |v: Value| {
        let (reader, code, field, detail) = refused("api_key_accounts", v);
        assert_eq!(
            (reader, code.as_str(), field.as_str()),
            (Some("models"), "policy_invalid", "policy")
        );
        detail
            .as_str()
            .unwrap()
            .split(' ')
            .next()
            .unwrap()
            .to_owned()
    };
    let member = "api_key_accounts";
    let entry = |k: &str| format!("api_key_accounts.{k}");
    for value in [
        json!("on"),
        json!([stage]),
        json!(null),
        json!({}),
        json!(7),
    ] {
        assert_eq!(first(value.clone()), member, "{value}");
    }
    let six: serde_json::Map<String, Value> =
        (1..=6).map(|n| (format!("/k{n}"), json!(stage))).collect();
    assert_eq!(first(Value::Object(six)), member);
    for key in [
        "relative/dir",
        "",
        "/root/.claude-api/",
        "/",
        "/a/../b",
        "/a\u{0}b",
    ] {
        assert_eq!(first(json!({ (key): stage })), entry(key), "{key}");
    }
    for value in [
        json!("anthropic-stage-key"),
        json!("/etc/agent-platform/credentials/"),
        json!("/etc/agent-platform/credentials/a/b"),
        json!("/etc/agent-platform/credentials/."),
        json!("/etc/agent-platform/credentials/.."),
        json!("/etc/other/anthropic-stage-key"),
        json!("/etc/agent-platform/credentials-x/key"),
        json!(7),
        json!(null),
        json!(["x"]),
        json!({"a": 1}),
    ] {
        assert_eq!(
            first(json!({"/root/.claude-api": value.clone()})),
            entry("/root/.claude-api"),
            "{value}"
        );
    }
    // A value equal to `api.key_file` (the host's `api` member) is refused under its entry, and the
    // member's other entries pass.
    assert_eq!(
        first(json!({"/root/.claude-api": batch})),
        entry("/root/.claude-api")
    );
    assert_eq!(first(json!({"/ok": stage, "/bad": batch})), entry("/bad"));
}

// spec: specs/ap/policy.md#R29
#[test]
fn stage_tokens_of_each_form() {
    let plain = check(&Fake::json(&host()), None).unwrap();
    // The tracked shape: valid roles and bounds pass, with the readers and the answer's shape as before.
    let mut p = host();
    p["stage_tokens"] = json!({"implementer": 40000000, "fixer": 1000000, "verifier": 2000000000,
        "reviewer": 20000000, "writer": 5000000});
    let with = check(&Fake::json(&p), None).unwrap();
    assert_eq!(with["readers"], plain["readers"]);
    assert_eq!(with["status"], "ok");
    // A member with fewer roles, or none, passes: an absent role is no ceiling.
    p["stage_tokens"] = json!({"verifier": 1000000});
    assert_eq!(check(&Fake::json(&p), None).unwrap()["status"], "ok");
    p["stage_tokens"] = json!({});
    assert_eq!(check(&Fake::json(&p), None).unwrap()["status"], "ok");
    // Each other form is `policy_invalid` of the reader `models`, its detail beginning `stage_tokens`.
    let begins = |v: Value| {
        let (reader, code, field, detail) = refused("stage_tokens", v);
        assert_eq!(
            (reader, code.as_str(), field.as_str()),
            (Some("models"), "policy_invalid", "policy")
        );
        assert!(
            detail.as_str().unwrap().starts_with("stage_tokens"),
            "{detail}"
        );
    };
    for value in [json!("on"), json!([40000000]), json!(null), json!(7)] {
        begins(value);
    }
    for key in ["planner", "", "Implementer", "reviewers"] {
        begins(json!({ (key): 40000000 }));
    }
    for value in [
        json!(0),
        json!(999999),
        json!(2000000001),
        json!(-1),
        json!(40000000.5),
        json!("40000000"),
        json!(null),
        json!(true),
        json!([40000000]),
    ] {
        begins(json!({"implementer": value.clone()}));
    }
    // One bad entry beside good ones refuses the member.
    begins(json!({"implementer": 40000000, "fixer": 5}));
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/policy.md#R12
// spec: specs/ap/policy.md#R13
#[test]
fn r12_the_reader_writer_runs_last() {
    // A writer of a wrong form beside a fault of `hosts`: the reader `check` comes first.
    let mut p = host();
    p["writer"] = json!("opus");
    let Refusal { reader, failure } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("writer"));
    assert_eq!(failure.detail, json!("writer is not an object"));
    p["hosts"] = json!({"vps": {}});
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("check"));
    // The prefix of the writers' units is judged by the reader `work`, only with a writer.
    let mut p = host();
    p["work"]["page_prefix"] = json!("ap-unit");
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("work"));
    p.as_object_mut().unwrap().remove("writer");
    assert_eq!(check(&Fake::json(&p), None).unwrap()["status"], "ok");
}

// spec: specs/ap/policy.md#R12
#[test]
fn r12_the_first_refusal_in_the_order_of_the_readers_stops_the_check() {
    let mut p = host();
    p["hosts"] = json!({"vps": {}});
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("check"));
    p["work"] = json!({"slots": 0});
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("work"));
    p["reviews"] = json!({"bogus": 1});
    p["units"] = json!({"nope": 1});
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("units"));
    p["quota"] = json!({"slice": "bad"});
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("quota"));
    p["models"] = json!(1);
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("models"));
}

// spec: specs/ap/policy.md#R14
#[test]
fn r14_a_file_that_is_not_json_is_refused_under_models() {
    for (bytes, detail) in [
        (&b"{not json"[..], "file is not JSON"),
        (b"[1]", "file is not one JSON object"),
    ] {
        let Refusal { reader, failure } = check(&Fake::with(bytes), None).unwrap_err();
        assert_eq!(reader, Some("models"));
        assert_eq!(
            (failure.code, failure.field.as_str(), failure.detail),
            ("policy_invalid", "policy", json!(detail))
        );
    }
    let mut fake = Fake::with(b"");
    fake.file = Some(Err(ErrorKind::PermissionDenied));
    let Refusal { reader, failure } = check(&fake, None).unwrap_err();
    assert_eq!(reader, Some("models"));
    assert_eq!(failure.detail, json!("file is unreadable"));
    let huge = vec![b' '; 1_048_577];
    let Refusal { reader, failure } = check(&Fake::with(&huge), None).unwrap_err();
    assert_eq!(reader, Some("models"));
    assert_eq!(failure.detail, json!("file is too large"));
}

// spec: specs/ap/policy.md#R15
#[test]
fn r15_an_absent_file_is_policy_absent() {
    let mut fake = Fake::with(b"");
    fake.file = None;
    let Refusal { reader, failure } = check(&fake, None).unwrap_err();
    assert_eq!(reader, None);
    assert_eq!(
        (failure.code, failure.field.as_str(), failure.detail),
        ("policy_absent", "policy", Value::Null)
    );
    assert!(fake.calls.is_empty());
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ap-policy-check-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
fn ap(args: &[&str], env: Option<&Path>) -> std::process::Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ap"));
    c.args(args)
        .stdin(Stdio::null())
        .env_remove("AP_POLICY_FILE");
    if let Some(p) = env {
        c.env("AP_POLICY_FILE", p);
    }
    c.output().unwrap()
}
fn listing(dir: &Path) -> Vec<(String, u64)> {
    let mut all: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                e.metadata().unwrap().len(),
            )
        })
        .collect();
    all.sort();
    all
}

// spec: specs/ap/policy.md#R13
// spec: specs/ap/policy.md#R14
// spec: specs/ap/policy.md#R15
// spec: specs/ap/policy.md#R16
#[test]
fn r13_the_command_prints_the_answer_and_writes_nothing() {
    let dir = scratch("cli");
    let file = dir.join("policy.json");
    std::fs::write(&file, host().to_string()).unwrap();
    let before = listing(&dir);
    for (args, env) in [
        (vec!["policy", "check", file.to_str().unwrap()], None),
        (vec!["policy", "check"], Some(file.as_path())),
    ] {
        let out = ap(&args, env);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["status"], "ok");
        assert_eq!(v["path"], file.to_str().unwrap());
        assert!(out.stderr.is_empty());
    }
    // A refusal: exit 2, stdout empty, the error with its reader on stderr.
    let mut p = host();
    p["units"] = json!({"timeouts": {"reviewer": 3600}});
    let bad = dir.join("bad.json");
    std::fs::write(&bad, p.to_string()).unwrap();
    let before = {
        let mut b = before;
        b.push(("bad.json".into(), std::fs::metadata(&bad).unwrap().len()));
        b.sort();
        b
    };
    let out = ap(&["policy", "check", bad.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        e,
        json!({"error": {"code": "policy_invalid", "field": "policy", "reader": "units",
            "detail": "units.timeouts.reviewer is not a timeout of 1 to 86,400 seconds"}})
    );
    // An absent file and a wrong form.
    let gone = dir.join("gone.json");
    let out = ap(&["policy", "check", gone.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(2));
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        e,
        json!({"error": {"code": "policy_absent", "field": "policy", "detail": null, "reader": null}})
    );
    let out = ap(&["policy", "check", "a", "b"], None);
    assert_eq!(out.status.code(), Some(2));
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(e["error"]["code"], "usage");
    let out = ap(&["policy"], None);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(listing(&dir), before, "the check wrote a file");
    let _ = std::fs::remove_dir_all(&dir);
}

// spec: specs/ap/policy.md#R20
// spec: specs/ap/unit-run.md#R3
#[test]
fn r20_approval_member_of_units_is_read_by_its_form() {
    let good = json!({"contract": "verifier", "guarded": ["ci/**", "check", "crates/ap/src/unit/drive.rs"], "sample": 2});
    for approval in [
        good.clone(),
        json!({"contract": "lead", "guarded": ["a"], "sample": 100}),
    ] {
        let mut p = host();
        p["units"]["approval"] = approval;
        let fake = Fake::json(&p);
        assert_eq!(check(&fake, None).unwrap()["status"], "ok");
        assert!(fake.calls.is_empty());
    }
    let many: Vec<String> = (0..101).map(|i| format!("p{i}")).collect();
    let cases = [
        (json!("verifier"), "units.approval is not an object"),
        (
            json!({"contract": "verifier", "guarded": ["a"], "sample": 2, "more": 1}),
            "units.approval.more is not a member of this form",
        ),
        (
            json!({"guarded": ["a"], "sample": 2}),
            "units.approval.contract is not lead or verifier",
        ),
        (
            json!({"contract": "policy", "guarded": ["a"], "sample": 2}),
            "units.approval.contract is not lead or verifier",
        ),
        (
            json!({"contract": "lead", "sample": 2}),
            "units.approval.guarded is not 1 to 100 patterns of the write set",
        ),
        (
            json!({"contract": "lead", "guarded": [], "sample": 2}),
            "units.approval.guarded is not 1 to 100 patterns of the write set",
        ),
        (
            json!({"contract": "lead", "guarded": many, "sample": 2}),
            "units.approval.guarded is not 1 to 100 patterns of the write set",
        ),
        (
            json!({"contract": "lead", "guarded": ["crates/ap/src/*"], "sample": 2}),
            "units.approval.guarded is not 1 to 100 patterns of the write set",
        ),
        (
            json!({"contract": "lead", "guarded": ["a", 1], "sample": 2}),
            "units.approval.guarded is not 1 to 100 patterns of the write set",
        ),
        (
            json!({"contract": "lead", "guarded": ["a"]}),
            "units.approval.sample is not an integer of 2 to 100",
        ),
        (
            json!({"contract": "lead", "guarded": ["a"], "sample": 1}),
            "units.approval.sample is not an integer of 2 to 100",
        ),
        (
            json!({"contract": "lead", "guarded": ["a"], "sample": 101}),
            "units.approval.sample is not an integer of 2 to 100",
        ),
        (
            json!({"contract": "lead", "guarded": ["a"], "sample": "3"}),
            "units.approval.sample is not an integer of 2 to 100",
        ),
    ];
    for (approval, detail) in cases {
        let mut units = host()["units"].clone();
        units["approval"] = approval.clone();
        assert_eq!(
            refused("units", units),
            policy_invalid("units", detail),
            "{approval}"
        );
    }
}

// spec: specs/ap/policy.md#R20
#[test]
fn guarded_list_of_100_passes_and_101_is_policy_invalid() {
    let list = |n: usize| -> Vec<String> { (0..n).map(|i| format!("p{i}")).collect() };
    let mut p = host();
    p["units"]["approval"] = json!({"contract": "verifier", "guarded": list(100), "sample": 2});
    let fake = Fake::json(&p);
    assert_eq!(check(&fake, None).unwrap()["status"], "ok");
    let mut units = host()["units"].clone();
    units["approval"] = json!({"contract": "verifier", "guarded": list(101), "sample": 2});
    assert_eq!(
        refused("units", units),
        policy_invalid(
            "units",
            "units.approval.guarded is not 1 to 100 patterns of the write set"
        )
    );
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/policy.md#R13
// spec: specs/ap/policy.md#R21
// spec: specs/ap/routing.md#R1
// spec: specs/ap/routing.md#R2
#[test]
fn routing_member_is_validated_by_the_reader_routing_after_client() {
    // A file without the member passes, and the reader is listed all the same.
    let mut p = host();
    p.as_object_mut().unwrap().remove("routing");
    let ans = check(&Fake::json(&p), None).unwrap();
    let readers = ans["readers"].as_array().unwrap();
    let client_idx = readers.iter().position(|r| r == "client").unwrap();
    let routing_idx = readers.iter().position(|r| r == "routing").unwrap();
    assert_eq!(routing_idx, client_idx + 1);
    let set = |path: &[&str], v: Value| {
        let mut r = routing();
        let floor = |e: &str| json!(["claude", "claude-sonnet-5-5", e]);
        r["claude_verifiers"] =
            json!({"guarded": floor("high"), "large": floor("high"), "small": floor("medium")});
        let (last, up) = path.split_last().unwrap();
        let parent = format!("/{}", up.join("/"));
        let at = match up.is_empty() {
            true => &mut r,
            false => r.pointer_mut(&parent).unwrap(),
        };
        match (v, at) {
            (Value::Null, at) => {
                at.as_object_mut().unwrap().remove(*last);
            }
            (v, Value::Array(list)) => list[last.parse::<usize>().unwrap()] = v,
            (v, at) => at[*last] = v,
        }
        r
    };
    let sonnet = json!(["claude", "claude-sonnet-5-5"]);
    for (r, detail) in [
        (json!([]), "routing is not an object"),
        (set(&["extra"], json!(1)), "routing.extra is not a member"),
        (set(&["bar"], Value::Null), "routing.bar is missing"),
        (
            set(&["order"], json!([["claude", "claude-opus-5-5"]])),
            "routing.order is not a list of 2 to 20 pairs",
        ),
        (
            set(
                &["order"],
                json!(
                    (0..21)
                        .map(|i| json!(["claude", format!("m{i}")]))
                        .collect::<Vec<_>>()
                ),
            ),
            "routing.order is not a list of 2 to 20 pairs",
        ),
        (
            set(&["order", "1"], json!(["claude", "claude-haiku-5-5"])),
            "routing.order.1 is named twice",
        ),
        (
            set(&["order", "0"], json!(["claude"])),
            "routing.order.0 is not a pair [runtime, model]",
        ),
        (
            set(&["order", "0"], json!(["claude", ""])),
            "routing.order.0 is not a pair of two texts of 1 to 80 bytes",
        ),
        (
            set(&["large_lines"], json!(99)),
            "routing.large_lines is not an integer from 100 to 5000",
        ),
        (
            set(&["large_lines"], json!(5001)),
            "routing.large_lines is not an integer from 100 to 5000",
        ),
        (
            set(&["map", "default"], Value::Null),
            "routing.map.default is missing",
        ),
        (
            set(&["map", "poetry"], json!({})),
            "routing.map.poetry is not a unit kind of the schema or default",
        ),
        (
            set(&["map", "schema", "large"], Value::Null),
            "routing.map.schema.large is missing",
        ),
        (
            set(
                &["map", "schema", "small", "verifier"],
                json!(["codex", "gpt"]),
            ),
            "routing.map.schema.small.verifier is not a pair of routing.order",
        ),
        (
            set(&["bar", "rate"], json!(0)),
            "routing.bar.rate is not a number above 0 and at most 1",
        ),
        (
            set(&["bar", "rate"], json!(1.01)),
            "routing.bar.rate is not a number above 0 and at most 1",
        ),
        (
            set(&["bar", "window_days"], json!(93)),
            "routing.bar.window_days is not an integer from 1 to 92",
        ),
        (
            set(&["bar", "min_merged"], json!(0)),
            "routing.bar.min_merged is not an integer from 1 to 100",
        ),
        (
            set(&["implementer_efforts"], json!([])),
            "routing.implementer_efforts is not a list of 1 to 10 texts of 1 to 80 bytes",
        ),
        (
            set(&["implementer_efforts"], json!(["low", ""])),
            "routing.implementer_efforts is not a list of 1 to 10 texts of 1 to 80 bytes",
        ),
        (
            set(&["implementer_efforts"], json!("high")),
            "routing.implementer_efforts is not a list of 1 to 10 texts of 1 to 80 bytes",
        ),
        (
            set(&["implementer_efforts"], json!(["low", "high", "low"])),
            "routing.implementer_efforts.2 is named twice",
        ),
        (
            set(&["claude_verifiers"], json!([])),
            "routing.claude_verifiers is not an object",
        ),
        (
            set(&["claude_verifiers", "small"], Value::Null),
            "routing.claude_verifiers.small is missing",
        ),
        (
            set(
                &["claude_verifiers", "huge"],
                json!(["claude", "claude-sonnet-5-5", "high"]),
            ),
            "routing.claude_verifiers.huge is not a member",
        ),
        (
            set(&["claude_verifiers", "small"], sonnet.clone()),
            "routing.claude_verifiers.small is not a triple [runtime, model, effort]",
        ),
        (
            set(
                &["claude_verifiers", "large"],
                json!(["agy", "nope", "high"]),
            ),
            "routing.claude_verifiers.large is not a pair of routing.order",
        ),
        (
            set(
                &["claude_verifiers", "guarded"],
                json!(["claude", "claude-sonnet-5-5", "huge"]),
            ),
            "routing.claude_verifiers.guarded.2 is not one of low, medium, high, xhigh, max",
        ),
    ] {
        assert_eq!(
            refused("routing", r),
            policy_invalid("routing", detail),
            "{detail}"
        );
    }
    // The bounds themselves pass: a rate of 1, 92 days, 100 merged, 5000 lines, a map of every kind.
    let mut r = set(
        &["bar"],
        json!({"rate": 1, "window_days": 92, "min_merged": 100}),
    );
    r["large_lines"] = json!(5000);
    for kind in [
        "rust",
        "schema",
        "instructions",
        "removal",
        "script",
        "typescript",
        "python",
        "config",
        "import",
    ] {
        r["map"][kind] = json!({"small": {"implementer": sonnet, "verifier": sonnet}, "large": {"implementer": sonnet, "verifier": sonnet}});
    }
    let mut p = host();
    p["routing"] = r;
    assert_eq!(check(&Fake::json(&p), None).unwrap()["status"], "ok");
    // The floors of a Claude-authored unit pass (R1, R15).
    let mut p = host();
    p["routing"] = set(
        &["claude_verifiers", "small"],
        json!(["claude", "claude-opus-5-5", "max"]),
    );
    assert_eq!(check(&Fake::json(&p), None).unwrap()["status"], "ok");
    // The list of implementer efforts passes.
    let mut p = host();
    p["routing"] = set(&["implementer_efforts"], json!(["low", "medium", "high"]));
    assert_eq!(check(&Fake::json(&p), None).unwrap()["status"], "ok");
    // `routing` runs after `client`: a fault in both is refused by `client`.
    let mut p = host();
    p["routing"] = json!(1);
    p["store_url"] = json!("http://127.0.0.1:1");
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("client"));
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/unit.md#R55
#[test]
fn r12_the_repository_policy_names_the_regrouped_repositories() {
    let bytes = include_bytes!("../../../host/etc/agent-platform/policy.json");
    let fake = Fake::with(bytes);
    let answer = check(&fake, None).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");
    let p: Value = serde_json::from_slice(bytes).unwrap();
    // The two regrouped repositories by their new names and the corpus, their clones and their stage tokens; no absorbed one.
    let clones: Vec<(&str, &Value)> = p["repositories"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, entry)| (name.as_str(), &entry["clone"]))
        .collect();
    assert_eq!(
        clones,
        [
            (
                "park-kyungchan/academy-platform",
                &json!("/root/workspace/platforms/academy-platform")
            ),
            (
                "park-kyungchan/lifecycle-corpus",
                &json!("/root/workspace/external/reference-docs")
            ),
            (
                "park-kyungchan/lifecycle-platform",
                &json!("/root/workspace/platforms/lifecycle-platform")
            )
        ]
    );
    // The declared generated and shared files (R24), apart: the corpus's sums, the platform's two
    // shared documents, nothing else.
    let repos = &p["repositories"];
    assert_eq!(
        repos["park-kyungchan/lifecycle-corpus"]["generated"],
        json!([{"path": "SHA256SUMS", "regenerate": ["sh", "-c",
            "git ls-files -z | grep -zvx SHA256SUMS | LC_ALL=C sort -z | xargs -0 sha256sum > SHA256SUMS"]}])
    );
    assert_eq!(
        repos["park-kyungchan/lifecycle-platform"]["shared_docs"],
        json!(["crates/ap/README.md", "deploy/README.md"])
    );
    for (name, entry) in repos.as_object().unwrap() {
        let mut keys: Vec<&str> = entry
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.retain(|k| !["clone", "generated", "shared_docs"].contains(k));
        assert!(keys.is_empty(), "{name}: {keys:?}");
    }
    assert!(
        repos["park-kyungchan/academy-platform"]
            .get("generated")
            .is_none()
    );
    assert_eq!(
        p["units"]["github"]["stage_tokens"],
        json!({
            "park-kyungchan/lifecycle-platform": "/etc/agent-platform/credentials/stage-token-lifecycle-platform",
            "park-kyungchan/academy-platform": "/etc/agent-platform/credentials/stage-token-academy-platform",
            "park-kyungchan/lifecycle-corpus": "/etc/agent-platform/credentials/stage-token-lifecycle-corpus"
        })
    );
    let named = json!([&p["repositories"], &p["units"]["github"]["stage_tokens"]]).to_string();
    for old in [
        "agent-platform\"",
        "ontology-platform",
        "agent-vps-operations",
        "education-dc-gang-a",
        "education-problem-edit",
        "education-platform",
    ] {
        assert!(!named.contains(old), "{old} in {named}");
    }
    // The engine's tree is guarded as the rest of the protected paths.
    let guarded = p["units"]["approval"]["guarded"].as_array().unwrap();
    assert!(guarded.contains(&json!("engine/**")), "{guarded:?}");
}

// spec: specs/ap/policy.md#R21
// spec: specs/ap/routing.md#R1
// spec: specs/ap/routing.md#R15
#[test]
fn r21_the_repository_policy_routes_to_multi_provider_tiers() {
    // gemini-4-carbon-high joins the review models for independent reads of host-wide designs and eval judging, by
    // the owner's request act-rq-90a65ca2074f17736a84282f23c4d895 (the model-use and pool-share decisions).
    const REVIEW_MODELS: [&str; 5] = [
        "gpt-6.2-sol",
        "gemini-4-neon-high",
        "gemini-helium-high",
        "opus",
        "gemini-4-carbon-high",
    ];
    let bytes = include_bytes!("../../../host/etc/agent-platform/policy.json");
    let answer = check(&Fake::with(bytes), None).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");
    assert_eq!(
        answer["readers"],
        json!([
            "models",
            "quota",
            "units",
            "reviews",
            "repositories",
            "work",
            "check",
            "writer",
            "client",
            "routing",
            "quota_routing",
            "measure",
            "merge",
            "roles",
            "ontology",
            "scheduling"
        ]),
        "{answer}"
    );
    let p: Value = serde_json::from_slice(bytes).unwrap();
    // The Lead's preference: agy gemini-helium-high first (AI Ultra x20), then claude opus.
    let lead = ap::policy::scheduling(&p).unwrap().unwrap();
    let pair = |c: &str, m: &str| (c.to_owned(), m.to_owned());
    assert_eq!(
        lead,
        [pair("agy", "gemini-helium-high"), pair("claude", "opus")]
    );
    // Multi-provider allowed models (codex, agy, claude sonnet/opus/haiku), no *-xhigh, no fable.
    // opus is allowed as the cross-family top-tier verifier/reviewer of agy work (user's word, 2026-12-08).
    let allowed = p["models"]["allowed"]
        .as_array()
        .expect("models.allowed is an array");
    for required in [
        "gpt-6.2-sol",
        "gpt-6.1-terra",
        "gemini-helium-low",
        "gemini-helium-medium",
        "gemini-helium-high",
        "opus",
        "haiku",
    ] {
        assert!(
            allowed.contains(&json!(required)),
            "models.allowed lacks {required}: {allowed:?}"
        );
    }
    for model in allowed {
        let m = model.as_str().expect("model name is a string");
        assert!(
            m != "fable"
                && m != "sonnet"
                && (!m.starts_with("claude") || m == "claude-opus-5-5-high")
                && !m.ends_with("-xhigh"),
            "models.allowed holds disallowed model {m}"
        );
    }
    assert_eq!(
        p["models"]["never"],
        json!(["*-contributor", "*-xhigh"]),
        "models.never blocks *-contributor and *-xhigh"
    );
    // Multi-provider accounts: agy, codex, and claude/sonnet + claude/haiku.
    let accounts = p["accounts"].as_object().expect("accounts is an object");
    let agy_tpl = json!(["/root/.agy-accounts/a", "/root/.agy-accounts/b"]);
    for key in [
        "agy",
        "agy/implementer",
        "agy/fixer",
        "agy/reviewer",
        "agy/gemini-4-neon-low",
        "agy/gemini-4-neon-medium",
        "agy/gemini-4-neon-high",
        "agy/gemini-helium-low",
        "agy/gemini-helium-medium",
        "agy/gemini-helium-high",
        "agy/claude-opus-5-5-high",
    ] {
        assert_eq!(accounts.get(key), Some(&agy_tpl), "accounts.{key}");
    }
    assert_eq!(
        accounts.get("codex"),
        Some(&json!(["/root/.codex-template"])),
        "accounts.codex"
    );
    // claude/opus is admitted for the implementer, fixer and writer roles too: this lifts the earlier
    // guard "opus for review only" by the user's word that stages run mainly on Claude.
    assert!(
        accounts.get("claude/sonnet").is_none(),
        "accounts.claude/sonnet is removed"
    );
    for key in ["claude/opus", "claude/haiku", "claude/reviewer"] {
        assert_eq!(
            accounts.get(key),
            Some(&json!(["/root/.claude"])),
            "accounts.{key}"
        );
    }
    for key in [
        "claude",
        "claude/implementer",
        "claude/fixer",
        "claude/writer",
    ] {
        assert!(accounts.get(key).is_none(), "accounts.{key} is not mapped");
    }
    // Routing order and map, with implementer effort at most high.
    assert_eq!(
        p["routing"]["implementer_efforts"],
        json!(["low", "medium", "high"])
    );
    assert_eq!(
        p["routing"]["order"],
        json!([
            ["agy", "gemini-helium-low"],
            ["agy", "gemini-helium-medium"],
            ["agy", "gemini-helium-high"],
            ["agy", "gemini-4-neon-low"],
            ["agy", "gemini-4-neon-medium"],
            ["agy", "gemini-4-neon-high"],
            ["codex", "gpt-6.2-sol"],
            ["agy", "claude-opus-5-5-high"],
            ["claude", "opus"]
        ])
    );
    let map = p["routing"]["map"]
        .as_object()
        .expect("routing.map is an object");
    assert!(!map.is_empty(), "routing.map is empty");
    assert!(
        map.contains_key("default"),
        "routing.map has no default: {map:?}"
    );
    let mut tiers = 0;
    for (kind, row) in map {
        for size in ["small", "large"] {
            for role in ["implementer", "verifier"] {
                let tier = &row[size][role];
                // AGY-first routing (owner requests act-rq-74a3227f5cf2b0bee7e56753532ae12f,
                // act-rq-a2f181b69f94c6855525e42f4b7c59ac): implementers run on AGY helium; verifiers stay claude/opus.
                let lowest = match (kind.as_str(), size, role) {
                    (_, _, "verifier") => json!(["claude", "opus"]),
                    ("removal" | "config" | "import" | "script", "small", "implementer") => {
                        json!(["agy", "gemini-helium-low"])
                    }
                    ("removal" | "config" | "import" | "script", "large", "implementer") => {
                        json!(["agy", "gemini-helium-medium"])
                    }
                    (_, "small", "implementer") => json!(["agy", "gemini-helium-medium"]),
                    (_, "large", "implementer") => json!(["agy", "gemini-helium-high"]),
                    _ => json!(["claude", "opus"]),
                };
                assert_eq!(tier, &lowest, "routing.map.{kind}.{size}.{role} is {tier}");
                tiers += 1;
            }
        }
    }
    assert_eq!(tiers, 4 * map.len(), "tiers visited of {} kinds", map.len());
    // Page looks judge agy-written pages: they default to claude/opus (effort high), cross-family top tier.
    assert_eq!(p["reviews"]["runtime"], json!("claude"));
    assert_eq!(p["reviews"]["model"], json!("opus"));
    assert_eq!(p["reviews"]["effort"], json!("high"));
    assert_eq!(p["reviews"]["account"], json!("/root/.claude"));
    // A Claude look runs as root in `auto`: `bypassPermissions` is refused there.
    assert_eq!(p["reviews"]["permission_mode"], json!("auto"));
    // Cross-family enforcement enabled with dedicated review tiers and Local PC headroom
    // (owner requests act-rq-c42d43e94f01ce5f77b13e073d051c39,
    // act-rq-3978dd02423be2f0f7554df679b5db6d, act-rq-4b8a8e56215adcde26886b24ec5b1759).
    assert_eq!(p["routing"]["cross_family"], json!(true));
    assert_eq!(p["work"]["slots"], json!(5));
    assert_eq!(p["hosts"]["pc"]["min_available_mb"], json!(3072));
    assert_eq!(p["hosts"]["pc"]["max_slots"], json!(4));
    assert_eq!(p["hosts"]["pc"]["cargo_jobs"], json!(8));
    assert_eq!(
        p["stage_tokens"],
        json!({
            "implementer": 40_000_000,
            "fixer": 40_000_000,
            "verifier": 20_000_000,
            "reviewer": 20_000_000
        })
    );
    assert!(
        p["quota_routing"]["tiers"]["large"].as_array().is_some_and(
            |l| l.contains(&json!({"runtime": "claude", "model": "opus", "effort": "high"}))
        ),
        "quota_routing.tiers.large lacks claude/opus"
    );
    let models = p["reviews"]["models"]
        .as_array()
        .expect("reviews.models is an array");
    assert_eq!(
        models.len(),
        REVIEW_MODELS.len(),
        "reviews.models is {models:?}"
    );
    for model in models {
        assert!(
            model.as_str().is_some_and(|m| REVIEW_MODELS.contains(&m)),
            "reviews.models holds {model}, outside {REVIEW_MODELS:?}"
        );
    }
    assert!(
        models.contains(&json!("gemini-4-neon-high"))
            && models.contains(&json!("gpt-6.2-sol"))
            && models.contains(&json!("opus"))
            && models.contains(&json!("gemini-4-carbon-high")),
        "reviews.models lacks expected models: {models:?}"
    );
    // The verifier of a Claude-authored unit (`specs/ap/routing.md` R15): claude opus at effort high for a guarded,
    // a large or a small unit (owner request act-rq-ffbbfe514d36e92f76533af66d847a12); each pair is of the order.
    assert_eq!(
        p["routing"]["claude_verifiers"],
        json!({"guarded": ["claude", "opus", "high"],
            "large": ["claude", "opus", "high"],
            "small": ["claude", "opus", "high"]})
    );
    let r = ap::unit::routing::routing(&p).unwrap().unwrap();
    let cv = r
        .claude_verifiers
        .as_ref()
        .expect("claude_verifiers is read");
    assert_eq!(
        (&r.order[cv.guarded.verifier], cv.guarded.effort.as_str()),
        (&("claude".to_owned(), "opus".to_owned()), "high")
    );
    assert_eq!(
        (&r.order[cv.small.verifier], cv.small.effort.as_str()),
        (&("claude".to_owned(), "opus".to_owned()), "high")
    );
    // A large unit with an agy/gemini-helium-high implementer and a claude/opus verifier, both at effort high, is accepted.
    let large = json!({"kind": "rust", "estimate_lines": 900, "write_set": ["src/list/**"],
        "implementer": {"runtime": "agy", "model": "gemini-helium-high", "effort": "high"},
        "verifier": {"runtime": "claude", "model": "opus", "effort": "high"}});
    let live = std::collections::BTreeSet::new();
    assert!(ap::unit::routing::judge(&r, &live, &large).is_ok());
    assert!(r.guarded.contains(&"engine/**".to_owned()));
    // Multi-provider quota_routing tiers (large, medium, review_large, review_medium), all efforts <= high.
    assert_eq!(p["quota_routing"]["min_remaining_percent"], json!(15));
    assert_eq!(
        p["quota_routing"]["tiers"],
        json!({
            "large": [
                {"runtime": "agy", "model": "gemini-helium-high", "effort": "high"},
                {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"},
                {"runtime": "claude", "model": "opus", "effort": "high"}
            ],
            "medium": [
                {"runtime": "agy", "model": "gemini-helium-medium", "effort": "medium"},
                {"runtime": "agy", "model": "gemini-helium-low", "effort": "low"},
                {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "medium"},
                {"runtime": "claude", "model": "opus", "effort": "medium"}
            ],
            "review_large": [
                {"runtime": "claude", "model": "opus", "effort": "high"},
                {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"},
                {"runtime": "agy", "model": "claude-opus-5-5-high", "effort": "high"},
                {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
                {"runtime": "agy", "model": "gemini-helium-high", "effort": "high"}
            ],
            "review_medium": [
                {"runtime": "claude", "model": "opus", "effort": "medium"},
                {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "medium"},
                {"runtime": "agy", "model": "claude-opus-5-5-high", "effort": "high"},
                {"runtime": "agy", "model": "gemini-helium-medium", "effort": "medium"}
            ]
        })
    );
    let order = p["routing"]["order"].as_array().expect("routing.order");
    for tier_name in ["large", "medium", "review_large", "review_medium"] {
        let entries = p["quota_routing"]["tiers"][tier_name]
            .as_array()
            .unwrap_or_else(|| panic!("quota_routing.tiers.{tier_name} is not an array"));
        assert!(!entries.is_empty(), "quota_routing.tiers.{tier_name} empty");
        let mut pools = std::collections::BTreeSet::new();
        for entry in entries {
            let effort = entry["effort"].as_str().expect("effort is a string");
            let runtime = entry["runtime"].as_str().expect("runtime is a string");
            let model = entry["model"].as_str().expect("model is a string");
            assert!(
                matches!(effort, "low" | "medium" | "high"),
                "quota_routing.tiers.{tier_name} has effort {effort}"
            );
            assert!(
                order.contains(&json!([runtime, model])),
                "quota_routing.tiers.{tier_name} pair ({runtime}, {model}) missing from routing.order"
            );
            if matches!(tier_name, "large" | "medium") && runtime == "agy" {
                assert!(
                    model.starts_with("gemini-"),
                    "non-review author tier quota_routing.tiers.{tier_name} must keep agy models strictly google (got {model})"
                );
            }
            let pool = match runtime {
                "agy" if model.starts_with("gemini") => "agy:gemini",
                "agy" => "agy:claude-gpt",
                other => other,
            };
            pools.insert(pool);
        }
        assert!(
            pools.len() >= 2,
            "quota_routing.tiers.{tier_name} spans only {pools:?}; expected >= 2 quota pools"
        );
    }
    assert_eq!(p["batch"]["vertex"]["day_cap_usd"], json!(25));
    assert_eq!(p["api"]["jobs"]["evals"]["cap_usd"], json!(60));
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/unit-run.md#R3
// spec: specs/ap/unit-review.md#R4
#[test]
fn r12_the_repository_policy_sets_every_stage_compaction() {
    let bytes = include_bytes!("../../../host/etc/agent-platform/policy.json");
    let answer = check(&Fake::with(bytes), None).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");
    let p: Value = serde_json::from_slice(bytes).unwrap();
    assert_eq!(
        p["writer"],
        json!({
            "runtime": "agy",
            "model": "gemini-helium-medium",
            "effort": "medium",
            "permission_mode": "bypassPermissions",
            "timeout_seconds": 2400,
            "small": {
                "runtime": "agy",
                "model": "gemini-helium-medium",
                "effort": "medium"
            },
            "large": {
                "runtime": "agy",
                "model": "gemini-4-neon-high",
                "effort": "high"
            }
        })
    );
    for member in ["units", "reviews"] {
        assert_eq!(
            (&p[member]["compact_window"], &p[member]["compact_percent"]),
            (&json!(150_000), &json!(90)),
            "{member}"
        );
    }
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/policy.md#R6
#[test]
fn r12_accounts_of_runtime_codex_pass_the_reader_models() {
    let mut p = host();
    p["accounts"]["codex"] = json!(["/root/.codex-stage"]);
    p["accounts"]["codex/reviewer"] = json!(["/root/.codex-stage"]);
    p["accounts"]["codex/gpt-6.2-sol"] = json!(["/root/.codex-stage"]);
    let answer = check(&Fake::json(&p), None).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");

    let mut bad = host();
    bad["accounts"]["muse"] = json!(["/root/.muse"]);
    let Refusal { reader, failure } = check(&Fake::json(&bad), None).unwrap_err();
    assert_eq!(
        (reader, failure.code, failure.field.as_str()),
        (Some("models"), "policy_invalid", "policy")
    );
    let detail = failure.detail.as_str().unwrap();
    assert!(detail.starts_with("accounts.muse "), "{detail}");
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/check.md#R16
#[test]
fn r12_hosts_cloud_passes_and_invalid_cloud_refuses_in_check_reader() {
    let bytes = include_bytes!("../../../host/etc/agent-platform/policy.json");
    let answer = check(&Fake::with(bytes), None).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");
    let p: Value = serde_json::from_slice(bytes).unwrap();
    assert_eq!(p["hosts"]["cloud"]["ssh"], "apcheck@gce-checks");
    assert_eq!(p["hosts"]["cloud"]["start"]["instance"], "gce-checks");
    assert_eq!(p["hosts"]["cloud"]["monthly_hours"], 100);

    let mut bad_wait = p.clone();
    bad_wait["hosts"]["cloud"]["wait_seconds"] = json!(10);
    let Refusal { reader, failure } = check(&Fake::json(&bad_wait), None).unwrap_err();
    assert_eq!(
        (reader, failure.code, failure.field.as_str()),
        (Some("check"), "policy_invalid", "policy")
    );
    let detail = failure.detail.as_str().unwrap();
    assert!(detail.starts_with("hosts.cloud.wait_seconds "), "{detail}");

    let mut bad_hours = p;
    bad_hours["hosts"]["cloud"]["monthly_hours"] = json!(0);
    let Refusal { reader, failure } = check(&Fake::json(&bad_hours), None).unwrap_err();
    assert_eq!(
        (reader, failure.code, failure.field.as_str()),
        (Some("check"), "policy_invalid", "policy")
    );
    let detail = failure.detail.as_str().unwrap();
    assert!(detail.starts_with("hosts.cloud.monthly_hours "), "{detail}");
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/policy.md#R13
// spec: specs/ap/measure.md#R7
#[test]
fn r12_measure_domain_clis_is_validated_by_the_reader_measure_last() {
    // The repository policy lists `edu-academy-memory` under `measure.domain_clis` and passes.
    let bytes = include_bytes!("../../../host/etc/agent-platform/policy.json");
    let answer = check(&Fake::with(bytes), None).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");
    let readers = answer["readers"].as_array().unwrap();
    let measure_idx = readers.iter().position(|r| r == "measure").unwrap();
    let merge_idx = readers.iter().position(|r| r == "merge").unwrap();
    assert_eq!(merge_idx, measure_idx + 1);
    assert_eq!(
        readers[merge_idx..],
        [
            json!("merge"),
            json!("roles"),
            json!("ontology"),
            json!("scheduling")
        ]
    );
    let p: Value = serde_json::from_slice(bytes).unwrap();
    let edu = &p["measure"]["domain_clis"]["edu-academy-memory"];
    assert_eq!(
        edu["reads"],
        json!(["brief", "show", "roster", "due", "inquiry list", "scan"])
    );
    assert_eq!(
        edu["writes"],
        json!([
            "student",
            "surface",
            "bind",
            "unbind",
            "observed",
            "note",
            "remind open",
            "remind close",
            "counsel prepare",
            "counsel result",
            "counsel close",
            "day-close",
            "import",
            "inquiry log",
            "inquiry approval-request",
            "inquiry approve",
            "inquiry decide",
            "inquiry done"
        ])
    );

    // Absent `measure`, empty `measure`, and empty `domain_clis` all pass.
    for valid in [json!({}), json!({"domain_clis": {}})] {
        let mut h = host();
        h["measure"] = valid;
        assert_eq!(check(&Fake::json(&h), None).unwrap()["status"], "ok");
    }

    // Malformed shapes are refused by the `measure` reader with `policy_invalid`.
    for (bad, prefix) in [
        (json!([]), "measure "),
        (json!({"extra": 1}), "measure.extra "),
        (json!({"domain_clis": []}), "measure.domain_clis "),
        (
            json!({"domain_clis": {"/usr/bin/foo": {"reads": [], "writes": []}}}),
            "measure.domain_clis./usr/bin/foo ",
        ),
        (
            json!({"domain_clis": {"foo": "bad"}}),
            "measure.domain_clis.foo ",
        ),
        (
            json!({"domain_clis": {"foo": {"reads": [], "writes": [], "extra": []}}}),
            "measure.domain_clis.foo.extra ",
        ),
        (
            json!({"domain_clis": {"foo": {"reads": ["brief"]}}}),
            "measure.domain_clis.foo.writes ",
        ),
        (
            json!({"domain_clis": {"foo": {"reads": [1], "writes": []}}}),
            "measure.domain_clis.foo.reads ",
        ),
        (
            json!({"domain_clis": {"foo": {"reads": ["a b c"], "writes": []}}}),
            "measure.domain_clis.foo.reads ",
        ),
        (
            json!({"domain_clis": {"foo": {"reads": ["--flag"], "writes": []}}}),
            "measure.domain_clis.foo.reads ",
        ),
        (
            json!({"domain_clis": {"foo": {"reads": ["brief"], "writes": ["brief"]}}}),
            "measure.domain_clis.foo ",
        ),
    ] {
        let (reader, code, field, detail) = refused("measure", bad.clone());
        assert_eq!(
            (reader, code.as_str(), field.as_str()),
            (Some("measure"), "policy_invalid", "policy"),
            "{bad}"
        );
        let msg = detail.as_str().unwrap();
        assert!(msg.starts_with(prefix), "{bad}: {msg}");
    }

    // `measure` runs after `quota_routing`: a fault in both is refused by `quota_routing`.
    let mut both = host();
    both["quota_routing"] = json!("bad");
    both["measure"] = json!("bad");
    let Refusal { reader, .. } = check(&Fake::json(&both), None).unwrap_err();
    assert_eq!(reader, Some("quota_routing"));
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/policy.md#R13
// spec: specs/ap/merge.md#R7
#[test]
fn r12_merge_member_is_validated_by_the_reader_merge_last() {
    // Absent `merge`, empty `merge`, and valid `check_minutes` in 1..=1440 all pass.
    assert_eq!(ap::policy::merge(&json!({})).unwrap().check_minutes, 90);
    assert_eq!(
        ap::policy::merge(&json!({"merge": {}}))
            .unwrap()
            .check_minutes,
        90
    );
    for m in [1u64, 90, 1440] {
        let mut h = host();
        h["merge"] = json!({"check_minutes": m});
        assert_eq!(check(&Fake::json(&h), None).unwrap()["status"], "ok");
        assert_eq!(ap::policy::merge(&h).unwrap().check_minutes, m);
    }

    // Invalid shapes are refused by the `merge` reader with `policy_invalid`.
    for (bad, prefix) in [
        (json!([]), "merge "),
        (json!("90"), "merge "),
        (json!({"extra": 1}), "merge.extra "),
        (json!({"check_minutes": 0}), "merge.check_minutes "),
        (json!({"check_minutes": 1441}), "merge.check_minutes "),
        (json!({"check_minutes": -5}), "merge.check_minutes "),
        (json!({"check_minutes": "90"}), "merge.check_minutes "),
    ] {
        let (reader, code, field, detail) = refused("merge", bad.clone());
        assert_eq!(
            (reader, code.as_str(), field.as_str()),
            (Some("merge"), "policy_invalid", "policy"),
            "{bad}"
        );
        assert!(
            detail.as_str().unwrap().starts_with(prefix),
            "{bad}: {detail}"
        );
    }

    // `merge` runs after `measure`: a fault in both is refused by `measure`.
    let mut both = host();
    both["measure"] = json!("bad");
    both["merge"] = json!("bad");
    let Refusal { reader, .. } = check(&Fake::json(&both), None).unwrap_err();
    assert_eq!(reader, Some("measure"));
}

// spec: specs/ap/policy.md#R23
// spec: specs/ap/policy.md#R12
#[test]
fn r23_units_check_rerun_is_the_integer_0_or_1() {
    for n in [json!(0), json!(1)] {
        let mut p = host();
        p["units"]["check_rerun"] = n.clone();
        let answer = check(&Fake::json(&p), None).unwrap();
        assert_eq!(answer["status"], "ok", "{n}: {answer}");
    }
    for n in [
        json!(2),
        json!(-1),
        json!(1.0),
        json!("1"),
        json!(true),
        json!(null),
    ] {
        let mut p = host();
        p["units"]["check_rerun"] = n.clone();
        let Refusal { reader, failure } = check(&Fake::json(&p), None).unwrap_err();
        assert_eq!(
            (reader, failure.code, failure.field.as_str()),
            (Some("units"), "policy_invalid", "policy"),
            "{n}"
        );
        let detail = failure.detail.as_str().unwrap();
        assert!(detail.starts_with("units.check_rerun "), "{n}: {detail}");
    }
}

// spec: specs/ap/policy.md#R24
// spec: specs/ap/policy.md#R12
#[test]
fn r24_generated_and_shared_docs_are_read_by_the_reader_repositories() {
    let with = |entry: Value| {
        let mut p = host();
        p["repositories"]["park-kyungchan/other"] = entry;
        p
    };
    // Both members of their forms pass, at most 20 of each.
    let twenty: Vec<String> = (0..20).map(|i| format!("docs/d{i}.md")).collect();
    let gen20: Vec<Value> = (0..20)
        .map(|i| json!({"path": format!("g/s{i}"), "regenerate": ["sh", "-c", "true"]}))
        .collect();
    let ok = with(json!({"clone": "/srv/other", "generated": gen20, "shared_docs": twenty}));
    assert_eq!(check(&Fake::json(&ok), None).unwrap()["status"], "ok");
    let argv32: Vec<&str> = vec!["x"; 32];
    let ok =
        with(json!({"clone": "/srv/other", "generated": [{"path": "SUMS", "regenerate": argv32}]}));
    assert_eq!(check(&Fake::json(&ok), None).unwrap()["status"], "ok");
    // Each malformed member is refused by the reader `repositories`, naming the member.
    let name = "repositories.park-kyungchan/other";
    let gen21: Vec<Value> = (0..21)
        .map(|i| json!({"path": format!("g/s{i}"), "regenerate": ["true"]}))
        .collect();
    let docs21: Vec<String> = (0..21).map(|i| format!("docs/d{i}.md")).collect();
    let argv33: Vec<&str> = vec!["x"; 33];
    for (member, value) in [
        ("generated", json!({"path": "SUMS"})),
        ("generated", json!(gen21)),
        ("generated.0", json!([{"path": "SUMS"}])),
        (
            "generated.0",
            json!([{"path": "SUMS", "regenerate": ["true"], "other": 1}]),
        ),
        (
            "generated.0.path",
            json!([{"path": "src/**", "regenerate": ["true"]}]),
        ),
        (
            "generated.0.path",
            json!([{"path": "/SUMS", "regenerate": ["true"]}]),
        ),
        (
            "generated.0.path",
            json!([{"path": "a/../SUMS", "regenerate": ["true"]}]),
        ),
        (
            "generated.0.regenerate",
            json!([{"path": "SUMS", "regenerate": []}]),
        ),
        (
            "generated.0.regenerate",
            json!([{"path": "SUMS", "regenerate": argv33}]),
        ),
        (
            "generated.0.regenerate",
            json!([{"path": "SUMS", "regenerate": "sh"}]),
        ),
        (
            "generated.0.regenerate",
            json!([{"path": "SUMS", "regenerate": ["", "x"]}]),
        ),
        (
            "generated.0.regenerate",
            json!([{"path": "SUMS", "regenerate": ["sh", 1]}]),
        ),
        (
            "generated.1.path",
            json!([{"path": "SUMS", "regenerate": ["true"]}, {"path": "SUMS", "regenerate": ["true"]}]),
        ),
        ("shared_docs", json!("docs/a.md")),
        ("shared_docs", json!(docs21)),
        ("shared_docs.0", json!(["docs/**"])),
        ("shared_docs.1", json!(["docs/a.md", 2])),
    ] {
        let key = member.split('.').next().unwrap();
        let p = with(json!({"clone": "/srv/other", key: value}));
        let fake = Fake::json(&p);
        let Refusal { reader, failure } = check(&fake, None).unwrap_err();
        assert_eq!(reader, Some("repositories"), "{member}");
        assert_eq!(
            (failure.code, failure.field.as_str()),
            ("policy_invalid", "policy")
        );
        let detail = failure.detail.as_str().unwrap().to_owned();
        assert!(
            detail.starts_with(&format!("{name}.{member} ")),
            "{member}: {detail}"
        );
    }
    // A path both generated and shared is declared twice.
    let p = with(
        json!({"clone": "/srv/other", "generated": [{"path": "SUMS", "regenerate": ["true"]}],
        "shared_docs": ["SUMS"]}),
    );
    let Refusal { failure, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert!(
        failure
            .detail
            .as_str()
            .unwrap()
            .starts_with(&format!("{name}.shared_docs.0 "))
    );
}

/// The host's shape with the three members of R25, each valid.
fn with_leads() -> Value {
    let mut p = host();
    p["roles"] = json!({
        "program_lead": {"context_window": 1_000_000, "compact_at": 0.8, "denied_tools": ["WebFetch"],
            "limits": "lead.limits", "effort": "high",
            "models": [["claude", "claude-opus-4-1"], ["codex", "sonnet"]]},
        "execution_lead": {"context_window": 50_000, "compact_at": 0.5},
        "exception_lead": {"context_window": 2_000_000, "compact_at": 0.98, "denied_tools": []}});
    p["routing"]["order"].as_array_mut().unwrap().extend([
        json!(["agy", "sonnet"]),
        json!(["claude", "claude-opus-4-1"]),
    ]);
    p["routing"]["map"]["schema"] = json!({
        "small": {"implementer": ["agy", "sonnet"], "verifier": ["claude", "claude-opus-4-1"]},
        "large": {"implementer": ["claude", "claude-opus-4-1"], "verifier": ["claude", "claude-opus-4-1"]}
    });
    p["ontology"] = json!({
        "qualified": [["claude", "claude-opus-4-1"], ["agy", "sonnet"]],
        "suite": "oec-design-briefs",
        "bar_bps": 8000,
        "evidence": [
            {"pair": ["claude", "claude-opus-4-1"], "eval_run": "act-evolve-1-2", "score_bps": 8000},
            {"pair": ["agy", "sonnet"], "eval_run": "act-evolve-1-3", "score_bps": 8500}
        ]
    });
    p["scheduling"] =
        json!({"lead_preference": [["claude", "claude-opus-4-1"], ["agy", "sonnet"]]});
    p
}

// spec: specs/ap/policy.md#R12
// spec: specs/ap/policy.md#R13
// spec: specs/ap/policy.md#R25
#[test]
fn r25_roles_ontology_and_scheduling_are_read_after_merge() {
    let p = with_leads();
    let answer = check(&Fake::json(&p), None).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");
    let readers = answer["readers"].as_array().unwrap();
    assert_eq!(
        readers[readers.len() - 4..],
        [
            json!("merge"),
            json!("roles"),
            json!("ontology"),
            json!("scheduling")
        ]
    );
    // The typed reads.
    let roles = ap::policy::roles(&p).unwrap();
    let names: Vec<&str> = roles.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["exception_lead", "execution_lead", "program_lead"]);
    let lead = &roles[2].1;
    assert_eq!(
        (lead.context_window, lead.compact_at, lead.effort.as_deref()),
        (1_000_000, 0.8, Some("high"))
    );
    assert_eq!(lead.models[1], ("codex".to_owned(), "sonnet".to_owned()));
    assert_eq!(lead.limits.as_deref(), Some("lead.limits"));
    assert_eq!(lead.denied_tools, ["WebFetch"]);
    let q = ap::policy::ontology(&p).unwrap().unwrap();
    assert_eq!(q.len(), 2);
    let l = ap::policy::scheduling(&p).unwrap().unwrap();
    assert_eq!(l[0], ("claude".to_owned(), "claude-opus-4-1".to_owned()));
    // Absent, each passes and reads as nothing.
    assert!(ap::policy::roles(&host()).unwrap().is_empty());
    assert_eq!(ap::policy::ontology(&host()).unwrap(), None);
    assert_eq!(ap::policy::scheduling(&host()).unwrap(), None);
}

// spec: specs/ap/policy.md#R14
// spec: specs/ap/policy.md#R25
#[test]
fn r25_a_malformed_member_is_refused_by_its_reader() {
    let role = |set: Value| {
        let mut r = json!({"context_window": 200_000, "compact_at": 0.75});
        for (k, v) in set.as_object().unwrap() {
            match v {
                Value::Null => {
                    r.as_object_mut().unwrap().remove(k);
                }
                v => r[k] = v.clone(),
            }
        }
        json!({"program_lead": r})
    };
    let pairs21: Vec<Value> = (0..21).map(|_| json!(["claude", "sonnet"])).collect();
    let tools65: Vec<Value> = (0..65).map(|i| json!(format!("Tool{i}"))).collect();
    let cases: Vec<(&str, Value, &str)> = vec![
        ("roles", json!([]), "roles is not an object"),
        ("roles", json!({"lead": {}}), "roles.lead "),
        ("roles", json!({"program_lead": 1}), "roles.program_lead "),
        (
            "roles",
            role(json!({"color": "red"})),
            "roles.program_lead.color ",
        ),
        (
            "roles",
            role(json!({"context_window": null})),
            "roles.program_lead.context_window ",
        ),
        (
            "roles",
            role(json!({"context_window": 49_999})),
            "roles.program_lead.context_window ",
        ),
        (
            "roles",
            role(json!({"context_window": 2_000_001})),
            "roles.program_lead.context_window ",
        ),
        (
            "roles",
            role(json!({"context_window": 100_000.5})),
            "roles.program_lead.context_window ",
        ),
        (
            "roles",
            role(json!({"compact_at": null})),
            "roles.program_lead.compact_at ",
        ),
        (
            "roles",
            role(json!({"compact_at": 0.49})),
            "roles.program_lead.compact_at ",
        ),
        (
            "roles",
            role(json!({"compact_at": 0.99})),
            "roles.program_lead.compact_at ",
        ),
        (
            "roles",
            role(json!({"compact_at": "0.8"})),
            "roles.program_lead.compact_at ",
        ),
        (
            "roles",
            role(json!({"denied_tools": tools65})),
            "roles.program_lead.denied_tools ",
        ),
        (
            "roles",
            role(json!({"denied_tools": [""]})),
            "roles.program_lead.denied_tools ",
        ),
        (
            "roles",
            role(json!({"denied_tools": "Bash"})),
            "roles.program_lead.denied_tools ",
        ),
        (
            "roles",
            role(json!({"limits": ""})),
            "roles.program_lead.limits ",
        ),
        (
            "roles",
            role(json!({"limits": "a/../b"})),
            "roles.program_lead.limits ",
        ),
        (
            "roles",
            role(json!({"limits": "x".repeat(201)})),
            "roles.program_lead.limits ",
        ),
        (
            "roles",
            role(json!({"effort": "xhigh"})),
            "roles.program_lead.effort ",
        ),
        (
            "roles",
            role(json!({"models": []})),
            "roles.program_lead.models ",
        ),
        (
            "roles",
            role(json!({"models": pairs21})),
            "roles.program_lead.models ",
        ),
        (
            "roles",
            role(json!({"models": [["claude"]]})),
            "roles.program_lead.models.0 ",
        ),
        (
            "roles",
            role(json!({"models": [["gemini", "sonnet"]]})),
            "roles.program_lead.models.0 ",
        ),
        (
            "roles",
            role(json!({"models": [["claude", "haiku"]]})),
            "roles.program_lead.models.0 ",
        ),
        (
            "roles",
            role(json!({"models": [["claude", "sonnet"], ["claude", "sonnet"]]})),
            "roles.program_lead.models.1 ",
        ),
        ("ontology", json!("x"), "ontology is not an object"),
        ("ontology", json!({}), "ontology.qualified "),
        (
            "ontology",
            json!({"qualified": [["claude", "sonnet"]], "extra": 1}),
            "ontology.extra ",
        ),
        (
            "ontology",
            json!({"qualified": [["claude", "opus-9"]]}),
            "ontology.qualified.0 ",
        ),
        (
            "ontology",
            json!({"qualified": [["claude", "sonnet"]], "suite": "oec-design-briefs"}),
            "ontology.qualified.0 has no eval_run evidence",
        ),
        (
            "ontology",
            json!({
                "qualified": [["claude", "sonnet"]],
                "suite": "oec-design-briefs",
                "bar_bps": 8000,
                "evidence": [{"pair": ["claude", "sonnet"], "eval_run": "act-ev-1", "score_bps": 7999}]
            }),
            "ontology.qualified.0 has score_bps 7999 under bar_bps 8000",
        ),
        (
            "ontology",
            json!({
                "qualified": [["claude", "sonnet"]],
                "suite": "wrong-suite",
                "bar_bps": 8000,
                "evidence": [{"pair": ["claude", "sonnet"], "eval_run": "act-ev-1", "score_bps": 8500}]
            }),
            "ontology.suite must equal oec-design-briefs",
        ),
        (
            "ontology",
            json!({
                "qualified": [["claude", "sonnet"]],
                "bar_bps": 8000,
                "evidence": [{"pair": ["claude", "sonnet"], "eval_run": "act-ev-1", "score_bps": 8500}]
            }),
            "ontology.suite is required",
        ),
        (
            "ontology",
            json!({"qualified": [], "bar_bps": 7999}),
            "ontology.bar_bps is not an integer from 8000 to 10000",
        ),
        (
            "ontology",
            json!({
                "qualified": [],
                "evidence": [
                    {"pair": ["claude", "sonnet"], "eval_run": "act-ev-1", "score_bps": 8000},
                    {"pair": ["claude", "sonnet"], "eval_run": "act-ev-2", "score_bps": 8500}
                ]
            }),
            "ontology.evidence.1.pair is named twice",
        ),
        (
            "ontology",
            json!({"qualified": [], "suite": ""}),
            "ontology.suite ",
        ),
        (
            "ontology",
            json!({"qualified": [], "suite": "a/../b"}),
            "ontology.suite ",
        ),
        (
            "ontology",
            json!({"qualified": [], "bar_bps": 10001}),
            "ontology.bar_bps ",
        ),
        (
            "ontology",
            json!({"qualified": [], "evidence": "bad"}),
            "ontology.evidence ",
        ),
        (
            "ontology",
            json!({"qualified": [], "evidence": [{"pair": ["claude", "sonnet"], "eval_run": "bad", "score_bps": 8000}]}),
            "ontology.evidence.0.eval_run ",
        ),
        (
            "ontology",
            json!({"qualified": [], "evidence": [{"pair": ["claude", "sonnet"], "eval_run": "act-ev-1", "score_bps": 10001}]}),
            "ontology.evidence.0.score_bps ",
        ),
        ("scheduling", json!(1), "scheduling is not an object"),
        ("scheduling", json!({}), "scheduling.lead_preference "),
        (
            "scheduling",
            json!({"lead_preference": [["claude", "sonnet"]], "x": 1}),
            "scheduling.x ",
        ),
        (
            "scheduling",
            json!({"lead_preference": [["codex", "sonnet"]]}),
            "scheduling.lead_preference",
        ),
        (
            "scheduling",
            json!({"lead_preference": [["agy", "sonnet"], ["codex", "claude-opus-4-1"]]}),
            "scheduling.lead_preference.1 ",
        ),
    ];
    for (member, value, prefix) in cases {
        let (reader, code, field, detail) = refused(member, value.clone());
        assert_eq!(
            (reader, code.as_str(), field.as_str()),
            (Some(member), "policy_invalid", "policy"),
            "{member} {value}"
        );
        let detail = detail.as_str().unwrap().to_owned();
        assert!(detail.starts_with(prefix), "{value}: {detail}");
    }
    // A model that matches models.never is refused though allowed.
    let mut p = with_leads();
    p["models"]["never"] = json!(["son*"]);
    let Refusal { reader, failure } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("roles"));
    let detail = failure.detail.as_str().unwrap().to_owned();
    assert!(
        detail.starts_with("roles.program_lead.models.1 "),
        "{detail}"
    );
    assert!(detail.ends_with("matches models.never"), "{detail}");
    // Empty qualified passes, and routing.map.schema is checked only when non-empty.
    let mut ont_policy = with_leads();
    ont_policy["ontology"] =
        json!({"qualified": [], "suite": "oec-design-briefs", "bar_bps": 8000, "evidence": []});
    ont_policy["routing"] = json!({
        "order": [["claude", "sonnet"], ["claude", "claude-opus-4-1"]],
        "large_lines": 500,
        "map": {
            "default": {"small": {"implementer": ["claude", "sonnet"], "verifier": ["claude", "claude-opus-4-1"]},
                "large": {"implementer": ["claude", "sonnet"], "verifier": ["claude", "claude-opus-4-1"]}},
            "schema": {"small": {"implementer": ["claude", "sonnet"], "verifier": ["claude", "claude-opus-4-1"]},
                "large": {"implementer": ["claude", "sonnet"], "verifier": ["claude", "claude-opus-4-1"]}}
        },
        "bar": {"rate": 0.4, "window_days": 7, "min_merged": 3}
    });
    assert!(check(&Fake::json(&ont_policy), None).is_ok());
    // Non-empty qualified rejects unqualified pairs in routing.map.schema.
    ont_policy["ontology"] = json!({
        "qualified": [["claude", "claude-opus-4-1"]],
        "suite": "oec-design-briefs",
        "bar_bps": 8000,
        "evidence": [{"pair": ["claude", "claude-opus-4-1"], "eval_run": "act-ev-1", "score_bps": 8000}]
    });
    let Refusal { reader, failure } = check(&Fake::json(&ont_policy), None).unwrap_err();
    assert_eq!(
        (reader, failure.code, failure.field.as_str()),
        (Some("ontology"), "policy_invalid", "policy")
    );
    assert!(
        failure
            .detail
            .as_str()
            .unwrap()
            .starts_with("routing.map.schema.small.implementer "),
        "{}",
        failure.detail
    );
    // Missing routing.map.schema when routing is present and qualified is non-empty is refused.
    ont_policy["routing"]["map"]
        .as_object_mut()
        .unwrap()
        .remove("schema");
    let Refusal { reader, failure } = check(&Fake::json(&ont_policy), None).unwrap_err();
    assert_eq!(
        (reader, failure.code, failure.field.as_str()),
        (Some("ontology"), "policy_invalid", "policy")
    );
    assert_eq!(
        failure.detail.as_str().unwrap(),
        "routing.map.schema is missing"
    );
    // Qualified pairs in routing.map.schema pass.
    ont_policy["routing"]["map"]["schema"] = json!({
        "small": {"implementer": ["claude", "claude-opus-4-1"], "verifier": ["claude", "claude-opus-4-1"]},
        "large": {"implementer": ["claude", "claude-opus-4-1"], "verifier": ["claude", "claude-opus-4-1"]}
    });
    assert!(check(&Fake::json(&ont_policy), None).is_ok());
    // The order: merge before roles, roles before ontology, ontology before scheduling.
    let mut p = with_leads();
    p["scheduling"] = json!({"lead_preference": [["codex", "sonnet"]]});
    p["ontology"] = json!({"qualified": [["claude", "opus-9"]]});
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("ontology"));
    p["roles"] = json!([]);
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("roles"));
    p["merge"] = json!({"check_minutes": 0});
    let Refusal { reader, .. } = check(&Fake::json(&p), None).unwrap_err();
    assert_eq!(reader, Some("merge"));
}

/// A store of requests and eval runs: `ont get` answers the objects of `objects`, `unavailable`
/// otherwise; every other call is refused.
struct Store {
    objects: Vec<(&'static str, &'static str, Value)>,
    gets: Vec<String>,
}
impl System for Store {
    fn call(&mut self, program: &str, args: &[String], input: &Value, _: u64) -> Answer {
        assert_eq!((program, args[0].as_str()), ("ont", "get"), "{args:?}");
        let id = &input["id"];
        let (kind, key) = (
            id["object_type"].as_str().unwrap(),
            id["native_key"].as_str().unwrap(),
        );
        self.gets.push(format!("{kind} {key}"));
        let found = self
            .objects
            .iter()
            .find(|(k, n, _)| *k == kind && *n == key);
        let v = match found {
            None => json!({"status": "refused", "code": "unavailable"}),
            Some((_, _, o)) => {
                let fields: serde_json::Map<String, Value> = (o.as_object().unwrap().iter())
                    .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                    .collect();
                json!({"status": "ok", "now": 1, "result": {"objects": [{"id": id, "head": "r#1",
                    "observations": [{"revision": "r#1", "fields": fields}]}]}})
            }
        };
        let bytes = serde_json::to_vec(&v).unwrap();
        Ok(ap::host::Reply {
            success: v["status"] == "ok",
            exit: None,
            bytes: bytes.clone(),
            stdout: bytes,
        })
    }
}

const OWNER: &str = "act-rq-0123456789abcdef0123456789abcdef";

// spec: specs/ap/policy.md#R26
#[test]
fn r26_a_guarded_list_changes_only_with_its_citations() {
    use ap::policy::{Citations, changes, citations, guard};
    let base = with_leads();
    // Unrelated edits and another order of the keys: nothing guarded changed.
    let mut head: Value =
        serde_json::from_str(&serde_json::to_string_pretty(&base).unwrap()).unwrap();
    head["quota"]["busy_limit"] = json!(90);
    head["work"]["slots"] = json!(5);
    head["roles"]["program_lead"]["effort"] = json!("low");
    head["routing"]["large_lines"] = json!(300);
    assert!(changes(&base, &head).is_empty());
    let mut s = Store {
        objects: vec![],
        gets: vec![],
    };
    let none = Citations::default();
    let ok = guard(&mut s, None, &base, &head, &none, true).unwrap();
    assert_eq!(ok["changed"], json!([]));
    assert!(s.gets.is_empty(), "the store is read only for a change");
    // Each owner list.
    for (member, path) in [
        ("models.allowed", ["models", "allowed"]),
        ("models.never", ["models", "never"]),
        ("routing.map", ["routing", "map"]),
        ("quota_routing.tiers", ["quota_routing", "tiers"]),
        ("reviews.models", ["reviews", "models"]),
    ] {
        let mut head = base.clone();
        head[path[0]][path[1]] = json!(["changed"]);
        let c = changes(&base, &head);
        assert_eq!(
            (c.owner, c.qualification),
            (vec![member.to_owned()], vec![])
        );
        let e = guard(&mut s, None, &base, &head, &none, false).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str(), &e.detail["changed"]),
            (
                "model_list_requires_owner_request",
                "request",
                &json!([member])
            )
        );
        let cited = Citations {
            requests: vec![OWNER.into()],
            eval_runs: vec![],
        };
        let ok = guard(&mut s, None, &base, &head, &cited, false).unwrap();
        assert_eq!(
            (&ok["changed"], &ok["requests"]),
            (&json!([member]), &json!([OWNER]))
        );
    }
    // A qualification list: ontology.qualified, a role's models, a role removed.
    for (member, change) in [
        (
            "ontology.qualified",
            json!({"ontology": {"qualified": [["claude", "sonnet"]]}}),
        ),
        (
            "roles.execution_lead.models",
            json!({"roles": {"execution_lead": {"models": [["claude", "sonnet"]]}}}),
        ),
    ] {
        let mut head = base.clone();
        let (k, v) = change.as_object().unwrap().iter().next().unwrap();
        let (k2, v2) = v.as_object().unwrap().iter().next().unwrap();
        head[k][k2] = match k.as_str() {
            "roles" => {
                let mut r = base["roles"][k2].clone();
                r["models"] = v2["models"].clone();
                r
            }
            _ => v2.clone(),
        };
        let c = changes(&base, &head);
        assert_eq!(c.qualification, [member], "{member}");
        let only_request = Citations {
            requests: vec![OWNER.into()],
            eval_runs: vec![],
        };
        let e = guard(&mut s, None, &base, &head, &only_request, false).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str(), &e.detail["changed"]),
            (
                "qualification_requires_eval_run",
                "eval_run",
                &json!([member])
            )
        );
        let both = Citations {
            requests: vec![OWNER.into()],
            eval_runs: vec!["act-evolve-1-2".into()],
        };
        let ok = guard(&mut s, None, &base, &head, &both, false).unwrap();
        assert_eq!(ok["eval_runs"], json!(["act-evolve-1-2"]));
    }
    let mut head = base.clone();
    head["roles"]
        .as_object_mut()
        .unwrap()
        .remove("program_lead");
    assert_eq!(
        changes(&base, &head).qualification,
        ["roles.program_lead.models"]
    );
    // The citations of a text.
    let text = format!(
        "Narrow it (owner request {OWNER}). x{OWNER} is none.\neval_run act-evr-1, eval_run: `act-evr-2`. \
         eval_run keys act-evr-3; record_eval_run act-x-1; eval_runs act-no-1; eval_run key\nact-evr-4."
    );
    assert_eq!(
        citations(&text),
        Citations {
            requests: vec![OWNER.into()],
            eval_runs: ["act-evr-1", "act-evr-2", "act-evr-3", "act-evr-4"]
                .map(String::from)
                .to_vec(),
        }
    );
}

// spec: specs/ap/policy.md#R26
#[test]
fn r26_the_store_holds_the_owner_request_and_the_eval_run() {
    use ap::policy::{Citations, guard};
    let base = with_leads();
    let mut head = base.clone();
    head["ontology"]["qualified"] = json!([["claude", "sonnet"]]);
    let request = |status: &str, verified: bool, kind: &str| json!({"status": status, "words_verified": verified, "kind": kind, "words": "w"});
    let cited = |requests: &[&str], eval_runs: &[&str]| Citations {
        requests: requests.iter().map(|k| (*k).to_owned()).collect(),
        eval_runs: eval_runs.iter().map(|k| (*k).to_owned()).collect(),
    };
    let mut s = Store {
        objects: vec![
            (
                "request",
                "act-rq-superseded",
                request("superseded", true, "order"),
            ),
            (
                "request",
                "act-rq-unverified",
                request("current", false, "order"),
            ),
            (
                "request",
                "act-rq-preference",
                request("current", true, "preference"),
            ),
            ("request", OWNER, request("current", true, "decision")),
            (
                "eval_run",
                "act-evolve-1-2",
                json!({"suite": "s", "target_model": "sonnet"}),
            ),
        ],
        gets: vec![],
    };
    for bad in [
        "act-rq-superseded",
        "act-rq-unverified",
        "act-rq-preference",
        "act-rq-absent",
    ] {
        let e = guard(
            &mut s,
            Some("/scratch/store"),
            &base,
            &head,
            &cited(&[bad], &["act-evolve-1-2"]),
            true,
        )
        .unwrap_err();
        assert_eq!(e.code, "model_list_requires_owner_request", "{bad}");
    }
    let e = guard(
        &mut s,
        None,
        &base,
        &head,
        &cited(&[OWNER], &["act-evolve-9"]),
        true,
    )
    .unwrap_err();
    assert_eq!(e.code, "qualification_requires_eval_run");
    // M3: verify-store enforces that evidence[].eval_run exists and matches suite, model, and score.
    let mut head_ev = base.clone();
    head_ev["ontology"] = json!({
        "qualified": [["claude", "sonnet"]],
        "suite": "oec-design-briefs",
        "bar_bps": 8000,
        "evidence": [{"pair": ["claude", "sonnet"], "eval_run": "act-evolve-1-2", "score_bps": 8500}]
    });
    // Stored act-evolve-1-2 has suite "s", not "oec-design-briefs".
    let e = guard(
        &mut s,
        None,
        &base,
        &head_ev,
        &cited(&[OWNER], &["act-evolve-1-2"]),
        true,
    )
    .unwrap_err();
    assert_eq!(e.code, "qualification_requires_eval_run");
    assert_eq!(
        e.detail["why"],
        json!("eval_run suite does not match oec-design-briefs")
    );
    let mut s_ev = Store {
        objects: vec![
            ("request", OWNER, request("current", true, "decision")),
            (
                "eval_run",
                "act-oec-ok",
                json!({"suite": "oec-design-briefs", "target_model": "sonnet", "score_bps": 8500}),
            ),
            (
                "eval_run",
                "act-oec-wrong-model",
                json!({"suite": "oec-design-briefs", "target_model": "opus", "score_bps": 8500}),
            ),
            (
                "eval_run",
                "act-oec-low-score",
                json!({"suite": "oec-design-briefs", "target_model": "sonnet", "score_bps": 7333}),
            ),
        ],
        gets: vec![],
    };
    head_ev["ontology"]["evidence"][0]["eval_run"] = json!("act-oec-wrong-model");
    let e = guard(
        &mut s_ev,
        None,
        &base,
        &head_ev,
        &cited(&[OWNER], &["act-oec-wrong-model"]),
        true,
    )
    .unwrap_err();
    assert_eq!(e.code, "qualification_requires_eval_run");
    assert_eq!(
        e.detail["why"],
        json!("eval_run target_model does not match pair")
    );
    head_ev["ontology"]["evidence"][0]["eval_run"] = json!("act-oec-low-score");
    let e = guard(
        &mut s_ev,
        None,
        &base,
        &head_ev,
        &cited(&[OWNER], &["act-oec-low-score"]),
        true,
    )
    .unwrap_err();
    assert_eq!(e.code, "qualification_requires_eval_run");
    assert_eq!(
        e.detail["why"],
        json!("eval_run score_bps mismatch or under bar_bps")
    );
    head_ev["ontology"]["evidence"][0]["eval_run"] = json!("act-oec-ok");
    let ok = guard(
        &mut s_ev,
        None,
        &base,
        &head_ev,
        &cited(&[OWNER], &["act-oec-ok"]),
        true,
    )
    .unwrap();
    assert_eq!(ok["status"], json!("ok"));
    assert!(s_ev.gets.contains(&"eval_run act-oec-ok".to_owned()));
    // Original valid check with matching store record for base->head.
    let mut s_match = Store {
        objects: vec![
            ("request", OWNER, request("current", true, "decision")),
            (
                "eval_run",
                "act-evolve-1-2",
                json!({"suite": "oec-design-briefs", "target_model": "sonnet", "score_bps": 8000}),
            ),
        ],
        gets: vec![],
    };
    let mut head_match = base.clone();
    head_match["ontology"] = json!({
        "qualified": [["claude", "sonnet"]],
        "suite": "oec-design-briefs",
        "bar_bps": 8000,
        "evidence": [{"pair": ["claude", "sonnet"], "eval_run": "act-evolve-1-2", "score_bps": 8000}]
    });
    let ok = guard(
        &mut s_match,
        None,
        &base,
        &head_match,
        &cited(
            &["act-rq-unverified", OWNER],
            &["act-evolve-9", "act-evolve-1-2"],
        ),
        true,
    )
    .unwrap();
    assert_eq!(
        ok,
        json!({"status": "ok", "changed": ["ontology.qualified", "ontology.evidence"], "requests": [OWNER],
            "eval_runs": ["act-evolve-1-2"]})
    );
    assert!(
        s_match.gets.contains(&format!("request {OWNER}")),
        "{:?}",
        s_match.gets
    );
    assert!(
        s_match.gets.contains(&"eval_run act-evolve-1-2".to_owned()),
        "{:?}",
        s_match.gets
    );
}

// spec: specs/ap/policy.md#R26
#[test]
fn r26_the_command_compares_two_files() {
    let dir = scratch("guard");
    let (base, head) = (dir.join("base.json"), dir.join("head.json"));
    let p = with_leads();
    std::fs::write(&base, serde_json::to_string_pretty(&p).unwrap()).unwrap();
    let mut q = p.clone();
    q["quota"]["busy_limit"] = json!(90);
    std::fs::write(&head, q.to_string()).unwrap();
    let (b, h) = (base.to_str().unwrap(), head.to_str().unwrap());
    // Unchanged lists: exit 0 without a read of the store, even with --verify-store.
    let out = ap(
        &[
            "policy",
            "guard",
            "--head",
            h,
            "--base",
            b,
            "--verify-store",
            "--store",
            "/nonexistent/store",
        ],
        None,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        v,
        json!({"status": "ok", "changed": [], "requests": [], "eval_runs": []})
    );
    // A changed qualification list.
    q["ontology"]["qualified"] = json!([["claude", "sonnet"]]);
    std::fs::write(&head, q.to_string()).unwrap();
    let out = ap(&["policy", "guard", "--base", b, "--head", h], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        e,
        json!({"error": {"code": "model_list_requires_owner_request", "field": "request",
            "detail": {"changed": ["ontology.qualified"], "requests": []}}})
    );
    let out = ap(
        &[
            "policy",
            "guard",
            "--base",
            b,
            "--head",
            h,
            "--request",
            OWNER,
        ],
        None,
    );
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        (out.status.code(), &e["error"]["code"]),
        (Some(2), &json!("qualification_requires_eval_run"))
    );
    let out = ap(
        &[
            "policy",
            "guard",
            "--eval-run",
            "act-evolve-1-2",
            "--base",
            b,
            "--head",
            h,
            "--request",
            OWNER,
        ],
        None,
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["changed"], json!(["ontology.qualified"]));
    // Forms refused: usage, and a file that is not one JSON object.
    for args in [
        vec!["policy", "guard", "--base", b],
        vec![
            "policy",
            "guard",
            "--base",
            b,
            "--head",
            h,
            "--request",
            "rq-1",
        ],
        vec![
            "policy", "guard", "--base", b, "--head", h, "--store", "relative",
        ],
        vec!["policy", "guard", "--base", b, "--base", b, "--head", h],
        vec![
            "policy",
            "guard",
            "--base",
            b,
            "--head",
            h,
            "--verify-store",
            "--verify-store",
        ],
    ] {
        let out = ap(&args, None);
        let e: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(
            (out.status.code(), &e["error"]["code"]),
            (Some(2), &json!("usage")),
            "{args:?}"
        );
    }
    std::fs::write(&head, "[1]").unwrap();
    let out = ap(&["policy", "guard", "--base", b, "--head", h], None);
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        (out.status.code(), &e["error"]["code"], &e["error"]["field"]),
        (Some(2), &json!("policy_invalid"), &json!("head"))
    );
    let gone = dir.join("gone.json");
    let out = ap(
        &[
            "policy",
            "guard",
            "--base",
            gone.to_str().unwrap(),
            "--head",
            b,
        ],
        None,
    );
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(e["error"]["field"], "base");
    let _ = std::fs::remove_dir_all(&dir);
}

// spec: specs/ap/policy.md#R25
#[test]
fn r25_the_repository_policy_holds_scheduling_alone_of_the_three_members() {
    let bytes = include_bytes!("../../../host/etc/agent-platform/policy.json");
    let p: Value = serde_json::from_slice(bytes).unwrap();
    for member in ["roles", "ontology"] {
        assert!(p.get(member).is_none(), "{member}");
    }
    let scheduling = p["scheduling"].as_object().unwrap();
    assert_eq!(scheduling.keys().collect::<Vec<_>>(), ["lead_preference"]);
}

// spec: specs/ap/policy.md#R5
#[test]
fn r5_models_never_rejects_xhigh_models() {
    let bytes = include_bytes!("../../../host/etc/agent-platform/policy.json");
    let base: Value = serde_json::from_slice(bytes).unwrap();
    assert!(
        base["models"]["never"]
            .as_array()
            .is_some_and(|n| n.contains(&json!("*-xhigh"))),
        "host policy models.never must include *-xhigh"
    );
    for bad in [
        "gemini-4-neon-xhigh",
        "gemini-helium-xhigh",
        "gpt-6.2-sol-xhigh",
        "claude-opus-5-5-xhigh",
    ] {
        // Even if added to models.allowed, models.never ("*-xhigh") blocks it in scheduling & quota_routing.
        let mut p = base.clone();
        p["models"]["allowed"]
            .as_array_mut()
            .unwrap()
            .push(json!(bad));
        p["scheduling"] = json!({"lead_preference": [["agy", bad]]});
        let Refusal { reader, failure } = check(&Fake::json(&p), None).unwrap_err();
        assert_eq!(reader, Some("scheduling"), "{bad}");
        let detail = failure.detail.as_str().unwrap();
        assert!(detail.ends_with("matches models.never"), "{bad}: {detail}");
    }
}

// spec: specs/ap/check.md#R16
#[test]
fn policy_check_validates_availability_class_staleness_slo_and_owing_use() {
    let bytes = include_bytes!("../../../host/etc/agent-platform/policy.json");
    let base: Value = serde_json::from_slice(bytes).unwrap();
    assert_eq!(base["hosts"]["pc"]["availability_class"], "intermittent");
    assert_eq!(base["hosts"]["cloud"]["availability_class"], "on_demand");
    assert_eq!(
        base["owing_use"]["legacy_manual_cutoff"],
        "2026-12-21T00:00:00Z"
    );
    assert_eq!(check(&Fake::json(&base), None).unwrap()["status"], "ok");

    // Absent owing_use still passes.
    let mut without_owing = base.clone();
    without_owing.as_object_mut().unwrap().remove("owing_use");
    assert_eq!(
        check(&Fake::json(&without_owing), None).unwrap()["status"],
        "ok"
    );

    // Invalid owing_use cutoff refused.
    let mut bad_owing = base.clone();
    bad_owing["owing_use"]["legacy_manual_cutoff"] = json!("not-a-timestamp");
    let Refusal { failure, .. } = check(&Fake::json(&bad_owing), None).unwrap_err();
    assert_eq!(failure.code, "policy_invalid");
    assert!(
        failure
            .detail
            .as_str()
            .unwrap()
            .starts_with("owing_use.legacy_manual_cutoff "),
        "{}",
        failure.detail
    );

    // Invalid availability_class and staleness_slo_hours refused.
    let mut bad_class = base.clone();
    bad_class["hosts"]["pc"]["availability_class"] = json!("sometimes");
    let Refusal { reader, failure } = check(&Fake::json(&bad_class), None).unwrap_err();
    assert_eq!((reader, failure.code), (Some("check"), "policy_invalid"));
    assert!(
        failure
            .detail
            .as_str()
            .unwrap()
            .starts_with("hosts.pc.availability_class "),
        "{}",
        failure.detail
    );

    let mut bad_slo = base;
    bad_slo["hosts"]["cloud"]["staleness_slo_hours"] = json!(8761);
    let Refusal { reader, failure } = check(&Fake::json(&bad_slo), None).unwrap_err();
    assert_eq!((reader, failure.code), (Some("check"), "policy_invalid"));
    assert!(
        failure
            .detail
            .as_str()
            .unwrap()
            .starts_with("hosts.cloud.staleness_slo_hours "),
        "{}",
        failure.detail
    );
}
