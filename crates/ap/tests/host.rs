//! The items of `ap::host` that the verbs share: the real `Host`, the JSON command line and the
//! session id that `ap run` takes from the kernel.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::host::{Answer, Host, Reply, System};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

#[test]
fn host_call_boundaries() {
    assert!(
        Host.call("/missing-ap-fixture", &[], &Value::Null, 100)
            .is_err()
    );
    let out = Host
        .call(
            "sh",
            &[
                "-c".into(),
                "printf '{\"code\":\"fixture\"}' >&2; exit 1".into(),
            ],
            &Value::Null,
            1000,
        )
        .unwrap();
    assert!(!out.success);
    assert_eq!(
        serde_json::from_slice::<Value>(&out.bytes).unwrap()["code"],
        "fixture"
    );
    assert!(Host.call("sleep", &["2".into()], &Value::Null, 10).is_err());
}

#[test]
fn host_call_answers_with_stderr_when_stdout_is_empty() {
    let out = Host
        .call(
            "sh",
            &["-c".into(), "printf diagnostic >&2".into()],
            &Value::Null,
            1000,
        )
        .unwrap();
    assert!(out.success);
    assert!(out.stdout.is_empty());
    assert_eq!(out.bytes, b"diagnostic");
}

/// The command line of `ap review` is the JSON command line of the host: one argument, one JSON
/// object of at most 1 MiB on stdin, a refusal on stderr with nothing on stdout.
#[test]
fn json_cli_refuses_a_bad_stdin() {
    for input in [b"{} {}".to_vec(), b"[]".to_vec(), vec![b' '; 1_048_577]] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(["review", "start"])
            .env("AP_CALLS_LOG", "")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        let v: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert!(v["error"]["code"].is_string());
    }
}

/// `ap run` reads its session id from the kernel; a file that is not a UUID is a failed launch.
struct Kernel {
    uuid: Vec<u8>,
}
impl System for Kernel {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        Host.call(program, args, input, ms)
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if path == "/proc/sys/kernel/random/uuid" {
            return Ok(self.uuid.clone());
        }
        Host.read(path)
    }
    fn units(&self) -> bool {
        true
    }
}

#[test]
fn a_session_id_that_is_not_a_uuid_fails_the_launch() {
    for (n, uuid) in [
        &b""[..],
        b"not-a-uuid\n",
        b"11111111-2222-4333-8444-55555555555G\n",
    ]
    .into_iter()
    .enumerate()
    {
        let t: PathBuf =
            std::env::temp_dir().join(format!("ap-host-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        for d in ["account", "cwd"] {
            std::fs::create_dir_all(t.join(d)).unwrap();
        }
        std::fs::write(t.join("prompt.md"), "Review.\n").unwrap();
        let p = |rel: &str| t.join(rel).to_str().unwrap().to_owned();
        let request = json!({"role":"reviewer","account":p("account"),"model":"sonnet","effort":"high",
            "cwd":p("cwd"),"prompt":p("prompt.md"),"out":p("out"),"limits":{"scratch":p("scratch")}});
        let (record, status) = ap::run::execute(
            &mut Kernel {
                uuid: uuid.to_vec(),
            },
            &request,
        )
        .unwrap();
        assert_eq!(
            (record["state"].as_str(), record["unmet"].as_str(), status),
            (Some("failed"), Some("launch"), 3),
            "{record}"
        );
        let _ = std::fs::remove_dir_all(&t);
    }
}

/// A fake program written to a temporary directory: the file `name` runs `body` under `sh`, in a directory of its own per call, since the tests run in parallel.
fn fake(name: &str, body: &str) -> (PathBuf, PathBuf) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ap-host-limit-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    // A child process writes the file, so that this process never holds a write descriptor of it: another
    // test thread that forks meanwhile would copy the descriptor, and the exec of the fake would fail
    // with "text file busy" until that child execs.
    let mut writer = Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(&path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
        .unwrap();
    assert!(writer.wait().unwrap().success());
    (dir, path)
}

/// Shell text that prints one JSON string of `n` bytes in all.
fn json_of(n: usize) -> String {
    format!(
        "printf '\"'; head -c {} /dev/zero | tr '\\0' a; printf '\"'",
        n - 2
    )
}

#[test]
fn answer_over_one_mib_is_read() {
    let n = 2 * 1_048_576;
    let (dir, path) = fake("ont", &json_of(n));
    let out = Host
        .call(path.to_str().unwrap(), &[], &Value::Null, 20_000)
        .unwrap();
    assert!(out.success);
    assert_eq!(out.stdout.len(), n);
    assert!(serde_json::from_slice::<Value>(&out.stdout).is_ok());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn answer_over_eight_mib_is_process_failed() {
    let (dir, path) = fake("ont", &json_of(9 * 1_048_576));
    let out = Host.call(path.to_str().unwrap(), &[], &Value::Null, 20_000);
    assert_eq!(out.err().unwrap().code, "process_failed");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn error_over_one_mib_is_process_failed() {
    let (dir, path) = fake("ont", "head -c 2097152 /dev/zero | tr '\\0' a >&2; exit 1");
    let out = Host.call(path.to_str().unwrap(), &[], &Value::Null, 20_000);
    assert_eq!(out.err().unwrap().code, "process_failed");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn other_program_keeps_one_mib() {
    let (dir, path) = fake("other", &json_of(2 * 1_048_576));
    let out = Host.call(path.to_str().unwrap(), &[], &Value::Null, 20_000);
    assert_eq!(out.err().unwrap().code, "process_failed");
    let _ = std::fs::remove_dir_all(dir);
}

/// The `detail` of a failed call: the cause, the milliseconds and the bound, and the stream when
/// the cause is `output_too_large`.
fn detail_of(out: Answer) -> Value {
    let failure = out.err().unwrap();
    assert_eq!(failure.code, "process_failed");
    failure.detail
}

#[test]
fn process_failed_names_its_cause() {
    // spawn: a path that does not exist; the secret word of its arguments stays out of the detail.
    let d = detail_of(Host.call(
        "/missing-ap-fixture",
        &["token-word-1234".into()],
        &json!({"secret": "input-word-5678"}),
        700,
    ));
    assert_eq!(d["cause"], "spawn");
    assert_eq!(d["bound_ms"], 700);
    assert!(d["ms"].is_u64());
    assert!(d.get("stream").is_none());
    let text = d.to_string();
    assert!(!text.contains("token-word-1234") && !text.contains("input-word-5678"));

    // timeout: a program that sleeps past a bound of 500 ms.
    let d = detail_of(Host.call("sleep", &["5".into()], &Value::Null, 500));
    assert_eq!(d["cause"], "timeout");
    assert_eq!(d["bound_ms"], 500);
    assert!(d["ms"].as_u64().unwrap() >= 500);
    assert!(d.get("stream").is_none());

    // output_too_large: stdout of a fake `ont` over 8 MiB, then stderr over 1 MiB.
    let (dir, path) = fake("ont", &json_of(9 * 1_048_576));
    let d = detail_of(Host.call(path.to_str().unwrap(), &[], &Value::Null, 20_000));
    assert_eq!(d["cause"], "output_too_large");
    assert_eq!(d["stream"], "stdout");
    assert_eq!(d["bound_ms"], 20_000);
    assert!(d["ms"].is_u64());
    let _ = std::fs::remove_dir_all(dir);
    let (dir, path) = fake("ont", "head -c 2097152 /dev/zero | tr '\\0' a >&2; exit 1");
    let d = detail_of(Host.call(path.to_str().unwrap(), &[], &Value::Null, 20_000));
    assert_eq!(d["cause"], "output_too_large");
    assert_eq!(d["stream"], "stderr");
    let _ = std::fs::remove_dir_all(dir);

    // stdin: 1 MiB to a program that exits at once without reading it.
    let big = json!("a".repeat(1_048_576));
    let d = detail_of(Host.call("sh", &["-c".into(), "exit 0".into()], &big, 20_000));
    assert_eq!(d["cause"], "stdin");
    assert_eq!(d["bound_ms"], 20_000);
    assert!(d.get("stream").is_none());
    // The same from a program that failed: its own words are the answer.
    let words = "echo store_failure@here >&2; exit 1".into();
    let reply = Host.call("sh", &["-c".into(), words], &big, 20_000);
    let reply = reply.unwrap_or_else(|e| panic!("{} {}", e.code, e.detail));
    assert_eq!((reply.success, reply.exit), (false, Some(1)));
    assert_eq!(reply.bytes, b"store_failure@here\n");
}

/// A store of scripted answers for `check::record_host_readings`: each call takes the next answer
/// and is recorded with its program, arguments, input and bound.
struct Script {
    answers: std::collections::VecDeque<Answer>,
    calls: Vec<(String, Vec<String>, Value, u64)>,
}
impl Script {
    fn new(answers: Vec<Answer>) -> Self {
        Self {
            answers: answers.into(),
            calls: vec![],
        }
    }
}
impl System for Script {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        self.calls
            .push((program.to_owned(), args.to_vec(), input.clone(), ms));
        self.answers.pop_front().expect("an answer for every call")
    }
}
fn answer(success: bool, v: &Value) -> Answer {
    let bytes = serde_json::to_vec(v).unwrap();
    Ok(Reply {
        success,
        exit: Some(if success { 0 } else { 2 }),
        stdout: bytes.clone(),
        bytes,
    })
}
fn pc() -> ap::check::Pc {
    ap::check::Pc {
        ssh: "user@pc-node".into(),
        work: "/work".into(),
        busy_load: 1.5,
        min_available_mb: 2_048,
        review_min_available_mb: 1_000,
        max_slots: 3,
        cargo_jobs: 6,
        slot_wait_seconds: 180,
        max_authors: None,
        stages: None,
        windows: None,
    }
}
fn reading() -> ap::check::Reading {
    ap::check::Reading {
        cpus: 8,
        load_x100: 13,
        available_mb: 2_048,
        observed_at: "2026-12-12T05:00:00Z".into(),
    }
}
fn applied(outcome: &str) -> Answer {
    answer(
        true,
        &json!({"status": "ok", "result": {"outcome": outcome, "edits": []}}),
    )
}
/// The apply's body, after a get: `ont action apply --client ap --store <store>` claiming `dispatch`.
fn applied_body(s: &Script) -> &Value {
    let (program, args, body, _) = &s.calls[1];
    assert_eq!(program, "ont");
    assert_eq!(
        args,
        &["action", "apply", "--client", "ap", "--store", "/scratch"]
    );
    assert_eq!(body["action_type"], "record_host_readings");
    assert_eq!(body["role"], "dispatch");
    assert_eq!(body["agent"], "ap-check");
    let id = body["request_id"].as_str().unwrap();
    assert!(id.len() == 35 && id.starts_with("hr-"), "{id}");
    assert!(id[3..].bytes().all(|c| c.is_ascii_hexdigit()), "{id}");
    body
}

// spec: specs/ap/run.md#R76
#[test]
fn a_reading_is_the_probe_with_its_load_times_100_rounded() {
    let probe = ap::check::probe_line("8 0.125 2097152").unwrap();
    let r = ap::check::reading_of(&probe, probe.available_mb(), "2026-12-12T05:00:00Z");
    assert_eq!(r, reading());
    let busy = ap::check::probe_line("4 3.996 1048576").unwrap();
    let r = ap::check::reading_of(&busy, busy.available_mb(), "2026-12-12T05:01:00Z");
    assert_eq!((r.cpus, r.load_x100, r.available_mb), (4, 400, 1_024));
    assert_eq!(r.observed_at, "2026-12-12T05:01:00Z");
}

// spec: specs/ap/run.md#R76
#[test]
fn an_existing_host_takes_a_newer_reading_with_its_declaration() {
    let field = |v: &str| json!({"kind": "value", "value": v});
    let fields = |node: &str, at: &str| {
        json!({"node": field(node), "machine": field("pc-machine"), "declared_at": field(at),
               "observed_at": field("2026-12-12T04:00:00Z")})
    };
    let get = |id: &Value| {
        json!({"status": "ok", "result": {"objects": [{"id": id, "head": "r2", "observations": [
            {"revision": "r1", "fields": fields("old-node", "2026-11-01T00:00:00Z")},
            {"revision": "r2", "fields": fields("pc-tailnet", "2026-12-01T00:00:00Z")}]}]}})
    };
    let host = json!({"object_type": "host", "namespace": {"instance": "vps://palantirkc", "account": "root"},
                      "native_key": "pc"});
    let mut s = Script::new(vec![answer(true, &get(&host)), applied("applied")]);
    assert!(ap::check::record_host_readings(
        &mut s,
        Some("/scratch"),
        "ap-check",
        &pc(),
        &reading()
    ));
    assert_eq!(s.calls.len(), 2);
    let (program, args, body, _) = &s.calls[0];
    assert_eq!(
        (program.as_str(), args.as_slice()),
        (
            "ont",
            &["get".to_owned(), "--store".into(), "/scratch".into()][..]
        )
    );
    assert_eq!(body, &json!({ "id": host }));
    let body = applied_body(&s);
    assert_eq!(
        body["parameters"],
        json!({"host": host, "node": "pc-tailnet", "machine": "pc-machine",
               "declared_at": "2026-12-01T00:00:00Z", "cpus": 8, "load_x100": 13, "available_mb": 2048,
               "observed_at": "2026-12-12T05:00:00Z"})
    );
    assert!(s.calls.iter().all(|c| c.3 <= 5_000), "{:?}", s.calls);
}

// spec: specs/ap/run.md#R76
#[test]
fn a_missing_host_is_declared_as_the_pc_of_the_policy() {
    let unavailable = json!({"status": "refused", "code": "unavailable"});
    let mut first = None;
    for outcome in ["applied", "already_applied"] {
        let mut s = Script::new(vec![answer(false, &unavailable), applied(outcome)]);
        assert!(ap::check::record_host_readings(
            &mut s,
            Some("/scratch"),
            "ap-check",
            &pc(),
            &reading()
        ));
        let body = applied_body(&s).clone();
        let p = &body["parameters"];
        assert_eq!(
            (
                &p["node"],
                &p["machine"],
                &p["declared_at"],
                &p["observed_at"]
            ),
            (
                &json!("user@pc-node"),
                &json!("pc"),
                &json!("2026-12-12T05:00:00Z"),
                &json!("2026-12-12T05:00:00Z")
            )
        );
        // The same reading is the same request.
        let id = body["request_id"].clone();
        assert_eq!(first.get_or_insert(id.clone()), &id);
        assert!(s.calls.iter().all(|c| c.3 <= 5_000), "{:?}", s.calls);
    }
}

// spec: specs/ap/run.md#R76
#[test]
fn a_refused_apply_or_a_failed_get_records_nothing() {
    let unavailable = json!({"status": "refused", "code": "unavailable"});
    let older =
        json!({"status": "refused", "code": "submission_criteria", "failed": ["older_reading"]});
    let busy = json!({"status": "refused", "code": "store_busy"});
    let failed = || {
        Err(ap::host::Failure {
            code: "process_failed",
            field: "ont".into(),
            detail: Value::Null,
        })
    };
    let cases: Vec<(Vec<Answer>, usize)> = vec![
        (vec![answer(false, &unavailable), answer(false, &older)], 2),
        (vec![answer(false, &unavailable), answer(false, &busy)], 2),
        (vec![answer(false, &unavailable), failed()], 2),
        (vec![failed()], 1),
        (vec![answer(false, &busy)], 1),
        (
            vec![answer(
                true,
                &json!({"status": "ok", "result": {"objects": []}}),
            )],
            1,
        ),
    ];
    for (answers, calls) in cases {
        let mut s = Script::new(answers);
        assert!(!ap::check::record_host_readings(
            &mut s,
            None,
            "ap-check",
            &pc(),
            &reading()
        ));
        assert_eq!(s.calls.len(), calls, "{:?}", s.calls);
        assert!(
            s.calls
                .iter()
                .all(|c| c.3 <= 5_000 && !c.1.contains(&"--store".to_owned()))
        );
    }
}
