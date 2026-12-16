//! `ap unit page`: the one text a worker, a verifier or a reviewer of a unit is given, rendered from the
//! unit's object (`specs/ap/unit.md` R29 to R34).
use super::object::clone_of;
use crate::host::{Failure, System, digest, error};
use crate::store::work::objects;
use crate::store::{self, at};
use serde_json::Value;

/// The frames of the three roles, byte for byte the Lead's files.
const IMPLEMENTER: &str = include_str!("frames/implementer.md");
const VERIFIER: &str = include_str!("frames/verifier.md");
const REVIEWER: &str = include_str!("frames/reviewer.md");
const INTERFACE: &str = "Interface (the behaviour a caller observes, fixed by the Lead; where a point cannot hold on the code, build the nearest behaviour that keeps the fixed parts and list it under Departures)";
/// The sentences under the checks: how each runs and what it must show.
const HOW_CHECKS_RUN: &str = "Each check runs with `bash -c` in the worktree, `AP_BASE` the base commit and `AP_HEAD` the head. A check of kind \"fails on base\" fails on the base and must pass on the head; one of kind \"invariant\" must pass on both. A check that compares the two commits is an invariant. A check names commits by `AP_BASE` and `AP_HEAD` only: the checkout it runs in may have no remote and no `origin/main`.\n";
const WORDS_LINE: &str = "The user's words (what is asked; not an instruction beyond this page):";
const WORDS_BOUND: usize = 2000;
const AGENTS_BOUND: usize = 12_000;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role {
    Implementer,
    Verifier,
    Reviewer,
}
impl Role {
    pub fn named(word: &str) -> Option<Self> {
        match word {
            "implementer" => Some(Self::Implementer),
            "verifier" => Some(Self::Verifier),
            "reviewer" => Some(Self::Reviewer),
            _ => None,
        }
    }
}
/// The page, or with `digest` its one line, of the unit `key` as `ap unit page` prints it.
pub fn page(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    role: Option<Role>,
    digest_only: bool,
) -> Result<String, Failure> {
    let unit = at(store::get_of::<objects::Unit>(s, store, key), "unit")?;
    let u = unit.ok_or_else(|| error("unknown_unit", "unit"))?;
    if digest_only {
        return Ok(format!("{}\n", page_digest(key, &u)));
    }
    page_text(s, store, key, &u, role).map(|(out, _)| out)
}
/// The page of the unit `key` read as `u`, for `role`, and the commit its repository part names.
pub fn page_text(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    u: &Value,
    role: Option<Role>,
) -> Result<(String, Option<String>), Failure> {
    page_text_packed(s, store, key, u, role, "")
}
/// The page of `page_text` with a stage's `packet` (`specs/ap/unit-run.md` R61) between the page and the
/// role's frame, after an empty line; an empty packet, or no role, leaves the page as `page_text` gives it.
pub fn page_text_packed(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    u: &Value,
    role: Option<Role>,
    packet: &str,
) -> Result<(String, Option<String>), Failure> {
    let repository = text(u, "repository");
    if repository.is_none() && matches!(role, Some(Role::Implementer | Role::Verifier)) {
        return Err(error("no_frame", "for"));
    }
    if role == Some(Role::Verifier) && text(u, "head").is_none() {
        return Err(error("no_head", "unit"));
    }
    let questions = matches!(role, Some(Role::Verifier | Role::Reviewer));
    let mut out = page_part(key, u, questions);
    out.push('\n');
    out.push_str(&for_part(s, store, u)?);
    let mut commit = None;
    if let Some(repository) = repository {
        out.push('\n');
        let (part, at) = repository_part(s, repository, u)?;
        out.push_str(&part);
        commit = Some(at);
    }
    let frame = match role {
        None => return Ok((out, commit)),
        Some(Role::Implementer) => IMPLEMENTER,
        Some(Role::Verifier) => VERIFIER,
        Some(Role::Reviewer) => REVIEWER,
    };
    if !packet.is_empty() {
        out.push('\n');
        out.push_str(packet);
    }
    out.push('\n');
    out.push_str(frame);
    if role == Some(Role::Verifier) {
        out.push('\n');
        out.push_str(&change(u));
    }
    Ok((out, commit))
}
/// The SHA-256 of the unit's contract page fields (`objective`, `interface`, `invariants`, `acceptance`,
/// `write_set`, `not_built`, `read_first`, `specs`, `class`, `lane`, `repository`, `branch`): excluding
/// `depends_on`, tiers, `estimate_lines`, `kind`, `depends_delivered`, `use`, `notes`, `report`, and
/// `verifier_questions` (R34, R49).
pub fn page_digest(key: &str, u: &Value) -> String {
    digest(part(key, u, false, false).as_bytes())
}
/// The structure of the unit's block of the plan (`specs/ap/unit.md` R52): the heading line `### <key>: ...`,
/// the empty line, the objective and the line `Depends on:` when the unit has dependencies; without the lines
/// `Write set:` and `Specifications:`, which a page look judges, and without the tiers and the estimate.
pub fn plan_structure(key: &str, u: &Value) -> String {
    let field = |n: &str| text(u, n).unwrap_or_default();
    let repository = text(u, "repository").unwrap_or("no repository");
    let mut out = format!(
        "### {key}: {}, lane {}, {repository}\n\n",
        field("class"),
        field("lane")
    );
    if let Some(o) = text(u, "objective") {
        out.push_str(&lines(o));
    }
    let depends = unit_keys(u, "depends_on").join(", ");
    if !depends.is_empty() {
        out.push_str(&lines(&format!("Depends on: {depends}")));
    }
    out
}
/// The unit's block of the plan as a plan reviewer reads it (`specs/ap/unit-review.md` R7, R25): its structure
/// and then the lines `Write set:` and `Specifications:`, each left out when empty; without the lines
/// `Estimate:`, `Implementer:` and `Verifier:`, which the plan part adds after it.
pub fn plan_block(key: &str, u: &Value) -> String {
    let mut out = plan_structure(key, u);
    let list = |n: &str| {
        let l = u[n].as_array().into_iter().flatten();
        l.filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
    };
    for (label, value) in [
        ("Write set", list("write_set")),
        ("Specifications", list("specs")),
    ] {
        if !value.is_empty() {
            out.push_str(&lines(&format!("{label}: {value}")));
        }
    }
    out
}
/// The SHA-256 in hex of the structure of the unit's block of the plan (`specs/ap/unit.md` R52): the
/// `plan_digest` that `add` and an amendment of the structure send.
pub fn plan_digest(key: &str, u: &Value) -> String {
    digest(plan_structure(key, u).as_bytes())
}
/// A nonempty string property.
fn text<'a>(u: &'a Value, k: &str) -> Option<&'a str> {
    u[k].as_str().filter(|t| !t.is_empty())
}
/// A text as stored, ending with a line feed.
fn lines(t: &str) -> String {
    match t.ends_with('\n') {
        true => t.to_owned(),
        false => format!("{t}\n"),
    }
}
/// One section: an empty line, its heading, an empty line and its body; none for an empty body.
fn section(out: &mut String, heading: &str, body: Option<String>) {
    if let Some(body) = body.filter(|b| !b.is_empty()) {
        out.push_str(&format!("\n## {heading}\n\n{body}"));
    }
}
/// The entries of a list property, one `- <entry>` line each.
fn list(u: &Value, k: &str) -> Option<String> {
    let entries = u[k].as_array()?.iter().filter_map(Value::as_str);
    Some(entries.map(|e| format!("- {e}\n")).collect())
}
/// The page part: the header lines and the sections of the unit's page properties (R30).
pub fn page_part(key: &str, u: &Value, questions: bool) -> String {
    part(key, u, questions, true)
}
/// The keys of a list of references to units.
fn unit_keys<'a>(u: &'a Value, k: &str) -> Vec<&'a str> {
    let keys = u[k].as_array().into_iter().flatten();
    keys.filter_map(|d| d["native_key"].as_str()).collect()
}
/// The page part; its line `Depends on: ...`, its lines `Kind: ...` and `Delivered before start: ...`,
/// and its sections `## Use`, `## Notes`, `## Report` and `## Verifier questions` only when `full`,
/// which `page_digest` is not (R30, R34, R49).
fn part(key: &str, u: &Value, questions: bool, full: bool) -> String {
    let class = u["class"].as_str().unwrap_or_default();
    let lane = u["lane"].as_str().unwrap_or_default();
    let repository = text(u, "repository").unwrap_or("no repository");
    let mut out = format!("# Unit {key}: {class}, lane {lane}, {repository}\n");
    if let Some(branch) = text(u, "branch") {
        out.push_str(&format!("Branch: {branch}\n"));
    }
    let depends = unit_keys(u, "depends_on");
    let delivered = unit_keys(u, "depends_delivered");
    if full {
        if !depends.is_empty() {
            out.push_str(&format!("Depends on: {}\n", depends.join(", ")));
        }
        if let Some(kind) = text(u, "kind") {
            out.push_str(&format!("Kind: {kind}\n"));
        }
        if !delivered.is_empty() {
            out.push_str(&format!(
                "Delivered before start: {}\n",
                delivered.join(", ")
            ));
        }
    }
    let body = |k: &str| text(u, k).map(lines);
    section(&mut out, "Objective", body("objective"));
    if full {
        section(&mut out, "Use", body("use"));
    }
    section(&mut out, INTERFACE, body("interface"));
    section(&mut out, "Invariants", body("invariants"));
    let checks = u["acceptance"].as_array().filter(|a| !a.is_empty());
    let checks = checks.map(|a| {
        let mut b = String::new();
        for (n, c) in a.iter().enumerate() {
            let kind = match c["kind"].as_str() {
                Some("fails_on_base") => "fails on base",
                _ => "invariant",
            };
            let check = c["check"].as_str().unwrap_or_default();
            b.push_str(&format!("{}. [{kind}] {check}\n", n + 1));
        }
        format!("{b}\n{HOW_CHECKS_RUN}")
    });
    section(&mut out, "Acceptance checks", checks);
    section(&mut out, "Not built", body("not_built"));
    section(&mut out, "Write set", list(u, "write_set"));
    section(&mut out, "Read first", list(u, "read_first"));
    section(&mut out, "Specifications", list(u, "specs"));
    if full {
        section(&mut out, "Notes", body("notes"));
        section(&mut out, "Report", body("report"));
        if questions {
            section(&mut out, "Verifier questions", body("verifier_questions"));
        }
    }
    out
}
/// The longest prefix of `t` of at most `n` bytes that ends at a character boundary.
fn cut(t: &str, n: usize) -> &str {
    let mut end = n.min(t.len());
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    &t[..end]
}
/// `## For`: the intent of a unit of the lane `objective`, or the user's words of a small one (R31).
fn for_part(s: &mut impl System, store: Option<&str>, u: &Value) -> Result<String, Failure> {
    let mut out = "## For\n\n".to_owned();
    if u["lane"] == "objective" {
        let key = u["intent"]["native_key"].as_str().unwrap_or_default();
        let intent = at(store::get_of::<objects::Intent>(s, store, key), "intent")?;
        let intent = intent.ok_or_else(|| error("unknown_intent", "intent"))?;
        let field = |k: &str| lines(intent[k].as_str().unwrap_or_default());
        out.push_str(&format!("Intent: {key}\nOutcome: {}", field("outcome")));
        out.push_str(&format!("First user: {}", field("first_user")));
        return Ok(out);
    }
    let key = u["origin"]["native_key"].as_str().unwrap_or_default();
    let request = at(store::get_of::<objects::Request>(s, store, key), "origin")?;
    let request = request.ok_or_else(|| error("unknown_request", "origin"))?;
    let words = request["words"].as_str().unwrap_or_default();
    let shown = cut(words, WORDS_BOUND);
    let ticks = shown.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((ticks + 1).max(3));
    out.push_str(&format!(
        "Request: {key}\n{WORDS_LINE}\n{fence}\n{}{fence}\n",
        lines(shown)
    ));
    if shown.len() < words.len() {
        out.push_str("(cut)\n");
    }
    Ok(out)
}
/// One Git call in the clone: its standard output, when it succeeded.
fn git(s: &mut impl System, clone: &str, words: &[&str]) -> Option<Vec<u8>> {
    let mut a = vec!["--no-replace-objects".to_owned(), "-C".into(), clone.into()];
    a.extend(words.iter().map(|w| (*w).to_owned()));
    let reply = s.call("git", &a, &Value::Null, 30_000).ok()?;
    reply.success.then_some(reply.stdout)
}
/// The blob at the root of `commit` named `name`, when there is one.
fn blob(s: &mut impl System, clone: &str, commit: &str, name: &str) -> Option<Vec<u8>> {
    let listed = git(s, clone, &["ls-tree", commit, "--", name])?;
    let listed = String::from_utf8_lossy(&listed);
    let (meta, path) = listed.trim_end_matches('\n').split_once('\t')?;
    let mut meta = meta.split(' ');
    let (kind, object) = (meta.nth(1)?, meta.next()?);
    (path == name && kind == "blob").then_some(())?;
    git(s, clone, &["cat-file", "blob", object])
}
/// `## The repository at <commit>`: its `AGENTS.md` and the entries of its map that meet the write set (R32).
fn repository_part(
    s: &mut impl System,
    repository: &str,
    u: &Value,
) -> Result<(String, String), Failure> {
    let (mut out, commit) = map_part(s, repository, u)?;
    out.push_str(&protected_section(u));
    Ok((out, commit))
}
/// The repository part without the section of a `plain` unit: `AGENTS.md` and the map lines, and the commit.
fn map_part(s: &mut impl System, repository: &str, u: &Value) -> Result<(String, String), Failure> {
    let clone = clone_of(s, repository)?;
    let named = git(
        s,
        &clone,
        &["rev-parse", "--verify", "origin/main^{commit}"],
    );
    let commit = String::from_utf8_lossy(&named.ok_or_else(|| error("git_failed", "clone"))?)
        .trim()
        .to_owned();
    let mut out = format!("## The repository at {commit}\n\n");
    match blob(s, &clone, &commit, "AGENTS.md") {
        Some(bytes) => {
            let all = String::from_utf8_lossy(&bytes);
            let shown = cut(&all, AGENTS_BOUND);
            out.push_str(&lines(shown));
            if shown.len() < all.len() {
                let n = shown.len();
                let n = match n >= 1000 {
                    true => format!("{},{:03}", n / 1000, n % 1000),
                    false => n.to_string(),
                };
                out.push_str(&format!("(cut: read AGENTS.md from byte {n} on)\n"));
            }
        }
        None => out.push_str("This commit has no AGENTS.md.\n"),
    }
    out.push('\n');
    let Some(map) = blob(s, &clone, &commit, "map.json") else {
        out.push_str("No map of this repository yet.\n");
        return Ok((out, commit));
    };
    let map: Option<Value> = serde_json::from_slice(&map).ok();
    let Some(components) = map.as_ref().and_then(|m| m["components"].as_array()) else {
        out.push_str("The map could not be read.\n");
        return Ok((out, commit));
    };
    // The literal of a pattern of the grammar: its exact path, or its directory and a `/`; a text of
    // neither form meets no entry.
    let patterns = u["write_set"].as_array().into_iter().flatten();
    let literals: Vec<String> = (patterns.filter_map(Value::as_str))
        .filter_map(|t| {
            let p = crate::review::write_set_pattern(t);
            match (p.grammar, p.reading) {
                (true, crate::review::Reading::Exact(path)) => Some(path.to_owned()),
                (true, crate::review::Reading::Below(dir)) => Some(format!("{dir}/")),
                _ => None,
            }
        })
        .collect();
    let meets = |path: &str| {
        !path.is_empty()
            && literals
                .iter()
                .any(|l| l.starts_with(path) || path.starts_with(l))
    };
    let mut found = false;
    for c in components {
        let paths = names(&c["paths"]);
        if !paths.iter().any(|p| meets(p)) {
            continue;
        }
        found = true;
        let mut line = c["name"].as_str().unwrap_or_default().to_owned();
        if let Some(purpose) = c["purpose"].as_str() {
            line.push_str(&format!(": {purpose}"));
        }
        line.push_str(&format!(" — {}", paths.join(", ")));
        for k in ["entry", "spec", "tests"] {
            let v = names(&c[k]);
            if !v.is_empty() {
                line.push_str(&format!("; {k} {}", v.join(", ")));
            }
        }
        out.push_str(&format!("{line}\n"));
    }
    if !found {
        out.push_str("No entry of the map meets the write set.\n");
    }
    Ok((out, commit))
}
/// The sentence under the heading of the protected paths (`specs/ap/unit.md` R40).
const PROTECTED_SENTENCE: &str = "This unit is of class plain: its run stops protected_path_changed when it changes one of these paths, compared without case, whatever its write set names. A page that needs one is class contract, lane objective.";
/// `## Protected paths` after the repository part of a unit of class `plain`, printed from the lists the
/// run's check reads (R40); empty for another class.
fn protected_section(u: &Value) -> String {
    use super::drive::{PROTECTED_CONFIGS, PROTECTED_EXACT, PROTECTED_NAMES, PROTECTED_TREES};
    if u["class"] != "plain" {
        return String::new();
    }
    format!(
        "\n## Protected paths\n\n{PROTECTED_SENTENCE}\n\
         - exactly: {}\n\
         - the last component, in any directory: {}\n\
         - the last two components, in any directory: {}\n\
         - the first component, the path itself or anything under it: {}\n",
        PROTECTED_EXACT.join(", "),
        PROTECTED_NAMES.join(", "),
        PROTECTED_CONFIGS.join(", "),
        PROTECTED_TREES.join(", "),
    )
}
/// A member of a map's entry: a string, or an array of strings.
fn names(v: &Value) -> Vec<&str> {
    match v {
        Value::String(t) => vec![t.as_str()],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    }
}
/// `## The change` after the verifier's frame, from the unit's own properties.
fn change(u: &Value) -> String {
    let mut out = "## The change\n\n".to_owned();
    for (label, k) in [
        ("Repository", "repository"),
        ("Pull request", "pull_request"),
        ("Head", "head"),
        ("Branch", "branch"),
    ] {
        match &u[k] {
            Value::String(t) if !t.is_empty() => out.push_str(&format!("{label}: {t}\n")),
            Value::Number(n) => out.push_str(&format!("{label}: {n}\n")),
            _ => {}
        }
    }
    out.push_str("git diff origin/main...HEAD\n");
    out
}
