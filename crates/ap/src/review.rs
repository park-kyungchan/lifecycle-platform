//! Store-owned reviews; a derived GitHub status is posted only after local checks.
use crate::host::{
    Failure, LIMIT, System, apply_answer, args, codes, complete_id, digest, error, fail, json_cli,
    ont, parse, refused, require, text,
};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    path::{Component, Path},
    process::ExitCode,
};

/// The value of property `k` of an object of a search's answer.
pub(crate) fn field<'a>(o: &'a Value, k: &str) -> &'a Value {
    &o["head"]["fields"][k]["value"]
}
/// Every object of one search, over its pages; the answer must be `ok` and qualified. On the
/// engine a filter on an optional property answers `qualified: false` as soon as one scanned
/// object lacks it, so `all` names only properties every object of the type has. The second value
/// is the last answer, whose `schema` names the installed schema's version.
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
/// `verdict` and `repository` are compared on the objects of the answer. `ap unit` and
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
                .is_some_and(|r| crate::unit::object::same_repository(r, repository))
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
        ont(s, r, &["action", "apply", "--client", "lead"], &body)?,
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
        let said = crate::unit::redact(&reply.bytes);
        return Err(fail("review_head_differs", "pull_request", json!(said)));
    }
    parse(reply, "review_head_differs")
}
/// Maximum number of first-parent commits walked between an accepted head and a re-leveled head.
const CARRY_MAX_COMMITS: usize = 100;

fn hex40(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn carry_refused(field: &str, reason: &str, mut detail: Value) -> Failure {
    if let Some(obj) = detail.as_object_mut() {
        obj.insert("reason".into(), json!(reason));
    } else {
        detail = json!({"reason": reason});
    }
    fail("review_carry_refused", field, detail)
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
struct PriorReview {
    id: Value,
    head: String,
    base: Option<String>,
    model: String,
    effort: String,
    prompt: String,
    prompt_sha256: String,
    report: String,
    report_sha256: String,
    account: Option<String>,
    session: Option<String>,
    runtime: Option<String>,
    family: Option<String>,
    author_family: Option<String>,
    /// The review holds `same_family_admitted` true (work@37): its carry passes it on.
    same_family_admitted: bool,
    unit: Option<Value>,
    intent: Option<Value>,
}
fn flat_fields(o: &Value) -> Value {
    let Some(map) = o["head"]["fields"].as_object() else {
        return json!({});
    };
    Value::Object(
        map.iter()
            .map(|(k, v)| (k.clone(), v["value"].clone()))
            .collect(),
    )
}
fn extract_prior(
    id: Value,
    f: &Value,
    repository: &str,
    number: u64,
    head: &str,
) -> Result<PriorReview, Failure> {
    if f["status"] != "closed" || f["kind"] != "packet" || f["verdict"] != "accept" {
        return Err(carry_refused(
            "carry_from",
            "review_not_accepting",
            json!({"review": id}),
        ));
    }
    let same_repo = f["repository"]
        .as_str()
        .is_some_and(|repo| crate::unit::object::same_repository(repo, repository));
    let same_pr = f["pull_request"].as_u64() == Some(number);
    if !same_repo || !same_pr {
        return Err(carry_refused(
            "pull_request",
            "different_pull_request",
            json!({
                "review": id,
                "review_repository": f["repository"],
                "review_pull_request": f["pull_request"],
            }),
        ));
    }
    let Some(prior_head) = f["head"].as_str().filter(|h| hex40(h)) else {
        return Err(carry_refused(
            "carry_from",
            "review_incomplete",
            json!({"review": id, "missing": "head"}),
        ));
    };
    if prior_head == head {
        return Err(carry_refused(
            "head",
            "same_head",
            json!({"review": id, "head": head}),
        ));
    }
    let req_str = |k: &str| -> Result<String, Failure> {
        f[k].as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| {
                carry_refused(
                    "carry_from",
                    "review_incomplete",
                    json!({"review": id, "missing": k}),
                )
            })
    };
    let model = req_str("model")?;
    let effort = req_str("effort")?;
    let prompt = req_str("prompt")?;
    let prompt_sha256 = req_str("prompt_sha256")?;
    let report = req_str("report")?;
    let report_sha256 = req_str("report_sha256")?;
    let opt_str =
        |k: &str| -> Option<String> { f[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned) };
    let base = f["base"].as_str().filter(|b| hex40(b)).map(str::to_owned);
    let unit = Some(f["unit"].clone()).filter(|u| complete_id(u) && u["object_type"] == "unit");
    let intent =
        Some(f["intent"].clone()).filter(|i| complete_id(i) && i["object_type"] == "intent");
    Ok(PriorReview {
        id,
        head: prior_head.to_owned(),
        base,
        model,
        effort,
        prompt,
        prompt_sha256,
        report,
        report_sha256,
        account: opt_str("account"),
        session: opt_str("session"),
        runtime: opt_str("runtime"),
        family: opt_str("family"),
        author_family: opt_str("author_family"),
        same_family_admitted: f["same_family_admitted"] == true,
        unit,
        intent,
    })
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
                .is_some_and(|repo| crate::unit::object::same_repository(repo, repository))
                && field(o, "pull_request").as_u64() == Some(number)
                && complete_id(&o["id"])
        })
        .collect())
}
/// The most closed reviews with the verdict `repair` a subject takes before a new one needs the user's word
/// (`specs/ap/review.md` R7, `specs/ap/unit-review.md` R34).
pub(crate) const REPAIR_CAP: usize = 3;
/// A passing delegated decision that cleared the repair cap (`specs/ap/review.md` R7,
/// `specs/ap/unit-review.md` R34): the gate queues a confirmation question to the user before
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
/// Whether a `store_refused` failure reports `question_exists` alone (idempotent `ask_question`).
pub(crate) fn is_question_exists(f: &Failure) -> bool {
    if f.code != crate::store::REFUSED {
        return false;
    }
    let list = if f.detail.get("codes").is_some() {
        f.detail["codes"].clone()
    } else {
        codes(&f.detail)["codes"].clone()
    };
    let Some(xs) = list.as_array() else {
        return false;
    };
    xs.iter().any(|x| x == "question_exists")
        && xs
            .iter()
            .all(|x| x == "question_exists" || x == "submission_criteria")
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
/// Check `again` against the repair cap of R7 (and of a plan look, `specs/ap/unit-review.md` R34):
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
        let env = s.environment();
        let agent = env
            .iter()
            .rev()
            .find(|(k, _)| k == "ONT_AGENT")
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
            .unwrap_or("");
        let key = derived_review_key("lead", agent, request);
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
fn newest_closed(reviews: &[Value]) -> Option<&Value> {
    reviews
        .iter()
        .filter(|o| field(o, "status") == "closed")
        .max_by(|a, b| {
            let key = |o: &Value| {
                (
                    field(o, "closed_at").as_str().unwrap_or("").to_owned(),
                    o["id"]["native_key"].as_str().unwrap_or("").to_owned(),
                )
            };
            key(a).cmp(&key(b))
        })
}
fn find_prior(
    s: &mut impl System,
    r: &Value,
    repository: &str,
    number: u64,
    head: &str,
) -> Result<(PriorReview, Vec<Value>), Failure> {
    if let Some(from_id) = r.get("carry_from") {
        let f = fields(s, r, from_id, "store_review_unreadable", "carry_from")?;
        let prior = extract_prior(from_id.clone(), &f, repository, number, head)?;
        let pr_reviews = pr_packet_reviews(s, r, repository, number)?;
        let Some(newest) = newest_closed(&pr_reviews) else {
            return Err(carry_refused(
                "pull_request",
                "no_prior_accept",
                json!({"repository": repository, "pull_request": number}),
            ));
        };
        if field(newest, "verdict") != "accept" {
            return Err(carry_refused(
                "pull_request",
                "latest_review_not_accept",
                json!({"review": newest["id"], "verdict": field(newest, "verdict")}),
            ));
        }
        return Ok((prior, pr_reviews));
    }
    let pr_reviews = pr_packet_reviews(s, r, repository, number)?;
    let Some(chosen) = newest_closed(&pr_reviews) else {
        return Err(carry_refused(
            "pull_request",
            "no_prior_accept",
            json!({"repository": repository, "pull_request": number}),
        ));
    };
    if field(chosen, "verdict") != "accept" {
        return Err(carry_refused(
            "pull_request",
            "latest_review_not_accept",
            json!({"review": chosen["id"], "verdict": field(chosen, "verdict")}),
        ));
    }
    let flat = flat_fields(chosen);
    let prior = extract_prior(chosen["id"].clone(), &flat, repository, number, head)?;
    Ok((prior, pr_reviews))
}
fn verify_chain_reviews(pr_reviews: &[Value], chain: &[String]) -> Result<(), Failure> {
    for o in pr_reviews {
        let Some(h) = field(o, "head").as_str() else {
            continue;
        };
        if !chain.iter().any(|c| c == h) {
            continue;
        }
        let status = field(o, "status").as_str().unwrap_or("");
        let verdict = field(o, "verdict").as_str().unwrap_or("");
        if status == "revoked" || verdict == "repair" {
            return Err(carry_refused(
                "head",
                "chain_review_disqualified",
                json!({
                    "review": o["id"],
                    "head": h,
                    "status": status,
                    "verdict": verdict,
                }),
            ));
        }
    }
    Ok(())
}
fn resolve_base(
    s: &mut impl System,
    wt: &str,
    requested: Option<&str>,
    base_ref_name: Option<&str>,
) -> Result<String, Failure> {
    let Some(branch) = base_ref_name.filter(|b| !b.is_empty()) else {
        return Err(carry_refused(
            "base",
            "git_failed",
            json!({"step": "base_ref_missing"}),
        ));
    };
    let spec = format!("refs/remotes/origin/{branch}^{{commit}}");
    let resolved = git(s, wt, &["rev-parse", "--verify", "--quiet", &spec]).map_err(|_| {
        carry_refused(
            "base",
            "git_failed",
            json!({"step": "resolve_base", "branch": branch}),
        )
    })?;
    let oid = resolved.trim();
    if !hex40(oid) {
        return Err(carry_refused(
            "base",
            "git_failed",
            json!({"step": "resolve_base", "branch": branch}),
        ));
    }
    if let Some(base) = requested
        && base != oid
    {
        return Err(carry_refused(
            "base",
            "base_mismatch",
            json!({"requested": base, "origin_base": oid, "branch": branch}),
        ));
    }
    Ok(oid.to_owned())
}
fn is_ancestor(s: &mut impl System, wt: &str, ancestor: &str, descendant: &str) -> bool {
    git(
        s,
        wt,
        &["merge-base", "--is-ancestor", ancestor, descendant],
    )
    .is_ok()
}
fn verify_base_only_merges(
    s: &mut impl System,
    wt: &str,
    from_head: &str,
    head: &str,
    base: &str,
) -> Result<Vec<String>, Failure> {
    if !is_ancestor(s, wt, from_head, head) {
        return Err(carry_refused(
            "head",
            "not_ancestor",
            json!({"from_head": from_head, "head": head}),
        ));
    }
    let range = format!("{from_head}..{head}");
    let limit = (CARRY_MAX_COMMITS + 1).to_string();
    let list = git(
        s,
        wt,
        &[
            "rev-list",
            "--first-parent",
            "--parents",
            "-n",
            &limit,
            &range,
        ],
    )
    .map_err(|_| carry_refused("head", "git_failed", json!({"step": "rev_list"})))?;
    let lines: Vec<&str> = list.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return Err(carry_refused(
            "head",
            "same_head",
            json!({"from_head": from_head, "head": head}),
        ));
    }
    if lines.len() > CARRY_MAX_COMMITS {
        return Err(carry_refused(
            "head",
            "too_many_commits",
            json!({"limit": CARRY_MAX_COMMITS}),
        ));
    }
    let mut chain = Vec::with_capacity(lines.len() + 1);
    let mut expected = head;
    for line in &lines {
        let mut parts = line.split_whitespace();
        let Some(commit) = parts.next() else {
            return Err(carry_refused(
                "head",
                "git_failed",
                json!({"step": "rev_list"}),
            ));
        };
        if commit != expected {
            return Err(carry_refused(
                "head",
                "non_first_parent_history",
                json!({"from_head": from_head, "head": head}),
            ));
        }
        chain.push(commit.to_owned());
        let parents: Vec<&str> = parts.collect();
        if parents.len() < 2 {
            return Err(carry_refused(
                "head",
                "non_merge_commit",
                json!({"commit": commit}),
            ));
        }
        for other_parent in &parents[1..] {
            if !is_ancestor(s, wt, other_parent, base) {
                return Err(carry_refused(
                    "head",
                    "non_base_merge",
                    json!({"commit": commit, "parent": other_parent, "base": base}),
                ));
            }
        }
        expected = parents[0];
    }
    if expected != from_head {
        return Err(carry_refused(
            "head",
            "non_first_parent_history",
            json!({"from_head": from_head, "head": head}),
        ));
    }
    chain.push(from_head.to_owned());
    Ok(chain)
}
/// Exact bytes of `git diff --binary --full-index --no-renames <from> <to>` (`specs/ap/unit-run.md` R37).
fn diff_bytes(s: &mut impl System, wt: &str, from: &str, to: &str) -> Result<Vec<u8>, Failure> {
    let words = [
        "--no-replace-objects",
        "-C",
        wt,
        GIT_SAFE[0],
        GIT_SAFE[1],
        GIT_SAFE[2],
        GIT_SAFE[3],
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-renames",
        "--ignore-submodules=none",
        "--binary",
        "--full-index",
        from,
        to,
    ];
    let reply = s.call("git", &args(&words), &Value::Null, 120_000)?;
    if !reply.success {
        return Err(carry_refused("head", "git_failed", json!({"step": "diff"})));
    }
    Ok(reply.stdout)
}
fn verify_same_diff(
    s: &mut impl System,
    wt: &str,
    from_base: &str,
    base: &str,
    from_head: &str,
    head: &str,
) -> Result<String, Failure> {
    let mb1 = git(s, wt, &["merge-base", from_base, from_head])
        .map_err(|_| carry_refused("head", "git_failed", json!({"step": "merge_base_from"})))?;
    let mb1 = mb1.trim();
    if !hex40(mb1) {
        return Err(carry_refused(
            "head",
            "git_failed",
            json!({"step": "merge_base_from"}),
        ));
    }
    let mb2 = git(s, wt, &["merge-base", base, head])
        .map_err(|_| carry_refused("head", "git_failed", json!({"step": "merge_base_head"})))?;
    let mb2 = mb2.trim();
    if !hex40(mb2) {
        return Err(carry_refused(
            "head",
            "git_failed",
            json!({"step": "merge_base_head"}),
        ));
    }
    let diff1 = diff_bytes(s, wt, mb1, from_head)?;
    let diff2 = diff_bytes(s, wt, mb2, head)?;
    if diff1.is_empty() || diff1 != diff2 {
        return Err(carry_refused(
            "head",
            "patch_differs",
            json!({
                "from_diff_sha256": digest(&diff1),
                "head_diff_sha256": digest(&diff2),
            }),
        ));
    }
    Ok(digest(&diff1))
}
fn carry_forward(s: &mut impl System, r: &Value) -> Result<Value, Failure> {
    if let Some(kind) = r.get("kind") {
        require!(kind.as_str() == Some("packet") => "invalid_input", "kind");
    }
    let repository = text(r, "repository")?;
    let number = r
        .get("pull_request")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .ok_or_else(|| error("invalid_input", "pull_request"))?;
    let head = text(r, "head")?;
    require!(hex40(head) => "invalid_input", "head");
    let requested_base = match r.get("base") {
        None => None,
        Some(_) => {
            let b = text(r, "base")?;
            require!(hex40(b) => "invalid_input", "base");
            Some(b)
        }
    };
    let wt = match r.get("worktree") {
        Some(_) => text(r, "worktree")?.to_owned(),
        None => crate::unit::object::clone_of(s, repository)?,
    };
    let p = pr(s, repository, &json!(number))?;
    if p["state"] != "OPEN" || p["headRefOid"] != head {
        return Err(fail("review_head_differs", "head", p["headRefOid"].clone()));
    }
    let (prior, pr_reviews) = find_prior(s, r, repository, number, head)?;
    let base_oid = resolve_base(s, &wt, requested_base, p["baseRefName"].as_str())?;
    if let Some(prior_base) = &prior.base
        && !is_ancestor(s, &wt, prior_base, &base_oid)
    {
        return Err(carry_refused(
            "base",
            "base_changed",
            json!({"prior_base": prior_base, "base": base_oid}),
        ));
    }
    let chain = verify_base_only_merges(s, &wt, &prior.head, head, &base_oid)?;
    verify_chain_reviews(&pr_reviews, &chain)?;
    let from_base = prior.base.as_deref().unwrap_or(&base_oid);
    let diff_sha256 = verify_same_diff(s, &wt, from_base, &base_oid, &prior.head, head)?;
    let from_key = text(&prior.id, "native_key")?;
    let new_review = if let Some(unit_id) = &prior.unit {
        let req_id = format!(
            "rv-carry-{}",
            &digest(format!("{from_key}\n{head}").as_bytes())[..40]
        );
        let mut params = json!({"review": prior.id, "unit": unit_id, "head": head});
        // The admission of a same-family look is carried with it, only when the review holds it
        // (`specs/ap/unit-run.md` R37, `specs/ap/merge.md` R2); nothing otherwise.
        if prior.same_family_admitted {
            params["same_family_admitted"] = json!(true);
        }
        let v = apply(s, r, "carry_review", req_id, params)?;
        let edits = v["result"]["edits"]
            .as_array()
            .ok_or_else(|| error("store_answer_unreadable", "apply"))?;
        require!(edits.len() == 1 && edits[0]["change"] == "initial" && complete_id(&edits[0]["id"]) && edits[0]["id"]["object_type"] == "review" => "store_answer_unreadable", "apply");
        edits[0]["id"].clone()
    } else {
        let start_req = format!(
            "rv-carry-start-{}",
            &digest(format!("{from_key}\n{head}").as_bytes())[..40]
        );
        let mut start_params = json!({
            "kind": "packet",
            "head": head,
            "base": base_oid,
            "repository": repository,
            "pull_request": number,
            "model": prior.model,
            "effort": prior.effort,
            "prompt": prior.prompt,
            "prompt_sha256": prior.prompt_sha256,
        });
        if let Some(runtime) = &prior.runtime {
            start_params["runtime"] = json!(runtime);
        }
        if let Some(family) = &prior.family {
            start_params["family"] = json!(family);
        }
        if let Some(author_family) = &prior.author_family {
            start_params["author_family"] = json!(author_family);
        }
        let carry_intent = prior.intent.clone().or_else(|| {
            r.get("intent")
                .filter(|i| complete_id(i) && i["object_type"] == "intent")
                .cloned()
        });
        if let Some(intent_id) = carry_intent {
            start_params["intent"] = intent_id;
        }
        let v = apply(s, r, "start_unit_review", start_req, start_params)?;
        let edits = v["result"]["edits"]
            .as_array()
            .ok_or_else(|| error("store_answer_unreadable", "apply"))?;
        require!(edits.len() == 1 && edits[0]["change"] == "initial" && complete_id(&edits[0]["id"]) && edits[0]["id"]["object_type"] == "review" => "store_answer_unreadable", "apply");
        let review_id = edits[0]["id"].clone();
        let mut already_closed = false;
        if v["result"]["outcome"] != "applied" {
            let f = fields(s, r, &review_id, "store_review_unreadable", "review")?;
            if f["status"] == "closed"
                && f["verdict"] == "accept"
                && f["report_sha256"].as_str() == Some(prior.report_sha256.as_str())
            {
                already_closed = true;
            } else if f["status"] != "running" {
                return Err(fail("review_already_closed", "review", review_id));
            }
        }
        if !already_closed {
            let mut close_params = json!({
                "review": review_id,
                "verdict": "accept",
                "report": prior.report,
                "report_sha256": prior.report_sha256,
            });
            if let Some(account) = &prior.account {
                close_params["account"] = json!(account);
            }
            if let Some(session) = &prior.session {
                close_params["session"] = json!(session);
            }
            let new_key = text(&review_id, "native_key")?;
            let close_req = format!(
                "rv-carry-close-{}",
                &digest(format!("{new_key}\n{}", prior.report_sha256).as_bytes())[..40]
            );
            apply(s, r, "close_unit_review", close_req, close_params)?;
        }
        review_id
    };
    let new_key = text(&new_review, "native_key")?;
    let target = json!({"repository": repository, "head": head});
    post(s, &target, "success", &format!("review {new_key} accept"))?;
    Ok(json!({
        "status": "closed",
        "outcome": "carried",
        "verdict": "accept",
        "review": new_review,
        "carried_from": prior.id,
        "from_head": prior.head,
        "head": head,
        "report": prior.report,
        "report_sha256": prior.report_sha256,
        "prompt_sha256": prior.prompt_sha256,
        "diff_sha256": diff_sha256,
        "lead_review": "success",
    }))
}
/// The host's policy file as one JSON object, or null when it is absent or unreadable (as `ap unit run` reads it).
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
/// The admission of a start of a pull request without a unit (`specs/ap/review.md` R6): whether the review records
/// `same_family_admitted` `true`. With `routing.cross_family` true (for non-carry, non-dependabot PR reviews without
/// a unit), both `author_family` and `family_of(model)` must be known and unequal (else `invalid_input`,
/// `cross_family_unavailable`, or `review_same_family`; never admitted via `others_short`), eligible runtimes
/// for `model` are resolved strictly from reviewer-applicable tiers of `quota_routing.tiers` (`review_large`
/// else `large`, `review_medium` else `medium`) and mapped to configured accounts via `policy.accounts` R6
/// precedence (filtered to exact `requested_account` when supplied), and at least one resolved pair must be
/// measured at or above `quota_routing.min_remaining_percent` on one snapshot (else `cross_family_unavailable`). With `cross_family`
/// false a look on the author's family records `same_family_admitted: true`; an absent policy or member admits
/// nothing. Reads `model`, optional `account`, policy and snapshot only, before the prompt file and any write.
fn start_admission(
    s: &mut impl System,
    r: &Value,
    requested_account: Option<&str>,
) -> Result<bool, Failure> {
    if r.get("pull_request").is_none() || names_unit(r) {
        return Ok(false);
    }
    if r.get("author_family").is_some_and(|v| v == "dependabot") {
        return Ok(false);
    }
    let policy = policy_of(s);
    let Some(cross) = policy
        .pointer("/routing/cross_family")
        .and_then(Value::as_bool)
    else {
        return Ok(false);
    };
    if !cross {
        let Some(author) = r
            .get("author_family")
            .and_then(Value::as_str)
            .filter(|f| matches!(*f, "anthropic" | "google" | "openai"))
        else {
            return Ok(false);
        };
        let Some(model) = r.get("model").and_then(Value::as_str) else {
            return Ok(false);
        };
        return Ok(family_of(model) == Some(author));
    }
    let author = match r.get("author_family") {
        Some(v) => v
            .as_str()
            .filter(|f| matches!(*f, "anthropic" | "google" | "openai"))
            .ok_or_else(|| error("invalid_input", "author_family"))?,
        None => return Err(error("invalid_input", "author_family")),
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
        return Err(fail(
            "review_same_family",
            "model",
            json!({"family": model_family, "author_family": author}),
        ));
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
    Ok(false)
}
/// The id and type of the account of Dependabot's own commits.
const DEPENDABOT_ID: u64 = 49_699_333;
/// The most commits of a pull request a Dependabot admission reads (`specs/ap/review.md` R9).
const DEPENDABOT_COMMITS: usize = 250;
const DEPENDABOT_PAGE: usize = 100;
const DEPENDENCY_SECTION: &str = crate::merge::dependencies::SECTION;

fn not_dependabot(reason: &str) -> Failure {
    fail("author_not_dependabot", "author_family", json!(reason))
}
fn dependency_failed(step: &str) -> Failure {
    fail("dependency_changes_failed", "task_dir", json!(step))
}
/// Whether one commit of the hosting service's list is Dependabot's own, signed by the service.
fn dependabot_commit(c: &Value) -> bool {
    c["author"]["id"].as_u64() == Some(DEPENDABOT_ID)
        && c["author"]["type"] == "Bot"
        && c["committer"]["login"] == "web-flow"
        && c["commit"]["verification"]["verified"] == true
}
/// Every commit of the pull request, over its pages: at most `DEPENDABOT_COMMITS`, else `Ok(None)`.
fn pull_commits(
    s: &mut impl System,
    policy: &Value,
    repository: &str,
    number: u64,
) -> Result<Option<Vec<Value>>, Failure> {
    let mut all: Vec<Value> = vec![];
    for page in 1..=(DEPENDABOT_COMMITS / DEPENDABOT_PAGE + 1) {
        let url = format!(
            "repos/{repository}/pulls/{number}/commits?per_page={DEPENDABOT_PAGE}&page={page}"
        );
        let reply = match crate::gate::call_gh(
            s,
            policy,
            Some(repository),
            &args(&["api", &url]),
            &Value::Null,
            30_000,
        ) {
            Ok(r) if r.success => r,
            Err(f) if f.code == "stage_token_unreadable" => return Err(f),
            _ => return Ok(None),
        };
        let Ok(Value::Array(got)) = serde_json::from_slice(&reply.bytes) else {
            return Ok(None);
        };
        let last = got.len() < DEPENDABOT_PAGE;
        all.extend(got);
        if all.len() > DEPENDABOT_COMMITS {
            return Ok(None);
        }
        if last {
            return Ok(Some(all));
        }
    }
    Ok(None)
}
/// The admission of `author_family` `dependabot` and its `dependency-changes.md` (`specs/ap/review.md` R9):
/// the path and SHA-256 of the file, written beside the prompt before the reviewer starts and named in the prompt.
fn dependabot(s: &mut impl System, r: &Value) -> Result<(String, String), Failure> {
    require!(r.get("pull_request").is_some() && !names_unit(r) => "author_not_dependabot", "author_family");
    let repository = text(r, "repository")?;
    let number = r["pull_request"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| error("invalid_input", "pull_request"))?;
    let head = text(r, "head")?;
    require!(hex40(head) => "invalid_input", "head");
    let task_dir = text(r, "task_dir")?;
    let prompt = text(r, "prompt")?;
    let prompt_bytes = file(s, prompt, "prompt", "review_prompt_unreadable")?;
    let dir = Path::new(task_dir);
    require!(dir.starts_with(s.work_root())
        && !dir.components().any(|c| matches!(c, Component::ParentDir)) => "invalid_input", "task_dir");

    let policy = policy_of(s);
    // The pull request: open, not from a fork, at the head.
    let reply = match crate::gate::call_gh(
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
            "state,baseRefName,headRefOid,isCrossRepository",
        ]),
        &Value::Null,
        30_000,
    ) {
        Ok(r) if r.success => r,
        Err(f) if f.code == "stage_token_unreadable" => return Err(f),
        _ => return Err(not_dependabot("pull_request_unreadable")),
    };
    let p: Value = serde_json::from_slice(&reply.bytes)
        .map_err(|_| not_dependabot("pull_request_unreadable"))?;
    require!(p["state"] == "OPEN" && p["isCrossRepository"] == false => "author_not_dependabot", "author_family");
    if p["headRefOid"] != head {
        return Err(fail("review_head_differs", "head", p["headRefOid"].clone()));
    }
    // Every commit: the account's id and type (not its login), signed by the service.
    let commits = pull_commits(s, &policy, repository, number)?
        .ok_or_else(|| not_dependabot("commits_unreadable_or_too_many"))?;
    require!(!commits.is_empty() && commits.iter().all(dependabot_commit)
        && commits.last().is_some_and(|c| c["sha"] == head) => "author_not_dependabot", "author_family");

    // The changes, from git at the merge base and at the head.
    let wt = match r.get("worktree") {
        Some(_) => text(r, "worktree")?.to_owned(),
        None => crate::unit::object::clone_of(s, repository)?,
    };
    let branch = p["baseRefName"]
        .as_str()
        .filter(|b| !b.is_empty())
        .ok_or_else(|| dependency_failed("base_ref"))?
        .to_owned();
    // A stale base only widens the list; a failed fetch of it is not a refusal.
    let _ = git(
        s,
        &wt,
        &[
            "fetch",
            "--no-tags",
            "origin",
            &format!("+refs/heads/{branch}:refs/remotes/origin/{branch}"),
        ],
    );
    let have = format!("{head}^{{commit}}");
    if git(s, &wt, &["cat-file", "-e", &have]).is_err() {
        git(
            s,
            &wt,
            &[
                "fetch",
                "--no-tags",
                "origin",
                &format!("refs/pull/{number}/head"),
            ],
        )
        .map_err(|_| dependency_failed("fetch_head"))?;
        git(s, &wt, &["cat-file", "-e", &have]).map_err(|_| dependency_failed("fetch_head"))?;
    }
    let requested = match r.get("base") {
        None => None,
        Some(_) => {
            let b = text(r, "base")?;
            require!(hex40(b) => "invalid_input", "base");
            Some(b)
        }
    };
    let base = resolve_base(s, &wt, requested, Some(&branch))?;
    let merge_base = git(s, &wt, &["merge-base", &base, head])
        .map_err(|_| dependency_failed("merge_base"))?
        .trim()
        .to_owned();
    require!(hex40(&merge_base) => "dependency_changes_failed", "task_dir");
    let changes =
        crate::merge::dependencies::compute(&mut |c: &[&str]| git(s, &wt, c), &merge_base, head)?;
    let sha = digest(changes.as_bytes());
    let path = dir.join(crate::merge::dependencies::FILE);
    std::fs::write(&path, changes.as_bytes()).map_err(|_| dependency_failed("write"))?;
    let path = path.to_string_lossy().into_owned();

    // The packet names the file: one section at the end of the prompt, replaced when it differs.
    let section = format!("{DEPENDENCY_SECTION}\nPath: {path}\nSHA-256: {sha}\n");
    let old =
        String::from_utf8(prompt_bytes).map_err(|_| error("review_prompt_unreadable", "prompt"))?;
    let kept = old
        .rfind(DEPENDENCY_SECTION)
        .map_or(old.as_str(), |at| &old[..at]);
    let updated = format!("{kept}{section}");
    if updated != old {
        std::fs::write(prompt, updated.as_bytes())
            .map_err(|_| dependency_failed("write_prompt"))?;
    }
    Ok((path, sha))
}
fn add_dependency_changes(answer: &mut Value, changes: &Option<(String, String)>) {
    if let Some((path, sha256)) = changes {
        answer["dependency_changes"] = json!({"path": path, "sha256": sha256});
    }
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
                Some(repo) => crate::unit::object::same_repository(repo, repository),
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

pub(crate) fn start(s: &mut impl System, r: &Value) -> Result<Value, Failure> {
    let carry_flag = match r.get("carry_forward") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(error("invalid_input", "carry_forward")),
    };
    if let Some(from) = r.get("carry_from") {
        require!(complete_id(from) && from["object_type"] == "review" => "invalid_input", "carry_from");
        require!(carry_flag != Some(false) => "invalid_input", "carry_forward");
    }
    if carry_flag == Some(true) || r.get("carry_from").is_some() {
        return carry_forward(s, r);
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
    let admitted = start_admission(s, r, requested_account)?;
    let dependency_changes = if r.get("author_family").is_some_and(|v| v == "dependabot") {
        Some(dependabot(s, r)?)
    } else {
        None
    };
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
            .filter(|s| matches!(*s, "anthropic" | "google" | "openai" | "dependabot"))
            .ok_or_else(|| error("invalid_input", "author_family"))?;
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
    let mut delegated_cap = None;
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
            && r.get("author_family").is_none_or(|v| v != "dependabot")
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
    }
    let mut input = format!("{label}\n{kind}\n{head}\n{prompt_sha256}");
    if let Some(attempt) = attempt {
        input.push_str(&format!("\n{attempt}"));
    }
    let request = format!("rv-start-{}", &digest(input.as_bytes())[..40]);
    if let Some(cap) = &delegated_cap
        && validate_start(s, r, &request, &parameters)?
    {
        queue_cap_question(s, r, cap)?;
    }
    let v = apply(s, r, "start_unit_review", request, parameters)?;
    let edits = v["result"]["edits"]
        .as_array()
        .ok_or_else(|| error("store_answer_unreadable", "apply"))?;
    require!(edits.len() == 1 && edits[0]["change"] == "initial" && complete_id(&edits[0]["id"]) && edits[0]["id"]["object_type"] == "review" => "store_answer_unreadable", "apply");
    if v["result"]["outcome"] != "applied" {
        let review = &edits[0]["id"];
        let f = fields(s, r, review, "store_review_unreadable", "review")?;
        if f["status"] != "running" {
            return Err(fail("review_already_closed", "review", review.clone()));
        }
        let mut answer = json!({"status":"started","outcome":"already_applied","review":review,"prompt_sha256":prompt_sha256});
        add_dependency_changes(&mut answer, &dependency_changes);
        return Ok(answer);
    }
    let mut answer = json!({"status":"started","outcome":"applied","review":edits[0]["id"],"prompt_sha256":prompt_sha256});
    add_dependency_changes(&mut answer, &dependency_changes);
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
pub(crate) fn close(s: &mut impl System, r: &Value) -> Result<Value, Failure> {
    let mut parameters = json!({"review":r["review"]});
    let report_sha256;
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
        report_sha256 = json!(digest(&bytes));
        parameters["report"] = json!(report);
        parameters["report_sha256"] = report_sha256.clone();
        verdict
    };
    parameters["verdict"] = json!(verdict);
    for key in ["account", "session"] {
        if let Some(v) = r.get(key) {
            text(r, key)?;
            parameters[key] = v.clone();
        }
    }
    if let Some(u) = r.get("unit").filter(|u| !u.is_null()) {
        require!(complete_id(u) && u["object_type"] == "unit" => "invalid_input", "unit");
        parameters["unit"] = u.clone();
    } else if complete_id(&r["review"])
        && let Ok(f) = fields(s, r, &r["review"], "store_review_unreadable", "review")
        && complete_id(&f["unit"])
        && f["unit"]["object_type"] == "unit"
    {
        parameters["unit"] = f["unit"].clone();
    }
    let key = text(&r["review"], "native_key")?;
    let request = format!(
        "rv-close-{}",
        &digest(format!("{key}\n{}", report_sha256.as_str().unwrap_or("abandoned")).as_bytes())
            [..40]
    );
    apply(s, r, "close_unit_review", request, parameters)?;
    Ok(json!({"status":"closed","verdict":verdict,"report_sha256":report_sha256}))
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
/// program of the repository runs (`specs/ap/unit-run.md` R39).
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
/// arguments, never part of its text (`specs/ap/unit-run.md` R42).
pub(crate) const SIGN: &str = r#"printf %s "$1" | openssl dgst -sha256 -sign "$2" -binary"#;
/// Fixed shell script for App JWT GET calls (`specs/ap/unit-run.md` R42): writes Authorization
/// and Accept headers from `AP_APP_JWT` to fd 3 and invokes `curl` with `-K /dev/fd/3` so zero
/// JWT bytes appear in process `argv`.
pub(crate) const APP_CURL_GET: &str = "\
exec 3<<EOF
header = \"Authorization: Bearer $AP_APP_JWT\"
header = \"Accept: application/vnd.github+json\"
EOF
exec curl -sS --fail-with-body -K /dev/fd/3 \"$1\"";
/// Fixed shell script for App JWT POST calls (`specs/ap/unit-run.md` R42): writes headers from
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
    let named = tokens.is_some_and(|m| crate::unit::object::member_of(m, repository).is_some());
    match g.get("lead_app").filter(|_| named) {
        None => Ok(None),
        Some(app) => crate::unit::drive::lead_app(app).map(Some),
    }
}
/// A step of the App that failed: `process_failed` with the reply through R22's one redaction.
fn app_failed(field: &str, reply: &[u8]) -> Failure {
    fail("process_failed", field, json!(crate::unit::redact(reply)))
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
/// in `argv`); otherwise falls back through `gate::call_gh` (`specs/ap/unit-run.md` R42).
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
            json!(crate::unit::redact(&reply.bytes)),
        )),
    }
}
/// The two forms of a write-set pattern, as the refusals of `specs/ap/unit.md` R11, R38 and R39 name them.
pub(crate) const WRITE_SET_FORMS: [&str; 2] = ["<path>", "<dir>/**"];
/// How the matcher reads a write-set pattern: the one path equal to the text, or the descendants of the
/// literal text before a final `/**`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Reading<'a> {
    Exact(&'a str),
    Below(&'a str),
}
/// A write-set pattern: whether its text is of the grammar of `specs/ap/unit.md` R11 and how the matcher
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
/// The one reading of a write-set pattern's text (`specs/ap/unit.md` R11, `specs/ap/unit-run.md` R16).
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
    if matches!(verb, "close" | "revoke") {
        require!(complete_id(&r["review"]) && r["review"]["object_type"] == "review" => "invalid_input", "review");
    }
    let value = match verb {
        "start" => start(s, r)?,
        "close" => close(s, r)?,
        "revoke" => revoke(s, r)?,
        _ => return Err(error("usage", "args")),
    };
    Ok((value, 0))
}
/// The exit status of a refusal of `code` when it is not the host's 3: 10 for `author_not_dependabot`
/// (`specs/ap/review.md` R9).
fn refusal_exit(code: &str) -> Option<u8> {
    (code == "author_not_dependabot").then_some(10)
}
/// The host's `json_cli` (the answer or the refusal is printed as for every command), with the exit status of
/// `refusal_exit` for the refusals that have one.
pub fn cli(args: &[OsString]) -> ExitCode {
    let status = std::cell::Cell::new(None);
    let exit = json_cli(args, |host, verb, r| {
        execute(host, verb, r).inspect_err(|e| status.set(refusal_exit(e.code)))
    });
    status.get().map_or(exit, ExitCode::from)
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
