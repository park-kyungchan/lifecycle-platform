//! Store-owned reviews; a derived GitHub status is posted only after local checks.
mod gate;
mod waiting;
use crate::host::{
    Failure, LIMIT, System, apply_answer, args, codes, complete_id, digest, error, fail, json_cli,
    ont, ont_within, parse, refused, require, text,
};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::Write,
    path::{Component, Path},
    process::ExitCode,
};

/// Directory for immutable snapshots of closed review reports (`specs/ap/review.md` R11).
pub const KEPT_REPORTS: &str = "/var/lib/agent-platform/reviews/kept";
/// Default age (2 hours, matching the verifier stage timeout) after which a `running` review is
/// considered stale and abandoned by `ap review reap` (`specs/ap/review.md` R12).
pub const STALE_RUNNING_SECONDS: u64 = 7_200;

/// Writes `bytes` to an immutable content-addressed file `<dir>/<sha>.md` (mode 0400) via a
/// temporary file and atomic `hard_link`, refusing symlinks and mismatched existing content.
pub fn keep_report_in(dir: &Path, sha: &str, bytes: &[u8]) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind, Write};
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    let valid_sha = sha.len() == 64
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !valid_sha || digest(bytes) != sha {
        return Err(Error::new(ErrorKind::InvalidInput, "invalid digest"));
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let dir_meta = std::fs::symlink_metadata(dir)?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(Error::new(ErrorKind::InvalidInput, "reviews dir invalid"));
    }
    let dst = dir.join(format!("{sha}.md"));
    let verify = |p: &Path| -> std::io::Result<bool> {
        let meta = std::fs::symlink_metadata(p)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(Error::new(ErrorKind::InvalidInput, "kept report invalid"));
        }
        Ok(digest(&std::fs::read(p)?) == sha)
    };
    match verify(&dst) {
        Ok(true) => return Ok(dst.to_string_lossy().into_owned()),
        Ok(false) => return Err(Error::new(ErrorKind::InvalidData, "kept report mismatch")),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp = dir.join(format!(".{sha}.{}.{nanos}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o400)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let link_res = std::fs::hard_link(&tmp, &dst);
    let _ = std::fs::remove_file(&tmp);
    match link_res {
        Ok(()) => Ok(dst.to_string_lossy().into_owned()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            if verify(&dst)? {
                Ok(dst.to_string_lossy().into_owned())
            } else {
                Err(Error::new(ErrorKind::InvalidData, "kept report mismatch"))
            }
        }
        Err(e) => Err(e),
    }
}

/// Verifies that a closed review's recorded report path is readable and matches `report_sha256`.
pub fn report_matches(s: &impl System, review: &Value) -> Result<(), &'static str> {
    let report = field(review, "report")
        .as_str()
        .and_then(|p| s.read(p).ok())
        .ok_or("report_missing")?;
    if field(review, "report_sha256").as_str() != Some(digest(&report).as_str()) {
        return Err("report_differs");
    }
    Ok(())
}

/// The value of property `k` of an object of a search's answer.
pub(crate) fn field<'a>(o: &'a Value, k: &str) -> &'a Value {
    &o["head"]["fields"][k]["value"]
}
/// Every object of one search, over its pages; the answer must be `ok` and qualified. On the
/// SQL store core (`engine/specs/ont/read-sql.md` R11), an absent `required: false` property of
/// an Ontology-owned type is null and does not make `qualified` false; `missing` and other
/// non-value kinds, an absent required property, and every property of a source-owned type stay
/// unknown unless the filter's three-valued verdict is false. The second value is the last
/// answer, whose `schema` names the installed schema's version.
pub(crate) fn objects(
    s: &mut impl System,
    r: &Value,
    kind: &str,
    all: Vec<Value>,
) -> Result<(Vec<Value>, Value), Failure> {
    let mut q = json!({"object_type": kind, "where": {"all": all}, "limit": 200});
    let mut found = vec![];
    for _ in 0..20 {
        let v = parse(ont(s, r, &["search"], &q)?, "store_answer_unreadable")?;
        let ok = v["status"] == "ok" && v["result"]["basis"]["qualified"] == true;
        require!(ok && v["result"]["objects"].is_array() => "store_answer_unreadable", kind);
        found.extend(
            v["result"]["objects"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
        q["continuation"] = v["result"]["continuation"].clone();
        if q["continuation"].is_null() {
            return Ok((found, v));
        }
    }
    Err(error("store_answer_unreadable", kind))
}
/// The closed reviews of kind `packet` of `head` that accepted, in `repository` (and of `task` when
/// given): the search names `kind`, `head`, `status` and the task, properties every review has;
/// `verdict` and `repository` are compared on the objects of the answer. `ap review` and
/// `ap deliver` read an accepting review only here.
pub(crate) fn accepting(
    s: &mut impl System,
    r: &Value,
    repository: &str,
    head: &str,
    _task: Option<Value>,
) -> Result<Vec<Value>, Failure> {
    let eq = |k: &str, v: Value| json!({"eq": [k, v]});
    let all = vec![
        eq("kind", json!("packet")),
        eq("head", json!(head)),
        eq("status", json!("closed")),
    ];
    let (found, _) = objects(s, r, "review", all)?;
    let accepts = |o: &Value| {
        field(o, "verdict") == "accept"
            && (field(o, "repository").as_str())
                .is_some_and(|r| crate::policy::same_repository(r, repository))
            && complete_id(&o["id"])
    };
    Ok(found.into_iter().filter(accepts).collect())
}
fn file(s: &impl System, path: &str, field: &str, code: &'static str) -> Result<Vec<u8>, Failure> {
    require!(Path::new(path).starts_with(s.work_root())
        && !Path::new(path).components().any(|c| matches!(c, Component::ParentDir)) => code, field);
    s.read(path).map_err(|_| error(code, field))
}
pub(crate) fn fields(
    s: &mut impl System,
    r: &Value,
    object: &Value,
    code: &'static str,
    field: &str,
) -> Result<Value, Failure> {
    let reply = ont(s, r, &["get"], &json!({"id":object})).map_err(|_| error(code, field))?;
    require!(reply.success => code, field);
    let v = parse(reply, code)?;
    require!(v["status"] == "ok" && v.get("code").is_none() && v.get("error").is_none() => code, field);
    let objects = v["result"]["objects"]
        .as_array()
        .ok_or_else(|| error(code, field))?;
    require!(objects.len() == 1 && objects[0]["id"] == *object => code, field);
    let head = text(&objects[0], "head").map_err(|_| error(code, field))?;
    let observations: Vec<_> = objects[0]["observations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|o| o["revision"] == head)
        .collect();
    require!(observations.len() == 1 && observations[0]["change"] != "retraction" => code, field);
    let fields = observations[0]["fields"]
        .as_object()
        .ok_or_else(|| error(code, field))?;
    Ok(Value::Object(
        fields
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    if v["kind"] == "value" {
                        v["value"].clone()
                    } else {
                        Value::Null
                    },
                )
            })
            .collect(),
    ))
}
fn non_empty_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// Resolves optional self-asserted caller attribution (`agent`, `session`) from stdin JSON
/// first, falling back to `AP_AGENT` / `AP_SESSION`, and omitting when absent.
/// NEVER synthesizes `"ap-review"` or `INVOCATION_ID` (Wave 16 16.4).
fn resolve_attribution(s: &impl System, r: &Value) -> (Option<String>, Option<String>) {
    let env = s.environment();
    let env_var = |name: &str| {
        env.iter()
            .rev()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| non_empty_trimmed(Some(v.as_str())))
    };
    let agent =
        non_empty_trimmed(r.get("agent").and_then(Value::as_str)).or_else(|| env_var("AP_AGENT"));
    let session = non_empty_trimmed(r.get("session").and_then(Value::as_str))
        .or_else(|| env_var("AP_SESSION"));
    (agent, session)
}

pub(crate) fn apply(
    s: &mut impl System,
    r: &Value,
    action: &str,
    request: String,
    parameters: Value,
) -> Result<Value, Failure> {
    apply_within(s, r, action, request, parameters, APPLY_ONT_MS)
}
fn apply_within(
    s: &mut impl System,
    r: &Value,
    action: &str,
    request: String,
    parameters: Value,
    ms: u64,
) -> Result<Value, Failure> {
    let mut body =
        json!({"action_type":action,"request_id":request,"role":"lead","parameters":parameters});
    let (agent, session) = resolve_attribution(s, r);
    if let Some(a) = agent {
        body["agent"] = json!(a);
    }
    if let Some(sess) = session {
        body["session"] = json!(sess);
    }
    let v = apply_answer(
        ont_within(s, r, &["action", "apply", "--client", "lead"], &body, ms)?,
        "store_answer_unreadable",
    )?;
    if refused(&v) {
        return Err(fail("store_refused", "apply", codes(&v)));
    }
    require!(v["status"] == "ok" && v.get("error").is_none() => "store_answer_unreadable", "apply");
    Ok(v)
}
pub(crate) fn pr(s: &mut impl System, repository: &str, number: &Value) -> Result<Value, Failure> {
    let policy = policy_of(s);
    let reply = crate::gate::call_gh(
        s,
        &policy,
        Some(repository),
        &args(&[
            "pr",
            "view",
            &number.to_string(),
            "--repo",
            repository,
            "--json",
            "state,baseRefName,headRefOid,headRefName,isCrossRepository",
        ]),
        &Value::Null,
        30_000,
    )?;
    // A call that failed says why in its reply, redacted as every `gh` reply that reaches a detail.
    if !reply.success {
        let said = crate::host::redact(&reply.bytes);
        return Err(fail("review_head_differs", "pull_request", json!(said)));
    }
    parse(reply, "review_head_differs")
}
/// The model family of `model` for `review.family` and `review.author_family` (work@33):
/// `opus`, `sonnet`, `haiku`, `fable` and `claude-*` -> `"anthropic"`;
/// `gemini-*` -> `"google"`; `gpt-*` -> `"openai"`; any other value -> `None`.
pub fn family_of(model: &str) -> Option<&'static str> {
    if matches!(model, "opus" | "sonnet" | "haiku" | "fable") || model.starts_with("claude-") {
        Some("anthropic")
    } else if model.starts_with("gemini-") {
        Some("google")
    } else if model.starts_with("gpt-") {
        Some("openai")
    } else {
        None
    }
}
fn pr_packet_reviews(
    s: &mut impl System,
    r: &Value,
    repository: &str,
    number: u64,
) -> Result<Vec<Value>, Failure> {
    let all = vec![json!({"eq": ["kind", "packet"]})];
    let (found, _) = objects(s, r, "review", all)?;
    Ok(found
        .into_iter()
        .filter(|o| {
            field(o, "repository")
                .as_str()
                .is_some_and(|repo| crate::policy::same_repository(repo, repository))
                && field(o, "pull_request").as_u64() == Some(number)
                && complete_id(&o["id"])
        })
        .collect())
}
/// The most closed reviews with the verdict `repair` a subject takes before a new one needs the user's word
/// (`specs/ap/review.md` R7).
pub(crate) const REPAIR_CAP: usize = 3;
/// A passing delegated decision that cleared the repair cap (`specs/ap/review.md` R7,
/// (`specs/ap/review.md` R7): the gate queues a confirmation question to the user before
/// applying `start_unit_review`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DelegatedCap {
    pub decision: String,
    pub intent: String,
    pub subject: String,
    pub repairs: usize,
}
impl DelegatedCap {
    pub(crate) fn question_key(&self) -> String {
        format!("q-cap-{}", &digest(self.decision.as_bytes())[..32])
    }
    pub(crate) fn text(&self) -> String {
        format!(
            "Delegate decision {} passed the repair cap of {} after {} repairs; confirm or revoke.",
            self.decision, self.subject, self.repairs
        )
    }
    pub(crate) fn readback(&self) -> String {
        format!("ont get decision {}", self.decision)
    }
    pub(crate) fn undo(&self) -> String {
        format!("revoke review {}", self.decision)
    }
}
/// Outcome of checking `again` against the repair cap of R7 (and R34 for a plan look).
pub(crate) enum AgainCheck {
    /// Passed via an owner `request` (no confirmation question).
    Request,
    /// Passed via a delegated `approval_with_reason` `decision` (must queue `ask_question`).
    Delegated(DelegatedCap),
    /// Refused with the given `again` reason code.
    Refused(&'static str),
}
fn refused_only(f: &Failure, code: &str) -> bool {
    if f.code != crate::store::REFUSED {
        return false;
    }
    let list = if f.detail.get("codes").is_some() {
        f.detail["codes"].clone()
    } else {
        codes(&f.detail)["codes"].clone()
    };
    list.as_array().is_some_and(|xs| {
        xs.iter().any(|x| x == code) && xs.iter().all(|x| x == code || x == "submission_criteria")
    })
}
/// Whether a `store_refused` failure reports `question_exists` alone (idempotent `ask_question`).
pub(crate) fn is_question_exists(f: &Failure) -> bool {
    refused_only(f, "question_exists")
}
fn ref_key<'a>(v: &'a Value, expected_type: &str) -> Option<&'a str> {
    v["native_key"]
        .as_str()
        .filter(|k| !k.is_empty() && v.get("object_type").is_none_or(|t| t == expected_type))
}
fn routed_to_intent(q: &Value, intent: &str) -> bool {
    (q["route"] == "intent" && ref_key(&q["intent"], "intent") == Some(intent))
        || (q["route"] == "subject" && ref_key(&q["subject"], "intent") == Some(intent))
}
/// Check `again` against the repair cap of R7:
/// tries a `request` key first (unchanged owner-word path); otherwise tries a `decision` key
/// (delegated path requiring `kind == "approval_with_reason"`, matching `basis` first line
/// `review-cap <subject>`, matching `intent` directly or via `wave.intent`, `at > after`, and
/// a current verified `delegation` `decision.request` routed to that `intent`). Reads only;
/// writes nothing.
pub(crate) fn check_again(
    s: &mut impl System,
    store: Option<&str>,
    again: &str,
    intent: Option<&str>,
    after: &str,
    subject: &str,
    repairs: usize,
) -> Result<AgainCheck, Failure> {
    let key = again.split_whitespace().next().unwrap_or_default();
    let key = key.strip_suffix(':').unwrap_or(key);
    if key.is_empty() {
        return Ok(AgainCheck::Refused("unknown_request"));
    }
    let read_req = crate::store::get_of::<crate::store::work::objects::Request>(s, store, key)
        .map_err(|mut f| {
            f.field = "again".into();
            f
        })?;
    if let Some(q) = read_req {
        if q["status"] != "current" {
            return Ok(AgainCheck::Refused("request_not_current"));
        }
        if !matches!(q["kind"].as_str(), Some("order" | "decision" | "answer")) {
            return Ok(AgainCheck::Refused("not_the_users_word"));
        }
        if q["said_at"].as_str().is_none_or(|said| said <= after) {
            return Ok(AgainCheck::Refused("said_before_the_newest_repair"));
        }
        if q["route"] == "aside" {
            return Ok(AgainCheck::Refused("not_routed_here"));
        }
        if let Some(intent) = intent
            && !routed_to_intent(&q, intent)
        {
            return Ok(AgainCheck::Refused("not_routed_here"));
        }
        return Ok(AgainCheck::Request);
    }
    let read_dec = crate::store::get_of::<crate::store::work::objects::Decision>(s, store, key)
        .map_err(|mut f| {
            f.field = "again".into();
            f
        })?;
    let Some(d) = read_dec else {
        return Ok(AgainCheck::Refused("unknown_request"));
    };
    // (1) kind == "approval_with_reason"
    if d["kind"] != "approval_with_reason" {
        return Ok(AgainCheck::Refused("not_a_delegated_decision"));
    }
    // (2) decision's intent (or wave -> wave.intent) equals review's intent; no review intent cannot pass.
    let Some(review_intent) = intent.filter(|i| !i.is_empty()) else {
        return Ok(AgainCheck::Refused("not_routed_here"));
    };
    let intent_matches = if !d["intent"].is_null() {
        ref_key(&d["intent"], "intent") == Some(review_intent)
    } else if let Some(wave_key) = ref_key(&d["wave"], "wave") {
        let wave = crate::store::get_of::<crate::store::work::objects::Wave>(s, store, wave_key)
            .map_err(|mut f| {
                f.field = "again".into();
                f
            })?;
        wave.as_ref()
            .is_some_and(|w| ref_key(&w["intent"], "intent") == Some(review_intent))
    } else {
        false
    };
    if !intent_matches {
        return Ok(AgainCheck::Refused("not_routed_here"));
    }
    // (3) decision.at strictly later than newest repair's closed_at
    if d["at"].as_str().is_none_or(|at| at <= after) {
        return Ok(AgainCheck::Refused("decided_before_the_newest_repair"));
    }
    // (4) decision.request is current, kind == delegation, words_verified == true, routed to intent, not aside.
    let Some(delegation_key) = ref_key(&d["request"], "request") else {
        return Ok(AgainCheck::Refused("delegation_not_current"));
    };
    let delegation =
        crate::store::get_of::<crate::store::work::objects::Request>(s, store, delegation_key)
            .map_err(|mut f| {
                f.field = "again".into();
                f
            })?;
    let Some(rq) = delegation else {
        return Ok(AgainCheck::Refused("delegation_not_current"));
    };
    if rq["status"] != "current" || rq["kind"] != "delegation" || rq["words_verified"] != true {
        return Ok(AgainCheck::Refused("delegation_not_current"));
    }
    if rq["route"] == "aside" || !routed_to_intent(&rq, review_intent) {
        return Ok(AgainCheck::Refused("not_routed_here"));
    }
    // (5) first line of decision.basis equals `review-cap <subject>`
    let expected_basis = format!("review-cap {subject}");
    let first_line = d["basis"]
        .as_str()
        .and_then(|b| b.split('\n').next())
        .map(|l| l.strip_suffix('\r').unwrap_or(l));
    if first_line != Some(expected_basis.as_str()) {
        return Ok(AgainCheck::Refused("not_a_delegated_decision"));
    }
    Ok(AgainCheck::Delegated(DelegatedCap {
        decision: key.to_owned(),
        intent: review_intent.to_owned(),
        subject: subject.to_owned(),
        repairs,
    }))
}
fn derived_review_key(client: &str, agent: &str, request_id: &str) -> String {
    let input = format!(
        "{}:{client}{}:{agent}{}:{request_id}",
        client.len(),
        agent.len(),
        request_id.len()
    );
    format!("act-rq-{}", &digest(input.as_bytes())[..32])
}
/// Validate `start_unit_review` before queuing `ask_question` on the delegated path.
/// Returns `Ok(true)` when valid, `Ok(false)` when `duplicate_running_review` is caused by an
/// existing review of this exact `request_id` (idempotent retry — skip `ask_question` and let
/// `apply` return `already_applied`), and `Err(store_refused)` otherwise with zero writes.
fn validate_start(
    s: &mut impl System,
    r: &Value,
    request: &str,
    parameters: &Value,
) -> Result<bool, Failure> {
    let body = json!({
        "action_type": "start_unit_review",
        "request_id": request,
        "role": "lead",
        "parameters": parameters,
    });
    let v = apply_answer(
        ont(s, r, &["action", "validate", "--client", "lead"], &body)?,
        "store_answer_unreadable",
    )?;
    if refused(&v) {
        return Err(fail("store_refused", "apply", codes(&v)));
    }
    require!(v["status"] == "ok" && v.get("error").is_none() => "store_answer_unreadable", "apply");
    let valid = v["result"]["valid"]
        .as_bool()
        .ok_or_else(|| error("store_answer_unreadable", "apply"))?;
    if valid {
        return Ok(true);
    }
    let failed = codes(&v);
    let only_dup = failed["codes"]
        .as_array()
        .is_some_and(|xs| xs.len() == 1 && xs[0] == "duplicate_running_review");
    if only_dup {
        let store = r.get("store").and_then(Value::as_str);
        let agent = effective_agent(s, r);
        let key = derived_review_key("lead", &agent, request);
        if crate::store::get_of::<crate::store::work::objects::Review>(s, store, &key)?.is_some() {
            return Ok(false);
        }
    }
    Err(fail("store_refused", "apply", failed))
}
/// Queue the confirmation question for a delegated cap override; treats both `already_applied`
/// and `question_exists` alone as idempotent success. Never withdraws on a subsequent race refusal
/// because a losing concurrent call would destroy the winning review's question.
fn queue_cap_question(s: &mut impl System, r: &Value, cap: &DelegatedCap) -> Result<(), Failure> {
    let q_key = cap.question_key();
    let req_id = format!("rv-q-cap-{}", &digest(cap.decision.as_bytes())[..32]);
    let params = json!({
        "question": crate::host::id("question", &q_key),
        "intent": crate::host::id("intent", &cap.intent),
        "from": "ap-review",
        "to": "user",
        "class": "decision",
        "text": cap.text(),
        "default_answer": "confirm",
        "readback": cap.readback(),
        "undo": cap.undo(),
    });
    match apply(s, r, "ask_question", req_id, params) {
        Ok(v) => {
            let _ = v["result"]["outcome"] == "applied";
            Ok(())
        }
        Err(f) if is_question_exists(&f) => Ok(()),
        Err(f) => Err(f),
    }
}
/// R7: a pull request without a unit whose packet reviews hold `REPAIR_CAP` or more with the verdict `repair`
/// (any status: a revoked review still counts; an abandoned one has no verdict; a carried one is `accept`) takes
/// a new review only when `again` passes `check_again` against the newest of them, else `review_round_cap`.
/// Judged after the request's members and the prompt are read and before the pull request is read from the
/// hosting service and anything is applied. Returns the delegated cap metadata when `again` passed via a
/// delegated decision so the caller queues `ask_question` before `start_unit_review`.
fn repair_cap(
    s: &mut impl System,
    r: &Value,
    repository: &str,
    number: u64,
) -> Result<Option<DelegatedCap>, Failure> {
    let again = match r.get("again") {
        None => None,
        Some(v) => {
            let a = v
                .as_str()
                .filter(|a| !a.trim().is_empty() && a.len() <= 600 && !a.contains(['\n', '\r']));
            Some(a.ok_or_else(|| error("invalid_input", "again"))?)
        }
    };
    let reviews = pr_packet_reviews(s, r, repository, number)?;
    let repairs: Vec<&Value> = reviews
        .iter()
        .filter(|o| field(o, "verdict") == "repair")
        .collect();
    if repairs.len() < REPAIR_CAP {
        return Ok(None);
    }
    let newest = repairs
        .iter()
        .filter_map(|o| field(o, "closed_at").as_str())
        .max()
        .unwrap_or_default()
        .to_owned();
    let mut detail = json!({"repairs": repairs.len(), "limit": REPAIR_CAP, "newest": newest});
    let Some(again) = again else {
        return Err(fail("review_round_cap", "pull_request", detail));
    };
    let store = r.get("store").and_then(Value::as_str);
    let intent = r.get("intent").and_then(|i| match i {
        Value::String(t) => Some(t.as_str()),
        other => other["native_key"].as_str(),
    });
    let subject = format!("{repository}#{number}");
    match check_again(s, store, again, intent, &newest, &subject, repairs.len())? {
        AgainCheck::Request => Ok(None),
        AgainCheck::Delegated(cap) => Ok(Some(cap)),
        AgainCheck::Refused(why) => {
            detail["again"] = json!(why);
            Err(fail("review_round_cap", "again", detail))
        }
    }
}
/// The host's policy file as one JSON object, or null when it is absent or unreadable.
fn policy_of(s: &impl System) -> Value {
    let file = s
        .policy_file()
        .and_then(|p| s.read(&p.to_string_lossy()).ok());
    file.and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
/// Whether a start request names a unit: a `unit` member that is null names none (the engine drops a null
/// optional parameter, so such a start records a review without a unit and is judged as one).
fn names_unit(r: &Value) -> bool {
    r.get("unit").is_some_and(|u| !u.is_null())
}
/// An owner word is good within this many seconds of its grant, by the store's clock (`specs/ap/merge.md` R22,
/// `specs/ap/review.md` R14).
pub(crate) const WORD_SECONDS: u64 = 86_400;
/// The longest key of an owner word.
pub(crate) const WORD_KEY_MAX: usize = 120;
/// Checks an owner word by the rules and order of `specs/ap/review.md` R14: `word` is granted,
/// of the class `bypass_merge`, for a target `target` accepts, of a request with `words_verified`
/// true, and at most `WORD_SECONDS` old by the store's clock; else the refusal
/// `word_not_granted`, `word_other_act`, `word_other_target`, `word_not_verified` or `word_expired`
/// (field `owner_word`), checked in that order. It reads the word and uses nothing:
/// `ap merge break-glass` (`specs/ap/merge.md` R22), the same-family admission of `ap review start`
/// (`specs/ap/review.md` R14) and the weakened-gate admission of `ap review close`
/// (`specs/ap/review.md` R18) share it.
pub(crate) fn check_owner_word(
    s: &mut impl System,
    store: Option<&str>,
    word: &str,
    target: impl Fn(&str) -> bool,
) -> Result<(), Failure> {
    let refuse = |code: &'static str, detail: Value| Err(fail(code, "owner_word", detail));
    let Some((_, w, now)) = crate::store::head_now(s, store, "owner_word", word)? else {
        return refuse("word_not_granted", json!("unknown"));
    };
    if w["status"] != "granted" {
        return refuse("word_not_granted", json!(w["status"]));
    }
    if w["act_class"] != "bypass_merge" {
        return refuse("word_other_act", json!(w["act_class"]));
    }
    if !w["target"].as_str().is_some_and(target) {
        return refuse("word_other_target", Value::Null);
    }
    let request = w["request"]["native_key"].as_str().unwrap_or_default();
    let verified = match request {
        "" => false,
        key => crate::store::get(s, store, "request", key)?
            .is_some_and(|q| q["words_verified"] == true),
    };
    if !verified {
        return refuse("word_not_verified", Value::Null);
    }
    let now = now.ok_or_else(|| error("store_answer_unreadable", "owner_word"))?;
    let granted = w["granted_at"].as_str().and_then(crate::run::parse_rfc3339);
    if granted.is_none_or(|g| now > g + WORD_SECONDS) {
        return refuse("word_expired", json!(w["granted_at"]));
    }
    Ok(())
}
/// Whether `target` is `<repository>#<n>[,<n>...][;<repository>#<n>[,<n>...]...]:same_family_review`: groups
/// joined by `;`, each repository `owner/name` and named once, 1 to 10 numbers in all (each without a sign or a
/// leading zero, in any order), and the group of `repository` holds `pull_request` (`specs/ap/review.md` R14).
/// A target holding `@` (a break-glass target) never passes.
fn same_family_target(target: &str, repository: &str, pull_request: u64) -> bool {
    let Some(body) = target.strip_suffix(":same_family_review") else {
        return false;
    };
    let name = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
    };
    let number =
        |n: &str| !n.is_empty() && !n.starts_with('0') && n.bytes().all(|c| c.is_ascii_digit());
    let mut seen: Vec<&str> = Vec::new();
    let mut total = 0usize;
    let mut found = false;
    for group in body.split(';') {
        let Some((repo, list)) = group.split_once('#') else {
            return false;
        };
        let good_repo = repo
            .split_once('/')
            .is_some_and(|(o, n)| name(o) && name(n));
        if !good_repo || seen.contains(&repo) {
            return false;
        }
        seen.push(repo);
        for n in list.split(',') {
            if !number(n) {
                return false;
            }
            total += 1;
            if repo == repository && n.parse() == Ok(pull_request) {
                found = true;
            }
        }
    }
    (1..=10).contains(&total) && found
}
/// The member `owner_word` of a start: absent (or null), or a key without whitespace of 1 to `WORD_KEY_MAX` bytes on
/// a request with `pull_request` and without a unit; else `invalid_input` (field `owner_word`).
fn owner_word(r: &Value) -> Result<Option<&str>, Failure> {
    match r.get("owner_word") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|w| !w.is_empty() && w.len() <= WORD_KEY_MAX)
            .filter(|w| !w.contains(char::is_whitespace))
            .filter(|_| r.get("pull_request").is_some() && !names_unit(r))
            .map(Some)
            .ok_or_else(|| error("invalid_input", "owner_word")),
    }
}
/// Checks whether a pull request (or landed packet) touches a path matching `units.approval.guarded`
/// or the R15 union of `ci/gate-files.json`, failing closed if unreadable or unrefreshed
/// (`specs/ap/review.md` R6, R14, R15), or only one matching `reviews.owner_word_paths` when the policy
/// has that member (R25). Returns `None` when no guarded or gate path matched, or
/// `Some(detail)` describing the `review_same_family` refusal.
fn guarded_path_refusal(
    s: &mut impl System,
    r: &Value,
    policy: &Value,
    model_family: &str,
    author_family: &str,
) -> Option<Value> {
    let check = match (
        crate::policy::approval(policy),
        crate::policy::owner_word_paths(policy),
        r.get("repository").and_then(Value::as_str),
        r.get("base").and_then(Value::as_str),
        r.get("head").and_then(Value::as_str),
    ) {
        (_, Err(_), ..) => Err("owner_word_paths_invalid".to_owned()),
        (Ok(Some(approval)), Ok(only), Some(repository), Some(base), Some(head)) => {
            let only = only.as_deref();
            gate::matched_guarded_paths(s, repository, base, head, &approval.guarded, only)
        }
        _ => Err("missing_inputs_or_approval".to_owned()),
    };
    match check {
        Ok(matched) if matched.is_empty() => None,
        Ok(matched) => Some(json!({
            "family": model_family,
            "author_family": author_family,
            "reason": "guarded_path",
            "paths": matched,
        })),
        Err(cause) => Some(json!({
            "family": model_family,
            "author_family": author_family,
            "reason": "paths_unreadable",
            "cause": cause,
        })),
    }
}
/// Admits a pull request under R14 when `owner_word` is supplied and valid; otherwise refuses
/// `review_same_family` (field `model`) with `detail`.
fn admit_by_owner_word_or_refuse(
    s: &mut impl System,
    r: &Value,
    derived_author_family: Option<&'static str>,
    detail: Value,
) -> Result<(bool, Option<&'static str>), Failure> {
    if let Some(word) = owner_word(r)? {
        let repository = text(r, "repository")?;
        let number = r["pull_request"].as_u64().unwrap_or_default();
        let store = r.get("store").and_then(Value::as_str);
        check_owner_word(s, store, word, |t| {
            same_family_target(t, repository, number)
        })?;
        return Ok((true, derived_author_family));
    }
    Err(fail("review_same_family", "model", detail))
}
/// The admission of a start of a pull request (with or without a unit), or of a packet of a repository without a pull
/// request (with or without a unit) (`specs/ap/review.md` R6): whether the review records `same_family_admitted`
/// `true`. When `reviews.models` is present in the policy, `model` must appear in that list on both kinds before the
/// rank check and before any store write, else `reviewer_not_admitted` (field `model`, detail `{"model","models"}`);
/// `owner_word` does not lift it. When `reviews.rank` is present in the policy, both kinds require `author_model` and must pass the rank
/// check before any unit+pull-request early return, before `owner_word` (R14), before reading the prompt file, and
/// before any store call; a refusal names which model(s) are unranked and the rank `groups`.
/// The family and quota rules apply only to a pull request without a unit, or a packet of a repository without a pull
/// request (with or without a unit); a pull request with a unit skips them after the rank check. With
/// `routing.cross_family` true (for those starts), both `author_family` and `family_of(model)` must be known and unequal (else `invalid_input`,
/// `cross_family_unavailable`, or `review_same_family`; never admitted via `others_short`; equal families are admitted
/// only by a standing pair in `reviews.same_family_pairs` (with `author_model`) or by the owner's word of R14, without the quota probe), eligible runtimes
/// for `model` are resolved strictly from reviewer-applicable tiers of `quota_routing.tiers` (`review_large`
/// else `large`, `review_medium` else `medium`) and mapped to configured accounts via `policy.accounts` R6
/// precedence (filtered to exact `requested_account` when supplied), and at least one resolved pair must be
/// measured at or above `quota_routing.min_remaining_percent` on one snapshot (else `cross_family_unavailable`). With `cross_family`
/// false a look on the author's family records `same_family_admitted: true`, except that when `author_model` equals
/// `model` and the policy has `units.approval`, changed paths must match neither `units.approval.guarded` nor the R15
/// gate files (else a pull request needs `owner_word` of R14 or refuses `review_same_family`, and a packet without a
/// pull request is refused). An absent policy or member admits nothing. Reads `model`, optional `account`, policy and
/// snapshot only, before the prompt file and any write. Returns `(same_family_admitted, derived_author_family)`.
fn start_admission(
    s: &mut impl System,
    r: &Value,
    requested_account: Option<&str>,
) -> Result<(bool, Option<&'static str>), Failure> {
    // A packet of a repository is admitted with or without its pull request: `accepting` finds the closed review
    // by kind, head and repository alone, so a look at a landed head opens the gate of `ap deliver` as well.
    let landed_packet = r.get("kind").and_then(Value::as_str) == Some("packet")
        && r.get("repository").is_some_and(|v| !v.is_null());
    let has_pull_request = r.get("pull_request").is_some();
    if !has_pull_request && !landed_packet {
        return Ok((false, None));
    }
    let policy = policy_of(s);
    // Reviewer allowlist (`specs/ap/review.md` R6) runs before the rank check, unit+PR early
    // return, `owner_word` (R14), and any store write.
    if let Some(models) = crate::policy::review_models(&policy)? {
        let model = text(r, "model")?;
        if !models.iter().any(|m| m == model) {
            return Err(fail(
                "reviewer_not_admitted",
                "model",
                json!({"model": model, "models": models}),
            ));
        }
    }
    // Review-rank enforcement (`specs/ap/review.md` R6) runs whenever `reviews.rank` is present on
    // any pull-request review (with or without a unit) or any packet of a repository without a pull
    // request (with or without a unit), before the unit+PR early return and before `owner_word`
    // (R14) so neither can lift rank.
    let mut derived_author_family: Option<&'static str> = None;
    if let Some(rank) = crate::policy::review_rank(&policy)? {
        let author_model = r
            .get("author_model")
            .and_then(Value::as_str)
            .filter(|m| crate::run::model_name(m, false))
            .ok_or_else(|| error("invalid_input", "author_model"))?;
        derived_author_family = family_of(author_model);
        if let Some(v) = r.get("author_family") {
            let af = v
                .as_str()
                .filter(|f| matches!(*f, "anthropic" | "google" | "openai"))
                .ok_or_else(|| error("invalid_input", "author_family"))?;
            if derived_author_family != Some(af) {
                return Err(error("invalid_input", "author_family"));
            }
        }
        let model = text(r, "model")?;
        let reviewer_rank = crate::policy::rank_of(&rank, model);
        let author_rank = crate::policy::rank_of(&rank, author_model);
        let ok = match (reviewer_rank, author_rank) {
            (Some(rr), Some(ar)) => rr <= ar,
            _ => false,
        };
        if !ok {
            let unranked: Vec<&str> = [
                reviewer_rank.is_none().then_some("model"),
                author_rank.is_none().then_some("author_model"),
            ]
            .into_iter()
            .flatten()
            .collect();
            let mut detail = json!({
                "model": model,
                "author_model": author_model,
                "reviewer_rank": reviewer_rank,
                "author_rank": author_rank,
                "groups": rank,
            });
            if !unranked.is_empty() {
                detail["unranked"] = json!(unranked);
            }
            return Err(fail("review_below_author", "model", detail));
        }
    }
    // The family and quota rules for a unit beside a pull request stay as they were.
    if has_pull_request && names_unit(r) {
        return Ok((false, derived_author_family));
    }
    let Some(cross) = policy
        .pointer("/routing/cross_family")
        .and_then(Value::as_bool)
    else {
        return Ok((false, derived_author_family));
    };
    if !cross {
        let Some(model) = r.get("model").and_then(Value::as_str) else {
            return Ok((false, derived_author_family));
        };
        let author = r
            .get("author_family")
            .and_then(Value::as_str)
            .filter(|f| matches!(*f, "anthropic" | "google" | "openai"))
            .or(derived_author_family);
        let same_model = r
            .get("author_model")
            .and_then(Value::as_str)
            .is_some_and(|am| am == model);
        if same_model && policy.pointer("/units/approval").is_some() {
            let model_family = family_of(model).or(author).unwrap_or("unknown");
            let author_family = author.unwrap_or(model_family);
            if let Some(detail) = guarded_path_refusal(s, r, &policy, model_family, author_family) {
                return admit_by_owner_word_or_refuse(s, r, derived_author_family, detail);
            }
            return Ok((true, derived_author_family));
        }
        let Some(author) = author else {
            return Ok((false, derived_author_family));
        };
        return Ok((family_of(model) == Some(author), derived_author_family));
    }
    let author = match r.get("author_family") {
        Some(v) => v
            .as_str()
            .filter(|f| matches!(*f, "anthropic" | "google" | "openai"))
            .ok_or_else(|| error("invalid_input", "author_family"))?,
        None => derived_author_family.ok_or_else(|| error("invalid_input", "author_family"))?,
    };
    let model = text(r, "model")?;
    let Some(model_family) = family_of(model) else {
        return Err(fail(
            "cross_family_unavailable",
            "model",
            json!({
                "reason": "model_family_unknown",
                "model": model,
                "author_family": author,
            }),
        ));
    };
    if model_family == author {
        // A standing `[author_model, model]` pair in `reviews.same_family_pairs` admits a
        // pull request (never a landed packet) only when `base` matches R15's merge base and no
        // changed path to `head` matches `units.approval.guarded` or the R15 union of
        // `ci/gate-files.json`, failing closed if unreadable or unrefreshed
        // (`specs/ap/review.md` R6, R14, R15).
        let mut pair_refusal: Option<Value> = None;
        if has_pull_request
            && let Some(author_model) = r.get("author_model").and_then(Value::as_str)
            && let Some(pairs) = crate::policy::same_family_pairs(&policy)?
            && pairs
                .iter()
                .any(|(a, rev)| a == author_model && rev == model)
        {
            match guarded_path_refusal(s, r, &policy, model_family, author) {
                None => return Ok((true, derived_author_family)),
                Some(detail) => pair_refusal = Some(detail),
            }
        }
        // The owner's word for this pull request admits it (R14); without it nothing opens.
        let detail = pair_refusal
            .unwrap_or_else(|| json!({"family": model_family, "author_family": author}));
        return admit_by_owner_word_or_refuse(s, r, derived_author_family, detail);
    }
    let Some(cfg) = crate::status::quota::config(&policy)? else {
        return Err(fail(
            "cross_family_unavailable",
            "model",
            json!({"reason": "quota_routing_absent", "model": model}),
        ));
    };
    let mut pairs = crate::status::quota::review_model_accounts(&policy, &cfg, model);
    if let Some(req_acct) = requested_account {
        let needle = req_acct.trim_end_matches('/');
        pairs.retain(|(_, a)| a.trim_end_matches('/') == needle);
    }
    if pairs.is_empty() {
        return Err(fail(
            "cross_family_unavailable",
            "model",
            json!({
                "reason": "account_not_configured",
                "model": model,
                "account": requested_account,
            }),
        ));
    }
    let store = r.get("store").and_then(Value::as_str);
    let snapshot = crate::status::quota::report_with_store(s, &policy, store);
    let healthy = pairs.iter().any(|(rt, acct)| {
        crate::status::quota::review_account_ready(&policy, &cfg, &snapshot, rt, model, acct)
    });
    if !healthy {
        return Err(fail(
            "cross_family_unavailable",
            "model",
            json!({
                "reason": "quota_exhausted_or_unmeasured",
                "model": model,
                "account": requested_account,
            }),
        ));
    }
    Ok((false, derived_author_family))
}
/// When `ap review start` has a pull request with no `unit`, look for a unique open unit
/// (not `dropped`, `merged`, or `done`) matching the PR's `headRefName` (and whose `repository`,
/// when present, matches `repository` via `same_repository`):
/// - Pass 1 (exact branch): units whose `branch` equals `head_branch`.
/// - Pass 2 (fallback, only when Pass 1 has 0 matches): when `head_branch` contains `/` and the
///   segment after the last `/` is non-empty, units whose `_key` (`id.native_key`) equals that suffix.
///
/// Returns `Ok(Some((unit_id, optional_intent_id)))` only when exactly one unit matches in the
/// selected pass; multiple matches in Pass 1 fail closed without falling back.
fn resolve_unit_by_branch(
    s: &mut impl System,
    r: &Value,
    repository: &str,
    head_branch: &str,
) -> Result<Option<(Value, Option<Value>)>, Failure> {
    let (units, _) = objects(s, r, "unit", vec![])?;
    let open_units: Vec<Value> = units
        .into_iter()
        .filter(|o| {
            let state = field(o, "state").as_str().unwrap_or("");
            if matches!(state, "dropped" | "merged" | "done") {
                return false;
            }
            match field(o, "repository").as_str() {
                Some(repo) => crate::policy::same_repository(repo, repository),
                None => true,
            }
        })
        .collect();
    let exact: Vec<&Value> = open_units
        .iter()
        .filter(|o| field(o, "branch").as_str() == Some(head_branch))
        .collect();
    let chosen = match exact.as_slice() {
        [only] => *only,
        [] => {
            let Some((_, suffix)) = head_branch.rsplit_once('/').filter(|(_, s)| !s.is_empty())
            else {
                return Ok(None);
            };
            let fallback: Vec<&Value> = open_units
                .iter()
                .filter(|o| o["id"]["native_key"].as_str() == Some(suffix))
                .collect();
            match fallback.as_slice() {
                [only] => *only,
                _ => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    let unit_id = chosen["id"].clone();
    if !complete_id(&unit_id) || unit_id["object_type"] != "unit" {
        return Ok(None);
    }
    let intent_id = Some(field(chosen, "intent").clone())
        .filter(|i| complete_id(i) && i["object_type"] == "intent");
    Ok(Some((unit_id, intent_id)))
}

/// Total wall-clock bound for looking up `author_run` on `ap review start`.
const AUTHOR_RUN_SEARCH_MS: u64 = 5_000;
/// Total wall-clock bound shared by `start_run` and `close_run` for `author_session`.
const AUTHOR_SESSION_MS: u64 = 5_000;
/// Bound of `crate::host::ont`, used by `apply` and the single recovery read on
/// `request_id_reused`.
const APPLY_ONT_MS: u64 = 30_000;
/// Only runs that started within the last 14 days are candidates for `author_run`.
const AUTHOR_RUN_MAX_AGE_SECS: u64 = 14 * 86_400;

struct AuthorSession<'a> {
    session: &'a str,
    model: &'a str,
    effort: Option<&'a str>,
}

fn parse_author_session(raw: &Value) -> Option<AuthorSession<'_>> {
    let obj = raw.as_object()?;
    if !obj
        .keys()
        .all(|k| matches!(k.as_str(), "session" | "model" | "effort"))
    {
        return None;
    }
    let session = obj
        .get("session")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 200)?;
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 80)?;
    let effort = match obj.get("effort") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 20)?,
        ),
    };
    Some(AuthorSession {
        session,
        model,
        effort,
    })
}

fn close_author_marker(
    s: &mut impl System,
    r: &Value,
    run_id: &Value,
    deadline: std::time::Instant,
) {
    let ms = time_left(s, deadline);
    if ms > 0
        && let Some(key) = run_id["native_key"].as_str()
    {
        let rid = format!("rv-author-close-{}", &digest(key.as_bytes())[..40]);
        let _ = apply_within(
            s,
            r,
            "close_run",
            rid,
            json!({"run": run_id, "state": "ok"}),
            ms,
        );
    }
}

fn pick_author_marker<'a>(objects: &'a [Value], trace_id: &str, now: u64) -> Option<&'a Value> {
    let absent = |o: &Value, k: &str| match o["head"]["fields"].get(k) {
        None => true,
        Some(f) => f["kind"] == "missing" || (f["kind"] == "value" && f["value"].is_null()),
    };
    objects
        .iter()
        .filter_map(|o| {
            let started = field(o, "started_at")
                .as_str()
                .and_then(crate::run::parse_rfc3339)?;
            let status = field(o, "status");
            (complete_id(&o["id"])
                && o["id"]["object_type"] == "run"
                && field(o, "trace_id").as_str() == Some(trace_id)
                && field(o, "role") == "lead"
                && field(o, "runtime") == "claude"
                && absent(o, "record")
                && absent(o, "unit")
                && (status == "running" || (status == "closed" && field(o, "state") == "ok"))
                && now <= started.saturating_add(AUTHOR_RUN_MAX_AGE_SECS))
            .then_some((started, o))
        })
        .min_by_key(|(s, o)| {
            (
                *s,
                field(o, "started_at").as_str().unwrap_or(""),
                o["id"]["native_key"].as_str().unwrap_or(""),
            )
        })
        .map(|(_, o)| o)
}

/// Records the caller-declared `author_session` as a closed `lead`/`claude` run marker with
/// `start_run`'s request id derived from `(repository, branch, session, model, effort, intent)`
/// and `close_run`'s from the run's key (`specs/ap/review.md` R23). Both applies share
/// `AUTHOR_SESSION_MS`. Never refuses the review: malformed input or a failed `start_run` returns
/// `why: "session_refused"`; if `start_run` succeeded and `close_run` failed, the existing run is
/// still named with `why: "session"`.
fn record_author_session(
    s: &mut impl System,
    r: &Value,
    raw: &Value,
    repository: &str,
    head_branch: &str,
    trace_id: &str,
    intent: Option<&Value>,
) -> (Option<Value>, AuthorRunSearch) {
    let refused = || {
        (
            None,
            AuthorRunSearch {
                found: None,
                matched: 0,
                why: Some("session_refused"),
            },
        )
    };
    let Some(parsed) = parse_author_session(raw) else {
        return refused();
    };
    let intent_key = intent.and_then(|v| v["native_key"].as_str());
    let key_input = json!([
        repository,
        head_branch,
        parsed.session,
        parsed.model,
        parsed.effort,
        intent_key,
    ])
    .to_string();
    let start_req = format!("rv-author-start-{}", &digest(key_input.as_bytes())[..40]);
    let mut start_params = json!({
        "role": "lead",
        "runtime": "claude",
        "model": parsed.model,
        "session": parsed.session,
        "trace_id": trace_id,
    });
    if let Some(effort) = parsed.effort {
        start_params["effort"] = json!(effort);
    }
    if let Some(intent_id) = intent {
        start_params["intent"] = intent_id.clone();
    }
    let deadline = s.now() + std::time::Duration::from_millis(AUTHOR_SESSION_MS);
    let ms = time_left(s, deadline);
    if ms == 0 {
        return refused();
    }
    let Ok(v) = apply_within(s, r, "start_run", start_req, start_params, ms) else {
        return refused();
    };
    let Some(edits) = v["result"]["edits"].as_array() else {
        return refused();
    };
    if !(edits.len() == 1
        && edits[0]["change"] == "initial"
        && complete_id(&edits[0]["id"])
        && edits[0]["id"]["object_type"] == "run")
    {
        return refused();
    }
    let run_id = edits[0]["id"].clone();
    let run_key = run_id["native_key"].as_str().map(str::to_owned);
    close_author_marker(s, r, &run_id, deadline);
    (
        Some(run_id),
        AuthorRunSearch {
            found: run_key,
            matched: 0,
            why: Some("session"),
        },
    )
}

struct AuthorRunSearch {
    found: Option<String>,
    matched: usize,
    why: Option<&'static str>,
}

impl AuthorRunSearch {
    fn to_json(&self) -> Value {
        json!({
            "found": self.found,
            "matched": self.matched,
            "why": self.why,
        })
    }
}

fn time_left(s: &impl System, deadline: std::time::Instant) -> u64 {
    u64::try_from(deadline.saturating_duration_since(s.now()).as_millis()).unwrap_or(0)
}

fn effective_agent(s: &impl System, r: &Value) -> String {
    if let Some(a) = resolve_attribution(s, r).0 {
        return a;
    }
    s.environment()
        .into_iter()
        .rev()
        .find(|(k, _)| k == "ONT_AGENT")
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
        .unwrap_or_default()
}

fn head_fields(v: &Value, object: &Value) -> Option<serde_json::Map<String, Value>> {
    if v["status"] != "ok" || v.get("code").is_some() || v.get("error").is_some() {
        return None;
    }
    let objects = v["result"]["objects"].as_array()?;
    let [obj] = objects.as_slice() else {
        return None;
    };
    if obj["id"] != *object {
        return None;
    }
    let head = obj["head"].as_str().filter(|s| !s.is_empty())?;
    let obs: Vec<_> = obj["observations"]
        .as_array()?
        .iter()
        .filter(|o| o["revision"] == head)
        .collect();
    let [only] = obs.as_slice() else {
        return None;
    };
    if only["change"] == "retraction" {
        return None;
    }
    only["fields"].as_object().cloned()
}

/// Reads the derived review object for `request_id` within `ms` milliseconds.
/// Returns `Ok(Some(author_run))` when the review exists, `Ok(None)` when the store answers
/// `unavailable`, or `Err("timeout" | "refused")` on timeout, refusal, or unreadable reply.
fn read_derived_review(
    s: &mut impl System,
    r: &Value,
    request_id: &str,
    ms: u64,
) -> Result<Option<Option<Value>>, &'static str> {
    let agent = effective_agent(s, r);
    let key = derived_review_key("lead", &agent, request_id);
    let review_obj = crate::host::id("review", &key);
    let v = match crate::host::ont_within(s, r, &["get"], &json!({"id": review_obj}), ms) {
        Err(f) if f.code == "process_failed" && f.detail["cause"] == "timeout" => {
            return Err("timeout");
        }
        Err(_) => return Err("refused"),
        Ok(reply) => {
            let Ok(v) = serde_json::from_slice::<Value>(&reply.bytes) else {
                return Err("refused");
            };
            if v["status"] == "refused" && v["code"] == "unavailable" {
                return Ok(None);
            }
            if !reply.success || v["status"] != "ok" {
                return Err("refused");
            }
            v
        }
    };
    let Some(obj_fields) = head_fields(&v, &review_obj) else {
        return Err("refused");
    };
    let existing = obj_fields
        .get("author_run")
        .filter(|f| f["kind"] == "value")
        .map(|f| &f["value"])
        .filter(|val| complete_id(val) && val["object_type"] == "run")
        .cloned();
    Ok(Some(existing))
}

/// Resolves `author_run` for `ap review start` on a pull request (`specs/ap/review.md` R22):
/// 1. Caller-supplied `author_run` wins untouched (`why: "caller"`).
/// 2. Check the review derived from this call's `request_id`; if it already exists, carry
///    the `author_run` it holds (or none) so a retry never differs from the first call
///    (`why: "already_started"`).
/// 3. When `isCrossRepository` is `Some(false)`, search `run` objects with
///    `trace_id == "branch:<repository>#<headRefName>"` (using `headRefName` from `pr()`,
///    never from the caller), role `implementer` or `fixer`, `status == "closed"`,
///    `state == "ok"`, and `started_at` within the last 14 days, choosing the newest by
///    `(ended_at, started_at, native_key)`.
///
/// The whole lookup (steps 2 and 3) is bounded to `AUTHOR_RUN_SEARCH_MS` (5 s) and never
/// refuses or writes anything on a miss, multi-page result (`why: "too_many"`), timeout, or
/// store refusal.
fn resolve_author_run(
    s: &mut impl System,
    r: &Value,
    request_id: &str,
    repository: &str,
    pr_info: &Value,
) -> (Option<Value>, AuthorRunSearch) {
    if let Some(v) = r.get("author_run").filter(|v| !v.is_null()) {
        let key = v["native_key"]
            .as_str()
            .or_else(|| v.as_str())
            .map(str::to_owned);
        return (
            Some(v.clone()),
            AuthorRunSearch {
                found: key,
                matched: 0,
                why: Some("caller"),
            },
        );
    }
    let deadline = s.now() + std::time::Duration::from_millis(AUTHOR_RUN_SEARCH_MS);
    let miss = |why: &'static str| {
        (
            None,
            AuthorRunSearch {
                found: None,
                matched: 0,
                why: Some(why),
            },
        )
    };
    let ms = time_left(s, deadline);
    if ms == 0 {
        return miss("timeout");
    }
    match read_derived_review(s, r, request_id, ms) {
        Ok(_) | Err(_) if s.now() >= deadline => return miss("timeout"),
        Err(why) => return miss(why),
        Ok(Some(existing)) => {
            let found = existing
                .as_ref()
                .and_then(|val| val["native_key"].as_str())
                .map(str::to_owned);
            return (
                existing,
                AuthorRunSearch {
                    found,
                    matched: 0,
                    why: Some("already_started"),
                },
            );
        }
        Ok(None) => {}
    }
    if pr_info["isCrossRepository"].as_bool() != Some(false) {
        return miss("none");
    }
    let Some(head_branch) = pr_info["headRefName"].as_str().filter(|b| !b.is_empty()) else {
        return miss("none");
    };
    let trace_id = format!("branch:{repository}#{head_branch}");
    if trace_id.len() > 128 {
        return miss("none");
    }
    let ms = time_left(s, deadline);
    if ms == 0 {
        return miss("timeout");
    }
    let q = json!({
        "object_type": "run",
        "where": {"all": [{"eq": ["trace_id", trace_id]}]},
        "limit": 200,
    });
    let v = match crate::host::ont_within(s, r, &["search"], &q, ms) {
        Err(f) if f.code == "process_failed" && f.detail["cause"] == "timeout" => {
            return miss("timeout");
        }
        Err(_) => {
            return miss(if s.now() >= deadline {
                "timeout"
            } else {
                "refused"
            });
        }
        Ok(reply) => {
            if s.now() >= deadline {
                return miss("timeout");
            }
            let Ok(v) = serde_json::from_slice::<Value>(&reply.bytes) else {
                return miss("refused");
            };
            if !reply.success || v["status"] != "ok" || v["result"]["basis"]["qualified"] != true {
                return miss("refused");
            }
            v
        }
    };
    let Some(objects) = v["result"]["objects"].as_array() else {
        return miss("refused");
    };
    if !v["result"]["continuation"].is_null() {
        return miss("too_many");
    }
    let now = s
        .wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut matches: Vec<&Value> = objects
        .iter()
        .filter(|o| {
            complete_id(&o["id"])
                && o["id"]["object_type"] == "run"
                && field(o, "trace_id").as_str() == Some(trace_id.as_str())
                && matches!(field(o, "role").as_str(), Some("implementer" | "fixer"))
                && field(o, "status") == "closed"
                && field(o, "state") == "ok"
                && field(o, "started_at")
                    .as_str()
                    .and_then(crate::run::parse_rfc3339)
                    .is_some_and(|started| now <= started.saturating_add(AUTHOR_RUN_MAX_AGE_SECS))
        })
        .collect();
    let matched = matches.len();
    if matched == 0 {
        if r.get("author_session")
            .filter(|v| !v.is_null())
            .and_then(parse_author_session)
            .is_some()
            && let Some(marker) = pick_author_marker(objects, &trace_id, now)
        {
            let run_id = marker["id"].clone();
            let run_key = run_id["native_key"].as_str().map(str::to_owned);
            if field(marker, "status") == "running" {
                let close_deadline = s.now() + std::time::Duration::from_millis(AUTHOR_SESSION_MS);
                close_author_marker(s, r, &run_id, close_deadline);
            }
            return (
                Some(run_id),
                AuthorRunSearch {
                    found: run_key,
                    matched: 0,
                    why: Some("session"),
                },
            );
        }
        return miss("none");
    }
    fn run_sort_key(o: &Value) -> (&str, &str, &str) {
        (
            field(o, "ended_at").as_str().unwrap_or(""),
            field(o, "started_at").as_str().unwrap_or(""),
            o["id"]["native_key"].as_str().unwrap_or(""),
        )
    }
    matches.sort_by(|a, b| run_sort_key(a).cmp(&run_sort_key(b)));
    let chosen = matches[matched - 1];
    let found = chosen["id"]["native_key"].as_str().map(str::to_owned);
    (
        Some(chosen["id"].clone()),
        AuthorRunSearch {
            found,
            matched,
            why: None,
        },
    )
}

pub(crate) fn start(s: &mut impl System, r: &Value) -> Result<Value, Failure> {
    if r.get("carry_forward").is_some() {
        return Err(error("invalid_input", "carry_forward"));
    }
    if r.get("carry_from").is_some() {
        return Err(error("invalid_input", "carry_from"));
    }
    let attempt = r
        .get("attempt")
        .map(|v| {
            v.as_u64()
                .filter(|n| (2..=99).contains(n))
                .ok_or_else(|| error("invalid_input", "attempt"))
        })
        .transpose()?;
    let label = match r.get("task_dir") {
        Some(_) => Path::new(text(r, "task_dir")?)
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or_else(|| error("invalid_input", "task_dir"))?,
        None => r["repository"].as_str().unwrap_or("review"),
    };
    let requested_account = match r.get("account") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .filter(|a| !a.trim().is_empty())
                .ok_or_else(|| error("invalid_input", "account"))?,
        ),
    };
    owner_word(r)?;
    let (admitted, derived_author_family) = start_admission(s, r, requested_account)?;
    let prompt = text(r, "prompt")?;
    let prompt_sha256 = digest(&file(s, prompt, "prompt", "review_prompt_unreadable")?);
    let kind = text(r, "kind")?;
    let head = text(r, "head")?;
    let model = text(r, "model")?;
    let mut parameters = json!({"kind":kind,"head":head,"model":model,"effort":text(r,"effort")?,"prompt":prompt,"prompt_sha256":prompt_sha256});
    if let Some(family) = family_of(model) {
        parameters["family"] = json!(family);
    }
    if let Some(v) = r.get("author_family") {
        let af = v
            .as_str()
            .filter(|s| matches!(*s, "anthropic" | "google" | "openai"))
            .ok_or_else(|| error("invalid_input", "author_family"))?;
        parameters["author_family"] = json!(af);
    } else if let Some(af) = derived_author_family {
        parameters["author_family"] = json!(af);
    }
    if admitted {
        parameters["same_family_admitted"] = json!(true);
    }
    for key in [
        "base",
        "repository",
        "pull_request",
        "unit",
        "intent",
        "round",
    ] {
        if let Some(v) = r.get(key) {
            parameters[key] = v.clone();
        }
    }
    let mut input = format!("{label}\n{kind}\n{head}\n{prompt_sha256}");
    if let Some(attempt) = attempt {
        input.push_str(&format!("\n{attempt}"));
    }
    let request = format!("rv-start-{}", &digest(input.as_bytes())[..40]);
    let mut delegated_cap = None;
    let mut author_run_search: Option<AuthorRunSearch> = None;
    if let Some(number) = r.get("pull_request") {
        let repository = text(r, "repository")?;
        require!(number.as_u64().is_some_and(|n| n > 0) => "invalid_input", "pull_request");
        // The cap of R7, for a pull request without a unit, before the hosting service is read.
        if !names_unit(r) {
            delegated_cap = repair_cap(s, r, repository, number.as_u64().unwrap_or_default())?;
        }
        let p = pr(s, repository, number)?;
        if p["state"] != "OPEN" || p["headRefOid"] != head {
            return Err(fail("review_head_differs", "head", p["headRefOid"].clone()));
        }
        if !names_unit(r)
            && p["isCrossRepository"].as_bool() == Some(false)
            && let Some(head_branch) = p["headRefName"].as_str().filter(|b| !b.is_empty())
            && let Some((unit_id, intent_id)) =
                resolve_unit_by_branch(s, r, repository, head_branch)?
        {
            parameters["unit"] = unit_id;
            if parameters.get("intent").is_none_or(Value::is_null)
                && let Some(intent_id) = intent_id
            {
                parameters["intent"] = intent_id;
            }
        }
        let (mut author_run, mut search) = resolve_author_run(s, r, &request, repository, &p);
        if search.why == Some("none")
            && p["isCrossRepository"].as_bool() == Some(false)
            && let Some(head_branch) = p["headRefName"].as_str().filter(|b| !b.is_empty())
            && let Some(raw_session) = r.get("author_session").filter(|v| !v.is_null())
        {
            let trace_id = format!("branch:{repository}#{head_branch}");
            if trace_id.len() <= 128 {
                let intent = parameters.get("intent").filter(|v| !v.is_null());
                (author_run, search) = record_author_session(
                    s,
                    r,
                    raw_session,
                    repository,
                    head_branch,
                    &trace_id,
                    intent,
                );
            }
        }
        if let Some(ar) = author_run {
            parameters["author_run"] = ar;
        }
        author_run_search = Some(search);
    } else if let Some(v) = r.get("author_run").filter(|v| !v.is_null()) {
        parameters["author_run"] = v.clone();
    }
    if let Some(cap) = &delegated_cap
        && validate_start(s, r, &request, &parameters)?
    {
        queue_cap_question(s, r, cap)?;
    }
    let v = match apply(
        s,
        r,
        "start_unit_review",
        request.clone(),
        parameters.clone(),
    ) {
        Err(f)
            if author_run_search
                .as_ref()
                .is_some_and(|search| search.why != Some("caller"))
                && refused_only(&f, "request_id_reused") =>
        {
            let Ok(Some(existing)) = read_derived_review(s, r, &request, APPLY_ONT_MS) else {
                return Err(f);
            };
            if let Some(ar) = &existing {
                parameters["author_run"] = ar.clone();
            } else if let Some(m) = parameters.as_object_mut() {
                m.remove("author_run");
            }
            if let Some(search) = author_run_search.as_mut() {
                search.found = existing
                    .as_ref()
                    .and_then(|val| val["native_key"].as_str())
                    .map(str::to_owned);
                search.why = Some("reused");
            }
            apply(s, r, "start_unit_review", request, parameters)?
        }
        other => other?,
    };
    let edits = v["result"]["edits"]
        .as_array()
        .ok_or_else(|| error("store_answer_unreadable", "apply"))?;
    require!(edits.len() == 1 && edits[0]["change"] == "initial" && complete_id(&edits[0]["id"]) && edits[0]["id"]["object_type"] == "review" => "store_answer_unreadable", "apply");
    let mut answer = if v["result"]["outcome"] != "applied" {
        let review = &edits[0]["id"];
        let f = fields(s, r, review, "store_review_unreadable", "review")?;
        if f["status"] != "running" {
            return Err(fail("review_already_closed", "review", review.clone()));
        }
        json!({"status":"started","outcome":"already_applied","review":review,"prompt_sha256":prompt_sha256})
    } else {
        json!({"status":"started","outcome":"applied","review":edits[0]["id"],"prompt_sha256":prompt_sha256})
    };
    if let Some(search) = author_run_search {
        answer["author_run_search"] = search.to_json();
    }
    Ok(answer)
}
/// A repair report names a finding: some line after the second holds `<path>:<line>`, a path
/// token with a slash or a dot extension, a colon and digits (`specs/ap/review.md` R8).
fn names_location(report: &[u8]) -> bool {
    let path_byte = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-');
    let is_path = |p: &[u8]| {
        p.contains(&b'/')
            || p.iter()
                .rposition(|b| *b == b'.')
                .is_some_and(|i| i > 0 && p[i + 1..].iter().any(u8::is_ascii_alphabetic))
    };
    report.split(|b| *b == b'\n').skip(2).any(|line| {
        line.iter().enumerate().any(|(i, b)| {
            *b == b':'
                && line.get(i + 1).is_some_and(u8::is_ascii_digit)
                && is_path(
                    &line[line[..i]
                        .iter()
                        .rposition(|b| !path_byte(*b))
                        .map_or(0, |j| j + 1)..i],
                )
        })
    })
}
fn review_id(v: &Value) -> Result<Value, Failure> {
    if let Some(k) = v
        .as_str()
        .filter(|k| !k.is_empty() && k.len() <= 200 && k.bytes().all(|b| b.is_ascii_graphic()))
    {
        return Ok(crate::host::id("review", k));
    }
    require!(complete_id(v) && v["object_type"] == "review" => "invalid_input", "review");
    Ok(v.clone())
}
pub(crate) fn close(s: &mut impl System, r: &Value) -> Result<Value, Failure> {
    let review = review_id(&r["review"])?;
    let mut parameters = json!({"review": review});
    let report_sha256;
    let mut kept = None;
    let verdict = if let Some(v) = r.get("verdict") {
        require!(*v == "abandoned" => "invalid_input", "verdict");
        require!(r.get("report").is_none() => "invalid_input", "report");
        report_sha256 = Value::Null;
        "abandoned"
    } else {
        let report = text(r, "report")?;
        let bytes = file(s, report, "report", "review_report_unreadable")?;
        require!(bytes.len() as u64 <= LIMIT => "review_report_unreadable", "report");
        let verdict = match bytes.split(|b| *b == b'\n').next() {
            Some(b"Verdict: accept") => "accept",
            Some(b"Verdict: repair") => "repair",
            _ => return Err(error("review_report_lacks_verdict", "report")),
        };
        require!(verdict == "accept" || names_location(&bytes) => "review_report_lacks_finding", "report");
        let sha = digest(&bytes);
        report_sha256 = json!(sha);
        kept = Some((sha, bytes));
        verdict
    };
    let _ = gate::owner_word(r)?;
    parameters["verdict"] = json!(verdict);
    for key in ["account", "session"] {
        if let Some(v) = r.get(key) {
            text(r, key)?;
            parameters[key] = v.clone();
        }
    }
    let given_unit = r.get("unit").filter(|u| !u.is_null());
    if let Some(u) = given_unit {
        require!(complete_id(u) && u["object_type"] == "unit" => "invalid_input", "unit");
        parameters["unit"] = u.clone();
    }
    let gates = if verdict == "accept" {
        let f = fields(s, r, &review, "store_review_unreadable", "review")?;
        if given_unit.is_none() && complete_id(&f["unit"]) && f["unit"]["object_type"] == "unit" {
            parameters["unit"] = f["unit"].clone();
        }
        let bytes = kept.as_ref().map_or(&[][..], |(_, b)| b.as_slice());
        gate::check_accept(s, r, &f, bytes)?
    } else {
        if given_unit.is_none()
            && let Ok(f) = fields(s, r, &review, "store_review_unreadable", "review")
            && complete_id(&f["unit"])
            && f["unit"]["object_type"] == "unit"
        {
            parameters["unit"] = f["unit"].clone();
        }
        gate::AcceptGates::default()
    };
    if let Some((sha, bytes)) = kept {
        let path = s
            .keep_report(&sha, &bytes)
            .map_err(|_| error("io_error", "report"))?;
        parameters["report"] = json!(path);
        parameters["report_sha256"] = report_sha256.clone();
    }
    let key = text(&review, "native_key")?;
    let request = format!(
        "rv-close-{}",
        &digest(format!("{key}\n{}", report_sha256.as_str().unwrap_or("abandoned")).as_bytes())
            [..40]
    );
    apply(s, r, "close_unit_review", request, parameters)?;
    let mut answer = json!({"status":"closed","verdict":verdict,"report_sha256":report_sha256});
    if !gates.less.is_empty() {
        answer["less"] = json!(gates.less);
    }
    if !gates.new.is_empty() {
        answer["new"] = json!(gates.new);
    }
    if gates.list_not_refreshed {
        answer["list_not_refreshed"] = json!(true);
    }
    Ok(answer)
}
fn reap(s: &mut impl System, r: &Value) -> Result<Value, Failure> {
    let older_than = match r.get("older_than_seconds") {
        None => STALE_RUNNING_SECONDS,
        Some(v) => v
            .as_u64()
            .filter(|n| *n >= 1)
            .ok_or_else(|| error("invalid_input", "older_than_seconds"))?,
    };
    let now = s
        .wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (found, _) = objects(s, r, "review", vec![json!({"eq": ["status", "running"]})])?;
    let mut abandoned = vec![];
    let mut kept = 0usize;
    for o in found {
        if !complete_id(&o["id"]) || o["id"]["object_type"] != "review" {
            continue;
        }
        let stale = field(&o, "started_at")
            .as_str()
            .and_then(crate::watch::epoch)
            .is_some_and(|t| now >= t.saturating_add(older_than));
        if !stale {
            kept += 1;
            continue;
        }
        let key = o["id"]["native_key"].as_str().unwrap_or_default();
        let mut parameters = json!({"review": o["id"], "verdict": "abandoned"});
        let unit = field(&o, "unit");
        if complete_id(unit) && unit["object_type"] == "unit" {
            parameters["unit"] = unit.clone();
        }
        let request = format!(
            "rv-close-{}",
            &digest(format!("{key}\nabandoned").as_bytes())[..40]
        );
        match apply(s, r, "close_unit_review", request, parameters) {
            Ok(_) => abandoned.push(key.to_owned()),
            Err(f) if refused_only(&f, "review_not_running") => {}
            Err(f) => return Err(f),
        }
    }
    Ok(json!({"status": "reaped", "abandoned": abandoned, "kept": kept}))
}
/// Git diff options shared with the real-Git path controls.
pub const DIFF_OPTIONS: [&str; 5] = [
    "--no-renames",
    "--ignore-submodules=none",
    "--no-relative",
    "--name-only",
    "-z",
];
/// The words before the command word of every Git call of the driver: no hook and no fsmonitor
/// program of the repository runs.
pub const GIT_SAFE: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
];
pub(crate) fn git(
    s: &mut impl System,
    worktree: &str,
    command: &[&str],
) -> Result<String, Failure> {
    let mut argv = args(&["--no-replace-objects", "-C", worktree]);
    argv.extend(args(&GIT_SAFE));
    argv.extend(args(command));
    let reply = s.call("git", &argv, &Value::Null, 30_000)?;
    require!(reply.success => "process_failed", "git");
    String::from_utf8(reply.stdout).map_err(|_| error("process_failed", "git"))
}
/// The fixed script of the App's RS256 signature: the signing input and the key's path are its
/// arguments, never part of its text (`specs/ap/merge.md` R9).
pub(crate) const SIGN: &str = r#"printf %s "$1" | openssl dgst -sha256 -sign "$2" -binary"#;
/// Fixed shell script for App JWT GET calls (`specs/ap/merge.md` R9): writes Authorization
/// and Accept headers from `AP_APP_JWT` to fd 3 and invokes `curl` with `-K /dev/fd/3` so zero
/// JWT bytes appear in process `argv`.
pub(crate) const APP_CURL_GET: &str = "\
exec 3<<EOF
header = \"Authorization: Bearer $AP_APP_JWT\"
header = \"Accept: application/vnd.github+json\"
EOF
exec curl -sS --fail-with-body -K /dev/fd/3 \"$1\"";
/// Fixed shell script for App JWT POST calls (`specs/ap/merge.md` R9): writes headers from
/// `AP_APP_JWT` to fd 3 and invokes `curl` with `-K /dev/fd/3` while reading the JSON request body
/// from stdin fd 0 (`--data-binary @-`), with zero JWT bytes in process `argv`.
pub(crate) const APP_CURL_POST: &str = "\
exec 3<<EOF
header = \"Authorization: Bearer $AP_APP_JWT\"
header = \"Accept: application/vnd.github+json\"
header = \"Content-Type: application/json\"
EOF
exec curl -sS --fail-with-body -K /dev/fd/3 -X POST --data-binary @- \"$1\"";
/// Base64url without padding.
fn b64url(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 3);
    for chunk in bytes.chunks(3) {
        let n =
            (chunk.iter().enumerate()).fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(A[(n >> (18 - 6 * i)) as usize & 63] as char);
        }
    }
    out
}
/// The Lead's App for a status on `repository` (R42): `None` (the fallback call) with no policy
/// file, no JSON object, no `units.github.lead_app`, or a `stage_tokens` that does not name the
/// repository, whose authors hold the host's login.
fn lead_app(s: &impl System, repository: &str) -> Result<Option<(u64, String)>, Failure> {
    let Some(file) = s.policy_file() else {
        return Ok(None);
    };
    let Ok(bytes) = s.read(&file.to_string_lossy()) else {
        return Ok(None);
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    let g = &v["units"]["github"];
    let tokens = g["stage_tokens"].as_object();
    let named = tokens.is_some_and(|m| crate::policy::member_of(m, repository).is_some());
    match g.get("lead_app").filter(|_| named) {
        None => Ok(None),
        Some(app) => crate::policy::lead_app(app).map(Some),
    }
}
/// A step of the App that failed: `process_failed` with the reply through R22's one redaction.
fn app_failed(field: &str, reply: &[u8]) -> Failure {
    fail("process_failed", field, json!(crate::host::redact(reply)))
}
/// One App JWT API call within 30 seconds via fd-3 curl (`AP_APP_JWT` in env, zero JWT bytes in
/// `argv`): returns `member` of its JSON answer, or `Err` with the redacted reply of a failed
/// call, or the step word (`installation` or `access_tokens`) alone on a missing member (R42).
fn app_call(
    s: &mut impl System,
    script: &str,
    url: &str,
    jwt: &str,
    input: &Value,
    member: &str,
) -> Result<Value, Failure> {
    let reply = s.call_env(
        "sh",
        &args(&["-c", script, "sh", url]),
        input,
        30_000,
        &[("AP_APP_JWT", jwt)],
    );
    let reply = reply.map_err(|_| app_failed("gh", b""))?;
    if !reply.success {
        return Err(app_failed("gh", &reply.bytes));
    }
    let v: Option<Value> = serde_json::from_slice(&reply.stdout).ok();
    let found = v.map(|v| v[member].clone()).filter(|m| !m.is_null());
    let word = if member == "id" {
        "installation"
    } else {
        "access_tokens"
    };
    found.ok_or_else(|| fail("process_failed", "gh", json!(word)))
}
/// A fresh installation token of the App `id` for `repository`, with the statuses alone: the JWT
/// signed by `openssl` with the key at `key` (never opened here), the installation, its token (R42).
fn installation_token(
    s: &mut impl System,
    repository: &str,
    (id, key): (u64, &str),
) -> Result<String, Failure> {
    let epoch = std::time::UNIX_EPOCH;
    let w = s.wall().duration_since(epoch).map_or(0, |d| d.as_secs());
    let header = b64url(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = format!(
        r#"{{"iat":{},"exp":{},"iss":"{id}"}}"#,
        w.saturating_sub(60),
        w + 540
    );
    let input = format!("{header}.{}", b64url(claims.as_bytes()));
    let signed = s.call(
        "sh",
        &args(&["-c", SIGN, "sh", &input, key]),
        &Value::Null,
        30_000,
    );
    let signature = match signed {
        Ok(r) if r.success && !r.stdout.is_empty() => r.stdout,
        Ok(r) => return Err(app_failed("openssl", &r.bytes)),
        Err(_) => return Err(app_failed("openssl", b"")),
    };
    let jwt = format!("{input}.{}", b64url(&signature));
    let url = format!("https://api.github.com/repos/{repository}/installation");
    let found = app_call(s, APP_CURL_GET, &url, &jwt, &Value::Null, "id")?;
    let installation = found.as_u64().filter(|n| *n > 0);
    let installation =
        installation.ok_or_else(|| fail("process_failed", "gh", json!("installation")))?;
    let name = repository.split_once('/').map_or(repository, |(_, n)| n);
    let body = json!({"repositories": [name], "permissions": {"statuses": "write"}});
    let url = format!("https://api.github.com/app/installations/{installation}/access_tokens");
    let token = app_call(s, APP_CURL_POST, &url, &jwt, &body, "token")?;
    let token = token.as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    token.ok_or_else(|| fail("process_failed", "gh", json!("access_tokens")))
}
/// The status `lead-review` on a head: `units.github.lead_app` takes priority over `stage_tokens`
/// when `lead_app` is configured and `stage_tokens` names `repository` (minting a fresh
/// installation token via fd-3 curl and passing it via `GH_TOKEN` in `call_env`, zero token bytes
/// in `argv`); otherwise falls back through `gate::call_gh` (`specs/ap/merge.md` R9).
pub(crate) fn post(
    s: &mut impl System,
    f: &Value,
    state: &str,
    description: &str,
) -> Result<(), Failure> {
    require!(description.len() <= 140 => "invalid_input", "description");
    let (repository, head) = (text(f, "repository")?, text(f, "head")?);
    let words = args(&[
        "api",
        "--method",
        "POST",
        &format!("repos/{repository}/statuses/{head}"),
        "-f",
        &format!("state={state}"),
        "-f",
        "context=lead-review",
        "-f",
        &format!("description={description}"),
    ]);
    let reply = if let Some((id, key)) = lead_app(s, repository)? {
        let token = installation_token(s, repository, (id, &key))?;
        s.call_env("gh", &words, &Value::Null, 30_000, &[("GH_TOKEN", &token)])?
    } else {
        let policy = policy_of(s);
        crate::gate::call_gh(s, &policy, Some(repository), &words, &Value::Null, 30_000)?
    };
    // A call that failed says why in its reply: redacted here, so every caller gets it redacted.
    match reply.success {
        true => Ok(()),
        false => Err(fail(
            "process_failed",
            "gh",
            json!(crate::host::redact(&reply.bytes)),
        )),
    }
}
/// How the matcher reads a write-set pattern: the one path equal to the text, or the descendants of the
/// literal text before a final `/**`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Reading<'a> {
    Exact(&'a str),
    Below(&'a str),
}
/// A write-set pattern: whether its text is of the grammar (`specs/ap/review.md` R13) and how the matcher
/// reads it, which is the same reading for every text, of the grammar or not.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WritePattern<'a> {
    pub grammar: bool,
    pub reading: Reading<'a>,
}
/// An exact path: components joined by single `/`, none empty, `.` or `..`, none holding `*`, `?` or `[`.
fn exact_path(t: &str) -> bool {
    !t.is_empty()
        && t.split('/')
            .all(|c| !c.is_empty() && c != "." && c != ".." && !c.contains(['*', '?', '[']))
}
/// The one reading of a write-set pattern's text (`specs/ap/review.md` R13).
pub(crate) fn write_set_pattern(text: &str) -> WritePattern<'_> {
    let reading = match text.strip_suffix("/**") {
        Some(dir) => Reading::Below(dir),
        None => Reading::Exact(text),
    };
    let path = match reading {
        Reading::Exact(p) | Reading::Below(p) => p,
    };
    let grammar =
        (1..=200).contains(&text.len()) && !text.chars().any(char::is_control) && exact_path(path);
    WritePattern { grammar, reading }
}
/// The paths no pattern covers: a pattern of the grammar matches its exact path or the descendants of its
/// directory, not the directory itself or another name with the same prefix; a text of neither form is read
/// as before (`write_set_pattern`).
pub(crate) fn outside<'a>(patterns: &[String], paths: &[&'a str]) -> Vec<&'a str> {
    paths
        .iter()
        .filter(|path| {
            !patterns
                .iter()
                .any(|pattern| match write_set_pattern(pattern).reading {
                    Reading::Exact(exact) => exact == **path,
                    Reading::Below(dir) => path
                        .strip_prefix(dir)
                        .is_some_and(|tail| tail.starts_with('/') && tail.len() > 1),
                })
        })
        .copied()
        .collect()
}
fn revoke(s: &mut impl System, r: &Value) -> Result<Value, Failure> {
    let reason = text(r, "reason")?;
    require!(reason.len() <= 100 && !reason.trim().is_empty() => "invalid_input", "reason");
    let f = fields(s, r, &r["review"], "store_review_unreadable", "review")?;
    for key in ["repository", "head"] {
        if text(&f, key).is_err() {
            return Err(fail("review_not_accepting", "review", json!(key)));
        }
    }
    // The store before the status: a crash between the two leaves `revoked`, and the repeated
    // command applies nothing and posts. One request id for every revoke of this review.
    if f["status"] == "closed" {
        let key = text(&r["review"], "native_key")?;
        let request = format!("rv-revoke-{}", &digest(key.as_bytes())[..40]);
        let parameters = json!({"review": r["review"], "reason": reason});
        apply(s, r, "revoke_review", request, parameters)?;
    }
    post(s, &f, "failure", &format!("revoked: {reason}"))?;
    Ok(json!({"status":"revoked","head":f["head"]}))
}
/// Execute one request with every subprocess supplied by the caller.
pub fn execute(s: &mut impl System, verb: &str, r: &Value) -> Result<(Value, u8), Failure> {
    require!(r.is_object() => "invalid_input", "stdin");
    for key in ["task_dir", "prompt", "report", "store", "worktree"] {
        if let Some(v) = r.get(key) {
            require!(v.as_str().is_some_and(|p| Path::new(p).is_absolute()) => "invalid_input", key);
        }
    }
    if verb == "revoke" {
        require!(complete_id(&r["review"]) && r["review"]["object_type"] == "review" => "invalid_input", "review");
    }
    let value = match verb {
        "start" => start(s, r)?,
        "close" => close(s, r)?,
        "revoke" => revoke(s, r)?,
        "reap" => reap(s, r)?,
        "gate" => gate::execute(s, r)?,
        _ => return Err(error("usage", "args")),
    };
    Ok((value, 0))
}
/// The verb as the command runs it: `start` first says on `err` which repaired heads wait for a look (R24).
pub fn execute_saying(
    s: &mut impl System,
    verb: &str,
    r: &Value,
    err: &mut impl Write,
) -> Result<(Value, u8), Failure> {
    if verb == "start" {
        for line in waiting::lines(s, r) {
            let _ = writeln!(err, "{line}");
        }
    }
    execute(s, verb, r)
}
pub fn cli(args: &[OsString]) -> ExitCode {
    json_cli(args, |s, verb, r| {
        execute_saying(s, verb, r, &mut std::io::stderr())
    })
}

#[cfg(test)]
mod w16_attribution_tests {
    use super::*;
    use crate::host::{Answer, Reply};

    struct AttrFake {
        env: Vec<(String, String)>,
        seen_body: Option<Value>,
    }

    impl System for AttrFake {
        fn call(&mut self, _program: &str, _args: &[String], input: &Value, _ms: u64) -> Answer {
            self.seen_body = Some(input.clone());
            let bytes =
                serde_json::to_vec(&json!({"status": "ok", "result": {"outcome": "applied"}}))
                    .unwrap();
            Ok(Reply {
                success: true,
                exit: Some(0),
                stdout: bytes.clone(),
                bytes,
            })
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.env.clone()
        }
    }

    #[test]
    fn explicit_stdin_overrides_env_and_flows_to_actor_body() {
        let mut s = AttrFake {
            env: vec![
                ("AP_AGENT".into(), "env-agent".into()),
                ("AP_SESSION".into(), "env-sess".into()),
            ],
            seen_body: None,
        };
        let r = json!({"agent": "  stdin-agent ", "session": "stdin-sess"});
        apply(&mut s, &r, "start_unit_review", "req-1".into(), json!({})).unwrap();
        let body = s.seen_body.unwrap();
        assert_eq!(body["agent"], "stdin-agent");
        assert_eq!(body["session"], "stdin-sess");
    }

    #[test]
    fn env_fallback_used_when_stdin_keys_absent_or_blank() {
        let mut s = AttrFake {
            env: vec![
                ("AP_AGENT".into(), "env-agent".into()),
                ("AP_SESSION".into(), "env-sess".into()),
            ],
            seen_body: None,
        };
        let r = json!({"agent": "   "});
        apply(&mut s, &r, "close_unit_review", "req-2".into(), json!({})).unwrap();
        let body = s.seen_body.unwrap();
        assert_eq!(body["agent"], "env-agent");
        assert_eq!(body["session"], "env-sess");
    }

    #[test]
    fn absent_attribution_is_omitted_never_ap_review_or_invocation_id() {
        let mut s = AttrFake {
            env: vec![("INVOCATION_ID".into(), "systemd-inv-123".into())],
            seen_body: None,
        };
        let r = json!({});
        apply(&mut s, &r, "revoke_review", "req-3".into(), json!({})).unwrap();
        let body = s.seen_body.unwrap();
        assert!(
            body.get("agent").is_none(),
            "agent must be omitted, got {body}"
        );
        assert!(
            body.get("session").is_none(),
            "session must be omitted, got {body}"
        );
    }
}

// spec: specs/ap/review.md#R14
#[cfg(test)]
mod r14_target_tests {
    use super::same_family_target;

    #[test]
    fn each_repository_of_one_word_is_asked_with_its_own_numbers() {
        let t = "owner/repo#12,3;other/x#7:same_family_review";
        assert!(same_family_target(t, "owner/repo", 12));
        assert!(same_family_target(t, "owner/repo", 3));
        assert!(same_family_target(t, "other/x", 7));
        assert!(!same_family_target(t, "owner/repo", 7));
        assert!(!same_family_target(t, "other/x", 12));
        assert!(!same_family_target(t, "other/y", 7));
        for bad in [
            "owner/repo#1,2,3,4,5,12;other/x#6,7,8,9,10:same_family_review",
            "owner/repo#12;:same_family_review",
            "owner/repo#12;other/x#7;owner/repo#3:same_family_review",
            "owner/repo#12;other/x#7 :same_family_review",
            "owner/repo#12;other/x#7@abc:same_family_review",
            "owner/repo#12@abc;other/x#7",
            "owner/repo#12@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:weakened_gate",
        ] {
            assert!(!same_family_target(bad, "other/x", 7), "{bad}");
        }
        assert!(!same_family_target(
            "owner/repo#12@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:weakened_gate",
            "owner/repo",
            12
        ));
    }
}
