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
    is_draft: bool,
    /// `gh pr view` fails.
    view_fails: bool,
    /// Sequence of `.base.sha` values returned by GET `repos/<r>/pulls/<n>`.
    base_shas: VecDeque<String>,
    /// Value written into `base_shas` on PATCH (None = keep current/stale).
    patch_syncs_to: Option<String>,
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

#[derive(Clone)]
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
    applied_actions: Vec<(String, String, Value)>,
    /// When set, a `search` for open merges returns this object instead of filtering to open ones
    /// after `closed_once` becomes true (simulates a stale read naming the served merge first).
    stale_first_after_close: Option<String>,
    /// When true, a `search` for open merges refuses `store_busy` once a merge has closed.
    fail_open_search_after_close: bool,
    /// When true, a `search` for holds refuses `store_busy`.
    fail_hold_search: bool,
    /// When true, a `search` for reviews is refused.
    refuse_review_search: bool,
    /// When true, `action validate` returns an answer without `result.valid`.
    malformed_validate: bool,
    closed_once: bool,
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
            applied_actions: vec![],
            stale_first_after_close: None,
            fail_open_search_after_close: false,
            fail_hold_search: false,
            refuse_review_search: false,
            malformed_validate: false,
            closed_once: false,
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
        if let Some(pair) = clause.get("ge").and_then(Value::as_array) {
            let v = fields.get(pair[0].as_str().unwrap());
            return v.and_then(Value::as_str) >= pair[1].as_str();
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
                if kind == "hold" && self.fail_hold_search {
                    return json!({"status": "refused", "code": "store_busy"});
                }
                let clauses = input["where"]["all"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if kind == "review" && self.refuse_review_search {
                    return json!({"status": "refused", "code": "store_unavailable"});
                }
                let is_open_merge_search = kind == "merge"
                    && clauses.iter().any(|c| {
                        c["in"]
                            .as_array()
                            .is_some_and(|a| a.first().and_then(Value::as_str) == Some("status"))
                    });
                if is_open_merge_search && self.closed_once && self.fail_open_search_after_close {
                    return json!({"status": "refused", "code": "store_busy"});
                }
                let mut objs: Vec<Value> = self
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
                if is_open_merge_search
                    && self.closed_once
                    && let Some(stale_key) = self.stale_first_after_close.as_deref()
                    && let Some(sf) = self.merges.get(stale_key)
                {
                    let mut stale = sf.clone();
                    stale["status"] = json!("started");
                    objs.retain(|o| o["id"]["native_key"].as_str() != Some(stale_key));
                    objs.insert(
                        0,
                        json!({
                            "id": Self::obj_id("merge", stale_key),
                            "head": {"fields": Self::wrap_fields(&stale)},
                        }),
                    );
                }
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
                if self.malformed_validate {
                    return json!({"status": "ok", "result": {}});
                }
                let action = input["action_type"].as_str().unwrap();
                let params = &input["parameters"];
                if action == "request_merge" {
                    // The criteria of the apply, judged on a copy: nothing is written.
                    let role = input["role"].as_str().unwrap_or("");
                    let said = self.clone().apply_action(action, role, params, &now_str);
                    let Some(failed) = said["failed"].as_array() else {
                        return match said["status"] == "refused" {
                            true => said,
                            false => {
                                json!({"status": "ok", "result": {"valid": true, "criteria": []}})
                            }
                        };
                    };
                    let criteria: Vec<Value> = failed
                        .iter()
                        .map(|c| json!({"code": c, "passed": false}))
                        .collect();
                    return json!({"status": "ok", "result": {"valid": false, "criteria": criteria}});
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
                self.closed_once = true;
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
                m["status"] = json!("closed");
                m["outcome"] = p["outcome"].clone();
                m["closed_at"] = json!(now);
                for opt in ["overlap_files", "overlap_guarded", "detail"] {
                    if let Some(v) = p.get(opt) {
                        m[opt] = v.clone();
                    }
                }
                self.closed_once = true;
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

/// The workflow run of each node of a pull request's checks: its event, the time it was made and its
/// job, whose id grows with the place. A node without a workflow run has none.
fn runs_of_nodes(nodes: &Value) -> Vec<(&str, String, Value)> {
    let lower = |v: &Value| json!(v.as_str().map(str::to_ascii_lowercase));
    let nodes = nodes.as_array().unwrap().iter().zip(1_u64..);
    nodes
        .filter_map(|(n, id)| {
            let run = &n["checkSuite"]["workflowRun"];
            let made = run["createdAt"].as_str().or(n["startedAt"].as_str());
            let job = json!({"id": id, "name": n["name"], "status": lower(&n["status"]),
                "conclusion": lower(&n["conclusion"]), "steps": [{}], "run_url": run["url"]});
            let made = made.unwrap_or("2026-12-10T00:00:00Z").to_owned();
            Some((run["event"].as_str()?, made, job))
        })
        .collect()
}

struct Bed<'a> {
    repo: &'a BareRepo,
    store: FakeStore,
    prs: BTreeMap<u64, FakePr>,
    /// The checks of a candidate in `machine_merge` mode, keyed by commit SHA (or `"*"` default).
    commit_checks: BTreeMap<String, VecDeque<Value>>,
    /// The job of a run that a person started by hand on every candidate, newer than its push run.
    manual_run: Option<Value>,
    /// The checks of each head as the last reading of its pull request gave them, by head: the runs
    /// of the event `pull_request` that the Actions API lists.
    head_checks: BTreeMap<String, Value>,
    /// Entries of the list of a branch's pull requests beside those of `prs`.
    other_pulls: Vec<Value>,
    /// The jobs of the runs listed, by unique run id.
    run_jobs: BTreeMap<u64, Value>,
    next_run_id: u64,
    /// What GitHub says to every read of the runs in place of them: its stdout and stderr.
    actions_say: Option<(&'static str, &'static str)>,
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
    systemctl_fail_unit: Option<String>,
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
            commit_checks: BTreeMap::new(),
            manual_run: None,
            head_checks: BTreeMap::new(),
            other_pulls: vec![],
            run_jobs: BTreeMap::new(),
            next_run_id: 700,
            actions_say: None,
            status_posts: vec![],
            status_post_fails: false,
            gh_calls: vec![],
            env_calls: vec![],
            git_pushes: vec![],
            systemctl_calls: vec![],
            systemctl_ok: true,
            systemctl_fail_unit: None,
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
                is_draft: false,
                view_fails: false,
                review_threads: vec![],
                review_threads_fail: false,
                review_threads_unread: 0,
                base_shas: VecDeque::from([base_sha.to_owned()]),
                patch_syncs_to: Some(self.repo.tip("main")),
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

    /// The answer of the Actions API that lists `runs` (event, time made, the one job) of `commit`.
    fn list_runs(&mut self, commit: &str, runs: Vec<(&str, String, Value)>) -> Reply {
        let mut listed = vec![];
        let branch = self.prs.values().find(|p| p.head_oid == commit);
        let branch = branch.map(|p| p.head_ref.clone());
        for (event, made, mut job) in runs {
            let id = self.next_run_id;
            self.next_run_id += 1;
            job["run_attempt"] = json!(1);
            let url = job.get("run_url").cloned();
            let url = url.unwrap_or_else(|| json!("https://github.com/o/r/actions/runs/777"));
            listed.push(
                json!({"id": id, "head_sha": commit, "event": event, "created_at": made,
                "path": ".github/workflows/rust.yml", "status": job["status"],
                "conclusion": job["conclusion"], "html_url": url, "run_attempt": 1,
                "head_branch": branch, "head_repository": {"full_name": REPO}}),
            );
            self.run_jobs.insert(id, job);
        }
        let list = json!({"total_count": listed.len(), "workflow_runs": listed});
        let bytes = serde_json::to_vec(&list).unwrap();
        Reply {
            success: true,
            exit: Some(0),
            stdout: bytes.clone(),
            bytes,
        }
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

    fn run_trunk(&mut self, trunk: &str) -> Result<merge::Output, Failure> {
        merge::execute(self, &os_args(&["run", "--trunk", trunk]), b"")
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
            let fail_this = !self.systemctl_ok
                || self
                    .systemctl_fail_unit
                    .as_deref()
                    .is_some_and(|u| argv.iter().any(|a| a == u));
            return Ok(Reply {
                success: !fail_this,
                exit: Some(if fail_this { 5 } else { 0 }),
                stdout: vec![],
                bytes: if fail_this {
                    b"Unit start failed.".to_vec()
                } else {
                    vec![]
                },
            });
        }
        if program == "gh" {
            self.gh_calls.push(argv.to_vec());
            if argv.starts_with(&["pr".into(), "view".into()]) {
                let num: u64 = argv[2].parse().unwrap();
                let pr = self.prs.get(&num).expect("pr exists");
                if pr.view_fails {
                    return Ok(Reply {
                        success: false,
                        exit: Some(1),
                        stdout: vec![],
                        bytes: b"HTTP 502".to_vec(),
                    });
                }
                let v = json!({
                    "state": pr.state,
                    "baseRefName": pr.base_ref,
                    "headRefName": pr.head_ref,
                    "headRefOid": pr.head_oid,
                    "isCrossRepository": pr.is_cross_repository,
                    "isDraft": pr.is_draft,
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
                    self.head_checks.insert(pr.head_oid.clone(), checks);
                    let changes = pr.base_changed.map(|t| json!({"createdAt": t}));
                    let changes: Vec<Value> = changes.into_iter().collect();
                    let v = json!({
                        "data": {
                            "repository": {
                                "pullRequest": {
                                    "state": pr.state,
                                    "isDraft": false,
                                    "headRefOid": pr.head_oid,
                                    "headRefName": pr.head_ref,
                                    "timelineItems": {"nodes": changes},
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
                if argv.len() == 2 && argv[1].contains("/pulls?state=all&head=o%3A") {
                    let branch = argv[1].split("&head=o%3A").nth(1).unwrap();
                    let branch = branch.split('&').next().unwrap();
                    let own = self.prs.iter().filter(|(_, p)| p.head_ref == branch);
                    let own = own.map(|(n, p)| {
                        json!({"number": n, "created_at": "2026-12-09T00:00:00Z",
                            "closed_at": null, "head": {"ref": branch, "sha": p.head_oid}})
                    });
                    let all: Vec<Value> = own.chain(self.other_pulls.clone()).collect();
                    let bytes = serde_json::to_vec(&all).unwrap();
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
                    let sha = if pr.base_shas.len() > 1 {
                        pr.base_shas.pop_front().unwrap()
                    } else {
                        pr.base_shas.front().cloned().unwrap_or_default()
                    };
                    let bytes = serde_json::to_vec(&json!({"base": {"sha": sha}})).unwrap();
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        stdout: bytes.clone(),
                        bytes,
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
                if argv.len() == 2 && argv[1].contains("/jobs?filter=latest&") {
                    let id = argv[1].split("/actions/runs/").nth(1).unwrap();
                    let id: u64 = id.split('/').next().unwrap().parse().unwrap();
                    let bytes = serde_json::to_vec(&json!({"total_count": 1,
                        "jobs": [self.run_jobs[&id]]}))
                    .unwrap();
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        stdout: bytes.clone(),
                        bytes,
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
                if argv.len() == 2 && argv[1].contains("/actions/runs?head_sha=") {
                    if let Some((stdout, stderr)) = self.actions_say {
                        let said = if stdout.is_empty() { stderr } else { stdout };
                        return Ok(Reply {
                            success: false,
                            exit: Some(1),
                            stdout: stdout.as_bytes().to_vec(),
                            bytes: said.as_bytes().to_vec(),
                        });
                    }
                    let commit = argv[1].split("?head_sha=").nth(1).unwrap();
                    let commit = commit.split('&').next().unwrap().to_owned();
                    if let Some(nodes) = self.head_checks.get(&commit).cloned() {
                        return Ok(self.list_runs(&commit, runs_of_nodes(&nodes)));
                    }
                    if let Some(jump) = self.check_read_jumps.pop_front() {
                        self.clock += Duration::from_secs(jump);
                    }
                    if let Some(mut hook) = self.on_check_poll.take() {
                        hook(&mut self.store);
                    }
                    let lookup_key = if self.commit_checks.contains_key(&commit) {
                        commit.clone()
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
                    // One workflow run, whose latest attempt holds the newest of these checks.
                    let latest = v["check_runs"].as_array().unwrap().iter();
                    let latest = latest.max_by_key(|c| c["id"].as_u64());
                    let run =
                        latest.map(|c| ("push", "2026-12-10T00:00:00Z".to_owned(), c.clone()));
                    let manual = self.manual_run.clone();
                    let manual = manual
                        .map(|job| ("workflow_dispatch", "2026-12-10T00:01:00Z".to_owned(), job));
                    return Ok(self.list_runs(&commit, run.into_iter().chain(manual).collect()));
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
    assert!(bed.systemctl_calls.is_empty(), "{:?}", bed.systemctl_calls);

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

/// A completed run of `rust` on the head of a pull request, its workflow run made at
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
    // Another job that passed does not stand for `rust`.
    let mut other = passed.clone();
    other["name"] = json!("lint");
    let mut no_run = passed.clone();
    no_run["checkSuite"]["workflowRun"] = Value::Null;
    let manual = manual_node("SUCCESS", t3);

    let refused = [
        ("none", json!([]), None),
        ("others only", json!([other]), None),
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

// spec: specs/ap/gate.md#R10
/// Another pull request of the branch may have made the green run: the request is refused with the
/// cause and the way forward, and a merge that waits for the check closes without landing.
#[test]
fn a_run_of_another_pull_request_neither_queues_nor_lands() {
    let repo = BareRepo::new("two-prs");
    let base = repo.tip("main");
    let head = repo.commit_on("feat/two", "a.txt", "new a\n", "pr change");
    let mut bed = Bed::new(&repo);
    bed.add_pr(10, "feat/two", &head, &base);
    bed.add_accept_review("rev-10", 10, &head);
    let other = json!({"number": 11, "created_at": "2026-12-09T23:59:57Z",
        "closed_at": "2026-12-09T23:59:58Z", "head": {"ref": "feat/two", "sha": head}});
    bed.other_pulls = vec![other.clone()];
    let err = bed.req(&req_body(10, &head)).unwrap_err();
    assert_eq!((err.code, err.field.as_str()), ("check_not_passed", "head"));
    let entry = &err.detail["checks"][0];
    assert_eq!(entry["state"], "AMBIGUOUS", "{entry}");
    assert_eq!(entry["cause"], "other_pull_request");
    assert_eq!(entry["pull_requests"], json!([11]));
    assert!(
        entry["hint"]
            .as_str()
            .unwrap()
            .contains("push a new commit")
    );
    assert!(bed.store.applied_actions.is_empty());

    // Queued while it was alone, and the other one made its run before the train read the check.
    bed.other_pulls.clear();
    let out = bed.req(&req_body(10, &head)).unwrap();
    let key = out.value["merge"].as_str().unwrap().to_owned();
    bed.other_pulls = vec![other];
    bed.run_once().unwrap();
    let merge = &bed.store.merges[&key];
    assert_eq!(merge["outcome"], "check_failed", "{merge}");
    assert_eq!(merge["check_conclusion"], "ambiguous");
    assert_eq!(merge["detail"], "other_pull_request:11");
    assert_eq!(repo.tip("main"), base);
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
    let busy = bed.run_trunk(TRUNK_KEY).unwrap();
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
    let rest = bed.run_trunk(TRUNK_KEY).unwrap();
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

    // Each run tries one merge of the trunk: two exit 13 while another waits, the third exits 11.
    let mut exits = vec![];
    for _ in 0..3 {
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
        exits.push(out.exit);
    }
    assert_eq!(exits, vec![13, 13, 11]);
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

    // One merge a run: the first tries PR #1 only (conflict, exit 13 since PR #2 waits first);
    // the conflict does not hold PR #2, which the next run lands (exit 0).
    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 13, "{}", out.value);
    assert_eq!(bed.store.merges[&m1]["outcome"], "conflict");
    assert_eq!(bed.store.merges[&m2]["status"], "queued");
    let out = bed.run_trunk(TRUNK_KEY).unwrap();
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

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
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

// spec: specs/ap/gate.md#R6
/// A run started by hand on a candidate leaves gates out: newer than the push run and green or still
/// pending, it does not stand for the red push run, and red it does not fail a green one.
#[test]
fn a_manual_run_never_judges_a_candidate() {
    let job = |status: &str, conclusion: Value| json!({"id": 5, "name": "rust", "status": status, "conclusion": conclusion});
    for (label, push, manual, outcome) in [
        (
            "green",
            "failure",
            job("completed", json!("success")),
            "check_failed",
        ),
        (
            "pending",
            "failure",
            job("in_progress", Value::Null),
            "check_failed",
        ),
        (
            "red",
            "success",
            job("completed", json!("failure")),
            "landed",
        ),
    ] {
        let repo = BareRepo::new(&format!("manual-{label}"));
        let mut run = job("completed", json!(push));
        run["id"] = json!(1);
        let (mut bed, m, tip) = rerun_bed(&repo, 7, &[vec![run]]);
        bed.manual_run = Some(manual);
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
        let merge = &bed.store.merges[&m];
        assert_eq!(merge["outcome"], outcome, "{label}: {}", out.value);
        assert_eq!(merge["check_conclusion"], push, "{label}: {}", out.value);
        assert_eq!(repo.tip("main") == tip, push == "failure", "{label}");
    }
}

const RERUN_PATH: &str = "repos/o/r/actions/runs/777/rerun-failed-jobs";

/// A job `rust` of the candidate as the Actions API lists it: its id is that of its check run.
fn rust_run(id: u64, status: &str, conclusion: Value) -> Value {
    json!({"id": id, "name": "rust", "status": status, "conclusion": conclusion,
        "html_url": format!("https://github.com/o/r/actions/runs/777/job/{id}"),
        "app": {"id": 15368, "slug": "github-actions"}})
}

/// A machine merge of pull request `n` with the given jobs `rust` at each reading, in order.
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
    let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
    // The rerun is waited for inside the same check window (three 10 s polls).
    assert!(bed.clock >= Duration::from_secs(30));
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
    let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
    let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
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

    let out2 = bed2.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
fn r10_extra_commit_syncs_trunk_and_deliver_starts() {
    let repo = BareRepo::new("r10");
    let head = repo.commit_from("main", "feat/r10", "a.txt", "r10\n", "r10");
    let tip = repo.commit_on("main", "b.txt", "main r10\n", "main r10");

    let mut bed = Bed::new(&repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
    bed.add_pr(20, "feat/r10", &head, &tip);
    bed.add_accept_review("rev-20", 20, &head);
    bed.set_commit_check_success();
    // Another commit lands right after our candidate before R10 reads back.
    bed.land_extra_after_push = Some(("b.txt", "after ours\n", "later commit"));
    let m = bed.req(&req_body(20, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(bed.store.merges[&m]["outcome"], "landed");
    let expected_cand = bed.store.merges[&m]["candidate"].as_str().unwrap();
    assert_eq!(bed.store.merges[&m]["merged_commit"], expected_cand);
    // Trunk tip was synced to the commit that landed AFTER ours!
    let final_tip = repo.tip("main");
    assert_ne!(final_tip, expected_cand);
    assert_eq!(bed.store.trunks[TRUNK_KEY]["tip"], final_tip);
    assert!(bed.store.trunks[TRUNK_KEY]["active_merge"].is_null());
    assert!(bed.systemctl_calls.contains(&vec![
        "start".into(),
        "--no-block".into(),
        "ap-deliver.service".into()
    ]));
    assert!(!repo.has_branch(&format!("train/{m}")));

    // Requesting the same head again after it landed -> `already_landed`.
    let err = bed.req(&req_body(20, &head)).unwrap_err();
    assert_eq!(err.code, "already_landed");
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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

    // 2. Request again and run -> guarded overlap closes `needs_approval` with the trunk tip.
    bed.env_role = None;
    let m_need = bed.req(&r).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let run1 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(run1.exit, 11, "{}", run1.value);
    assert_eq!(bed.store.merges[&m_need]["outcome"], "needs_approval");
    assert_eq!(bed.store.merges[&m_need]["overlap_files"], 1);
    assert_eq!(bed.store.merges[&m_need]["overlap_guarded"], true);
    assert_eq!(bed.store.merges[&m_need]["detail"], tip);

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

    // 4. Approve by intent's Lead -> another guarded change on main asks again; a later unguarded
    //    change on main after re-approval still lands.
    let app_stale = bed
        .approve(&json!({
            "merge": m_need,
            "agent": "lead",
            "session": "lead-sess-1",
            "reason": "disjoint lines in guarded.txt verified",
        }))
        .unwrap();
    assert_eq!(app_stale.exit, 0);
    let m_stale = app_stale.value["merge"].as_str().unwrap().to_owned();
    let tip_moved = repo.commit_on(
        "main",
        "guarded.txt",
        "line1\nline2\nline3-main\nline4\nline5-main\n",
        "main edits line3 after approval",
    );
    bed.prs.get_mut(&50).unwrap().patch_syncs_to = Some(tip_moved.clone());
    bed.clock += Duration::from_secs(5);
    let run_stale = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(run_stale.exit, 11, "{}", run_stale.value);
    assert_eq!(bed.store.merges[&m_stale]["outcome"], "needs_approval");
    assert_eq!(bed.store.merges[&m_stale]["overlap_files"], 1);
    assert_eq!(bed.store.merges[&m_stale]["overlap_guarded"], true);
    assert_eq!(bed.store.merges[&m_stale]["detail"], tip_moved);

    // Approving an older refusal after a newer refusal closed must be refused naming the newest key.
    let stale_err = bed
        .approve(&json!({
            "merge": m_need,
            "agent": "lead",
            "session": "lead-sess-1",
            "reason": "stale retry of older refusal",
        }))
        .unwrap_err();
    assert_eq!(
        (stale_err.code, stale_err.field.as_str(), stale_err.detail),
        ("merge_not_newest", "merge", json!(m_stale))
    );
    assert!(
        bed.store.merges.values().all(|m| m["status"] == "closed"),
        "refused stale approval must not queue a merge"
    );

    // A plain request refused at a newer tip also supersedes an earlier refusal.
    let tip_plain = repo.commit_on(
        "main",
        "guarded.txt",
        "line1\nline2\nline3-main2\nline4\nline5-main\n",
        "main edits line3 again before plain request",
    );
    bed.prs.get_mut(&50).unwrap().patch_syncs_to = Some(tip_plain.clone());
    bed.clock += Duration::from_secs(5);
    let m_plain = bed.req(&r).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let run_plain = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(run_plain.exit, 11, "{}", run_plain.value);
    assert_eq!(bed.store.merges[&m_plain]["outcome"], "needs_approval");
    assert_eq!(bed.store.merges[&m_plain]["detail"], tip_plain);

    let superseded_err = bed
        .approve(&json!({
            "merge": m_stale,
            "agent": "lead",
            "session": "lead-sess-1",
            "reason": "stale approval of refusal superseded by plain request",
        }))
        .unwrap_err();
    assert_eq!(
        (
            superseded_err.code,
            superseded_err.field.as_str(),
            superseded_err.detail
        ),
        ("merge_not_newest", "merge", json!(m_plain))
    );
    assert!(
        bed.store.merges.values().all(|m| m["status"] == "closed"),
        "refused superseded approval must not queue a merge"
    );

    let app = bed
        .approve(&json!({
            "merge": m_plain,
            "agent": "lead",
            "session": "lead-sess-1",
            "reason": "line3-main2 edit in guarded.txt verified",
        }))
        .unwrap();
    assert_eq!(app.exit, 0);
    let m_ok = app.value["merge"].as_str().unwrap().to_owned();
    let tip_unguarded = repo.commit_on(
        "main",
        "a.txt",
        "base a\nmain unguarded\n",
        "main edits unguarded file after approval",
    );
    bed.prs.get_mut(&50).unwrap().patch_syncs_to = Some(tip_unguarded);
    let run2 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(run2.exit, 0, "{}", run2.value);
    assert_eq!(bed.store.merges[&m_ok]["outcome"], "landed");

    // 5. Approve of a merge WITHOUT an intent requires role `lead` (Decision 7).
    let head2 = repo.commit_from(
        "main",
        "feat/guard2",
        "guarded.txt",
        "line1-pr2\nline2\nline3-main2\nline4\nline5-main\n",
        "pr2",
    );
    let tip2 = repo.commit_on(
        "main",
        "guarded.txt",
        "line1-pr\nline2\nline3-main2\nline4\nline5-main2\n",
        "main2",
    );
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip2);
    bed.add_pr(51, "feat/guard2", &head2, &tip2);
    bed.add_accept_review("rev-51", 51, &head2);
    let m_nointent = bed.req(&req_body(51, &head2)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    bed.run_trunk(TRUNK_KEY).unwrap();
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

fn needs_approval_merge(
    bed: &mut Bed<'_>,
    merge_key: &str,
    review_key: &str,
    pr_num: u64,
    head: &str,
    intent_key: &str,
) {
    bed.store.merges.insert(
        merge_key.to_owned(),
        json!({
            "status": "closed",
            "outcome": "needs_approval",
            "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
            "repository": REPO,
            "pull_request": pr_num,
            "head": head,
            "head_branch": "feat/approve-r13",
            "review": FakeStore::obj_id("review", review_key),
            "intent": FakeStore::obj_id("intent", intent_key),
        }),
    );
    bed.add_accept_review(review_key, pr_num, head);
}

// spec: specs/ap/merge.md#R13
#[test]
fn r13_open_intent_without_lead_approved_as_lead() {
    let repo = BareRepo::new("r13-open-nolead-ok");
    let mut bed = Bed::new(&repo);
    let head = "b".repeat(40);
    bed.store
        .intents
        .insert("int-open".to_owned(), json!({"status": "confirmed"}));
    needs_approval_merge(&mut bed, "m-open-1", "rev-open-1", 61, &head, "int-open");

    bed.env_role = None;
    let ok_absent = bed
        .approve(&json!({
            "merge": "m-open-1",
            "agent": "lead",
            "session": "s-approver-1",
            "reason": "overlap reviewed without env role",
        }))
        .unwrap();
    assert_eq!(ok_absent.exit, 0, "{}", ok_absent.value);
    let new_1 = ok_absent.value["merge"].as_str().unwrap();
    assert_eq!(bed.store.merges[new_1]["approved_by"], "s-approver-1");
    assert_eq!(
        bed.store.merges[new_1]["approval_reason"],
        "overlap reviewed without env role"
    );

    bed.store.intents.insert(
        "int-open-empty".to_owned(),
        json!({"status": "assumed", "lead_session": ""}),
    );
    needs_approval_merge(
        &mut bed,
        "m-open-2",
        "rev-open-2",
        62,
        &head,
        "int-open-empty",
    );
    bed.env_role = Some("lead".to_owned());
    let ok_lead = bed
        .approve(&json!({
            "merge": "m-open-2",
            "agent": "lead",
            "session": "s-approver-2",
            "reason": "overlap reviewed as lead",
        }))
        .unwrap();
    assert_eq!(ok_lead.exit, 0, "{}", ok_lead.value);
    let new_2 = ok_lead.value["merge"].as_str().unwrap();
    assert_eq!(bed.store.merges[new_2]["approved_by"], "s-approver-2");
    assert_eq!(
        bed.store.merges[new_2]["approval_reason"],
        "overlap reviewed as lead"
    );
}

// spec: specs/ap/merge.md#R13
#[test]
fn r13_open_intent_without_lead_refused_as_dispatch() {
    let repo = BareRepo::new("r13-open-nolead-dispatch");
    let mut bed = Bed::new(&repo);
    let head = "c".repeat(40);
    bed.store
        .intents
        .insert("int-open".to_owned(), json!({"status": "confirmed"}));
    needs_approval_merge(&mut bed, "m-open-d", "rev-open-d", 63, &head, "int-open");

    bed.env_role = Some("dispatch".to_owned());
    let err = bed
        .approve(&json!({
            "merge": "m-open-d",
            "agent": "dispatch",
            "session": "s-dispatch",
            "reason": "dispatch cannot approve",
        }))
        .unwrap_err();
    assert_eq!((err.code, err.field.as_str()), ("not_the_lead", "role"));
    assert!(bed.store.applied_actions.is_empty());
}

// spec: specs/ap/merge.md#R13
#[test]
fn r13_met_and_retired_intents_approved_by_role_lead() {
    for (idx, status) in ["met", "retired"].into_iter().enumerate() {
        let repo = BareRepo::new(&format!("r13-closed-{status}"));
        let mut bed = Bed::new(&repo);
        let head = if idx == 0 { "d" } else { "e" }.repeat(40);
        let intent_key = format!("int-{status}");
        let merge_key = format!("m-{status}");
        let review_key = format!("rev-{status}");
        let pr_num = 64 + idx as u64;
        bed.store.intents.insert(
            intent_key.clone(),
            json!({"status": status, "lead_session": "lead-closed"}),
        );
        needs_approval_merge(
            &mut bed,
            &merge_key,
            &review_key,
            pr_num,
            &head,
            &intent_key,
        );

        // Even the closed intent's Lead must pass the role `lead` check.
        bed.env_role = Some("dispatch".to_owned());
        let err = bed
            .approve(&json!({
                "merge": merge_key,
                "agent": "lead",
                "session": "lead-closed",
                "reason": "closed intent lead under dispatch role",
            }))
            .unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str()),
            ("not_the_lead", "role"),
            "{status}"
        );
        assert!(bed.store.applied_actions.is_empty(), "{status}");

        bed.env_role = None;
        let ok = bed
            .approve(&json!({
                "merge": merge_key,
                "agent": "lead",
                "session": "s-approver",
                "reason": "overlap reviewed on closed intent",
            }))
            .unwrap();
        assert_eq!(ok.exit, 0, "{status}: {}", ok.value);
        let new_key = ok.value["merge"].as_str().unwrap();
        assert_eq!(bed.store.merges[new_key]["approved_by"], "s-approver");
        assert_eq!(
            bed.store.merges[new_key]["approval_reason"],
            "overlap reviewed on closed intent"
        );
    }
}

// spec: specs/ap/merge.md#R13
#[test]
fn r13_open_intent_with_other_lead_refused_with_detail() {
    let repo = BareRepo::new("r13-other-lead");
    let mut bed = Bed::new(&repo);
    let head = "f".repeat(40);
    bed.store.intents.insert(
        "int-other".to_owned(),
        json!({"status": "confirmed", "lead_session": "lead-other"}),
    );
    needs_approval_merge(&mut bed, "m-other", "rev-other", 66, &head, "int-other");

    bed.env_role = Some("lead".to_owned());
    let err = bed
        .approve(&json!({
            "merge": "m-other",
            "agent": "lead",
            "session": "s-caller",
            "reason": "caller is not the intent lead",
        }))
        .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str(), err.detail),
        (
            "not_the_lead",
            "session",
            json!({
                "intent": "int-other",
                "lead_session": "lead-other",
                "status": "confirmed",
                "hint": "Only this Lead approves it; name a new Lead first with `ap intent` op `lead`.",
            }),
        )
    );
    assert!(bed.store.applied_actions.is_empty());
}

// spec: specs/ap/merge.md#R13
#[test]
fn r13_unknown_intent_refused_with_detail() {
    let repo = BareRepo::new("r13-unknown-intent");
    let mut bed = Bed::new(&repo);
    let head = "1".repeat(40);
    needs_approval_merge(
        &mut bed,
        "m-missing",
        "rev-missing",
        67,
        &head,
        "int-missing",
    );

    bed.env_role = Some("lead".to_owned());
    let err = bed
        .approve(&json!({
            "merge": "m-missing",
            "agent": "lead",
            "session": "s-caller",
            "reason": "intent does not exist",
        }))
        .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str(), err.detail),
        (
            "not_the_lead",
            "session",
            json!({
                "intent": "int-missing",
                "lead_session": Value::Null,
                "status": Value::Null,
                "hint": "A new review under an open intent is needed.",
            }),
        )
    );
    assert!(bed.store.applied_actions.is_empty());
}

// spec: specs/ap/merge.md#R5
#[test]
fn r5_two_merge_bases_and_identical_guarded_file_do_not_require_approval() {
    let repo = BareRepo::new("r5-two-base");
    // Build a two-base history where each base introduced a different guarded file, while the
    // pull request itself edits only an unguarded file.
    let _b2 = repo.commit_from(
        "main",
        "side",
        "guarded/two.txt",
        "from side\n",
        "side adds guarded/two.txt",
    );
    let _b1 = repo.commit_on(
        "main",
        "guarded/one.txt",
        "from main\n",
        "main adds guarded/one.txt",
    );
    BareRepo::git(
        &repo.work,
        &["checkout", "--quiet", "-b", "feat/two-base", "side"],
    );
    BareRepo::git(
        &repo.work,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "merge main into pr",
            "main",
        ],
    );
    fs::write(repo.work.join("a.txt"), "from pr\n").unwrap();
    BareRepo::git(&repo.work, &["add", "a.txt"]);
    BareRepo::git(&repo.work, &["commit", "--quiet", "-m", "pr edits a.txt"]);
    BareRepo::git(&repo.work, &["push", "--quiet", "origin", "feat/two-base"]);
    let head1 = BareRepo::git(&repo.work, &["rev-parse", "HEAD"]);

    repo.merge_branch_into("main", "side", "merge side into main");
    let tip1 = repo.commit_on(
        "main",
        "guarded/two.txt",
        "from side\nmain update\n",
        "main edits guarded/two.txt",
    );
    let bases = BareRepo::git(&repo.work, &["merge-base", "--all", &tip1, &head1]);
    assert_eq!(
        bases.lines().count(),
        2,
        "expected two merge bases: {bases}"
    );

    let mut bed = Bed::new(&repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip1);
    bed.add_pr(60, "feat/two-base", &head1, &tip1);
    bed.add_accept_review("rev-60", 60, &head1);
    bed.set_commit_check_success();
    let m1 = bed.req(&req_body(60, &head1)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let run1 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(run1.exit, 0, "{}", run1.value);
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m1]["overlap_files"], 0);
    assert_eq!(bed.store.merges[&m1]["overlap_guarded"], false);

    // A guarded file edited identically on main and the pull request is not an overlap.
    let _ = repo.commit_from(
        "main",
        "feat/same-guarded",
        "guarded.txt",
        "same guarded content\n",
        "pr edits guarded.txt identically",
    );
    let head2 = repo.commit_from(
        "feat/same-guarded",
        "feat/same-guarded",
        "a.txt",
        "pr edits a.txt\n",
        "pr edits a.txt",
    );
    assert_ne!(head2, tip1);
    let tip2 = repo.commit_on(
        "main",
        "guarded.txt",
        "same guarded content\n",
        "main edits guarded.txt identically",
    );
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip2);
    bed.add_pr(61, "feat/same-guarded", &head2, &tip2);
    bed.add_accept_review("rev-61", 61, &head2);
    bed.set_commit_check_success();
    let m2 = bed.req(&req_body(61, &head2)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    let run2 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(run2.exit, 0, "{}", run2.value);
    assert_eq!(bed.store.merges[&m2]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["overlap_files"], 0);
    assert_eq!(bed.store.merges[&m2]["overlap_guarded"], false);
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
            .env("AP_CALLS_LOG", "")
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
    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(bed.store.merges[&m]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m]["mode"], "up_to_date");
    assert_eq!(bed.store.merges[&m]["relevels"], 1);

    // 3. R11: Restart after up_to_date landing before `close_merge` -> closes landed without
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
    let out3 = bed3.run_trunk(TRUNK_KEY).unwrap();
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
        !lines.iter().any(|l| l.starts_with("SuccessExitStatus=")),
        "ap-merge.service must omit SuccessExitStatus"
    );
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
        .env("AP_CALLS_LOG", "")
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
        .env("AP_CALLS_LOG", "")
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
    let out = bed.run_trunk(TRUNK_KEY).unwrap();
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
fn train_dispatcher_starts_both_trunks_without_waiting_or_merging() {
    let repo = BareRepo::new("per-trunk-wait");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    // Use plain instance keys so the dispatcher starts both template units.
    let dev = bed.store.trunks.remove(DEV_KEY).unwrap();
    let main = bed.store.trunks.remove(TRUNK_KEY).unwrap();
    bed.store.trunks.insert("o-r-dev".to_owned(), dev);
    bed.store.trunks.insert("o-r-main".to_owned(), main);
    bed.store.merges.get_mut(&m1).unwrap()["trunk"] = FakeStore::obj_id("trunk", "o-r-main");
    bed.store.merges.get_mut(&m2).unwrap()["trunk"] = FakeStore::obj_id("trunk", "o-r-dev");
    bed.store.applied_actions.clear();

    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(
        out.value,
        json!({"status": "done", "started": ["o-r-dev", "o-r-main"], "not_started": [],
            "ready": {"candidates": 0, "queued": [], "skipped": {}}})
    );
    assert_eq!(
        bed.systemctl_calls,
        vec![
            vec!["start", "--no-block", "ap-merge@o-r-dev.service"],
            vec!["start", "--no-block", "ap-merge@o-r-main.service"],
        ]
    );
    assert!(
        bed.gh_calls
            .iter()
            .all(|c| !c.starts_with(&["pr".into(), "merge".into()]))
    );
    assert!(bed.store.applied_actions.is_empty());
    assert_eq!(bed.store.merges[&m1]["status"], "queued");
    assert_eq!(bed.store.merges[&m2]["status"], "queued");
}

// spec: specs/ap/merge.md#R3
#[test]
fn train_per_trunk_a_busy_trunk_is_listed_and_the_others_are_served() {
    let repo = BareRepo::new("per-trunk-busy");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    let held = hold(&repo, DEV_KEY);

    let dev_busy = bed.run_trunk(DEV_KEY).unwrap();
    assert_eq!(dev_busy.exit, 0, "{}", dev_busy.value);
    assert_eq!(dev_busy.value["status"], "busy");
    assert_eq!(
        dev_busy.value["merges"],
        json!([{"trunk": DEV_KEY, "status": "busy"}])
    );
    let main_out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(main_out.exit, 0, "{}", main_out.value);
    assert_eq!(main_out.value["merges"][0]["trunk"], TRUNK_KEY);
    assert_eq!(main_out.value["merges"][0]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["status"], "queued");

    // Every trunk busy; once the lock is released the trunk is served.
    let held_main = hold(&repo, TRUNK_KEY);
    let main_busy = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(main_busy.exit, 0);
    assert_eq!(main_busy.value["status"], "busy");
    drop(held);
    drop(held_main);
    let out = bed.run_trunk(DEV_KEY).unwrap();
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

    let dev_out = bed.run_trunk(DEV_KEY).unwrap();
    assert_eq!(dev_out.exit, 12, "{}", dev_out.value);
    assert_eq!(dev_out.value["merges"][0]["trunk"], DEV_KEY);
    assert_eq!(
        dev_out.value["merges"][0]["error"]["code"],
        "store_answer_unreadable"
    );
    let main_out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(main_out.exit, 0, "{}", main_out.value);
    assert_eq!(main_out.value["merges"][0]["trunk"], TRUNK_KEY);
    assert_eq!(main_out.value["merges"][0]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["status"], "queued");
}

// spec: specs/ap/merge.md#R1
#[test]
fn train_per_trunk_exits_0_landed_11_closed_12_error_and_13_when_more_wait() {
    // One trunk landed (0), the other closed without landing (11).
    let repo = BareRepo::new("per-trunk-exit10");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    bed.prs.get_mut(&2).unwrap().head_oid = "0".repeat(40);
    assert_eq!(bed.run_trunk(TRUNK_KEY).unwrap().exit, 0);
    assert_eq!(bed.run_trunk(DEV_KEY).unwrap().exit, 11);
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["outcome"], "head_moved");

    // Neither landed: 11 each.
    let repo = BareRepo::new("per-trunk-exit11");
    let (mut bed, m1, m2) = two_trunk_bed(&repo);
    bed.prs.get_mut(&1).unwrap().head_oid = "0".repeat(40);
    bed.prs.get_mut(&2).unwrap().head_oid = "0".repeat(40);
    assert_eq!(bed.run_trunk(TRUNK_KEY).unwrap().exit, 11);
    assert_eq!(bed.run_trunk(DEV_KEY).unwrap().exit, 11);
    assert_eq!(bed.store.merges[&m1]["outcome"], "head_moved");
    assert_eq!(bed.store.merges[&m2]["outcome"], "head_moved");

    // An error on dev gives 12 and leaves dev's queued merge untouched.
    let repo = BareRepo::new("per-trunk-exit12");
    let (mut bed, _, m2) = two_trunk_bed(&repo);
    bed.prs.get_mut(&1).unwrap().head_oid = "0".repeat(40);
    bed.store.trunks.get_mut(DEV_KEY).unwrap()["active_merge"] =
        FakeStore::obj_id("merge", "mrg-missing");
    assert_eq!(bed.run_trunk(DEV_KEY).unwrap().exit, 12);
    assert_eq!(bed.store.merges[&m2]["status"], "queued");

    // At most one merge a run: a second queued merge of main waits and exits 13.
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
    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 13, "{}", out.value);
    assert_eq!(out.value["merges"].as_array().unwrap().len(), 1);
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
    let _ = bed.run_trunk(TRUNK_KEY);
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
    let _ = bed.run_trunk(TRUNK_KEY);
    assert_eq!(count(&bed), 1, "{:?}", bed.store.findings);
}

// spec: specs/ap/merge.md#R2
#[test]
fn r2_request_refuses_unit_and_does_not_auto_carry_review_unit() {
    let repo = BareRepo::new("r2-unit-retired");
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

    // Explicit `unit` (string or null) is refused exit 2 before any store, ledger or systemctl call.
    for val in [json!("u-ac1"), Value::Null] {
        let mut r = req_body(41, &head);
        r["unit"] = val.clone();
        let err = bed.req(&r).unwrap_err();
        assert_eq!(err.code, "invalid_input", "{val}");
        assert_eq!(err.field, "unit", "{val}");
        assert!(
            err.detail.as_str().is_some_and(|d| d.contains("retired")),
            "detail must say units are retired: {}",
            err.detail
        );
    }
    let mut cli_req = req_body(41, &head);
    cli_req["unit"] = json!("u-ac1");
    let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["merge", "request"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        child.stdin.as_mut().unwrap(),
        cli_req.to_string().as_bytes(),
    )
    .unwrap();
    let cli_out = child.wait_with_output().unwrap();
    assert_eq!(cli_out.status.code(), Some(2));
    assert!(cli_out.stdout.is_empty());
    let cli_err: Value = serde_json::from_slice(&cli_out.stderr).unwrap();
    assert_eq!(cli_err["error"]["code"], "invalid_input");
    assert_eq!(cli_err["error"]["field"], "unit");
    assert!(bed.store.merges.is_empty());
    assert!(bed.store.applied_actions.is_empty());
    assert!(bed.systemctl_calls.is_empty());
    assert!(ledger_lines(&repo).is_empty());

    // Accepting review carrying a unit is refused with the same code/field/detail plus a hint, before any write or ledger entry.
    let err = bed.req(&req_body(41, &head)).unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert_eq!(err.field, "unit");
    assert!(
        err.detail
            .as_str()
            .is_some_and(|d| d.contains("units are retired") && d.contains("new review")),
        "detail must keep units are retired and hint a new review: {}",
        err.detail
    );
    assert!(bed.store.merges.is_empty());
    assert!(bed.store.applied_actions.is_empty());
    assert!(bed.systemctl_calls.is_empty());
    assert!(ledger_lines(&repo).is_empty());

    // The same head with a newer accepting review without a unit is queued.
    bed.add_accept_review("rev-41b", 41, &head);
    if let Some(rev) = bed.store.reviews.get_mut("rev-41b") {
        rev["closed_at"] = json!("2026-12-29T00:00:00Z");
        rev["intent"] = FakeStore::obj_id("intent", "int-ac1");
    }
    let m = bed.req(&req_body(41, &head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        bed.store.merges[&m].get("unit").is_none(),
        "review unit must not be carried: {}",
        bed.store.merges[&m]
    );
    assert_eq!(bed.store.merges[&m]["intent"]["native_key"], "int-ac1");
}

// spec: specs/ap/merge.md#R6
#[test]
fn queued_and_started_merges_with_a_unit_close_failed_without_landing() {
    let repo = BareRepo::new("unit-retired-worker");
    let base = repo.tip("main");
    let head = repo.commit_from("main", "feat/ur", "u.txt", "ur\n", "ur");

    // Queued merge carrying a unit is refused before start_merge or any landing.
    let mut bed = Bed::new(&repo);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(base);
    bed.add_pr(51, "feat/ur", &head, &base);
    bed.add_accept_review("rev-51", 51, &head);
    bed.store.merges.insert(
        "mrg-q-unit".to_owned(),
        json!({
            "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
            "repository": REPO,
            "pull_request": 51,
            "head": head,
            "head_branch": "feat/ur",
            "review": FakeStore::obj_id("review", "rev-51"),
            "unit": FakeStore::obj_id("unit", "u-q"),
            "intent": null,
            "status": "queued",
            "outcome": "pending",
            "queued_at": "2026-12-25T00:00:00Z",
        }),
    );
    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 11, "{}", out.value);
    assert_eq!(bed.store.merges["mrg-q-unit"]["status"], "closed");
    assert_eq!(bed.store.merges["mrg-q-unit"]["outcome"], "failed");
    assert_eq!(bed.store.merges["mrg-q-unit"]["detail"], "unit_retired");
    assert_eq!(repo.tip("main"), base);
    assert!(
        !bed.store
            .applied_actions
            .iter()
            .any(|(a, _, _)| a == "start_merge" || a == "permit_landing")
    );

    // Started unpermitted merge carrying a unit is closed failed without permit_landing or landing.
    let mut bed2 = Bed::new(&repo);
    bed2.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(base);
    bed2.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
        FakeStore::obj_id("merge", "mrg-s-unit");
    bed2.add_pr(52, "feat/ur", &head, &base);
    bed2.add_accept_review("rev-52", 52, &head);
    bed2.store.merges.insert(
        "mrg-s-unit".to_owned(),
        json!({
            "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
            "repository": REPO,
            "pull_request": 52,
            "head": head,
            "head_branch": "feat/ur",
            "review": FakeStore::obj_id("review", "rev-52"),
            "unit": FakeStore::obj_id("unit", "u-s"),
            "intent": null,
            "status": "started",
            "outcome": "pending",
            "mode": "up_to_date",
            "base": base,
            "candidate": head,
            "permitted_at": null,
            "queued_at": "2026-12-25T00:00:00Z",
            "started_at": "2026-12-25T00:00:05Z",
        }),
    );
    let out2 = bed2.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out2.exit, 11, "{}", out2.value);
    assert_eq!(bed2.store.merges["mrg-s-unit"]["status"], "closed");
    assert_eq!(bed2.store.merges["mrg-s-unit"]["outcome"], "failed");
    assert_eq!(bed2.store.merges["mrg-s-unit"]["detail"], "unit_retired");
    assert!(bed2.store.trunks[TRUNK_KEY]["active_merge"].is_null());
    assert_eq!(repo.tip("main"), base);
    assert!(
        !bed2
            .store
            .applied_actions
            .iter()
            .any(|(a, _, _)| a == "permit_landing")
    );

    // Started unpermitted machine_merge carrying a unit closes failed and deletes train/<merge>.
    let tip = repo.commit_on("main", "m.txt", "m\n", "main move");
    let built = match merge::build_candidate(
        &mut Host,
        repo.work.to_str().unwrap(),
        &CandidateSpec {
            repository: REPO,
            pull_request: 53,
            head_branch: "feat/ur",
            merge_key: "mrg-s-unit-mm",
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
            &format!("{}:refs/heads/train/mrg-s-unit-mm", built.candidate),
        ],
    );
    assert!(repo.has_branch("train/mrg-s-unit-mm"));
    let mut bed3 = Bed::new(&repo);
    bed3.store.trunks.get_mut(TRUNK_KEY).unwrap()["tip"] = json!(tip);
    bed3.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
        FakeStore::obj_id("merge", "mrg-s-unit-mm");
    bed3.add_pr(53, "feat/ur", &head, &tip);
    bed3.add_accept_review("rev-53", 53, &head);
    bed3.store.merges.insert(
        "mrg-s-unit-mm".to_owned(),
        json!({
            "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
            "repository": REPO,
            "pull_request": 53,
            "head": head,
            "head_branch": "feat/ur",
            "review": FakeStore::obj_id("review", "rev-53"),
            "unit": FakeStore::obj_id("unit", "u-s-mm"),
            "intent": null,
            "status": "started",
            "outcome": "pending",
            "mode": "machine_merge",
            "base": tip,
            "candidate": built.candidate,
            "candidate_tree": built.candidate_tree,
            "permitted_at": null,
            "queued_at": "2026-12-25T00:00:00Z",
            "started_at": "2026-12-25T00:00:05Z",
        }),
    );
    let out3 = bed3.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out3.exit, 11, "{}", out3.value);
    assert_eq!(bed3.store.merges["mrg-s-unit-mm"]["status"], "closed");
    assert_eq!(bed3.store.merges["mrg-s-unit-mm"]["outcome"], "failed");
    assert_eq!(bed3.store.merges["mrg-s-unit-mm"]["detail"], "unit_retired");
    assert!(bed3.store.trunks[TRUNK_KEY]["active_merge"].is_null());
    assert!(
        !repo.has_branch("train/mrg-s-unit-mm"),
        "recovery close of started machine_merge with a unit must delete train/<merge>"
    );
}

// spec: specs/ap/merge.md#R13
#[test]
fn r13_approve_refuses_merge_carrying_a_unit() {
    let repo = BareRepo::new("r13-approve-unit-retired");
    let mut bed = Bed::new(&repo);
    let head = "f".repeat(40);
    bed.store.intents.insert(
        "int-u".to_owned(),
        json!({"status": "confirmed", "lead_session": "sess-lead"}),
    );
    needs_approval_merge(&mut bed, "m-unit-appr", "rev-unit-appr", 71, &head, "int-u");
    bed.store.merges.get_mut("m-unit-appr").unwrap()["unit"] = FakeStore::obj_id("unit", "u-appr");
    bed.env_role = Some("lead".to_owned());
    let err = bed
        .approve(&json!({
            "merge": "m-unit-appr",
            "agent": "claude",
            "session": "sess-lead",
            "reason": "approve guarded overlap",
        }))
        .unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert_eq!(err.field, "unit");
    assert!(
        err.detail
            .as_str()
            .is_some_and(|d| d.contains("units are retired") && d.contains("new review")),
        "detail must keep units are retired and hint a new review: {}",
        err.detail
    );
    assert_eq!(bed.store.merges.len(), 1);
    assert!(bed.store.applied_actions.is_empty());
    assert!(bed.systemctl_calls.is_empty());
}

/// A bed with one pull request whose accepting review names `of_review` (no unit), and its head.
fn intent_bed<'a>(repo: &'a BareRepo, of_review: Option<&str>) -> (Bed<'a>, String) {
    let base = repo.tip("main");
    let head = repo.commit_from("main", "feat/in", "in.txt", "in\n", "in");
    let mut bed = Bed::new(repo);
    bed.add_pr(46, "feat/in", &head, &base);
    bed.add_accept_review("rev-46", 46, &head);
    if let Some(intent) = of_review {
        bed.store.reviews.get_mut("rev-46").unwrap()["intent"] =
            FakeStore::obj_id("intent", intent);
    }
    (bed, head)
}

// spec: specs/ap/merge.md#R25
#[test]
fn r25_a_merge_takes_the_intent_of_its_accepting_review() {
    // Omitted, null and the same key, each without a unit.
    for (name, given) in [
        ("omitted", None),
        ("null", Some(Value::Null)),
        ("same", Some(json!("int-rv"))),
    ] {
        let repo = BareRepo::new(&format!("r25-take-{name}"));
        let (mut bed, head) = intent_bed(&repo, Some("int-rv"));
        let mut body = req_body(46, &head);
        if let Some(given) = given {
            body["intent"] = given;
        }
        let out = bed.req(&body).unwrap();
        assert_eq!(out.value["intent"], "int-rv", "{name}");
        let m = out.value["merge"].as_str().unwrap();
        assert_eq!(
            bed.store.merges[m]["intent"],
            FakeStore::obj_id("intent", "int-rv"),
            "{name}"
        );
    }
}

// spec: specs/ap/merge.md#R25
#[test]
fn r25_another_intent_than_the_reviews_is_refused() {
    let repo = BareRepo::new("r25-differs");
    let (mut bed, head) = intent_bed(&repo, Some("int-rv"));
    let mut body = req_body(46, &head);
    body["intent"] = json!("int-other");
    let err = bed.req(&body).unwrap_err();
    assert_eq!(err.code, "review_intent_differs", "{body}");
    assert_eq!(err.field, "intent");
    assert_eq!(err.detail["intent"], "int-rv");
    assert_eq!(err.detail["review"], "rev-46");
    assert!(err.detail["hint"].as_str().is_some_and(|h| !h.is_empty()));
    assert!(bed.store.merges.is_empty());
    assert!(bed.store.applied_actions.is_empty());
    assert!(bed.systemctl_calls.is_empty());
    let last = ledger_lines(&repo).pop().unwrap();
    assert_eq!(last["outcome"], "review_intent_differs");
    assert_eq!(last["field"], "intent");
}

// spec: specs/ap/merge.md#R25
#[test]
fn r25_a_merge_without_any_intent_is_queued_and_the_answer_says_so() {
    let repo = BareRepo::new("r25-none");
    let (mut bed, head) = intent_bed(&repo, None);
    let out = bed.req(&req_body(46, &head)).unwrap();
    assert_eq!(out.exit, 0);
    assert_eq!(out.value["status"], "queued");
    assert_eq!(out.value.get("intent"), Some(&Value::Null));
    let m = out.value["merge"].as_str().unwrap();
    assert!(
        bed.store.merges[m].get("intent").is_none(),
        "{}",
        bed.store.merges[m]
    );

    // A review that names none leaves the request's intent as it is.
    let repo = BareRepo::new("r25-given-only");
    let (mut bed, head) = intent_bed(&repo, None);
    let mut body = req_body(46, &head);
    body["intent"] = json!("int-given");
    let out = bed.req(&body).unwrap();
    assert_eq!(out.value["intent"], "int-given");
    let m = out.value["merge"].as_str().unwrap();
    assert_eq!(bed.store.merges[m]["intent"]["native_key"], "int-given");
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
    assert_eq!(out.value["credential"], "token", "{:?}", out.value);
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

/// GitHub refuses the stage token the checks of a private repository.
const REFUSED: &str =
    r#"{"message":"Resource not accessible by personal access token","status":"403"}"#;
const REFUSED_TEXT: &str = "Resource not accessible by personal access token";

// spec: specs/ap/gate.md#R7
// spec: specs/ap/merge.md#R2
#[test]
fn a_request_whose_check_cannot_be_read_says_what_github_said_and_queues_nothing() {
    let repo = BareRepo::new("check-unread");
    let base = repo.tip("main");
    let head = repo.commit_from("main", "feat/un", "t.txt", "un\n", "un");
    let mut bed = Bed::new(&repo);
    bed.add_pr(52, "feat/un", &head, &base);
    bed.add_accept_review("rev-52", 52, &head);
    for (say, detail) in [
        ((REFUSED, "gh: refused (HTTP 403)"), REFUSED_TEXT),
        (("", "HTTP 502"), "HTTP 502"),
        (("", ""), "no_answer"),
    ] {
        bed.actions_say = Some(say);
        let err = bed.req(&req_body(52, &head)).unwrap_err();
        assert_eq!((err.code, err.field.as_str()), ("process_failed", "gh"));
        assert_eq!(err.detail, detail);
        assert!(bed.store.applied_actions.is_empty(), "{detail}");
    }
    for (_, argv, _, env) in &bed.env_calls {
        assert!(!env.iter().any(|(k, _)| k == "GH_CONFIG_DIR"), "{argv:?}");
    }
    bed.actions_say = None;
    let out = bed.req(&req_body(52, &head)).unwrap();
    assert_eq!(out.value["credential"], "host", "{}", out.value);
}

// spec: specs/ap/gate.md#R7
// spec: specs/ap/merge.md#R7
#[test]
fn a_candidate_whose_check_cannot_be_read_never_lands() {
    for (say, detail, waits) in [
        ((REFUSED, "gh: refused (HTTP 403)"), REFUSED_TEXT, false),
        (("", "HTTP 502"), "HTTP 502", true),
    ] {
        let repo = BareRepo::new("candidate-unread");
        let passed = vec![rust_run(10, "completed", json!("success"))];
        let (mut bed, m, tip) = rerun_bed(&repo, 53, &[passed]);
        bed.actions_say = Some(say);
        let before = bed.clock;
        let out = bed.run_trunk(TRUNK_KEY).unwrap();
        assert_eq!(out.exit, 12, "{}", out.value);
        assert!(out.value.to_string().contains(detail), "{}", out.value);
        assert_eq!(bed.clock > before + Duration::from_secs(3600), waits);
        assert_ne!(bed.store.merges[&m]["outcome"], "landed");
        assert_eq!(repo.tip("main"), tip);
    }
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

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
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

// ---- One unit a trunk: `ap merge run --trunk <key>`, exit 13, and unit file --------------------

fn queue_pr(bed: &mut Bed<'_>, num: u64, branch: &str, head: &str, base: &str) -> String {
    bed.add_pr(num, branch, head, base);
    bed.add_accept_review(&format!("rev-{num}"), num, head);
    bed.req(&req_body(num, head)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned()
}

// spec: specs/ap/merge.md#R1
// spec: specs/ap/merge.md#R3
#[test]
fn r1_r3_run_trunk_usage_and_undeclared_trunk() {
    let repo = BareRepo::new("trunk-usage");
    let mut bed = Bed::new(&repo);

    for bad in [
        &["run", "--trunk"][..],
        &["run", "--trunk", TRUNK_KEY, "--once"][..],
        &["run", "--once", "--trunk", TRUNK_KEY][..],
        &["run", "--trunk", TRUNK_KEY, "extra"][..],
    ] {
        let err = merge::execute(&mut bed, &os_args(bad), b"").unwrap_err();
        assert_eq!(err.code, "usage", "{bad:?}");
    }

    let err = bed.run_trunk("other/repo:main").unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert_eq!(err.field, "trunk");
}

// spec: specs/ap/merge.md#R3
#[test]
fn r3_run_trunk_three_queued_merges_chain_13_13_0_on_previous_candidate() {
    let repo = BareRepo::new("trunk-chain-3");
    let base0 = repo.tip("main");
    let h1 = repo.commit_from("main", "feat/c1", "c1.txt", "1\n", "pr 1");
    let h2 = repo.commit_from("main", "feat/c2", "c2.txt", "2\n", "pr 2");
    let h3 = repo.commit_from("main", "feat/c3", "c3.txt", "3\n", "pr 3");
    let mut bed = Bed::new(&repo);
    bed.set_commit_check_success();
    let m1 = queue_pr(&mut bed, 1, "feat/c1", &h1, &base0);
    let m2 = queue_pr(&mut bed, 2, "feat/c2", &h2, &base0);
    let m3 = queue_pr(&mut bed, 3, "feat/c3", &h3, &base0);

    let o1 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(o1.exit, 13, "{}", o1.value);
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    let c1 = bed.store.merges[&m1]["merged_commit"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(bed.store.merges[&m1]["base"], base0);

    bed.prs.get_mut(&2).unwrap().patch_syncs_to = Some(c1.clone());
    let o2 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(o2.exit, 13, "{}", o2.value);
    assert_eq!(bed.store.merges[&m2]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["base"], c1);
    let c2 = bed.store.merges[&m2]["merged_commit"]
        .as_str()
        .unwrap()
        .to_owned();

    bed.prs.get_mut(&3).unwrap().patch_syncs_to = Some(c2.clone());
    let o3 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(o3.exit, 0, "{}", o3.value);
    assert_eq!(bed.store.merges[&m3]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m3]["base"], c2);
}

// spec: specs/ap/merge.md#R3
#[test]
fn r3_run_trunk_failed_second_gives_13_and_failed_last_gives_11() {
    let repo = BareRepo::new("trunk-fail-chain");
    let base0 = repo.tip("main");
    let h1 = repo.commit_from("main", "feat/f1", "f1.txt", "1\n", "pr 1");
    let h2 = repo.commit_from("main", "feat/f2", "f2.txt", "2\n", "pr 2");
    let h3 = repo.commit_from("main", "feat/f3", "f3.txt", "3\n", "pr 3");
    let mut bed = Bed::new(&repo);
    let m1 = queue_pr(&mut bed, 1, "feat/f1", &h1, &base0);
    let m2 = queue_pr(&mut bed, 2, "feat/f2", &h2, &base0);
    let m3 = queue_pr(&mut bed, 3, "feat/f3", &h3, &base0);

    // PR #1 lands (up_to_date), PR #2 fails its check (machine_merge) while PR #3 waits -> 13.
    let o1 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(o1.exit, 13, "{}", o1.value);
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
    let tip_after_1 = repo.tip("main");

    // Fail candidate checks on PR #2 and PR #3 (machine_merge).
    bed.commit_checks.clear();
    bed.prs.get_mut(&2).unwrap().patch_syncs_to = Some(tip_after_1.clone());
    bed.commit_checks.insert(
        "*".to_owned(),
        VecDeque::from([json!({
            "check_runs": [rust_run(10, "completed", json!("failure"))]
        })]),
    );
    bed.rerun_accepted = false;
    let o2 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(o2.exit, 13, "{}", o2.value);
    assert_eq!(bed.store.merges[&m2]["outcome"], "check_failed");
    assert_eq!(repo.tip("main"), tip_after_1);
    assert_eq!(bed.store.merges[&m3]["status"], "queued");

    // Last merge fails with empty queue -> 11.
    bed.prs.get_mut(&3).unwrap().patch_syncs_to = Some(tip_after_1);
    let o3 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(o3.exit, 11, "{}", o3.value);
    assert_eq!(bed.store.merges[&m3]["outcome"], "check_failed");
}

// spec: specs/ap/merge.md#R3
#[test]
fn r3_run_trunk_stale_store_naming_served_merge_first_is_not_13() {
    let repo = BareRepo::new("trunk-stale");
    let base0 = repo.tip("main");
    let h1 = repo.commit_from("main", "feat/s1", "s1.txt", "1\n", "pr 1");
    let h2 = repo.commit_from("main", "feat/s2", "s2.txt", "2\n", "pr 2");
    let mut bed = Bed::new(&repo);
    let m1 = queue_pr(&mut bed, 1, "feat/s1", &h1, &base0);
    let _m2 = queue_pr(&mut bed, 2, "feat/s2", &h2, &base0);
    bed.store.stale_first_after_close = Some(m1.clone());

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(bed.store.merges[&m1]["outcome"], "landed");
}

// spec: specs/ap/merge.md#R3
#[test]
fn r3_run_trunk_error_gives_12_even_with_queued_merges() {
    let repo = BareRepo::new("trunk-err");
    let base0 = repo.tip("main");
    let h1 = repo.commit_from("main", "feat/e1", "e1.txt", "1\n", "pr 1");
    let mut bed = Bed::new(&repo);
    let _m1 = queue_pr(&mut bed, 1, "feat/e1", &h1, &base0);
    bed.store.trunks.get_mut(TRUNK_KEY).unwrap()["active_merge"] =
        FakeStore::obj_id("merge", "mrg-missing");

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 12, "{}", out.value);
    assert_eq!(
        out.value["merges"][0]["error"]["code"],
        "store_answer_unreadable"
    );
}

// spec: specs/ap/merge.md#R3
#[test]
fn r3_run_trunk_failed_fresh_read_keeps_exit_code() {
    let repo = BareRepo::new("trunk-unread-after");
    let base0 = repo.tip("main");
    let h1 = repo.commit_from("main", "feat/u1", "u1.txt", "1\n", "pr 1");
    let h2 = repo.commit_from("main", "feat/u2", "u2.txt", "2\n", "pr 2");
    let mut bed = Bed::new(&repo);
    let _m1 = queue_pr(&mut bed, 1, "feat/u1", &h1, &base0);
    let _m2 = queue_pr(&mut bed, 2, "feat/u2", &h2, &base0);
    bed.store.fail_open_search_after_close = true;

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);

    // Non-landed close whose fresh queue read fails stays 11.
    let repo2 = BareRepo::new("trunk-unread-after-11");
    let base2 = repo2.tip("main");
    let h3 = repo2.commit_from("main", "feat/u3", "u3.txt", "3\n", "pr 3");
    let h4 = repo2.commit_from("main", "feat/u4", "u4.txt", "4\n", "pr 4");
    let mut bed2 = Bed::new(&repo2);
    let _m3 = queue_pr(&mut bed2, 3, "feat/u3", &h3, &base2);
    let _m4 = queue_pr(&mut bed2, 4, "feat/u4", &h4, &base2);
    bed2.prs.get_mut(&3).unwrap().head_oid = "0".repeat(40);
    bed2.store.fail_open_search_after_close = true;

    let out2 = bed2.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out2.exit, 11, "{}", out2.value);
}

// spec: specs/ap/merge.md#R3
// spec: specs/ap/deliver.md#R52
#[test]
fn r3_template_unit_and_readme_stop_command() {
    let tmpl_path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/ap-merge@.service");
    let tmpl = fs::read_to_string(&tmpl_path).expect("deploy/ap-merge@.service must exist");
    let lines: Vec<&str> = tmpl.lines().collect();
    for line in [
        "StartLimitIntervalSec=0",
        "Type=exec",
        "ExecStart=/usr/local/bin/ap merge run --trunk %i",
        "SuccessExitStatus=11 13",
        "RestartForceExitStatus=13",
        "RestartSec=1",
        "Slice=agents.slice",
        "Nice=10",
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
            "ap-merge@.service: {line}"
        );
    }
    assert!(!lines.contains(&"[Install]"), "must have no [Install]");
    assert!(
        !lines.iter().any(|l| l.starts_with("TimeoutStartSec=")),
        "must omit TimeoutStartSec"
    );
    // Match environment, slice, niceness, output and confinement lines of ap-merge.service verbatim.
    let base = include_str!("../../../deploy/ap-merge.service");
    fn copied(text: &str) -> Vec<&str> {
        text.lines()
            .filter(|l| {
                l.starts_with("StandardOutput=")
                    || l.starts_with("Slice=")
                    || l.starts_with("Nice=")
                    || l.starts_with("Environment=")
                    || l.starts_with("NoNewPrivileges=")
                    || l.starts_with("Protect")
                    || l.starts_with("LockPersonality=")
                    || l.starts_with("Restrict")
                    || l.starts_with("SystemCallArchitectures=")
            })
            .collect()
    }
    assert_eq!(
        copied(&tmpl),
        copied(base),
        "ap-merge@.service must copy slice/nice/output/env/confinement of ap-merge.service line by line"
    );
    // StartLimitIntervalSec=0 must sit in [Unit], before [Service].
    let unit_pos = lines.iter().position(|l| *l == "[Unit]").unwrap();
    let svc_pos = lines.iter().position(|l| *l == "[Service]").unwrap();
    let limit_pos = lines
        .iter()
        .position(|l| *l == "StartLimitIntervalSec=0")
        .unwrap();
    assert!(unit_pos < limit_pos && limit_pos < svc_pos);

    let readme = include_str!("../../../deploy/README.md");
    assert!(
        readme.contains("systemctl stop ap-merge.service 'ap-merge@*.service'"),
        "deploy/README.md missing template stop command"
    );
    assert!(
        readme.contains("systemctl is-active ap-merge.service 'ap-merge@*.service'"),
        "deploy/README.md missing template active check"
    );
}

// spec: specs/ap/merge.md#R1
// spec: specs/ap/merge.md#R3
#[test]
fn r3_dispatcher_starts_open_trunks_without_waiting_and_reports_failures() {
    let repo = BareRepo::new("dispatch");
    let tip = repo.tip("main");
    let mut bed = Bed::new(&repo);
    bed.store.trunks.remove(TRUNK_KEY);
    for key in ["alpha-main", "beta-main", "idle-main", "o/r:bad"] {
        bed.store.trunks.insert(
            key.to_owned(),
            json!({
                "repository": REPO,
                "branch": "main",
                "tip": tip,
                "active_merge": null,
                "declared_at": "2026-12-25T00:00:00Z",
            }),
        );
    }
    let add_open = |bed: &mut Bed<'_>, key: &str, trunk: &str, status: &str| {
        bed.store.merges.insert(
            key.to_owned(),
            json!({
                "trunk": FakeStore::obj_id("trunk", trunk),
                "repository": REPO,
                "pull_request": 1,
                "head": "1".repeat(40),
                "status": status,
                "queued_at": "2026-12-25T00:00:00Z",
            }),
        );
    };
    add_open(&mut bed, "m-a1", "alpha-main", "queued");
    add_open(&mut bed, "m-a2", "alpha-main", "queued");
    add_open(&mut bed, "m-b1", "beta-main", "started");
    add_open(&mut bed, "m-c1", "idle-main", "closed");

    // Only trunks with open merges are started, once each, without waiting or writing the store.
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    assert_eq!(
        out.value,
        json!({"status": "done", "started": ["alpha-main", "beta-main"], "not_started": [],
            "ready": {"candidates": 0, "queued": [], "skipped": {}}})
    );
    assert_eq!(
        bed.systemctl_calls,
        vec![
            vec!["start", "--no-block", "ap-merge@alpha-main.service"],
            vec!["start", "--no-block", "ap-merge@beta-main.service"],
        ]
    );
    assert!(bed.gh_calls.is_empty());
    assert!(bed.store.applied_actions.is_empty());

    // A failed systemctl start and a key with another byte are both named in not_started (exit 12).
    bed.systemctl_calls.clear();
    bed.systemctl_fail_unit = Some("ap-merge@beta-main.service".to_owned());
    add_open(&mut bed, "m-bad", "o/r:bad", "queued");
    let out2 = bed.run_all().unwrap();
    assert_eq!(out2.exit, 12, "{}", out2.value);
    assert_eq!(out2.value["status"], "done");
    assert_eq!(out2.value["started"], json!(["alpha-main"]));
    let ns = out2.value["not_started"].as_array().unwrap();
    assert_eq!(ns.len(), 2, "{ns:?}");
    assert_eq!(ns[0]["trunk"], "beta-main");
    assert!(!ns[0]["detail"].as_str().unwrap_or("").is_empty());
    assert_eq!(ns[1]["trunk"], "o/r:bad");
    assert!(!ns[1]["detail"].as_str().unwrap_or("").is_empty());
    assert_eq!(
        bed.systemctl_calls,
        vec![
            vec!["start", "--no-block", "ap-merge@alpha-main.service"],
            vec!["start", "--no-block", "ap-merge@beta-main.service"],
        ]
    );
    assert!(bed.gh_calls.is_empty());
    assert!(bed.store.applied_actions.is_empty());
}

// spec: specs/ap/merge.md#R2
// spec: specs/ap/merge.md#R13
#[test]
fn r2_r13_request_and_approve_start_trunk_unit_and_skip_nonplain_key() {
    let repo = BareRepo::new("req-approve-unit");
    let base = repo.tip("main");
    let h1 = repo.commit_on("feat/p1", "a.txt", "p1\n", "p1");
    let h2 = repo.commit_on("feat/p2", "b.txt", "p2\n", "p2");

    // Plain key: request and approve start ap-merge@o-r-main.service.
    let mut bed = Bed::new(&repo);
    let main = bed.store.trunks.remove(TRUNK_KEY).unwrap();
    bed.store.trunks.insert("o-r-main".to_owned(), main);
    bed.add_pr(1, "feat/p1", &h1, &base);
    bed.add_accept_review("rev-1", 1, &h1);
    let req_out = bed.req(&req_body(1, &h1)).unwrap();
    assert_eq!(req_out.exit, 0);
    assert_eq!(req_out.value["worker"], "started");
    assert_eq!(
        bed.systemctl_calls,
        vec![vec!["start", "--no-block", "ap-merge@o-r-main.service"]]
    );

    bed.systemctl_calls.clear();
    bed.add_accept_review("rev-2", 2, &h2);
    bed.store.merges.insert(
        "mrg-need".to_owned(),
        json!({
            "trunk": FakeStore::obj_id("trunk", "o-r-main"),
            "repository": REPO,
            "pull_request": 2,
            "head": h2,
            "head_branch": "feat/p2",
            "review": FakeStore::obj_id("review", "rev-2"),
            "unit": null,
            "intent": null,
            "status": "closed",
            "outcome": "needs_approval",
            "queued_at": "2026-12-25T00:00:00Z",
            "closed_at": "2026-12-25T00:00:00Z",
        }),
    );
    let app_out = bed
        .approve(&json!({
            "merge": "mrg-need",
            "agent": "lead",
            "session": "sess-lead",
            "reason": "approved overlap",
        }))
        .unwrap();
    assert_eq!(app_out.exit, 0);
    assert_eq!(app_out.value["worker"], "started");
    assert_eq!(
        bed.systemctl_calls,
        vec![vec!["start", "--no-block", "ap-merge@o-r-main.service"]]
    );

    // Non-plain key (o/r:main): worker is not_started and systemctl is never called.
    let mut bed2 = Bed::new(&repo);
    bed2.add_pr(1, "feat/p1", &h1, &base);
    bed2.add_accept_review("rev-1", 1, &h1);
    let req_out2 = bed2.req(&req_body(1, &h1)).unwrap();
    assert_eq!(req_out2.exit, 0);
    assert_eq!(req_out2.value["worker"], "not_started");
    assert!(
        bed2.systemctl_calls.is_empty(),
        "{:?}",
        bed2.systemctl_calls
    );

    bed2.add_accept_review("rev-2", 2, &h2);
    bed2.store.merges.insert(
        "mrg-need-bad".to_owned(),
        json!({
            "trunk": FakeStore::obj_id("trunk", TRUNK_KEY),
            "repository": REPO,
            "pull_request": 2,
            "head": h2,
            "head_branch": "feat/p2",
            "review": FakeStore::obj_id("review", "rev-2"),
            "unit": null,
            "intent": null,
            "status": "closed",
            "outcome": "needs_approval",
            "queued_at": "2026-12-25T00:00:00Z",
            "closed_at": "2026-12-25T00:00:00Z",
        }),
    );
    let app_out2 = bed2
        .approve(&json!({
            "merge": "mrg-need-bad",
            "agent": "lead",
            "session": "sess-lead",
            "reason": "approved overlap",
        }))
        .unwrap();
    assert_eq!(app_out2.exit, 0);
    assert_eq!(app_out2.value["worker"], "not_started");
    assert!(
        bed2.systemctl_calls.is_empty(),
        "{:?}",
        bed2.systemctl_calls
    );
}

// spec: specs/ap/merge.md#R27
#[test]
fn r27_engine_hold_closes_engine_and_schema_without_blocking_docs_behind() {
    let repo = BareRepo::new("r27-engine-hold");
    let base = repo.tip("main");
    let h_eng = repo.commit_on("feat/eng", "engine/crates/ont/src/lib.rs", "v1\n", "eng");
    let h_doc = repo.commit_on("feat/doc", "docs/readme.md", "doc\n", "doc");
    let h_schema = repo.commit_on("feat/schema", "ontology/work.schema.json", "{}\n", "schema");

    let mut bed = Bed::new(&repo);
    bed.store.holds.insert(
        "h-land-engine".to_owned(),
        json!({
            "status": "active",
            "effect": "land engine",
            "subject": FakeStore::obj_id("host", "local"),
        }),
    );
    bed.add_pr(1, "feat/eng", &h_eng, &base);
    bed.add_accept_review("rev-1", 1, &h_eng);
    bed.add_pr(2, "feat/doc", &h_doc, &base);
    bed.add_accept_review("rev-2", 2, &h_doc);
    bed.add_pr(3, "feat/schema", &h_schema, &base);
    bed.add_accept_review("rev-3", 3, &h_schema);

    let m1 = bed.req(&req_body(1, &h_eng)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    bed.clock += Duration::from_secs(1);
    let m2 = bed.req(&req_body(2, &h_doc)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();
    bed.clock += Duration::from_secs(1);
    let m3 = bed.req(&req_body(3, &h_schema)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    // First run closes the engine/ PR as held and exits 13 because docs/ waits behind it.
    let out1 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out1.exit, 13);
    assert_eq!(out1.value["merges"][0]["merge"], m1);
    assert_eq!(out1.value["merges"][0]["outcome"], "held");
    assert_eq!(
        out1.value["merges"][0]["detail"],
        "land_engine:h-land-engine"
    );
    assert_eq!(bed.store.merges[&m1]["status"], "closed");
    assert_eq!(bed.store.merges[&m1]["outcome"], "held");

    // Second run lands the docs/ PR behind it (and exits 13 because schema waits behind it).
    let out2 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out2.exit, 13);
    assert_eq!(out2.value["merges"][0]["merge"], m2);
    assert_eq!(out2.value["merges"][0]["outcome"], "landed");
    assert_eq!(bed.store.merges[&m2]["outcome"], "landed");

    // Third run closes ontology/work.schema.json as held too.
    let out3 = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out3.exit, 11);
    assert_eq!(out3.value["merges"][0]["merge"], m3);
    assert_eq!(out3.value["merges"][0]["outcome"], "held");
    assert_eq!(
        out3.value["merges"][0]["detail"],
        "land_engine:h-land-engine"
    );
    assert_eq!(bed.store.merges[&m3]["status"], "closed");
    assert_eq!(bed.store.merges[&m3]["outcome"], "held");
}

// spec: specs/ap/merge.md#R27
#[test]
fn r27_other_effect_other_host_and_lifted_hold_do_not_stop_engine() {
    let repo = BareRepo::new("r27-no-effect");
    let base = repo.tip("main");
    let h_eng = repo.commit_on("feat/eng", "engine/Cargo.toml", "v1\n", "eng");
    let mut bed = Bed::new(&repo);
    bed.store.holds.insert(
        "h-other-effect".to_owned(),
        json!({
            "status": "active",
            "effect": "deploy page",
            "subject": FakeStore::obj_id("host", "local"),
        }),
    );
    bed.store.holds.insert(
        "h-other-host".to_owned(),
        json!({
            "status": "active",
            "effect": "land engine",
            "subject": FakeStore::obj_id("host", "pc"),
        }),
    );
    bed.store.holds.insert(
        "h-lifted".to_owned(),
        json!({
            "status": "lifted",
            "effect": "land engine",
            "subject": FakeStore::obj_id("host", "local"),
        }),
    );
    bed.add_pr(1, "feat/eng", &h_eng, &base);
    bed.add_accept_review("rev-1", 1, &h_eng);
    let m1 = bed.req(&req_body(1, &h_eng)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 0);
    assert_eq!(out.value["merges"][0]["merge"], m1);
    assert_eq!(out.value["merges"][0]["outcome"], "landed");
}

// spec: specs/ap/merge.md#R27
#[test]
fn r27_unreadable_holds_refuses_without_starting_or_closing() {
    let repo = BareRepo::new("r27-unreadable");
    let base = repo.tip("main");
    let h_eng = repo.commit_on("feat/eng", "engine/Cargo.toml", "v1\n", "eng");
    let mut bed = Bed::new(&repo);
    bed.store.fail_hold_search = true;
    bed.add_pr(1, "feat/eng", &h_eng, &base);
    bed.add_accept_review("rev-1", 1, &h_eng);
    let m1 = bed.req(&req_body(1, &h_eng)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 12);
    assert_eq!(bed.store.merges[&m1]["status"], "queued");
    assert_eq!(bed.store.merges[&m1]["outcome"], "pending");
    assert!(
        !bed.store
            .applied_actions
            .iter()
            .any(|(a, _, _)| a == "start_merge" || a == "refuse_merge"),
        "{:?}",
        bed.store.applied_actions
    );
}

// spec: specs/ap/merge.md#R27
#[test]
fn r27_until_future_closes_with_time_in_detail() {
    let repo = BareRepo::new("r27-until-future");
    let base = repo.tip("main");
    let h_eng = repo.commit_on("feat/eng", "engine/Cargo.toml", "v1\n", "eng");
    let mut bed = Bed::new(&repo);
    let until = format_utc(bed.wall_base_secs + 3600);
    bed.store.holds.insert(
        "h-land-engine".to_owned(),
        json!({
            "status": "active",
            "effect": "land engine",
            "subject": FakeStore::obj_id("host", "local"),
            "until": until,
        }),
    );
    bed.add_pr(1, "feat/eng", &h_eng, &base);
    bed.add_accept_review("rev-1", 1, &h_eng);
    let m1 = bed.req(&req_body(1, &h_eng)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 11);
    assert_eq!(out.value["merges"][0]["merge"], m1);
    assert_eq!(out.value["merges"][0]["outcome"], "held");
    assert_eq!(
        out.value["merges"][0]["detail"],
        format!("land_engine:h-land-engine until {until}")
    );
}

// spec: specs/ap/merge.md#R27
#[test]
fn r27_until_past_lets_engine_land() {
    let repo = BareRepo::new("r27-until-past");
    let base = repo.tip("main");
    let h_eng = repo.commit_on("feat/eng", "engine/Cargo.toml", "v1\n", "eng");
    let mut bed = Bed::new(&repo);
    let until = format_utc(bed.wall_base_secs - 1);
    bed.store.holds.insert(
        "h-land-engine".to_owned(),
        json!({
            "status": "active",
            "effect": "land engine",
            "subject": FakeStore::obj_id("host", "local"),
            "until": until,
        }),
    );
    bed.add_pr(1, "feat/eng", &h_eng, &base);
    bed.add_accept_review("rev-1", 1, &h_eng);
    let m1 = bed.req(&req_body(1, &h_eng)).unwrap().value["merge"]
        .as_str()
        .unwrap()
        .to_owned();

    let out = bed.run_trunk(TRUNK_KEY).unwrap();
    assert_eq!(out.exit, 0);
    assert_eq!(out.value["merges"][0]["merge"], m1);
    assert_eq!(out.value["merges"][0]["outcome"], "landed");
    assert_eq!(bed.store.holds["h-land-engine"]["status"], "active");
}

// spec: specs/ap/merge.md#R27
#[test]
fn r27_until_free_text_and_malformed_close() {
    for (i, until) in [
        "after the lesson",
        "2020-01-01T00:00:00.5Z",
        "2020-02-30T00:00:00Z",
        "2020-1-1T00:00:00Z",
        "2020-01-01T00:00:60Z",
        "2020-01-01T00:00:00Z ",
    ]
    .into_iter()
    .enumerate()
    {
        let repo = BareRepo::new(&format!("r27-until-bad-{i}"));
        let base = repo.tip("main");
        let h_eng = repo.commit_on("feat/eng", "engine/Cargo.toml", "v1\n", "eng");
        let mut bed = Bed::new(&repo);
        bed.store.holds.insert(
            "h-land-engine".to_owned(),
            json!({
                "status": "active",
                "effect": "land engine",
                "subject": FakeStore::obj_id("host", "local"),
                "until": until,
            }),
        );
        bed.add_pr(1, "feat/eng", &h_eng, &base);
        bed.add_accept_review("rev-1", 1, &h_eng);
        let m1 = bed.req(&req_body(1, &h_eng)).unwrap().value["merge"]
            .as_str()
            .unwrap()
            .to_owned();

        let out = bed.run_trunk(TRUNK_KEY).unwrap();
        assert_eq!(out.exit, 11, "until={until:?}");
        assert_eq!(out.value["merges"][0]["merge"], m1, "until={until:?}");
        assert_eq!(out.value["merges"][0]["outcome"], "held", "until={until:?}");
        assert_eq!(
            out.value["merges"][0]["detail"], "land_engine:h-land-engine",
            "until={until:?}"
        );
    }
}

// ---- The dispatcher queues what is ready (R26) -------------------------------------------------

/// A bed whose service role is the train's, with one open pull request a number, each with a head of
/// its own (no commit is needed: queueing reads no Git) and an accepting review.
fn ready_bed<'a>(repo: &'a BareRepo, numbers: &[u64]) -> Bed<'a> {
    let base = repo.tip("main");
    let mut bed = Bed::new(repo);
    bed.env_role = Some("train".to_owned());
    // A plain key, so that the pass can start the trunk's unit.
    let main = bed.store.trunks.remove(TRUNK_KEY).unwrap();
    bed.store.trunks.insert("o-r-main".to_owned(), main);
    for n in numbers {
        bed.add_pr(*n, &format!("feat/{n}"), &ready_head(*n), &base);
        bed.add_accept_review(&format!("rev-{n}"), *n, &ready_head(*n));
    }
    bed
}
fn ready_head(n: u64) -> String {
    format!("{n:040x}")
}
/// The accepting review of 10 names a unit of class `contract` that no Lead has approved.
fn review_names_unit(bed: &mut Bed<'_>, state: &str) {
    let unit = json!({"state": state, "head": ready_head(10), "class": "contract",
        "repository": REPO});
    bed.store.units.insert("u-10".to_owned(), unit);
    bed.store.reviews.get_mut("rev-10").unwrap()["unit"] = FakeStore::obj_id("unit", "u-10");
}
/// One pass that must succeed: its member `ready`.
fn ready_pass(bed: &mut Bed<'_>) -> Value {
    let out = bed.run_all().unwrap();
    assert_eq!(out.exit, 0, "{}", out.value);
    out.value["ready"].clone()
}

// spec: specs/ap/merge.md#R26
#[test]
fn r26_a_ready_head_is_queued_once_as_dispatch() {
    let repo = BareRepo::new("ready-once");
    let mut bed = ready_bed(&repo, &[10]);
    let said = ready_pass(&mut bed);
    let key = bed.store.merges.keys().next().unwrap().clone();
    assert_eq!(
        said,
        json!({"candidates": 1, "queued": [key], "skipped": {}})
    );
    let (action, role, p) = &bed.store.applied_actions[0];
    assert_eq!(
        (action.as_str(), role.as_str()),
        ("request_merge", "dispatch")
    );
    assert_eq!(p["requested_by"], "ap-merge");
    let ledger = ledger_lines(&repo);
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0]["outcome"], "queued");

    // The second pass finds the merge in the store and asks GitHub nothing.
    bed.gh_calls.clear();
    let again = ready_pass(&mut bed);
    assert_eq!(again, json!({"candidates": 0, "queued": [], "skipped": {}}));
    assert!(bed.gh_calls.is_empty(), "{:?}", bed.gh_calls);
    assert_eq!(bed.store.applied_actions.len(), 1);
    assert_eq!(ledger_lines(&repo).len(), 1);
}

// spec: specs/ap/merge.md#R26
#[test]
fn r26_a_head_that_is_not_ready_is_counted_and_leaves_no_trace() {
    type Change = fn(&mut Bed<'_>);
    let asked: [(&str, Change); 9] = [
        ("draft", |b| b.prs.get_mut(&10).unwrap().is_draft = true),
        ("closed", |b| {
            b.prs.get_mut(&10).unwrap().state = "CLOSED".to_owned();
        }),
        ("head_differs", |b| {
            b.prs.get_mut(&10).unwrap().head_oid = ready_head(11);
        }),
        ("check_not_passed", |b| {
            b.prs.get_mut(&10).unwrap().pr_checks = VecDeque::from([json!([])]);
        }),
        ("held", |b| {
            let subject = FakeStore::obj_id("trunk", "o-r-main");
            let hold = json!({"status": "active", "subject": subject});
            b.store.holds.insert("h".to_owned(), hold);
        }),
        ("unit_held", |b| {
            b.store.reviews.get_mut("rev-10").unwrap()["intent"] =
                FakeStore::obj_id("intent", "i-10");
            let subject = FakeStore::obj_id("intent", "i-10");
            let hold = json!({"status": "active", "subject": subject});
            b.store.holds.insert("h".to_owned(), hold);
        }),
        // Main retired units on merge requests (R2): any review naming a unit is refused invalid_input.
        ("invalid_input", |b| review_names_unit(b, "running")),
        ("invalid_input", |b| review_names_unit(b, "stopped")),
        ("invalid_input", |b| review_names_unit(b, "accepted")),
    ];
    for (code, change) in asked {
        let repo = BareRepo::new("ready-not");
        let mut bed = ready_bed(&repo, &[10]);
        change(&mut bed);
        let said = ready_pass(&mut bed);
        assert_eq!(
            said,
            json!({"candidates": 1, "queued": [], "skipped": {code: 1}})
        );
        // No apply, not even a refused one, no finding and no ledger line.
        assert!(bed.store.applied_actions.is_empty(), "{code}");
        assert!(!repo.requests_log.exists(), "{code}");
    }

    // What the store alone rules out is not asked of GitHub.
    let merge = |head: String, outcome: &str| {
        json!({"trunk": FakeStore::obj_id("trunk", "o-r-main"), "repository": REPO,
            "pull_request": 10, "head": head, "status": "closed", "outcome": outcome})
    };
    for case in [
        "repair",
        "failed",
        "withdrawn",
        "landed",
        "old",
        "undeclared",
    ] {
        let repo = BareRepo::new("ready-store");
        let mut bed = ready_bed(&repo, &[10]);
        let review = bed.store.reviews["rev-10"].clone();
        match case {
            "repair" => {
                let mut newer = review;
                newer["verdict"] = json!("repair");
                newer["closed_at"] = json!(format_utc(bed.wall_base_secs + 1));
                bed.store.reviews.insert("a-newer".to_owned(), newer);
            }
            "old" => {
                let at = format_utc(bed.wall_base_secs - 7 * 86_400 - 1);
                bed.store.reviews.get_mut("rev-10").unwrap()["closed_at"] = json!(at);
            }
            "undeclared" => bed.store.trunks.clear(),
            // The pull request landed at another head.
            "landed" => {
                let m = merge(ready_head(11), case);
                bed.store.merges.insert("m".to_owned(), m);
            }
            outcome => {
                let m = merge(ready_head(10), outcome);
                bed.store.merges.insert("m".to_owned(), m);
            }
        }
        let said = ready_pass(&mut bed);
        assert_eq!(
            said,
            json!({"candidates": 0, "queued": [], "skipped": {}}),
            "{case}"
        );
        assert!(bed.gh_calls.is_empty(), "{case}");
        assert!(bed.store.applied_actions.is_empty(), "{case}");
    }
}

// spec: specs/ap/merge.md#R26
#[test]
fn r26_a_failure_stops_neither_the_next_head_nor_the_pass() {
    let repo = BareRepo::new("ready-fail");
    let mut bed = ready_bed(&repo, &[10, 20]);
    // Reviews that closed at one time are taken by key, the last first: 20 fails, then 10 is queued.
    bed.prs.get_mut(&20).unwrap().view_fails = true;
    let said = ready_pass(&mut bed);
    assert_eq!(said["candidates"], 2);
    assert_eq!(said["queued"].as_array().unwrap().len(), 1);
    assert_eq!(said["skipped"], json!({"process_failed": 1}));
    let merge = bed.store.merges.values().next().unwrap();
    assert_eq!(merge["pull_request"], 10);

    // A malformed validate answer never looks like success and applies nothing.
    let mut bed = ready_bed(&repo, &[10]);
    bed.store.malformed_validate = true;
    let said = ready_pass(&mut bed);
    assert_eq!(
        said,
        json!({"candidates": 1, "queued": [], "skipped": {"store_answer_unreadable": 1}})
    );
    assert!(bed.store.applied_actions.is_empty());

    // A read of the store that fails is said in the answer, and the pass still exits 0.
    let mut bed = ready_bed(&repo, &[10]);
    bed.store.refuse_review_search = true;
    let said = ready_pass(&mut bed);
    assert_eq!(said["error"]["code"], "store_refused");
}

// spec: specs/ap/merge.md#R26
#[test]
fn r26_a_pass_asks_about_ten_heads_and_the_minute_turns_the_list() {
    let repo = BareRepo::new("ready-ten");
    let numbers: Vec<u64> = (1..=25).collect();
    let mut bed = ready_bed(&repo, &numbers);
    for pr in bed.prs.values_mut() {
        pr.is_draft = true;
    }
    let mut asked = std::collections::BTreeSet::new();
    for _ in 0..3 {
        bed.gh_calls.clear();
        let said = ready_pass(&mut bed);
        assert_eq!(
            said,
            json!({"candidates": 25, "queued": [], "skipped": {"draft": 10}})
        );
        assert_eq!(bed.gh_calls.len(), 10);
        asked.extend(bed.gh_calls.iter().map(|c| c[2].clone()));
        bed.clock += Duration::from_secs(60);
    }
    assert_eq!(asked.len(), 25, "three passes reach every head");
}
