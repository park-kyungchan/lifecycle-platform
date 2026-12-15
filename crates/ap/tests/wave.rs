//! Contract tests for `ap wave brief` and `ap wave result` (`specs/ap/wave.md` R1 to R10).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::host::{Answer, Failure, Reply, System};
use ap::wave::{Args, Call, execute, parse, text_of};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn args(words: &[&str]) -> Vec<OsString> {
    words.iter().map(OsString::from).collect()
}

fn ok_reply(v: Value) -> Answer {
    let bytes = serde_json::to_vec(&v).unwrap();
    Ok(Reply {
        success: true,
        exit: Some(0),
        stdout: bytes.clone(),
        bytes,
    })
}

fn refused_reply(v: Value) -> Answer {
    let bytes = serde_json::to_vec(&v).unwrap();
    Ok(Reply {
        success: false,
        exit: Some(1),
        stdout: bytes.clone(),
        bytes,
    })
}

fn wrap_fields(obj: Value) -> Value {
    let mut fields = serde_json::Map::new();
    for (k, v) in obj.as_object().unwrap() {
        if v.is_null() {
            fields.insert(k.clone(), json!({"kind": "absent"}));
        } else {
            fields.insert(k.clone(), json!({"kind": "value", "value": v}));
        }
    }
    Value::Object(fields)
}

fn search_object(kind: &str, key: &str, fields: Value) -> Value {
    json!({
        "id": {
            "object_type": kind,
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "native_key": key,
        },
        "head": {
            "revision": "rev-1",
            "fields": wrap_fields(fields),
        }
    })
}

struct FakeStore {
    fns: BTreeMap<String, Value>,
    objects: BTreeMap<String, Vec<Value>>,
    calls: Vec<(Vec<String>, Value)>,
    stores: Vec<Option<String>>,
    refuse: Option<(String, Value)>,
    unqualified: Option<String>,
    raw_fn: Option<(String, Value)>,
    store_url_env: Option<OsString>,
}

impl FakeStore {
    fn empty() -> Self {
        Self {
            fns: BTreeMap::new(),
            objects: BTreeMap::new(),
            calls: vec![],
            stores: vec![],
            refuse: None,
            unqualified: None,
            raw_fn: None,
            store_url_env: None,
        }
    }

    fn with_sample_wave() -> Self {
        let mut f = Self::empty();
        f.fns.insert(
            "sql_wave_brief".into(),
            json!([{
                "wave": "oec-wave-3a",
                "intent_key": "ontology-engineering-capability",
                "number": 3,
                "priority": 1,
                "state": "running",
                "design_path": "docs/designs/lifecycle-ontology-wave-2.md",
                "design_heading": "14.4 Wave 3a",
                "design_digest": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "plan_digest": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "lead_session": "lead-sess-1",
                "lead_lease_until": "2026-12-16T06:00:00Z",
                "limits": "6 units, 12 hours",
                "limits_extra": "Stop on 2 consecutive check failures",
                "opened_at": "2026-12-15T10:00:00Z",
                "ended_at": "",
                "end_reason": "",
                "units": 3,
                "units_open": 2,
                "units_merged": 1,
                "open_questions": 2,
                "open_user_questions": 1,
                "decisions": 1,
                "active_holds": 0
            }]),
        );
        f.fns.insert(
            "sql_open_questions".into(),
            json!([
                {
                    "question": "q-due-first",
                    "to": "user",
                    "from": "lead-sess-1",
                    "class": "decision",
                    "text": "Approve wave 3b scope?",
                    "default_answer": "Proceed with brief+result only.",
                    "command": "",
                    "readback": "",
                    "undo": "",
                    "due_at": "2026-12-16T00:00:00Z",
                    "asked_at": "2026-12-15T11:00:00Z",
                    "intent_key": "ontology-engineering-capability",
                    "wave_key": "oec-wave-3a",
                    "unit_key": ""
                },
                {
                    "question": "q-design",
                    "to": "design_lead",
                    "from": "lead-sess-1",
                    "class": "clarification",
                    "text": "Keep text table\ncompact?",
                    "default_answer": "",
                    "command": "",
                    "readback": "",
                    "undo": "",
                    "due_at": "",
                    "asked_at": "2026-12-15T12:00:00Z",
                    "intent_key": "ontology-engineering-capability",
                    "wave_key": "oec-wave-3a",
                    "unit_key": "u-b"
                }
            ]),
        );
        f.fns.insert(
            "sql_wave_result".into(),
            json!([
                {
                    "kind": "decision",
                    "key": "d-1",
                    "state": "choice_where_silent",
                    "detail": "Normalized empty SQL strings to null.",
                    "at": "2026-12-15T11:30:00Z"
                },
                {
                    "kind": "question",
                    "key": "q-due-first",
                    "state": "open",
                    "detail": "Approve wave 3b scope?",
                    "at": "2026-12-15T11:00:00Z"
                },
                {
                    "kind": "unit",
                    "key": "u-a",
                    "state": "merged",
                    "detail": "1111111111111111111111111111111111111111",
                    "at": "2026-12-15T12:00:00Z"
                },
                {
                    "kind": "wave",
                    "key": "oec-wave-3a",
                    "state": "running",
                    "detail": "",
                    "at": "2026-12-15T10:00:00Z"
                }
            ]),
        );
        f.objects.insert(
            "unit".into(),
            vec![
                // Dependent unit comes alphabetically before its dependency to verify topo order.
                search_object(
                    "unit",
                    "u-a-child",
                    json!({
                        "intent": {"object_type": "intent", "native_key": "ontology-engineering-capability"},
                        "wave": 3,
                        "state": "stopped",
                        "class": "contract",
                        "kind": "rust",
                        "pull_request": 705,
                        "merged_commit": null,
                        "stop_cause": "check_failed",
                        "depends_on": [
                            {"object_type": "unit", "native_key": "u-z-root"},
                            {"object_type": "unit", "native_key": "u-prev-wave"}
                        ]
                    }),
                ),
                // Root unit in wave via integer wave + intent.
                search_object(
                    "unit",
                    "u-z-root",
                    json!({
                        "intent": {"object_type": "intent", "native_key": "ontology-engineering-capability"},
                        "wave": 3,
                        "state": "merged",
                        "class": "plain",
                        "kind": "schema",
                        "pull_request": 701,
                        "merged_commit": "1111111111111111111111111111111111111111",
                        "stop_cause": null,
                        "depends_on": []
                    }),
                ),
                // Unit matched explicitly by wave_ref (even with different integer wave).
                search_object(
                    "unit",
                    "u-b-ref",
                    json!({
                        "intent": {"object_type": "intent", "native_key": "ontology-engineering-capability"},
                        "wave": 99,
                        "wave_ref": {"object_type": "wave", "native_key": "oec-wave-3a"},
                        "state": "ready",
                        "class": "effect",
                        "kind": null,
                        "pull_request": null,
                        "merged_commit": null,
                        "stop_cause": null,
                        "depends_on": []
                    }),
                ),
                // Excluded: wave_ref points to another wave even though wave==3 and intent matches.
                search_object(
                    "unit",
                    "u-other-ref",
                    json!({
                        "intent": {"object_type": "intent", "native_key": "ontology-engineering-capability"},
                        "wave": 3,
                        "wave_ref": {"object_type": "wave", "native_key": "oec-wave-3b"},
                        "state": "draft",
                        "class": "plain"
                    }),
                ),
                // Excluded: different wave number.
                search_object(
                    "unit",
                    "u-prev-wave",
                    json!({
                        "intent": {"object_type": "intent", "native_key": "ontology-engineering-capability"},
                        "wave": 2,
                        "state": "merged",
                        "class": "plain"
                    }),
                ),
                // Excluded: different intent, same wave number.
                search_object(
                    "unit",
                    "u-other-intent",
                    json!({
                        "intent": {"object_type": "intent", "native_key": "other-intent"},
                        "wave": 3,
                        "state": "ready",
                        "class": "plain"
                    }),
                ),
            ],
        );
        f.objects.insert(
            "request".into(),
            vec![
                // Included: route == subject -> intent.
                search_object(
                    "request",
                    "rq-2",
                    json!({
                        "status": "current",
                        "route": "subject",
                        "subject": {"object_type": "intent", "native_key": "ontology-engineering-capability"},
                        "kind": "decision",
                        "said_at": "2026-12-15T09:00:00Z",
                        "words_verified": true
                    }),
                ),
                // Included: legacy route == intent.
                search_object(
                    "request",
                    "rq-1",
                    json!({
                        "status": "current",
                        "route": "intent",
                        "intent": {"object_type": "intent", "native_key": "ontology-engineering-capability"},
                        "kind": "order",
                        "said_at": "2026-12-14T08:00:00Z",
                        "words_verified": false
                    }),
                ),
                // Included: route == subject -> wave directly.
                search_object(
                    "request",
                    "rq-3-wave",
                    json!({
                        "status": "current",
                        "route": "subject",
                        "subject": {"object_type": "wave", "native_key": "oec-wave-3a"},
                        "kind": "answer",
                        "said_at": "2026-12-15T09:00:00Z",
                        "words_verified": true
                    }),
                ),
                // Excluded: different intent.
                search_object(
                    "request",
                    "rq-other-intent",
                    json!({
                        "status": "current",
                        "route": "subject",
                        "subject": {"object_type": "intent", "native_key": "other-intent"},
                        "kind": "order",
                        "said_at": "2026-12-15T01:00:00Z",
                        "words_verified": true
                    }),
                ),
                // Excluded: different wave.
                search_object(
                    "request",
                    "rq-other-wave",
                    json!({
                        "status": "current",
                        "route": "subject",
                        "subject": {"object_type": "wave", "native_key": "oec-wave-3b"},
                        "kind": "order",
                        "said_at": "2026-12-15T01:00:00Z",
                        "words_verified": true
                    }),
                ),
                // Excluded: routed to a unit, not the intent or wave.
                search_object(
                    "request",
                    "rq-unit",
                    json!({
                        "status": "current",
                        "route": "subject",
                        "subject": {"object_type": "unit", "native_key": "u-z-root"},
                        "kind": "note",
                        "said_at": "2026-12-15T02:00:00Z",
                        "words_verified": true
                    }),
                ),
            ],
        );
        f
    }
}

impl System for FakeStore {
    fn call(&mut self, program: &str, raw_args: &[String], input: &Value, _ms: u64) -> Answer {
        assert_eq!(program, "ont", "ap wave must only invoke ont");
        let mut cmd = Vec::new();
        let mut store = None;
        let mut it = raw_args.iter();
        while let Some(a) = it.next() {
            if a == "--store" {
                store = it.next().cloned();
            } else {
                cmd.push(a.clone());
            }
        }
        self.calls.push((cmd.clone(), input.clone()));
        self.stores.push(store);

        if let Some((target, body)) = &self.refuse
            && (cmd.first().map(String::as_str) == Some(target.as_str())
                || cmd.get(1).map(String::as_str) == Some(target.as_str()))
        {
            let mut resp = body.clone();
            resp["status"] = json!("refused");
            return refused_reply(resp);
        }

        match cmd.as_slice() {
            [c, name] if c == "fn" => {
                if let Some((raw_name, raw_val)) = &self.raw_fn
                    && raw_name == name
                {
                    return ok_reply(raw_val.clone());
                }
                let answer = self.fns.get(name).cloned().unwrap_or_else(|| json!([]));
                ok_reply(json!({
                    "function": name,
                    "domain": "work",
                    "answer": answer,
                    "elapsed_ms": 1
                }))
            }
            [c] if c == "search" => {
                let kind = input["object_type"].as_str().unwrap_or("");
                let qualified = self.unqualified.as_deref() != Some(kind);
                let objects = self.objects.get(kind).cloned().unwrap_or_default();
                ok_reply(json!({
                    "status": "ok",
                    "now": 1_797_300_000u64,
                    "schema": {"work": {"version": 42}},
                    "result": {
                        "objects": objects,
                        "basis": {"qualified": qualified},
                        "continuation": null
                    }
                }))
            }
            other => Err(Failure {
                code: "unexpected_command",
                field: "ont".into(),
                detail: json!(other),
            }),
        }
    }

    fn store_url_env(&self) -> Option<OsString> {
        self.store_url_env.clone()
    }
}

struct ScratchBin {
    dir: PathBuf,
}

impl Drop for ScratchBin {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl ScratchBin {
    fn new(name: &str, script: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ap-wave-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        let ont = dir.join("bin/ont");
        fs::write(&ont, script).unwrap();
        let mut p = fs::metadata(&ont).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut p, 0o755);
        fs::set_permissions(&ont, p).unwrap();
        Self { dir }
    }

    fn run_ap(&self, cli_args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(cli_args)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.dir.join("bin").display()),
            )
            .env("HOME", &self.dir)
            .env("AP_POLICY_FILE", self.dir.join("no-policy.json"))
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

// spec: specs/ap/wave.md#R1
// spec: specs/ap/wave.md#R2
#[test]
fn r1_r2_argument_parsing_accepts_valid_forms_and_refuses_invalid_usage() {
    assert_eq!(
        parse(&args(&["brief", "oec-wave-3a"])).unwrap(),
        Args {
            store: None,
            text: false,
            call: Call::Brief("oec-wave-3a".into()),
        }
    );
    assert_eq!(
        parse(&args(&[
            "brief",
            "--text",
            "--store",
            "/srv/store",
            "oec-wave-3a"
        ]))
        .unwrap(),
        Args {
            store: Some("/srv/store".into()),
            text: true,
            call: Call::Brief("oec-wave-3a".into()),
        }
    );
    assert_eq!(
        parse(&args(&[
            "result",
            "oec-wave-3a",
            "--store",
            "/srv/store",
            "--text"
        ]))
        .unwrap(),
        Args {
            store: Some("/srv/store".into()),
            text: true,
            call: Call::Result("oec-wave-3a".into()),
        }
    );

    for bad in [
        vec![],
        vec!["brief"],
        vec!["result"],
        vec!["plan", "oec-wave-3a"],
        vec!["open", "oec-wave-3a"],
        vec!["take", "oec-wave-3a"],
        vec!["block", "oec-wave-3a"],
        vec!["close", "oec-wave-3a"],
        vec!["brief", "w1", "w2"],
        vec!["brief", ""],
        vec!["brief", "-w1"],
        vec!["brief", "w1\nw2"],
        vec!["brief", "w1", "--unknown"],
        vec!["brief", "w1", "--text", "--text"],
        vec!["brief", "w1", "--store"],
        vec!["brief", "w1", "--store", "relative/path"],
        vec!["brief", "w1", "--store", "/a\nb"],
        vec!["brief", "w1", "--store", "/a", "--store", "/b"],
        vec!["result", "w1", "--requests"],
    ] {
        let err = parse(&args(&bad)).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str()),
            ("usage", "args"),
            "bad={bad:?}"
        );
    }

    // Binary CLI refuses invalid args before calling ont with exit 2 and JSON on stderr.
    let bin = ScratchBin::new(
        "usage",
        "#!/bin/sh\necho SHOULD_NOT_RUN >> \"$HOME/called\"\nexit 99\n",
    );
    for bad in [
        &["wave"][..],
        &["wave", "plan", "oec-wave-3a"][..],
        &["wave", "brief"][..],
        &["wave", "result", "oec-wave-3a", "--bad"][..],
    ] {
        let out = bin.run_ap(bad);
        assert_eq!(out.status.code(), Some(2), "{bad:?}");
        assert!(out.stdout.is_empty(), "{bad:?}");
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err["error"]["code"], "usage");
        assert_eq!(err["error"]["field"], "args");
        assert!(!bin.dir.join("called").exists(), "ont called on {bad:?}");
    }
}

// spec: specs/ap/wave.md#R3
// spec: specs/ap/wave.md#R5
// spec: specs/ap/wave.md#R6
// spec: specs/ap/wave.md#R7
#[test]
fn r3_r5_r6_r7_brief_reads_store_without_writes_and_orders_units_and_requests() {
    let mut f = FakeStore::with_sample_wave();
    let v = execute(
        &mut f,
        Some("/srv/store"),
        &Call::Brief("oec-wave-3a".into()),
    )
    .unwrap();

    // R3: strictly 4 read-only ont calls, zero actions, zero finding scans.
    assert_eq!(f.calls.len(), 4);
    assert_eq!(f.calls[0].0, vec!["fn", "sql_wave_brief"]);
    assert_eq!(f.calls[0].1, json!({"parameters": {"wave": "oec-wave-3a"}}));
    assert_eq!(f.calls[1].0, vec!["fn", "sql_open_questions"]);
    assert_eq!(f.calls[1].1, json!({"parameters": {"wave": "oec-wave-3a"}}));
    assert_eq!(f.calls[2].0, vec!["search"]);
    assert_eq!(f.calls[2].1["object_type"], "unit");
    assert_eq!(f.calls[3].0, vec!["search"]);
    assert_eq!(f.calls[3].1["object_type"], "request");
    assert_eq!(
        f.stores,
        vec![
            Some("/srv/store".into()),
            Some("/srv/store".into()),
            Some("/srv/store".into()),
            Some("/srv/store".into()),
        ]
    );
    assert!(
        f.calls
            .iter()
            .all(|(cmd, body)| cmd[0] != "action" && body["object_type"] != "finding")
    );

    // R5: JSON top-level fields and nested design object.
    assert_eq!(v["status"], "ok");
    assert_eq!(v["wave"], "oec-wave-3a");
    assert_eq!(v["intent"], "ontology-engineering-capability");
    assert_eq!(v["number"], 3);
    assert_eq!(v["priority"], 1);
    assert_eq!(v["state"], "running");
    assert_eq!(
        v["design"],
        json!({
            "path": "docs/designs/lifecycle-ontology-wave-2.md",
            "heading": "14.4 Wave 3a",
            "digest": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        })
    );
    assert_eq!(
        v["plan_digest"],
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    );
    assert_eq!(v["limits"], "6 units, 12 hours");
    assert_eq!(v["limits_extra"], "Stop on 2 consecutive check failures");
    assert_eq!(v["lead_session"], "lead-sess-1");
    assert_eq!(v["lead_lease_until"], "2026-12-16T06:00:00Z");
    assert_eq!(v["open_questions"].as_array().unwrap().len(), 2);
    assert_eq!(v["open_questions"][0]["question"], "q-due-first");

    // R6: units selected by wave_ref or (wave_ref absent && wave==number && intent==intent),
    // ordered topologically with ascending key tie-break: u-b-ref, u-z-root, then u-a-child.
    assert_eq!(
        v["units"],
        json!([
            {
                "unit": "u-b-ref",
                "state": "ready",
                "class": "effect",
                "kind": null,
                "pull_request": null,
                "merged_commit": null,
                "stop_cause": null
            },
            {
                "unit": "u-z-root",
                "state": "merged",
                "class": "plain",
                "kind": "schema",
                "pull_request": 701,
                "merged_commit": "1111111111111111111111111111111111111111",
                "stop_cause": null
            },
            {
                "unit": "u-a-child",
                "state": "stopped",
                "class": "contract",
                "kind": "rust",
                "pull_request": 705,
                "merged_commit": null,
                "stop_cause": "check_failed"
            }
        ])
    );

    // R7: current requests routed to intent (legacy or subject) or directly to wave,
    // ordered by (said_at, request) ascending.
    assert_eq!(
        v["requests"],
        json!([
            {
                "request": "rq-1",
                "kind": "order",
                "said_at": "2026-12-14T08:00:00Z",
                "words_verified": false
            },
            {
                "request": "rq-2",
                "kind": "decision",
                "said_at": "2026-12-15T09:00:00Z",
                "words_verified": true
            },
            {
                "request": "rq-3-wave",
                "kind": "answer",
                "said_at": "2026-12-15T09:00:00Z",
                "words_verified": true
            }
        ])
    );
}

// spec: specs/ap/wave.md#R5
// spec: specs/ap/wave.md#R6
// spec: specs/ap/wave.md#R8
#[test]
fn r5_r6_r8_brief_normalizes_empty_optionals_handles_cycles_and_renders_text() {
    let mut f = FakeStore::with_sample_wave();
    // Clear optional wave fields to empty SQL strings and introduce a unit cycle.
    f.fns.insert(
        "sql_wave_brief".into(),
        json!([{
            "wave": "oec-wave-3a",
            "intent_key": "ontology-engineering-capability",
            "number": 3,
            "priority": 2,
            "state": "planned",
            "design_path": "docs/designs/x.md",
            "design_heading": "14.4\tWave 3a",
            "design_digest": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "plan_digest": "",
            "lead_session": "",
            "lead_lease_until": "",
            "limits": "4 units",
            "limits_extra": "",
            "opened_at": "2026-12-15T10:00:00Z",
            "ended_at": "",
            "end_reason": "",
            "units": 2,
            "units_open": 2,
            "units_merged": 0,
            "open_questions": 2,
            "open_user_questions": 1,
            "decisions": 0,
            "active_holds": 0
        }]),
    );
    f.objects.insert(
        "unit".into(),
        vec![
            search_object(
                "unit",
                "u-cyc-b",
                json!({
                    "intent": {"object_type": "intent", "native_key": "ontology-engineering-capability"},
                    "wave": 3,
                    "state": "draft",
                    "class": "plain",
                    "depends_on": [{"object_type": "unit", "native_key": "u-cyc-a"}]
                }),
            ),
            search_object(
                "unit",
                "u-cyc-a",
                json!({
                    "intent": {"object_type": "intent", "native_key": "ontology-engineering-capability"},
                    "wave": 3,
                    "state": "draft",
                    "class": "plain",
                    "depends_on": [{"object_type": "unit", "native_key": "u-cyc-b"}]
                }),
            ),
        ],
    );

    let v = execute(&mut f, None, &Call::Brief("oec-wave-3a".into())).unwrap();
    assert_eq!(v["plan_digest"], Value::Null);
    assert_eq!(v["limits_extra"], Value::Null);
    assert_eq!(v["lead_session"], Value::Null);
    assert_eq!(v["lead_lease_until"], Value::Null);
    let keys: Vec<&str> = v["units"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["unit"].as_str().unwrap())
        .collect();
    assert_eq!(keys, vec!["u-cyc-a", "u-cyc-b"]);

    let text = text_of(&Call::Brief("oec-wave-3a".into()), &v);
    assert!(
        text.contains("wave oec-wave-3a [planned] intent=ontology-engineering-capability number=3 priority=2\n"),
        "{text}"
    );
    assert!(
        text.contains("design docs/designs/x.md :: 14.4 Wave 3a (aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)\n"),
        "{text}"
    );
    assert!(text.contains("plan_digest none\n"), "{text}");
    assert!(text.contains("limits 4 units\n"), "{text}");
    assert!(!text.contains("limits_extra"), "{text}");
    assert!(text.contains("lease none\n"), "{text}");
    assert!(text.contains("units (2):\n"), "{text}");
    assert!(
        text.contains("  u-cyc-a [draft] plain/- pr=- commit=-\n"),
        "{text}"
    );
    assert!(
        text.contains("  q-design [design_lead/clarification] due=-: Keep text table compact?\n"),
        "{text}"
    );

    // Also verify text rendering when optional fields and stop_cause are present.
    let mut f2 = FakeStore::with_sample_wave();
    let v2 = execute(&mut f2, None, &Call::Brief("oec-wave-3a".into())).unwrap();
    let text2 = text_of(&Call::Brief("oec-wave-3a".into()), &v2);
    assert!(
        text2.contains("limits_extra Stop on 2 consecutive check failures\n"),
        "{text2}"
    );
    assert!(
        text2.contains("lease session=lead-sess-1 until=2026-12-16T06:00:00Z\n"),
        "{text2}"
    );
    assert!(
        text2.contains("  u-a-child [stopped] contract/rust pr=705 commit=- stop=check_failed\n"),
        "{text2}"
    );
    assert!(
        text2.contains("  2026-12-14T08:00:00Z order rq-1 verified=false\n"),
        "{text2}"
    );
}

// spec: specs/ap/wave.md#R3
// spec: specs/ap/wave.md#R9
#[test]
fn r3_r9_result_returns_summary_and_rows_in_json_and_text() {
    let mut f = FakeStore::with_sample_wave();
    let v = execute(
        &mut f,
        Some("/srv/store"),
        &Call::Result("oec-wave-3a".into()),
    )
    .unwrap();

    // R3: strictly 2 read-only SQL function calls.
    assert_eq!(f.calls.len(), 2);
    assert_eq!(f.calls[0].0, vec!["fn", "sql_wave_brief"]);
    assert_eq!(f.calls[0].1, json!({"parameters": {"wave": "oec-wave-3a"}}));
    assert_eq!(f.calls[1].0, vec!["fn", "sql_wave_result"]);
    assert_eq!(f.calls[1].1, json!({"parameters": {"wave": "oec-wave-3a"}}));

    // R9: running wave normalizes empty ended_at / end_reason to null.
    assert_eq!(v["status"], "ok");
    assert_eq!(v["wave"], "oec-wave-3a");
    assert_eq!(v["intent"], "ontology-engineering-capability");
    assert_eq!(v["state"], "running");
    assert_eq!(v["opened_at"], "2026-12-15T10:00:00Z");
    assert_eq!(v["ended_at"], Value::Null);
    assert_eq!(v["end_reason"], Value::Null);
    assert_eq!(
        v["summary"],
        json!({
            "units": 3,
            "units_merged": 1,
            "units_open": 2,
            "decisions": 1,
            "open_questions": 2
        })
    );
    assert_eq!(v["rows"].as_array().unwrap().len(), 4);
    assert_eq!(v["rows"][0]["kind"], "decision");
    assert_eq!(v["rows"][3]["kind"], "wave");

    // Closed wave preserves ended_at / end_reason and renders table with scrubbed control chars.
    let mut closed = FakeStore::with_sample_wave();
    closed.fns.insert(
        "sql_wave_brief".into(),
        json!([{
            "wave": "oec-wave-3a",
            "intent_key": "ontology-engineering-capability",
            "number": 3,
            "priority": 1,
            "state": "done",
            "design_path": "docs/designs/lifecycle-ontology-wave-2.md",
            "design_heading": "14.4 Wave 3a",
            "design_digest": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "plan_digest": "",
            "lead_session": "lead-sess-1",
            "lead_lease_until": "2026-12-15T18:00:00Z",
            "limits": "6 units",
            "limits_extra": "",
            "opened_at": "2026-12-15T10:00:00Z",
            "ended_at": "2026-12-15T18:00:00Z",
            "end_reason": "All units merged\nsuccessfully.",
            "units": 3,
            "units_open": 0,
            "units_merged": 3,
            "open_questions": 0,
            "open_user_questions": 0,
            "decisions": 1,
            "active_holds": 0
        }]),
    );
    let vc = execute(&mut closed, None, &Call::Result("oec-wave-3a".into())).unwrap();
    assert_eq!(vc["ended_at"], "2026-12-15T18:00:00Z");
    assert_eq!(vc["end_reason"], "All units merged\nsuccessfully.");

    let text = text_of(&Call::Result("oec-wave-3a".into()), &vc);
    assert!(
        text.contains("wave oec-wave-3a [done] intent=ontology-engineering-capability opened=2026-12-15T10:00:00Z ended=2026-12-15T18:00:00Z\n"),
        "{text}"
    );
    assert!(
        text.contains("end_reason All units merged successfully.\n"),
        "{text}"
    );
    assert!(
        text.contains("summary units=3 merged=3 open=0 decisions=1 open_questions=0\n"),
        "{text}"
    );
    assert!(
        text.contains("kind | key | state | at | detail\n"),
        "{text}"
    );
    assert!(
        text.contains("unit | u-a | merged | 2026-12-15T12:00:00Z | 1111111111111111111111111111111111111111\n"),
        "{text}"
    );
    assert!(
        text.contains("wave | oec-wave-3a | running | 2026-12-15T10:00:00Z | -\n"),
        "{text}"
    );
}

// spec: specs/ap/wave.md#R4
#[test]
fn r4_unknown_wave_is_refused_without_further_store_calls() {
    for call in [
        Call::Brief("no-such-wave".into()),
        Call::Result("no-such-wave".into()),
    ] {
        let mut f = FakeStore::empty();
        f.fns.insert("sql_wave_brief".into(), json!([]));
        let err = execute(&mut f, None, &call).unwrap_err();
        assert_eq!((err.code, err.field.as_str()), ("unknown_wave", "wave"));
        assert_eq!(f.calls.len(), 1, "must stop after empty sql_wave_brief");
        assert_eq!(f.calls[0].0, vec!["fn", "sql_wave_brief"]);
    }

    // Binary CLI returns exit 2 and JSON error on stderr for unknown wave.
    let script = r#"#!/bin/sh
echo '{"function":"sql_wave_brief","domain":"work","answer":[],"elapsed_ms":1}'
"#;
    let bin = ScratchBin::new("unknown", script);
    for sub in ["brief", "result"] {
        let out = bin.run_ap(&["wave", sub, "absent-wave"]);
        assert_eq!(out.status.code(), Some(2), "{sub}");
        assert!(out.stdout.is_empty(), "{sub}");
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err["error"]["code"], "unknown_wave");
        assert_eq!(err["error"]["field"], "wave");
    }
}

// spec: specs/ap/wave.md#R10
#[test]
fn r10_store_refusals_malformed_answers_remote_url_and_cli_roundtrip() {
    // Store refusal propagates unwrapped code.
    let mut f = FakeStore::empty();
    f.refuse = Some(("fn".into(), json!({"code": "not_granted"})));
    let err = execute(&mut f, None, &Call::Brief("oec-wave-3a".into())).unwrap_err();
    assert_eq!(ap::store::code(&err), "not_granted");

    // Non-array sql_wave_brief answer is store_answer_unreadable.
    let mut f = FakeStore::empty();
    f.fns.insert("sql_wave_brief".into(), json!({"bad": true}));
    let err = execute(&mut f, None, &Call::Brief("oec-wave-3a".into())).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("store_answer_unreadable", "sql_wave_brief")
    );

    // Non-array sql_open_questions answer is store_answer_unreadable.
    let mut f = FakeStore::with_sample_wave();
    f.fns.insert("sql_open_questions".into(), json!("bad"));
    let err = execute(&mut f, None, &Call::Brief("oec-wave-3a".into())).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("store_answer_unreadable", "sql_open_questions")
    );

    // Non-array sql_wave_result answer is store_answer_unreadable.
    let mut f = FakeStore::with_sample_wave();
    f.fns.insert("sql_wave_result".into(), json!(42));
    let err = execute(&mut f, None, &Call::Result("oec-wave-3a".into())).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("store_answer_unreadable", "sql_wave_result")
    );

    // Unqualified search page is store_answer_unqualified.
    let mut f = FakeStore::with_sample_wave();
    f.unqualified = Some("unit".into());
    let err = execute(&mut f, None, &Call::Brief("oec-wave-3a".into())).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("store_answer_unqualified", "units")
    );

    // Invalid AP_STORE_URL fails store_url_invalid unless --store bypasses it.
    let mut f = FakeStore::with_sample_wave();
    f.store_url_env = Some(OsString::from("https://example.com"));
    let err = execute(&mut f, None, &Call::Result("oec-wave-3a".into())).unwrap_err();
    assert_eq!(err.code, "store_url_invalid");
    let ok = execute(
        &mut f,
        Some("/srv/local"),
        &Call::Result("oec-wave-3a".into()),
    )
    .unwrap();
    assert_eq!(ok["status"], "ok");

    // End-to-end CLI binary test for both JSON and --text with --store forwarding.
    let script = r#"#!/bin/sh
body=$(cat)
case "$*" in
  *"fn sql_wave_brief"*)
    echo '{"function":"sql_wave_brief","domain":"work","answer":[{"wave":"w-cli","intent_key":"i-cli","number":3,"priority":1,"state":"running","design_path":"docs/d.md","design_heading":"14.4","design_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","plan_digest":"","lead_session":"","lead_lease_until":"","limits":"4 units","limits_extra":"","opened_at":"2026-12-15T10:00:00Z","ended_at":"","end_reason":"","units":1,"units_open":1,"units_merged":0,"open_questions":0,"open_user_questions":0,"decisions":0,"active_holds":0}],"elapsed_ms":1}' ;;
  *"fn sql_open_questions"*)
    echo '{"function":"sql_open_questions","domain":"work","answer":[],"elapsed_ms":1}' ;;
  *"fn sql_wave_result"*)
    echo '{"function":"sql_wave_result","domain":"work","answer":[{"kind":"wave","key":"w-cli","state":"running","detail":"","at":"2026-12-15T10:00:00Z"}],"elapsed_ms":1}' ;;
  *"search"*)
    echo '{"status":"ok","now":1797300000,"schema":{"work":{"version":42}},"result":{"objects":[],"basis":{"qualified":true},"continuation":null}}' ;;
  *)
    exit 99 ;;
esac
"#;
    let bin = ScratchBin::new("cli", script);
    let out = bin.run_ap(&["wave", "brief", "w-cli", "--store", "/srv/s"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["status"], "ok");
    assert_eq!(parsed["wave"], "w-cli");

    let out_text = bin.run_ap(&["wave", "result", "w-cli", "--text", "--store", "/srv/s"]);
    assert_eq!(out_text.status.code(), Some(0));
    let txt = String::from_utf8(out_text.stdout).unwrap();
    assert!(txt.contains("wave w-cli [running] intent=i-cli"), "{txt}");
    assert!(
        txt.contains("wave | w-cli | running | 2026-12-15T10:00:00Z | -"),
        "{txt}"
    );

    // Failed stdout write exits 4 when /dev/full exists.
    if let Ok(full) = fs::OpenOptions::new().write(true).open("/dev/full") {
        let out_full = Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(["wave", "result", "w-cli", "--store", "/srv/s"])
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", bin.dir.join("bin").display()),
            )
            .env("HOME", &bin.dir)
            .env("AP_POLICY_FILE", bin.dir.join("no-policy.json"))
            .stdin(Stdio::null())
            .stdout(full)
            .output()
            .unwrap();
        assert_eq!(out_full.status.code(), Some(4));
    }
}
