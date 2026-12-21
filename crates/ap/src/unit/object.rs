//! `ap unit add|amend|ready|drop|page`: a unit's page as an object of the store, made ready only after
//! its acceptance checks ended on the base as their kinds require; `ap unit defer|undefer|used`: the user's
//! deferral of a unit and its first use (`specs/ap/unit.md`).
use super::drive::{protected, protected_tree};
use super::render::{self, Role};
use crate::host::{Failure, Host, LIMIT, System, error, fail, new_session_id};
use crate::review::{Reading, WRITE_SET_FORMS, write_set_pattern};
use crate::store::work::{self, Id, ObjectType, actions, objects, values};
use crate::store::{self, Actor, at, bad, shaped, sized};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
};

/// The first arguments that select this module; a page's path is absolute, so none is one.
pub const WORDS: [&str; 9] = [
    "add", "amend", "ready", "drop", "done", "page", "defer", "undefer", "used",
];
/// The bound of a whole action request: the engine takes 65,536 bytes.
const PAGE_LIMIT: usize = 60_000;
/// The texts of the page with their bounds: the schema's, but `interface`, which `ap` holds to 4,000 bytes
/// (what a caller observes; R7) while the schema keeps 20,000, so that no stored unit is touched.
const TEXTS: [(&str, usize); 9] = [
    ("objective", 2000),
    ("interface", 4000),
    ("invariants", 3000),
    ("not_built", 1500),
    ("notes", 3000),
    ("verifier_questions", 4000),
    ("report", 1000),
    ("repository", 200),
    ("branch", 200),
];
/// The page properties `amend` takes; `add` takes `lane`, `intent` and `origin` too.
const PAGE: &str = "class objective interface invariants acceptance not_built write_set read_first specs notes verifier_questions report repository branch implementer verifier estimate_lines depends_on wave kind use depends_delivered";
/// The members of a request that the structure of the unit's block of the plan is built from (R52).
const PLAN_FIELDS: [&str; 4] = ["objective", "depends_on", "class", "repository"];
/// The most bytes of a design record a plan reviewer is given (R53, `specs/ap/unit-review.md` R26).
pub(super) const DESIGN_BYTES: u64 = 60_000;
/// The most bytes of a design record `ready` reads to find a reviewed prefix (R53): the tail after them is not read.
const PREFIX_BYTES: u64 = 1 << 20;
/// The most bytes of `use` (R47) and of the evidence of `used` (R50).
const USE_BYTES: usize = 600;
const EVIDENCE_BYTES: usize = 1000;
/// The page budget (R64): the most bytes of the contract texts, the most acceptance checks, the most
/// estimated lines, and the members of an `amend` that have it judged.
const BUDGET_BYTES: usize = 6000;
const BUDGET_CHECKS: usize = 6;
const BUDGET_LINES: u64 = 600;
const BUDGET_MEMBERS: [&str; 6] = [
    "objective",
    "use",
    "interface",
    "invariants",
    "acceptance",
    "estimate_lines",
];
/// The bounds of `wave` (R41).
const WAVES: std::ops::RangeInclusive<u64> = 1..=99;
/// Runs the command after the output file with both outputs into that file and standard input from
/// `/dev/null`, and prints its status as the last line on the standard output it was given. The
/// command does not hold that output: a background process of a check cannot keep the call open or
/// print a status of its own; an output file that cannot be opened prints no status.
const WRAPPER: &str =
    "o=$1; shift; exec 3>&1 >\"$o\" 2>&1 </dev/null || exit 0; \"$@\" 3>&-; echo \"$?\" >&3";
/// The bound of one check, and of the call that runs it.
const CHECK_SECONDS: &str = "300";
const CALL_MS: u64 = 330_000;
const FETCH_MS: u64 = 120_000;
const OUTPUT_TAIL: usize = 2000;
/// The most bytes of a failed invariant's output that `ready` reads whole for its failed tests (R26).
const NAMED_BYTES: u64 = 16 << 20;
/// The states `systemctl is-active` answers while something of a unit may live.
const ALIVE: [&str; 5] = [
    "active",
    "activating",
    "deactivating",
    "reloading",
    "refreshing",
];

/// A refusal: `after` the op's suffix once its action applied, `unit` the key the request names,
/// `fields` every member that breaks a rule of R2 to R16 when the refusal is one of these (R37).
#[derive(Debug)]
pub struct Refusal {
    pub code: String,
    pub field: String,
    pub detail: Value,
    pub after: Option<String>,
    pub unit: Option<String>,
    pub fields: Option<Value>,
}
/// One call by its arguments: the op, `--store`, and for `page` the key, `--for` and `--digest`.
#[derive(Debug)]
pub struct Call {
    pub op: &'static str,
    pub store: Option<String>,
    pub key: Option<String>,
    pub role: Option<Role>,
    pub digest: bool,
    /// The role its applies claim: `lead` for the verb, `dispatch` for the amendment of `ap unit write` and for
    /// the `ready` with which `ap work` readies the drafts of a compiled wave (`specs/ap/work.md` R30).
    pub claim: &'static str,
}
/// The arguments after `unit` (R1): any other form is `usage`.
pub fn arguments(argv: &[OsString]) -> Result<Call, Failure> {
    let usage = || error("usage", "args");
    let words: Option<Vec<&str>> = argv.iter().map(|a| a.to_str()).collect();
    let words = words.ok_or_else(usage)?;
    let (first, rest) = words.split_first().ok_or_else(usage)?;
    let op = *WORDS.iter().find(|w| *w == first).ok_or_else(usage)?;
    let mut call = Call {
        op,
        store: None,
        key: None,
        role: None,
        digest: false,
        claim: "lead",
    };
    let mut rest = rest.iter();
    if op == "page" {
        let key = rest
            .next()
            .filter(|k| (1..=512).contains(&k.len()) && !k.starts_with('-'));
        call.key = Some(key.ok_or_else(usage)?.to_string());
    }
    while let Some(arg) = rest.next() {
        match *arg {
            "--store" if call.store.is_none() => {
                let path = rest.next().filter(|p| p.starts_with('/'));
                call.store = Some(path.ok_or_else(usage)?.to_string());
            }
            "--for" if op == "page" && call.role.is_none() && !call.digest => {
                let role = rest.next().and_then(|r| Role::named(r));
                call.role = Some(role.ok_or_else(usage)?);
            }
            "--digest" if op == "page" && call.role.is_none() && !call.digest => call.digest = true,
            _ => return Err(usage()),
        }
    }
    Ok(call)
}
/// The call: what it prints on standard output, or the refusal with how far it went.
pub fn execute(s: &mut impl System, call: &Call, r: &Value) -> Result<String, Box<Refusal>> {
    let store = call.store.as_deref();
    let (mut after, mut fields) = (None, None);
    let (out, unit) = match call.op {
        "page" => {
            let key = call.key.as_deref().unwrap_or_default();
            let page = render::page(s, store, key, call.role, call.digest);
            (page, call.key.clone())
        }
        op => {
            let answer = write(s, (store, call.claim), op, r, &mut after, &mut fields)
                .map(|v| format!("{v}\n"));
            (answer, r["unit"].as_str().map(str::to_owned))
        }
    };
    out.map_err(|f| {
        Box::new(Refusal {
            code: store::code(&f),
            field: f.field,
            detail: f.detail,
            after,
            unit,
            fields,
        })
    })
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    let refused = |f: Failure| {
        Box::new(Refusal {
            code: f.code.into(),
            field: f.field,
            detail: f.detail,
            after: None,
            unit: None,
            fields: None,
        })
    };
    let result = match arguments(argv) {
        Ok(call) => {
            let r = match call.op {
                "page" => Ok(Value::Null),
                _ => request().map_err(refused),
            };
            r.and_then(|r| execute(&mut Host, &call, &r))
        }
        // The key forms of `ready` and `used`, read beside the request form (R60).
        Err(_)
            if KEY_FORMS
                .iter()
                .any(|w| argv.first().is_some_and(|a| a == w)) =>
        {
            key_form(&mut Host, argv)
        }
        Err(f) => Err(refused(f)),
    };
    let (written, status) = match result {
        Ok(out) => (std::io::stdout().write_all(out.as_bytes()), 0),
        Err(e) => {
            let mut v = json!({"error": {"code": e.code, "field": e.field, "detail": e.detail,
                "after": e.after, "unit": e.unit}});
            if let Some(fields) = e.fields {
                v["error"]["fields"] = fields;
            }
            (writeln!(std::io::stderr(), "{v}"), 2)
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}
/// The words that have a key form besides their request form (R60).
const KEY_FORMS: [&str; 3] = ["ready", "used", "done"];
/// `ap unit ready <key>`, `ap unit used <key> --evidence <text>`, and `ap unit done <key> --evidence <text>`,
/// each with `--store`, `--session` and `--agent` in any order (R60): no standard input is read.
pub fn key_form(s: &mut impl System, argv: &[OsString]) -> Result<String, Box<Refusal>> {
    let refused = |f: Failure| {
        Box::new(Refusal {
            code: f.code.into(),
            field: f.field,
            detail: f.detail,
            after: None,
            unit: None,
            fields: None,
        })
    };
    let usage = || refused(error("usage", "args"));
    let (first, rest) = argv.split_first().ok_or_else(usage)?;
    let op = *KEY_FORMS.iter().find(|w| first == **w).ok_or_else(usage)?;
    let needs_evidence = op == "used" || op == "done";
    let named: &[&'static str] = if needs_evidence { &["evidence"] } else { &[] };
    let form = super::key_arguments(rest, named).map_err(refused)?;
    let key = form.key.clone().ok_or_else(usage)?;
    let evidence = form.named.get("evidence");
    if needs_evidence && evidence.is_none() {
        return Err(usage());
    }
    let mut r = form.request(s).map_err(refused)?;
    r["unit"] = json!(key);
    if let Some(evidence) = evidence {
        r["evidence"] = json!(evidence);
    }
    // The call of the request form of the op, with the key form's store.
    let mut call = arguments(&[OsString::from(op)]).map_err(refused)?;
    call.store = form.store;
    execute(s, &call, &r)
}
/// The request of standard input: one JSON value of at most 1 MiB.
pub(super) fn request() -> Result<Value, Failure> {
    let mut bytes = vec![];
    let read = std::io::stdin().take(LIMIT + 1).read_to_end(&mut bytes);
    if read.is_err() || bytes.len() as u64 > LIMIT {
        return Err(error("input_too_large", "stdin"));
    }
    serde_json::from_slice(&bytes).map_err(|_| bad("stdin"))
}
/// A string of at most `max` bytes, never cut (an empty one is the store's to refuse); none when
/// absent and not `required`.
fn bounded<'a>(
    r: &'a Value,
    k: &str,
    max: usize,
    required: bool,
) -> Result<Option<&'a str>, Failure> {
    match r.get(k) {
        None if !required => Ok(None),
        Some(Value::String(t)) if t.len() <= max => Ok(Some(t)),
        Some(Value::String(t)) => Err(fail(
            "invalid_input",
            k,
            json!({"bytes": t.len(), "limit": max}),
        )),
        _ => Err(bad(k)),
    }
}
/// The key of a new unit (R6).
fn new_key(r: &Value) -> Result<&str, Failure> {
    let ok = |t: &&str| {
        (1..=59).contains(&t.len())
            && t.starts_with(|c: char| c.is_ascii_lowercase())
            && t.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    };
    r["unit"].as_str().filter(ok).ok_or_else(|| bad("unit"))
}
fn one_of(r: &Value, k: &str, values: &[&str]) -> Result<Value, Failure> {
    let v = r[k].as_str().filter(|v| values.contains(v));
    v.map(|v| json!(v)).ok_or_else(|| bad(k))
}
/// The rule a refused member breaks, with its bytes and its bound where the rule has them (R37).
type Rule = (&'static str, Option<usize>, Option<usize>);
const FORM: Rule = ("form", None, None);
const REQUIRED: Rule = ("required", None, None);
/// The most bytes of a branch (R10); R7's bound of 200 is the schema's.
const BRANCH_BYTES: usize = 100;
/// The rule of a refused text of at most `max` bytes: absent or empty `required`, a string over `max`
/// bytes `max_bytes`, else `form`.
fn text_rule(v: Option<&Value>, max: usize) -> Rule {
    match v {
        None => REQUIRED,
        Some(Value::String(t)) if t.is_empty() => REQUIRED,
        Some(Value::String(t)) if t.len() > max => ("max_bytes", Some(t.len()), Some(max)),
        _ => FORM,
    }
}
/// The rule of a refused choice among strings: absent or empty `required`, another string `one_of`,
/// else `form`.
fn choice_rule(v: Option<&Value>) -> Rule {
    match v {
        None => REQUIRED,
        Some(Value::String(t)) if t.is_empty() => REQUIRED,
        Some(Value::String(_)) => ("one_of", None, None),
        _ => FORM,
    }
}
/// Every member of a request that breaks a rule of R2 to R16, in the order the checks of the base
/// refuse them: the first one's failure as the base gives it, and one entry per member (R37).
#[derive(Default)]
struct Breaks {
    first: Option<Failure>,
    fields: Vec<Value>,
}
impl Breaks {
    /// The value of a check that passed; none for one refused, its member noted with `rule` unless
    /// it is already named.
    fn take<T>(&mut self, checked: Result<T, Failure>, rule: Rule) -> Option<T> {
        let f = match checked {
            Ok(v) => return Some(v),
            Err(f) => f,
        };
        if !self.fields.iter().any(|e| e["field"] == f.field) {
            let (rule, bytes, limit) = rule;
            self.fields
                .push(json!({"field": f.field, "rule": rule, "bytes": bytes, "limit": limit}));
            self.first.get_or_insert(f);
        }
        None
    }
    /// A check of the text `v` of at most `max` bytes, refused by the rule of `text_rule`.
    fn text<T>(&mut self, checked: Result<T, Failure>, v: Option<&Value>, max: usize) -> Option<T> {
        let rule = match checked {
            Ok(_) => FORM,
            Err(_) => text_rule(v, max),
        };
        self.take(checked, rule)
    }
    fn refuse(&mut self, field: &str, rule: Rule) {
        self.take::<()>(Err(bad(field)), rule);
    }
    /// A check of the choice `k` of `r` among `values` (R7, R14).
    fn choice(&mut self, r: &Value, k: &str, field: &str, values: &[&str]) -> Option<Value> {
        let checked = one_of(r, k, values).map_err(|_| bad(field));
        self.take(checked, choice_rule(r.get(k)))
    }
    /// The members of the object `v` among `allowed`, each other one `unknown_member` with its name
    /// after `at` (where the base's `only` names the first); false, with one entry `form`, for a `v`
    /// that is not an object.
    fn members(&mut self, v: &Value, allowed: &str, at: &str) -> bool {
        let obj = v.as_object().ok_or_else(|| bad(at.trim_end_matches('.')));
        let Some(obj) = self.take(obj, FORM) else {
            return false;
        };
        for k in obj.keys().filter(|k| !allowed.split(' ').any(|a| a == *k)) {
            self.refuse(&format!("{at}{k}"), ("unknown_member", None, None));
        }
        true
    }
    /// An array `k` of `r` of at most `max` entries, which are not looked into when `k` is not an
    /// array.
    fn list<'a>(&mut self, r: &'a Value, k: &str, max: usize) -> Option<&'a Vec<Value>> {
        let list = self.take(r[k].as_array().ok_or_else(|| bad(k)), FORM)?;
        if list.len() > max {
            self.refuse(k, ("max_entries", None, Some(max)));
        }
        Some(list)
    }
    /// The refusal of the first member, with every entry; none when no member breaks a rule.
    fn refusal(self) -> Option<(Failure, Value)> {
        self.first.map(|f| (f, json!(self.fields)))
    }
}
/// An array of at most `max` strings of 1 to `bytes` bytes without a control character, each
/// admitted by `ok`.
fn entries(
    b: &mut Breaks,
    r: &Value,
    k: &str,
    max: usize,
    bytes: usize,
    ok: fn(&str) -> bool,
) -> Option<Value> {
    let list = b.list(r, k, max)?;
    for (i, e) in list.iter().enumerate() {
        let within = e
            .as_str()
            .filter(|e| (1..=bytes).contains(&e.len()) && !e.chars().any(char::is_control));
        let checked = within.filter(|e| ok(e));
        let mut refused = bad(&format!("{k}.{i}"));
        if k == "write_set" && text_rule(Some(e), bytes) == FORM {
            // An entry refused by the rule `form` names both forms (R11): a text of neither form, one
            // with a control character, and a value that is no string.
            refused.detail = json!({"forms": WRITE_SET_FORMS});
        }
        b.text(checked.ok_or(refused), Some(e), bytes);
    }
    Some(json!(list))
}
/// `<owner>/<name>` (R9).
fn repository_ok(t: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    matches!(t.split_once('/'), Some((o, n)) if part(o) && part(n) && n != "." && n != "..")
}
/// A branch a unit's run may check out, push to and delete (R10).
pub fn branch_ok(b: &str) -> bool {
    let first = b.split('/').next().unwrap_or_default();
    (1..=100).contains(&b.len())
        && b.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._/-".contains(&c))
        && !b.starts_with(['-', '/'])
        && !b.contains("..")
        && !["origin", "refs", "heads", "remotes", "tags"].contains(&first)
        && b != "main"
        && b != "HEAD"
        && !b.ends_with(['/', '.'])
        && b.split('/')
            .all(|c| !c.is_empty() && !c.starts_with('.') && !c.ends_with(".lock"))
}
/// A branch `add` and `amend` take (R10): one `branch_ok` takes, of at least two components, since
/// `ap unit run` binds the unit's own directory over the one that holds the branch's ref
/// (`specs/ap/unit-run.md` R38).
fn new_branch_ok(b: &str) -> bool {
    branch_ok(b) && b.contains('/')
}
/// The patterns of a stored or requested `write_set`: its entries that are strings, in order (the
/// store types the property as an array of strings; another entry is skipped, as `outside` skips it).
fn patterns(list: Option<&Value>) -> Vec<&str> {
    let entries = list.and_then(Value::as_array).into_iter().flatten();
    entries.filter_map(Value::as_str).collect()
}
/// The refusal of the patterns `hit`, at most ten of them shown, with their number.
fn pattern_refusal(code: &'static str, hit: &[&str], more: (&str, Value)) -> Failure {
    let mut detail =
        json!({"patterns": hit.iter().take(10).collect::<Vec<_>>(), "count": hit.len()});
    detail[more.0] = more.1;
    fail(code, "write_set", detail)
}
/// R38: a stored pattern of neither form of R11 refuses `ready` and the look at a page.
fn write_set_form(patterns: &[&str]) -> Result<(), Failure> {
    let hit: Vec<&str> = (patterns.iter().copied())
        .filter(|p| !write_set_pattern(p).grammar)
        .collect();
    match hit.is_empty() {
        true => Ok(()),
        false => Err(pattern_refusal(
            "write_set_form",
            &hit,
            ("forms", json!(WRITE_SET_FORMS)),
        )),
    }
}
/// Whether a pattern of the grammar can only match protected paths (R39): an exact path that R36
/// protects, or a directory that is, or lies under, a protected tree.
pub(super) fn only_protected(pattern: &str) -> bool {
    let p = write_set_pattern(pattern);
    p.grammar
        && match p.reading {
            Reading::Exact(path) => protected(path),
            Reading::Below(dir) => protected_tree(dir),
        }
}
/// R39: a unit of class `plain` whose pattern can only match protected paths is refused; the class
/// `contract` or `effect` never is. A text of neither form is not judged (R38 refuses it).
fn plain_writes_protected(class: Option<&str>, patterns: &[&str]) -> Result<(), Failure> {
    let hit: Vec<&str> = (patterns.iter().copied())
        .filter(|p| class == Some("plain") && only_protected(p))
        .collect();
    match hit.is_empty() {
        true => Ok(()),
        false => Err(pattern_refusal(
            "plain_writes_protected",
            &hit,
            ("needs", json!("class contract, lane objective")),
        )),
    }
}
/// R66: a unit of class `plain` whose kind is in `HIGH_KINDS` is refused; no other unit is.
fn plain_of_high_kind(class: Option<&str>, kind: Option<&str>) -> Result<(), Failure> {
    match (class, kind) {
        (Some("plain"), Some(k))
            if super::risk::high_reasons(&json!({"kind": k}), &[]).contains(&"kind") =>
        {
            Err(fail(
                "plain_of_high_kind",
                "class",
                json!({"kind": k, "needs": "class contract, lane objective"}),
            ))
        }
        _ => Ok(()),
    }
}
/// Whether `x` lies strictly under the directory `d`: it begins with `d/` and has at least one byte more.
fn strictly_under(x: &str, d: &str) -> bool {
    x.strip_prefix(d)
        .is_some_and(|tail| tail.starts_with('/') && tail.len() > 1)
}
/// R61: whether two write-set patterns can match one same path, read as the run's matcher reads them
/// (`crate::review::outside`, case-sensitive): `<dir>/**` matches the descendants of `<dir>`, not `<dir>`.
fn meets(a: &str, g: &str) -> bool {
    match (write_set_pattern(a).reading, write_set_pattern(g).reading) {
        (Reading::Exact(x), Reading::Exact(y)) => x == y,
        (Reading::Exact(x), Reading::Below(d)) | (Reading::Below(d), Reading::Exact(x)) => {
            strictly_under(x, d)
        }
        (Reading::Below(d), Reading::Below(e)) => {
            d == e || strictly_under(d, e) || strictly_under(e, d)
        }
    }
}
/// R61: a unit of class `plain` whose pattern meets a pattern of the policy's `units.approval.guarded`
/// is refused; the class `contract` or `effect` never is, nor is any unit when the list is empty.
fn plain_writes_guarded(
    class: Option<&str>,
    patterns: &[&str],
    guarded: &[String],
) -> Result<(), Failure> {
    if class != Some("plain") || guarded.is_empty() {
        return Ok(());
    }
    let hit: Vec<&str> = (patterns.iter().copied())
        .filter(|p| guarded.iter().any(|g| meets(p, g)))
        .collect();
    if hit.is_empty() {
        return Ok(());
    }
    let met: Vec<&str> = (guarded.iter().map(String::as_str))
        .filter(|g| hit.iter().any(|p| meets(p, g)))
        .fold(vec![], |mut out, g| {
            if !out.contains(&g) {
                out.push(g);
            }
            out
        });
    Err(pattern_refusal(
        "plain_writes_guarded",
        &hit,
        ("guarded", json!(met)),
    ))
}
/// R38, R39, R61 and R65 on the stored page, judged by ready and the look.
pub(super) fn write_set_judged(s: &impl System, u: &Value) -> Result<(), Failure> {
    let stored = patterns(u.get("write_set"));
    let class = u["class"].as_str();
    write_set_form(&stored)?;
    plain_writes_protected(class, &stored)?;
    let reasons = super::risk::high_reasons(u, &[]);
    if class != Some("plain") && (class != Some("contract") || !reasons.is_empty()) {
        return Ok(());
    }
    let approval = match crate::work::policy(s)? {
        Some(policy) => super::drive::approval(&policy)?,
        None => None,
    };
    let guarded = approval.map(|a| a.guarded).unwrap_or_default();
    plain_writes_guarded(class, &stored, &guarded)?;
    plain_of_high_kind(class, u["kind"].as_str())?;
    if class == Some("contract")
        && !stored.is_empty()
        && super::risk::high_reasons(u, &guarded).is_empty()
    {
        return Err(fail(
            "class_above_tier",
            "class",
            json!({"checked": ["kind", "guarded", "protected"], "needs": "class plain"}),
        ));
    }
    Ok(())
}
/// The most failures R46's refusal lists.
const CITATIONS_LISTED: usize = 50;
/// One failed citation of R46: its code, its field, its entry and, for a clause no entry names, the
/// first of its tests that lies in the write set.
struct Cited {
    code: &'static str,
    field: String,
    entry: String,
    test: Option<String>,
}
/// An entry of the tree of the base: its mode and its object.
struct Node {
    mode: String,
    object: String,
}
/// The file of the tree `base` at `path`, when the tree has an entry there, read from the objects of
/// the clone only: no checkout is read and nothing is added (R46). A text that is no relative path of
/// the tree names none.
fn node(s: &mut impl System, clone: &str, base: &str, path: &str) -> Result<Option<Node>, Failure> {
    if !path
        .split('/')
        .all(|c| !c.is_empty() && c != "." && c != "..")
    {
        return Ok(None);
    }
    let words = [
        "-C",
        clone,
        "--literal-pathspecs",
        "ls-tree",
        "-z",
        "--full-tree",
        base,
        "--",
        path,
    ];
    let listed = git_bytes(s, &words, "ls-tree")?;
    for line in listed.split(|b| *b == 0) {
        let line = String::from_utf8_lossy(line);
        let Some((head, name)) = line.split_once('\t') else {
            continue;
        };
        let parts: Vec<&str> = head.split(' ').collect();
        if let [mode, _, object] = parts[..]
            && name == path
        {
            return Ok(Some(Node {
                mode: mode.to_owned(),
                object: object.to_owned(),
            }));
        }
    }
    Ok(None)
}
/// The lines of a blob of the clone: its bytes split at line feeds, a final line feed ending the last
/// line, an empty blob having none.
fn lines(s: &mut impl System, clone: &str, object: &str) -> Result<u64, Failure> {
    let bytes = git_bytes(s, &["-C", clone, "cat-file", "blob", object], "cat-file")?;
    let feeds = bytes.iter().filter(|b| **b == b'\n').count() as u64;
    Ok(feeds + u64::from(bytes.last().is_some_and(|b| *b != b'\n')))
}
/// The path and the range of a `read_first` entry (R46 a): its first word, the text before its first
/// space; when the word ends with `:<from>-<to>` that range's `to`, else the whole word is the path. One
/// final `/` of the path is dropped.
fn read_first_word(entry: &str) -> (&str, Option<u64>) {
    let word = entry.split(' ').next().unwrap_or_default();
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit());
    let ranged = word.rsplit_once(':').and_then(|(path, range)| {
        let (from, to) = range.split_once('-')?;
        if !digits(from) || !digits(to) {
            return None;
        }
        // At least 1 and not past `to`, compared as numbers of any length.
        let (from, to) = (from.trim_start_matches('0'), to.trim_start_matches('0'));
        let ordered = !from.is_empty() && (from.len(), from) <= (to.len(), to);
        ordered.then(|| (path, to.parse::<u64>().unwrap_or(u64::MAX)))
    });
    let (path, to) = match ranged {
        Some((path, to)) => (path, Some(to)),
        None => (word, None),
    };
    (path.strip_suffix('/').unwrap_or(path), to)
}
/// R46: the citations of a page on the base `base` of the clone: every `read_first` entry names a path of
/// the base, and a range inside the file. A unit without a repository is not judged.
pub(super) fn citations_judged(
    s: &mut impl System,
    _store: Option<&str>,
    u: &Value,
    clone: &str,
    base: &str,
) -> Result<(), Failure> {
    if u["repository"].as_str().is_none_or(str::is_empty) {
        return Ok(());
    }
    let mut failed: Vec<Cited> = vec![];
    let listed = |name: &str| -> Vec<(usize, &str)> {
        let all = u.get(name).and_then(Value::as_array).into_iter().flatten();
        all.enumerate()
            .filter_map(|(i, e)| Some((i, e.as_str()?)))
            .collect()
    };
    // The first word of each `read_first` entry.
    let mut seen: BTreeMap<String, Option<Node>> = BTreeMap::new();
    let mut counted: BTreeMap<String, u64> = BTreeMap::new();
    for (i, entry) in listed("read_first") {
        let (path, to) = read_first_word(entry);
        if !seen.contains_key(path) {
            seen.insert(path.to_owned(), node(s, clone, base, path)?);
        }
        let code = match (&seen[path], to) {
            (None, _) => Some("read_first_missing"),
            (Some(_), None) => None,
            (Some(n), Some(to)) => {
                let file = n.mode == "100644" || n.mode == "100755";
                if file && !counted.contains_key(&n.object) {
                    counted.insert(n.object.clone(), lines(s, clone, &n.object)?);
                }
                (!file || counted[&n.object] < to).then_some("read_first_range")
            }
        };
        if let Some(code) = code {
            let field = format!("read_first.{i}");
            failed.push(Cited {
                code,
                field,
                entry: entry.to_owned(),
                test: None,
            });
        }
    }
    let Some(first) = failed.first() else {
        return Ok(());
    };
    let item = |c: &Cited| {
        let mut item = json!({"code": c.code, "field": c.field, "entry": c.entry});
        if let Some(test) = &c.test {
            item["test"] = json!(test);
        }
        item
    };
    let shown: Vec<Value> = failed.iter().take(CITATIONS_LISTED).map(item).collect();
    let detail = json!({"failed": shown, "count": failed.len()});
    Err(fail(first.code, &first.field, detail))
}
/// A `specs` entry of the form `<path>#R<n>` (R63): its path and its requirement's digits as the entry
/// writes them; another entry is none.
fn cited_entry(entry: &str) -> Option<(&str, &str)> {
    let (path, requirement) = entry.rsplit_once('#')?;
    let digits = requirement.strip_prefix('R')?;
    let cited =
        !path.is_empty() && !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit());
    cited.then_some((path, digits))
}
/// The text of the file `path` of the tree `commit` of the clone, read as UTF-8 with U+FFFD for a sequence
/// that is not one; `None` when the tree names no file of mode 100644 or 100755 there (R63).
fn file_text(
    s: &mut impl System,
    clone: &str,
    commit: &str,
    path: &str,
) -> Result<Option<String>, Failure> {
    let Some(n) = node(s, clone, commit, path)? else {
        return Ok(None);
    };
    if n.mode != "100644" && n.mode != "100755" {
        return Ok(None);
    }
    let bytes = git_bytes(s, &["-C", clone, "cat-file", "blob", &n.object], "cat-file")?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}
/// The wording of the requirement `R<digits>` in a file's text (R63): the text after the colon, white space
/// stripped at both ends, of its first line that begins with `- R<n>:` or `- R<n> [draft]:`.
fn wording(text: &str, digits: &str) -> Option<String> {
    let (plain, draft) = (format!("- R{digits}:"), format!("- R{digits} [draft]:"));
    text.split('\n').find_map(|line| {
        let rest = line
            .strip_prefix(&plain)
            .or_else(|| line.strip_prefix(&draft))?;
        Some(rest.trim().to_owned())
    })
}
/// R63: the clauses the unit `u` cites, at `base` of the clone: every `specs` entry of the form
/// `<path>#R<n>` names a requirement that the file `<path>` of the base has, else `clause_missing` (field
/// `specs.<i>` of the first such entry, `detail` `{"entries", "count"}`). Each file is read once; a failed read
/// is `git_failed`. It fetches nothing and writes nothing.
fn clauses_judged(s: &mut impl System, u: &Value, clone: &str, base: &str) -> Result<(), Failure> {
    let specs = u
        .get("specs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    let mut texts: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut missing: Vec<(usize, String)> = vec![];
    for (i, entry) in specs.enumerate() {
        let Some(entry) = entry.as_str() else {
            continue;
        };
        let Some((path, digits)) = cited_entry(entry) else {
            continue;
        };
        if !texts.contains_key(path) {
            texts.insert(path.to_owned(), file_text(s, clone, base, path)?);
        }
        if texts[path]
            .as_deref()
            .and_then(|t| wording(t, digits))
            .is_none()
        {
            missing.push((i, entry.to_owned()));
        }
    }
    let Some((i, _)) = missing.first() else {
        return Ok(());
    };
    let entries: Vec<&str> = missing
        .iter()
        .take(CITATIONS_LISTED)
        .map(|(_, e)| e.as_str())
        .collect();
    let detail = json!({"entries": entries, "count": missing.len()});
    Err(fail("clause_missing", &format!("specs.{i}"), detail))
}
fn read_first_ok(e: &str) -> bool {
    let Some((path, range)) = e.rsplit_once(':') else {
        return true;
    };
    let numbers = range.split_once('-').and_then(|(a, b)| {
        let digits = |t: &str| !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit());
        (digits(a) && digits(b)).then(|| (a.parse::<u64>().ok(), b.parse::<u64>().ok()))
    });
    match numbers {
        None => true,
        Some((Some(from), Some(to))) => !path.is_empty() && 1 <= from && from <= to,
        Some(_) => false,
    }
}
fn spec_ok(e: &str) -> bool {
    match e.rsplit_once('#') {
        None => true,
        Some((path, r)) => {
            let n = r.strip_prefix('R').unwrap_or_default();
            !path.is_empty()
                && !path.contains('#')
                && !n.is_empty()
                && n.bytes().all(|c| c.is_ascii_digit())
        }
    }
}
/// A list property: its name, its most entries, the most bytes of one, and the form of one.
type List = (&'static str, usize, usize, fn(&str) -> bool);
/// The acceptance checks (R14).
fn acceptance(b: &mut Breaks, r: &Value) -> Option<Value> {
    let list = b.list(r, "acceptance", 20)?;
    for (i, c) in list.iter().enumerate() {
        let at = format!("acceptance.{i}.");
        if !b.members(c, "check kind", &at) {
            continue;
        }
        let field = format!("{at}check");
        let check = b.text(sized(&c["check"], &field, 600), c.get("check"), 600);
        if check.is_some_and(|t| t.contains(['\n', '\r'])) {
            b.refuse(&field, ("one_line", None, None));
        }
        let kinds = ["fails_on_base", "invariant"];
        b.choice(c, "kind", &format!("{at}kind"), &kinds);
        // On the base both commits are the base: a check comparing them is an invariant (R62).
        let compares = c["check"]
            .as_str()
            .is_some_and(|t| t.contains("AP_BASE") && t.contains("AP_HEAD"));
        if c["kind"] == "fails_on_base" && compares {
            b.refuse(&format!("{at}kind"), ("compares_commits", None, None));
        }
    }
    Some(json!(list))
}
/// A tier: exactly `runtime`, `model` and `effort`, three strings of 1 to 80 bytes.
fn tier(b: &mut Breaks, r: &Value, k: &str) -> Option<Value> {
    let t = &r[k];
    let at = format!("{k}.");
    if !b.members(t, "runtime model effort", &at) {
        return None;
    }
    for m in ["runtime", "model", "effort"] {
        let checked = t[m].as_str().filter(|v| (1..=80).contains(&v.len()));
        b.text(
            checked.ok_or_else(|| bad(&format!("{at}{m}"))),
            t.get(m),
            80,
        );
    }
    Some(t.clone())
}
/// The name of the action `ready` applies.
const NAME_READY: &str = <actions::ReadyUnit as work::Action>::NAME;
/// The id of the object of type `T` with the native key `key`, as the request holds it.
fn id<T: ObjectType>(key: &str) -> Value {
    Id::<T>::new(key).to_value()
}
/// A text member of the checked parameters.
fn text_of(p: &Value, k: &str) -> Option<String> {
    p.get(k).and_then(Value::as_str).map(str::to_owned)
}
/// A list of texts of the checked parameters.
fn texts_of(p: &Value, k: &str) -> Option<Vec<String>> {
    let list = p.get(k).and_then(Value::as_array)?;
    Some(
        (list.iter())
            .filter_map(|e| e.as_str().map(str::to_owned))
            .collect(),
    )
}
/// A list of ids of type `T` of the checked parameters, each made by `id` above.
fn ids_of<T: ObjectType>(p: &Value, k: &str) -> Option<Vec<Id<T>>> {
    let list = p.get(k).and_then(Value::as_array)?;
    let key = |e: &Value| e["native_key"].as_str().map(Id::<T>::new);
    Some(list.iter().filter_map(key).collect())
}
/// The id of type `T` of a member of the checked parameters.
fn id_member<T: ObjectType>(p: &Value, k: &str) -> Option<Id<T>> {
    p.get(k)?["native_key"].as_str().map(Id::<T>::new)
}
/// A number of the checked parameters, at most `i64::MAX` (`estimate_lines`) or among `WAVES`.
fn number_of(p: &Value, k: &str) -> Option<i64> {
    p.get(k).and_then(Value::as_i64)
}
/// A tier of the checked parameters: its `effort`, `model` and `runtime`.
fn tier_of(p: &Value, k: &str) -> Option<[String; 3]> {
    let t = p.get(k)?;
    let word = |m: &str| t[m].as_str().map(str::to_owned);
    Some([word("effort")?, word("model")?, word("runtime")?])
}
/// The acceptance checks of the checked parameters: each `check` of 1 to 600 bytes and each `kind` among the
/// choices, as `acceptance` checked them.
fn checks_of<A>(
    p: &Value,
    make: fn(values::NonemptyText, values::AcceptanceKind) -> A,
) -> Result<Option<Vec<A>>, Failure> {
    let Some(list) = p.get("acceptance").and_then(Value::as_array) else {
        return Ok(None);
    };
    let mut checks = vec![];
    for c in list {
        let check = c["check"].as_str().map(str::to_owned);
        let kind = c["kind"].as_str().and_then(values::AcceptanceKind::parse);
        let (Some(check), Some(kind)) = (check, kind) else {
            return Err(bad("acceptance"));
        };
        checks.push(make(values::NonemptyText(check), kind));
    }
    Ok(Some(checks))
}
/// A member the module requires, of the parameters `page_parameters` checked.
fn required<T>(member: Option<T>, k: &str) -> Result<T, Failure> {
    member.ok_or_else(|| bad(k))
}
/// The request of `add_unit` from the parameters `page_parameters` checked and `write` completed: each member the
/// module types took the value that check left, so this conversion refuses nothing a check let through.
fn add_action(p: &Value) -> Result<actions::AddUnit, Failure> {
    let unit = id_member(p, "unit");
    let lane = text_of(p, "lane").and_then(|t| values::UnitLane::parse(&t));
    let class = text_of(p, "class").and_then(|t| values::UnitClass::parse(&t));
    let tier = |k: &str| tier_of(p, k);
    Ok(actions::AddUnit {
        acceptance: checks_of(p, |check, kind| actions::AddUnitAcceptance { check, kind })?,
        branch: text_of(p, "branch"),
        class: required(class, "class")?,
        depends_delivered: ids_of(p, "depends_delivered"),
        depends_on: ids_of(p, "depends_on"),
        estimate_lines: number_of(p, "estimate_lines"),
        implementer: tier("implementer").map(|[effort, model, runtime]| {
            actions::AddUnitImplementer {
                effort,
                model,
                runtime,
            }
        }),
        intent: id_member(p, "intent"),
        interface: text_of(p, "interface"),
        invariants: text_of(p, "invariants"),
        kind: kind_of(p),
        lane: required(lane, "lane")?,
        not_built: text_of(p, "not_built"),
        notes: text_of(p, "notes"),
        objective: required(text_of(p, "objective"), "objective")?,
        origin: id_member(p, "origin"),
        page_digest: text_of(p, "page_digest").map(values::Sha256Hex),
        plan_digest: text_of(p, "plan_digest").map(values::Sha256Hex),
        read_first: texts_of(p, "read_first"),
        report: text_of(p, "report"),
        repository: text_of(p, "repository"),
        specs: texts_of(p, "specs"),
        unit: required(unit, "unit")?,
        r#use: text_of(p, "use"),
        verifier: tier("verifier").map(|[effort, model, runtime]| actions::AddUnitVerifier {
            effort,
            model,
            runtime,
        }),
        verifier_questions: text_of(p, "verifier_questions"),
        wave: number_of(p, "wave"),
        write_set: texts_of(p, "write_set")
            .map(|l| l.into_iter().map(values::WritePattern).collect()),
    })
}
/// The request of `amend_unit` from the parameters as `add_action` takes them.
fn amend_action(p: &Value) -> Result<actions::AmendUnit, Failure> {
    let unit = id_member(p, "unit");
    let class = text_of(p, "class").and_then(|t| values::UnitClass::parse(&t));
    let tier = |k: &str| tier_of(p, k);
    Ok(actions::AmendUnit {
        acceptance: checks_of(p, |check, kind| actions::AmendUnitAcceptance {
            check,
            kind,
        })?,
        branch: text_of(p, "branch"),
        class: p
            .get("class")
            .map(|_| required(class, "class"))
            .transpose()?,
        depends_delivered: ids_of(p, "depends_delivered"),
        depends_on: ids_of(p, "depends_on"),
        estimate_lines: number_of(p, "estimate_lines"),
        implementer: tier("implementer").map(|[effort, model, runtime]| {
            actions::AmendUnitImplementer {
                effort,
                model,
                runtime,
            }
        }),
        interface: text_of(p, "interface"),
        invariants: text_of(p, "invariants"),
        kind: kind_of(p),
        not_built: text_of(p, "not_built"),
        notes: text_of(p, "notes"),
        objective: text_of(p, "objective"),
        page_digest: values::Sha256Hex(required(text_of(p, "page_digest"), "page_digest")?),
        plan_digest: text_of(p, "plan_digest").map(values::Sha256Hex),
        read_first: texts_of(p, "read_first"),
        report: text_of(p, "report"),
        repository: text_of(p, "repository"),
        specs: texts_of(p, "specs"),
        unit: required(unit, "unit")?,
        r#use: text_of(p, "use"),
        verifier: tier("verifier").map(|[effort, model, runtime]| actions::AmendUnitVerifier {
            effort,
            model,
            runtime,
        }),
        verifier_questions: text_of(p, "verifier_questions"),
        wave: number_of(p, "wave"),
        write_set: texts_of(p, "write_set")
            .map(|l| l.into_iter().map(values::WritePattern).collect()),
    })
}
/// The kind of the checked parameters, a value of the schema's `unit_kind` (R47).
fn kind_of(p: &Value) -> Option<values::UnitKind> {
    text_of(p, "kind").and_then(|t| values::UnitKind::parse(&t))
}
/// The request of `defer_unit` or `undefer_unit` from its parameters (R50).
fn by_of(p: &Value) -> Result<(Id<objects::Request>, Id<objects::Unit>), Failure> {
    Ok((
        required(id_member(p, "by"), "by")?,
        required(id_member(p, "unit"), "unit")?,
    ))
}
fn defer_action(p: &Value) -> Result<actions::DeferUnit, Failure> {
    let (by, unit) = by_of(p)?;
    Ok(actions::DeferUnit { by, unit })
}
fn undefer_action(p: &Value) -> Result<actions::UndeferUnit, Failure> {
    let (by, unit) = by_of(p)?;
    Ok(actions::UndeferUnit { by, unit })
}
/// The request of `record_use` from its parameters (R50).
fn use_action(p: &Value) -> Result<actions::RecordUse, Failure> {
    Ok(actions::RecordUse {
        evidence: required(text_of(p, "evidence"), "evidence")?,
        unit: required(id_member(p, "unit"), "unit")?,
    })
}
/// The request of `complete_unit` from its parameters.
fn complete_action(p: &Value) -> Result<actions::CompleteUnit, Failure> {
    Ok(actions::CompleteUnit {
        evidence: required(text_of(p, "evidence"), "evidence")?,
        intent: id_member(p, "intent"),
        unit: required(id_member(p, "unit"), "unit")?,
    })
}
/// A use that begins `none:` names a reason after it (R48).
fn use_ok(t: &str) -> bool {
    t.strip_prefix("none:")
        .is_none_or(|reason| !reason.trim().is_empty())
}
/// The request of `drop_unit` from its parameters.
fn drop_action(p: &Value) -> Result<actions::DropUnit, Failure> {
    Ok(actions::DropUnit {
        reason: required(text_of(p, "reason"), "reason")?,
        unit: required(id_member(p, "unit"), "unit")?,
    })
}
/// The keys a request names that must be units of the store, each with its list's name (R16, R47).
type Dependencies = Vec<(&'static str, String)>;
/// The parameters of `add_unit` or `amend_unit` from the request, every rule but the dependencies'
/// existence checked, each member that breaks one noted in `b`; the keys of `depends_on` and then of
/// `depends_delivered`.
fn page_parameters(b: &mut Breaks, r: &Value, op: &str, key: &str) -> (Value, Dependencies) {
    let mut p = Map::from_iter([("unit".to_owned(), id::<objects::Unit>(key))]);
    let add = op == "add";
    if add {
        if let Some(lane) = b.choice(r, "lane", "lane", &["small", "objective"]) {
            p.insert("lane".into(), lane);
        }
        if r.get("intent").is_some()
            && let Some(t) = b.text(sized(&r["intent"], "intent", 512), r.get("intent"), 512)
        {
            p.insert("intent".into(), id::<objects::Intent>(t));
        }
        if r.get("origin").is_some()
            && let Some(t) = b.text(sized(&r["origin"], "origin", 512), r.get("origin"), 512)
        {
            p.insert("origin".into(), id::<objects::Request>(t));
        }
    }
    if (add || r.get("class").is_some())
        && let Some(class) = b.choice(r, "class", "class", &["plain", "contract", "effect"])
    {
        p.insert("class".into(), class);
    }
    for (k, max) in TEXTS {
        let bound = if k == "branch" { BRANCH_BYTES } else { max };
        let checked = bounded(r, k, max, add && k == "objective");
        if let Some(t) = b.text(checked, r.get(k), bound).flatten() {
            p.insert(k.into(), json!(t));
        }
    }
    let form = |k: &str, ok: fn(&str) -> bool| {
        let t = p.get(k).map(|v| v.as_str().unwrap_or_default());
        t.is_some_and(|t| !ok(t)).then(|| bad(k))
    };
    for (k, ok, bound) in [
        ("repository", repository_ok as fn(&str) -> bool, 200),
        ("branch", new_branch_ok, BRANCH_BYTES),
    ] {
        if let Some(f) = form(k, ok) {
            b.text::<()>(Err(f), r.get(k), bound);
        }
    }
    let lists: [List; 3] = [
        ("write_set", 60, 200, |e| write_set_pattern(e).grammar),
        ("read_first", 40, 300, read_first_ok),
        ("specs", 20, 300, spec_ok),
    ];
    for (k, max, bytes, ok) in lists {
        if r.get(k).is_some()
            && let Some(list) = entries(b, r, k, max, bytes, ok)
        {
            p.insert(k.into(), list);
        }
    }
    if r.get("acceptance").is_some()
        && let Some(list) = acceptance(b, r)
    {
        p.insert("acceptance".into(), list);
    }
    for k in ["implementer", "verifier"] {
        if r.get(k).is_some()
            && let Some(t) = tier(b, r, k)
        {
            p.insert(k.into(), t);
        }
    }
    if let Some(n) = r.get("estimate_lines") {
        let n = n.as_u64().filter(|n| *n <= i64::MAX as u64);
        if let Some(n) = b.take(n.ok_or_else(|| bad("estimate_lines")), FORM) {
            p.insert("estimate_lines".into(), json!(n));
        }
    }
    if let Some(n) = r.get("wave") {
        let n = n.as_u64().filter(|n| WAVES.contains(n));
        if let Some(n) = b.take(n.ok_or_else(|| bad("wave")), FORM) {
            p.insert("wave".into(), json!(n));
        }
    }
    let mut depends = vec![];
    if r.get("depends_on").is_some() {
        keys(b, r, "depends_on", &mut p, &mut depends);
    }
    // The kind, the use and the units delivered before the start (R47, R48).
    if let Some(v) = r.get("kind") {
        let kind = v.as_str().filter(|t| values::UnitKind::parse(t).is_some());
        if let Some(t) = b.take(kind.ok_or_else(|| bad("kind")), choice_rule(Some(v))) {
            p.insert("kind".into(), json!(t));
        }
    }
    if r.get("use").is_some() || (add && r["lane"] == "objective") {
        let checked = sized(&r["use"], "use", USE_BYTES);
        let checked = checked.and_then(|t| use_ok(t).then_some(t).ok_or_else(|| bad("use")));
        if let Some(t) = b.text(checked, r.get("use"), USE_BYTES) {
            p.insert("use".into(), json!(t));
        }
    }
    if r.get("depends_delivered").is_some() {
        keys(b, r, "depends_delivered", &mut p, &mut depends);
    }
    (p.into(), depends)
}
/// Whether the member `k` of the structure of the plan has another value in `page` than in `stored` (R52):
/// `depends_on` as its keys in order, another member as its text, byte for byte.
fn differs(k: &str, page: &Value, stored: &Value) -> bool {
    let keys = |u: &Value| -> Vec<Option<String>> {
        let l = u[k].as_array().into_iter().flatten();
        l.map(|d| d["native_key"].as_str().map(str::to_owned))
            .collect()
    };
    match k {
        "depends_on" => keys(page) != keys(stored),
        _ => page[k] != stored[k],
    }
}
/// A list `k` of at most 20 keys of units, each of 1 to 512 bytes (R16, R47): their ids into `p`, the keys
/// into `depends` with the list's name.
fn keys(
    b: &mut Breaks,
    r: &Value,
    k: &'static str,
    p: &mut Map<String, Value>,
    depends: &mut Dependencies,
) {
    let Some(list) = b.list(r, k, 20) else {
        return;
    };
    let mut ids = vec![];
    for (i, d) in list.iter().enumerate() {
        let field = format!("{k}.{i}");
        if let Some(d) = b.text(sized(d, &field, 512), Some(d), 512) {
            depends.push((k, d.to_owned()));
            ids.push(id::<objects::Unit>(d));
        }
    }
    p.insert(k.into(), json!(ids));
}
/// The size of the action request as it is sent (R8): the request of the op `op` for the checked parameters `p`.
fn page_size(call: &work::Call, op: &str, p: &Value) -> Result<(), Failure> {
    let size = match op {
        "add" => store::request_bytes(call, &add_action(p)?),
        "amend" => store::request_bytes(call, &amend_action(p)?),
        "drop" => store::request_bytes(call, &drop_action(p)?),
        "defer" => store::request_bytes(call, &defer_action(p)?),
        "undefer" => store::request_bytes(call, &undefer_action(p)?),
        "used" => store::request_bytes(call, &use_action(p)?),
        "done" => store::request_bytes(call, &complete_action(p)?),
        _ => {
            let unit = id_member(p, "unit");
            let ready = actions::ReadyUnit {
                intent: None,
                page_digest: None,
                unit: required(unit, "unit")?,
            };
            store::request_bytes(call, &ready)
        }
    };
    match size > PAGE_LIMIT {
        true => Err(fail(
            "page_too_large",
            "page",
            json!({"bytes": size, "limit": PAGE_LIMIT}),
        )),
        false => Ok(()),
    }
}
/// The top-level subsystems counted by the non-blocking scope advisory (R64).
const SCOPE_SUBSYSTEMS: [&str; 6] = ["crates/", "scripts/", "content/", "host/", "deploy/", "ci/"];
const SCOPE_SUBSYSTEM_THRESHOLD: usize = 3;
const SCOPE_SOURCE_FILE_THRESHOLD: usize = 12;

/// True when a write-set path matches a test exclusion (`tests/**`, `**/tests/**`, `test_*`, `*_test.*`).
fn is_test_path(path: &str) -> bool {
    let mut last = "";
    for part in path.split('/') {
        if part == "tests" {
            return true;
        }
        last = part;
    }
    last.starts_with("test_") || last.contains("_test.")
}

/// Non-blocking scope advisory for `add`/`amend` (R64): emitted when the unit's write set spans
/// at least 3 of the 6 top-level subsystems or at least 12 distinct non-test source entries.
fn scope_advisory(page: &Value) -> Option<Value> {
    let mut subsystems = BTreeSet::new();
    let mut source_files = BTreeSet::new();
    for raw in patterns(page.get("write_set")) {
        let path = match write_set_pattern(raw).reading {
            Reading::Exact(p) | Reading::Below(p) => p,
        };
        for prefix in SCOPE_SUBSYSTEMS {
            let root = prefix.trim_end_matches('/');
            if path == root || path.starts_with(prefix) {
                subsystems.insert(prefix);
                break;
            }
        }
        if !is_test_path(path) {
            source_files.insert(path);
        }
    }
    if subsystems.len() >= SCOPE_SUBSYSTEM_THRESHOLD
        || source_files.len() >= SCOPE_SOURCE_FILE_THRESHOLD
    {
        Some(json!({
            "code": "multi_subsystem_scope_advisory",
            "subsystems": subsystems.len(),
            "source_files": source_files.len(),
        }))
    } else {
        None
    }
}

/// The page budget (R64): `page_over_budget` (field `page`) when the bytes of `objective`, `use`, `interface`,
/// `invariants` and the acceptance checks' text together pass `BUDGET_BYTES`, the checks pass `BUDGET_CHECKS`
/// or `estimate_lines` passes `BUDGET_LINES`; `detail` names each limit passed, in that order, with its value.
fn page_over_budget(page: &Value) -> Result<(), Failure> {
    let text = |v: &Value| v.as_str().map_or(0, str::len);
    let checks = page["acceptance"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let bytes = ["objective", "use", "interface", "invariants"]
        .iter()
        .map(|k| text(&page[*k]))
        .chain(checks.iter().map(|c| text(&c["check"])))
        .sum::<usize>();
    let lines = page["estimate_lines"].as_u64().unwrap_or(0);
    let mut passed = vec![];
    if bytes > BUDGET_BYTES {
        passed.push(json!({"name": "contract_bytes", "limit": BUDGET_BYTES, "value": bytes}));
    }
    if checks.len() > BUDGET_CHECKS {
        passed.push(
            json!({"name": "acceptance_checks", "limit": BUDGET_CHECKS, "value": checks.len()}),
        );
    }
    if lines > BUDGET_LINES {
        passed.push(json!({"name": "estimate_lines", "limit": BUDGET_LINES, "value": lines}));
    }
    match passed.is_empty() {
        true => Ok(()),
        false => Err(fail("page_over_budget", "page", json!({"passed": passed}))),
    }
}
/// The engine gives the role of `ONT_ROLE` to a request that carries none (R4).
pub(crate) fn lead_in_environment(s: &impl System) -> bool {
    s.environment()
        .iter()
        .any(|(k, v)| k == "ONT_ROLE" && v == "lead")
}
/// The members each writing op admits besides `request_id`, `agent` and `session`.
fn members(op: &str) -> String {
    match op {
        "add" => format!("unit lane intent origin {PAGE}"),
        "amend" => format!("unit {PAGE}"),
        "ready" => "unit".into(),
        "defer" | "undefer" => "unit by".into(),
        "used" | "done" => "unit evidence".into(),
        _ => "unit reason".into(),
    }
}
/// A writing op (R2 to R28); `fields` every member that breaks a rule of R2 to R16 (R37).
fn write(
    s: &mut impl System,
    (store, claim): (Option<&str>, &str),
    op: &str,
    r: &Value,
    after: &mut Option<String>,
    fields: &mut Option<Value>,
) -> Result<Value, Failure> {
    if !r.is_object() {
        return Err(bad("stdin"));
    }
    let mut b = Breaks::default();
    if op == "amend" {
        for k in ["lane", "intent", "origin"] {
            if r.get(k).is_some() {
                b.refuse(k, ("not_admitted", None, None));
            }
        }
    }
    b.members(r, &format!("request_id agent session {}", members(op)), "");
    let rid = b.text(shaped(r, "request_id", 44, "._-"), r.get("request_id"), 44);
    let agent = b.text(shaped(r, "agent", 64, "._:-"), r.get("agent"), 64);
    let session = b.text(shaped(r, "session", 64, "._:-"), r.get("session"), 64);
    let key = match op {
        "add" => b.text(new_key(r), r.get("unit"), 59),
        _ => b.text(sized(&r["unit"], "unit", 512), r.get("unit"), 512),
    };
    let key = key.unwrap_or_default();
    let (mut p, depends) = match op {
        "add" | "amend" => page_parameters(&mut b, r, op, key),
        "drop" => {
            let reason = bounded(r, "reason", 600, true);
            let reason = b.text(reason, r.get("reason"), 600).flatten();
            let reason = reason.unwrap_or_default();
            (
                json!({"unit": id::<objects::Unit>(key), "reason": reason}),
                vec![],
            )
        }
        "defer" | "undefer" => {
            let by = b.text(sized(&r["by"], "by", 512), r.get("by"), 512);
            let by = id::<objects::Request>(by.unwrap_or_default());
            (json!({"unit": id::<objects::Unit>(key), "by": by}), vec![])
        }
        "used" | "done" => {
            let evidence = sized(&r["evidence"], "evidence", EVIDENCE_BYTES);
            let evidence = b.text(evidence, r.get("evidence"), EVIDENCE_BYTES);
            let evidence = evidence.unwrap_or_default();
            (
                json!({"unit": id::<objects::Unit>(key), "evidence": evidence}),
                vec![],
            )
        }
        _ => (json!({"unit": id::<objects::Unit>(key)}), vec![]),
    };
    if let Some((first, all)) = b.refusal() {
        *fields = Some(all);
        return Err(first);
    }
    let actor = Actor {
        agent: agent.unwrap_or_default(),
        session: session.unwrap_or_default(),
        role: claim,
    };
    let rid = format!("{}-{op}", rid.unwrap_or_default());
    let call = actor.call(rid.clone());
    match op {
        "add" => p["page_digest"] = json!(render::page_digest(key, &p)),
        "amend" => p["page_digest"] = json!("0".repeat(64)),
        _ => {}
    }
    page_size(&call, op, &p)?;
    if op == "add" {
        page_over_budget(&p)?;
    }
    // The digest of the unit's block of the plan, added after the size is measured (R52).
    if op == "add" {
        p["plan_digest"] = json!(render::plan_digest(key, &p));
    }
    if lead_in_environment(s) {
        return Err(error("role_in_environment", "ONT_ROLE"));
    }
    if op == "ready" {
        return ready(s, store, &actor, rid, key, after);
    }
    if op == "add" {
        plain_writes_protected(p["class"].as_str(), &patterns(p.get("write_set")))?;
        plain_of_high_kind(p["class"].as_str(), p["kind"].as_str())?;
    }
    // `amend`, `drop`, `defer`, `undefer`, `used` and `done` of a unit the store does not have:
    // the actions would answer another refusal.
    let mut revision = None;
    // The unit as the op leaves it, for the routing map's tests (`specs/ap/routing.md` R3).
    let mut routed = p.clone();
    if op != "add" {
        let Some((read, stored)) = at(store::head_of::<objects::Unit>(s, store, key), "unit")?
        else {
            return Err(error("unknown_unit", "unit"));
        };
        revision = Some(read);
        if op == "amend" || op == "drop" {
            lease_admits(s, store, &stored, actor.session)?;
        }
        if op == "done" && stored["lane"] == "objective" && !stored["intent"].is_null() {
            p["intent"] = stored["intent"].clone();
        }
        // The class and the write set the unit would have: the request's where it gives them (R39).
        if op == "amend" && (r.get("class").is_some() || r.get("write_set").is_some()) {
            let class = p.get("class").unwrap_or(&stored["class"]);
            let set = p.get("write_set").or(stored.get("write_set"));
            plain_writes_protected(class.as_str(), &patterns(set))?;
        }
        if op == "amend"
            && ["class", "kind", "write_set"]
                .iter()
                .any(|k| r.get(k).is_some())
        {
            let class = p.get("class").unwrap_or(&stored["class"]);
            let kind = p.get("kind").unwrap_or(&stored["kind"]);
            plain_of_high_kind(class.as_str(), kind.as_str())?;
        }
        if op == "amend" {
            // The page as the amendment leaves it: the unit as read, the request's members in their places.
            let mut page = stored.clone();
            for (k, v) in p.as_object().into_iter().flatten() {
                page[k] = v.clone();
            }
            p["page_digest"] = json!(render::page_digest(key, &page));
            page_size(&call, op, &p)?;
            // The budget only when the request gives a member of it: a unit stored over it before R64 keeps
            // its bookkeeping amendments.
            if BUDGET_MEMBERS.iter().any(|k| r.get(k).is_some()) {
                page_over_budget(&page)?;
            }
            // The structure of the block as the amendment leaves it, when the request gives a member of it
            // with another value than the stored one; else the stored digest itself, or none, and a unit
            // without one keeps the rule without one (R52).
            if PLAN_FIELDS
                .iter()
                .any(|k| p.get(k).is_some() && differs(k, &page, &stored))
            {
                p["plan_digest"] = json!(render::plan_digest(key, &page));
            } else if let Some(d) = stored["plan_digest"].as_str() {
                p["plan_digest"] = json!(d);
            }
            routed = page;
        }
    }
    for (list, d) in &depends {
        if at(store::get_of::<objects::Unit>(s, store, d), list)?.is_none() {
            return Err(fail("unknown_dependency", list, json!(d)));
        }
    }
    // After the other checks and before the apply: the tiers against the routing map (`specs/ap/routing.md` R3).
    if op == "add" || op == "amend" {
        super::routing::check_unit(s, store, &routed)?;
    }
    let applied = match op {
        "add" => (add_action(&p)).and_then(|a| store::apply_action(s, store, &call, &a)),
        "amend" => {
            let expected = vec![(id::<objects::Unit>(key), revision.unwrap_or_default())];
            let call = work::Call { expected, ..call };
            (amend_action(&p)).and_then(|a| store::apply_action(s, store, &call, &a))
        }
        "defer" => (defer_action(&p)).and_then(|a| store::apply_action(s, store, &call, &a)),
        "undefer" => (undefer_action(&p)).and_then(|a| store::apply_action(s, store, &call, &a)),
        "used" => (use_action(&p)).and_then(|a| store::apply_action(s, store, &call, &a)),
        "done" => (complete_action(&p)).and_then(|a| store::apply_action(s, store, &call, &a)),
        _ => (drop_action(&p)).and_then(|a| store::apply_action(s, store, &call, &a)),
    };
    let applied = match at(applied, op) {
        Err(f) if op == "add" && store::code(&f) == "revision_conflict" => {
            return Err(fail("unit_exists", "unit", f.detail));
        }
        other => other?,
    };
    *after = Some(op.to_owned());
    let back = read_back(s, store, key)?;
    if ["defer", "undefer", "used", "done"].contains(&op) {
        // The deferral, completion and use answer the unit, the outcome and the state as read back (R50).
        return Ok(json!({"unit": key, "outcome": applied.outcome, "state": back["state"]}));
    }
    let mut answer = json!({"unit": key, "outcome": applied.outcome, "state": back["state"],
        "amended_at": back["amended_at"]});
    if op == "amend" {
        // True when the unit needs a page review (a contract or effect without a repository) and none
        // accepted names the digest read back (R17).
        let outdated = (back["class"] == "contract" || back["class"] == "effect")
            && back["repository"].as_str().is_none_or(str::is_empty)
            && !accepted_page(s, store, key, &render::page_digest(key, &back))?;
        answer["page_review_outdated"] = json!(outdated);
    }
    if (op == "add" || op == "amend")
        && let Some(advisory) = scope_advisory(&back)
    {
        answer["advisories"] = json!([advisory]);
    }
    Ok(answer)
}
fn read_back(s: &mut impl System, store: Option<&str>, key: &str) -> Result<Value, Failure> {
    let back = at(store::get_of::<objects::Unit>(s, store, key), "unit")?;
    back.ok_or_else(|| error("store_answer_unreadable", "unit"))
}
/// R67: `amend`, `ready` and `drop` of a unit whose wave has a lease ahead admit only the session that holds
/// it; `not_the_lead` names the holder. Without a lease ahead nothing is checked.
fn lease_admits(
    s: &mut impl System,
    store: Option<&str>,
    u: &Value,
    session: &str,
) -> Result<(), Failure> {
    match super::drive::wave_lease_holder(s, store, u)? {
        Some(holder) if holder != session => Err(fail("not_the_lead", "session", json!(holder))),
        _ => Ok(()),
    }
}
/// `ready` (R20 to R28): the unit read once, its page review, its checks on the base, the apply.
fn ready(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor,
    rid: String,
    key: &str,
    after: &mut Option<String>,
) -> Result<Value, Failure> {
    let read = at(store::head_of::<objects::Unit>(s, store, key), "unit")?;
    let (revision, u) = read.ok_or_else(|| error("unknown_unit", "unit"))?;
    lease_admits(s, store, &u, actor.session)?;
    // The digest goes with every unit, so that the store names its first failed criterion (R21).
    let digest = render::page_digest(key, &u);
    let (mut base, mut checks) = (Value::Null, vec![]);
    if u["state"] == "draft" {
        write_set_judged(s, &u)?;
        // The digest the unit stores is the page's as `add` or `amend` left it (R44).
        if let Some(stored) = u["page_digest"].as_str()
            && stored != digest
        {
            let detail = json!({"digest": digest, "stored": stored});
            return Err(fail("page_digest_differs", "unit", detail));
        }
        design_reviewed(s, store, &u, true)?;
        objective_use_present(&u)?;
        // Only a unit without a repository, whose page is the whole change, needs a page review (R21).
        if (u["class"] == "contract" || u["class"] == "effect")
            && u["repository"].as_str().is_none_or(str::is_empty)
            && !accepted_page(s, store, key, &digest)?
        {
            return Err(fail("page_not_reviewed", "unit", json!({"digest": digest})));
        }
        // The routing map's tests and schema qualification, before the acceptance checks run on the base (`specs/ap/routing.md` R7, R16).
        super::routing::check_ready(s, store, &u)?;
        (base, checks) = on_base(s, store, &u)?;
    }
    let action = ready_action(key, &u, digest)?;
    let call = work::Call {
        expected: vec![(id::<objects::Unit>(key), revision)],
        ..actor.call(rid)
    };
    let applied = at(store::apply_action(s, store, &call, &action), "ready")?;
    *after = Some("ready".into());
    let back = read_back(s, store, key)?;
    Ok(
        json!({"unit": key, "outcome": applied.outcome, "state": back["state"], "base": base,
        "checks": checks}),
    )
}
/// The action `ready` applies to the unit `key` read as `u`, with the page digest `digest` computed from
/// that read (R20). The intent is copied from the unit's head, which the store may have written unreadable:
/// the form ends here, nothing applied.
fn ready_action(key: &str, u: &Value, digest: String) -> Result<actions::ReadyUnit, Failure> {
    let intent = match u["lane"] == "objective" {
        true => store::id_of::<objects::Intent>(&u["intent"], NAME_READY)?,
        false => None,
    };
    Ok(actions::ReadyUnit {
        intent,
        page_digest: Some(values::Sha256Hex(digest)),
        unit: Id::new(key),
    })
}
/// The checks of `ready` that read only the page, the store and the policy, for the Lead's look at a
/// draft unit (R56, `specs/ap/unit-review.md` R28): R53 for the lane `objective`, the tiers of R51, then ONE
/// validate of `ready_unit` with the parameters `ready` applies, as `actor` with `rid`, `expected` the
/// unit at `revision`. A failed criterion other than `page_not_reviewed` refuses the look with the first
/// in the store's order (field `unit`, `detail` `{"failed"}` with every such code); `page_not_reviewed`
/// alone passes. A refusal of the validate itself is passed on (R5, field `ready`).
pub(super) fn program_first(
    s: &mut impl System,
    store: Option<&str>,
    (actor, rid): (&Actor, String),
    (key, u, revision): (&str, &Value, String),
) -> Result<(), Failure> {
    design_reviewed(s, store, u, false)?;
    objective_use_present(u)?;
    super::routing::check_ready(s, store, u)?;
    let action = ready_action(key, u, render::page_digest(key, u))?;
    let call = work::Call {
        expected: vec![(id::<objects::Unit>(key), revision)],
        ..actor.call(rid)
    };
    let v = at(store::validate_action(s, store, &call, &action), "ready")?;
    let failed = match v["result"]["valid"].as_bool() {
        Some(true) => return Ok(()),
        Some(false) => v["result"]["criteria"].as_array(),
        None => None,
    };
    let failed: Vec<&str> = failed
        .into_iter()
        .flatten()
        .filter(|c| c["passed"] == false)
        .filter_map(|c| c["code"].as_str())
        .collect();
    if failed.is_empty() {
        return Err(error("store_answer_unreadable", "ready"));
    }
    let blocking: Vec<&str> = failed
        .into_iter()
        .filter(|c| *c != "page_not_reviewed")
        .collect();
    let Some(first) = blocking.first() else {
        return Ok(());
    };
    // A code of the schema's `ready_unit` is the refusal's own; another one the store names is passed
    // on as the store's (R5), so that its code is still the first failed criterion.
    match READY_CRITERIA.into_iter().find(|c| c == first) {
        Some(code) => Err(fail(code, "unit", json!({"failed": blocking}))),
        None => {
            let detail = json!({"status": "refused", "code": "submission_criteria",
                "failed": blocking});
            Err(fail(store::REFUSED, "unit", detail))
        }
    }
}
/// The submission criteria of the store's `ready_unit` (`ontology/work.schema.json`), in its order.
const READY_CRITERIA: [&str; 12] = [
    "unit_not_draft",
    "write_set_missing",
    "acceptance_missing",
    "tiers_missing",
    "dependency_dropped",
    "intent_not_open_for_units",
    "intent_differs",
    "intent_parameter_required",
    "page_digest_differs",
    "page_not_reviewed",
    "deferred",
    "objective_use_required",
];
/// FX-6: an objective-lane unit must store a non-blank `use` (or `none:<non-blank reason>`) before
/// becoming ready, even if written directly through `ont` bypassing `ap` write-time validation.
fn objective_use_present(u: &Value) -> Result<(), Failure> {
    if u["lane"] != "objective" {
        return Ok(());
    }
    let ok = u["use"]
        .as_str()
        .is_some_and(|t| !t.trim().is_empty() && use_ok(t.trim()));
    if ok {
        Ok(())
    } else {
        Err(fail(
            "objective_use_required",
            "unit",
            json!({"failed": ["objective_use_required"]}),
        ))
    }
}
/// A draft unit of the lane `objective`: its `specs` hold a string (`specs_missing`); a unit whose `wave_ref` names a
/// wave that names a design record has that record, or its section under the wave's heading, read now with the
/// wave's digest as the digest of all of it or of a non-empty prefix of it; any other unit's intent, when it exists in
/// the store, names a design record (`design_missing`), and the record's bytes as read now, or a non-empty prefix of
/// them, have the digest the intent's last accepting plan review marked; else `design_not_reviewed` (R53). With
/// `fetch_first` (`ready`), a record named by a repository path is read after a fetch of that repository's clone, so
/// that `origin/main` is the remote's; a fetch that fails leaves the clone as it was and the record is read from it.
fn design_reviewed(
    s: &mut impl System,
    store: Option<&str>,
    u: &Value,
    fetch_first: bool,
) -> Result<(), Failure> {
    if u["lane"] != "objective" {
        return Ok(());
    }
    let specs = u["specs"].as_array();
    if !specs.is_some_and(|a| a.iter().any(Value::is_string)) {
        return Err(fail("specs_missing", "specs", Value::Null));
    }
    if let Some(key) = u["wave_ref"]["native_key"].as_str() {
        let wave = at(store::get_of::<objects::Wave>(s, store, key), "wave")?;
        let named = |w: &Value, m: &str| w[m].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
        if let Some(w) = wave
            && let (Some(path), Some(digest)) =
                (named(&w, "design_path"), named(&w, "design_digest"))
        {
            let heading = named(&w, "design_heading").unwrap_or_default();
            fetched(s, &path, fetch_first);
            let reviewed = design_prefix_in(s, &path).is_ok_and(|(now, _)| {
                reviewed_prefix(now.as_bytes(), &digest)
                    || design_section(&now, &heading)
                        .and_then(|part| now.get(part))
                        .is_some_and(|part| reviewed_prefix(part.as_bytes(), &digest))
            });
            return if reviewed {
                Ok(())
            } else {
                Err(fail(
                    "design_not_reviewed",
                    "unit",
                    json!({"design": path, "reviewed": digest, "wave": key}),
                ))
            };
        }
    }
    let Some(intent) = u["intent"]["native_key"].as_str() else {
        return Ok(());
    };
    let read = at(store::get_of::<objects::Intent>(s, store, intent), "intent")?;
    let Some(read) = read else {
        return Ok(());
    };
    let path = match read["design"].as_str() {
        Some(path) if !path.is_empty() => path,
        _ => return Err(fail("design_missing", "unit", json!({"intent": intent}))),
    };
    let reviewed = read["plan_design"].as_str();
    fetched(s, path, fetch_first);
    let read_now = design_prefix_in(s, path).ok();
    match (read_now, reviewed) {
        (Some((now, _)), Some(reviewed)) if reviewed_prefix(now.as_bytes(), reviewed) => Ok(()),
        _ => Err(fail(
            "design_not_reviewed",
            "unit",
            json!({"design": path, "reviewed": reviewed}),
        )),
    }
}
/// With `fetch_first`, one fetch of the clone of the repository a record named by a repository path is in; a fetch
/// that fails, or a repository with no clone, leaves everything as it was (R53).
fn fetched(s: &mut impl System, path: &str, fetch_first: bool) {
    if fetch_first
        && !path.starts_with('/')
        && let Some((repo, _)) = path.split_once(':')
        && let Ok(clone) = clone_of(s, repo)
    {
        drop(fetch(s, &clone));
    }
}
/// The section of `text` under `heading` (R53, `specs/ap/unit-review.md` R26): from the first line, outside fenced
/// code, that is a Markdown heading (1 to 6 `#` and then a space, a tab or the line's end) whose title, trimmed, is
/// `heading` without its leading `#`s, trimmed, up to the next heading of the same or a higher level outside fenced
/// code (a line whose start, after spaces, is three backticks or three tildes opens or closes one), else to the end.
/// None when no line is that heading or `heading` has no title; else the section's bytes as a range of `text`.
pub(super) fn design_section(text: &str, heading: &str) -> Option<std::ops::Range<usize>> {
    let want = heading.trim().trim_start_matches('#').trim();
    if want.is_empty() {
        return None;
    }
    let level = |line: &str| {
        let hashes = line.bytes().take_while(|b| *b == b'#').count();
        let rest = &line[hashes..];
        let spaced = rest.is_empty() || rest.starts_with([' ', '\t']);
        ((1..=6).contains(&hashes) && spaced).then(|| (hashes, rest.trim().to_owned()))
    };
    let (mut fence, mut start, mut offset) = (false, None, 0);
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        let opened = bare.trim_start();
        if opened.starts_with("```") || opened.starts_with("~~~") {
            fence = !fence;
        } else if !fence && let Some((n, title)) = level(bare) {
            match start {
                Some((from, at_level)) if n <= at_level => return Some(from..offset),
                None if title == want => start = Some((offset, n)),
                _ => {}
            }
        }
        offset += line.len();
    }
    start.map(|(from, _)| from..text.len())
}
/// Whether `reviewed`, a SHA-256 in lower-case hex, is the digest of the first n bytes of `record` for some n
/// from 1 to its length (R53): a record whose text a plan look accepted stays reviewed when text is appended to it.
/// The record is hashed once, byte by byte, and a copy of the running state is finished at every length; the empty
/// prefix never counts.
fn reviewed_prefix(record: &[u8], reviewed: &str) -> bool {
    use sha2::{Digest, Sha256};
    let hex = reviewed.as_bytes();
    if hex.len() != 64 {
        return false;
    }
    let mut want = [0u8; 32];
    for (i, pair) in hex.chunks(2).enumerate() {
        let nibble = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        };
        match (nibble(pair[0]), nibble(pair[1])) {
            (Some(h), Some(l)) => want[i] = (h << 4) | l,
            _ => return false,
        }
    }
    let mut running = Sha256::new();
    record.iter().any(|b| {
        running.update([*b]);
        running.clone().finalize().as_slice() == want
    })
}
/// Read a design record from either an absolute host path (`/...`) or a repo-relative Git spec
/// (`<owner>/<repo>:<path>` or `<owner>/<repo>:<path>@<sha>`): all of it, at most 60,000 bytes, else `too_large`
/// (`specs/ap/unit-review.md` R26).
pub(super) fn design_record_in(s: &mut impl System, path: &str) -> Result<String, &'static str> {
    design_text_in(s, path, DESIGN_BYTES, true).map(|(text, _)| text)
}
/// The first bytes of a design record named as `design_record_in` names it, at most 1 MiB, and whether more bytes
/// follow (R53): a longer record is never `too_large`; its text is cut at the bound, back to a character boundary.
pub(super) fn design_prefix_in(
    s: &mut impl System,
    path: &str,
) -> Result<(String, bool), &'static str> {
    design_text_in(s, path, PREFIX_BYTES, false)
}
fn design_text_in(
    s: &mut impl System,
    path: &str,
    bound: u64,
    whole: bool,
) -> Result<(String, bool), &'static str> {
    if path.starts_with('/') {
        return design_file(path, bound, whole);
    }
    let Some((repo, rest)) = path.split_once(':') else {
        return Err("unreadable");
    };
    let (rel_path, rev) = match rest.rsplit_once('@') {
        Some((p, sha))
            if (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            (p, sha)
        }
        _ => (rest, "origin/main"),
    };
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.split('/').any(|c| c == ".." || c.is_empty())
    {
        return Err("unreadable");
    }
    let clone = clone_of(s, repo).map_err(|_| "absent")?;
    let spec = format!("{rev}:{rel_path}");
    let mut out = crate::review::git(s, &clone, &["show", &spec]).map_err(|_| "absent")?;
    let capped = out.len() as u64 > bound;
    if capped {
        if whole {
            return Err("too_large");
        }
        let mut cut = usize::try_from(bound).unwrap_or(usize::MAX);
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    Ok((out, capped))
}
/// The design record at `path` (R53, `specs/ap/unit-review.md` R26): a regular file, a link as its last component
/// not followed, valid UTF-8; else the word of what it is: `absent`, `not_a_file`, `too_large`, `not_utf8` or
/// `unreadable`. At most `bound + 1` bytes are read: with `whole` a longer file is `too_large`; without, its first
/// `bound` bytes are kept, an incomplete character at the cut dropped, and the answer says that more bytes follow.
/// It is only read.
fn design_file(path: &str, bound: u64, whole: bool) -> Result<(String, bool), &'static str> {
    use rustix::fs::{Mode, OFlags};
    use std::io::ErrorKind;
    let meta = std::fs::symlink_metadata(path).map_err(|e| match e.kind() {
        ErrorKind::NotFound => "absent",
        _ => "unreadable",
    })?;
    if !meta.file_type().is_file() {
        return Err("not_a_file");
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = rustix::fs::open(path, flags, Mode::empty()).map_err(|e| match e {
        rustix::io::Errno::NOENT => "absent",
        rustix::io::Errno::LOOP => "not_a_file",
        _ => "unreadable",
    })?;
    let file = std::fs::File::from(fd);
    let meta = file.metadata().map_err(|_| "unreadable")?;
    if !meta.file_type().is_file() {
        return Err("not_a_file");
    }
    let mut bytes = vec![];
    let read = file.take(bound + 1).read_to_end(&mut bytes);
    read.map_err(|_| "unreadable")?;
    let capped = bytes.len() as u64 > bound;
    if capped {
        if whole {
            return Err("too_large");
        }
        bytes.truncate(usize::try_from(bound).unwrap_or(usize::MAX));
    }
    match String::from_utf8(bytes) {
        Ok(text) => Ok((text, capped)),
        // A character cut by the bound is no fault of the record: the text ends before it.
        Err(e) if capped && e.utf8_error().error_len().is_none() => {
            let valid = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes)
                .map(|text| (text, true))
                .map_err(|_| "not_utf8")
        }
        Err(_) => Err("not_utf8"),
    }
}
/// Some review of kind `page` of the unit, closed `accept`, names `digest` as its head, whenever it
/// started (R17, R21).
fn accepted_page(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    digest: &str,
) -> Result<bool, Failure> {
    let keys = at(
        store::view_keys(s, store, "reviews_of_unit", json!({"unit": key})),
        "reviews",
    )?;
    for k in keys {
        let review = at(store::get_of::<objects::Review>(s, store, &k), "reviews")?;
        let Some(v) = review else { continue };
        if v["kind"] == "page"
            && v["status"] == "closed"
            && v["verdict"] == "accept"
            && v["head"] == digest
        {
            return Ok(true);
        }
    }
    Ok(false)
}
fn invalid(member: &str, why: &str) -> Failure {
    fail("policy_invalid", "policy", json!(format!("{member} {why}")))
}
/// The repositories the regroup renamed, each old name with its new one (R55).
const RENAMED: [(&str, &str); 2] = [
    (
        "park-kyungchan/agent-platform",
        "park-kyungchan/lifecycle-platform",
    ),
    (
        "park-kyungchan/education-platform",
        "park-kyungchan/academy-platform",
    ),
];
/// The current name of `repository` (R55): an old name of the regroup reads as its new one, any other
/// name as itself.
pub fn current_name(repository: &str) -> &str {
    let renamed = RENAMED.iter().find(|(old, _)| *old == repository);
    renamed.map_or(repository, |(_, new)| new)
}
/// Whether two names name the same repository (R55): equal once each reads as its current name.
pub fn same_repository(a: &str, b: &str) -> bool {
    current_name(a) == current_name(b)
}
/// The member of `map` (the policy's `repositories` or `units.github.stage_tokens`) that names
/// `repository` (R55): the member of exactly that name, else the first one that names the same
/// repository; with the member's own name.
pub fn member_of<'a>(
    map: &'a Map<String, Value>,
    repository: &str,
) -> Option<(&'a str, &'a Value)> {
    if let Some((k, v)) = map.get_key_value(repository) {
        return Some((k.as_str(), v));
    }
    let mut same = map.iter().filter(|(k, _)| same_repository(k, repository));
    same.next().map(|(k, v)| (k.as_str(), v))
}
/// The clone of `repository` named by the host's policy file (R22), an old name of the regroup read as
/// its new one (R55).
pub fn clone_of(s: &impl System, repository: &str) -> Result<String, Failure> {
    let unmapped = || error("repository_not_mapped", "repository");
    let file = s.policy_file().ok_or_else(unmapped)?;
    let Some(path) = file.to_str() else {
        let missing =
            std::fs::metadata(&file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        return Err(if missing {
            unmapped()
        } else {
            invalid("file", "path is not valid UTF-8")
        });
    };
    let bytes = match s.read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(unmapped()),
        Err(_) => return Err(invalid("file", "is unreadable")),
    };
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| invalid("file", "is not JSON"))?;
    let v = v
        .as_object()
        .ok_or_else(|| invalid("file", "is not one JSON object"))?;
    let Some(all) = v.get("repositories") else {
        return Err(unmapped());
    };
    let all = all
        .as_object()
        .ok_or_else(|| invalid("repositories", "is not an object"))?;
    let Some((named, entry)) = member_of(all, repository) else {
        return Err(unmapped());
    };
    let member = format!("repositories.{named}");
    let entry = entry
        .as_object()
        .ok_or_else(|| invalid(&member, "is not an object"))?;
    let Some(clone) = entry.get("clone") else {
        return Err(unmapped());
    };
    let absolute = |p: &&str| {
        Path::new(p).is_absolute() && !p.contains('\0') && !p.split('/').any(|c| c == "..")
    };
    let clone = clone.as_str().filter(absolute);
    let clone =
        clone.ok_or_else(|| invalid(&format!("{member}.clone"), "is not an absolute path"))?;
    Ok(clone.to_owned())
}
/// A new temporary directory of mode 0700, removed when dropped, whatever is in it.
struct Scratch(PathBuf);
impl Scratch {
    fn new(s: &impl System) -> Result<Self, Failure> {
        let name = new_session_id(s).map_err(|_| error("io_error", "temporary"))?;
        let path = std::env::temp_dir().join(format!("ap-ready-{name}"));
        let mut b = std::fs::DirBuilder::new();
        b.mode(0o700)
            .create(&path)
            .map_err(|_| error("io_error", "temporary"))?;
        Ok(Self(path))
    }
    fn at(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if std::fs::remove_dir_all(&self.0).is_err() {
            // A check may have taken the permissions of a directory it made: give them back, again.
            writable(&self.0);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
/// Every directory below `dir` (not through a link) readable, writable and searchable by its owner.
pub(super) fn writable(dir: &Path) {
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            writable(&e.path());
        }
    }
}
fn git_step(s: &mut impl System, words: &[&str], step: &str) -> Result<String, Failure> {
    let a: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    let reply = s.call("git", &a, &Value::Null, 60_000);
    let reply = reply.ok().filter(|r| r.success);
    let reply = reply.ok_or_else(|| fail("git_failed", "clone", json!(step)))?;
    Ok(String::from_utf8_lossy(&reply.stdout).trim().to_owned())
}
/// The standard output of one Git step of the clone, as it is; a step that fails is `git_failed`.
fn git_bytes(s: &mut impl System, words: &[&str], step: &str) -> Result<Vec<u8>, Failure> {
    let a: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    let reply = s.call("git", &a, &Value::Null, 60_000);
    let reply = reply.ok().filter(|r| r.success);
    let reply = reply.ok_or_else(|| fail("git_failed", "clone", json!(step)))?;
    Ok(reply.stdout)
}
/// `git fetch origin main` in the clone within its bound (R23): the commit `origin/main` then names.
pub(super) fn fetch(s: &mut impl System, clone: &str) -> Result<String, Failure> {
    let fetch = ["-C", clone, "fetch", "--quiet", "origin", "main"];
    let fetch: Vec<String> = fetch.iter().map(|w| (*w).to_owned()).collect();
    let fetched = s.call("git", &fetch, &Value::Null, FETCH_MS);
    if !fetched.is_ok_and(|r| r.success) {
        return Err(error("fetch_failed", "clone"));
    }
    let named = ["-C", clone, "rev-parse", "--verify", "origin/main^{commit}"];
    git_step(s, &named, "rev-parse")
}
/// A throwaway copy of the clone at `dir` (R23): shared objects, no remote, a detached checkout of
/// `base`. Nothing is added to the clone.
pub(super) fn copy(s: &mut impl System, clone: &str, dir: &str, base: &str) -> Result<(), Failure> {
    let copy = ["clone", "--quiet", "--shared", "--no-checkout", clone, dir];
    git_step(s, &copy, "clone")?;
    git_step(s, &["-C", dir, "remote", "remove", "origin"], "remote")?;
    let checkout = ["-C", dir, "checkout", "--quiet", "--detach", base];
    git_step(s, &checkout, "checkout").map(|_| ())
}
/// One Git step of the kept base copy (`specs/ap/unit-run.md` R57), no hook and no fsmonitor run; a
/// step that fails is `git_failed` (field `clone`, `detail` the step).
fn base_step(s: &mut impl System, words: &[&str], step: &str) -> Result<(), Failure> {
    let mut a = vec!["--no-replace-objects"];
    a.extend(crate::review::GIT_SAFE);
    a.extend(words);
    let a: Vec<String> = a.iter().map(|w| (*w).to_owned()).collect();
    let reply = s.call("git", &a, &Value::Null, FETCH_MS);
    match reply.is_ok_and(|r| r.success) {
        true => Ok(()),
        false => Err(fail("git_failed", "clone", json!(step))),
    }
}
/// The kept copy at `dir` pointed at `commit`: its `origin` the repository's GitHub address, a
/// detached checkout of `commit`, no change to a tracked file and no untracked file that Git does
/// not ignore (what is ignored, the build's caches, stays).
fn base_point(
    s: &mut impl System,
    dir: &str,
    repository: &str,
    commit: &str,
) -> Result<(), Failure> {
    let top = [
        "-C",
        dir,
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
    ];
    let a: Vec<String> = top.iter().map(|w| (*w).to_owned()).collect();
    let shown = s
        .call("git", &a, &Value::Null, 60_000)
        .ok()
        .filter(|r| r.success);
    let shown = shown.map(|r| String::from_utf8_lossy(&r.stdout).trim().to_owned());
    let real = std::fs::canonicalize(dir).ok();
    if shown.is_none() || shown.map(PathBuf::from) != real {
        return Err(fail("git_failed", "clone", json!("rev-parse")));
    }
    let url = format!("https://github.com/{repository}");
    base_step(
        s,
        &["-C", dir, "remote", "set-url", "origin", &url],
        "remote",
    )?;
    let named = format!("{commit}^{{commit}}");
    base_step(s, &["-C", dir, "cat-file", "-e", &named], "cat-file")?;
    let checkout = [
        "-C", dir, "checkout", "--quiet", "--force", "--detach", commit,
    ];
    base_step(s, &checkout, "checkout")?;
    base_step(s, &["-C", dir, "clean", "--quiet", "-f", "-d"], "clean")
}
/// The base copy of `specs/ap/unit-run.md` R57 at `dir`, kept between runs: made as R23 makes a
/// copy (`git clone --shared --no-checkout <clone> <dir>`) but with its remote `origin` set to
/// `https://github.com/<repository>`, which `ap check` reads, and a detached checkout of `commit`.
/// A kept copy is reused; when `commit` is not reachable in it or it is broken, it is removed and
/// made again once, and a second failure is `git_failed` (field `clone`, `detail` the step). Nothing
/// is added to the clone, and nothing is pushed from the copy.
pub fn base_copy(
    s: &mut impl System,
    clone: &str,
    dir: &str,
    repository: &str,
    commit: &str,
) -> Result<(), Failure> {
    let make = |s: &mut _| -> Result<(), Failure> {
        let copy = ["clone", "--quiet", "--shared", "--no-checkout", clone, dir];
        base_step(s, &copy, "clone")?;
        base_point(s, dir, repository, commit)
    };
    let kept = Path::new(dir).symlink_metadata();
    let first = match &kept {
        Ok(m) if m.is_dir() => base_point(s, dir, repository, commit),
        Ok(_) => Err(fail("git_failed", "clone", json!("clone"))),
        Err(_) => make(s),
    };
    if first.is_ok() {
        return first;
    }
    match Path::new(dir).symlink_metadata() {
        Ok(m) if m.is_dir() => drop(std::fs::remove_dir_all(dir)),
        Ok(_) => drop(std::fs::remove_file(dir)),
        Err(_) => {}
    }
    make(s)
}
/// The manifests and test targets coupled to closed-set write-set paths.
const TEST_SHARDS: &str = "ci/test-shards.json";
const HOST_ARTIFACTS: &str = "host/deployments/host-artifacts.json";
const DEPLOY_README: &str = "deploy/README.md";
const ROLES_TEST: &str = "crates/ap/tests/roles.rs";
const RULE_TEST_SHARDS: &str = "test_shards_coupling";
const RULE_HOST_ARTIFACTS: &str = "host_artifacts_coupling";
const RULE_ROLES_SERVICE: &str = "roles_service_coupling";

/// An entry of a tree at `base_commit`: its mode, object type, and object id.
struct BaseNode {
    kind: String,
    object: String,
}
fn base_read_fail(detail: Value) -> Failure {
    fail("base_read_failed", "clone", detail)
}
/// Runs a Git read against `base_commit`, failing closed with `base_read_failed` on execution or exit errors.
fn base_git_bytes(
    s: &mut impl System,
    words: &[&str],
    step: &'static str,
    path: &str,
) -> Result<Vec<u8>, Failure> {
    let args: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    let reply = s
        .call("git", &args, &Value::Null, 60_000)
        .map_err(|e| base_read_fail(json!({"step": step, "path": path, "error": e.code})))?;
    if !reply.success || reply.exit.is_some_and(|c| c != 0) {
        return Err(base_read_fail(
            json!({"step": step, "path": path, "exit": reply.exit}),
        ));
    }
    Ok(reply.stdout)
}
/// Cached reader for tree existence and blob contents at `base_commit`.
struct BaseReader<'a, S: System> {
    s: &'a mut S,
    clone: &'a str,
    base: &'a str,
    nodes: BTreeMap<String, Option<BaseNode>>,
    host_artifacts: Option<Option<BTreeSet<String>>>,
}
impl<'a, S: System> BaseReader<'a, S> {
    fn new(s: &'a mut S, clone: &'a str, base: &'a str) -> Self {
        Self {
            s,
            clone,
            base,
            nodes: BTreeMap::new(),
            host_artifacts: None,
        }
    }
    /// Looks up `path` in `base_commit`'s tree, distinguishing genuine absence (`Ok(None)`) from
    /// git execution, exit, UTF-8, or parse errors (`Err(base_read_failed)`).
    fn node(&mut self, path: &str) -> Result<Option<&BaseNode>, Failure> {
        if !self.nodes.contains_key(path) {
            let valid = !path.is_empty()
                && path
                    .split('/')
                    .all(|c| !c.is_empty() && c != "." && c != "..");
            let found = if !valid {
                None
            } else {
                let words = [
                    "-C",
                    self.clone,
                    "--literal-pathspecs",
                    "ls-tree",
                    "-z",
                    "--full-tree",
                    self.base,
                    "--",
                    path,
                ];
                let listed = base_git_bytes(self.s, &words, "ls-tree", path)?;
                let mut entry = None;
                for raw in listed.split(|b| *b == 0) {
                    if raw.is_empty() {
                        continue;
                    }
                    let line = std::str::from_utf8(raw).map_err(|_| {
                        base_read_fail(json!({"step": "ls-tree", "path": path, "error": "utf8"}))
                    })?;
                    let (head, name) = line.split_once('\t').ok_or_else(|| {
                        base_read_fail(json!({"step": "ls-tree", "path": path, "error": "parse"}))
                    })?;
                    let parts: Vec<&str> = head.split(' ').collect();
                    let [_mode, kind, object] = parts[..] else {
                        return Err(base_read_fail(
                            json!({"step": "ls-tree", "path": path, "error": "parse"}),
                        ));
                    };
                    if name == path {
                        entry = Some(BaseNode {
                            kind: kind.to_owned(),
                            object: object.to_owned(),
                        });
                        break;
                    }
                }
                entry
            };
            self.nodes.insert(path.to_owned(), found);
        }
        Ok(self.nodes.get(path).and_then(Option::as_ref))
    }
    fn exists(&mut self, path: &str) -> Result<bool, Failure> {
        Ok(self.node(path)?.is_some_and(|n| n.kind == "blob"))
    }
    /// Parses `host/deployments/host-artifacts.json` at `base_commit` into `host/<destination>` paths.
    fn host_artifacts(&mut self) -> Result<Option<&BTreeSet<String>>, Failure> {
        if self.host_artifacts.is_none() {
            let parsed = match self.node(HOST_ARTIFACTS)? {
                None => None,
                Some(n) => {
                    if n.kind != "blob" {
                        return Err(base_read_fail(
                            json!({"step": "ls-tree", "path": HOST_ARTIFACTS, "error": "not_blob"}),
                        ));
                    }
                    let object = n.object.clone();
                    let bytes = base_git_bytes(
                        self.s,
                        &["-C", self.clone, "cat-file", "blob", &object],
                        "cat-file",
                        HOST_ARTIFACTS,
                    )?;
                    let text = std::str::from_utf8(&bytes).map_err(|_| {
                        base_read_fail(
                            json!({"step": "cat-file", "path": HOST_ARTIFACTS, "error": "utf8"}),
                        )
                    })?;
                    Some(parse_host_artifacts(text)?)
                }
            };
            self.host_artifacts = Some(parsed);
        }
        Ok(self.host_artifacts.as_ref().and_then(Option::as_ref))
    }
}
fn parse_host_artifacts(text: &str) -> Result<BTreeSet<String>, Failure> {
    let v: Value = serde_json::from_str(text).map_err(|_| {
        base_read_fail(json!({"step": "parse", "path": HOST_ARTIFACTS, "error": "invalid_json"}))
    })?;
    let rows = v.as_array().ok_or_else(|| {
        base_read_fail(json!({"step": "parse", "path": HOST_ARTIFACTS, "error": "not_array"}))
    })?;
    let mut destinations = BTreeSet::new();
    for row in rows {
        let dest = row
            .as_object()
            .and_then(|obj| obj.get("destination"))
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty())
            .ok_or_else(|| {
                base_read_fail(json!({"step": "parse", "path": HOST_ARTIFACTS, "error": "bad_row"}))
            })?;
        destinations.insert(format!("host/{dest}"));
    }
    Ok(destinations)
}
/// Whether `target` is covered by an exact or glob entry in `write_set`.
fn covers(write_set: &[&str], target: &str) -> bool {
    write_set
        .iter()
        .any(|p| match write_set_pattern(p).reading {
            Reading::Exact(exact) => exact == target,
            Reading::Below(dir) => strictly_under(target, dir),
        })
}
fn is_direct_rs_test(path: &str) -> bool {
    path.strip_prefix("crates/ap/tests/")
        .is_some_and(|rest| !rest.contains('/') && !rest.is_empty() && rest.ends_with(".rs"))
}
fn is_direct_deploy_ext(path: &str, ext: &str) -> bool {
    path.strip_prefix("deploy/")
        .is_some_and(|rest| !rest.contains('/') && !rest.is_empty() && rest.ends_with(ext))
}
fn require_if_present(
    reader: &mut BaseReader<'_, impl System>,
    missing: &mut BTreeSet<&'static str>,
    rules: &mut BTreeSet<&'static str>,
    write_set: &[&str],
    target: &'static str,
    rule: &'static str,
) -> Result<(), Failure> {
    if !covers(write_set, target) && reader.exists(target)? {
        missing.insert(target);
        rules.insert(rule);
    }
    Ok(())
}
/// Closed-set repository manifest coupling pre-flight against `base_commit`: refuses a draft unit
/// whose `write_set` omits a coupled manifest present at `base_commit` with
/// `write_set_missing_coupled_file`, or fails closed with `base_read_failed` on git/read/parse errors.
fn closed_set_couplings_judged(
    s: &mut impl System,
    clone: &str,
    base: &str,
    write_set: &[&str],
) -> Result<(), Failure> {
    let mut reader = BaseReader::new(s, clone, base);
    let mut missing: BTreeSet<&'static str> = BTreeSet::new();
    let mut rules: BTreeSet<&'static str> = BTreeSet::new();
    for &raw in write_set {
        match write_set_pattern(raw).reading {
            Reading::Below(_) => {
                if meets(raw, "crates/ap/tests/**") {
                    require_if_present(
                        &mut reader,
                        &mut missing,
                        &mut rules,
                        write_set,
                        TEST_SHARDS,
                        RULE_TEST_SHARDS,
                    )?;
                }
                if meets(raw, "host/deployments/**")
                    && !covers(write_set, HOST_ARTIFACTS)
                    && reader.host_artifacts()?.is_some()
                {
                    missing.insert(HOST_ARTIFACTS);
                    rules.insert(RULE_HOST_ARTIFACTS);
                }
                if meets(raw, "deploy/**") {
                    require_if_present(
                        &mut reader,
                        &mut missing,
                        &mut rules,
                        write_set,
                        DEPLOY_README,
                        RULE_ROLES_SERVICE,
                    )?;
                    require_if_present(
                        &mut reader,
                        &mut missing,
                        &mut rules,
                        write_set,
                        ROLES_TEST,
                        RULE_ROLES_SERVICE,
                    )?;
                }
            }
            Reading::Exact(path) => {
                if is_direct_rs_test(path)
                    && !covers(write_set, TEST_SHARDS)
                    && reader.exists(TEST_SHARDS)?
                    && !reader.exists(path)?
                {
                    missing.insert(TEST_SHARDS);
                    rules.insert(RULE_TEST_SHARDS);
                }
                if path.starts_with("host/") && !covers(write_set, HOST_ARTIFACTS) {
                    let (has_manifest, is_listed) = match reader.host_artifacts()? {
                        None => (false, false),
                        Some(destinations) => (true, destinations.contains(path)),
                    };
                    let listed_or_new = has_manifest
                        && (is_listed
                            || (path.starts_with("host/deployments/")
                                && path != HOST_ARTIFACTS
                                && !path.ends_with("/README.md")
                                && !reader.exists(path)?));
                    if listed_or_new {
                        missing.insert(HOST_ARTIFACTS);
                        rules.insert(RULE_HOST_ARTIFACTS);
                    }
                }
                if path == "deploy/roles.json" {
                    require_if_present(
                        &mut reader,
                        &mut missing,
                        &mut rules,
                        write_set,
                        ROLES_TEST,
                        RULE_ROLES_SERVICE,
                    )?;
                } else if is_direct_deploy_ext(path, ".service") {
                    if (!covers(write_set, ROLES_TEST) || !covers(write_set, DEPLOY_README))
                        && !reader.exists(path)?
                    {
                        require_if_present(
                            &mut reader,
                            &mut missing,
                            &mut rules,
                            write_set,
                            ROLES_TEST,
                            RULE_ROLES_SERVICE,
                        )?;
                        require_if_present(
                            &mut reader,
                            &mut missing,
                            &mut rules,
                            write_set,
                            DEPLOY_README,
                            RULE_ROLES_SERVICE,
                        )?;
                    }
                } else if is_direct_deploy_ext(path, ".timer")
                    && !covers(write_set, DEPLOY_README)
                    && !reader.exists(path)?
                {
                    require_if_present(
                        &mut reader,
                        &mut missing,
                        &mut rules,
                        write_set,
                        DEPLOY_README,
                        RULE_ROLES_SERVICE,
                    )?;
                }
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(fail(
        "write_set_missing_coupled_file",
        "write_set",
        json!({"missing": missing, "rules": rules}),
    ))
}
/// The acceptance checks of `u` on the base, in a throwaway copy (R23 to R27): the base and the checks.
/// Before the copy, the citations on the base (R46), the cited clauses (R63), and the closed-set
/// repository manifest couplings.
fn on_base(
    s: &mut impl System,
    store: Option<&str>,
    u: &Value,
) -> Result<(Value, Vec<Value>), Failure> {
    let Some(repository) = u["repository"].as_str().filter(|r| !r.is_empty()) else {
        return checks_judged(s, u, None, None);
    };
    // The fetch, then the citations on the base (R46), the cited clauses (R63), the closed-set
    // manifest couplings, then the copy and the checks.
    let clone = clone_of(s, repository)?;
    let base = fetch(s, &clone)?;
    citations_judged(s, store, u, &clone, &base)?;
    clauses_judged(s, u, &clone, &base)?;
    closed_set_couplings_judged(s, &clone, &base, &patterns(u.get("write_set")))?;
    checks_judged(s, u, Some((repository, &clone)), Some(&base))
}
/// The criteria of the store's `ready_unit` on the page itself, in the store's order, judged from the
/// unit as read (`ap unit review`, `specs/ap/unit-review.md` R23): the first that fails, with every
/// failed code in `detail`.
pub(super) fn complete(u: &Value) -> Result<(), Failure> {
    let absent = |k: &str| u.get(k).is_none_or(Value::is_null);
    let empty = |k: &str| absent(k) || u[k].as_array().is_some_and(Vec::is_empty);
    let mut failed = vec![];
    if empty("write_set") {
        failed.push("write_set_missing");
    }
    if empty("acceptance") {
        failed.push("acceptance_missing");
    }
    if absent("implementer") || absent("verifier") {
        failed.push("tiers_missing");
    }
    match failed.first() {
        Some(code) => Err(fail(code, "unit", json!({"failed": failed}))),
        None => Ok(()),
    }
}
/// The acceptance checks of `u` (R23 to R27): with `clone`, in a throwaway copy of it at `fetched` (the
/// commit `origin/main` named after a fetch the caller made), or at the commit a fetch made here names;
/// without, in an empty directory. With both `clone` and `fetched`, closed-set repository manifest
/// couplings are judged before creating the scratch copy. The base and the checks.
pub(super) fn checks_on_base(
    s: &mut impl System,
    u: &Value,
    clone: Option<&str>,
    fetched: Option<&str>,
) -> Result<(Value, Vec<Value>), Failure> {
    if let (Some(c), Some(b)) = (clone, fetched) {
        closed_set_couplings_judged(s, c, b, &patterns(u.get("write_set")))?;
    }
    checks_run(s, u, clone.map(|c| ("", c)), fetched, false)
}
/// The checks of `ready` (R23 to R27): `checks_on_base`, with `at` the repository and its clone, and
/// the base check of an invariant's named failures (R26).
fn checks_judged(
    s: &mut impl System,
    u: &Value,
    at: Option<(&str, &str)>,
    fetched: Option<&str>,
) -> Result<(Value, Vec<Value>), Failure> {
    checks_run(s, u, at, fetched, true)
}
/// The checks of `u` on the base, `at` the repository and its clone; with `known`, an invariant that
/// fails on the base only in tests that fail again there alone, on a base whose required CI is green,
/// passes with `known_base_failures` (R26).
fn checks_run(
    s: &mut impl System,
    u: &Value,
    at: Option<(&str, &str)>,
    fetched: Option<&str>,
    known: bool,
) -> Result<(Value, Vec<Value>), Failure> {
    let clone = at.map(|a| a.1);
    let scratch = Scratch::new(s)?;
    let dir = scratch.at("base");
    let base = match clone {
        Some(clone) => {
            let base = match fetched {
                Some(commit) => commit.to_owned(),
                None => fetch(s, clone)?,
            };
            copy(s, clone, &dir, &base)?;
            Some(base)
        }
        None => {
            std::fs::create_dir(&dir).map_err(|_| error("io_error", "temporary"))?;
            None
        }
    };
    let list = u["acceptance"].as_array().cloned().unwrap_or_default();
    let mut checks = vec![];
    for (i, c) in list.iter().enumerate() {
        let (index, kind) = (i + 1, c["kind"].as_str().unwrap_or_default());
        let check = c["check"].as_str().unwrap_or_default();
        let output = scratch.at(&format!("check-{index}.out"));
        let started = s.now();
        let base = base.as_deref().unwrap_or_default();
        let status = run_check(s, &dir, (base, base), &output, check)?;
        let seconds = s.now().saturating_duration_since(started).as_secs();
        let code = match (status, kind) {
            (None, _) => Some("acceptance_not_runnable"),
            (Some(124 | 137), _) => Some("acceptance_timeout"),
            (Some(125..=127 | 129), "fails_on_base") => Some("acceptance_not_runnable"),
            (Some(n), "fails_on_base") if n >= 200 => Some("acceptance_not_runnable"),
            (Some(0), "fails_on_base") => Some("acceptance_passes_on_base"),
            (Some(0), _) | (Some(_), "fails_on_base") => None,
            (Some(_), _) => Some("invariant_fails_on_base"),
        };
        let mut entry = json!({"index": index, "kind": kind, "status": status, "seconds": seconds});
        let named = match (code, at, base.is_empty()) {
            (Some("invariant_fails_on_base"), Some((repo, clone)), false) if known => {
                named_on_base(s, (repo, clone, base), (&dir, &output), &scratch)
            }
            _ => None,
        };
        if let Some(names) = named {
            entry["known_base_failures"] = json!(names);
            checks.push(entry);
            continue;
        }
        if let Some(code) = code {
            let detail = json!({"index": index, "kind": kind, "check": check, "status": status,
                "output": tail(&output)});
            return Err(fail(code, "acceptance", detail));
        }
        checks.push(entry);
    }
    drop(scratch);
    Ok((json!(base), checks))
}
/// The known base failures of an invariant check that failed on the base `commit` of `repo` (R26): its
/// output read whole when it holds at most `NAMED_BYTES` (a longer one is judged by its tail alone and
/// waives nothing), then judged as `specs/ap/unit-run.md` R56 and R57 judge a head's failure.
fn named_on_base(
    s: &mut impl System,
    (repo, clone, commit): (&str, &str, &str),
    (dir, output): (&str, &str),
    scratch: &Scratch,
) -> Option<Vec<String>> {
    let size = std::fs::metadata(output).ok()?.len();
    if size > NAMED_BYTES {
        return None;
    }
    let bytes = std::fs::read(output).ok()?;
    let at = (repo, clone, commit);
    super::drive::ready_known_failures(s, at, dir, &bytes, Path::new(&scratch.at("")))
}
/// The last bytes of a check's output, cut forward to a character boundary: the file is opened and read
/// from its last `OUTPUT_TAIL` bytes by a seek, never whole (a check may write without bound).
fn tail(output: &str) -> String {
    let last = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(output)?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(OUTPUT_TAIL as u64)))?;
        let mut bytes = vec![];
        file.take(OUTPUT_TAIL as u64).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let bytes = last().unwrap_or_default();
    let mut from = 0;
    while from < bytes.len() && (bytes[from] & 0xC0) == 0x80 {
        from += 1;
    }
    String::from_utf8_lossy(&bytes[from..]).into_owned()
}
/// The command of one check after the wrapper (R24): no directory or environment of the caller's but
/// `PATH` and `HOME`.
pub fn check_command(
    s: &impl System,
    dir: &str,
    (base, head): (&str, &str),
    output: &str,
    check: &str,
) -> Vec<String> {
    let env = s.environment();
    let var = |k: &str| {
        env.iter()
            .find(|(n, _)| n == k)
            .map_or("", |(_, v)| v.as_str())
    };
    let words = [
        "-c",
        WRAPPER,
        "sh",
        output,
        "env",
        "-i",
        "-C",
        dir,
        &format!("PATH={}", var("PATH")),
        &format!("HOME={}", var("HOME")),
        &format!("AP_BASE={base}"),
        &format!("AP_HEAD={head}"),
        "timeout",
        "-k",
        "10",
        CHECK_SECONDS,
        "bash",
        "-c",
        check,
    ];
    words.iter().map(|w| (*w).to_owned()).collect()
}
/// One check through the port, inside a transient unit where units are used (R24, R25); its status,
/// when the wrapper printed one. `ap unit run` gives the merge base and the head (`AP_BASE`, `AP_HEAD`).
pub(super) fn run_check(
    s: &mut impl System,
    dir: &str,
    commits: (&str, &str),
    output: &str,
    check: &str,
) -> Result<Option<i64>, Failure> {
    let mut command = check_command(s, dir, commits, output, check);
    let (reply, unit) = if s.units() {
        // The allow-list view of the check: its directory and its own `/tmp` written, nothing else
        // (R25, `specs/ap/run-limits.md` R12).
        let bwrap = crate::run::check_view(s, dir)
            .ok_or_else(|| error("limits_unavailable", "acceptance"))?;
        let at = command.len() - 7;
        command.splice(at..at, bwrap);
        let id = new_session_id(s).map_err(|_| error("io_error", "unit"))?;
        let unit = format!("ap-check-{id}");
        let mut argv: Vec<String> = [
            "--wait",
            "--pipe",
            "--collect",
            "--quiet",
            "--expand-environment=no",
            "--unit",
            &unit,
            "--slice",
            "agents.slice",
            "-p",
            "RuntimeMaxSec=320s",
            "-p",
            "TimeoutStopSec=10s",
            "--",
            "sh",
        ]
        .iter()
        .map(|w| (*w).to_owned())
        .collect();
        argv.extend(command);
        (
            s.call("systemd-run", &argv, &Value::Null, CALL_MS),
            Some(unit),
        )
    } else {
        (s.call("sh", &command, &Value::Null, CALL_MS), None)
    };
    if let Some(unit) = unit
        && !stopped(s, &unit)
    {
        return Err(fail("check_not_stopped", "acceptance", json!(unit)));
    }
    let printed = reply
        .ok()
        .map(|r| String::from_utf8_lossy(&r.stdout).into_owned());
    let last = printed
        .as_deref()
        .and_then(|p| p.trim_end_matches('\n').rsplit('\n').next());
    Ok(last.and_then(|l| l.trim().parse().ok()))
}
/// Stops a check's unit and reads it as ended: `systemctl is-active` answers no live state.
fn stopped(s: &mut impl System, unit: &str) -> bool {
    let words = |w: &[&str]| w.iter().map(|w| (*w).to_owned()).collect::<Vec<String>>();
    let _ = s.call("systemctl", &words(&["stop", unit]), &Value::Null, 60_000);
    let reply = s.call(
        "systemctl",
        &words(&["is-active", unit]),
        &Value::Null,
        10_000,
    );
    let state = reply.map(|r| String::from_utf8_lossy(&r.stdout).trim().to_owned());
    state.is_ok_and(|st| !st.is_empty() && !ALIVE.contains(&st.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{Answer, Reply};
    use std::cell::Cell;

    struct FakeBase {
        files: BTreeSet<&'static str>,
        fail_git: bool,
        touched_uuid: Cell<bool>,
        git_calls: usize,
    }

    impl System for FakeBase {
        fn call(&mut self, program: &str, args: &[String], _input: &Value, _ms: u64) -> Answer {
            assert_eq!(program, "git", "unexpected program {program} {args:?}");
            self.git_calls += 1;
            if self.fail_git {
                return Ok(Reply {
                    success: false,
                    exit: Some(128),
                    stdout: Vec::new(),
                    bytes: Vec::new(),
                });
            }
            assert!(
                args.iter().any(|a| a == "ls-tree"),
                "expected ls-tree before scratch copy, got {args:?}"
            );
            let path = args.last().map(String::as_str).unwrap_or_default();
            let stdout = if self.files.contains(path) {
                format!("100644 blob 0123456789abcdef0123456789abcdef01234567\t{path}\0")
                    .into_bytes()
            } else {
                Vec::new()
            };
            Ok(Reply {
                success: true,
                exit: Some(0),
                stdout,
                bytes: Vec::new(),
            })
        }

        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if path == "/proc/sys/kernel/random/uuid" {
                self.touched_uuid.set(true);
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("unexpected read {path}"),
            ))
        }
    }

    #[test]
    fn checks_on_base_enforces_closed_set_couplings_before_scratch() {
        let mut s = FakeBase {
            files: BTreeSet::from([TEST_SHARDS]),
            fail_git: false,
            touched_uuid: Cell::new(false),
            git_calls: 0,
        };
        let u = json!({
            "write_set": ["crates/ap/tests/new_suite.rs"],
            "acceptance": [],
        });
        let err = checks_on_base(&mut s, &u, Some("/fake/clone"), Some("deadbeef"))
            .expect_err("checks_on_base must refuse missing coupled manifest");
        assert_eq!(err.code, "write_set_missing_coupled_file", "{err:?}");
        assert_eq!(err.field, "write_set", "{err:?}");
        assert_eq!(
            err.detail,
            json!({"missing": [TEST_SHARDS], "rules": [RULE_TEST_SHARDS]}),
            "{err:?}"
        );
        assert!(s.git_calls > 0, "expected base tree reads");
        assert!(
            !s.touched_uuid.get(),
            "closed_set_couplings_judged must run before Scratch::new"
        );

        let mut failing = FakeBase {
            files: BTreeSet::new(),
            fail_git: true,
            touched_uuid: Cell::new(false),
            git_calls: 0,
        };
        let err = checks_on_base(&mut failing, &u, Some("/fake/clone"), Some("deadbeef"))
            .expect_err("checks_on_base must fail closed on git read error");
        assert_eq!(err.code, "base_read_failed", "{err:?}");
        assert_eq!(err.field, "clone", "{err:?}");
        assert!(!failing.touched_uuid.get());
    }
}
