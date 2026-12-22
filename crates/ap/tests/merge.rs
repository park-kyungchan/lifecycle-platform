//! Tests for `ap merge` (`specs/ap/merge.md` R1 to R14) and `accept::merge_tree_kept`
//! (`specs/ap/deliver.md` R75), using real bare Git repositories (with pre-receive hooks),
//! a fake `gh` / `systemctl`, and an in-memory `work@34` store enforcing schema criteria.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::accept::{self, MergeTree, Tree};
use ap::host::{Answer, Failure, Host, Reply, System};
use ap::merge::{self, CandidateBuild, CandidateSpec};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    fs::{self, OpenOptions},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

static SEQ: AtomicU64 = AtomicU64::new(0);

const REPO: &str = "o/r";
const TRUNK_KEY: &str = "o/r:main";

fn os_args(words: &[&str]) -> Vec<OsString> {
    words.iter().map(OsString::from).collect()
}

fn format_utc(secs: u64) -> String {
    // Civil date from Unix days (Howard Hinnant algorithm).
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let h = rem / 3_600;
    let m = (rem % 3_600) / 60;
    let s = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = y + i64::from(mo <= 2);
    format!("{yr:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

struct BareRepo {
    root: PathBuf,
    bare: PathBuf,
    work: PathBuf,
    lock: PathBuf,
    requests_log: PathBuf,
    policy: PathBuf,
}

impl BareRepo {
    fn new(tag: &str) -> Self {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("ap-merge-test-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bare = root.join("origin.git");
        let work = root.join("seed");
        let lock = root.join("merge.lock");
        let requests_log = root.join("merge-requests.jsonl");
        let policy = root.join("policy.json");
        fs::create_dir_all(&bare).unwrap();
        fs::create_dir_all(&work).unwrap();
        Self::git(&bare, &["init", "--quiet", "--bare", "-b", "main"]);
        Self::git(&work, &["init", "--quiet", "-b", "main"]);
        Self::git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        fs::write(work.join("a.txt"), "base a\n").unwrap();
        fs::write(work.join("b.txt"), "base b\n").unwrap();
        fs::write(work.join("guarded.txt"), "base g\n").unwrap();
        Self::git(&work, &["add", "."]);
        Self::git(&work, &["commit", "--quiet", "-m", "initial"]);
        Self::git(&work, &["push", "--quiet", "origin", "main"]);
        Self {
            root,
            bare,
            work,
            lock,
            requests_log,
            policy,
        }
    }

    fn git(dir: &Path, argv: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(argv)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .env("GIT_AUTHOR_DATE", "1733788800 +0000")
            .env("GIT_COMMITTER_DATE", "1733788800 +0000")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {argv:?} in {dir:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
    }

    fn commit_on(&self, branch: &str, file: &str, content: &str, msg: &str) -> String {
        self.commit_from("main", branch, file, content, msg)
    }

    fn commit_from(
        &self,
        from_branch: &str,
        branch: &str,
        file: &str,
        content: &str,
        msg: &str,
    ) -> String {
        Self::git(&self.work, &["fetch", "--quiet", "origin", from_branch]);
        let exists = Command::new("git")
            .arg("-C")
            .arg(&self.work)
            .args(["rev-parse", "--verify", "--quiet", branch])
            .output()
            .unwrap()
            .status
            .success();
        if exists {
            Self::git(&self.work, &["checkout", "--quiet", branch]);
            if branch == from_branch {
                Self::git(
                    &self.work,
                    &[
                        "reset",
                        "--hard",
                        "--quiet",
                        &format!("origin/{from_branch}"),
                    ],
                );
            }
        } else {
            Self::git(&self.work, &["checkout", "--quiet", from_branch]);
            Self::git(
                &self.work,
                &[
                    "reset",
                    "--hard",
                    "--quiet",
                    &format!("origin/{from_branch}"),
                ],
            );
            Self::git(&self.work, &["checkout", "--quiet", "-b", branch]);
        }
        if let Some(parent) = self.work.join(file).parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(self.work.join(file), content).unwrap();
        Self::git(&self.work, &["add", file]);
        Self::git(&self.work, &["commit", "--quiet", "-m", msg]);
        Self::git(&self.work, &["push", "--quiet", "origin", branch]);
        Self::git(&self.work, &["rev-parse", "HEAD"])
    }

    fn merge_branch_into(&self, target: &str, other: &str, msg: &str) -> String {
        Self::git(&self.work, &["checkout", "--quiet", target]);
        Self::git(
            &self.work,
            &["merge", "--quiet", "--no-ff", "-m", msg, other],
        );
        Self::git(&self.work, &["push", "--quiet", "origin", target]);
        Self::git(&self.work, &["rev-parse", "HEAD"])
    }

    fn tip(&self, branch: &str) -> String {
        Self::git(&self.bare, &["rev-parse", &format!("refs/heads/{branch}")])
    }

    fn has_branch(&self, branch: &str) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(&self.bare)
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ])
            .output()
            .unwrap()
            .status
            .success()
    }

    fn install_pre_receive(&self, script: &str) {
        let hook = self.bare.join("hooks/pre-receive");
        fs::write(&hook, script).unwrap();
        let mut perms = fs::metadata(&hook).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&hook, perms).unwrap();
    }
}

impl Drop for BareRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Clone)]
struct FakePr {
    state: String,
    base_ref: String,
    head_ref: String,
    head_oid: String,
    is_cross_repository: bool,
    /// Sequence of `.base.sha` values returned by GET `repos/<r>/pulls/<n>`.
    base_shas: VecDeque<String>,
    /// Value written into `base_shas` on PATCH (None = keep current/stale).
    patch_syncs_to: Option<String>,
    /// Optional sequence of `(mergeable, mergeable_state)` returned by GET `repos/<r>/pulls/<n>`.
    mergeable_states: VecDeque<(Option<bool>, Option<String>)>,
    /// Optional `head.sha` returned by GET `repos/<r>/pulls/<n>` (defaults to `head_oid` when None).
    rest_head_sha: Option<String>,
    /// Optional `base.ref` returned by GET `repos/<r>/pulls/<n>` (defaults to `base_ref` when None).
    rest_base_ref: Option<String>,
    /// When true, GET `repos/<r>/pulls/<n>` omits `.base.ref`.
    omit_rest_base_ref: bool,
    /// When Some, GET `repos/<r>/pulls/<n>` fails with this message.
    rest_get_error: Option<String>,
    /// When Some, PATCH `repos/<r>/pulls/<n>` fails with this message.
    rest_patch_error: Option<String>,
    /// Optional `merge_commit_sha` returned by GET `repos/<r>/pulls/<n>`.
    merge_commit_sha: Option<String>,
    /// GraphQL required checks for `up_to_date` mode.
    pr_checks: VecDeque<Value>,
    /// When the base branch of the pull request last changed, if ever.
    base_changed: Option<&'static str>,
    /// `isResolved` of each review thread of the pull request (default: no threads).
    review_threads: Vec<bool>,
    /// The review-threads read fails.
    review_threads_fail: bool,
    /// Threads past the first page of 100 (counted in `totalCount`, not in `nodes`).
    review_threads_unread: usize,
}

struct FakeStore {
    trunks: BTreeMap<String, Value>,
    merges: BTreeMap<String, Value>,
    reviews: BTreeMap<String, Value>,
    units: BTreeMap<String, Value>,
    intents: BTreeMap<String, Value>,
    holds: BTreeMap<String, Value>,
    findings: BTreeMap<String, Value>,
    waves: BTreeMap<String, Value>,
    owner_words: BTreeMap<String, Value>,
    requests: BTreeMap<String, Value>,
    next_seq: u64,
    store_busy_remaining: usize,
    force_start_refusal: VecDeque<String>,
    force_merge_unit_refusal: Option<String>,
    applied_actions: Vec<(String, String, Value)>,
}

impl FakeStore {
    fn new() -> Self {
        Self {
            trunks: BTreeMap::new(),
            merges: BTreeMap::new(),
            reviews: BTreeMap::new(),
            units: BTreeMap::new(),
            intents: BTreeMap::new(),
            holds: BTreeMap::new(),
            findings: BTreeMap::new(),
            waves: BTreeMap::new(),
            owner_words: BTreeMap::new(),
            requests: BTreeMap::new(),
            next_seq: 1,
            store_busy_remaining: 0,
            force_start_refusal: VecDeque::new(),
            force_merge_unit_refusal: None,
            applied_actions: vec![],
        }
    }

    fn obj_id(kind: &str, key: &str) -> Value {
        json!({
            "object_type": kind,
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "native_key": key,
        })
    }

    fn wrap_fields(fields: &Value) -> Value {
        let map: Map<String, Value> = fields
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
            .collect();
        Value::Object(map)
    }

    fn table(&self, kind: &str) -> &BTreeMap<String, Value> {
        match kind {
            "trunk" => &self.trunks,
            "merge" => &self.merges,
            "review" => &self.reviews,
            "unit" => &self.units,
            "intent" => &self.intents,
            "hold" => &self.holds,
            "finding" => &self.findings,
            "wave" => &self.waves,
            "owner_word" => &self.owner_words,
            "request" => &self.requests,
            other => panic!("unexpected object_type: {other}"),
        }
    }

    fn has_active_hold(&self, kind: &str, key: &str) -> bool {
        self.holds.values().any(|h| {
            h["status"] == "active"
                && h["subject"]["object_type"] == kind
                && h["subject"]["native_key"] == key
        })
    }

    fn matches_filter(fields: &Value, clause: &Value) -> bool {
        if let Some(pair) = clause.get("eq").and_then(Value::as_array) {
            let k = pair[0].as_str().unwrap();
            return fields.get(k).unwrap_or(&Value::Null) == &pair[1];
        }
        if let Some(pair) = clause.get("in").and_then(Value::as_array) {
            let k = pair[0].as_str().unwrap();
            let v = fields.get(k).unwrap_or(&Value::Null);
            return pair[1]
                .as_array()
                .is_some_and(|list| list.iter().any(|item| item == v));
        }
        true
    }

    fn refuse(code: &str) -> Value {
        json!({
            "status": "refused",
            "code": "submission_criteria",
            "failed": [code],
        })
    }

    fn handle(&mut self, argv: &[String], input: &Value, now_secs: u64) -> Value {
        if self.store_busy_remaining > 0 {
            self.store_busy_remaining -= 1;
            return json!({"status": "refused", "code": "store_busy"});
        }
        let now_str = format_utc(now_secs);
        match argv.first().map(String::as_str) {
            Some("get") => {
                let kind = input["id"]["object_type"].as_str().unwrap();
                let key = input["id"]["native_key"].as_str().unwrap();
                let Some(fields) = self.table(kind).get(key) else {
                    return json!({"status": "refused", "code": "unavailable"});
                };
                json!({
                    "status": "ok",
                    "now": now_secs,
                    "schema": {"work": {"version": 34}},
                    "result": {
                        "objects": [{
                            "id": Self::obj_id(kind, key),
                            "head": "r1",
                            "observations": [{
                                "revision": "r1",
                                "change": "update",
                                "fields": Self::wrap_fields(fields),
                            }],
                        }]
                    }
                })
            }
            Some("search") => {
                let kind = input["object_type"].as_str().unwrap();
                let clauses = input["where"]["all"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let objs: Vec<Value> = self
                    .table(kind)
                    .iter()
                    .filter(|(_, f)| clauses.iter().all(|c| Self::matches_filter(f, c)))
                    .map(|(k, f)| {
                        json!({
                            "id": Self::obj_id(kind, k),
                            "head": {"fields": Self::wrap_fields(f)},
                        })
                    })
                    .collect();
                json!({
                    "status": "ok",
                    "now": now_secs,
                    "schema": {"work": {"version": 34}},
                    "result": {
                        "basis": {"qualified": true},
                        "objects": objs,
                        "continuation": null,
                    }
                })
            }
            Some("action") if argv.get(1).map(String::as_str) == Some("validate") => {
                let action = input["action_type"].as_str().unwrap();
                let params = &input["parameters"];
                if action == "merge_unit" {
                    if let Some(refusal) = &self.force_merge_unit_refusal {
                        return json!({
                            "status": "ok",
                            "result": {
                                "valid": false,
                                "criteria": [{"code": refusal, "passed": false}],
                            }
                        });
                    }
                    let ukey = params["unit"]["native_key"].as_str().unwrap();
                    let head = params["head"].as_str().unwrap();
                    let mut failed = vec![];
                    match self.units.get(ukey) {
                        None => failed.push("unit_not_accepted"),
                        Some(u) => {
                            if u["state"] != "accepted" || u["head"].as_str() != Some(head) {
                                failed.push("unit_not_accepted");
                            }
                            if self.has_active_hold("unit", ukey) {
                                failed.push("held");
                            }
                            if let Some(ik) = params["intent"]["native_key"].as_str()
                                && self.has_active_hold("intent", ik)
                            {
                                failed.push("held");
                            }
                        }
                    }
                    let criteria: Vec<Value> = failed
                        .iter()
                        .map(|c| json!({"code": c, "passed": false}))
                        .collect();
                    return json!({
                        "status": "ok",
                        "result": {"valid": failed.is_empty(), "criteria": criteria},
                    });
                }
                json!({"status": "ok", "result": {"valid": true, "criteria": []}})
            }
            Some("action") if argv.get(1).map(String::as_str) == Some("apply") => {
                let action = input["action_type"].as_str().unwrap();
                let role = input["role"].as_str().unwrap_or("");
                let params = &input["parameters"];
                self.applied_actions
                    .push((action.to_owned(), role.to_owned(), params.clone()));
                self.apply_action(action, role, params, &now_str)
            }
            other => panic!("unexpected ont argv: {other:?} {argv:?}"),
        }
    }

    fn apply_action(&mut self, action: &str, role: &str, p: &Value, now: &str) -> Value {
        match action {
            "request_merge" => {
                if !matches!(role, "lead" | "dispatch") {
                    return json!({"status": "refused", "code": "not_granted"});
                }
                let tk = p["trunk"]["native_key"].as_str().unwrap();
                let repo = p["repository"].as_str().unwrap();
                let pr_num = p["pull_request"].as_i64().unwrap();
                let head = p["head"].as_str().unwrap();
                let rk = p["review"]["native_key"].as_str().unwrap();
                let Some(trunk) = self.trunks.get(tk) else {
                    return Self::refuse("unknown_trunk");
                };
                if trunk["repository"].as_str() != Some(repo) {
                    return Self::refuse("unknown_trunk");
                }
                let Some(rev) = self.reviews.get(rk) else {
                    return Self::refuse("review_not_accepting");
                };
                if rev["status"] != "closed"
                    || rev["verdict"] != "accept"
                    || rev["kind"] != "packet"
                    || rev["repository"].as_str() != Some(repo)
                    || rev["head"].as_str() != Some(head)
                    || rev["pull_request"].as_i64() != Some(pr_num)
                {
                    return Self::refuse("review_not_accepting");
                }
                let fam = rev["family"].as_str();
                let af = rev["author_family"].as_str();
                if fam.is_none() || af.is_none() || fam == af {
                    return Self::refuse("review_same_family");
                }
                if self.has_active_hold("trunk", tk) {
                    return Self::refuse("held");
                }
                if let Some(uk) = p["unit"]["native_key"].as_str()
                    && self.has_active_hold("unit", uk)
                {
                    return Self::refuse("unit_held");
                }
                if let Some(ik) = p["intent"]["native_key"].as_str()
                    && self.has_active_hold("intent", ik)
                {
                    return Self::refuse("unit_held");
                }
                if (p.get("approved_by").is_some() || p.get("approval_reason").is_some())
                    && (role != "lead"
                        || p.get("approved_by").is_none()
                        || p.get("approval_reason").is_none())
                {
                    return Self::refuse("approval_not_the_leads");
                }
                let already_landed = self.merges.values().any(|m| {
                    m["trunk"]["native_key"].as_str() == Some(tk)
                        && m["pull_request"].as_i64() == Some(pr_num)
                        && m["head"].as_str() == Some(head)
                        && m["outcome"] == "landed"
                });
                if already_landed {
                    return Self::refuse("already_landed");
                }
                let merge_open = self.merges.values().any(|m| {
                    m["trunk"]["native_key"].as_str() == Some(tk)
                        && m["pull_request"].as_i64() == Some(pr_num)
                        && matches!(m["status"].as_str(), Some("queued" | "started"))
                });
                if merge_open {
                    return Self::refuse("merge_open");
                }
                if let Some(uk) = p["unit"]["native_key"].as_str() {
                    let Some(u) = self.units.get(uk) else {
                        return Self::refuse("unit_not_accepted");
                    };
                    if u["state"] != "accepted" || u["head"].as_str() != Some(head) {
                        return Self::refuse("unit_not_accepted");
                    }
                    if matches!(u["class"].as_str(), Some("contract" | "effect"))
                        && u["approved_head"].as_str() != Some(head)
                    {
                        return Self::refuse("not_approved");
                    }
                }
                let key = format!("mrg-{:04}", self.next_seq);
                self.next_seq += 1;
                let mut obj = json!({
                    "trunk": Self::obj_id("trunk", tk),
                    "repository": repo,
                    "pull_request": pr_num,
                    "head": head,
                    "review": Self::obj_id("review", rk),
                    "head_branch": p["head_branch"],
                    "requested_by": p["requested_by"],
                    "status": "queued",
                    "outcome": "pending",
                    "queued_at": now,
                });
                for opt in ["unit", "intent", "approved_by", "approval_reason"] {
                    if let Some(v) = p.get(opt) {
                        obj[opt] = v.clone();
                    }
                }
                self.merges.insert(key.clone(), obj);
                json!({
                    "status": "ok",
                    "result": {
                        "outcome": "applied",
                        "edits": [{"change": "initial", "id": Self::obj_id("merge", &key)}],
                    }
                })
            }
            "sync_trunk" => {
                if role != "train" {
                    return Self::refuse("not_the_train");
                }
                let tk = p["trunk"]["native_key"].as_str().unwrap();
                let Some(t) = self.trunks.get_mut(tk) else {
                    return Self::refuse("unknown_trunk");
                };
                if !t["active_merge"].is_null() {
                    return Self::refuse("trunk_busy");
                }
                t["tip"] = p["tip"].clone();
                json!({"status": "ok", "result": {"outcome": "applied", "edits": []}})
            }
            "start_merge" => {
                if role != "train" {
                    return Self::refuse("not_the_train");
                }
                if let Some(forced) = self.force_start_refusal.pop_front() {
                    return Self::refuse(&forced);
                }
                let mk = p["merge"]["native_key"].as_str().unwrap();
                let tk = p["trunk"]["native_key"].as_str().unwrap();
                let rk = p["review"]["native_key"].as_str().unwrap();
                let Some(m) = self.merges.get(mk).cloned() else {
                    return Self::refuse("merge_not_queued");
                };
                if m["status"] != "queued" {
                    return Self::refuse("merge_not_queued");
                }
                if m["trunk"]["native_key"].as_str() != Some(tk) {
                    return Self::refuse("trunk_differs");
                }
                let Some(t) = self.trunks.get(tk).cloned() else {
                    return Self::refuse("trunk_differs");
                };
                if !t["active_merge"].is_null() {
                    return Self::refuse("trunk_busy");
                }
                if t["tip"].as_str() != p["base"].as_str() {
                    return Self::refuse("base_moved");
                }
                if self.has_active_hold("trunk", tk) {
                    return Self::refuse("held");
                }
                if let Some(uk) = p["unit"]["native_key"].as_str() {
                    if self.has_active_hold("unit", uk) {
                        return Self::refuse("unit_held");
                    }
                    let u = self.units.get(uk);
                    if u.is_none_or(|u| {
                        u["state"] != "accepted" || u["head"].as_str() != m["head"].as_str()
                    }) {
                        return Self::refuse("unit_not_accepted");
                    }
                }
                if let Some(ik) = p["intent"]["native_key"].as_str()
                    && self.has_active_hold("intent", ik)
                {
                    return Self::refuse("unit_held");
                }
                let rev_ok = self
                    .reviews
                    .get(rk)
                    .is_some_and(|r| r["status"] == "closed" && r["verdict"] == "accept");
                if !rev_ok {
                    return Self::refuse("review_not_accepting");
                }
                if p["overlap_guarded"] == true && m["approved_by"].is_null() {
                    return Self::refuse("overlap_needs_approval");
                }
                let m_mut = self.merges.get_mut(mk).unwrap();
                m_mut["status"] = json!("started");
                m_mut["mode"] = p["mode"].clone();
                m_mut["base"] = p["base"].clone();
                m_mut["candidate"] = p["candidate"].clone();
                m_mut["candidate_tree"] = p["candidate_tree"].clone();
                m_mut["overlap_files"] = p["overlap_files"].clone();
                m_mut["overlap_guarded"] = p["overlap_guarded"].clone();
                m_mut["relevels"] = p["relevels"].clone();
                m_mut["queued_seconds"] = p["queued_seconds"].clone();
                m_mut["started_at"] = json!(now);
                self.trunks.get_mut(tk).unwrap()["active_merge"] = Self::obj_id("merge", mk);
                json!({"status": "ok", "result": {"outcome": "applied", "edits": []}})
            }
            "permit_landing" => {
                if role != "train" {
                    return Self::refuse("not_the_train");
                }
                let mk = p["merge"]["native_key"].as_str().unwrap();
                let tk = p["trunk"]["native_key"].as_str().unwrap();
                let rk = p["review"]["native_key"].as_str().unwrap();
                let Some(m) = self.merges.get(mk).cloned() else {
                    return Self::refuse("merge_not_started");
                };
                if m["status"] != "started" {
                    return Self::refuse("merge_not_started");
                }
                if self.has_active_hold("trunk", tk) {
                    return Self::refuse("held");
                }
                if let Some(uk) = p["unit"]["native_key"].as_str() {
                    if self.has_active_hold("unit", uk) {
                        return Self::refuse("unit_held");
                    }
                    let u = self.units.get(uk);
                    if u.is_none_or(|u| {
                        u["state"] != "accepted" || u["head"].as_str() != m["head"].as_str()
                    }) {
                        return Self::refuse("unit_not_accepted");
                    }
                }
                if let Some(ik) = p["intent"]["native_key"].as_str()
                    && self.has_active_hold("intent", ik)
                {
                    return Self::refuse("unit_held");
                }
                let rev_ok = self
                    .reviews
                    .get(rk)
                    .is_some_and(|r| r["status"] == "closed" && r["verdict"] == "accept");
                if !rev_ok {
                    return Self::refuse("review_not_accepting");
                }
                self.merges.get_mut(mk).unwrap()["permitted_at"] = json!(now);
                json!({"status": "ok", "result": {"outcome": "applied", "edits": []}})
            }
            "close_merge" => {
                if role != "train" {
                    return Self::refuse("not_the_train");
                }
                let mk = p["merge"]["native_key"].as_str().unwrap();
                let tk = p["trunk"]["native_key"].as_str().unwrap();
                let outcome = p["outcome"].as_str().unwrap();
                let Some(m) = self.merges.get(mk).cloned() else {
                    return Self::refuse("merge_not_started");
                };
                if m["status"] != "started" {
                    return Self::refuse("merge_not_started");
                }
                if !matches!(
                    outcome,
                    "landed" | "check_failed" | "base_moved" | "review_missing" | "held" | "failed"
                ) {
                    return Self::refuse("outcome_not_a_close");
                }
                if outcome == "landed" {
                    if m["permitted_at"].is_null() {
                        return Self::refuse("landed_not_permitted");
                    }
                    if p["check_conclusion"].as_str() != Some("success") {
                        return Self::refuse("landed_needs_check");
                    }
                    if p.get("merged_commit").is_none() {
                        return Self::refuse("landed_needs_commit");
                    }
                    if m["mode"] == "machine_merge"
                        && p["merged_commit"].as_str() != m["candidate"].as_str()
                    {
                        return Self::refuse("landed_not_the_candidate");
                    }
                } else if p.get("merged_commit").is_some() {
                    return Self::refuse("landed_needs_commit");
                }
                let m_mut = self.merges.get_mut(mk).unwrap();
                m_mut["status"] = json!("closed");
                m_mut["outcome"] = json!(outcome);
                m_mut["closed_at"] = json!(now);
                m_mut["landing_seconds"] = p["landing_seconds"].clone();
                for opt in [
                    "merged_commit",
                    "check_conclusion",
                    "check_seconds",
                    "detail",
                ] {
                    if let Some(v) = p.get(opt) {
                        m_mut[opt] = v.clone();
                    }
                }
                let t_mut = self.trunks.get_mut(tk).unwrap();
                t_mut["active_merge"] = Value::Null;
                if let Some(mc) = p.get("merged_commit") {
                    t_mut["tip"] = mc.clone();
                }
                json!({"status": "ok", "result": {"outcome": "applied", "edits": []}})
            }
            "refuse_merge" => {
                if role != "train" {
                    return Self::refuse("not_the_train");
                }
                let mk = p["merge"]["native_key"].as_str().unwrap();
                let Some(m) = self.merges.get_mut(mk) else {
                    return Self::refuse("merge_not_queued");
                };
                if m["status"] != "queued" {
                    return Self::refuse("merge_not_queued");
                }
                let outcome = p["outcome"].as_str().unwrap();
                if !matches!(
                    outcome,
                    "conflict"
                        | "head_moved"
                        | "review_missing"
                        | "needs_approval"
                        | "held"
                        | "failed"
                ) {
                    return Self::refuse("outcome_not_a_refusal");
                }
                m["status"] = json!("closed");
                m["outcome"] = p["outcome"].clone();
                m["closed_at"] = json!(now);
                for opt in ["overlap_files", "overlap_guarded", "detail"] {
                    if let Some(v) = p.get(opt) {
                        m[opt] = v.clone();
                    }
                }
                json!({"status": "ok", "result": {"outcome": "applied", "edits": []}})
            }
            "withdraw_merge" => {
                if !matches!(role, "lead" | "dispatch") {
                    return json!({"status": "refused", "code": "not_granted"});
                }
                let mk = p["merge"]["native_key"].as_str().unwrap();
                let req_by = p["requested_by"].as_str().unwrap();
                let Some(m) = self.merges.get_mut(mk) else {
                    return Self::refuse("merge_not_queued");
                };
                if m["status"] != "queued" {
                    return Self::refuse("merge_not_queued");
                }
                if role != "lead" && m["requested_by"].as_str() != Some(req_by) {
                    return Self::refuse("not_the_requester");
                }
                m["status"] = json!("closed");
                m["outcome"] = json!("withdrawn");
                m["closed_at"] = json!(now);
                json!({"status": "ok", "result": {"outcome": "applied", "edits": []}})
            }
            "merge_unit" => {
                if let Some(refusal) = &self.force_merge_unit_refusal {
                    return Self::refuse(refusal);
                }
                let uk = p["unit"]["native_key"].as_str().unwrap();
                let head = p["head"].as_str().unwrap();
                let Some(u) = self.units.get_mut(uk) else {
                    return Self::refuse("unit_not_accepted");
                };
                if u["state"] != "accepted" || u["head"].as_str() != Some(head) {
                    return Self::refuse("unit_not_accepted");
                }
                u["state"] = json!("merged");
                u["merged_commit"] = p["merged_commit"].clone();
                json!({"status": "ok", "result": {"outcome": "applied", "edits": []}})
            }
            "use_owner_word" => {
                if role != "lead" {
                    return Self::refuse("not_the_lead");
                }
                let wk = p["owner_word"]["native_key"].as_str().unwrap();
                let Some(w) = self.owner_words.get_mut(wk) else {
                    return Self::refuse("word_not_granted");
                };
                if w["status"] != "granted" {
                    return Self::refuse("word_not_granted");
                }
                if w["act_class"] != p["act_class"] {
                    return Self::refuse("word_other_act");
                }
                if w["target"] != p["target"] {
                    return Self::refuse("word_other_target");
                }
                w["status"] = json!("used");
                w["used_at"] = json!(now);
                json!({
                    "status": "ok",
                    "result": {
                        "outcome": "applied",
                        "edits": [{"change": "update", "id": Self::obj_id("owner_word", wk)}],
                    }
                })
            }
            "open_finding" => {
                let fk = p["finding"]["native_key"].as_str().unwrap();
                if self.findings.contains_key(fk) {
                    return json!({"status": "refused", "code": "revision_conflict"});
                }
                self.findings.insert(
                    fk.to_owned(),
                    json!({
                        "kind": p["kind"],
                        "detector": p["detector"],
                        "summary": p["summary"],
                        "evidence": p.get("evidence").cloned().unwrap_or(Value::Null),
                        "severity": p["severity"],
                        "subject": p.get("subject").cloned().unwrap_or(Value::Null),
                        "state": "open",
                    }),
                );
                json!({
                    "status": "ok",
                    "result": {
                        "outcome": "applied",
                        "edits": [{"change": "initial", "id": Self::obj_id("finding", fk)}],
                    }
                })
            }
            other => panic!("unexpected action: {other}"),
        }
    }
}

type CheckPollHook = Box<dyn FnMut(&mut FakeStore) + Send>;

type EnvCall = (String, Vec<String>, Value, Vec<(String, String)>);

struct Bed<'a> {
    repo: &'a BareRepo,
    store: FakeStore,
    prs: BTreeMap<u64, FakePr>,
    /// Mocked `GET repos/<r>/git/commits/<sha>` responses keyed by commit SHA.
    git_commits: BTreeMap<String, Value>,
    /// Commit check-runs for `machine_merge` mode, keyed by commit SHA (or `"*"` default).
    commit_checks: BTreeMap<String, VecDeque<Value>>,
    /// Recorded `lead-review` status posts: `(commit, state, description)`.
    status_posts: Vec<(String, String, String)>,
    /// When true, a POST of a status is refused by GitHub (it is not recorded).
    status_post_fails: bool,
    /// Recorded `gh` calls.
    gh_calls: Vec<Vec<String>>,
    /// Recorded `call_env` calls: `(program, argv, input, env)`.
    env_calls: Vec<EnvCall>,
    /// Recorded `git` push calls.
    git_pushes: Vec<Vec<String>>,
    /// Recorded `systemctl` calls.
    systemctl_calls: Vec<Vec<String>>,
    systemctl_ok: bool,
    /// The workflow run of the candidate's check (R18): its `run_attempt`, whether it is
    /// completed, the names of its failed jobs, whether GitHub accepts a rerun, and the paths of
    /// the `rerun-failed-jobs` calls made.
    run_attempt: u64,
    run_completed: bool,
    failed_jobs: Vec<String>,
    rerun_accepted: bool,
    rerun_posts: Vec<String>,
    /// Seconds the clock jumps at each read of the check runs, in order (R18 deadline tests).
    check_read_jumps: VecDeque<u64>,
    /// When true, `gh pr merge` actually performs the merge on the bare origin (`up_to_date` mode).
    pr_merge_lands_on_origin: bool,
    /// Optional hook triggered on commit check read (e.g., to revoke review or set hold during R7).
    on_check_poll: Option<CheckPollHook>,
    /// Optional extra commit pushed onto `main` right after landing and before R10 read-back.
    land_extra_after_push: Option<(&'static str, &'static str, &'static str)>,
    /// `(gated, gate)`: until pull request `gate` is merged, the required check of pull request
    /// `gated` reads as pending.
    check_gate: Option<(u64, u64)>,
    env_role: Option<String>,
    env_home: Option<String>,
    base_instant: Instant,
    clock: Duration,
    wall_base_secs: u64,
}

impl<'a> Bed<'a> {
    fn new(repo: &'a BareRepo) -> Self {
        let policy = json!({
            "models": {"allowed": ["opus"], "never": []},
            "accounts": {"claude": ["/root/.claude"]},
            "repositories": {REPO: {"clone": repo.work.to_str().unwrap()}},
            "units": {
                "directory": repo.root.to_str().unwrap(),
                "approval": {
                    "contract": "verifier",
                    "guarded": ["guarded.txt", "guarded/**"],
                    "sample": 5,
                }
            },
            "merge": {"check_minutes": 90},
        });
        fs::write(&repo.policy, policy.to_string()).unwrap();
        let mut store = FakeStore::new();
        store.trunks.insert(
            TRUNK_KEY.to_owned(),
            json!({
                "repository": REPO,
                "branch": "main",
                "tip": repo.tip("main"),
                "active_merge": null,
                "declared_at": "2026-12-10T00:00:00Z",
            }),
        );
        Self {
            repo,
            store,
            prs: BTreeMap::new(),
            git_commits: BTreeMap::new(),
            commit_checks: BTreeMap::new(),
            status_posts: vec![],
            status_post_fails: false,
            gh_calls: vec![],
            env_calls: vec![],
            git_pushes: vec![],
            systemctl_calls: vec![],
            systemctl_ok: true,
            run_attempt: 1,
            run_completed: true,
            failed_jobs: vec![],
            rerun_accepted: true,
            rerun_posts: vec![],
            check_read_jumps: VecDeque::new(),
            pr_merge_lands_on_origin: true,
            on_check_poll: None,
            land_extra_after_push: None,
            check_gate: None,
            env_role: None,
            env_home: None,
            base_instant: Instant::now(),
            clock: Duration::ZERO,
            wall_base_secs: 1_796_860_800, // 2026-12-10T00:00:00Z
        }
    }

    fn add_pr(&mut self, num: u64, branch: &str, head: &str, base_sha: &str) {
        self.prs.insert(
            num,
            FakePr {
                state: "OPEN".to_owned(),
                base_ref: "main".to_owned(),
                head_ref: branch.to_owned(),
                head_oid: head.to_owned(),
                is_cross_repository: false,
                review_threads: vec![],
                review_threads_fail: false,
                review_threads_unread: 0,
                base_shas: VecDeque::from([base_sha.to_owned()]),
                patch_syncs_to: Some(self.repo.tip("main")),
                mergeable_states: VecDeque::new(),
                rest_head_sha: None,
                rest_base_ref: None,
                omit_rest_base_ref: false,
                rest_get_error: None,
                rest_patch_error: None,
                merge_commit_sha: None,
                base_changed: None,
                pr_checks: VecDeque::from([json!([{
                    "__typename": "CheckRun",
                    "name": "rust",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS",
                    "isRequired": true,
                    "checkSuite": {"workflowRun": {"url": "https://github.com/o/r/actions/runs/1",
                        "event": "pull_request", "createdAt": "2026-12-10T00:00:00Z"}},
                }])]),
            },
        );
    }

    fn add_accept_review(&mut self, key: &str, pr_num: u64, head: &str) {
        self.store.reviews.insert(
            key.to_owned(),
            json!({
                "kind": "packet",
                "status": "closed",
                "verdict": "accept",
                "repository": REPO,
                "pull_request": pr_num,
                "head": head,
                "family": "anthropic",
                "author_family": "google",
                "closed_at": format_utc(self.wall_base_secs + self.clock.as_secs()),
            }),
        );
    }

    fn set_commit_check_success(&mut self) {
        self.commit_checks.insert(
            "*".to_owned(),
            VecDeque::from([json!({
                "check_runs": [{
                    "id": 100,
                    "name": "rust",
                    "status": "completed",
                    "conclusion": "success",
                    "completed_at": "2026-12-10T00:05:00Z",
                    "app": {"id": 15368, "slug": "github-actions"},
                }]
            })]),
        );
    }

    fn req(&mut self, body: &Value) -> Result<merge::Output, Failure> {
        // The hook is for the train's readings of a check, not for the one of the request.
        let hook = self.on_check_poll.take();
        let out = merge::execute(self, &os_args(&["request"]), body.to_string().as_bytes());
        self.on_check_poll = hook;
        out
    }

    fn run_all(&mut self) -> Result<merge::Output, Failure> {
        merge::execute(self, &os_args(&["run"]), b"")
    }

    fn run_once(&mut self) -> Result<merge::Output, Failure> {
        merge::execute(self, &os_args(&["run", "--once"]), b"")
    }

    fn status(&mut self, text: bool) -> Result<merge::Output, Failure> {
        let argv = if text {
            os_args(&["status", "--text"])
        } else {
            os_args(&["status"])
        };
        merge::execute(self, &argv, b"")
    }

    fn withdraw(&mut self, body: &Value) -> Result<merge::Output, Failure> {
        merge::execute(self, &os_args(&["withdraw"]), body.to_string().as_bytes())
    }

    fn approve(&mut self, body: &Value) -> Result<merge::Output, Failure> {
        merge::execute(self, &os_args(&["approve"]), body.to_string().as_bytes())
    }

    fn break_glass(&mut self, body: &Value) -> Result<merge::Output, Failure> {
        merge::execute(
            self,
            &os_args(&["break-glass"]),
            body.to_string().as_bytes(),
        )
    }
}

impl System for Bed<'_> {
    fn call_env(
        &mut self,
        program: &str,
        argv: &[String],
        input: &Value,
        ms: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        self.env_calls.push((
            program.to_owned(),
            argv.to_vec(),
            input.clone(),
            env.iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        ));
        self.call(program, argv, input, ms)
    }

    fn call(&mut self, program: &str, argv: &[String], input: &Value, ms: u64) -> Answer {
        if program == "/usr/bin/env" {
            return Host.call(program, argv, input, ms);
        }
        if program == "git" {
            let bare_str = self.repo.bare.to_str().unwrap();
            let rewritten: Vec<String> = argv
                .iter()
                .map(|a| {
                    if a == "https://github.com/o/r.git" {
                        bare_str.to_owned()
                    } else {
                        a.clone()
                    }
                })
                .collect();
            let is_push = rewritten.iter().any(|a| a == "push");
            if is_push {
                self.git_pushes.push(rewritten.clone());
            }
            let reply = Host.call("git", &rewritten, input, ms)?;
            if is_push
                && reply.success
                && rewritten.iter().any(|a| a.ends_with(":refs/heads/main"))
                && let Some((f, c, m)) = self.land_extra_after_push.take()
            {
                // Fast-forward seed's main to bare main, then add an extra commit on top.
                BareRepo::git(&self.repo.work, &["fetch", "--quiet", "origin", "main"]);
                BareRepo::git(&self.repo.work, &["checkout", "--quiet", "main"]);
                BareRepo::git(&self.repo.work, &["reset", "--hard", "origin/main"]);
                self.repo.commit_on("main", f, c, m);
            }
            return Ok(reply);
        }
        if program == "ont" {
            let now = self.wall_base_secs + self.clock.as_secs();
            let ans = self.store.handle(argv, input, now);
            let bytes = serde_json::to_vec(&ans).unwrap();
            let ok = ans["status"] == "ok";
            return Ok(Reply {
                success: ok,
                exit: Some(if ok { 0 } else { 1 }),
                stdout: bytes.clone(),
                bytes,
            });
        }
        if program == "systemctl" {
            self.systemctl_calls.push(argv.to_vec());
            return Ok(Reply {
                success: self.systemctl_ok,
                exit: Some(if self.systemctl_ok { 0 } else { 5 }),
                stdout: vec![],
                bytes: if self.systemctl_ok {
                    vec![]
                } else {
                    b"Unit ap-merge.service not found.".to_vec()
                },
            });
        }
        if program == "gh" {
            self.gh_calls.push(argv.to_vec());
            if argv.starts_with(&["pr".into(), "view".into()]) {
                let num: u64 = argv[2].parse().unwrap();
                let pr = self.prs.get(&num).expect("pr exists");
                let v = json!({
                    "state": pr.state,
                    "baseRefName": pr.base_ref,
                    "headRefName": pr.head_ref,
                    "headRefOid": pr.head_oid,
                    "isCrossRepository": pr.is_cross_repository,
                });
                let bytes = serde_json::to_vec(&v).unwrap();
                return Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                });
            }
            if argv.starts_with(&["pr".into(), "merge".into()]) {
                assert!(
                    !argv.iter().any(|a| a.starts_with("--ad")),
                    "forbidden flag in gh pr merge: {argv:?}"
                );
                let num: u64 = argv[2].parse().unwrap();
                if self.pr_merge_lands_on_origin {
                    let head_ref = self.prs[&num].head_ref.clone();
                    let into = self.prs[&num].base_ref.clone();
                    BareRepo::git(&self.repo.work, &["fetch", "--quiet", "origin", &into]);
                    BareRepo::git(&self.repo.work, &["checkout", "--quiet", &into]);
                    BareRepo::git(
                        &self.repo.work,
                        &["reset", "--hard", &format!("origin/{into}")],
                    );
                    self.repo.merge_branch_into(
                        &into,
                        &head_ref,
                        &format!("Merge pull request #{num} from o/{head_ref}"),
                    );
                    if let Some(pr) = self.prs.get_mut(&num) {
                        pr.state = "MERGED".to_owned();
                    }
                    if let Some((f, c, m)) = self.land_extra_after_push.take() {
                        self.repo.commit_on("main", f, c, m);
                    }
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        stdout: b"merged\n".to_vec(),
                        bytes: b"merged\n".to_vec(),
                    });
                }
                return Ok(Reply {
                    success: false,
                    exit: Some(1),
                    stdout: vec![],
                    bytes: b"merge button refused".to_vec(),
                });
            }
            if argv.first().map(String::as_str) == Some("api") {
                if argv.get(1).map(String::as_str) == Some("graphql") {
                    if argv.last().is_some_and(|q| q.contains("reviewThreads")) {
                        let num: u64 = argv
                            .iter()
                            .find_map(|a| a.strip_prefix("n="))
                            .unwrap()
                            .parse()
                            .unwrap();
                        let pr = &self.prs[&num];
                        if pr.review_threads_fail {
                            return Ok(Reply {
                                success: false,
                                exit: Some(1),
                                stdout: vec![],
                                bytes: b"HTTP 502".to_vec(),
                            });
                        }
                        let nodes: Vec<Value> = pr
                            .review_threads
                            .iter()
                            .map(|r| json!({"isResolved": r}))
                            .collect();
                        let bytes = serde_json::to_vec(&json!({"data": {"repository": {
                            "pullRequest": {"reviewThreads": {
                                "pageInfo": {"hasNextPage": pr.review_threads_unread > 0},
                                "nodes": nodes}}}}}))
                        .unwrap();
                        return Ok(Reply {
                            success: true,
                            exit: Some(0),
                            stdout: bytes.clone(),
                            bytes,
                        });
                    }
                    if let Some(mut hook) = self.on_check_poll.take() {
                        hook(&mut self.store);
                    }
                    let num: u64 = argv
                        .iter()
                        .find_map(|a| a.strip_prefix("n="))
                        .unwrap()
                        .parse()
                        .unwrap();
                    let gated = self
                        .check_gate
                        .is_some_and(|(g, on)| g == num && self.prs[&on].state != "MERGED");
                    let pr = self.prs.get_mut(&num).unwrap();
                    let checks = if gated {
                        json!([{
                            "__typename": "CheckRun",
                            "name": "rust",
                            "status": "IN_PROGRESS",
                            "conclusion": null,
                            "isRequired": true,
                            "checkSuite": {"workflowRun": {"url": "https://github.com/o/r/actions/runs/1",
                                "event": "pull_request"}},
                        }])
                    } else if pr.pr_checks.len() > 1 {
                        pr.pr_checks.pop_front().unwrap()
                    } else {
                        pr.pr_checks.front().cloned().unwrap_or_else(|| json!([]))
                    };
                    let changes = pr.base_changed.map(|t| json!({"createdAt": t}));
                    let changes: Vec<Value> = changes.into_iter().collect();
                    let v = json!({
                        "data": {
                            "repository": {
                                "pullRequest": {
                                    "state": pr.state,
                                    "isDraft": false,
                                    "headRefOid": pr.head_oid,
                                    "timelineItems": {"nodes": changes},
                                    "commits": {
                                        "nodes": [{
                                            "commit": {
                                                "oid": pr.head_oid,
                                                "statusCheckRollup": {
                                                    "contexts": {
                                                        "pageInfo": {"hasNextPage": false, "endCursor": null},
                                                        "nodes": checks,
                                                    }
                                                }
                                            }
                                        }]
                                    }
                                }
                            }
                        }
                    });
                    let bytes = serde_json::to_vec(&v).unwrap();
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        stdout: bytes.clone(),
                        bytes,
                    });
                }
                if argv.get(1).map(String::as_str) == Some("--method")
                    && argv.get(2).map(String::as_str) == Some("POST")
                    && argv[3].contains("/statuses/")
                {
                    if self.status_post_fails {
                        return Ok(Reply {
                            success: false,
                            exit: Some(1),
                            stdout: vec![],
                            bytes: b"HTTP 502 Bad Gateway".to_vec(),
                        });
                    }
                    let sha = argv[3].rsplit('/').next().unwrap().to_owned();
                    let state = argv
                        .iter()
                        .find_map(|a| a.strip_prefix("state="))
                        .unwrap_or("")
                        .to_owned();
                    let desc = argv
                        .iter()
                        .find_map(|a| a.strip_prefix("description="))
                        .unwrap_or("")
                        .to_owned();
                    self.status_posts.push((sha, state, desc));
                    let bytes = br#"{"state":"ok"}"#.to_vec();
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        stdout: bytes.clone(),
                        bytes,
                    });
                }
                if argv.get(1).map(String::as_str) == Some("--method")
                    && argv.get(2).map(String::as_str) == Some("PATCH")
                    && argv[3].contains("/pulls/")
                {
                    let num: u64 = argv[3].rsplit('/').next().unwrap().parse().unwrap();
                    let pr = self.prs.get_mut(&num).unwrap();
                    if let Some(err) = &pr.rest_patch_error {
                        return Ok(Reply {
                            success: false,
                            exit: Some(1),
                            stdout: vec![],
                            bytes: err.as_bytes().to_vec(),
                        });
                    }
                    if let Some(target) = pr.patch_syncs_to.clone() {
                        pr.base_shas.clear();
                        pr.base_shas.push_back(target);
                    }
                    let cur = pr.base_shas.front().cloned().unwrap_or_default();
                    let bytes = serde_json::to_vec(&json!({"base": {"sha": cur}})).unwrap();
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        stdout: bytes.clone(),
                        bytes,
                    });
                }
                if argv.len() == 2 && argv[1].contains("/pulls/") {
                    let num: u64 = argv[1].rsplit('/').next().unwrap().parse().unwrap();
                    let pr = self.prs.get_mut(&num).unwrap();
                    if let Some(err) = &pr.rest_get_error {
                        return Ok(Reply {
                            success: false,
                            exit: Some(1),
                            stdout: vec![],
                            bytes: err.as_bytes().to_vec(),
                        });
                    }
                    let sha = if pr.base_shas.len() > 1 {
                        pr.base_shas.pop_front().unwrap()
                    } else {
                        pr.base_shas.front().cloned().unwrap_or_default()
                    };
                    let mut base = json!({"sha": sha});
                    if !pr.omit_rest_base_ref {
                        let base_ref = pr.rest_base_ref.as_deref().unwrap_or(&pr.base_ref);
                        base["ref"] = json!(base_ref);
                    }
                    let mut body = json!({"base": base});
                    if let Some(head) = &pr.rest_head_sha {
                        body["head"] = json!({"sha": head});
                    }
                    if !pr.mergeable_states.is_empty() {
                        let (m, st) = if pr.mergeable_states.len() > 1 {
                            pr.mergeable_states.pop_front().unwrap()
                        } else {
                            pr.mergeable_states.front().cloned().unwrap()
                        };
                        body["mergeable"] = match m {
                            Some(b) => json!(b),
                            None => Value::Null,
                        };
                        if let Some(s) = st {
                            body["mergeable_state"] = json!(s);
                        }
                    }
                    if let Some(mc) = &pr.merge_commit_sha {
                        body["merge_commit_sha"] = json!(mc);
                    }
                    let bytes = serde_json::to_vec(&body).unwrap();
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        stdout: bytes.clone(),
                        bytes,
                    });
                }
                if argv.len() == 2 && argv[1].contains("/git/commits/") {
                    let sha = argv[1].rsplit('/').next().unwrap();
                    if let Some(v) = self.git_commits.get(sha) {
                        let bytes = serde_json::to_vec(v).unwrap();
                        return Ok(Reply {
                            success: true,
                            exit: Some(0),
                            stdout: bytes.clone(),
                            bytes,
                        });
                    }
                    return Ok(Reply {
                        success: false,
                        exit: Some(1),
                        stdout: vec![],
                        bytes: b"HTTP 404".to_vec(),
                    });
                }
                if argv.get(1).map(String::as_str) == Some("--method")
                    && argv.get(2).map(String::as_str) == Some("POST")
                    && argv[3].contains("/rerun-failed-jobs")
                {
                    self.rerun_posts.push(argv[3].clone());
                    let ok = self.rerun_accepted;
                    return Ok(Reply {
                        success: ok,
                        exit: Some(if ok { 0 } else { 1 }),
                        stdout: vec![],
                        bytes: if ok {
                            vec![]
                        } else {
                            b"still running".to_vec()
                        },
                    });
                }
                if argv.len() == 2 && argv[1].contains("/actions/runs/") {
                    let v = if argv[1].contains("/jobs") {
                        let mut jobs: Vec<Value> = self
                            .failed_jobs
                            .iter()
                            .map(|n| json!({"name": n, "conclusion": "failure"}))
                            .collect();
                        jobs.push(json!({"name": "rust", "conclusion": "failure"}));
                        jobs.push(json!({"name": "python", "conclusion": "success"}));
                        json!({"jobs": jobs})
                    } else {
                        json!({
                            "run_attempt": self.run_attempt,
                            "status": if self.run_completed { "completed" } else { "in_progress" },
                        })
                    };
                    let bytes = serde_json::to_vec(&v).unwrap();
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        stdout: bytes.clone(),
                        bytes,
                    });
                }
                if argv.len() == 2 && argv[1].contains("/check-runs") {
                    if let Some(jump) = self.check_read_jumps.pop_front() {
                        self.clock += Duration::from_secs(jump);
                    }
                    if let Some(mut hook) = self.on_check_poll.take() {
                        hook(&mut self.store);
                    }
                    let commit = argv[1]
                        .split("/commits/")
                        .nth(1)
                        .unwrap()
                        .split('/')
                        .next()
                        .unwrap()
                        .to_owned();
                    let lookup_key = if self.commit_checks.contains_key(&commit) {
                        commit
                    } else {
                        "*".to_owned()
                    };
                    let v = match self.commit_checks.get_mut(&lookup_key) {
                        Some(q) if q.len() > 1 => q.pop_front().unwrap(),
                        Some(q) => q
                            .front()
                            .cloned()
                            .unwrap_or_else(|| json!({"check_runs": []})),
                        None => json!({"check_runs": []}),
                    };
                    let bytes = serde_json::to_vec(&v).unwrap();
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        stdout: bytes.clone(),
                        bytes,
                    });
                }
            }
            panic!("unexpected gh call: {argv:?}");
        }
        panic!("unexpected program: {program} {argv:?}");
    }

    fn policy_file(&self) -> Option<PathBuf> {
        Some(self.repo.policy.clone())
    }

    fn environment(&self) -> Vec<(String, String)> {
        let mut env = vec![
            (
                "PATH".to_owned(),
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
            ),
            (
                "HOME".to_owned(),
                self.env_home
                    .clone()
                    .unwrap_or_else(|| self.repo.root.to_str().unwrap().to_owned()),
            ),
            (
                "AP_MERGE_LOCK".to_owned(),
                self.repo.lock.to_str().unwrap().to_owned(),
            ),
            (
                "AP_MERGE_REQUESTS_LOG".to_owned(),
                self.repo.requests_log.to_str().unwrap().to_owned(),
            ),
        ];
        if let Some(role) = &self.env_role {
            env.push(("ONT_ROLE".to_owned(), role.clone()));
        }
        env
    }

    fn now(&self) -> Instant {
        self.base_instant + self.clock
    }

    fn wall(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.wall_base_secs) + self.clock
    }

    fn pause(&mut self, duration: Duration) {
        self.clock += duration;
    }
}

/// The lock file of one trunk: the train's lock path, a dot and the key with `/` and `:` as `%XX`.
fn trunk_lock(repo: &BareRepo, key: &str) -> PathBuf {
    let name = key.replace('/', "%2F").replace(':', "%3A");
    PathBuf::from(format!("{}.{name}", repo.lock.display()))
}

fn req_body(pr_num: u64, head: &str) -> Value {
    json!({
        "repository": REPO,
        "pull_request": pr_num,
        "head": head,
        "agent": "lead",
        "session": "sess-lead",
    })
}

// spec: specs/ap/merge.md#R1
#[test]
fn r1_invalid_args_and_members_refused_before_any_call() {
    let repo = BareRepo::new("r1");
    let mut bed = Bed::new(&repo);
    for bad_args in [
        &[][..],
        &["nope"][..],
        &["request", "extra"][..],
        &["run", "--twice"][..],
        &["status", "--json"][..],
        &["withdraw", "x"][..],
        &["approve", "x"][..],
    ] {
        let err = merge::execute(&mut bed, &os_args(bad_args), b"{}").unwrap_err();
        assert_eq!(err.code, "usage", "{bad_args:?}");
    }
    // Unknown or malformed members refused `invalid_input` before any call.
    let head = repo.tip("main");
    for bad in [
        json!([]),
        json!({"repository": REPO, "pull_request": 1, "head": head, "agent": "a", "session": "s", "extra": 1}),
        json!({"repository": "unknown/repo", "pull_request": 1, "head": head, "agent": "a", "session": "s"}),
        json!({"repository": REPO, "pull_request": 0, "head": head, "agent": "a", "session": "s"}),
        json!({"repository": REPO, "pull_request": 1, "head": "not-hex", "agent": "a", "session": "s"}),
        json!({"repository": REPO, "pull_request": 1, "head": head, "agent": "", "session": "s"}),
        json!({"repository": REPO, "pull_request": 1, "head": head, "agent": "a", "session": " "}),
    ] {
        let err = bed.req(&bad).unwrap_err();
        assert_eq!(err.code, "invalid_input", "{bad}");
    }
    assert!(bed.gh_calls.is_empty());
    assert!(bed.store.applied_actions.is_empty());
}

// spec: specs/ap/merge.md#R2
#[test]
fn r2_request_queues_and_reports_worker_not_started_and_refusals() {
    let repo = BareRepo::new("r2");
    let base = repo.tip("main");
    let head = repo.commit_on("feat/r2", "a.txt", "new a\n", "pr change");
    let mut bed = Bed::new(&repo);
    bed.systemctl_ok = false;
    bed.add_pr(10, "feat/r2", &head, &base);
    bed.add_accept_review("rev-10", 10, &head);

    // Best-effort systemctl failure keeps merge queued with worker: not_started, exit 0.
    let out = bed.req(&req_body(10, &head)).unwrap();
    assert_eq!(out.exit, 0);
    assert_eq!(out.value["status"], "queued");
    assert_eq!(out.value["position"], 1);
    assert_eq!(out.value["worker"], "not_started");
    // The answer names the call that waits for this pull request.
    assert_eq!(
        out.value["wait"],
        format!("ap status --wait --pr 10 --repo {REPO}")
    );
    assert_eq!(
        bed.systemctl_calls,
        vec![vec!["start", "--no-block", "ap-merge.service"]]
    );

    // Duplicate open merge -> store refusal `merge_open`.
    let err = bed.req(&req_body(10, &head)).unwrap_err();
    assert_eq!(err.code, "merge_open");

    // PR refusals: closed, cross_repository, head_differs, base_differs, review_missing.
    bed.prs.get_mut(&10).unwrap().state = "CLOSED".to_owned();
    assert_eq!(bed.req(&req_body(10, &head)).unwrap_err().code, "closed");

    bed.prs.get_mut(&10).unwrap().state = "OPEN".to_owned();
    bed.prs.get_mut(&10).unwrap().is_cross_repository = true;
    assert_eq!(
        bed.req(&req_body(10, &head)).unwrap_err().code,
        "cross_repository"
    );

    bed.prs.get_mut(&10).unwrap().is_cross_repository = false;
    assert_eq!(
        bed.req(&req_body(10, &base)).unwrap_err().code,
        "head_differs"
    );

    bed.prs.get_mut(&10).unwrap().base_ref = "other".to_owned();
    assert_eq!(
        bed.req(&req_body(10, &head)).unwrap_err().code,
        "base_differs"
    );

    bed.prs.get_mut(&10).unwrap().base_ref = "main".to_owned();
    bed.store.reviews.get_mut("rev-10").unwrap()["verdict"] = json!("repair");
    assert_eq!(
        bed.req(&req_body(10, &head)).unwrap_err().code,
        "review_missing"
    );

    // Missing author_family -> store refusal `review_same_family`.
    bed.store.reviews.get_mut("rev-10").unwrap()["verdict"] = json!("accept");
    bed.store.reviews.get_mut("rev-10").unwrap()["author_family"] = Value::Null;
    // Withdraw first merge so `merge_open` doesn't trigger first.
    let m1 = out.value["merge"].as_str().unwrap().to_owned();
    bed.withdraw(&json!({"merge": m1, "agent": "lead", "session": "sess-lead"}))
        .unwrap();
    assert_eq!(
        bed.req(&req_body(10, &head)).unwrap_err().code,
        "review_same_family"
    );

    // Unknown trunk -> store refusal `unknown_trunk`.
    bed.store.reviews.get_mut("rev-10").unwrap()["author_family"] = json!("google");
    bed.store.trunks.clear();
    assert_eq!(
        bed.req(&req_body(10, &head)).unwrap_err().code,
        "unknown_trunk"
    );
}

// spec: specs/ap/merge.md#R2
#[test]
fn r2_unresolved_review_thread_is_refused_before_the_store() {
    let repo = BareRepo::new("r2-threads");
    let base = repo.tip("main");
    let head = repo.commit_on("feat/r2t", "a.txt", "new a\n", "pr change");
    let mut bed = Bed::new(&repo);
    bed.add_pr(10, "feat/r2t", &head, &base);
    bed.add_accept_review("rev-10", 10, &head);

    // One thread of two is open: refused, nothing applied.
    bed.prs.get_mut(&10).unwrap().review_threads = vec![true, false];
    let err = bed.req(&req_body(10, &head)).unwrap_err();
    assert_eq!(err.code, "unresolved_review_threads");
    assert_eq!(err.field, "pull_request");
    assert!(bed.store.applied_actions.is_empty());
    assert!(bed.systemctl_calls.is_empty());

    // A failed read is a failed hosting read, nothing applied.
    bed.prs.get_mut(&10).unwrap().review_threads_fail = true;
    let err = bed.req(&req_body(10, &head)).unwrap_err();
    assert_eq!(err.code, "process_failed");
    assert!(bed.store.applied_actions.is_empty());

    // 100 resolved threads read and one past the first page: not known resolved, refused.
    let pr = bed.prs.get_mut(&10).unwrap();
    pr.review_threads_fail = false;
    pr.review_threads = vec![true; 100];
    pr.review_threads_unread = 1;
    let err = bed.req(&req_body(10, &head)).unwrap_err();
    assert_eq!(err.code, "unresolved_review_threads");
    assert!(bed.store.applied_actions.is_empty());

    // All threads resolved: admitted.
    let pr = bed.prs.get_mut(&10).unwrap();
    pr.review_threads_unread = 0;
    pr.review_threads = vec![true, true];
    let out = bed.req(&req_body(10, &head)).unwrap();
    assert_eq!(out.value["status"], "queued");
    assert_eq!(bed.store.applied_actions.len(), 1);
}

/// A completed run of `rust` as the pull request's rollup lists it, its workflow run made at
/// `created` and the check itself started at `started` (later than `created` after a rerun).
fn rust_node(conclusion: &str, created: &str, started: &str) -> Value {
    json!({"__typename": "CheckRun", "name": "rust", "status": "COMPLETED", "conclusion": conclusion,
        "startedAt": started, "isRequired": true, "checkSuite": {"workflowRun": {
            "url": "https://example.invalid/runs/1", "event": "pull_request", "createdAt": created}}})
}
/// The same of a run that a person started by hand on the head's branch.
fn manual_node(conclusion: &str, at: &str) -> Value {
    let mut node = rust_node(conclusion, at, at);
    node["checkSuite"]["workflowRun"]["event"] = json!("workflow_dispatch");
    node
}

// spec: specs/ap/merge.md#R2
#[test]
fn r2_only_a_head_whose_check_passed_on_its_present_base_is_queued() {
    let repo = BareRepo::new("r2-check");
    let base = repo.tip("main");
    let head = repo.commit_on("feat/r2c", "a.txt", "new a\n", "pr change");
    let mut bed = Bed::new(&repo);
    bed.add_pr(10, "feat/r2c", &head, &base);
    bed.add_accept_review("rev-10", 10, &head);
    let (t1, t2, t3) = (
        "2026-12-10T00:01:00Z",
        "2026-12-10T00:02:00Z",
        "2026-12-10T00:03:00Z",
    );
    let passed = rust_node("SUCCESS", t1, t1);
    let mut pending = rust_node("SUCCESS", t2, t2);
    pending["status"] = json!("IN_PROGRESS");
    pending["conclusion"] = Value::Null;
    // Another check that passed does not stand for `rust`, required or not.
    let mut other = passed.clone();
    other["name"] = json!("lint");
    let mut not_required = passed.clone();
    not_required["isRequired"] = json!(false);
    let mut no_run = passed.clone();
    no_run["checkSuite"]["workflowRun"] = Value::Null;
    let manual = manual_node("SUCCESS", t3);

    let refused = [
        ("none", json!([]), None),
        ("others only", json!([other, not_required]), None),
        ("pending", json!([passed, pending]), None),
        ("failed", json!([rust_node("FAILURE", t1, t1)]), None),
        ("skipped only", json!([rust_node("SKIPPED", t1, t1)]), None),
        ("no workflow run", json!([no_run]), None),
        ("manual run only", json!([manual]), None),
        (
            "manual run after a failed one",
            json!([rust_node("FAILURE", t1, t1), manual]),
            None,
        ),
        (
            "manual run after the base changed",
            json!([passed, manual]),
            Some(t2),
        ),
        ("base changed after the run", json!([passed]), Some(t2)),
        ("base changed with the run", json!([passed]), Some(t1)),
        // A rerun starts later and still tests the merge into the base of its run's time.
        ("rerun", json!([rust_node("SUCCESS", t1, t3)]), Some(t2)),
    ];
    for (label, checks, changed) in refused {
        let pr = bed.prs.get_mut(&10).unwrap();
        pr.pr_checks = VecDeque::from([checks]);
        pr.base_changed = changed;
        let err = bed.req(&req_body(10, &head)).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str()),
            ("check_not_passed", "head"),
            "{label}"
        );
        assert!(bed.store.applied_actions.is_empty(), "{label}");
        assert!(bed.systemctl_calls.is_empty(), "{label}");
    }

    // A run made after the base changed is queued.
    let pr = bed.prs.get_mut(&10).unwrap();
    pr.pr_checks = VecDeque::from([json!([rust_node("SUCCESS", t3, t3)])]);
    pr.base_changed = Some(t2);
    let out = bed.req(&req_body(10, &head)).unwrap();
    assert_eq!(out.value["status"], "queued");
}

fn ledger_lines(repo: &BareRepo) -> Vec<Value> {
    fs::read_to_string(&repo.requests_log)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

// spec: specs/ap/merge.md#R21
#[test]
fn r21_every_request_past_validation_appends_one_ledger_line() {
    let repo = BareRepo::new("r21");
    let base = repo.tip("main");
    let head = repo.commit_on("feat/r21", "a.txt", "new a\n", "pr change");
    let mut bed = Bed::new(&repo);
    bed.add_pr(10, "feat/r21", &head, &base);
    bed.add_accept_review("rev-10", 10, &head);
    bed.clock = Duration::from_secs(5);
    let at = format_utc(bed.wall_base_secs + 5);

    // A refusal before the store: one line with its code and field, no merge, no detail.
    assert_eq!(
        bed.req(&req_body(10, &base)).unwrap_err().code,
        "head_differs"
    );
    let lines = ledger_lines(&repo);
    assert_eq!(lines.len(), 1);
    assert_eq!(
        lines[0],
        json!({
            "at": at,
            "repository": REPO,
            "pull_request": 10,
            "head": base,
            "agent": "lead",
            "session": "sess-lead",
            "outcome": "head_differs",
            "field": "head",
            "merge": null,
        })
    );

    // A refused review: one more line.
    bed.store.reviews.get_mut("rev-10").unwrap()["verdict"] = json!("repair");
    assert_eq!(
        bed.req(&req_body(10, &head)).unwrap_err().code,
        "review_missing"
    );
    let lines = ledger_lines(&repo);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1]["outcome"], "review_missing");
    assert_eq!(lines[1]["field"], "review");
    assert!(lines[1]["merge"].is_null());

    // A queued request: outcome queued with the merge key.
    bed.store.reviews.get_mut("rev-10").unwrap()["verdict"] = json!("accept");
    let out = bed.req(&req_body(10, &head)).unwrap();
    let lines = ledger_lines(&repo);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[2]["outcome"], "queued");
    assert!(lines[2]["field"].is_null());
    assert_eq!(lines[2]["merge"], out.value["merge"]);
    assert_eq!(lines[2]["head"], head);

    // An invalid_input request (unknown member, unknown repository) appends nothing.
    let mut bad = req_body(10, &head);
    bad["extra"] = json!(1);
    assert_eq!(bed.req(&bad).unwrap_err().code, "invalid_input");
    let mut bad = req_body(10, &head);
    bad["repository"] = json!("unknown/repo");
    assert_eq!(bed.req(&bad).unwrap_err().code, "invalid_input");
    assert_eq!(ledger_lines(&repo).len(), 3);

    // A ledger that cannot be written changes neither the answer nor the code.
    fs::remove_file(&repo.requests_log).unwrap();
    fs::create_dir(&repo.requests_log).unwrap();
    let err = bed.req(&req_body(10, &base)).unwrap_err();
    assert_eq!(err.code, "head_differs");
    let out = bed.status(false).unwrap();
    assert!(out.value["trunks"][0]["health"]["requests"].is_null());
}

// spec: specs/ap/merge.md#R3
#[test]
fn r3_lock_held_exits_busy_and_once_serves_single_merge() {
    let repo = BareRepo::new("r3");
    let base = repo.tip("main");
    let h1 = repo.commit_on("feat/1", "a.txt", "a1\n", "pr 1");
    let h2 = repo.commit_on("feat/2", "b.txt", "b2\n", "pr 2");
    let mut bed = Bed::new(&repo);
    bed.add_pr(1, "feat/1", &h1, &base);
    bed.add_pr(2, "feat/2", &h2, &base);
    bed.add_accept_review("rev-1", 1, &h1);
    bed.add_accept_review("rev-2", 2, &h2);
    bed.set_commit_check_success();
    bed.req(&req_body(1, &h1)).unwrap();
    bed.req(&req_body(2, &h2)).unwrap();

    // Hold the trunk's lock externally -> its row is "busy" and the pass exits 0.
    let held = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(trunk_lock(&repo, TRUNK_KEY))
        .unwrap();
    rustix::fs::flock(&held, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    let busy = bed.run_all().unwrap();
    assert_eq!(busy.exit, 0);
    assert_eq!(busy.value["status"], "busy");
    assert_eq!(
        busy.value["merges"],
        json!([{"trunk": TRUNK_KEY, "status": "busy"}])
    );
    rustix::fs::flock(&held, rustix::fs::FlockOperation::Unlock).unwrap();
    drop(held);

    // `--once` serves only PR #1 (up_to_date), leaving PR #2 queued.
    let once = bed.run_once().unwrap();
    assert_eq!(once.exit, 0, "{}", once.value);
    assert_eq!(once.value["status"], "done", "{}", once.value);
    assert_eq!(
        once.value["merges"].as_array().unwrap().len(),
        1,
        "{}",
        once.value
    );
    assert_eq!(once.value["merges"][0]["outcome"], "landed");
    assert_eq!(once.value["merges"][0]["mode"], "up_to_date");

    // Second run serves PR #2 (now machine_merge since main moved!).
    let tip_after_1 = repo.tip("main");
    bed.prs.get_mut(&2).unwrap().patch_syncs_to = Some(tip_after_1);
    let rest = bed.run_all().unwrap();
    assert_eq!(rest.exit, 0, "{}", rest.value);
    assert_eq!(rest.value["merges"].as_array().unwrap().len(), 1);
    assert_eq!(rest.value["merges"][0]["outcome"], "landed");
    assert_eq!(rest.value["merges"][0]["mode"], "machine_merge");
}

// spec: specs/ap/merge.md#R4
#[test]
fn r4_sync_trunk_head_moved_review_missing_and_head_in_trunk() {
    let repo = BareRepo::new("r4");
    let base = repo.tip("main");
    let h_moved = repo.commit_on("feat/moved", "a.txt", "m1\n", "m1");
    let h_in = repo.commit_on("feat/in", "b.txt", "b_in\n", "in trunk");
    let h_rev = repo.commit_on("feat/rev", "a.txt", "r1\n", "rev");

    let mut bed = Bed::new(&repo);
    bed.add_pr(1, "feat/moved", &h_moved, &base);
    bed.add_pr(2, "feat/in", &h_in, &base);
    bed.add_pr(3, "feat/rev", &h_rev, &base);
    bed.add_accept_review("rev-1", 1, &h_moved);
    bed.add_accept_review("rev-2", 2, &h_in);
    bed.add_accept_review("rev-3", 3, &h_rev);

    let m1 = bed.req(&req_body(1, &h_moved)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let m2 = bed.req(&req_body(2, &h_in)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let m3 = bed.req(&req_body(3, &h_rev)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    // Move PR #1 head, merge PR #2 into main externally, revoke PR #3 review.
    let h_moved2 = repo.commit_on("feat/moved", "a.txt", "m2\n", "m2");
    bed.prs.get_mut(&1).unwrap().head_oid = h_moved2;
    let new_main = repo.merge_branch_into("main", "feat/in", "external merge");
    bed.store.reviews.get_mut("rev-3").unwrap()["status"] = json!("revoked");

    // A pass tries one merge of the trunk: three passes close the three merges, in queue order.
    for _ in 0..3 {
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
    }
    assert_eq!(bed.store.trunks[TRUNK_KEY]["tip"], new_main);
    assert_eq!(bed.store.merges[&m1]["outcome"], "head_moved");
    assert_eq!(bed.store.merges[&m2]["outcome"], "failed");
    assert_eq!(bed.store.merges[&m2]["detail"], "head_in_trunk");
    assert_eq!(bed.store.merges[&m3]["outcome"], "review_missing");
}

// spec: specs/ap/deliver.md#R75
// spec: specs/ap/merge.md#R5
#[test]
fn r5_merge_tree_kept_and_deterministic_candidate_held_by_clone() {
    let repo = BareRepo::new("r5-cand");
    let base = repo.tip("main");
    let head = repo.commit_from("main", "feat/mm", "a.txt", "from pr\n", "pr change");
    let tip = repo.commit_on("main", "b.txt", "from main\n", "main move");
    assert_ne!(base, tip);

    // Decision (8): merge_tree_kept writes the tree into the clone's object dir so commit-tree
    // succeeds and the clone holds the tree and candidate commit passing accept::check.
    let wt = repo.work.to_str().unwrap();
    let tree = match accept::merge_tree_kept(&mut Host, wt, &tip, &head) {
        MergeTree::Tree(t) => t,
        other => panic!("expected clean tree, got {other:?}"),
    };
    let cat = Command::new("git")
        .args(["-C", wt, "cat-file", "-t", &tree])
        .output()
        .unwrap();
    assert!(cat.status.success());
    assert_eq!(String::from_utf8_lossy(&cat.stdout).trim(), "tree");

    let b1 = match merge::build_candidate(
        &mut Host,
        wt,
        &CandidateSpec {
            repository: REPO,
            pull_request: 42,
            head_branch: "feat/mm",
            merge_key: "mrg-0001",
            tip: &tip,
            head: &head,
        },
    )
    .unwrap()
    {
        CandidateBuild::Built(b) => b,
        CandidateBuild::Conflict => panic!("unexpected conflict"),
    };
    let b2 = match merge::build_candidate(
        &mut Host,
        wt,
        &CandidateSpec {
            repository: REPO,
            pull_request: 42,
            head_branch: "feat/mm",
            merge_key: "mrg-0001",
            tip: &tip,
            head: &head,
        },
    )
    .unwrap()
    {
        CandidateBuild::Built(b) => b,
        CandidateBuild::Conflict => panic!("unexpected conflict"),
    };
    let b_other = match merge::build_candidate(
        &mut Host,
        wt,
        &CandidateSpec {
            repository: REPO,
            pull_request: 42,
            head_branch: "feat/mm",
            merge_key: "mrg-0002",
            tip: &tip,
            head: &head,
        },
    )
    .unwrap()
    {
        CandidateBuild::Built(b) => b,
        CandidateBuild::Conflict => panic!("unexpected conflict"),
    };
    assert_eq!(b1, b2, "same merge attempt gives identical commit");
    assert_ne!(
        b1.candidate, b_other.candidate,
        "different merge attempt gives distinct commit"
    );
    assert_eq!(b1.candidate_tree, tree);
    assert_eq!(
        accept::tree(&mut Host, wt, &b1.candidate),
        Tree::MachineMerge
    );

    // Verify subject, trailer, identity, no signature.
    let raw = BareRepo::git(&repo.work, &["cat-file", "-p", &b1.candidate]);
    assert!(raw.contains("Merge pull request #42 from o/feat/mm\n\nMerge-Attempt: mrg-0001"));
    assert!(raw.contains("author ap merge <ap-merge@localhost>"));
    assert!(raw.contains("committer ap merge <ap-merge@localhost>"));
    assert!(!raw.contains("gpgsig"));
}

// spec: specs/ap/merge.md#R5
// spec: specs/ap/merge.md#R6
#[test]
fn r5_r6_conflict_does_not_block_next_merge_and_start_retries_base_moved() {
    let repo = BareRepo::new("r5-conflict");
    let base = repo.tip("main");
    let h_conflict = repo.commit_from("main", "feat/conf", "a.txt", "pr conflict\n", "pr conf");
    let h_clean = repo.commit_from("main", "feat/clean", "b.txt", "pr clean\n", "pr clean");
    // Advance main on a.txt -> conflicts with feat/conf, clean with feat/clean.
    let tip = repo.commit_on("main", "a.txt", "main conflict\n", "main conf");

    let mut bed = Bed::new(&repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
    bed.add_pr(1, "feat/conf", &h_conflict, &base);
    bed.add_pr(2, "feat/clean", &h_clean, &tip);
    bed.add_accept_review("rev-1", 1, &h_conflict);
    bed.add_accept_review("rev-2", 2, &h_clean);
    bed.set_commit_check_success();
    // Simulate one `base_moved` refusal on `start_merge` for PR #2 -> retries back to R4 and succeeds.
    bed.store.force_start_refusal.push_back("base_moved".into());
    // Also exercise `store_busy` retry through store.rs.
    bed.store.store_busy_remaining = 1;

    let m1 = bed.req(&req_body(1, &h_conflict)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let m2 = bed.req(&req_body(2, &h_clean)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    // One merge a trunk a pass: the first pass tries PR #1 only and landed none (exit 11); the
    // conflict does not hold PR #2, which the next pass lands.
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 11, "{}", out.value);
    assert_eq!(bed.store.merges[&m1]["outcome"], "conflict");
    assert_eq!(bed.store.merges[&m2]["status"], "queued");
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(bed.store.merges[&m2]["outcome"], "landed");
}

// spec: specs/ap/merge.md#R7
#[test]
fn r7_machine_merge_pushes_train_branch_and_failed_check_deletes_it() {
    let repo = BareRepo::new("r7");
    let base = repo.tip("main");
    let head = repo.commit_from("main", "feat/r7", "a.txt", "pr a\n", "pr a");
    let tip = repo.commit_on("main", "b.txt", "main b\n", "main b");

    let mut bed = Bed::new(&repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
    bed.add_pr(7, "feat/r7", &head, &base);
    bed.add_accept_review("rev-7", 7, &head);
    // Pending then failure on candidate check-run.
    bed.commit_checks.insert(
        "*".to_owned(),
        VecDeque::from([
            json!({"check_runs": [{"id": 1, "name": "rust", "status": "in_progress", "conclusion": null, "app": {"id": 15368}}]}),
            json!({"check_runs": [{"id": 1, "name": "rust", "status": "completed", "conclusion": "failure", "app": {"id": 15368}}]}),
        ]),
    );
    let m = bed.req(&req_body(7, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 11, "{}", out.value);
    assert_eq!(bed.store.merges[&m]["outcome"], "check_failed");
    assert!(
        !repo.has_branch(&format!("train/{m}")),
        "train branch deleted on failure"
    );
    // Never pushed to the PR's branch!
    assert!(
        !bed.git_pushes
            .iter()
            .any(|p| p.iter().any(|a| a.contains("feat/r7"))),
        "must never push to PR branch: {:?}",
        bed.git_pushes
    );
    // Main unchanged!
    assert_eq!(repo.tip("main"), tip);
}

const RERUN_PATH: &str = "repos/o/r/actions/runs/777/rerun-failed-jobs";

/// A `rust` check run of the candidate as the check-runs API lists it.
fn rust_run(id: u64, status: &str, conclusion: Value) -> Value {
    json!({"id": id, "name": "rust", "status": status, "conclusion": conclusion,
        "html_url": format!("https://github.com/o/r/actions/runs/777/job/{id}"),
        "app": {"id": 15368, "slug": "github-actions"}})
}

/// A machine merge of pull request `n` with the given check-runs answers, in order.
fn rerun_bed<'a>(repo: &'a BareRepo, n: u64, answers: &[Vec<Value>]) -> (Bed<'a>, String, String) {
    let base = repo.tip("main");
    let branch = format!("feat/rr{n}");
    let head = repo.commit_from("main", &branch, "a.txt", "pr a\n", "pr a");
    let tip = repo.commit_on("main", "b.txt", "main b\n", "main b");
    let mut bed = Bed::new(repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
    bed.add_pr(n, &branch, &head, &base);
    bed.prs.get_mut(&n).unwrap().base_shas = VecDeque::from([tip.clone()]);
    bed.add_accept_review(&format!("rev-{n}"), n, &head);
    bed.failed_jobs = vec!["test (run)".to_owned(), "lint".to_owned()];
    bed.commit_checks.insert(
        "*".to_owned(),
        answers
            .iter()
            .map(|runs| json!({ "check_runs": runs }))
            .collect(),
    );
    let m = bed.req(&req_body(n, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    (bed, m, tip)
}

// spec: specs/ap/merge.md#R18
#[test]
fn r18_a_failed_candidate_check_is_rerun_once_and_a_pass_lands_with_the_first_failure_named() {
    let repo = BareRepo::new("r18-pass");
    let (mut bed, m, _tip) = rerun_bed(
        &repo,
        18,
        &[
            vec![rust_run(10, "in_progress", Value::Null)],
            vec![rust_run(10, "completed", json!("failure"))],
            // The rerun has no check run yet: the failed one must not be read again.
            vec![rust_run(10, "completed", json!("failure"))],
            vec![
                rust_run(10, "completed", json!("failure")),
                rust_run(11, "in_progress", Value::Null),
            ],
            vec![
                rust_run(10, "completed", json!("failure")),
                rust_run(11, "completed", json!("success")),
            ],
        ],
    );
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    let merge = &bed.store.merges[&m];
    assert_eq!(merge["outcome"], "landed", "{}", out.value);
    assert_eq!(merge["check_conclusion"], "success");
    assert_eq!(merge["detail"], "rerun_passed:777:test (run),lint");
    assert_eq!(
        out.value["merges"][0]["detail"],
        "rerun_passed:777:test (run),lint"
    );
    assert_eq!(bed.rerun_posts, vec![RERUN_PATH.to_owned()]);
    assert!(
        bed.gh_calls
            .iter()
            .any(|c| c.contains(&"POST".to_owned()) && c.contains(&RERUN_PATH.to_owned())),
        "{:?}",
        bed.gh_calls
    );
    // The rerun is waited for inside the same check window.
    assert!(bed.clock >= Duration::from_secs(90));
    // The candidate stays the checked commit: it is pushed to the train branch once (the rerun
    // does not push again).
    assert_eq!(
        bed.git_pushes
            .iter()
            .filter(|p| p
                .last()
                .is_some_and(|a| !a.starts_with(':') && a.contains(":refs/heads/train/")))
            .count(),
        1,
        "{:?}",
        bed.git_pushes
    );
}

// spec: specs/ap/merge.md#R18
#[test]
fn r18_a_second_failure_closes_check_failed_with_the_first_run_and_jobs() {
    let repo = BareRepo::new("r18-twice");
    let (mut bed, m, tip) = rerun_bed(
        &repo,
        19,
        &[
            vec![rust_run(10, "completed", json!("failure"))],
            vec![
                rust_run(10, "completed", json!("failure")),
                rust_run(11, "completed", json!("failure")),
            ],
        ],
    );
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 11, "{}", out.value);
    let merge = &bed.store.merges[&m];
    assert_eq!(merge["outcome"], "check_failed");
    assert_eq!(merge["check_conclusion"], "failure");
    assert_eq!(merge["detail"], "rerun_failed:777:test (run),lint");
    assert_eq!(
        bed.rerun_posts.len(),
        1,
        "one rerun only: {:?}",
        bed.rerun_posts
    );
    assert!(
        !repo.has_branch(&format!("train/{m}")),
        "train branch deleted"
    );
    assert_eq!(repo.tip("main"), tip);
}

// spec: specs/ap/merge.md#R18
#[test]
fn r18_a_cancelled_check_a_rerun_run_and_a_refused_rerun_are_not_rerun() {
    // (a) cancelled (a newer push): no rerun, the detail stays empty.
    {
        let repo = BareRepo::new("r18-cancelled");
        let (mut bed, m, _) = rerun_bed(
            &repo,
            20,
            &[vec![rust_run(10, "completed", json!("cancelled"))]],
        );
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "check_failed");
        assert_eq!(bed.store.merges[&m]["check_conclusion"], "cancelled");
        assert!(
            bed.store.merges[&m]
                .get("detail")
                .is_none_or(Value::is_null)
        );
        assert!(bed.rerun_posts.is_empty());
    }
    // (b) a run that was already rerun and is done: its failure is the second one.
    {
        let repo = BareRepo::new("r18-attempt2");
        let (mut bed, m, _) = rerun_bed(
            &repo,
            21,
            &[vec![rust_run(10, "completed", json!("failure"))]],
        );
        bed.run_attempt = 2;
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "check_failed");
        assert!(bed.rerun_posts.is_empty());
    }
    // (c) GitHub refuses the rerun (3 tries, 5 s apart): the first failure closes as before.
    {
        let repo = BareRepo::new("r18-refused");
        let (mut bed, m, _) = rerun_bed(
            &repo,
            22,
            &[vec![rust_run(10, "completed", json!("failure"))]],
        );
        bed.rerun_accepted = false;
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "check_failed");
        assert!(
            bed.store.merges[&m]
                .get("detail")
                .is_none_or(Value::is_null)
        );
        assert_eq!(bed.rerun_posts.len(), 3);
    }
    // (d) a failed check run without a workflow run address cannot be rerun.
    {
        let repo = BareRepo::new("r18-noaddr");
        let mut failed = rust_run(10, "completed", json!("failure"));
        failed.as_object_mut().unwrap().remove("html_url");
        let (mut bed, m, _) = rerun_bed(&repo, 23, &[vec![failed]]);
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "check_failed");
        assert!(bed.rerun_posts.is_empty());
    }
}

// spec: specs/ap/merge.md#R18
#[test]
fn r18_no_rerun_is_asked_and_no_pass_is_judged_after_the_check_time() {
    // (a) the first failure is read when the time of the check is over: no rerun, the failure stands.
    {
        let repo = BareRepo::new("r18-late-ask");
        let (mut bed, m, _) = rerun_bed(
            &repo,
            24,
            &[vec![rust_run(10, "completed", json!("failure"))]],
        );
        bed.check_read_jumps = VecDeque::from([6_000]);
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "check_failed");
        assert_eq!(bed.store.merges[&m]["check_conclusion"], "failure");
        assert!(bed.rerun_posts.is_empty(), "{:?}", bed.rerun_posts);
    }
    // (b) the rerun is asked in time but its pass is read after the time is over: not landed.
    {
        let repo = BareRepo::new("r18-late-pass");
        let (mut bed, m, tip) = rerun_bed(
            &repo,
            25,
            &[
                vec![rust_run(10, "completed", json!("failure"))],
                vec![
                    rust_run(10, "completed", json!("failure")),
                    rust_run(11, "completed", json!("success")),
                ],
            ],
        );
        bed.check_read_jumps = VecDeque::from([0, 6_000]);
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.rerun_posts.len(), 1);
        let merge = &bed.store.merges[&m];
        assert_eq!(merge["outcome"], "check_failed", "{}", out.value);
        assert_eq!(merge["check_conclusion"], "timed_out");
        assert_eq!(merge["detail"], "rerun_check_time:777:test (run),lint");
        assert_eq!(repo.tip("main"), tip);
    }
}

// spec: specs/ap/merge.md#R18
#[test]
fn r18_the_run_id_falls_back_to_details_url_when_html_url_names_no_run() {
    let pass = |first: Value| {
        vec![
            vec![first],
            vec![
                rust_run(10, "completed", json!("failure")),
                rust_run(11, "completed", json!("success")),
            ],
        ]
    };
    // (a) html_url is absent.
    // (b) html_url is present but names no workflow run.
    for (n, html) in [
        (26, None),
        (27, Some("https://github.com/o/r/pull/1/checks")),
    ] {
        let repo = BareRepo::new(&format!("r18-details-{n}"));
        let mut failed = rust_run(10, "completed", json!("failure"));
        let o = failed.as_object_mut().unwrap();
        o.remove("html_url");
        if let Some(h) = html {
            o.insert("html_url".to_owned(), json!(h));
        }
        o.insert(
            "details_url".to_owned(),
            json!("https://github.com/o/r/actions/runs/777/job/10"),
        );
        let (mut bed, m, _) = rerun_bed(&repo, n, &pass(failed));
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 0, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "landed");
        assert_eq!(
            bed.store.merges[&m]["detail"],
            "rerun_passed:777:test (run),lint"
        );
        assert_eq!(bed.rerun_posts, vec![RERUN_PATH.to_owned()]);
    }
    // (c) neither address names a run: no rerun.
    let repo = BareRepo::new("r18-details-none");
    let mut failed = rust_run(10, "completed", json!("failure"));
    let o = failed.as_object_mut().unwrap();
    o.insert(
        "html_url".to_owned(),
        json!("https://github.com/o/r/pull/1/checks"),
    );
    o.insert("details_url".to_owned(), json!("https://example.com/x"));
    let (mut bed, m, _) = rerun_bed(&repo, 28, &[vec![failed]]);
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 11, "{}", out.value);
    assert_eq!(bed.store.merges[&m]["outcome"], "check_failed");
    assert!(bed.rerun_posts.is_empty());
}

// spec: specs/ap/merge.md#R18
#[test]
fn r18_the_printed_detail_is_the_clamped_detail_that_is_stored() {
    let long = ["a".repeat(60), "b".repeat(60)];
    // Landed after a rerun.
    {
        let repo = BareRepo::new("r18-clamp-landed");
        let (mut bed, m, _) = rerun_bed(
            &repo,
            29,
            &[
                vec![rust_run(10, "completed", json!("failure"))],
                vec![
                    rust_run(10, "completed", json!("failure")),
                    rust_run(11, "completed", json!("success")),
                ],
            ],
        );
        bed.failed_jobs = long.to_vec();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 0, "{}", out.value);
        let stored = bed.store.merges[&m]["detail"].as_str().unwrap().to_owned();
        assert_eq!(stored.len(), 100, "{stored}");
        assert_eq!(out.value["merges"][0]["detail"], json!(stored));
    }
    // Closed check_failed after the second failure.
    {
        let repo = BareRepo::new("r18-clamp-failed");
        let (mut bed, m, _) = rerun_bed(
            &repo,
            30,
            &[
                vec![rust_run(10, "completed", json!("failure"))],
                vec![
                    rust_run(10, "completed", json!("failure")),
                    rust_run(11, "completed", json!("failure")),
                ],
            ],
        );
        bed.failed_jobs = long.to_vec();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        let stored = bed.store.merges[&m]["detail"].as_str().unwrap().to_owned();
        assert_eq!(stored.len(), 100, "{stored}");
        assert_eq!(out.value["merges"][0]["detail"], json!(stored));
    }
}

// spec: specs/ap/merge.md#R8
#[test]
fn r8_revoked_review_and_hold_during_check_refuse_permit_without_landing() {
    // Case 1: review revoked while check is running -> permit_landing refuses -> review_missing.
    let repo = BareRepo::new("r8-rev");
    let base = repo.tip("main");
    let head = repo.commit_from("main", "feat/r8a", "a.txt", "pr a\n", "pr a");
    let tip = repo.commit_on("main", "b.txt", "main b\n", "main b");

    let mut bed = Bed::new(&repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
    bed.add_pr(8, "feat/r8a", &head, &base);
    bed.add_accept_review("rev-8", 8, &head);
    bed.set_commit_check_success();
    bed.on_check_poll = Some(Box::new(|st| {
        st.reviews.get_mut("rev-8").unwrap()["status"] = json!("revoked");
    }));
    let m = bed.req(&req_body(8, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 11, "{}", out.value);
    assert_eq!(bed.store.merges[&m]["outcome"], "review_missing");
    assert_eq!(repo.tip("main"), tip, "nothing landed");
    assert!(!repo.has_branch(&format!("train/{m}")));

    // Case 2: hold set on trunk while check is running -> permit_landing refuses -> held.
    let repo2 = BareRepo::new("r8-hold");
    let base2 = repo2.tip("main");
    let head2 = repo2.commit_from("main", "feat/r8b", "a.txt", "pr a2\n", "pr a2");
    let tip2 = repo2.commit_on("main", "b.txt", "main b2\n", "main b2");

    let mut bed2 = Bed::new(&repo2);
    bed2.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip2);
    bed2.add_pr(9, "feat/r8b", &head2, &base2);
    bed2.add_accept_review("rev-9", 9, &head2);
    bed2.set_commit_check_success();
    bed2.on_check_poll = Some(Box::new(|st| {
        st.holds.insert(
            "hold-1".to_owned(),
            json!({
                "status": "active",
                "subject": FakeStore::obj_id("trunk", TRUNK_KEY),
            }),
        );
    }));
    let m2 = bed2.req(&req_body(9, &head2)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    let out2 = bed2.run_all().unwrap();
    assert_eq!(out2.exit, 11, "{}", out2.value);
    assert_eq!(bed2.store.merges[&m2]["outcome"], "held");
    assert_eq!(repo2.tip("main"), tip2, "nothing landed");
    assert!(!repo2.has_branch(&format!("train/{m2}")));
}

// spec: specs/ap/merge.md#R9
#[test]
fn r9_base_resync_and_gh013_refusals_and_bypass_warning() {
    // (a) Stale base_sha -> PATCH -> synced on 2nd read -> pushed & landed.
    {
        let repo = BareRepo::new("r9-stale");
        let base = repo.tip("main");
        let head = repo.commit_from("main", "feat/s1", "a.txt", "s1\n", "s1");
        let tip = repo.commit_on("main", "b.txt", "main s1\n", "main s1");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(11, "feat/s1", &head, &base);
        // PATCH leaves stale once, then synced on 2nd read (5s pause).
        bed.prs.get_mut(&11).unwrap().patch_syncs_to = None;
        bed.prs.get_mut(&11).unwrap().base_shas =
            VecDeque::from([base.clone(), base.clone(), tip.clone()]);
        bed.add_accept_review("rev-11", 11, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(11, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 0, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "landed");
        assert!(bed.gh_calls.iter().any(|c| c.contains(&"PATCH".to_owned())));
        assert!(bed.clock >= Duration::from_secs(5));
    }

    // (b) Base never synced -> failed, base_not_synced, NO push to main.
    {
        let repo = BareRepo::new("r9-nosync");
        let base = repo.tip("main");
        let head = repo.commit_from("main", "feat/s2", "a.txt", "s2\n", "s2");
        let tip = repo.commit_on("main", "b.txt", "main s2\n", "main s2");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(12, "feat/s2", &head, &base);
        bed.prs.get_mut(&12).unwrap().patch_syncs_to = None;
        bed.add_accept_review("rev-12", 12, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(12, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "failed");
        assert_eq!(bed.store.merges[&m]["detail"], "base_not_synced");
        assert!(
            !bed.git_pushes
                .iter()
                .any(|p| p.iter().any(|a| a.ends_with(":refs/heads/main"))),
            "nothing pushed to main when base_not_synced"
        );
    }

    // (c) GH013 pull_request once -> re-sync -> 2nd push accepted & landed.
    {
        let repo = BareRepo::new("r9-gh013-once");
        let head = repo.commit_from("main", "feat/s3", "a.txt", "s3\n", "s3");
        let tip = repo.commit_on("main", "b.txt", "main s3\n", "main s3");
        let flag = repo.root.join("once.flag");
        repo.install_pre_receive(&format!(
            "#!/bin/sh\nwhile read o n r; do\n  if [ \"$r\" = \"refs/heads/main\" ] && [ ! -f \"{}\" ]; then\n    touch \"{}\"\n    echo 'remote: error: GH013: Changes must be made through a pull request.' >&2\n    exit 1\n  fi\ndone\nexit 0\n",
            flag.display(),
            flag.display()
        ));
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(13, "feat/s3", &head, &tip);
        bed.prs.get_mut(&13).unwrap().patch_syncs_to = Some(tip.clone());
        bed.add_accept_review("rev-13", 13, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(13, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 0, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "landed");
        assert!(bed.gh_calls.iter().any(|c| c.contains(&"PATCH".to_owned())));
    }

    // (d) GH013 pull_request twice -> failed, pull_request_rule + lead-review failure.
    {
        let repo = BareRepo::new("r9-gh013-twice");
        let head = repo.commit_from("main", "feat/s4", "a.txt", "s4\n", "s4");
        let tip = repo.commit_on("main", "b.txt", "main s4\n", "main s4");
        repo.install_pre_receive(
            "#!/bin/sh\nwhile read o n r; do\n  if [ \"$r\" = \"refs/heads/main\" ]; then\n    echo 'remote: error: GH013: Changes must be made through a pull request.' >&2\n    exit 1\n  fi\ndone\nexit 0\n",
        );
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(14, "feat/s4", &head, &tip);
        bed.prs.get_mut(&14).unwrap().patch_syncs_to = Some(tip.clone());
        bed.add_accept_review("rev-14", 14, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(14, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "failed");
        assert_eq!(bed.store.merges[&m]["detail"], "pull_request_rule");
        let cand = bed.store.merges[&m]["candidate"].as_str().unwrap();
        assert!(
            bed.status_posts
                .iter()
                .any(|(sha, st, _)| sha == cand && st == "failure"),
            "must post lead-review failure on candidate: {:?}",
            bed.status_posts
        );
    }

    // (e) GH013 carrying BOTH pull_request AND required status checks -> check_failed wins (no PATCH).
    {
        let repo = BareRepo::new("r9-gh013-both");
        let head = repo.commit_from("main", "feat/s5", "a.txt", "s5\n", "s5");
        let tip = repo.commit_on("main", "b.txt", "main s5\n", "main s5");
        repo.install_pre_receive(
            "#!/bin/sh\nwhile read o n r; do\n  if [ \"$r\" = \"refs/heads/main\" ]; then\n    echo 'remote: error: GH013: Changes must be made through a pull request. 2 of 2 required status checks are expected.' >&2\n    exit 1\n  fi\ndone\nexit 0\n",
        );
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(15, "feat/s5", &head, &tip);
        bed.add_accept_review("rev-15", 15, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(15, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "check_failed");
        assert!(!bed.gh_calls.iter().any(|c| c.contains(&"PATCH".to_owned())));
        let cand = bed.store.merges[&m]["candidate"].as_str().unwrap();
        assert!(
            bed.status_posts
                .iter()
                .any(|(sha, st, _)| sha == cand && st == "failure")
        );
    }

    // (f) Non-fast-forward rejection -> base_moved + lead-review failure.
    {
        let repo = BareRepo::new("r9-nonff");
        let head = repo.commit_from("main", "feat/s6", "a.txt", "s6\n", "s6");
        let tip = repo.commit_on("main", "b.txt", "main s6\n", "main s6");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(16, "feat/s6", &head, &tip);
        bed.add_accept_review("rev-16", 16, &head);
        bed.set_commit_check_success();
        // Move main right during check poll so the push gets a real Git non-fast-forward rejection!
        let work_dir = repo.work.clone();
        bed.on_check_poll = Some(Box::new(move |_| {
            BareRepo::git(&work_dir, &["checkout", "--quiet", "main"]);
            fs::write(work_dir.join("b.txt"), "raced main\n").unwrap();
            BareRepo::git(&work_dir, &["add", "b.txt"]);
            BareRepo::git(&work_dir, &["commit", "--quiet", "-m", "raced"]);
            BareRepo::git(&work_dir, &["push", "--quiet", "origin", "main"]);
        }));
        let m = bed.req(&req_body(16, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "base_moved");
        let cand = bed.store.merges[&m]["candidate"].as_str().unwrap();
        assert!(
            bed.status_posts
                .iter()
                .any(|(sha, st, _)| sha == cand && st == "failure")
        );
    }

    // (g) Push output carries "Bypassed rule violations" -> opens incident finding & lands.
    {
        let repo = BareRepo::new("r9-bypass");
        let head = repo.commit_from("main", "feat/s7", "a.txt", "s7\n", "s7");
        let tip = repo.commit_on("main", "b.txt", "main s7\n", "main s7");
        repo.install_pre_receive(
            "#!/bin/sh\nwhile read o n r; do\n  if [ \"$r\" = \"refs/heads/main\" ]; then\n    echo 'remote: Bypassed rule violations for refs/heads/main: pull_request' >&2\n  fi\ndone\nexit 0\n",
        );
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(17, "feat/s7", &head, &tip);
        bed.add_accept_review("rev-17", 17, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(17, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 0, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "landed");
        assert!(
            bed.store.findings.values().any(|f| f["kind"] == "incident"
                && f["summary"]
                    .as_str()
                    .unwrap()
                    .contains("Bypassed rule violations")),
            "expected incident finding for bypass warning: {:?}",
            bed.store.findings
        );
    }
}

// spec: specs/ap/merge.md#R10
#[test]
fn r10_extra_commit_syncs_trunk_merge_unit_refusal_opens_finding_and_deliver_starts() {
    let repo = BareRepo::new("r10");
    let head = repo.commit_from("main", "feat/r10", "a.txt", "r10\n", "r10");
    let tip = repo.commit_on("main", "b.txt", "main r10\n", "main r10");

    let mut bed = Bed::new(&repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
    bed.store.units.insert(
        "u-10".to_owned(),
        json!({"state": "accepted", "head": head, "class": "plain", "repository": REPO}),
    );
    bed.add_pr(20, "feat/r10", &head, &tip);
    bed.add_accept_review("rev-20", 20, &head);
    bed.set_commit_check_success();
    // Another commit lands right after our candidate before R10 reads back.
    bed.land_extra_after_push = Some(("b.txt", "after ours\n", "later commit"));
    // `merge_unit` refused after landing (first validate succeeds, apply fails -> use a hook or check).
    let mut r = req_body(20, &head);
    r["unit"] = json!("u-10");
    let m = bed.req(&r).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    // Refuse `merge_unit` only after `permit_landing` (we trigger it via unit state change during check?
    // No, validate runs in R8 before permit, so let's make `merge_unit` succeed here first, then test
    // `merge_unit` refusal on a second test below!).
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(bed.store.merges[&m]["outcome"], "landed");
    let expected_cand = bed.store.merges[&m]["candidate"].as_str().unwrap();
    assert_eq!(bed.store.merges[&m]["merged_commit"], expected_cand);
    // Trunk tip was synced to the commit that landed AFTER ours!
    let final_tip = repo.tip("main");
    assert_ne!(final_tip, expected_cand);
    assert_eq!(bed.store.trunks[TRUNK_KEY]["tip"], final_tip);
    assert!(bed.store.trunks[TRUNK_KEY]["active_merge"].is_null());
    assert_eq!(bed.store.units["u-10"]["state"], "merged");
    assert!(bed.systemctl_calls.contains(&vec![
        "start".into(),
        "--no-block".into(),
        "ap-deliver.service".into()
    ]));
    assert!(!repo.has_branch(&format!("train/{m}")));

    // Requesting the same head again after it landed -> `already_landed`.
    let err = bed.req(&req_body(20, &head)).unwrap_err();
    assert_eq!(err.code, "already_landed");

    // Second test: `merge_unit` refused after landing opens incident finding while trunk stays free!
    let repo2 = BareRepo::new("r10-unit-ref");
    let h2 = repo2.commit_from("main", "feat/r10b", "a.txt", "r10b\n", "r10b");
    let tip2 = repo2.commit_on("main", "b.txt", "main r10b\n", "main r10b");
    let mut bed2 = Bed::new(&repo2);
    bed2.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip2);
    bed2.store.units.insert(
        "u-10b".to_owned(),
        json!({"state": "accepted", "head": h2, "class": "plain", "repository": REPO}),
    );
    bed2.add_pr(21, "feat/r10b", &h2, &tip2);
    bed2.add_accept_review("rev-21", 21, &h2);
    bed2.set_commit_check_success();
    // Pre-start and pre-permit the merge, land it on origin, and set force_merge_unit_refusal so R10
    // closes landed and hits the `merge_unit` refusal!
    let built = match merge::build_candidate(
        &mut Host,
        repo2.work.to_str().unwrap(),
        &CandidateSpec {
            repository: REPO,
            pull_request: 21,
            head_branch: "feat/r10b",
            merge_key: "mrg-land",
            tip: &tip2,
            head: &h2,
        },
    )
    .unwrap()
    {
        CandidateBuild::Built(b) => b,
        CandidateBuild::Conflict => panic!("unexpected conflict"),
    };
    BareRepo::git(
        &repo2.work,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("{}:refs/heads/main", built.candidate),
        ],
    );
    bed2.store.merges.insert(
        "mrg-land".to_owned(),
        json!({
            "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
            "repository": REPO,
            "pull_request": 21,
            "head": h2,
            "review": FakeStore::obj_id("review", "rev-21"),
            "head_branch": "feat/r10b",
            "unit": FakeStore::obj_id("unit", "u-10b"),
            "requested_by": "sess-lead",
            "status": "started",
            "mode": "machine_merge",
            "base": tip2,
            "candidate": built.candidate,
            "candidate_tree": built.candidate_tree,
            "queued_at": "2026-12-10T00:00:00Z",
            "started_at": "2026-12-10T00:00:05Z",
            "permitted_at": "2026-12-10T00:01:00Z",
            "outcome": "pending",
        }),
    );
    bed2.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
        FakeStore::obj_id("merge", "mrg-land");
    bed2.store.force_merge_unit_refusal = Some("held".to_owned());

    let out2 = bed2.run_all().unwrap();
    assert_eq!(out2.exit, 0, "{}", out2.value);
    assert_eq!(bed2.store.merges["mrg-land"]["outcome"], "landed");
    assert!(bed2.store.trunks[TRUNK_KEY]["active_merge"].is_null());
    assert!(
        bed2.store
            .findings
            .values()
            .any(|f| f["kind"] == "incident"
                && f["summary"].as_str().unwrap().contains("merge_unit")),
        "expected incident finding when merge_unit refused: {:?}",
        bed2.store.findings
    );
}

// spec: specs/ap/merge.md#R11
#[test]
fn r11_crash_walk_covers_every_restart_point() {
    // 1. Killed after start_merge (before train push) -> resumes, pushes train branch, lands.
    {
        let repo = BareRepo::new("r11-after-start");
        let head = repo.commit_from("main", "feat/c1", "a.txt", "c1\n", "c1");
        let tip = repo.commit_on("main", "b.txt", "m1\n", "m1");
        let built = match merge::build_candidate(
            &mut Host,
            repo.work.to_str().unwrap(),
            &CandidateSpec {
                repository: REPO,
                pull_request: 31,
                head_branch: "feat/c1",
                merge_key: "mrg-c1",
                tip: &tip,
                head: &head,
            },
        )
        .unwrap()
        {
            CandidateBuild::Built(b) => b,
            CandidateBuild::Conflict => panic!(),
        };
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
            FakeStore::obj_id("merge", "mrg-c1");
        bed.add_pr(31, "feat/c1", &head, &tip);
        bed.add_accept_review("rev-31", 31, &head);
        bed.set_commit_check_success();
        bed.store.merges.insert(
            "mrg-c1".to_owned(),
            json!({
                "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
                "repository": REPO,
                "pull_request": 31,
                "head": head,
                "review": FakeStore::obj_id("review", "rev-31"),
                "head_branch": "feat/c1",
                "requested_by": "sess-lead",
                "status": "started",
                "mode": "machine_merge",
                "base": tip,
                "candidate": built.candidate,
                "candidate_tree": built.candidate_tree,
                "queued_at": "2026-12-10T00:00:00Z",
                "started_at": "2026-12-10T00:00:05Z",
                "outcome": "pending",
            }),
        );
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 0, "{}", out.value);
        assert_eq!(bed.store.merges["mrg-c1"]["outcome"], "landed");
        assert!(!repo.has_branch("train/mrg-c1"));
    }

    // 2. Killed after candidate push to train branch -> does NOT re-push train branch, lands.
    {
        let repo = BareRepo::new("r11-after-push");
        let head = repo.commit_from("main", "feat/c2", "a.txt", "c2\n", "c2");
        let tip = repo.commit_on("main", "b.txt", "m2\n", "m2");
        let built = match merge::build_candidate(
            &mut Host,
            repo.work.to_str().unwrap(),
            &CandidateSpec {
                repository: REPO,
                pull_request: 32,
                head_branch: "feat/c2",
                merge_key: "mrg-c2",
                tip: &tip,
                head: &head,
            },
        )
        .unwrap()
        {
            CandidateBuild::Built(b) => b,
            CandidateBuild::Conflict => panic!(),
        };
        BareRepo::git(
            &repo.work,
            &[
                "push",
                "--quiet",
                "origin",
                &format!("{}:refs/heads/train/mrg-c2", built.candidate),
            ],
        );
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
            FakeStore::obj_id("merge", "mrg-c2");
        bed.add_pr(32, "feat/c2", &head, &tip);
        bed.add_accept_review("rev-32", 32, &head);
        bed.set_commit_check_success();
        bed.store.merges.insert(
            "mrg-c2".to_owned(),
            json!({
                "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
                "repository": REPO,
                "pull_request": 32,
                "head": head,
                "review": FakeStore::obj_id("review", "rev-32"),
                "head_branch": "feat/c2",
                "requested_by": "sess-lead",
                "status": "started",
                "mode": "machine_merge",
                "base": tip,
                "candidate": built.candidate,
                "candidate_tree": built.candidate_tree,
                "queued_at": "2026-12-10T00:00:00Z",
                "started_at": "2026-12-10T00:00:05Z",
                "outcome": "pending",
            }),
        );
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 0, "{}", out.value);
        assert_eq!(bed.store.merges["mrg-c2"]["outcome"], "landed");
        assert!(
            !bed.git_pushes.iter().any(|p| p
                .iter()
                .any(|a| a.starts_with(&format!("{}:refs/heads/train/", built.candidate)))),
            "must not re-push train branch when already at candidate: {:?}",
            bed.git_pushes
        );
    }

    // 3. Killed after permit_landing + lead-review success post, before landing, then review revoked:
    //    restarted worker closes `review_missing` AND posts `lead-review` `failure` on status commit.
    {
        let repo = BareRepo::new("r11-after-post");
        let head = repo.commit_from("main", "feat/c3", "a.txt", "c3\n", "c3");
        let tip = repo.commit_on("main", "b.txt", "m3\n", "m3");
        let built = match merge::build_candidate(
            &mut Host,
            repo.work.to_str().unwrap(),
            &CandidateSpec {
                repository: REPO,
                pull_request: 33,
                head_branch: "feat/c3",
                merge_key: "mrg-c3",
                tip: &tip,
                head: &head,
            },
        )
        .unwrap()
        {
            CandidateBuild::Built(b) => b,
            CandidateBuild::Conflict => panic!(),
        };
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
            FakeStore::obj_id("merge", "mrg-c3");
        bed.add_pr(33, "feat/c3", &head, &tip);
        bed.add_accept_review("rev-33", 33, &head);
        bed.store.reviews.get_mut("rev-33").unwrap()["status"] = json!("revoked");
        bed.set_commit_check_success();
        bed.store.merges.insert(
            "mrg-c3".to_owned(),
            json!({
                "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
                "repository": REPO,
                "pull_request": 33,
                "head": head,
                "review": FakeStore::obj_id("review", "rev-33"),
                "head_branch": "feat/c3",
                "requested_by": "sess-lead",
                "status": "started",
                "mode": "machine_merge",
                "base": tip,
                "candidate": built.candidate,
                "candidate_tree": built.candidate_tree,
                "queued_at": "2026-12-10T00:00:00Z",
                "started_at": "2026-12-10T00:00:05Z",
                "permitted_at": "2026-12-10T00:01:00Z",
                "outcome": "pending",
            }),
        );
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges["mrg-c3"]["outcome"], "review_missing");
        assert!(
            bed.status_posts
                .iter()
                .any(|(sha, st, _)| sha == &built.candidate && st == "failure"),
            "permitted merge closed without landing must post lead-review failure: {:?}",
            bed.status_posts
        );
    }

    // 4. PR merged outside the train BEFORE permit -> base_moved + sync_trunk + incident finding,
    //    NEVER closed landed!
    {
        let repo = BareRepo::new("r11-ext");
        let head = repo.commit_from("main", "feat/c4", "a.txt", "c4\n", "c4");
        let tip = repo.commit_on("main", "b.txt", "m4\n", "m4");
        let built = match merge::build_candidate(
            &mut Host,
            repo.work.to_str().unwrap(),
            &CandidateSpec {
                repository: REPO,
                pull_request: 34,
                head_branch: "feat/c4",
                merge_key: "mrg-c4",
                tip: &tip,
                head: &head,
            },
        )
        .unwrap()
        {
            CandidateBuild::Built(b) => b,
            CandidateBuild::Conflict => panic!(),
        };
        // Someone merged feat/c4 into main outside the train!
        let ext_tip = repo.merge_branch_into("main", "feat/c4", "merged outside train");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
            FakeStore::obj_id("merge", "mrg-c4");
        bed.add_pr(34, "feat/c4", &head, &tip);
        bed.add_accept_review("rev-34", 34, &head);
        bed.store.merges.insert(
            "mrg-c4".to_owned(),
            json!({
                "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
                "repository": REPO,
                "pull_request": 34,
                "head": head,
                "review": FakeStore::obj_id("review", "rev-34"),
                "head_branch": "feat/c4",
                "requested_by": "sess-lead",
                "status": "started",
                "mode": "machine_merge",
                "base": tip,
                "candidate": built.candidate,
                "candidate_tree": built.candidate_tree,
                "queued_at": "2026-12-10T00:00:00Z",
                "started_at": "2026-12-10T00:00:05Z",
                "outcome": "pending",
            }),
        );
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges["mrg-c4"]["outcome"], "base_moved");
        assert_eq!(bed.store.trunks[TRUNK_KEY]["tip"], ext_tip);
        assert!(bed.store.trunks[TRUNK_KEY]["active_merge"].is_null());
        assert!(!bed.store.findings.is_empty());
    }

    // 5. Restart builds another candidate than recorded -> closes `failed`.
    {
        let repo = BareRepo::new("r11-diff-cand");
        let head = repo.commit_from("main", "feat/c5", "a.txt", "c5\n", "c5");
        let tip = repo.commit_on("main", "b.txt", "m5\n", "m5");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
            FakeStore::obj_id("merge", "mrg-c5");
        bed.add_pr(35, "feat/c5", &head, &tip);
        bed.add_accept_review("rev-35", 35, &head);
        bed.store.merges.insert(
            "mrg-c5".to_owned(),
            json!({
                "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
                "repository": REPO,
                "pull_request": 35,
                "head": head,
                "review": FakeStore::obj_id("review", "rev-35"),
                "head_branch": "feat/c5",
                "requested_by": "sess-lead",
                "status": "started",
                "mode": "machine_merge",
                "base": tip,
                "candidate": "f".repeat(40),
                "candidate_tree": "e".repeat(40),
                "queued_at": "2026-12-10T00:00:00Z",
                "started_at": "2026-12-10T00:00:05Z",
                "outcome": "pending",
            }),
        );
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges["mrg-c5"]["outcome"], "failed");
        assert_eq!(bed.store.merges["mrg-c5"]["detail"], "candidate_differs");
    }

    // 6. Started merge older than merge.check_minutes with base as tip -> closes `failed`.
    {
        let repo = BareRepo::new("r11-expired");
        let head = repo.commit_from("main", "feat/c6", "a.txt", "c6\n", "c6");
        let tip = repo.commit_on("main", "b.txt", "m6\n", "m6");
        let built = match merge::build_candidate(
            &mut Host,
            repo.work.to_str().unwrap(),
            &CandidateSpec {
                repository: REPO,
                pull_request: 36,
                head_branch: "feat/c6",
                merge_key: "mrg-c6",
                tip: &tip,
                head: &head,
            },
        )
        .unwrap()
        {
            CandidateBuild::Built(b) => b,
            CandidateBuild::Conflict => panic!(),
        };
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
            FakeStore::obj_id("merge", "mrg-c6");
        bed.add_pr(36, "feat/c6", &head, &tip);
        bed.add_accept_review("rev-36", 36, &head);
        bed.store.merges.insert(
            "mrg-c6".to_owned(),
            json!({
                "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
                "repository": REPO,
                "pull_request": 36,
                "head": head,
                "review": FakeStore::obj_id("review", "rev-36"),
                "head_branch": "feat/c6",
                "requested_by": "sess-lead",
                "status": "started",
                "mode": "machine_merge",
                "base": tip,
                "candidate": built.candidate,
                "candidate_tree": built.candidate_tree,
                "queued_at": "2026-12-09T20:00:00Z",
                "started_at": "2026-12-09T20:00:05Z",
                "outcome": "pending",
            }),
        );
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges["mrg-c6"]["outcome"], "failed");
        assert_eq!(bed.store.merges["mrg-c6"]["detail"], "check_time");
    }
}

// spec: specs/ap/merge.md#R12
#[test]
fn r12_status_lists_queue_waited_seconds_and_holding_criterion_without_writes() {
    let repo = BareRepo::new("r12");
    let base = repo.tip("main");
    let head = repo.commit_on("feat/r12", "a.txt", "r12\n", "r12");
    let mut bed = Bed::new(&repo);
    bed.add_pr(40, "feat/r12", &head, &base);
    bed.add_accept_review("rev-40", 40, &head);
    let m = bed.req(&req_body(40, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    bed.clock += Duration::from_secs(125);
    bed.store.holds.insert(
        "h-trunk".to_owned(),
        json!({"status": "active", "subject": FakeStore::obj_id("trunk", TRUNK_KEY)}),
    );
    let actions_before = bed.store.applied_actions.len();

    let st = bed.status(false).unwrap();
    assert_eq!(st.exit, 0);
    assert_eq!(
        bed.store.applied_actions.len(),
        actions_before,
        "status writes nothing"
    );
    let q = st.value["queue"].as_array().unwrap();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0]["trunk"], TRUNK_KEY);
    assert_eq!(q[0]["merge"], m);
    assert_eq!(q[0]["pull_request"], 40);
    assert_eq!(q[0]["status"], "queued");
    assert_eq!(q[0]["waited_seconds"], 125);
    assert_eq!(q[0]["waits_on"], "held");

    let st_text = bed.status(true).unwrap();
    let txt = st_text.text.unwrap();
    assert!(txt.contains("o/r:main #40"), "{txt}");
    assert!(txt.contains("waits_on=held"), "{txt}");
}

/// Puts a merge into the fake store; times are seconds after the bed's wall base.
#[allow(
    clippy::too_many_arguments,
    reason = "one fixture row of the fake store"
)]
fn put_merge(
    bed: &mut Bed<'_>,
    key: &str,
    pr: u64,
    head: &str,
    status: &str,
    outcome: &str,
    queued: u64,
    closed: Option<u64>,
) {
    let at = |o: u64| format_utc(bed.wall_base_secs + o);
    let mut m = json!({
        "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
        "repository": REPO,
        "pull_request": pr,
        "head": head,
        "status": status,
        "outcome": outcome,
        "queued_at": at(queued),
    });
    if let Some(c) = closed {
        m["closed_at"] = json!(at(c));
    }
    bed.store.merges.insert(key.to_owned(), m);
}

// spec: specs/ap/merge.md#R19
#[test]
fn r19_status_lists_needs_approval_until_a_later_merge_of_the_head_follows() {
    let repo = BareRepo::new("r19");
    let mut bed = Bed::new(&repo);
    bed.clock = Duration::from_secs(100_000);
    let (h7, h8, h9) = ("7".repeat(40), "8".repeat(40), "9".repeat(40));

    // Only a merge that waits for the Lead: the queue is not empty.
    put_merge(
        &mut bed,
        "m-na7",
        7,
        &h7,
        "closed",
        "needs_approval",
        99_000,
        Some(99_300),
    );
    let st = bed.status(false).unwrap();
    let q = st.value["queue"].as_array().unwrap();
    assert_eq!(q.len(), 1, "{}", st.value);
    assert_eq!(q[0]["merge"], "m-na7");
    assert_eq!(q[0]["trunk"], TRUNK_KEY);
    assert_eq!(q[0]["pull_request"], 7);
    assert_eq!(q[0]["status"], "needs_approval");
    assert_eq!(q[0]["waits_on"], "lead_approve");
    assert_eq!(q[0]["waited_seconds"], 700);
    let txt = bed.status(true).unwrap().text.unwrap();
    assert_ne!(txt, "merge queue: empty\n");
    assert!(txt.contains("o/r:main #7 m-na7 needs_approval"), "{txt}");
    assert!(txt.contains("waits_on=lead_approve"), "{txt}");

    // An earlier merge of the same head does not follow; an approved one (a later merge of the
    // same head) and one closed more than 24 hours ago are not listed.
    put_merge(
        &mut bed,
        "m-w7",
        7,
        &h7,
        "closed",
        "withdrawn",
        98_000,
        Some(98_100),
    );
    put_merge(
        &mut bed,
        "m-na8",
        8,
        &h8,
        "closed",
        "needs_approval",
        99_000,
        Some(99_400),
    );
    put_merge(&mut bed, "m-ap8", 8, &h8, "queued", "pending", 99_500, None);
    put_merge(
        &mut bed,
        "m-old9",
        9,
        &h9,
        "closed",
        "needs_approval",
        500,
        Some(1_000),
    );
    let st = bed.status(false).unwrap();
    let rows: Vec<(String, String)> = st.value["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["merge"].as_str().unwrap().to_owned(),
                r["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("m-ap8".to_owned(), "queued".to_owned()),
            ("m-na7".to_owned(), "needs_approval".to_owned()),
        ],
        "{}",
        st.value
    );
}

// spec: specs/ap/merge.md#R20
#[test]
fn r20_status_health_counts_outcomes_and_p95_of_the_last_24_hours() {
    let repo = BareRepo::new("r20");
    let mut bed = Bed::new(&repo);
    bed.clock = Duration::from_secs(100_000);

    // No closed merge: counts are zero, p95 is null and the text is the empty queue alone.
    let st = bed.status(false).unwrap();
    let h = &st.value["trunks"][0]["health"];
    assert_eq!(
        (h["closed"].clone(), h["landed"].clone()),
        (json!(0), json!(0))
    );
    assert!(h["p95_seconds"].is_null(), "{h}");
    assert_eq!(
        bed.status(true).unwrap().text.unwrap(),
        "merge queue: empty\n"
    );

    // 20 landed (10 s to 200 s), one of each other outcome (5 s to 9 s) and one landed merge
    // closed before the window.
    for i in 1..=20_u64 {
        let head = format!("{i:040x}");
        let queued = 90_000 + i;
        put_merge(
            &mut bed,
            &format!("m-l{i}"),
            100 + i,
            &head,
            "closed",
            "landed",
            queued,
            Some(queued + 10 * i),
        );
    }
    for (i, outcome) in [
        "failed",
        "check_failed",
        "withdrawn",
        "needs_approval",
        "conflict",
    ]
    .iter()
    .enumerate()
    {
        let head = format!("{:040x}", 1_000 + i);
        let queued = 91_000 + i as u64;
        put_merge(
            &mut bed,
            &format!("m-o{i}"),
            200 + i as u64,
            &head,
            "closed",
            outcome,
            queued,
            Some(queued + 5 + i as u64),
        );
    }
    put_merge(
        &mut bed,
        "m-old",
        300,
        &"a".repeat(40),
        "closed",
        "landed",
        100,
        Some(2_000),
    );

    let st = bed.status(false).unwrap();
    let h = &st.value["trunks"][0]["health"];
    assert_eq!(h["window_seconds"], 86_400);
    assert_eq!(h["closed"], 25);
    assert_eq!(h["landed"], 20);
    assert_eq!(h["failed"], 2);
    assert_eq!(h["p95_seconds"], 190);
    for (outcome, n) in [
        ("landed", 20),
        ("failed", 1),
        ("check_failed", 1),
        ("withdrawn", 1),
        ("needs_approval", 1),
        ("conflict", 1),
        ("held", 0),
        ("base_moved", 0),
    ] {
        assert_eq!(h["outcomes"][outcome], n, "{outcome}: {h}");
    }
    let txt = bed.status(true).unwrap().text.unwrap();
    assert!(
        txt.ends_with("o/r:main 24h: 20 landed, 2/25 failed, p95 190s\n"),
        "{txt}"
    );
}

// spec: specs/ap/merge.md#R20
// spec: specs/ap/merge.md#R21
#[test]
fn r20_status_counts_the_refused_requests_of_the_last_24_hours_of_the_trunk() {
    let repo = BareRepo::new("r20-requests");
    let mut bed = Bed::new(&repo);
    bed.clock = Duration::from_secs(100_000);
    let now = bed.wall_base_secs + 100_000;
    let health =
        |bed: &mut Bed<'_>| bed.status(false).unwrap().value["trunks"][0]["health"].clone();

    // No ledger: unknown, not zero; the text line is not printed.
    let h = health(&mut bed);
    assert!(h["requests"].is_null(), "{h}");
    assert_eq!(
        bed.status(true).unwrap().text.unwrap(),
        "merge queue: empty\n"
    );

    // An empty ledger is known: zero.
    fs::write(&repo.requests_log, "").unwrap();
    assert_eq!(
        health(&mut bed)["requests"],
        json!({"queued": 0, "refused": {}})
    );

    let line = |secs: u64, repository: &str, outcome: &str| {
        json!({"at": format_utc(secs), "repository": repository, "outcome": outcome}).to_string()
    };
    let lines = [
        line(now - 10, REPO, "queued"),
        line(now - 20, REPO, "head_differs"),
        line(now - 30, REPO, "head_differs"),
        line(now - 40, REPO, "review_missing"),
        line(now - 86_000, REPO, "unresolved_review_threads"),
        // Older than the window, and of another repository: not counted.
        line(now - 86_401, REPO, "closed"),
        line(now - 10, "other/repo", "head_differs"),
        "not json".to_owned(),
        "{\"at\": 1}".to_owned(),
    ];
    fs::write(&repo.requests_log, lines.join("\n") + "\n").unwrap();
    assert_eq!(
        health(&mut bed)["requests"],
        json!({
            "queued": 1,
            "refused": {"head_differs": 2, "review_missing": 1, "unresolved_review_threads": 1},
        })
    );
    // No merge closed: the line is still printed, for the refusals.
    assert_eq!(
        bed.status(true).unwrap().text.unwrap(),
        "merge queue: empty\n\
         o/r:main 24h: 0 landed, 0/0 failed, p95 -s, 4 refused (head_differs 2, review_missing 1, unresolved_review_threads 1)\n"
    );

    // With a closed merge the refusals follow the line of R20.
    put_merge(
        &mut bed,
        "m-1",
        1,
        &"b".repeat(40),
        "closed",
        "landed",
        99_000,
        Some(99_010),
    );
    assert_eq!(
        bed.status(true).unwrap().text.unwrap(),
        "merge queue: empty\n\
         o/r:main 24h: 1 landed, 0/1 failed, p95 10s, 4 refused (head_differs 2, review_missing 1, unresolved_review_threads 1)\n"
    );
}

// spec: specs/ap/merge.md#R13
// spec: specs/ap/merge.md#R14
#[test]
fn r13_r14_withdraw_and_approve_guarded_overlap_without_bypass() {
    let repo = BareRepo::new("r13");
    let base = repo.tip("main");
    // Both PR and main edit `guarded.txt` on disjoint lines (clean merge, guarded overlap!).
    fs::write(
        repo.work.join("guarded.txt"),
        "line1\nline2\nline3\nline4\nline5\n",
    )
    .unwrap();
    BareRepo::git(&repo.work, &["add", "guarded.txt"]);
    BareRepo::git(&repo.work, &["commit", "--quiet", "-m", "5 lines"]);
    BareRepo::git(&repo.work, &["push", "--quiet", "origin", "main"]);
    let base2 = repo.tip("main");
    let head = repo.commit_from(
        "main",
        "feat/guard",
        "guarded.txt",
        "line1-pr\nline2\nline3\nline4\nline5\n",
        "pr edits line1",
    );
    let tip = repo.commit_on(
        "main",
        "guarded.txt",
        "line1\nline2\nline3\nline4\nline5-main\n",
        "main edits line5",
    );
    assert_ne!(base, base2);

    let mut bed = Bed::new(&repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
    bed.store.intents.insert(
        "int-1".to_owned(),
        json!({"status": "confirmed", "lead_session": "lead-sess-1"}),
    );
    bed.add_pr(50, "feat/guard", &head, &tip);
    bed.add_accept_review("rev-50", 50, &head);
    bed.set_commit_check_success();

    // 1. Withdraw test: non-requester dispatch is refused `not_the_requester`, requester succeeds.
    let mut r = req_body(50, &head);
    r["intent"] = json!("int-1");
    r["session"] = json!("requester-1");
    bed.env_role = Some("dispatch".to_owned());
    let m_wd = bed.req(&r).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        bed.withdraw(&json!({"merge": m_wd, "agent": "d", "session": "other-session"}))
            .unwrap_err()
            .code,
        "not_the_requester"
    );
    let wd = bed
        .withdraw(&json!({"merge": m_wd, "agent": "d", "session": "requester-1"}))
        .unwrap();
    assert_eq!(wd.exit, 0);
    assert_eq!(wd.value["outcome"], "withdrawn");

    // 2. Request again and run -> guarded overlap closes `needs_approval`.
    bed.env_role = None;
    let m_need = bed.req(&r).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let run1 = bed.run_all().unwrap();
    assert_eq!(run1.exit, 11, "{}", run1.value);
    assert_eq!(bed.store.merges[&m_need]["outcome"], "needs_approval");
    assert_eq!(bed.store.merges[&m_need]["overlap_files"], 1);
    assert_eq!(bed.store.merges[&m_need]["overlap_guarded"], true);

    // 3. Approve by wrong session -> `not_the_lead`.
    assert_eq!(
        bed.approve(&json!({
            "merge": m_need,
            "agent": "lead",
            "session": "wrong-sess",
            "reason": "reviewed overlap",
        }))
        .unwrap_err()
        .code,
        "not_the_lead"
    );

    // 4. Approve by intent's Lead -> re-queues with approved_by + approval_reason, then lands!
    let app = bed
        .approve(&json!({
            "merge": m_need,
            "agent": "lead",
            "session": "lead-sess-1",
            "reason": "disjoint lines in guarded.txt verified",
        }))
        .unwrap();
    assert_eq!(app.exit, 0);
    let m_ok = app.value["merge"].as_str().unwrap().to_owned();
    let run2 = bed.run_all().unwrap();
    assert_eq!(run2.exit, 0, "{}", run2.value);
    assert_eq!(bed.store.merges[&m_ok]["outcome"], "landed");

    // 5. Approve of a merge WITHOUT an intent requires role `lead` (Decision 7).
    let head2 = repo.commit_from(
        "main",
        "feat/guard2",
        "guarded.txt",
        "line1-pr2\nline2\nline3\nline4\nline5-main\n",
        "pr2",
    );
    let tip2 = repo.commit_on(
        "main",
        "guarded.txt",
        "line1-pr\nline2\nline3\nline4\nline5-main2\n",
        "main2",
    );
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip2);
    bed.add_pr(51, "feat/guard2", &head2, &tip2);
    bed.add_accept_review("rev-51", 51, &head2);
    let m_nointent = bed.req(&req_body(51, &head2)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    bed.run_all().unwrap();
    assert_eq!(bed.store.merges[&m_nointent]["outcome"], "needs_approval");
    bed.env_role = Some("dispatch".to_owned());
    assert_eq!(
        bed.approve(&json!({
            "merge": m_nointent,
            "agent": "d",
            "session": "s",
            "reason": "trying as dispatch",
        }))
        .unwrap_err()
        .code,
        "not_the_lead"
    );
    bed.env_role = Some("lead".to_owned());
    let ok_nointent = bed
        .approve(&json!({
            "merge": m_nointent,
            "agent": "lead",
            "session": "s",
            "reason": "approved as lead",
        }))
        .unwrap();
    assert_eq!(ok_nointent.exit, 0);

    // R14 invariant: no push ever passed `--force` / `-f`, and no gh call ever passed admin bypass.
    for push in &bed.git_pushes {
        assert!(
            !push
                .iter()
                .any(|a| a == "--force" || a == "-f" || a == "--force-with-lease")
        );
    }
    for gh in &bed.gh_calls {
        assert!(!gh.iter().any(|a| a.starts_with("--ad")));
    }
}

const DEPENDENCY_CHANGES: &str = "# Dependency changes\n\nbase: b\nhead: h\n\n## Cargo.lock\n\n- newcrate: (none) -> 0.1.0 NEW\n- serde: 1.0.1 -> 1.0.2\n\n## .github/workflows/ci.yml\n\n- actions/cache: (none) -> abc # v4 NEW\n- actions/checkout: 111 # v3 -> 222 # v4\n";

/// The prompt of a Dependabot review: its text and the section that records `path` and the digest of `file`.
fn dependabot_prompt(path: &Path, file: &str) -> String {
    use sha2::{Digest, Sha256};
    let sha: String = Sha256::digest(file.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!(
        "Review this head\n\n## Dependency changes\n\nPath: {}\nSHA-256: {sha}\n",
        path.display()
    )
}

/// A review of the bed that records `author_family` `dependabot`, with a `dependency-changes.md`
/// beside its prompt in a directory of its own, named by the prompt's section with its digest.
fn dependabot_review(bed: &mut Bed<'_>, repo: &BareRepo, key: &str, pr: u64, head: &str) {
    bed.add_accept_review(key, pr, head);
    let dir = repo.root.join(format!("task-{key}"));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("dependency-changes.md");
    fs::write(&file, DEPENDENCY_CHANGES).unwrap();
    fs::write(
        dir.join("prompt.md"),
        dependabot_prompt(&file, DEPENDENCY_CHANGES),
    )
    .unwrap();
    let review = bed.store.reviews.get_mut(key).unwrap();
    review["author_family"] = json!("dependabot");
    review["prompt"] = json!(dir.join("prompt.md").to_string_lossy());
}

// spec: specs/ap/merge.md#R24
// spec: specs/ap/merge.md#R13
#[test]
fn r23_a_dependabot_head_needs_one_approve_naming_every_new_package_then_lands() {
    let repo = BareRepo::new("r23");
    let head = repo.commit_from("main", "dependabot/cargo/x", "dep.txt", "bump\n", "bump");
    let tip = repo.tip("main");
    let mut bed = Bed::new(&repo);
    bed.store.intents.insert(
        "int-1".to_owned(),
        json!({"status": "confirmed", "lead_session": "lead-sess-1"}),
    );
    bed.add_pr(60, "dependabot/cargo/x", &head, &tip);
    dependabot_review(&mut bed, &repo, "rev-60", 60, &head);
    bed.set_commit_check_success();

    // The families differ, so the request is admitted; the train closes it `needs_approval`
    // with the detail `dependabot` before it builds a candidate or pushes anything.
    let mut r = req_body(60, &head);
    r["intent"] = json!("int-1");
    let m_need = bed.req(&r).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let run1 = bed.run_all().unwrap();
    assert_eq!(run1.exit, 11, "{}", run1.value);
    assert_eq!(bed.store.merges[&m_need]["status"], "closed");
    assert_eq!(bed.store.merges[&m_need]["outcome"], "needs_approval");
    assert_eq!(bed.store.merges[&m_need]["detail"], "dependabot");
    assert!(bed.git_pushes.is_empty(), "{:?}", bed.git_pushes);

    // An approve that leaves a NEW package or action unnamed is refused and applies nothing.
    let merges = bed.store.merges.len();
    for reason in [
        "reviewed",
        "newcrate is fine",
        "actions/cache is fine",
        "newcrate-extra and actions/cache@v4x",
        "newcrates and actions/cache.",
        "serde and actions/checkout, not the new ones",
    ] {
        let e = bed
            .approve(&json!({"merge": m_need, "agent": "lead", "session": "lead-sess-1", "reason": reason}))
            .unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str()),
            ("new_package_not_named", "reason"),
            "{reason}"
        );
        assert_eq!(bed.store.merges.len(), merges, "{reason}");
    }
    let e = bed
        .approve(&json!({"merge": m_need, "agent": "lead", "session": "lead-sess-1", "reason": "newcrate only"}))
        .unwrap_err();
    assert_eq!(e.detail, json!("actions/cache"));

    // The Lead's approve names both; the approved merge is built and lands.
    let app = bed
        .approve(&json!({
            "merge": m_need,
            "agent": "lead",
            "session": "lead-sess-1",
            "reason": "new: newcrate 0.1.0 and actions/cache (pinned abc); serde bump read",
        }))
        .unwrap();
    assert_eq!(app.exit, 0, "{}", app.value);
    let m_ok = app.value["merge"].as_str().unwrap().to_owned();
    let run2 = bed.run_all().unwrap();
    assert_eq!(run2.exit, 0, "{}", run2.value);
    assert_eq!(bed.store.merges[&m_ok]["outcome"], "landed");
    for push in &bed.git_pushes {
        assert!(!push.iter().any(|a| a == "--force" || a == "-f"));
    }
}

// spec: specs/ap/merge.md#R24
#[test]
fn r23_a_dependabot_file_that_differs_from_its_record_is_refused_and_other_reviews() {
    let repo = BareRepo::new("r23b");
    let tip = repo.tip("main");
    let mut bed = Bed::new(&repo);
    bed.env_role = Some("lead".to_owned());

    // The file cannot be read: the approve is refused `dependency_changes_differ`, nothing applied.
    let head1 = repo.commit_from("main", "dependabot/a", "a.txt", "a\n", "a");
    bed.add_pr(61, "dependabot/a", &head1, &tip);
    dependabot_review(&mut bed, &repo, "rev-61", 61, &head1);
    let dir = repo.root.join("task-rev-61");
    let file = dir.join("dependency-changes.md");
    fs::remove_file(&file).unwrap();
    bed.set_commit_check_success();
    let m1 = bed.req(&req_body(61, &head1)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    bed.run_all().unwrap();
    assert_eq!(bed.store.merges[&m1]["detail"], "dependabot");
    let approve = json!({"merge": m1, "agent": "lead", "session": "s", "reason": "newcrate and actions/cache"});
    let merges = bed.store.merges.len();
    let e = bed.approve(&approve).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str()),
        ("dependency_changes_differ", "reason")
    );
    assert_eq!(bed.store.merges.len(), merges);

    // Another digest is refused: the file is not the one the prompt's section records.
    fs::write(&file, DEPENDENCY_CHANGES.replace("0.1.0", "0.1.1")).unwrap();
    let e = bed.approve(&approve).unwrap_err();
    assert_eq!(e.code, "dependency_changes_differ");
    assert_eq!(e.detail, json!("sha256"));

    // Another path is refused: a file of the prompt's own directory is read only when recorded.
    let other = dir.join("elsewhere.md");
    fs::write(&other, DEPENDENCY_CHANGES).unwrap();
    fs::write(
        dir.join("prompt.md"),
        dependabot_prompt(&dir.join("gone.md"), DEPENDENCY_CHANGES),
    )
    .unwrap();
    fs::write(&file, DEPENDENCY_CHANGES).unwrap();
    let e = bed.approve(&approve).unwrap_err();
    assert_eq!(e.code, "dependency_changes_differ");
    assert_eq!(e.detail, json!("file"));
    // A prompt with no section records no file at all.
    fs::write(dir.join("prompt.md"), "Review this head\n").unwrap();
    let e = bed.approve(&approve).unwrap_err();
    assert_eq!(e.code, "dependency_changes_differ");
    assert_eq!(bed.store.merges.len(), merges);

    // A file that marks nothing NEW needs only the approve turn: any reason lands it.
    let plain = "# Dependency changes\n\n## Cargo.lock\n\n- serde: 1.0.1 -> 1.0.2\n";
    fs::write(&file, plain).unwrap();
    fs::write(dir.join("prompt.md"), dependabot_prompt(&file, plain)).unwrap();
    let app = bed
        .approve(&json!({"merge": m1, "agent": "lead", "session": "s", "reason": "bumps read"}))
        .unwrap();
    assert_eq!(app.exit, 0);
    let m1b = app.value["merge"].as_str().unwrap().to_owned();
    bed.run_all().unwrap();
    assert_eq!(bed.store.merges[&m1b]["outcome"], "landed");

    // A review of any other author family is as on base: the train builds it and lands it with
    // no approve turn, and `ap merge approve` of a guarded overlap needs no package named.
    let head2 = repo.commit_from("main", "feat/plain", "p.txt", "p\n", "p");
    let tip2 = repo.tip("main");
    bed.add_pr(62, "feat/plain", &head2, &tip2);
    bed.add_accept_review("rev-62", 62, &head2);
    bed.set_commit_check_success();
    let m2 = bed.req(&req_body(62, &head2)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    bed.run_all().unwrap();
    assert_eq!(bed.store.merges[&m2]["outcome"], "landed");
    assert!(
        bed.store.merges[&m2]
            .get("detail")
            .is_none_or(Value::is_null)
    );
}

// spec: specs/ap/merge.md#R1
// spec: specs/ap/merge.md#R5
// spec: specs/ap/merge.md#R8
// spec: specs/ap/merge.md#R11
#[test]
fn r1_r5_r8_r11_cli_exit_2_relevel_count_unit_validate_and_restart_after_landing() {
    // 1. CLI binary exits 2 with usage / invalid_input on malformed args or stdin.
    for args in [
        &[][..],
        &["merge"][..],
        &["merge", "bogus"][..],
        &["merge", "run", "--bad"][..],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err["error"]["code"], "usage");
    }

    // 2. Re-level count: PR branch merges main once -> `relevels == 1`.
    let repo = BareRepo::new("relevels");
    let _b0 = repo.tip("main");
    let _p1 = repo.commit_from("main", "feat/rel", "a.txt", "pr1\n", "pr1");
    let b1 = repo.commit_on("main", "b.txt", "main1\n", "main1");
    let head = repo.merge_branch_into("feat/rel", "main", "relevel from main");
    let mut bed = Bed::new(&repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(b1);
    bed.add_pr(60, "feat/rel", &head, &b1);
    bed.add_accept_review("rev-60", 60, &head);
    let m = bed.req(&req_body(60, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(bed.store.merges[&m]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m]["mode"], "up_to_date");
    assert_eq!(bed.store.merges[&m]["relevels"], 1);

    // 3. R8: `merge_unit` validation refusal closes without landing and never calls `permit_landing`.
    let repo2 = BareRepo::new("r8-val");
    let head2 = repo2.commit_from("main", "feat/uval", "a.txt", "uval\n", "uval");
    let tip2 = repo2.commit_on("main", "b.txt", "main uval\n", "main uval");
    let mut bed2 = Bed::new(&repo2);
    bed2.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip2);
    bed2.store.units.insert(
        "u-val".to_owned(),
        json!({"state": "accepted", "head": head2, "class": "plain", "repository": REPO}),
    );
    bed2.add_pr(61, "feat/uval", &head2, &tip2);
    bed2.add_accept_review("rev-61", 61, &head2);
    bed2.set_commit_check_success();
    bed2.store.force_merge_unit_refusal = Some("not_approved".to_owned());
    let mut r = req_body(61, &head2);
    r["unit"] = json!("u-val");
    let m2 = bed2.req(&r).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let out2 = bed2.run_all().unwrap();
    assert_eq!(out2.exit, 11, "{}", out2.value);
    assert_eq!(bed2.store.merges[&m2]["outcome"], "failed");
    assert_eq!(bed2.store.merges[&m2]["detail"], "not_approved");
    assert!(
        !bed2
            .store
            .applied_actions
            .iter()
            .any(|(a, _, _)| a == "permit_landing")
    );
    assert_eq!(repo2.tip("main"), tip2);

    // 4. R11: Restart after up_to_date landing before `close_merge` -> closes landed without
    //    calling `gh pr merge` again!
    let repo3 = BareRepo::new("r11-up2date-landed");
    let base3 = repo3.tip("main");
    let head3 = repo3.commit_from("main", "feat/u2d", "a.txt", "u2d\n", "u2d");
    let built3 = match merge::build_candidate(
        &mut Host,
        repo3.work.to_str().unwrap(),
        &CandidateSpec {
            repository: REPO,
            pull_request: 62,
            head_branch: "feat/u2d",
            merge_key: "mrg-u2d",
            tip: &base3,
            head: &head3,
        },
    )
    .unwrap()
    {
        CandidateBuild::Built(b) => b,
        CandidateBuild::Conflict => panic!(),
    };
    let landed3 =
        repo3.merge_branch_into("main", "feat/u2d", "Merge pull request #62 from o/feat/u2d");
    let mut bed3 = Bed::new(&repo3);
    bed3.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(base3);
    bed3.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
        FakeStore::obj_id("merge", "mrg-u2d");
    bed3.add_pr(62, "feat/u2d", &head3, &base3);
    bed3.add_accept_review("rev-62", 62, &head3);
    bed3.store.merges.insert(
        "mrg-u2d".to_owned(),
        json!({
            "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
            "repository": REPO,
            "pull_request": 62,
            "head": head3,
            "review": FakeStore::obj_id("review", "rev-62"),
            "head_branch": "feat/u2d",
            "requested_by": "sess-lead",
            "status": "started",
            "mode": "up_to_date",
            "base": base3,
            "candidate": built3.candidate,
            "candidate_tree": built3.candidate_tree,
            "queued_at": "2026-12-10T00:00:00Z",
            "started_at": "2026-12-10T00:00:05Z",
            "permitted_at": "2026-12-10T00:01:00Z",
            "outcome": "pending",
        }),
    );
    let out3 = bed3.run_all().unwrap();
    assert_eq!(out3.exit, 0, "{}", out3.value);
    assert_eq!(bed3.store.merges["mrg-u2d"]["outcome"], "landed");
    assert_eq!(bed3.store.merges["mrg-u2d"]["merged_commit"], landed3);
    assert!(
        !bed3
            .gh_calls
            .iter()
            .any(|c| c.starts_with(&["pr".into(), "merge".into()])),
        "must not repeat gh pr merge after reading landing on branch: {:?}",
        bed3.gh_calls
    );
}

// spec: specs/ap/merge.md#R3
// spec: specs/ap/deliver.md#R52
#[test]
fn r3_the_timer_and_its_service() {
    let service = include_str!("../../../deploy/ap-merge.service");
    let lines: Vec<&str> = service.lines().collect();
    for line in [
        "Type=oneshot",
        "ExecStart=/usr/local/bin/ap merge run",
        "SuccessExitStatus=10",
        "Environment=HOME=/root",
        "Environment=PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
        "Environment=ONT_ROLE=train",
        "NoNewPrivileges=yes",
        "ProtectKernelModules=yes",
        "ProtectKernelLogs=yes",
        "ProtectKernelTunables=yes",
        "ProtectControlGroups=yes",
        "ProtectHostname=yes",
        "LockPersonality=yes",
        "RestrictRealtime=yes",
        "RestrictSUIDSGID=yes",
        "SystemCallArchitectures=native",
        "ProtectSystem=full",
    ] {
        assert_eq!(
            lines.iter().filter(|l| **l == line).count(),
            1,
            "ap-merge.service: {line}"
        );
    }
    assert!(
        !lines.iter().any(|l| l.starts_with("TimeoutStartSec=")),
        "ap-merge.service must omit TimeoutStartSec"
    );

    let timer = include_str!("../../../deploy/ap-merge.timer");
    let tlines: Vec<&str> = timer.lines().collect();
    for line in [
        "OnBootSec=1min",
        "OnUnitInactiveSec=1min",
        "WantedBy=timers.target",
    ] {
        assert!(tlines.contains(&line), "ap-merge.timer: {line}");
    }

    let readme = include_str!("../../../deploy/README.md");
    for needle in [
        "declare_trunk",
        "set_hold",
        "lift_hold",
        "systemctl disable --now ap-merge.timer",
        "systemctl stop ap-merge.service",
        "ap merge request",
    ] {
        assert!(readme.contains(needle), "deploy/README.md missing {needle}");
    }
}

// spec: specs/ap/merge.md#R7
/// `up_to_date` reads the pull request's rollup as `ap gate` does: the draft run's SKIPPED `rust`
/// beside the ready run's SUCCESS `rust` (PR 588's shape) lands; a newer FAILURE does not.
#[test]
fn r7_up_to_date_judges_the_newest_run_of_the_required_check() {
    let run = |conclusion: &str, at: &str, n: u32| {
        json!({"__typename":"CheckRun","name":"rust","status":"COMPLETED","conclusion":conclusion,
            "startedAt":at,"isRequired":true,
            "checkSuite":{"workflowRun":{"event":"pull_request","url":format!("https://example.invalid/runs/{n}")}}})
    };
    for (newest, landed) in [("SUCCESS", true), ("FAILURE", false)] {
        let repo = BareRepo::new(&format!("r7-newest-{newest}"));
        let base = repo.tip("main");
        let head = repo.commit_on("feat/newest", "a.txt", "n\n", "newest");
        let mut bed = Bed::new(&repo);
        bed.add_pr(70, "feat/newest", &head, &base);
        bed.add_accept_review("rev-70", 70, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(70, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        // Queued green; the train then reads this list.
        bed.prs.get_mut(&70).unwrap().pr_checks = VecDeque::from([json!([
            run("SKIPPED", "2026-12-10T14:09:38Z", 1),
            run(newest, "2026-12-10T14:14:26Z", 2),
        ])]);
        let out = bed.run_all().unwrap();
        assert_eq!(bed.store.merges[&m]["mode"], "up_to_date", "{}", out.value);
        let outcome = &bed.store.merges[&m]["outcome"];
        assert_eq!(outcome == "landed", landed, "{newest}: {}", out.value);
    }
}

// spec: specs/ap/merge.md#R7
/// A SKIPPED `rust` run is no evidence: beside an older SUCCESS (newer or not) the head lands; with
/// no other run the merge waits to the bound and closes `check_failed` only by that timeout, never
/// lands.
#[test]
fn r7_up_to_date_takes_no_evidence_from_a_skipped_run() {
    let run = |conclusion: &str, at: &str, n: u32| {
        json!({"__typename":"CheckRun","name":"rust","status":"COMPLETED","conclusion":conclusion,
            "startedAt":at,"isRequired":true,
            "checkSuite":{"workflowRun":{"event":"pull_request","url":format!("https://example.invalid/runs/{n}")}}})
    };
    let cases = [
        (
            "success-then-skipped",
            vec![
                run("SUCCESS", "2026-12-10T14:09:38Z", 1),
                run("SKIPPED", "2026-12-10T14:14:26Z", 2),
            ],
            true,
        ),
        (
            "only-skipped",
            vec![
                run("SKIPPED", "2026-12-10T14:09:38Z", 1),
                run("SKIPPED", "2026-12-10T14:14:26Z", 2),
            ],
            false,
        ),
    ];
    for (label, rollup, landed) in cases {
        let repo = BareRepo::new(&format!("r7-skipped-{label}"));
        let base = repo.tip("main");
        let head = repo.commit_on("feat/skipped", "a.txt", "n\n", "skipped");
        let mut bed = Bed::new(&repo);
        bed.add_pr(71, "feat/skipped", &head, &base);
        bed.add_accept_review("rev-71", 71, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(71, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        // Queued green; the train then reads this list.
        bed.prs.get_mut(&71).unwrap().pr_checks = VecDeque::from([json!(rollup)]);
        let out = bed.run_all().unwrap();
        assert_eq!(bed.store.merges[&m]["mode"], "up_to_date", "{}", out.value);
        let outcome = &bed.store.merges[&m]["outcome"];
        assert_eq!(outcome == "landed", landed, "{label}: {}", out.value);
        if !landed {
            // Waited for to the bound, not failed at once.
            let merge = &bed.store.merges[&m];
            assert_eq!(merge["check_conclusion"], "timed_out", "{label}: {merge}");
            assert_eq!(merge["detail"], "check_time", "{label}: {merge}");
        }
    }
}

// spec: specs/ap/merge.md#R14
// spec: specs/ap/merge.md#R17
#[test]
fn r17_a_lease_ahead_on_the_units_wave_admits_only_its_session_to_approve() {
    let repo = BareRepo::new("r17");
    let mut bed = Bed::new(&repo);
    let head = "a".repeat(40);
    bed.store.intents.insert(
        "int-1".to_owned(),
        json!({"status": "confirmed", "lead_session": "lead-sess-1"}),
    );
    bed.store.units.insert(
        "u-w".to_owned(),
        json!({"state": "accepted", "head": head, "class": "plain", "repository": REPO,
            "wave_ref": FakeStore::obj_id("wave", "w-1")}),
    );
    let lease = |session: &str, secs: u64| json!({"state": "running", "lead_session": session, "lead_lease_until": format_utc(secs)});
    let now = bed.wall_base_secs;
    bed.store
        .waves
        .insert("w-1".to_owned(), lease("s-holder", now + 3600));
    let needs = |key: &str| {
        json!({"status": "closed", "outcome": "needs_approval", "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
            "repository": REPO, "pull_request": 7, "head": head, "head_branch": "feat/w",
            "review": FakeStore::obj_id("review", key), "unit": FakeStore::obj_id("unit", "u-w"),
            "intent": FakeStore::obj_id("intent", "int-1")})
    };
    bed.store.merges.insert("m-w".to_owned(), needs("rev-w"));
    bed.add_accept_review("rev-w", 7, &head);
    let approve = |session: &str| json!({"merge": "m-w", "agent": "lead", "session": session, "reason": "the overlap was read"});
    // The intent's Lead is not the session that holds the lease: refused, naming the holder.
    let e = bed.approve(&approve("lead-sess-1")).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), e.detail),
        ("not_the_lead", "session", json!("s-holder"))
    );
    assert!(bed.store.applied_actions.is_empty());
    // The holder is admitted, though it is not the intent's Lead.
    let ok = bed.approve(&approve("s-holder")).unwrap();
    assert_eq!(ok.exit, 0, "{}", ok.value);
    // The lease ended: the intent's Lead alone, as without a wave.
    bed.store
        .waves
        .insert("w-1".to_owned(), lease("s-holder", now - 60));
    bed.store.merges.clear();
    bed.store.merges.insert("m-w".to_owned(), needs("rev-w"));
    assert_eq!(
        bed.approve(&approve("s-holder")).unwrap_err().code,
        "not_the_lead"
    );
    let ok = bed.approve(&approve("lead-sess-1")).unwrap();
    assert_eq!(ok.exit, 0, "{}", ok.value);
}

// spec: specs/ap/merge.md#R16
#[test]
fn r14_no_admin() {
    let needle = concat!("--", "admin");
    let ap_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates_dir = ap_dir.parent().expect("crates dir");
    let mut stack = vec![crates_dir.to_path_buf()];
    let mut hits = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_name() == "target" || entry.file_name() == ".git" {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let bytes = fs::read(&path).unwrap();
                if String::from_utf8_lossy(&bytes).contains(needle) {
                    hits.push(path);
                }
            }
        }
    }
    assert!(hits.is_empty(), "found forbidden {needle} in {hits:?}");

    // R16: `ap gate merge` is removed and answered `usage` (exit 2), while `ap gate` stays.
    let gate_merge = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["gate", "merge"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(gate_merge.status.code(), Some(2));
    assert!(gate_merge.stdout.is_empty());
    let err: Value = serde_json::from_slice(&gate_merge.stderr).unwrap();
    assert_eq!(err["error"]["code"], "usage");
    assert_eq!(err["error"]["field"], "args");

    // `ap gate` without `merge` still reads stdin and validates the gate request.
    let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["gate"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"{}").unwrap();
    let gate_empty = child.wait_with_output().unwrap();
    assert_eq!(gate_empty.status.code(), Some(2));
    assert!(gate_empty.stdout.is_empty());
    let gate_err: Value = serde_json::from_slice(&gate_empty.stderr).unwrap();
    assert_eq!(gate_err["error"]["code"], "invalid_input");
    assert_eq!(gate_err["error"]["field"], "repository");
}

// spec: specs/ap/merge.md#R9
#[test]
fn r9_up_to_date_refusal_of_gh_pr_merge_is_kept_as_the_failed_detail() {
    let repo = BareRepo::new("r9-refused");
    let base = repo.tip("main");
    let head = repo.commit_on("feat/refused", "a.txt", "refused\n", "refused");
    let mut bed = Bed::new(&repo);
    // The fake gh answers the merge with a failure message and lands nothing.
    bed.pr_merge_lands_on_origin = false;
    bed.add_pr(13, "feat/refused", &head, &base);
    bed.add_accept_review("rev-13", 13, &head);
    bed.set_commit_check_success();
    let m = bed.req(&req_body(13, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let out = bed.run_all().unwrap();
    assert_eq!(bed.store.merges[&m]["mode"], "up_to_date", "{}", out.value);
    assert_eq!(out.exit, 11, "{}", out.value);
    assert_eq!(bed.store.merges[&m]["outcome"], "failed", "{}", out.value);
    let detail = bed.store.merges[&m]["detail"].as_str().unwrap_or_default();
    assert!(detail.starts_with("pr_merge:"), "{detail}");
    assert!(detail.contains("merge button refused"), "{detail}");
}

// ---- One lock and one thread a trunk (`specs/ap/merge.md` R1, R3) --------------------------------

const DEV_KEY: &str = "o/r:dev";

/// Two trunks of the one fake repository, `o/r:main` and `o/r:dev`, each with one queued merge
/// that lands as `up_to_date`: pull request 1 on main and pull request 2 on dev. Returns the
/// bed and the keys of the two merges.
fn two_trunk_bed(repo: &BareRepo) -> (Bed<'_>, String, String) {
    let main_tip = repo.tip("main");
    let h1 = repo.commit_from("main", "feat/1", "a.txt", "a1\n", "pr 1");
    let dev_tip = repo.commit_from("main", "dev", "d.txt", "dev\n", "dev base");
    let h2 = repo.commit_from("dev", "feat/2", "b.txt", "b2\n", "pr 2");
    let mut bed = Bed::new(repo);
    bed.add_pr(1, "feat/1", &h1, &main_tip);
    bed.add_pr(2, "feat/2", &h2, &dev_tip);
    bed.prs.get_mut(&2).unwrap().base_ref = "dev".to_owned();
    bed.prs.get_mut(&2).unwrap().patch_syncs_to = Some(dev_tip.clone());
    bed.add_accept_review("rev-1", 1, &h1);
    bed.add_accept_review("rev-2", 2, &h2);
    let m1 = bed.req(&req_body(1, &h1)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    // A request finds the repository's first trunk: show it the dev trunk alone.
    let main = bed.store.trunks.remove(TRUNK_KEY).unwrap();
    bed.store.trunks.insert(
        DEV_KEY.to_owned(),
        json!({
            "repository": REPO,
            "branch": "dev",
            "tip": dev_tip,
            "active_merge": null,
            "declared_at": "2026-12-10T00:00:00Z",
        }),
    );
    let m2 = bed.req(&req_body(2, &h2)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    bed.store.trunks.insert(TRUNK_KEY.to_owned(), main);
    (bed, m1, m2)
}

fn position(bed: &Bed<'_>, pull_request: u64) -> usize {
    let n = pull_request.to_string();
    bed.gh_calls
        .iter()
        .position(|c| c.starts_with(&["pr".into(), "merge".into(), n.clone()]))
        .unwrap_or(usize::MAX)
}

/// A trunk lock a test holds; dropping it releases the lock explicitly (`LOCK_UN`), as the train
/// does, because another test's fork may share the descriptor until its exec.
struct Held(std::fs::File);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock);
    }
}

fn hold(repo: &BareRepo, key: &str) -> Held {
    let held = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(trunk_lock(repo, key))
        .unwrap();
    // Another test's fork may hold a copy of the descriptor until its exec: try again briefly.
    let mut tries = 0;
    loop {
        match rustix::fs::flock(&held, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Held(held),
            Err(rustix::io::Errno::WOULDBLOCK) if tries < 100 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => panic!("cannot hold {key}: {e}"),
        }
    }
}

// spec: specs/ap/merge.md#R3
#[test]
fn train_per_trunk_serves_both_trunks_while_the_first_waits() {
    let repo = BareRepo::new("per-trunk-wait");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    // Long enough that a serial pass would wait for a check that only the other trunk's landing
    // ends, not for the time to run out.
    let mut policy: Value = serde_json::from_slice(&fs::read(&repo.policy).unwrap()).unwrap();
    policy["merge"]["check_minutes"] = json!(1440);
    fs::write(&repo.policy, policy.to_string()).unwrap();
    // The check of pull request 1 (trunk main) is pending until pull request 2 (trunk dev) is
    // merged: both land in one pass only when the trunks are served at the same time.
    bed.check_gate = Some((1, 2));

    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(out.value["status"], "done");
    let rows = out.value["merges"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{}", out.value);
    assert_eq!(rows[0]["trunk"], DEV_KEY);
    assert_eq!(rows[1]["trunk"], TRUNK_KEY);
    assert!(rows.iter().all(|r| r["outcome"] == "landed"), "{rows:?}");
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["outcome"], "landed");
    assert!(position(&bed, 2) < position(&bed, 1));
}

// spec: specs/ap/merge.md#R3
#[test]
fn train_per_trunk_a_busy_trunk_is_listed_and_the_others_are_served() {
    let repo = BareRepo::new("per-trunk-busy");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    let held = hold(&repo, DEV_KEY);

    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(out.value["status"], "done");
    let rows = out.value["merges"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{}", out.value);
    assert_eq!(rows[0], json!({"trunk": DEV_KEY, "status": "busy"}));
    assert_eq!(rows[1]["trunk"], TRUNK_KEY);
    assert_eq!(rows[1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["status"], "queued");

    // Every trunk busy: the whole answer is busy; once the lock is released the trunk is served.
    let held_main = hold(&repo, TRUNK_KEY);
    let all_busy = bed.run_all().unwrap();
    assert_eq!(all_busy.exit, 0);
    assert_eq!(all_busy.value["status"], "busy");
    drop(held);
    drop(held_main);
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(bed.store.merges[&m2]["outcome"], "landed");
}

// spec: specs/ap/merge.md#R3
#[test]
fn train_per_trunk_an_error_of_one_trunk_does_not_stop_the_next() {
    let repo = BareRepo::new("per-trunk-error");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    // The dev trunk names a started merge the store does not hold: a store read error.
    bed.store.trunks.get_mut(DEV_KEY).unwrap()["active_merge"] =
        FakeStore::obj_id("merge", "mrg-missing");

    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 12, "{}", out.value);
    let rows = out.value["merges"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{}", out.value);
    assert_eq!(rows[0]["trunk"], DEV_KEY);
    assert_eq!(rows[0]["error"]["code"], "store_answer_unreadable");
    assert_eq!(rows[1]["trunk"], TRUNK_KEY);
    assert_eq!(rows[1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["status"], "queued");
}

// spec: specs/ap/merge.md#R1
#[test]
fn train_per_trunk_exit_10_when_some_landed_11_when_none_and_one_merge_a_trunk() {
    // Some landed and another closed without landing: 10.
    let repo = BareRepo::new("per-trunk-exit10");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    bed.prs.get_mut(&2).unwrap().head_oid = "0".repeat(40);
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 10, "{}", out.value);
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["outcome"], "head_moved");

    // None landed: 11.
    let repo = BareRepo::new("per-trunk-exit11");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    bed.prs.get_mut(&1).unwrap().head_oid = "0".repeat(40);
    bed.prs.get_mut(&2).unwrap().head_oid = "0".repeat(40);
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 11, "{}", out.value);
    assert_eq!(bed.store.merges[&m1]["outcome"], "head_moved");
    assert_eq!(bed.store.merges[&m2]["outcome"], "head_moved");

    // An error beats a landed merge and a closed one: 12.
    let repo = BareRepo::new("per-trunk-exit12");
    let (mut bed, _, m2) = two_trunk_bed(&repo);
    bed.prs.get_mut(&1).unwrap().head_oid = "0".repeat(40);
    bed.store.trunks.get_mut(DEV_KEY).unwrap()["active_merge"] =
        FakeStore::obj_id("merge", "mrg-missing");
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 12, "{}", out.value);
    assert_eq!(bed.store.merges[&m2]["status"], "queued");

    // At most one merge a trunk a pass: a second queued merge of main waits for the next pass.
    let repo = BareRepo::new("per-trunk-one-a-pass");
    let (mut bed, m1, _) = two_trunk_bed(&repo);
    let h3 = repo.commit_from("main", "feat/3", "b.txt", "b3\n", "pr 3");
    let tip = repo.tip("main");
    bed.add_pr(3, "feat/3", &h3, &tip);
    bed.add_accept_review("rev-3", 3, &h3);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
    // A request finds the repository's first trunk: show it the main trunk alone.
    let dev = bed.store.trunks.remove(DEV_KEY).unwrap();
    let m3 = bed.req(&req_body(3, &h3)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    bed.store.trunks.insert(DEV_KEY.to_owned(), dev);
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(out.value["merges"].as_array().unwrap().len(), 2);
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m3]["status"], "queued");
}

// spec: specs/ap/merge.md#R3
#[test]
fn train_per_trunk_once_serves_one_merge_of_the_first_trunk_with_work() {
    let repo = BareRepo::new("per-trunk-once");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    let once = bed.run_once().unwrap();
    assert_eq!(once.exit, 0, "{}", once.value);
    let rows = once.value["merges"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{}", once.value);
    assert_eq!(rows[0]["trunk"], DEV_KEY);
    assert_eq!(bed.store.merges[&m2]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m1]["status"], "queued");

    // The first trunk is busy: the next one with work is served.
    let repo = BareRepo::new("per-trunk-once-busy");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    let _held = hold(&repo, DEV_KEY);
    let once = bed.run_once().unwrap();
    assert_eq!(once.exit, 0, "{}", once.value);
    let rows = once.value["merges"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{}", once.value);
    assert_eq!(rows[0], json!({"trunk": DEV_KEY, "status": "busy"}));
    assert_eq!(rows[1]["trunk"], TRUNK_KEY);
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["status"], "queued");
}

// ---- break-glass (R22) and the finding of a failed lead-review post (R23) ----

const GLASS_PR: u64 = 21;
const GLASS_WORD: &str = "ow-1";

fn glass_target(head: &str) -> String {
    format!("{REPO}#{GLASS_PR}@{head}")
}

fn glass_body(head: &str) -> Value {
    json!({
        "repository": REPO,
        "pull_request": GLASS_PR,
        "head": head,
        "owner_word": GLASS_WORD,
        "agent": "lead",
        "session": "sess-lead",
    })
}

/// An open pull request whose head passed `rust`, and a granted, verified word of the class
/// `bypass_merge` for exactly that target, granted one hour before the store's now.
fn glass_bed(repo: &BareRepo) -> (Bed<'_>, String) {
    let base = repo.tip("main");
    let head = repo.commit_on("feat/g1", "g.txt", "g\n", "g1");
    let mut bed = Bed::new(repo);
    bed.add_pr(GLASS_PR, "feat/g1", &head, &base);
    bed.store.requests.insert(
        "rq-1".to_owned(),
        json!({"words_verified": true, "status": "open"}),
    );
    bed.store.owner_words.insert(
        GLASS_WORD.to_owned(),
        json!({
            "request": FakeStore::obj_id("request", "rq-1"),
            "act_class": "bypass_merge",
            "target": glass_target(&head),
            "status": "granted",
            "granted_at": format_utc(bed.wall_base_secs - 3600),
        }),
    );
    (bed, head)
}

/// Nothing was posted and nothing was written to the store.
fn nothing_done(bed: &Bed<'_>) {
    assert!(bed.status_posts.is_empty(), "{:?}", bed.status_posts);
    assert!(
        bed.store.applied_actions.is_empty(),
        "{:?}",
        bed.store.applied_actions
    );
    assert_eq!(bed.store.owner_words[GLASS_WORD]["status"], "granted");
    assert!(bed.store.findings.is_empty());
}

// spec: specs/ap/merge.md#R22
#[test]
fn break_glass_uses_the_word_posts_lead_review_and_owes_the_cross_family_review() {
    let repo = BareRepo::new("glass-ok");
    let (mut bed, head) = glass_bed(&repo);
    let out = bed.break_glass(&glass_body(&head)).unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(out.value["posted"], true);
    let finding = out.value["finding"].as_str().unwrap().to_owned();
    assert_eq!(out.value.as_object().unwrap().len(), 2);

    // The word is used first, then the status, then the finding; in the Lead's role.
    let acts: Vec<(&str, &str)> = bed
        .store
        .applied_actions
        .iter()
        .map(|(a, r, _)| (a.as_str(), r.as_str()))
        .collect();
    assert_eq!(acts, [("use_owner_word", "lead"), ("open_finding", "lead")]);
    let used = &bed.store.applied_actions[0].2;
    assert_eq!(used["owner_word"]["native_key"], GLASS_WORD);
    assert_eq!(used["act_class"], "bypass_merge");
    assert_eq!(used["target"], glass_target(&head));
    assert_eq!(bed.store.owner_words[GLASS_WORD]["status"], "used");

    assert_eq!(
        bed.status_posts,
        vec![(
            head.clone(),
            "success".to_owned(),
            format!("break-glass {GLASS_WORD}")
        )]
    );

    // The finding stays open and names the repository, pull request, head and word.
    let f = &bed.store.findings[&finding];
    assert_eq!(f["state"], "open");
    assert_eq!(f["detector"], "break_glass");
    let said = format!("{} {}", f["summary"], f["evidence"]);
    for part in [REPO, "21", head.as_str(), GLASS_WORD] {
        assert!(said.contains(part), "{part} not in {said}");
    }
    // Delivery waits for a check of the landed commit, and the trunk starts none by itself.
    let command = "gh workflow run rust.yml --ref main";
    assert!(said.contains(command), "{command} not in {said}");

    // It merges nothing: no pull-request merge, no push, no merge object, and no bypass flag.
    assert!(bed.store.merges.is_empty());
    assert!(bed.git_pushes.is_empty());
    assert!(
        !bed.gh_calls
            .iter()
            .any(|c| c.iter().any(|a| a == "merge" || a.starts_with("--ad"))),
        "{:?}",
        bed.gh_calls
    );

    // The word is spent: a second command is refused and posts nothing more.
    let again = bed.break_glass(&glass_body(&head)).unwrap_err();
    assert_eq!(again.code, "word_not_granted");
    assert_eq!(bed.status_posts.len(), 1);
}

// spec: specs/ap/merge.md#R22
#[test]
fn break_glass_refuses_each_case_with_its_code_and_field_and_writes_nothing() {
    type Spoil = Box<dyn Fn(&mut Bed<'_>, &str)>;
    let cases: Vec<(&str, &str, &str, Spoil)> = vec![
        (
            "word_not_granted",
            "owner_word",
            "unknown word",
            Box::new(|b, _| {
                b.store.owner_words.clear();
            }),
        ),
        (
            "word_not_granted",
            "owner_word",
            "revoked word",
            Box::new(|b, _| {
                b.store.owner_words.get_mut(GLASS_WORD).unwrap()["status"] = json!("revoked")
            }),
        ),
        (
            "word_not_granted",
            "owner_word",
            "used word",
            Box::new(|b, _| {
                b.store.owner_words.get_mut(GLASS_WORD).unwrap()["status"] = json!("used")
            }),
        ),
        (
            "word_other_act",
            "owner_word",
            "another act class",
            Box::new(|b, _| {
                b.store.owner_words.get_mut(GLASS_WORD).unwrap()["act_class"] = json!("merge")
            }),
        ),
        (
            "word_other_target",
            "owner_word",
            "another head",
            Box::new(|b, _| {
                b.store.owner_words.get_mut(GLASS_WORD).unwrap()["target"] =
                    json!(glass_target(&"0".repeat(40)))
            }),
        ),
        (
            "word_other_target",
            "owner_word",
            "another pull request",
            Box::new(|b, head| {
                b.store.owner_words.get_mut(GLASS_WORD).unwrap()["target"] =
                    json!(format!("{REPO}#22@{head}"))
            }),
        ),
        (
            "word_not_verified",
            "owner_word",
            "request without verified words",
            Box::new(|b, _| {
                b.store.requests.get_mut("rq-1").unwrap()["words_verified"] = json!(false)
            }),
        ),
        (
            "word_not_verified",
            "owner_word",
            "no request",
            Box::new(|b, _| {
                b.store.requests.clear();
            }),
        ),
        (
            "word_expired",
            "owner_word",
            "granted 25 hours ago",
            Box::new(|b, _| {
                let at = format_utc(b.wall_base_secs - 25 * 3600);
                b.store.owner_words.get_mut(GLASS_WORD).unwrap()["granted_at"] = json!(at)
            }),
        ),
        (
            "closed",
            "pull_request",
            "merged pull request",
            Box::new(|b, _| b.prs.get_mut(&GLASS_PR).unwrap().state = "MERGED".to_owned()),
        ),
        (
            "head_differs",
            "head",
            "the head moved",
            Box::new(|b, _| b.prs.get_mut(&GLASS_PR).unwrap().head_oid = "1".repeat(40)),
        ),
        (
            "check_not_passed",
            "head",
            "check failed",
            Box::new(|b, _| {
                let at = "2026-12-10T00:00:00Z";
                b.prs.get_mut(&GLASS_PR).unwrap().pr_checks =
                    VecDeque::from([json!([rust_node("FAILURE", at, at)])])
            }),
        ),
        (
            "check_not_passed",
            "head",
            "check not yet run",
            Box::new(|b, _| b.prs.get_mut(&GLASS_PR).unwrap().pr_checks.clear()),
        ),
    ];
    for (code, field, what, spoil) in cases {
        let repo = BareRepo::new("glass-refuse");
        let (mut bed, head) = glass_bed(&repo);
        spoil(&mut bed, &head);
        let before = bed.store.owner_words.get(GLASS_WORD).cloned();
        let err = bed.break_glass(&glass_body(&head)).unwrap_err();
        assert_eq!((err.code, err.field.as_str()), (code, field), "{what}");
        assert!(bed.status_posts.is_empty(), "{what}");
        assert!(bed.store.applied_actions.is_empty(), "{what}");
        assert!(bed.store.findings.is_empty(), "{what}");
        assert_eq!(
            bed.store.owner_words.get(GLASS_WORD).cloned(),
            before,
            "{what}"
        );
    }
}

// spec: specs/ap/merge.md#R22
#[test]
fn break_glass_refuses_in_the_order_of_the_page() {
    // Everything is wrong at once; each fix reveals the next refusal, in order.
    let repo = BareRepo::new("glass-order");
    let (mut bed, head) = glass_bed(&repo);
    bed.store.owner_words.get_mut(GLASS_WORD).unwrap()["status"] = json!("used");
    bed.store.owner_words.get_mut(GLASS_WORD).unwrap()["act_class"] = json!("merge");
    bed.store.owner_words.get_mut(GLASS_WORD).unwrap()["target"] = json!("x/y#1@abc");
    bed.store.requests.get_mut("rq-1").unwrap()["words_verified"] = json!(false);
    bed.store.owner_words.get_mut(GLASS_WORD).unwrap()["granted_at"] =
        json!(format_utc(bed.wall_base_secs - 48 * 3600));
    bed.prs.get_mut(&GLASS_PR).unwrap().state = "CLOSED".to_owned();
    bed.prs.get_mut(&GLASS_PR).unwrap().head_oid = "1".repeat(40);
    bed.prs.get_mut(&GLASS_PR).unwrap().pr_checks.clear();

    let mut seen = vec![];
    for step in 0..8 {
        let err = bed.break_glass(&glass_body(&head)).unwrap_err();
        seen.push(err.code);
        let w = bed.store.owner_words.get_mut(GLASS_WORD).unwrap();
        match step {
            0 => w["status"] = json!("granted"),
            1 => w["act_class"] = json!("bypass_merge"),
            2 => w["target"] = json!(glass_target(&head)),
            3 => bed.store.requests.get_mut("rq-1").unwrap()["words_verified"] = json!(true),
            4 => w["granted_at"] = json!(format_utc(bed.wall_base_secs - 60)),
            5 => bed.prs.get_mut(&GLASS_PR).unwrap().state = "OPEN".to_owned(),
            6 => bed.prs.get_mut(&GLASS_PR).unwrap().head_oid = head.clone(),
            _ => {}
        }
    }
    assert_eq!(
        seen,
        [
            "word_not_granted",
            "word_other_act",
            "word_other_target",
            "word_not_verified",
            "word_expired",
            "closed",
            "head_differs",
            "check_not_passed",
        ]
    );
    assert!(bed.status_posts.is_empty());
    assert!(bed.store.applied_actions.is_empty());
}

// spec: specs/ap/merge.md#R22
#[test]
fn break_glass_judges_the_newest_unskipped_run_of_rust_by_started_at() {
    let run = |conclusion: &str, at: &str| rust_node(conclusion, at, at);
    let mut pending = run("SUCCESS", "2026-12-10T00:50:00Z");
    pending["status"] = json!("IN_PROGRESS");
    let (older, newer) = ("2026-12-10T00:10:00Z", "2026-12-10T00:20:00Z");
    let cases = [
        // An older failure does not count against a newer success; a skipped newest is set aside.
        (
            json!([
                run("SUCCESS", older),
                run("FAILURE", "2026-12-10T00:01:00Z"),
                run("SKIPPED", newer),
            ]),
            None,
            true,
        ),
        (
            json!([run("SUCCESS", older), run("FAILURE", newer)]),
            None,
            false,
        ),
        (json!([pending]), None, false),
        (json!([run("SKIPPED", newer)]), None, false),
        // A manual run is not judged, passed or failed.
        (
            json!([run("FAILURE", older), manual_node("SUCCESS", newer)]),
            None,
            false,
        ),
        (
            json!([run("SUCCESS", older), manual_node("FAILURE", newer)]),
            None,
            true,
        ),
        // The base changed after the run: refused as a request is (R2).
        (json!([run("SUCCESS", older)]), Some(newer), false),
    ];
    for (checks, changed, passes) in cases {
        let repo = BareRepo::new("glass-runs");
        let (mut bed, head) = glass_bed(&repo);
        let pr = bed.prs.get_mut(&GLASS_PR).unwrap();
        pr.pr_checks = VecDeque::from([checks.clone()]);
        pr.base_changed = changed;
        let answer = bed.break_glass(&glass_body(&head));
        if passes {
            assert_eq!(answer.unwrap().exit, 0, "{checks}");
        } else {
            assert_eq!(answer.unwrap_err().code, "check_not_passed", "{checks}");
            nothing_done(&bed);
        }
    }
}

// spec: specs/ap/merge.md#R22
#[test]
fn break_glass_checks_its_input_before_any_call() {
    let repo = BareRepo::new("glass-input");
    let (mut bed, head) = glass_bed(&repo);
    let mut cases: Vec<(&str, Value)> = vec![];
    for member in [
        "repository",
        "pull_request",
        "head",
        "owner_word",
        "agent",
        "session",
    ] {
        let mut b = glass_body(&head);
        b.as_object_mut().unwrap().remove(member);
        cases.push((member, b));
    }
    let mut extra = glass_body(&head);
    extra["merge"] = json!(true);
    cases.push(("merge", extra));
    let mut short = glass_body(&head);
    short["head"] = json!("abc");
    cases.push(("head", short));
    let mut upper = glass_body(&head);
    upper["head"] = json!(head.to_uppercase());
    cases.push(("head", upper));
    let mut zero = glass_body(&head);
    zero["pull_request"] = json!(0);
    cases.push(("pull_request", zero));
    let mut spaced = glass_body(&head);
    spaced["owner_word"] = json!("ow 1");
    cases.push(("owner_word", spaced));
    let mut unknown = glass_body(&head);
    unknown["repository"] = json!("x/y");
    for (field, body) in cases {
        let err = bed.break_glass(&body).unwrap_err();
        assert_eq!((err.code, err.field.as_str()), ("invalid_input", field));
    }
    // A repository the policy does not know is refused before the store is read.
    assert!(bed.break_glass(&unknown).is_err());
    nothing_done(&bed);
    assert!(bed.gh_calls.is_empty(), "{:?}", bed.gh_calls);
}

// spec: specs/ap/merge.md#R22
#[test]
fn break_glass_post_failed_leaves_the_word_used_and_says_a_new_word_is_needed() {
    let repo = BareRepo::new("glass-post-failed");
    let (mut bed, head) = glass_bed(&repo);
    bed.status_post_fails = true;
    let err = bed.break_glass(&glass_body(&head)).unwrap_err();
    assert_eq!(err.code, "post_failed");
    assert_eq!(err.detail["word_used"], true);
    assert!(
        err.detail["next"]
            .as_str()
            .unwrap()
            .contains("new owner word")
    );
    assert_eq!(bed.store.owner_words[GLASS_WORD]["status"], "used");
    assert!(bed.status_posts.is_empty());
    // The finding is not opened for a post that was not made.
    assert!(bed.store.findings.is_empty());
    let acts: Vec<&str> = bed
        .store
        .applied_actions
        .iter()
        .map(|(a, _, _)| a.as_str())
        .collect();
    assert_eq!(acts, ["use_owner_word"]);

    // The used word does not serve a second try.
    bed.status_post_fails = false;
    let again = bed.break_glass(&glass_body(&head)).unwrap_err();
    assert_eq!(again.code, "word_not_granted");
}

// spec: specs/ap/merge.md#R23
#[test]
fn a_failed_lead_review_post_of_the_train_opens_one_finding_a_merge() {
    let repo = BareRepo::new("glass-train-post");
    let base = repo.tip("main");
    let head = repo.commit_from("main", "feat/t1", "a.txt", "t1\n", "t1");
    let mut bed = Bed::new(&repo);
    bed.add_pr(31, "feat/t1", &head, &base);
    bed.add_accept_review("rev-31", 31, &head);
    bed.set_commit_check_success();
    let m = bed.req(&req_body(31, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    bed.status_post_fails = true;
    let _ = bed.run_all();
    let count = |bed: &Bed<'_>| {
        bed.store
            .findings
            .values()
            .filter(|f| f["detector"] == "lead_review_post_failed")
            .count()
    };
    assert_eq!(count(&bed), 1, "{:?}", bed.store.findings);
    assert_ne!(bed.store.merges[&m]["outcome"], "landed");
    assert!(bed.status_posts.is_empty());
    let (_, role, _) = bed
        .store
        .applied_actions
        .iter()
        .find(|(a, _, _)| a == "open_finding")
        .unwrap();
    assert_eq!(role, "train");

    // A further pass of the same merge opens no second finding.
    let _ = bed.run_all();
    assert_eq!(count(&bed), 1, "{:?}", bed.store.findings);
}

// spec: specs/ap/merge.md#R2
#[test]
fn r2_request_auto_carries_unit_and_intent_from_accepting_review() {
    // Case 1: accepting review names both unit and intent; request omits both -> both carried into merge.
    let repo = BareRepo::new("r2-autocarry-both");
    let base = repo.tip("main");
    let head = repo.commit_from("main", "feat/ac1", "a.txt", "ac1\n", "ac1");
    let mut bed = Bed::new(&repo);
    bed.store.units.insert(
        "u-ac1".to_owned(),
        json!({
            "state": "accepted",
            "head": head,
            "class": "plain",
            "repository": REPO,
            "intent": FakeStore::obj_id("intent", "int-ac1"),
        }),
    );
    bed.add_pr(41, "feat/ac1", &head, &base);
    bed.add_accept_review("rev-41", 41, &head);
    if let Some(rev) = bed.store.reviews.get_mut("rev-41") {
        rev["unit"] = FakeStore::obj_id("unit", "u-ac1");
        rev["intent"] = FakeStore::obj_id("intent", "int-ac1");
    }
    let m = bed.req(&req_body(41, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(bed.store.merges[&m]["unit"]["native_key"], "u-ac1");
    assert_eq!(bed.store.merges[&m]["intent"]["native_key"], "int-ac1");

    // Case 2: accepting review names unit only (no intent); intent is resolved from the unit object.
    let repo2 = BareRepo::new("r2-autocarry-unit-only");
    let base2 = repo2.tip("main");
    let head2 = repo2.commit_from("main", "feat/ac2", "b.txt", "ac2\n", "ac2");
    let mut bed2 = Bed::new(&repo2);
    bed2.store.units.insert(
        "u-ac2".to_owned(),
        json!({
            "state": "accepted",
            "head": head2,
            "class": "plain",
            "repository": REPO,
            "intent": FakeStore::obj_id("intent", "int-ac2"),
        }),
    );
    bed2.add_pr(42, "feat/ac2", &head2, &base2);
    bed2.add_accept_review("rev-42", 42, &head2);
    if let Some(rev) = bed2.store.reviews.get_mut("rev-42") {
        rev["unit"] = FakeStore::obj_id("unit", "u-ac2");
    }
    let m2 = bed2.req(&req_body(42, &head2)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(bed2.store.merges[&m2]["unit"]["native_key"], "u-ac2");
    assert_eq!(bed2.store.merges[&m2]["intent"]["native_key"], "int-ac2");

    // Case 3: accepting review names a `draft` unit (not accepted) -> NOT auto-carried (avoids unit_not_accepted).
    let repo3 = BareRepo::new("r2-autocarry-draft-skipped");
    let base3 = repo3.tip("main");
    let head3 = repo3.commit_from("main", "feat/ac3", "c.txt", "ac3\n", "ac3");
    let mut bed3 = Bed::new(&repo3);
    bed3.store.units.insert(
        "u-draft".to_owned(),
        json!({
            "state": "draft",
            "head": head3,
            "class": "plain",
            "repository": REPO,
            "intent": FakeStore::obj_id("intent", "int-draft"),
        }),
    );
    bed3.add_pr(43, "feat/ac3", &head3, &base3);
    bed3.add_accept_review("rev-43", 43, &head3);
    if let Some(rev) = bed3.store.reviews.get_mut("rev-43") {
        rev["unit"] = FakeStore::obj_id("unit", "u-draft");
        rev["intent"] = FakeStore::obj_id("intent", "int-draft");
    }
    let m3 = bed3.req(&req_body(43, &head3)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        bed3.store.merges[&m3].get("unit").is_none(),
        "draft unit must not be auto-carried: {}",
        bed3.store.merges[&m3]
    );
    assert!(
        bed3.store.merges[&m3].get("intent").is_none(),
        "draft unit intent must not be auto-carried: {}",
        bed3.store.merges[&m3]
    );

    // Case 4: accepting review names an accepted unit at a DIFFERENT head -> NOT auto-carried.
    let repo4 = BareRepo::new("r2-autocarry-other-head-skipped");
    let base4 = repo4.tip("main");
    let head4 = repo4.commit_from("main", "feat/ac4", "d.txt", "ac4\n", "ac4");
    let mut bed4 = Bed::new(&repo4);
    bed4.store.units.insert(
        "u-old-head".to_owned(),
        json!({
            "state": "accepted",
            "head": base4,
            "class": "plain",
            "repository": REPO,
            "intent": FakeStore::obj_id("intent", "int-old"),
        }),
    );
    bed4.add_pr(44, "feat/ac4", &head4, &base4);
    bed4.add_accept_review("rev-44", 44, &head4);
    if let Some(rev) = bed4.store.reviews.get_mut("rev-44") {
        rev["unit"] = FakeStore::obj_id("unit", "u-old-head");
    }
    let m4 = bed4.req(&req_body(44, &head4)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        bed4.store.merges[&m4].get("unit").is_none(),
        "unit at different head must not be auto-carried: {}",
        bed4.store.merges[&m4]
    );

    // Case 5: explicit `"unit": null, "intent": null` behaves like omitted and auto-carries accepted unit + intent.
    let repo5 = BareRepo::new("r2-autocarry-null-fields");
    let base5 = repo5.tip("main");
    let head5 = repo5.commit_from("main", "feat/ac5", "e.txt", "ac5\n", "ac5");
    let mut bed5 = Bed::new(&repo5);
    bed5.store.units.insert(
        "u-ac5".to_owned(),
        json!({
            "state": "accepted",
            "head": head5,
            "class": "plain",
            "repository": REPO,
            "intent": FakeStore::obj_id("intent", "int-ac5"),
        }),
    );
    bed5.add_pr(45, "feat/ac5", &head5, &base5);
    bed5.add_accept_review("rev-45", 45, &head5);
    if let Some(rev) = bed5.store.reviews.get_mut("rev-45") {
        rev["unit"] = FakeStore::obj_id("unit", "u-ac5");
    }
    let mut req5 = req_body(45, &head5);
    req5["unit"] = Value::Null;
    req5["intent"] = Value::Null;
    let m5 = bed5.req(&req5).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(bed5.store.merges[&m5]["unit"]["native_key"], "u-ac5");
    assert_eq!(bed5.store.merges[&m5]["intent"]["native_key"], "int-ac5");
}

#[test]
fn merge_github_calls_use_stage_token_env_and_fail_closed() {
    let repo = BareRepo::new("stage-token-auth");
    let base = repo.tip("main");
    let head = repo.commit_from("main", "feat/tok", "t.txt", "tok\n", "tok");
    let mut bed = Bed::new(&repo);
    bed.add_pr(50, "feat/tok", &head, &base);
    bed.add_accept_review("rev-50", 50, &head);

    // Map o/r to a valid stage token file.
    let token = format!("github_pat_{}", "m".repeat(30));
    let tok_file = repo.root.join("stage.token");
    fs::write(&tok_file, format!("{token}\n")).unwrap();
    let mut policy: Value =
        serde_json::from_str(&fs::read_to_string(&repo.policy).unwrap()).unwrap();
    policy["units"]["github"] = json!({
        "stage_tokens": { REPO: tok_file.to_str().unwrap() }
    });
    fs::write(&repo.policy, policy.to_string()).unwrap();

    let out = bed.req(&req_body(50, &head)).unwrap();
    assert_eq!(out.exit, 0, "{:?}", out.value);
    assert!(!bed.env_calls.is_empty());
    for (prog, argv, _, env) in &bed.env_calls {
        assert_eq!(prog, "gh");
        assert_eq!(env, &vec![("GH_TOKEN".to_owned(), token.clone())]);
        assert!(!argv.iter().any(|w| w.contains(&token)));
    }

    // Remove the stage token file -> must fail closed with stage_token_unreadable and zero new gh calls.
    fs::remove_file(&tok_file).unwrap();
    let before = bed.gh_calls.len();
    let err = bed.req(&req_body(50, &head)).unwrap_err();
    assert_eq!(err.code, "stage_token_unreadable");
    assert_eq!(err.detail, json!({"reason": "read"}));
    assert_eq!(bed.gh_calls.len(), before);
}

#[test]
fn r18_rerun_failed_jobs_uses_host_login_config_dir_without_home_or_stage_token() {
    let repo = BareRepo::new("r18-host-login-rerun");
    let token = format!("github_pat_{}", "q".repeat(30));
    let tok_file = repo.root.join("stage.token");
    fs::write(&tok_file, format!("{token}\n")).unwrap();

    let (mut bed, m, _tip) = rerun_bed(
        &repo,
        51,
        &[
            vec![rust_run(10, "completed", json!("failure"))],
            vec![
                rust_run(10, "completed", json!("failure")),
                rust_run(11, "completed", json!("success")),
            ],
        ],
    );
    let mut policy: Value =
        serde_json::from_str(&fs::read_to_string(&repo.policy).unwrap()).unwrap();
    policy["units"]["github"] = json!({
        "stage_tokens": { REPO: tok_file.to_str().unwrap() }
    });
    fs::write(&repo.policy, policy.to_string()).unwrap();
    bed.env_home = Some("/nonexistent-empty-home".to_owned());
    bed.env_calls.clear();

    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(bed.store.merges[&m]["outcome"], "landed", "{}", out.value);

    let expected_dir = ap::host::System::home(&bed)
        .map(|h| h.join(".config/gh").to_string_lossy().into_owned())
        .unwrap_or_else(|| "/root/.config/gh".to_owned());
    assert!(!expected_dir.starts_with("/nonexistent-empty-home"));

    let rerun_calls: Vec<_> = bed
        .env_calls
        .iter()
        .filter(|(p, a, _, _)| p == "gh" && a.iter().any(|w| w.contains("/rerun-failed-jobs")))
        .collect();
    assert_eq!(rerun_calls.len(), 1, "{rerun_calls:?}");
    assert_eq!(
        rerun_calls[0].3,
        vec![("GH_CONFIG_DIR".to_owned(), expected_dir)]
    );
    assert!(
        !rerun_calls[0].3.iter().any(|(k, _)| k == "GH_TOKEN"),
        "rerun-failed-jobs must not inject stage_tokens GH_TOKEN: {:?}",
        rerun_calls[0].3
    );

    let stage_calls: Vec<_> = bed
        .env_calls
        .iter()
        .filter(|(p, a, _, _)| p == "gh" && !a.iter().any(|w| w.contains("/rerun-failed-jobs")))
        .collect();
    assert!(!stage_calls.is_empty());
    for (_, argv, _, env) in stage_calls {
        assert_eq!(
            env,
            &vec![("GH_TOKEN".to_owned(), token.clone())],
            "non-rerun gh call must keep stage_tokens GH_TOKEN: {argv:?}"
        );
    }
}

// spec: specs/ap/merge.md#R25
#[test]
fn r25_github_conflict_on_criss_cross_refuses_before_hosted_run() {
    // Construct a real criss-cross history with two merge bases (as in PRs 954 and 968):
    // local `git merge-tree --write-tree` merges cleanly via virtual merge base, while GitHub
    // reports the pull request as conflicting (`mergeable: false`, `mergeable_state: "dirty"`).
    let repo = BareRepo::new("r25-crisscross");
    fs::write(repo.work.join("guarded.txt"), "base-a\n").unwrap();
    fs::write(repo.work.join("b.txt"), "base-b\n").unwrap();
    BareRepo::git(&repo.work, &["add", "guarded.txt", "b.txt"]);
    BareRepo::git(&repo.work, &["commit", "--quiet", "-m", "shared base"]);
    BareRepo::git(&repo.work, &["push", "--quiet", "origin", "main"]);

    let side = repo.commit_from(
        "main",
        "feat/side",
        "guarded.txt",
        "side-a\n",
        "side edits a",
    );
    let main_b = repo.commit_on("main", "b.txt", "main-b\n", "main edits b");

    // Trunk merges `feat/side` and also updates `guarded.txt` again.
    let _main_m = repo.merge_branch_into("main", "feat/side", "Merge side into main");
    let tip = repo.commit_on("main", "guarded.txt", "main-a2\n", "main updates a");

    // Pull request branches from `main_b`, merges `feat/side`, and updates `b.txt`.
    BareRepo::git(
        &repo.work,
        &["checkout", "--quiet", "-B", "feat/cc", &main_b],
    );
    BareRepo::git(
        &repo.work,
        &["merge", "--quiet", "--no-ff", "-m", "merge side", &side],
    );
    fs::write(repo.work.join("b.txt"), "pr-b2\n").unwrap();
    BareRepo::git(&repo.work, &["add", "b.txt"]);
    BareRepo::git(&repo.work, &["commit", "--quiet", "-m", "pr updates b"]);
    BareRepo::git(&repo.work, &["push", "--quiet", "origin", "feat/cc"]);
    let head = BareRepo::git(&repo.work, &["rev-parse", "HEAD"]);

    // Verify we really built a criss-cross with two merge bases and a clean local merge-tree.
    let bases = BareRepo::git(&repo.work, &["merge-base", "--all", &tip, &head]);
    assert_eq!(
        bases.lines().count(),
        2,
        "expected two merge bases: {bases}"
    );
    assert!(matches!(
        ap::accept::merge_tree(&mut Host, repo.work.to_str().unwrap(), &tip, &head),
        ap::accept::MergeTree::Tree(_)
    ));

    let mut bed = Bed::new(&repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
    // Start with a stale base on GitHub so PATCH re-syncs it to `tip`, then GitHub reports conflict.
    bed.add_pr(954, "feat/cc", &head, &main_b);
    let pr = bed.prs.get_mut(&954).unwrap();
    pr.patch_syncs_to = Some(tip.clone());
    pr.mergeable_states = VecDeque::from([
        (Some(true), Some("behind".to_owned())),
        (None, Some("unknown".to_owned())),
        (Some(false), Some("dirty".to_owned())),
    ]);
    bed.add_accept_review("rev-954", 954, &head);
    bed.set_commit_check_success();

    let m = bed.req(&req_body(954, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 11, "{}", out.value);
    assert_eq!(bed.store.merges[&m]["outcome"], "conflict");
    let expected_detail =
        "github_conflict: merge main into the branch, push, review and re-request";
    assert_eq!(bed.store.merges[&m]["detail"], expected_detail);
    assert_eq!(out.value["merges"][0]["detail"], expected_detail);
    // Must never spend a hosted run (no train branch push), never touch the PR branch, and never
    // hold the trunk or post a status.
    assert!(
        bed.git_pushes.is_empty(),
        "no push may happen when GitHub reports conflict: {:?}",
        bed.git_pushes
    );
    assert!(bed.status_posts.is_empty());
    assert!(bed.store.trunks[TRUNK_KEY]["active_merge"].is_null());
    assert!(bed.gh_calls.iter().any(|c| c.contains(&"PATCH".to_owned())));
    assert!(bed.clock >= Duration::from_secs(5));
}

// spec: specs/ap/merge.md#R25
#[test]
fn r25_github_tree_mismatch_stale_merge_commit_unknown_and_head_moved() {
    // (a) GitHub says mergeable, but its fresh test merge commit for (tip, head) has another tree
    // (for instance a rename difference) -> refuses conflict before spending a hosted run.
    {
        let repo = BareRepo::new("r25-tree-differs");
        let head = repo.commit_from("main", "feat/ren", "a.txt", "pr\n", "pr");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(21, "feat/ren", &head, &tip);
        let mc = "1".repeat(40);
        let other_tree = "2".repeat(40);
        let pr = bed.prs.get_mut(&21).unwrap();
        pr.mergeable_states = VecDeque::from([(Some(true), Some("behind".to_owned()))]);
        pr.merge_commit_sha = Some(mc.clone());
        bed.git_commits.insert(
            mc,
            json!({
                "tree": {"sha": other_tree},
                "parents": [{"sha": tip}, {"sha": head}],
            }),
        );
        bed.add_accept_review("rev-21", 21, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(21, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "conflict");
        let expected =
            "github_tree_differs: merge main into the branch, push, review and re-request";
        assert_eq!(bed.store.merges[&m]["detail"], expected);
        assert_eq!(out.value["merges"][0]["detail"], expected);
        assert!(bed.git_pushes.is_empty());
    }

    // (b) GitHub's `merge_commit_sha` is stale (its first parent is an older base, as in DRILL.md)
    // -> must NOT falsely refuse; proceeds and lands cleanly.
    {
        let repo = BareRepo::new("r25-stale-mc");
        let old_base = repo.tip("main");
        let head = repo.commit_from("main", "feat/stale-mc", "a.txt", "pr\n", "pr");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(22, "feat/stale-mc", &head, &tip);
        let mc = "3".repeat(40);
        let stale_tree = "4".repeat(40);
        let pr = bed.prs.get_mut(&22).unwrap();
        pr.mergeable_states = VecDeque::from([(Some(true), Some("behind".to_owned()))]);
        pr.merge_commit_sha = Some(mc.clone());
        bed.git_commits.insert(
            mc,
            json!({
                "tree": {"sha": stale_tree},
                "parents": [{"sha": old_base}, {"sha": head}],
            }),
        );
        bed.add_accept_review("rev-22", 22, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(22, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 0, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "landed");
    }

    // (c) GitHub stays `unknown` at R5, so the merge proceeds; at R9 after a GH013 refusal the
    // re-sync reports `mergeable: false` -> closes `failed` (valid close_merge outcome per
    // `ontology/work.schema.json`) with the one-line detail without a second doomed push, freeing
    // the trunk and deleting the train branch.
    {
        let repo = BareRepo::new("r25-r9-conflict");
        let head = repo.commit_from("main", "feat/r9c", "a.txt", "pr\n", "pr");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        repo.install_pre_receive(
            "#!/bin/sh\nwhile read o n r; do\n  if [ \"$r\" = \"refs/heads/main\" ]; then\n    echo 'remote: error: GH013: Changes must be made through a pull request.' >&2\n    exit 1\n  fi\ndone\nexit 0\n",
        );
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(23, "feat/r9c", &head, &tip);
        let pr = bed.prs.get_mut(&23).unwrap();
        pr.patch_syncs_to = Some(tip.clone());
        // 1 initial read + 5 unknown polls at R5 + 1 read before R9 push + 1 pre-PATCH read on
        // GH013 re-sync (still unknown) -> PATCH -> post-PATCH read reports dirty.
        pr.mergeable_states = VecDeque::from([
            (None, Some("unknown".to_owned())),
            (None, Some("unknown".to_owned())),
            (None, Some("unknown".to_owned())),
            (None, Some("unknown".to_owned())),
            (None, Some("unknown".to_owned())),
            (None, Some("unknown".to_owned())),
            (None, Some("unknown".to_owned())),
            (None, Some("unknown".to_owned())),
            (Some(false), Some("dirty".to_owned())),
        ]);
        bed.add_accept_review("rev-23", 23, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(23, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "failed");
        let expected = "github_conflict: merge main into the branch, push, review and re-request";
        assert_eq!(bed.store.merges[&m]["detail"], expected);
        assert!(bed.store.trunks[TRUNK_KEY]["active_merge"].is_null());
        assert!(!repo.has_branch(&format!("train/{m}")));
        let main_pushes = bed
            .git_pushes
            .iter()
            .filter(|p| p.iter().any(|a| a.ends_with(":refs/heads/main")))
            .count();
        assert_eq!(
            main_pushes, 1,
            "must not push a second time after dirty re-sync"
        );
    }

    // (d) PR head moved on GitHub during pre-flight read -> refuses `head_moved` before hosted run.
    {
        let repo = BareRepo::new("r25-head-moved");
        let head = repo.commit_from("main", "feat/hm", "a.txt", "pr\n", "pr");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(24, "feat/hm", &head, &tip);
        bed.prs.get_mut(&24).unwrap().rest_head_sha = Some("9".repeat(40));
        bed.add_accept_review("rev-24", 24, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(24, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "head_moved");
        assert!(bed.git_pushes.is_empty());
    }

    // (e) `.base.sha` changes while polling `unknown` mergeability -> refuses `base_not_synced`
    // before starting a hosted run on the stale candidate.
    {
        let repo = BareRepo::new("r25-base-moved-poll");
        let head = repo.commit_from("main", "feat/bmp", "a.txt", "pr\n", "pr");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(25, "feat/bmp", &head, &tip);
        let pr = bed.prs.get_mut(&25).unwrap();
        pr.base_shas = VecDeque::from([tip.clone(), "8".repeat(40)]);
        pr.mergeable_states = VecDeque::from([
            (None, Some("unknown".to_owned())),
            (Some(true), Some("behind".to_owned())),
        ]);
        bed.add_accept_review("rev-25", 25, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(25, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "failed");
        assert_eq!(bed.store.merges[&m]["detail"], "base_not_synced");
        assert!(bed.git_pushes.is_empty());
        assert!(bed.store.trunks[TRUNK_KEY]["active_merge"].is_null());
    }

    // (f) Pull request base branch retargeted away from the trunk branch -> refuses `base_differs`
    // and never sends a PATCH that would overwrite the pull request's base branch.
    {
        // (f1) Base branch changed before R4 (`gh pr view`).
        let repo = BareRepo::new("r25-base-ref-r4");
        let head = repo.commit_from("main", "feat/br4", "a.txt", "pr\n", "pr");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(26, "feat/br4", &head, &tip);
        bed.add_accept_review("rev-26", 26, &head);
        let m = bed.req(&req_body(26, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        bed.prs.get_mut(&26).unwrap().base_ref = "release-v1".to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "failed");
        assert_eq!(bed.store.merges[&m]["detail"], "base_differs");
        assert!(!bed.gh_calls.iter().any(|c| c.contains(&"PATCH".to_owned())));
        assert!(bed.git_pushes.is_empty());

        // (f2) Base branch changed between R4 and R5 (`sync_pr_base` with stale base SHA).
        let repo2 = BareRepo::new("r25-base-ref-r5");
        let old_base = repo2.tip("main");
        let head2 = repo2.commit_from("main", "feat/br5", "a.txt", "pr\n", "pr");
        let tip2 = repo2.commit_on("main", "b.txt", "main\n", "main");
        let mut bed2 = Bed::new(&repo2);
        bed2.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip2);
        bed2.add_pr(27, "feat/br5", &head2, &old_base);
        bed2.add_accept_review("rev-27", 27, &head2);
        let m2 = bed2.req(&req_body(27, &head2)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        bed2.prs.get_mut(&27).unwrap().rest_base_ref = Some("release-v1".to_owned());
        let out2 = bed2.run_all().unwrap();
        assert_eq!(out2.exit, 11, "{}", out2.value);
        assert_eq!(bed2.store.merges[&m2]["outcome"], "failed");
        assert_eq!(bed2.store.merges[&m2]["detail"], "base_differs");
        assert!(
            !bed2
                .gh_calls
                .iter()
                .any(|c| c.contains(&"PATCH".to_owned()))
        );
        assert!(bed2.git_pushes.is_empty());

        // (f3) Base branch changed during R7 check -> R9 GH013 force-sync must NOT PATCH it back.
        let repo3 = BareRepo::new("r25-base-ref-r9");
        let head3 = repo3.commit_from("main", "feat/br9", "a.txt", "pr\n", "pr");
        let tip3 = repo3.commit_on("main", "b.txt", "main\n", "main");
        repo3.install_pre_receive(
            "#!/bin/sh\nwhile read o n r; do\n  if [ \"$r\" = \"refs/heads/main\" ]; then\n    echo 'remote: error: GH013: Changes must be made through a pull request.' >&2\n    exit 1\n  fi\ndone\nexit 0\n",
        );
        let mut bed3 = Bed::new(&repo3);
        bed3.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip3);
        bed3.add_pr(28, "feat/br9", &head3, &tip3);
        bed3.add_accept_review("rev-28", 28, &head3);
        bed3.set_commit_check_success();
        let m3 = bed3.req(&req_body(28, &head3)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        // Change base ref on REST reads after the R5 check succeeds (simulated via on_check_poll
        // is not able to touch prs, so start as already-started merge in FakeStore and hit R9).
        let cand3 = match ap::merge::build_candidate(
            &mut Host,
            repo3.work.to_str().unwrap(),
            &ap::merge::CandidateSpec {
                repository: REPO,
                pull_request: 28,
                head_branch: "feat/br9",
                merge_key: &m3,
                tip: &tip3,
                head: &head3,
            },
        )
        .unwrap()
        {
            ap::merge::CandidateBuild::Built(b) => b,
            ap::merge::CandidateBuild::Conflict => panic!("expected clean"),
        };
        let m_rec = bed3.store.merges.get_mut(&m3).unwrap();
        m_rec["status"] = json!("started");
        m_rec["mode"] = json!("machine_merge");
        m_rec["base"] = json!(tip3);
        m_rec["candidate"] = json!(cand3.candidate);
        m_rec["candidate_tree"] = json!(cand3.candidate_tree);
        m_rec["started_at"] = json!(format_utc(bed3.wall_base_secs));
        bed3.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
            FakeStore::obj_id("merge", &m3);
        bed3.prs.get_mut(&28).unwrap().rest_base_ref = Some("release-v1".to_owned());
        let out3 = bed3.run_all().unwrap();
        assert_eq!(out3.exit, 11, "{}", out3.value);
        assert_eq!(bed3.store.merges[&m3]["outcome"], "failed");
        assert_eq!(bed3.store.merges[&m3]["detail"], "base_differs");
        assert!(
            !bed3
                .gh_calls
                .iter()
                .any(|c| c.contains(&"PATCH".to_owned()))
        );
        assert!(bed3.store.trunks[TRUNK_KEY]["active_merge"].is_null());
    }

    // (g) `mergeable_state: "unknown"` continues polling even if `mergeable` carries a boolean.
    {
        let repo = BareRepo::new("r25-unknown-state");
        let head = repo.commit_from("main", "feat/unk", "a.txt", "pr\n", "pr");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(29, "feat/unk", &head, &tip);
        bed.prs.get_mut(&29).unwrap().mergeable_states = VecDeque::from([
            (Some(true), Some("unknown".to_owned())),
            (Some(false), Some("dirty".to_owned())),
        ]);
        bed.add_accept_review("rev-29", 29, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(29, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "conflict");
        assert!(bed.git_pushes.is_empty());
    }
}

// spec: specs/ap/merge.md#R25
#[test]
fn r25_r2_preflight_expiry_missing_base_ref_and_missing_tree_sha() {
    // 1. Repeated REST API errors (HTTP 403 on GET, HTTP 422 on PATCH) retry within
    //    `merge.check_minutes` and close `failed` (`github_preflight_failed`) once expired,
    //    unblocking the next queued merge on the same trunk.
    {
        let repo = BareRepo::new("r25-api-expiry-get");
        let head1 = repo.commit_from("main", "feat/err1", "a.txt", "p1\n", "p1");
        let head2 = repo.commit_from("main", "feat/err2", "c.txt", "p2\n", "p2");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(31, "feat/err1", &head1, &tip);
        bed.add_pr(32, "feat/err2", &head2, &tip);
        bed.prs.get_mut(&31).unwrap().rest_get_error = Some("HTTP 403 Forbidden".to_owned());
        bed.add_accept_review("rev-31", 31, &head1);
        bed.add_accept_review("rev-32", 32, &head2);
        bed.set_commit_check_success();

        let m1 = bed.req(&req_body(31, &head1)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        bed.clock += Duration::from_secs(1);
        let m2 = bed.req(&req_body(32, &head2)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();

        // Within check_minutes: transient error exits 12 and keeps m1 queued.
        bed.clock = Duration::from_secs(60);
        let early = bed.run_all().unwrap();
        assert_eq!(early.exit, 12, "{}", early.value);
        assert_eq!(bed.store.merges[&m1]["status"], "queued");

        // Past check_minutes: m1 closes failed so m2 is not blocked indefinitely.
        bed.clock = Duration::from_secs(90 * 60);
        let expired = bed.run_all().unwrap();
        assert_eq!(expired.exit, 11, "{}", expired.value);
        assert_eq!(bed.store.merges[&m1]["status"], "closed");
        assert_eq!(bed.store.merges[&m1]["outcome"], "failed");
        assert_eq!(bed.store.merges[&m1]["detail"], "github_preflight_failed");
        assert!(bed.git_pushes.is_empty());

        let next = bed.run_all().unwrap();
        assert_eq!(next.exit, 0, "{}", next.value);
        assert_eq!(bed.store.merges[&m2]["outcome"], "landed");
    }

    // 1b. Repeated HTTP 422 on PATCH also expires after `merge.check_minutes`.
    {
        let repo = BareRepo::new("r25-api-expiry-patch");
        let old_base = repo.tip("main");
        let head = repo.commit_from("main", "feat/err422", "a.txt", "p\n", "p");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(33, "feat/err422", &head, &old_base);
        bed.prs.get_mut(&33).unwrap().rest_patch_error =
            Some("HTTP 422 Validation Failed".to_owned());
        bed.add_accept_review("rev-33", 33, &head);
        let m = bed.req(&req_body(33, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        bed.clock = Duration::from_secs(90 * 60);
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 11, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "failed");
        assert_eq!(bed.store.merges[&m]["detail"], "github_preflight_failed");
        assert!(bed.git_pushes.is_empty());
    }

    // 2. Missing `.base.ref` in REST response must fail closed and NEVER send PATCH.
    {
        let repo = BareRepo::new("r25-missing-base-ref");
        let old_base = repo.tip("main");
        let head = repo.commit_from("main", "feat/nobase", "a.txt", "p\n", "p");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(34, "feat/nobase", &head, &old_base);
        bed.prs.get_mut(&34).unwrap().omit_rest_base_ref = true;
        bed.add_accept_review("rev-34", 34, &head);
        let m = bed.req(&req_body(34, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();

        let early = bed.run_all().unwrap();
        assert_eq!(early.exit, 12, "{}", early.value);
        assert_eq!(
            early.value["merges"][0]["error"]["detail"],
            "missing_base_ref"
        );
        assert!(
            !bed.gh_calls.iter().any(|c| c.contains(&"PATCH".to_owned())),
            "missing .base.ref must never send PATCH: {:?}",
            bed.gh_calls
        );
        assert!(bed.git_pushes.is_empty());

        // Also expires past check_minutes without ever calling PATCH.
        bed.clock = Duration::from_secs(90 * 60);
        let expired = bed.run_all().unwrap();
        assert_eq!(expired.exit, 11, "{}", expired.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "failed");
        assert_eq!(bed.store.merges[&m]["detail"], "github_preflight_failed");
        assert!(!bed.gh_calls.iter().any(|c| c.contains(&"PATCH".to_owned())));
    }

    // 3. Matching-parent `merge_commit_sha` whose `/tree/sha` is missing must NOT report
    //    `github_tree_differs` conflict; proceeds and lands cleanly.
    {
        let repo = BareRepo::new("r25-missing-tree-sha");
        let head = repo.commit_from("main", "feat/notree", "a.txt", "pr\n", "pr");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(35, "feat/notree", &head, &tip);
        let mc = "5".repeat(40);
        let pr = bed.prs.get_mut(&35).unwrap();
        pr.mergeable_states = VecDeque::from([(Some(true), Some("behind".to_owned()))]);
        pr.merge_commit_sha = Some(mc.clone());
        bed.git_commits.insert(
            mc,
            json!({
                "parents": [{"sha": tip}, {"sha": head}],
            }),
        );
        bed.add_accept_review("rev-35", 35, &head);
        bed.set_commit_check_success();
        let m = bed.req(&req_body(35, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 0, "{}", out.value);
        assert_eq!(bed.store.merges[&m]["outcome"], "landed");
    }

    // 4. `stage_token_unreadable` still fails closed even after `merge.check_minutes`.
    {
        let repo = BareRepo::new("r25-stage-token-fail-closed");
        let head = repo.commit_from("main", "feat/stfc", "a.txt", "pr\n", "pr");
        let tip = repo.commit_on("main", "b.txt", "main\n", "main");
        let mut bed = Bed::new(&repo);
        bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
        bed.add_pr(36, "feat/stfc", &head, &tip);
        bed.add_accept_review("rev-36", 36, &head);
        let m = bed.req(&req_body(36, &head)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();
        // Configure stage_tokens pointing to a missing file AFTER queuing (read_pr fails closed
        // with stage_token_unreadable; merge must remain queued, not closed).
        let mut policy: Value =
            serde_json::from_str(&fs::read_to_string(&repo.policy).unwrap()).unwrap();
        policy["units"]["github"] = json!({
            "stage_tokens": { REPO: repo.root.join("missing.token").to_str().unwrap() }
        });
        fs::write(&repo.policy, policy.to_string()).unwrap();
        bed.clock = Duration::from_secs(90 * 60);
        let out = bed.run_all().unwrap();
        assert_eq!(out.exit, 12, "{}", out.value);
        assert_eq!(
            out.value["merges"][0]["error"]["code"],
            "stage_token_unreadable"
        );
        assert_eq!(bed.store.merges[&m]["status"], "queued");
    }
}
