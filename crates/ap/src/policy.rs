//! `ap policy check`: the host's policy file run through every reader `ap` has of it, without an
//! effect (`specs/ap/policy.md` R12 to R16, R25); `ap policy guard`: a change of a guarded model list
//! held to an owner request and, for a qualification list, an eval run (R26).
use crate::host::{Answer, Failure, Host, System, error, fail};
use crate::review;
use crate::routing;
use crate::run;
use crate::store::{self, work::objects};
use serde_json::{Map, Value, json};
use std::{
    ffi::OsString,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

/// The readers, in the order the check runs them (R12).
const READERS: [&str; 14] = [
    "models",
    "quota",
    "units",
    "reviews",
    "repositories",
    "work",
    "check",
    "routing",
    "quota_routing",
    "measure",
    "merge",
    "roles",
    "ontology",
    "scheduling",
];

/// The most entries of `repositories.<name>.generated` and of `repositories.<name>.shared_docs` (R24).
const RESOLVABLE_MOST: usize = 20;
/// The generated files and the shared documentation files a policy declares for one repository
/// (`specs/ap/policy.md` R24).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resolvable {
    /// Each generated file's exact path with the argv that writes it again.
    pub generated: Vec<(String, Vec<String>)>,
    /// The exact paths of the shared documentation files.
    pub shared_docs: Vec<String>,
}
impl Resolvable {
    /// Whether `path` is a declared generated file.
    pub fn is_generated(&self, path: &str) -> bool {
        self.generated.iter().any(|(p, _)| p == path)
    }
    /// Whether `path` is a declared shared documentation file.
    pub fn is_shared(&self, path: &str) -> bool {
        self.shared_docs.iter().any(|p| p == path)
    }
    /// Whether `path` is declared at all.
    pub fn declares(&self, path: &str) -> bool {
        self.is_generated(path) || self.is_shared(path)
    }
    /// Every declared path: the generated ones, then the shared documents.
    pub fn paths(&self) -> Vec<&str> {
        let generated = self.generated.iter().map(|(p, _)| p.as_str());
        generated
            .chain(self.shared_docs.iter().map(String::as_str))
            .collect()
    }
}
/// The members `generated` and `shared_docs` of the policy's entry `entry` of `repositories`, whose
/// name is `name` (R24); both optional. A malformed one is `policy_invalid` naming the member.
pub fn resolvable(name: &str, entry: &Value) -> Result<Resolvable, Failure> {
    let invalid = |member: String, why: &str| {
        fail(
            "policy_invalid",
            "policy",
            json!(format!("repositories.{name}.{member} {why}")),
        )
    };
    fn exact(p: &Value) -> Option<&str> {
        p.as_str().filter(|t| {
            let w = crate::review::write_set_pattern(t);
            w.grammar && w.reading == crate::review::Reading::Exact(t)
        })
    }
    let mut r = Resolvable::default();
    let mut seen: Vec<&str> = vec![];
    if let Some(g) = entry.get("generated") {
        let list = g.as_array().filter(|l| l.len() <= RESOLVABLE_MOST);
        let list =
            list.ok_or_else(|| invalid("generated".into(), "is not a list of at most 20 entries"))?;
        for (i, e) in list.iter().enumerate() {
            let member = format!("generated.{i}");
            let o = e
                .as_object()
                .filter(|o| o.len() == 2 && o.contains_key("path") && o.contains_key("regenerate"));
            let o = o.ok_or_else(|| invalid(member.clone(), "is not {path, regenerate}"))?;
            let path = exact(&o["path"])
                .ok_or_else(|| invalid(format!("{member}.path"), "is not an exact path"))?;
            if seen.contains(&path) {
                return Err(invalid(format!("{member}.path"), "is declared twice"));
            }
            seen.push(path);
            let argv = o["regenerate"].as_array().filter(|a| {
                (1..=32).contains(&a.len())
                    && a.iter()
                        .all(|w| w.as_str().is_some_and(|w| !w.contains('\0')))
                    && a[0].as_str().is_some_and(|w| !w.is_empty())
            });
            let argv = argv.ok_or_else(|| {
                invalid(
                    format!("{member}.regenerate"),
                    "is not 1 to 32 strings, the first not empty",
                )
            })?;
            let argv = argv.iter().filter_map(Value::as_str).map(str::to_owned);
            r.generated.push((path.to_owned(), argv.collect()));
        }
    }
    if let Some(d) = entry.get("shared_docs") {
        let list = d.as_array().filter(|l| l.len() <= RESOLVABLE_MOST);
        let list =
            list.ok_or_else(|| invalid("shared_docs".into(), "is not a list of at most 20 paths"))?;
        for (i, p) in list.iter().enumerate() {
            let member = format!("shared_docs.{i}");
            let path = exact(p).ok_or_else(|| invalid(member.clone(), "is not an exact path"))?;
            if seen.contains(&path) {
                return Err(invalid(member, "is declared twice"));
            }
            seen.push(path);
            r.shared_docs.push(path.to_owned());
        }
    }
    Ok(r)
}
/// The declared files of `repository` in the policy `policy` (R24), the entry found as the clone's
/// reader finds it (an old name of the regroup read as its new one): none without the entry.
pub fn resolvable_of(policy: &Value, repository: &str) -> Result<Resolvable, Failure> {
    let all = policy.get("repositories").and_then(Value::as_object);
    match all.and_then(|all| member_of(all, repository)) {
        Some((name, entry)) if entry.is_object() => resolvable(name, entry),
        _ => Ok(Resolvable::default()),
    }
}

/// The repositories the regroup renamed, each old name with its new one (`specs/ap/policy.md` R30).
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
/// The current name of `repository` (`specs/ap/policy.md` R30): an old name of the regroup reads
/// as its new one, any other name as itself.
pub fn current_name(repository: &str) -> &str {
    let renamed = RENAMED.iter().find(|(old, _)| *old == repository);
    renamed.map_or(repository, |(_, new)| new)
}
/// Whether two names name the same repository (`specs/ap/policy.md` R30): equal once each reads as
/// its current name.
pub fn same_repository(a: &str, b: &str) -> bool {
    current_name(a) == current_name(b)
}
/// The member of `map` (the policy's `repositories` or `units.github.stage_tokens`) that names
/// `repository` (`specs/ap/policy.md` R30): the member of exactly that name, else the first one
/// that names the same repository; with the member's own name.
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
/// The clone of `repository` named by the host's policy file, an old name of the regroup read as
/// its new one (`specs/ap/policy.md` R12, R30).
pub fn clone_of(s: &impl System, repository: &str) -> Result<String, Failure> {
    let unmapped = || error("repository_not_mapped", "repository");
    let file = s.policy_file().ok_or_else(unmapped)?;
    let Some(path) = file.to_str() else {
        let missing =
            std::fs::metadata(&file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        return Err(if missing {
            unmapped()
        } else {
            invalid_member("file", "path is not valid UTF-8")
        });
    };
    let bytes = match s.read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(unmapped()),
        Err(_) => return Err(invalid_member("file", "is unreadable")),
    };
    let v: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid_member("file", "is not JSON"))?;
    let v = v
        .as_object()
        .ok_or_else(|| invalid_member("file", "is not one JSON object"))?;
    let Some(all) = v.get("repositories") else {
        return Err(unmapped());
    };
    let all = all
        .as_object()
        .ok_or_else(|| invalid_member("repositories", "is not an object"))?;
    let Some((named, entry)) = member_of(all, repository) else {
        return Err(unmapped());
    };
    let member = format!("repositories.{named}");
    let entry = entry
        .as_object()
        .ok_or_else(|| invalid_member(&member, "is not an object"))?;
    let Some(clone) = entry.get("clone") else {
        return Err(unmapped());
    };
    let absolute = |p: &&str| {
        Path::new(p).is_absolute() && !p.contains('\0') && !p.split('/').any(|c| c == "..")
    };
    let clone = clone.as_str().filter(absolute);
    let clone = clone
        .ok_or_else(|| invalid_member(&format!("{member}.clone"), "is not an absolute path"))?;
    Ok(clone.to_owned())
}

const UNITS_DIR: &str = "/var/lib/agent-platform/units";
const UNIT_TIMEOUTS: [(&str, u64); 3] = [
    ("implementer", 10_800),
    ("verifier", 7_200),
    ("fixer", 7_200),
];
/// The member `units.github`: the Lead's App, and the file of each repository's stage token.
#[derive(Default)]
#[allow(dead_code, reason = "validated by ap policy check; fields stay typed")]
pub(crate) struct Github {
    pub lead_app: Option<(u64, String)>,
    pub stage_tokens: Map<String, Value>,
}
/// A path of the form `units.directory` has.
fn path_form(d: &str) -> bool {
    d.starts_with('/')
        && (2..=400).contains(&d.len())
        && d.bytes().all(|c| (b'!'..=b'~').contains(&c))
}
/// `<owner>/<name>` repository name form.
fn repository_form(t: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    matches!(t.split_once('/'), Some((o, n)) if part(o) && part(n) && n != "." && n != "..")
}
/// `units.github.lead_app`: exactly `{"id": <1 to 4,294,967,295>, "key": <path>}`.
pub(crate) fn lead_app(v: &Value) -> Result<(u64, String), Failure> {
    let m = v.as_object().filter(|m| m.len() == 2);
    let id = m.and_then(|m| m.get("id")?.as_u64());
    let id = id.filter(|n| (1..=u64::from(u32::MAX)).contains(n));
    let key = m.and_then(|m| m.get("key")?.as_str().filter(|k| path_form(k)));
    let why = "is not {\"id\": an integer of 1 to 4,294,967,295, \"key\": a path}";
    id.zip(key.map(str::to_owned))
        .ok_or_else(|| invalid_member("units.github.lead_app", why))
}
/// The member `units.github` read by its form alone: no file it names is opened.
fn github_member(g: &Value) -> Result<Github, Failure> {
    let g = g
        .as_object()
        .ok_or_else(|| invalid_member("units.github", "is not an object"))?;
    let mut out = Github::default();
    for (k, v) in g {
        match k.as_str() {
            "lead_app" => out.lead_app = Some(lead_app(v)?),
            "stage_tokens" => {
                let why = "is not 1 to 32 repositories <owner>/<name>, each with a path";
                let m = v.as_object().filter(|m| (1..=32).contains(&m.len()));
                let ok = m.is_some_and(|m| {
                    m.iter()
                        .all(|(r, p)| repository_form(r) && p.as_str().is_some_and(path_form))
                });
                match (m, ok) {
                    (Some(m), true) => out.stage_tokens = m.clone(),
                    _ => return Err(invalid_member("units.github.stage_tokens", why)),
                }
            }
            other => {
                let member = format!("units.github.{other}");
                return Err(invalid_member(&member, "is not a member of this form"));
            }
        }
    }
    Ok(out)
}
/// The member `units.approval` (`specs/ap/policy.md` R20).
#[derive(Clone, Debug)]
#[allow(dead_code, reason = "validated by ap policy check; fields stay typed")]
pub(crate) struct Approval {
    pub by_verifier: bool,
    pub guarded: Vec<String>,
    pub sample: u64,
}
/// `units.approval` read by its form: exactly `contract`, `guarded` and `sample`.
fn approval_member(v: &Value) -> Result<Approval, Failure> {
    let m = v
        .as_object()
        .ok_or_else(|| invalid_member("units.approval", "is not an object"))?;
    for k in m.keys() {
        if !["contract", "guarded", "sample"].contains(&k.as_str()) {
            let member = format!("units.approval.{k}");
            return Err(invalid_member(&member, "is not a member of this form"));
        }
    }
    let by_verifier = match m.get("contract").and_then(Value::as_str) {
        Some("verifier") => true,
        Some("lead") => false,
        _ => {
            return Err(invalid_member(
                "units.approval.contract",
                "is not lead or verifier",
            ));
        }
    };
    let list = m.get("guarded").and_then(Value::as_array);
    let list = list.filter(|l| (1..=100).contains(&l.len()));
    let patterns: Option<Vec<String>> = list.and_then(|l| {
        l.iter()
            .map(|p| p.as_str().filter(|t| review::write_set_pattern(t).grammar))
            .map(|p| p.map(str::to_owned))
            .collect()
    });
    let Some(guarded) = patterns else {
        let why = "is not 1 to 100 patterns of the write set";
        return Err(invalid_member("units.approval.guarded", why));
    };
    let sample = m.get("sample").and_then(Value::as_u64);
    let Some(sample) = sample.filter(|n| (2..=100).contains(n)) else {
        let why = "is not an integer of 2 to 100";
        return Err(invalid_member("units.approval.sample", why));
    };
    Ok(Approval {
        by_verifier,
        guarded,
        sample,
    })
}
/// `units.approval` of the policy, or none (`specs/ap/policy.md` R20).
pub(crate) fn approval(policy: &Value) -> Result<Option<Approval>, Failure> {
    match policy.get("units").and_then(|u| u.get("approval")) {
        None => Ok(None),
        Some(a) => approval_member(a).map(Some),
    }
}
/// The member `units` (`specs/ap/policy.md` R12, R20, R23): the directory and the timeouts by role.
pub(crate) fn units(policy: &Value) -> Result<(String, Map<String, Value>), Failure> {
    let mut timeouts: Map<String, Value> = UNIT_TIMEOUTS
        .iter()
        .map(|(k, t)| ((*k).to_owned(), json!(t)))
        .collect();
    let Some(m) = policy.get("units") else {
        return Ok((UNITS_DIR.to_owned(), timeouts));
    };
    let m = m
        .as_object()
        .ok_or_else(|| invalid_member("units", "is not an object"))?;
    let mut directory = UNITS_DIR.to_owned();
    for (k, v) in m {
        match (k.as_str(), v) {
            ("directory", Value::String(d))
                if d.starts_with('/')
                    && (2..=400).contains(&d.len())
                    && d.bytes().all(|c| (b'!'..=b'~').contains(&c)) =>
            {
                directory = d.clone();
            }
            ("github", g) => {
                github_member(g)?;
            }
            ("approval", a) => {
                approval_member(a)?;
            }
            ("compact_window", n) => {
                if !n
                    .as_u64()
                    .is_some_and(|n| (100_000..=1_000_000).contains(&n))
                {
                    return Err(invalid_member(
                        "units.compact_window",
                        "is not an integer from 100000 to 1000000",
                    ));
                }
            }
            // Retired (`specs/ap/policy.md` R23): admitted, so that a file installed before stays valid.
            ("check_rerun", _) => {}
            ("compact_percent", n) => {
                if !n.as_u64().is_some_and(|n| (1..=100).contains(&n)) {
                    return Err(invalid_member(
                        "units.compact_percent",
                        "is not an integer from 1 to 100",
                    ));
                }
            }
            ("timeouts", Value::Object(t)) => {
                for (name, n) in t {
                    let seconds = n.as_u64().filter(|n| (1..=86_400).contains(n));
                    if !timeouts.contains_key(name) || seconds.is_none() {
                        let member = format!("units.timeouts.{name}");
                        return Err(invalid_member(
                            &member,
                            "is not a timeout of 1 to 86,400 seconds",
                        ));
                    }
                    timeouts.insert(name.clone(), n.clone());
                }
            }
            _ => {
                return Err(invalid_member(
                    &format!("units.{k}"),
                    "is not a member of this form",
                ));
            }
        }
    }
    Ok((directory, timeouts))
}
/// Parse and validate `reviews.models` (`specs/ap/policy.md` R12): 1 to 64 non-empty model names.
pub(crate) fn parse_review_models(v: &Value) -> Result<Vec<String>, Failure> {
    let list = v
        .as_array()
        .filter(|l| (1..=64).contains(&l.len()))
        .ok_or_else(|| invalid_member("reviews.models", "has the wrong form"))?;
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let Some(m) = item.as_str().filter(|m| !m.is_empty()) else {
            return Err(invalid_member("reviews.models", "has the wrong form"));
        };
        out.push(m.to_owned());
    }
    Ok(out)
}
/// The optional `reviews.models` list of a policy JSON object (`specs/ap/policy.md` R12).
pub(crate) fn review_models(policy: &Value) -> Result<Option<Vec<String>>, Failure> {
    match policy
        .get("reviews")
        .and_then(Value::as_object)
        .and_then(|r| r.get("models"))
    {
        None => Ok(None),
        Some(v) => parse_review_models(v).map(Some),
    }
}
/// Parse and validate `reviews.rank` (`specs/ap/policy.md` R12): 1 to 16 groups, highest first,
/// each 1 to 16 model patterns with at most two `*`.
pub(crate) fn parse_review_rank(v: &Value) -> Result<Vec<Vec<String>>, Failure> {
    let groups = v
        .as_array()
        .filter(|l| (1..=16).contains(&l.len()))
        .ok_or_else(|| invalid_member("reviews.rank", "is not an array of 1 to 16 groups"))?;
    let mut out = Vec::with_capacity(groups.len());
    for (i, group) in groups.iter().enumerate() {
        let pats = group
            .as_array()
            .filter(|l| (1..=16).contains(&l.len()))
            .ok_or_else(|| {
                invalid_member(
                    &format!("reviews.rank.{i}"),
                    "is not an array of 1 to 16 model patterns",
                )
            })?;
        let mut parsed = Vec::with_capacity(pats.len());
        for (j, pat) in pats.iter().enumerate() {
            let p = pat
                .as_str()
                .filter(|s| run::model_name(s, true))
                .ok_or_else(|| {
                    invalid_member(
                        &format!("reviews.rank.{i}.{j}"),
                        "is not a valid model pattern",
                    )
                })?;
            parsed.push(p.to_owned());
        }
        out.push(parsed);
    }
    Ok(out)
}
/// The optional `reviews.rank` order of a policy JSON object (`specs/ap/policy.md` R12).
pub(crate) fn review_rank(policy: &Value) -> Result<Option<Vec<Vec<String>>>, Failure> {
    match policy
        .get("reviews")
        .and_then(Value::as_object)
        .and_then(|r| r.get("rank"))
    {
        None => Ok(None),
        Some(v) => parse_review_rank(v).map(Some),
    }
}
/// Parse and validate `reviews.same_family_pairs` (`specs/ap/policy.md` R12): 1 to 16 distinct pairs
/// `[author, reviewer]` of exact model names (no `*`), both admitted by `models.allowed` and matching
/// no pattern of `models.never`, same known family, and when `rank` is present both ranked with the
/// reviewer at or above the author.
pub(crate) fn parse_same_family_pairs(
    v: &Value,
    rank: Option<&[Vec<String>]>,
    models: Option<&Value>,
) -> Result<Vec<(String, String)>, Failure> {
    let pairs = v
        .as_array()
        .filter(|l| (1..=16).contains(&l.len()))
        .ok_or_else(|| {
            invalid_member(
                "reviews.same_family_pairs",
                "is not an array of 1 to 16 pairs",
            )
        })?;
    let allowed = models
        .and_then(|m| m.get("allowed"))
        .and_then(Value::as_array);
    let never = models
        .and_then(|m| m.get("never"))
        .and_then(Value::as_array);
    let mut out = Vec::with_capacity(pairs.len());
    for (i, item) in pairs.iter().enumerate() {
        let pair = item.as_array().filter(|l| l.len() == 2).ok_or_else(|| {
            invalid_member(
                &format!("reviews.same_family_pairs.{i}"),
                "is not a pair of [author, reviewer] model names",
            )
        })?;
        let author = pair[0]
            .as_str()
            .filter(|s| run::model_name(s, false))
            .ok_or_else(|| {
                invalid_member(
                    &format!("reviews.same_family_pairs.{i}.0"),
                    "is not a valid exact model name",
                )
            })?;
        let reviewer = pair[1]
            .as_str()
            .filter(|s| run::model_name(s, false))
            .ok_or_else(|| {
                invalid_member(
                    &format!("reviews.same_family_pairs.{i}.1"),
                    "is not a valid exact model name",
                )
            })?;
        for (j, model) in [(0, author), (1, reviewer)] {
            if !allowed.is_some_and(|a| a.iter().any(|m| m == model)) {
                return Err(invalid_member(
                    &format!("reviews.same_family_pairs.{i}.{j}"),
                    "names a model that is not in models.allowed",
                ));
            }
            if never
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|pattern| run::glob(pattern, model))
            {
                return Err(invalid_member(
                    &format!("reviews.same_family_pairs.{i}.{j}"),
                    "names a model that matches models.never",
                ));
            }
        }
        let (Some(af), Some(rf)) = (review::family_of(author), review::family_of(reviewer)) else {
            return Err(invalid_member(
                &format!("reviews.same_family_pairs.{i}"),
                "holds a model of an unknown family",
            ));
        };
        if af != rf {
            return Err(invalid_member(
                &format!("reviews.same_family_pairs.{i}"),
                "pairs models of different families",
            ));
        }
        if let Some(groups) = rank {
            let (Some(ar), Some(rr)) = (rank_of(groups, author), rank_of(groups, reviewer)) else {
                return Err(invalid_member(
                    &format!("reviews.same_family_pairs.{i}"),
                    "holds an unranked model",
                ));
            };
            if rr > ar {
                return Err(invalid_member(
                    &format!("reviews.same_family_pairs.{i}"),
                    "reviewer stands below author in reviews.rank",
                ));
            }
        }
        if out
            .iter()
            .any(|(a, rev): &(String, String)| a == author && rev == reviewer)
        {
            return Err(invalid_member(
                &format!("reviews.same_family_pairs.{i}"),
                "names a pair given twice",
            ));
        }
        out.push((author.to_owned(), reviewer.to_owned()));
    }
    Ok(out)
}
/// The optional `reviews.same_family_pairs` list of a policy JSON object (`specs/ap/policy.md` R12).
pub(crate) fn same_family_pairs(policy: &Value) -> Result<Option<Vec<(String, String)>>, Failure> {
    let Some(v) = policy
        .get("reviews")
        .and_then(Value::as_object)
        .and_then(|r| r.get("same_family_pairs"))
    else {
        return Ok(None);
    };
    let rank = review_rank(policy)?;
    parse_same_family_pairs(v, rank.as_deref(), policy.get("models")).map(Some)
}
/// The 0-based group index of `model` in `groups` (0 is highest), or `None` if unranked.
pub(crate) fn rank_of(groups: &[Vec<String>], model: &str) -> Option<usize> {
    groups
        .iter()
        .position(|g| g.iter().any(|pat| run::glob(pat, model)))
}
/// The member `reviews` of the host's policy file, each member checked (`specs/ap/policy.md` R12);
/// empty without a file or without the member.
pub(crate) fn reviews_policy(s: &impl System) -> Result<Map<String, Value>, Failure> {
    let Some(file) = s.policy_file() else {
        return Ok(Map::new());
    };
    let Some(path) = file.to_str() else {
        let missing =
            std::fs::metadata(&file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        return match missing {
            true => Ok(Map::new()),
            false => Err(invalid_member("file", "path is not valid UTF-8")),
        };
    };
    let bytes = match s.read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(_) => return Err(invalid_member("file", "is unreadable")),
    };
    let v: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid_member("file", "is not JSON"))?;
    let v = v.as_object();
    let policy_obj = v.ok_or_else(|| invalid_member("file", "is not one JSON object"))?;
    let reviews = match policy_obj.get("reviews") {
        None => return Ok(Map::new()),
        Some(r) => r
            .as_object()
            .ok_or_else(|| invalid_member("reviews", "is not an object"))?,
    };
    for (k, v) in reviews {
        let word = v.as_str().filter(|w| !w.is_empty());
        let ok = match k.as_str() {
            "runtime" | "model" | "effort" | "permission_mode" | "task" => word.is_some(),
            "account" => word.is_some_and(|p| Path::new(p).is_absolute() && !p.contains('\0')),
            "compact_window" => v
                .as_u64()
                .is_some_and(|n| (100_000..=1_000_000).contains(&n)),
            "compact_percent" => v.as_u64().is_some_and(|n| (1..=100).contains(&n)),
            "next_accounts" => v.as_array().is_some_and(|l| {
                (1..=4).contains(&l.len())
                    && l.iter().all(|p| {
                        p.as_str()
                            .is_some_and(|p| Path::new(p).is_absolute() && !p.contains('\0'))
                    })
            }),
            "models" => {
                parse_review_models(v)?;
                true
            }
            "rank" => {
                parse_review_rank(v)?;
                true
            }
            "same_family_pairs" => {
                let rank = reviews.get("rank").map(parse_review_rank).transpose()?;
                parse_same_family_pairs(v, rank.as_deref(), policy_obj.get("models"))?;
                true
            }
            "directory" => word.is_some_and(|d| {
                d.starts_with('/')
                    && (2..=400).contains(&d.len())
                    && d.bytes().all(|c| (b'!'..=b'~').contains(&c))
            }),
            _ => {
                return Err(invalid_member(
                    &format!("reviews.{k}"),
                    "is not a member of reviews",
                ));
            }
        };
        if !ok {
            return Err(invalid_member(
                &format!("reviews.{k}"),
                "has the wrong form",
            ));
        }
    }
    Ok(reviews.clone())
}

/// Default required-check wait timeout in minutes for `ap merge` (`specs/ap/merge.md` R7).
pub const DEFAULT_MERGE_CHECK_MINUTES: u64 = 90;

/// The optional top-level `merge` member of the host's policy file (`specs/ap/merge.md`,
/// `specs/ap/policy.md` R12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergePolicy {
    pub check_minutes: u64,
}

impl Default for MergePolicy {
    fn default() -> Self {
        Self {
            check_minutes: DEFAULT_MERGE_CHECK_MINUTES,
        }
    }
}

/// Reads the optional top-level `merge` member of a policy JSON object (`check_minutes` in
/// `1..=1440`, default 90 when absent).
pub fn merge(policy: &Value) -> Result<MergePolicy, Failure> {
    let invalid = |detail: String| fail("policy_invalid", "policy", json!(detail));
    let Some(m) = policy.get("merge") else {
        return Ok(MergePolicy::default());
    };
    let m = m
        .as_object()
        .ok_or_else(|| invalid("merge is not an object".to_owned()))?;
    if let Some(k) = m.keys().find(|k| k.as_str() != "check_minutes") {
        return Err(invalid(format!("merge.{k} is not a member of merge")));
    }
    let check_minutes = match m.get("check_minutes") {
        None => DEFAULT_MERGE_CHECK_MINUTES,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=1440).contains(n))
            .ok_or_else(|| {
                invalid("merge.check_minutes is not an integer from 1 to 1440".to_owned())
            })?,
    };
    Ok(MergePolicy { check_minutes })
}

/// The lead roles `roles` may name (R25).
const ROLE_NAMES: [&str; 3] = ["program_lead", "execution_lead", "exception_lead"];
/// The members of one entry of `roles` (R25).
const ROLE_MEMBERS: [&str; 6] = [
    "context_window",
    "compact_at",
    "denied_tools",
    "limits",
    "effort",
    "models",
];
/// The CLIs of a list of pairs of `roles.<role>.models` and `ontology.qualified` (R25).
const PAIR_CLIS: [&str; 3] = ["claude", "agy", "codex"];
/// The CLIs of `scheduling.lead_preference`: `codex` is refused until a later change lifts it (R25).
const LEAD_CLIS: [&str; 2] = ["claude", "agy"];
/// The most pairs of a list of pairs (R25).
const PAIRS_MOST: usize = 20;
/// The most entries of `roles.<role>.denied_tools` (R25).
const DENIED_MOST: usize = 64;

/// A `[cli, model]` pair of a list of pairs (R25).
pub type Pair = (String, String);

/// One entry of the member `roles` (R25).
#[derive(Clone, Debug, PartialEq)]
pub struct RolePolicy {
    pub context_window: u64,
    pub compact_at: f64,
    pub denied_tools: Vec<String>,
    pub limits: Option<String>,
    pub effort: Option<String>,
    pub models: Vec<Pair>,
}

fn invalid(detail: String) -> Failure {
    fail("policy_invalid", "policy", json!(detail))
}

fn invalid_member(member: &str, why: &str) -> Failure {
    invalid(format!("{member} {why}"))
}

/// The policy file as one JSON object; None when the host names none or it does not exist.
pub(crate) fn policy(s: &impl System) -> Result<Option<Value>, Failure> {
    let Some(file) = s.policy_file() else {
        return Ok(None);
    };
    let Some(path) = file.to_str() else {
        return Err(invalid_member("file", "path is not valid UTF-8"));
    };
    let bytes = match s.read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(invalid_member("file", "is unreadable")),
    };
    let v: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid_member("file", "is not JSON"))?;
    match v.is_object() {
        true => Ok(Some(v)),
        false => Err(invalid_member("file", "is not one JSON object")),
    }
}

pub(crate) fn slice_ok(name: &str) -> bool {
    name.strip_suffix(".slice").is_some_and(|n| {
        (1..=32).contains(&n.len())
            && n.bytes()
                .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase())
    })
}

fn prefix_ok(p: &str) -> bool {
    (1..=16).contains(&p.len())
        && p.starts_with(|c: char| c.is_ascii_lowercase())
        && !p.ends_with('-')
        && p.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// The member `work` of the policy file.
#[allow(dead_code, reason = "validated by ap policy check; fields stay typed")]
pub(crate) struct Work {
    slots: usize,
    slice: String,
    pub(crate) prefix: String,
    /// Optional `credit_pool` key gated via `sql_pace` (`work@56`).
    pacing_pool: Option<String>,
}

/// The member `work` as the policy check reads it; None when the policy has none.
pub(crate) fn work(policy: &Value) -> Result<Option<Work>, Failure> {
    let Some(w) = policy.get("work") else {
        return Ok(None);
    };
    let w = w
        .as_object()
        .ok_or_else(|| invalid_member("work", "is not an object"))?;
    if let Some(k) = w
        .keys()
        .find(|k| !["slots", "slice", "prefix", "pacing_pool"].contains(&k.as_str()))
    {
        return Err(invalid_member(
            "work",
            &format!("holds the member {k}, which is not read"),
        ));
    }
    let slots = match w.get("slots") {
        None => 3,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=16).contains(n))
            .ok_or_else(|| invalid_member("work.slots", "is not an integer from 1 to 16"))?
            as usize,
    };
    let text = |k: &str, ok: fn(&str) -> bool, default: &str, why: &str| match w.get(k) {
        None => Ok(default.to_owned()),
        Some(v) => v
            .as_str()
            .filter(|t| ok(t))
            .map(str::to_owned)
            .ok_or_else(|| invalid_member(&format!("work.{k}"), why)),
    };
    let form =
        "is not 1 to 16 characters of a-z0-9- that begin with a letter and do not end with -";
    let slice = text(
        "slice",
        slice_ok,
        "agents.slice",
        "is not a slice name of a-z0-9 and .slice",
    )?;
    let prefix = text("prefix", prefix_ok, "ap-unit", form)?;
    let pacing_pool = match w.get("pacing_pool") {
        None => None,
        Some(v) => {
            let p = v
                .as_str()
                .filter(|t| {
                    !t.is_empty()
                        && t.len() <= 80
                        && t.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                })
                .ok_or_else(|| {
                    invalid_member(
                        "work.pacing_pool",
                        "is not 1 to 80 bytes of A-Z, a-z, 0-9, -, _, .",
                    )
                })?;
            Some(p.to_owned())
        }
    };
    Ok(Some(Work {
        slots,
        slice,
        prefix,
        pacing_pool,
    }))
}

/// Inline host CPU load configuration (`quota` member of policy.json).
#[allow(dead_code, reason = "validated by ap policy check; fields stay typed")]
pub(crate) struct QuotaConfig {
    pub(crate) slice: String,
    pub(crate) busy_limit: i64,
    pub(crate) floor: i64,
    /// Per cent of one CPU: the slice's ceiling.
    pub(crate) ceiling: i64,
    /// Per cent of all CPUs kept under the ceiling.
    pub(crate) margin: i64,
}

fn quota_number(
    o: &Map<String, Value>,
    key: &str,
    default: i64,
    range: (i64, i64),
) -> Result<i64, Failure> {
    let bad = || {
        invalid_member(
            &format!("quota.{key}"),
            &format!("is not an integer from {} to {}", range.0, range.1),
        )
    };
    o.get(key).map_or(Ok(default), |v| {
        v.as_i64()
            .filter(|n| (range.0..=range.1).contains(n))
            .ok_or_else(bad)
    })
}

/// The policy's `quota` member: None without a file or member.
pub(crate) fn quota_config(s: &impl System) -> Result<Option<QuotaConfig>, Failure> {
    let Some(file) = s.policy_file() else {
        return Ok(None);
    };
    let path = file
        .to_str()
        .ok_or_else(|| invalid_member("file", "path is not valid UTF-8"))?;
    let bytes = match s.read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(invalid_member("file", "is unreadable")),
    };
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid_member("file", "is not JSON"))?;
    let object = value
        .as_object()
        .ok_or_else(|| invalid_member("file", "is not one JSON object"))?;
    let Some(q) = object.get("quota") else {
        return Ok(None);
    };
    let q = q
        .as_object()
        .ok_or_else(|| invalid_member("quota", "is not an object"))?;
    if let Some(key) = q
        .keys()
        .find(|k| !["slice", "busy_limit", "margin", "ceiling", "floor"].contains(&k.as_str()))
    {
        return Err(invalid_member(
            "quota",
            &format!("holds the member {key}, which is not read"),
        ));
    }
    let slice = q
        .get("slice")
        .and_then(Value::as_str)
        .filter(|n| slice_ok(n))
        .ok_or_else(|| invalid_member("quota.slice", "is not a slice name of a-z0-9 and .slice"))?;
    let ceiling = quota_number(q, "ceiling", 170, (10, 6_400))?;
    let margin = quota_number(q, "margin", 5, (0, 50))?;
    Ok(Some(QuotaConfig {
        slice: slice.to_owned(),
        busy_limit: quota_number(q, "busy_limit", 85, (10, 100))?,
        floor: quota_number(q, "floor", 60.min(ceiling), (10, ceiling))?,
        ceiling,
        margin,
    }))
}

/// The required suite name for `ontology.qualified` (R25).
pub const ONTOLOGY_SUITE: &str = "oec-design-briefs";
/// The default (and minimum) qualification bar in basis points for `ontology.qualified` (R25).
pub const DEFAULT_ONTOLOGY_BAR_BPS: u64 = 8_000;
/// The most entries of `ontology.evidence` (R25).
const EVIDENCE_MOST: usize = 64;
/// The members of `ontology` (R25).
const ONTOLOGY_MEMBERS: [&str; 4] = ["qualified", "suite", "bar_bps", "evidence"];
/// The members of one entry of `ontology.evidence` (R25).
const EVIDENCE_MEMBERS: [&str; 3] = ["pair", "eval_run", "score_bps"];

/// One entry of `ontology.evidence` (R25).
#[derive(Clone, Debug, PartialEq, Eq)]
struct OntologyEvidence {
    pair: Pair,
    eval_run: String,
    score_bps: u64,
}

/// Parsed `ontology` member (R25).
#[derive(Clone, Debug, PartialEq, Eq)]
struct OntologyPolicy {
    qualified: Vec<Pair>,
    bar_bps: u64,
    evidence: Vec<OntologyEvidence>,
}

/// The list of pairs `v` at the member `at`, each `<cli>` one of `clis` (R25).
fn pairs(policy: &Value, at: &str, v: &Value, clis: &[&str]) -> Result<Vec<Pair>, Failure> {
    pairs_with_min(policy, at, v, clis, 1)
}

/// The list of pairs `v` at the member `at`, with `min_len..=PAIRS_MOST` entries (R25).
fn pairs_with_min(
    policy: &Value,
    at: &str,
    v: &Value,
    clis: &[&str],
    min_len: usize,
) -> Result<Vec<Pair>, Failure> {
    let list = v
        .as_array()
        .filter(|l| l.len() >= min_len && l.len() <= PAIRS_MOST);
    let list = list.ok_or_else(|| {
        invalid(format!(
            "{at} is not a list of {min_len} to {PAIRS_MOST} [cli, model] pairs"
        ))
    })?;
    let allowed = policy["models"]["allowed"].as_array();
    let never = policy["models"]["never"].as_array();
    let mut out: Vec<Pair> = vec![];
    for (i, p) in list.iter().enumerate() {
        let pair = p
            .as_array()
            .filter(|p| p.len() == 2)
            .and_then(|p| Some((p[0].as_str()?, p[1].as_str()?)));
        let Some((cli, model)) = pair else {
            return Err(invalid(format!(
                "{at}.{i} is not a [cli, model] pair of two strings"
            )));
        };
        if !clis.contains(&cli) {
            let names = clis.join(", ");
            return Err(invalid(format!(
                "{at}.{i} names a cli that is not one of {names}"
            )));
        }
        if !allowed.is_some_and(|a| a.iter().any(|m| m == model)) {
            return Err(invalid(format!(
                "{at}.{i} names a model that is not in models.allowed"
            )));
        }
        let mut patterns = never.into_iter().flatten().filter_map(Value::as_str);
        if patterns.any(|pattern| run::glob(pattern, model)) {
            return Err(invalid(format!(
                "{at}.{i} names a model that matches models.never"
            )));
        }
        if out.iter().any(|(c, m)| c == cli && m == model) {
            return Err(invalid(format!("{at}.{i} names a pair given twice")));
        }
        out.push((cli.to_owned(), model.to_owned()));
    }
    Ok(out)
}

/// The object of the member `name`, with only the members `members` (R25); none when absent.
fn member_object<'a>(
    policy: &'a Value,
    name: &str,
    members: &[&str],
) -> Result<Option<&'a serde_json::Map<String, Value>>, Failure> {
    let Some(m) = policy.get(name) else {
        return Ok(None);
    };
    let m = m
        .as_object()
        .ok_or_else(|| invalid(format!("{name} is not an object")))?;
    if let Some(k) = m.keys().find(|k| !members.contains(&k.as_str())) {
        return Err(invalid(format!("{name}.{k} is not a member of {name}")));
    }
    Ok(Some(m))
}

/// The roles `stage_tokens` may name (`specs/ap/policy.md` R29).
pub const STAGE_TOKEN_ROLES: [&str; 5] = ["implementer", "fixer", "verifier", "reviewer", "writer"];
/// The least and the most a ceiling of `stage_tokens` may be (R29).
const STAGE_TOKENS_RANGE: std::ops::RangeInclusive<u64> = 1_000_000..=2_000_000_000;

/// The optional top-level member `stage_tokens` (R29): the token ceiling of a stage run by role, in
/// the order of the keys. Absent: no ceiling for any role. Any other form is `policy_invalid`, the
/// detail beginning with `stage_tokens`.
pub fn stage_tokens(policy: &Value) -> Result<Vec<(String, u64)>, Failure> {
    let Some(all) = member_object(policy, "stage_tokens", &STAGE_TOKEN_ROLES)? else {
        return Ok(vec![]);
    };
    all.iter()
        .map(
            |(role, v)| match v.as_u64().filter(|n| STAGE_TOKENS_RANGE.contains(n)) {
                Some(n) => Ok((role.clone(), n)),
                None => Err(invalid(format!(
                    "stage_tokens.{role} is not an integer from 1000000 to 2000000000"
                ))),
            },
        )
        .collect()
}

/// The path of a repository's own front-end list (`specs/ap/policy.md` R31, `specs/ap/run.md` R92).
pub const FRONT_END_LIST_PATH: &str = "ci/front-end.json";
/// The line shown when a non-writer touches a front-end file (`specs/ap/run.md` R92).
pub fn front_end_refusal_line(writers: &[String]) -> String {
    let who = writers.join(", ");
    let verb = if writers.len() == 1 { "makes" } else { "make" };
    format!(
        "Only {who} {verb} what a person sees. Cut the order: this part to {who}, the rest stays."
    )
}
/// The top-level member `front_end` (`specs/ap/policy.md` R31).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontEnd {
    pub writers: Vec<String>,
    pub paths: Vec<String>,
}
/// Whether `pat` is a valid front-end glob (`specs/ap/policy.md` R31).
pub fn front_end_glob_ok(pat: &str) -> bool {
    if pat.is_empty() || pat.len() > 200 {
        return false;
    }
    if pat.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    if pat.starts_with('/') || pat.ends_with('/') {
        return false;
    }
    pat.split('/').all(|seg| {
        !seg.is_empty() && seg != "." && seg != ".." && (seg == "**" || !seg.contains("**"))
    })
}
fn seg_matches(pat: &str, text: &str) -> bool {
    let (pb, tb) = (pat.as_bytes(), text.as_bytes());
    let (mut pi, mut ti, mut star, mut mark) = (0usize, 0usize, None, 0usize);
    while ti < tb.len() {
        if pi < pb.len() && pb[pi] == b'*' {
            star = Some(pi);
            pi += 1;
            mark = ti;
        } else if pi < pb.len() && pb[pi] == tb[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < pb.len() && pb[pi] == b'*' {
        pi += 1;
    }
    pi == pb.len()
}
/// Front-end glob matcher (`specs/ap/policy.md` R31): `**` crosses folders, a leading `**/` may be
/// empty, `*` stays in its segment.
pub fn front_end_matches(pattern: &str, path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') {
        return false;
    }
    let ps: Vec<&str> = pattern.split('/').collect();
    let ts: Vec<&str> = path.split('/').collect();
    let (n, m) = (ps.len(), ts.len());
    let mut dp = vec![vec![false; m + 1]; n + 1];
    dp[n][m] = true;
    for i in (0..n).rev() {
        if ps[i] == "**" {
            for j in (0..=m).rev() {
                dp[i][j] = if i == n - 1 {
                    j < m
                } else {
                    dp[i + 1][j] || (j < m && dp[i][j + 1])
                };
            }
        } else {
            for j in (0..m).rev() {
                if seg_matches(ps[i], ts[j]) && dp[i + 1][j + 1] {
                    dp[i][j] = true;
                }
            }
        }
    }
    dp[0][0]
}
/// The optional top-level member `front_end` (`specs/ap/policy.md` R31). Absent: `Ok(None)`. Any
/// other form is `policy_invalid`, detail beginning with `front_end`.
pub fn front_end(policy: &Value) -> Result<Option<FrontEnd>, Failure> {
    let Some(obj) = member_object(policy, "front_end", &["writers", "paths"])? else {
        return Ok(None);
    };
    let writers = obj
        .get("writers")
        .and_then(Value::as_array)
        .filter(|a| (1..=8).contains(&a.len()))
        .ok_or_else(|| invalid("front_end.writers is not an array of 1 to 8 model names".into()))?;
    let allowed = policy["models"]["allowed"].as_array();
    let never = policy["models"]["never"].as_array();
    let mut out_writers = Vec::with_capacity(writers.len());
    for (i, v) in writers.iter().enumerate() {
        let Some(name) = v.as_str().filter(|n| run::model_name(n, false)) else {
            return Err(invalid(format!(
                "front_end.writers.{i} is not a model name"
            )));
        };
        if !allowed.is_some_and(|a| a.iter().any(|m| m == name)) {
            return Err(invalid(format!(
                "front_end.writers.{i} is not in models.allowed"
            )));
        }
        let mut pats = never.into_iter().flatten().filter_map(Value::as_str);
        if pats.any(|pat| run::glob(pat, name)) {
            return Err(invalid(format!(
                "front_end.writers.{i} matches models.never"
            )));
        }
        out_writers.push(name.to_owned());
    }
    let paths = obj
        .get("paths")
        .and_then(Value::as_array)
        .filter(|a| (1..=64).contains(&a.len()))
        .ok_or_else(|| invalid("front_end.paths is not an array of 1 to 64 globs".into()))?;
    let mut out_paths = Vec::with_capacity(paths.len());
    for (i, v) in paths.iter().enumerate() {
        let Some(pat) = v.as_str().filter(|p| front_end_glob_ok(p)) else {
            return Err(invalid(format!("front_end.paths.{i} is not a valid glob")));
        };
        out_paths.push(pat.to_owned());
    }
    Ok(Some(FrontEnd {
        writers: out_writers,
        paths: out_paths,
    }))
}

/// The optional top-level member `lead_planners` (`specs/ap/policy.md` Interface, R12, R26):
/// exact model IDs admitted at launch as AGY Lead planners. Absent: `Ok(None)`. Any other form
/// (non-object, unknown key, missing `agy` or `models`, empty list, >8 entries, wildcard/invalid
/// name, ASCII case-insensitive duplicate, absent or non-string-array `models.never`, or ASCII
/// case-insensitive match in `models.never`) is `policy_invalid`, detail beginning with
/// `lead_planners`.
pub fn lead_planners(policy: &Value) -> Result<Option<Vec<String>>, Failure> {
    let Some(obj) = member_object(policy, "lead_planners", &["agy"])? else {
        return Ok(None);
    };
    let Some(agy_val) = obj.get("agy") else {
        return Err(invalid("lead_planners.agy is missing".into()));
    };
    let agy = agy_val
        .as_object()
        .ok_or_else(|| invalid("lead_planners.agy is not an object".into()))?;
    if let Some(k) = agy.keys().find(|k| k.as_str() != "models") {
        return Err(invalid(format!(
            "lead_planners.agy.{k} is not a member of lead_planners.agy"
        )));
    }
    let models = agy
        .get("models")
        .and_then(Value::as_array)
        .filter(|a| (1..=8).contains(&a.len()))
        .ok_or_else(|| {
            invalid("lead_planners.agy.models is not an array of 1 to 8 model names".into())
        })?;
    let never = policy
        .get("models")
        .and_then(|m| m.get("never"))
        .and_then(Value::as_array)
        .filter(|a| a.iter().all(Value::is_string))
        .ok_or_else(|| {
            invalid("lead_planners requires models.never to be an array of strings".into())
        })?;
    let never_lower: Vec<String> = never
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_ascii_lowercase)
        .collect();
    let mut out = Vec::with_capacity(models.len());
    let mut seen = Vec::with_capacity(models.len());
    for (i, v) in models.iter().enumerate() {
        let Some(name) = v.as_str().filter(|n| run::model_name(n, false)) else {
            return Err(invalid(format!(
                "lead_planners.agy.models.{i} is not a valid exact model name"
            )));
        };
        let lower = name.to_ascii_lowercase();
        if seen.contains(&lower) {
            return Err(invalid(format!(
                "lead_planners.agy.models.{i} names a model given twice"
            )));
        }
        if never_lower.iter().any(|pat| run::glob(pat, &lower)) {
            return Err(invalid(format!(
                "lead_planners.agy.models.{i} matches models.never"
            )));
        }
        seen.push(lower);
        out.push(name.to_owned());
    }
    Ok(Some(out))
}

/// The optional top-level member `roles` (R25): each lead role's entry, in the order of the keys.
pub fn roles(policy: &Value) -> Result<Vec<(String, RolePolicy)>, Failure> {
    let Some(all) = member_object(policy, "roles", &ROLE_NAMES)? else {
        return Ok(vec![]);
    };
    let mut out = vec![];
    for (name, v) in all {
        let at = format!("roles.{name}");
        let o = v
            .as_object()
            .ok_or_else(|| invalid(format!("{at} is not an object")))?;
        if let Some(k) = o.keys().find(|k| !ROLE_MEMBERS.contains(&k.as_str())) {
            return Err(invalid(format!("{at}.{k} is not a member of a role")));
        }
        let context_window = o.get("context_window").and_then(Value::as_u64);
        let context_window = context_window
            .filter(|n| (50_000..=2_000_000).contains(n))
            .ok_or_else(|| {
                invalid(format!(
                    "{at}.context_window is not an integer from 50000 to 2000000"
                ))
            })?;
        let compact_at = o.get("compact_at").and_then(Value::as_f64);
        let compact_at = compact_at
            .filter(|f| f.is_finite() && (0.5..=0.98).contains(f))
            .ok_or_else(|| invalid(format!("{at}.compact_at is not a number from 0.5 to 0.98")))?;
        let denied_tools = match o.get("denied_tools") {
            None => vec![],
            Some(d) => {
                let list = d.as_array().filter(|l| {
                    l.len() <= DENIED_MOST
                        && l.iter().all(|w| w.as_str().is_some_and(|w| !w.is_empty()))
                });
                let list = list.ok_or_else(|| {
                    invalid(format!(
                        "{at}.denied_tools is not a list of at most 64 non-empty strings"
                    ))
                })?;
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            }
        };
        let limits = match o.get("limits") {
            None => None,
            Some(l) => Some(
                l.as_str()
                    .filter(|l| !l.is_empty() && l.len() <= 200 && !l.contains(".."))
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        invalid(format!(
                            "{at}.limits is not a non-empty string of at most 200 bytes without .."
                        ))
                    })?,
            ),
        };
        let effort = match o.get("effort") {
            None => None,
            Some(e) => Some(
                e.as_str()
                    .filter(|e| matches!(*e, "low" | "medium" | "high"))
                    .map(str::to_owned)
                    .ok_or_else(|| invalid(format!("{at}.effort is not low, medium or high")))?,
            ),
        };
        let models = match o.get("models") {
            None => vec![],
            Some(m) => pairs(policy, &format!("{at}.models"), m, &PAIR_CLIS)?,
        };
        let role = RolePolicy {
            context_window,
            compact_at,
            denied_tools,
            limits,
            effort,
            models,
        };
        out.push((name.clone(), role));
    }
    Ok(out)
}

/// Parses and validates the optional top-level member `ontology` (R25).
fn parse_ontology(policy: &Value) -> Result<Option<OntologyPolicy>, Failure> {
    let Some(o) = member_object(policy, "ontology", &ONTOLOGY_MEMBERS)? else {
        return Ok(None);
    };
    let q = o.get("qualified").unwrap_or(&Value::Null);
    let qualified = pairs_with_min(policy, "ontology.qualified", q, &PAIR_CLIS, 0)?;
    match o.get("suite") {
        Some(s) => {
            let ok = s
                .as_str()
                .is_some_and(|t| !t.is_empty() && t.len() <= 80 && !t.contains(".."));
            if !ok {
                return Err(invalid(
                    "ontology.suite is not a non-empty string of at most 80 bytes without .."
                        .to_owned(),
                ));
            }
            if !qualified.is_empty() && s.as_str() != Some(ONTOLOGY_SUITE) {
                return Err(invalid(format!(
                    "ontology.suite must equal {ONTOLOGY_SUITE} when ontology.qualified is non-empty"
                )));
            }
        }
        None if !qualified.is_empty() => {
            return Err(invalid(format!(
                "ontology.suite is required and must equal {ONTOLOGY_SUITE} when ontology.qualified is non-empty"
            )));
        }
        None => {}
    }
    let bar_bps = match o.get("bar_bps") {
        None => DEFAULT_ONTOLOGY_BAR_BPS,
        Some(v) => v
            .as_u64()
            .filter(|n| (DEFAULT_ONTOLOGY_BAR_BPS..=10_000).contains(n))
            .ok_or_else(|| {
                invalid(format!(
                    "ontology.bar_bps is not an integer from {DEFAULT_ONTOLOGY_BAR_BPS} to 10000"
                ))
            })?,
    };
    let evidence = match o.get("evidence") {
        None => vec![],
        Some(v) => {
            let list = v
                .as_array()
                .filter(|l| l.len() <= EVIDENCE_MOST)
                .ok_or_else(|| {
                    invalid(format!(
                        "ontology.evidence is not a list of at most {EVIDENCE_MOST} entries"
                    ))
                })?;
            let mut out: Vec<OntologyEvidence> = Vec::with_capacity(list.len());
            for (i, entry) in list.iter().enumerate() {
                let at = format!("ontology.evidence.{i}");
                let obj = entry
                    .as_object()
                    .ok_or_else(|| invalid(format!("{at} is not an object")))?;
                if let Some(k) = obj.keys().find(|k| !EVIDENCE_MEMBERS.contains(&k.as_str())) {
                    return Err(invalid(format!("{at}.{k} is not a member of evidence")));
                }
                let pair = obj
                    .get("pair")
                    .and_then(Value::as_array)
                    .filter(|p| p.len() == 2)
                    .and_then(|p| Some((p[0].as_str()?, p[1].as_str()?)))
                    .filter(|(c, m)| PAIR_CLIS.contains(c) && !m.is_empty())
                    .map(|(c, m)| (c.to_owned(), m.to_owned()))
                    .ok_or_else(|| invalid(format!("{at}.pair is not a [cli, model] pair")))?;
                if out.iter().any(|e| e.pair == pair) {
                    return Err(invalid(format!("{at}.pair is named twice")));
                }
                let eval_run = obj
                    .get("eval_run")
                    .and_then(Value::as_str)
                    .filter(|k| key_form(k))
                    .map(str::to_owned)
                    .ok_or_else(|| invalid(format!("{at}.eval_run is not an eval_run key")))?;
                let score_bps = obj
                    .get("score_bps")
                    .and_then(Value::as_u64)
                    .filter(|n| *n <= 10_000)
                    .ok_or_else(|| {
                        invalid(format!("{at}.score_bps is not an integer from 0 to 10000"))
                    })?;
                out.push(OntologyEvidence {
                    pair,
                    eval_run,
                    score_bps,
                });
            }
            out
        }
    };
    for (i, pair) in qualified.iter().enumerate() {
        let Some(ev) = evidence.iter().find(|e| &e.pair == pair) else {
            return Err(invalid(format!(
                "ontology.qualified.{i} has no eval_run evidence"
            )));
        };
        if ev.score_bps < bar_bps {
            return Err(invalid(format!(
                "ontology.qualified.{i} has score_bps {} under bar_bps {bar_bps} ({})",
                ev.score_bps, ev.eval_run
            )));
        }
    }
    Ok(Some(OntologyPolicy {
        qualified,
        bar_bps,
        evidence,
    }))
}

/// The optional top-level member `ontology` (R25): its `qualified` pairs, none when absent.
/// Empty `qualified` is allowed so schema units keep `routing.map.schema` until a model qualifies.
/// Every pair in `qualified` must have matching `evidence` with `score_bps >= bar_bps` (>= 8000)
/// and `suite == "oec-design-briefs"`.
pub fn ontology(policy: &Value) -> Result<Option<Vec<Pair>>, Failure> {
    Ok(parse_ontology(policy)?.map(|o| o.qualified))
}

/// Checks that `routing.map.schema` exists and only names pairs in `ontology.qualified` when it is
/// non-empty and `routing` is present (R25). Absent `routing` or empty `qualified` passes.
pub fn check_ontology_routing_schema(policy: &Value, qualified: &[Pair]) -> Result<(), Failure> {
    if qualified.is_empty() || policy.get("routing").is_none() {
        return Ok(());
    }
    let Some(schema_row) = policy
        .pointer("/routing/map/schema")
        .and_then(Value::as_object)
    else {
        return Err(invalid("routing.map.schema is missing".to_owned()));
    };
    for size in ["small", "large"] {
        let Some(roles) = schema_row.get(size).and_then(Value::as_object) else {
            continue;
        };
        for role in ["implementer", "verifier"] {
            let pair = roles
                .get(role)
                .and_then(Value::as_array)
                .filter(|p| p.len() == 2)
                .and_then(|p| Some((p[0].as_str()?, p[1].as_str()?)));
            if let Some((cli, model)) = pair
                && !qualified.iter().any(|(c, m)| c == cli && m == model)
            {
                return Err(invalid(format!(
                    "routing.map.schema.{size}.{role} is not in ontology.qualified"
                )));
            }
        }
    }
    Ok(())
}

/// The optional top-level member `scheduling` (R25): its `lead_preference` pairs, never `codex`.
pub fn scheduling(policy: &Value) -> Result<Option<Vec<Pair>>, Failure> {
    let Some(o) = member_object(policy, "scheduling", &["lead_preference"])? else {
        return Ok(None);
    };
    let l = o.get("lead_preference").unwrap_or(&Value::Null);
    pairs(policy, "scheduling.lead_preference", l, &LEAD_CLIS).map(Some)
}

/// Whether `ap deliver` may install the release that a train's run built (`specs/ap/deliver.md` R87): the
/// optional top-level member `deliver` with the one member `train_release`, a boolean. Absent: no.
pub fn train_release(policy: &Value) -> Result<bool, Failure> {
    let Some(o) = member_object(policy, "deliver", &["train_release"])? else {
        return Ok(false);
    };
    match o.get("train_release") {
        None => Ok(false),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| invalid("deliver.train_release is not a boolean".to_owned())),
    }
}
/// The path of the host's policy file in this repository (R27, R28).
pub const POLICY_SOURCE: &str = "host/etc/agent-platform/policy.json";
/// The owner lists: a change needs an owner request (R26).
const OWNER_LISTS: [&str; 9] = [
    "models.allowed",
    "models.never",
    "routing.map",
    "quota_routing.tiers",
    "reviews.models",
    "reviews.rank",
    "reviews.same_family_pairs",
    "front_end",
    "lead_planners",
];
/// The most bytes of a key of `--request` or `--eval-run` (R26).
const KEY_MOST: usize = 120;

/// The guarded members that differ between two policies (R26).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// The owner lists that changed.
    pub owner: Vec<String>,
    /// The qualification lists that changed: `ontology.qualified`, `roles.<role>.models`.
    pub qualification: Vec<String>,
}
impl Changes {
    /// Whether no guarded member changed.
    pub fn is_empty(&self) -> bool {
        self.owner.is_empty() && self.qualification.is_empty()
    }
    /// Every changed member, the owner lists first.
    pub fn all(&self) -> Vec<String> {
        self.owner
            .iter()
            .chain(&self.qualification)
            .cloned()
            .collect()
    }
}
/// The member at the dotted `path` of `v`: none when a step is not an object or lacks the key.
fn member_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, k| v.as_object()?.get(*k))
}
/// The canonical JSON of a member (keys sorted, no space), none when absent (R26).
fn canonical(v: Option<&Value>) -> Option<String> {
    v.map(Value::to_string)
}
/// The guarded members of `base` and `head` whose canonical JSON differs (R26).
pub fn changes(base: &Value, head: &Value) -> Changes {
    let differs =
        |path: &[&str]| canonical(member_at(base, path)) != canonical(member_at(head, path));
    let mut c = Changes::default();
    for p in OWNER_LISTS {
        if differs(&p.split('.').collect::<Vec<_>>()) {
            c.owner.push(p.to_owned());
        }
    }
    for key in [
        "ontology.qualified",
        "ontology.suite",
        "ontology.bar_bps",
        "ontology.evidence",
    ] {
        let parts: Vec<&str> = key.split('.').collect();
        if differs(&parts) {
            c.qualification.push(key.to_owned());
        }
    }
    let mut names: Vec<&str> = [base, head]
        .iter()
        .filter_map(|v| v.get("roles").and_then(Value::as_object))
        .flat_map(|o| o.keys().map(String::as_str))
        .collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        if differs(&["roles", name, "models"]) {
            c.qualification.push(format!("roles.{name}.models"));
        }
    }
    c
}

/// The keys a text cites (R26): owner requests and eval runs, each once, in the order of the text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Citations {
    pub requests: Vec<String>,
    pub eval_runs: Vec<String>,
}
fn key_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')
}
/// The key that begins at `at` with `prefix`: the longest run of key characters that ends in a letter
/// or digit and is longer than the prefix.
fn key_at(t: &[u8], at: usize, prefix: &str) -> Option<String> {
    if !t[at..].starts_with(prefix.as_bytes()) {
        return None;
    }
    let mut end = at + t[at..].iter().take_while(|c| key_char(**c)).count();
    while end > at && !t[end - 1].is_ascii_alphanumeric() {
        end -= 1;
    }
    (end > at + prefix.len()).then(|| String::from_utf8_lossy(&t[at..end]).into_owned())
}
fn separator(c: u8) -> bool {
    matches!(
        c,
        b' ' | b'\t' | b'\r' | b'\n' | b':' | b'=' | b'`' | b'\'' | b'"'
    )
}
/// The eval run key cited after the word `eval_run` that ends at `at`.
fn eval_run_after(t: &[u8], at: usize) -> Option<String> {
    let skip = |i: usize| i + t[i..].iter().take_while(|c| separator(**c)).count();
    let first = skip(at);
    if first == at {
        return None;
    }
    if let Some(key) = key_at(t, first, "act-") {
        return Some(key);
    }
    for word in ["keys", "key"] {
        if t[first..].starts_with(word.as_bytes()) {
            let after = first + word.len();
            let next = skip(after);
            if next > after {
                return key_at(t, next, "act-");
            }
        }
    }
    None
}
/// The citations of `text` (R26).
pub fn citations(text: &str) -> Citations {
    let t = text.as_bytes();
    let mut c = Citations::default();
    for at in 0..t.len() {
        let free = at == 0 || !key_char(t[at - 1]);
        if free
            && let Some(key) = key_at(t, at, "act-rq-")
            && !c.requests.contains(&key)
        {
            c.requests.push(key);
        }
        let word = at == 0 || !(t[at - 1].is_ascii_alphanumeric() || t[at - 1] == b'_');
        if word
            && t[at..].starts_with(b"eval_run")
            && let Some(key) = eval_run_after(t, at + "eval_run".len())
            && !c.eval_runs.contains(&key)
        {
            c.eval_runs.push(key);
        }
    }
    c
}
/// Whether `key` is of the form of a key of `--request` and `--eval-run` (R26).
fn key_form(key: &str) -> bool {
    key.len() > 4 && key.len() <= KEY_MOST && key.starts_with("act-") && key.bytes().all(key_char)
}
/// The guard of R26 on two policies: the answer, or the refusal. With `verify` every key is read
/// from the store; the store is read only when a guarded member changed.
pub fn guard(
    s: &mut impl System,
    store: Option<&str>,
    base: &Value,
    head: &Value,
    cited: &Citations,
    verify: bool,
) -> Result<Value, Failure> {
    let c = changes(base, head);
    if c.is_empty() {
        return Ok(json!({"status": "ok", "changed": [], "requests": [], "eval_runs": []}));
    }
    let mut requests = vec![];
    let mut superseded = vec![];
    for key in &cited.requests {
        if !verify {
            requests.push(key.clone());
            continue;
        }
        let q = store::get_of::<objects::Request>(s, store, key)?;
        if q.as_ref().is_some_and(|q| {
            q["status"] == "current"
                && q["words_verified"] == true
                && matches!(q["kind"].as_str(), Some("order" | "decision" | "answer"))
        }) {
            requests.push(key.clone());
        } else if q.is_some_and(|q| q["status"] == "superseded") {
            superseded.push(key.as_str());
        }
    }
    if requests.is_empty() {
        let mut detail = json!({"changed": c.all(), "requests": cited.requests});
        if !superseded.is_empty() {
            let deadline = s.now() + std::time::Duration::from_millis(store::SUPERSEDE_LOOKUP_MS);
            let mut found = vec![];
            for key in superseded {
                if deadline.saturating_duration_since(s.now()).as_millis() == 0 {
                    break;
                }
                if let Some(cur) = store::current_request_until(s, store, key, deadline) {
                    found.push(json!({"request": key, "current": cur}));
                }
            }
            if !found.is_empty() {
                detail["superseded"] = Value::Array(found);
            }
        }
        return Err(fail("model_list_requires_owner_request", "request", detail));
    }
    let mut eval_runs = vec![];
    if !c.qualification.is_empty() {
        for key in &cited.eval_runs {
            if !verify || store::get(s, store, "eval_run", key)?.is_some() {
                eval_runs.push(key.clone());
            }
        }
        if eval_runs.is_empty() {
            let detail = json!({"changed": c.qualification, "eval_runs": cited.eval_runs});
            return Err(fail("qualification_requires_eval_run", "eval_run", detail));
        }
        // When verifying against the store and any ontology.* member changed, verify every
        // qualified pair's evidence record matches the store's suite, model, and score (R26).
        if verify
            && c.qualification.iter().any(|k| k.starts_with("ontology."))
            && let Some(ont) = parse_ontology(head)?
            && !ont.qualified.is_empty()
        {
            for pair in &ont.qualified {
                let Some(ev) = ont.evidence.iter().find(|e| &e.pair == pair) else {
                    let detail = json!({
                        "changed": c.qualification,
                        "eval_runs": cited.eval_runs,
                        "pair": [pair.0, pair.1],
                        "why": "no eval_run evidence"
                    });
                    return Err(fail("qualification_requires_eval_run", "eval_run", detail));
                };
                let Some(stored) = store::get(s, store, "eval_run", &ev.eval_run)? else {
                    let detail = json!({
                        "changed": c.qualification,
                        "eval_runs": cited.eval_runs,
                        "pair": [pair.0, pair.1],
                        "eval_run": ev.eval_run,
                        "why": "eval_run not found in store"
                    });
                    return Err(fail("qualification_requires_eval_run", "eval_run", detail));
                };
                let suite_ok = stored["suite"].as_str() == Some(ONTOLOGY_SUITE);
                let model_ok = stored["target_model"].as_str() == Some(ev.pair.1.as_str());
                let score_ok = stored["score_bps"].as_u64() == Some(ev.score_bps)
                    && ev.score_bps >= ont.bar_bps;
                if !(suite_ok && model_ok && score_ok) {
                    let detail = json!({
                        "changed": c.qualification,
                        "eval_runs": cited.eval_runs,
                        "pair": [pair.0, pair.1],
                        "eval_run": ev.eval_run,
                        "why": if !suite_ok {
                            "eval_run suite does not match oec-design-briefs"
                        } else if !model_ok {
                            "eval_run target_model does not match pair"
                        } else {
                            "eval_run score_bps mismatch or under bar_bps"
                        }
                    });
                    return Err(fail("qualification_requires_eval_run", "eval_run", detail));
                }
            }
        }
    }
    Ok(json!({"status": "ok", "changed": c.all(), "requests": requests, "eval_runs": eval_runs}))
}

/// The words of `ap policy guard` (R26).
struct GuardArgs {
    base: String,
    head: String,
    cited: Citations,
    verify: bool,
    store: Option<String>,
}
fn guard_args(argv: &[OsString]) -> Result<GuardArgs, Failure> {
    let usage = || error("usage", "args");
    let words: Option<Vec<&str>> = argv.iter().map(|a| a.to_str()).collect();
    let words = words.ok_or_else(usage)?;
    let (mut base, mut head, mut store, mut verify) = (None, None, None, false);
    let mut cited = Citations::default();
    let mut i = 0;
    while i < words.len() {
        let value = words.get(i + 1).copied();
        match (words[i], value) {
            ("--verify-store", _) if !verify => {
                verify = true;
                i += 1;
                continue;
            }
            ("--base", Some(v)) if base.is_none() => base = Some(v.to_owned()),
            ("--head", Some(v)) if head.is_none() => head = Some(v.to_owned()),
            ("--store", Some(v)) if store.is_none() && v.starts_with('/') => {
                store = Some(v.to_owned());
            }
            ("--request", Some(v)) if key_form(v) => cited.requests.push(v.to_owned()),
            ("--eval-run", Some(v)) if key_form(v) => cited.eval_runs.push(v.to_owned()),
            _ => return Err(usage()),
        }
        i += 2;
    }
    let (Some(base), Some(head)) = (base, head) else {
        return Err(usage());
    };
    Ok(GuardArgs {
        base,
        head,
        cited,
        verify,
        store,
    })
}
/// The file at `path` as one JSON object, else `policy_invalid` with the field `field` (R26).
fn policy_object(s: &impl System, path: &str, field: &str) -> Result<Value, Failure> {
    let refused = |why: &str| fail("policy_invalid", field, json!(format!("{field} {why}")));
    let bytes = s
        .read(path)
        .map_err(|_| refused("is not a readable file"))?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| refused("is not JSON"))?;
    match v.is_object() {
        true => Ok(v),
        false => Err(refused("is not one JSON object")),
    }
}
/// `ap policy guard` (R26).
fn guard_cli(s: &mut impl System, argv: &[OsString]) -> Result<Value, Failure> {
    let a = guard_args(argv)?;
    let base = policy_object(s, &a.base, "base")?;
    let head = policy_object(s, &a.head, "head")?;
    guard(s, a.store.as_deref(), &base, &head, &a.cited, a.verify)
}

/// The file as read once: every reader meets this answer for the path, never the file system.
struct Once {
    file: PathBuf,
    read: Result<Vec<u8>, ErrorKind>,
}
impl System for Once {
    fn call(&mut self, program: &str, _: &[String], _: &Value, _: u64) -> Answer {
        Err(error("process_failed", program))
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if Path::new(path) != self.file {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.read.clone().map_err(Into::into)
    }
    fn policy_file(&self) -> Option<PathBuf> {
        Some(self.file.clone())
    }
}

/// A refusal and the reader that gave it (None: the check's own, before any reader).
#[derive(Debug)]
pub struct Refusal {
    pub reader: Option<&'static str>,
    pub failure: Failure,
}

/// The reader `routing` of the check: the member's form (R21), then every author it admits has a verifier of
/// another family (`specs/ap/routing.md` R17).
fn reviewable(value: &Value) -> Result<(), Failure> {
    let Some(r) = routing::routing(value)? else {
        return Ok(());
    };
    let allowed = value["models"]["allowed"].as_array();
    let never = value["models"]["never"].as_array();
    let admit = |model: &str| {
        let mut patterns = never.into_iter().flatten().filter_map(Value::as_str);
        allowed.is_some_and(|a| a.iter().any(|m| m == model))
            && !patterns.any(|pattern| run::glob(pattern, model))
    };
    match routing::unreviewable(&r, admit) {
        None => {}
        Some(text) => return Err(invalid(text)),
    }
    if let Some(rank) = review_rank(value)? {
        for (kind, row) in &r.map {
            for (size, lowest) in [("small", row.small), ("large", row.large)] {
                let imp = &r.order[lowest.implementer];
                let ver = &r.order[lowest.verifier];
                let (Some(vr), Some(ir)) = (rank_of(&rank, &ver.1), rank_of(&rank, &imp.1)) else {
                    return Err(invalid(format!(
                        "routing: a {size} unit of kind {kind} verifier {}/{} cannot review {}/{} under reviews.rank",
                        ver.0, ver.1, imp.0, imp.1
                    )));
                };
                if vr > ir {
                    return Err(invalid(format!(
                        "routing: a {size} unit of kind {kind} verifier {}/{} stands below {}/{} in reviews.rank",
                        ver.0, ver.1, imp.0, imp.1
                    )));
                }
                if r.cross_family {
                    match (review::family_of(&ver.1), review::family_of(&imp.1)) {
                        (Some(vf), Some(imf)) if vf != imf => {}
                        _ => {
                            return Err(invalid(format!(
                                "routing: a {size} unit of kind {kind} verifier {}/{} cannot review {}/{} across families",
                                ver.0, ver.1, imp.0, imp.1
                            )));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// The check (R12): the file at `file`, else the host's path, through every reader, stopping at
/// the first refusal. `s` is used for the path and the one read.
pub fn check(s: &impl System, file: Option<&Path>) -> Result<Value, Refusal> {
    let absent = || Refusal {
        reader: None,
        failure: error("policy_absent", "policy"),
    };
    let file = match file {
        Some(f) => f.to_owned(),
        None => s.policy_file().ok_or_else(absent)?,
    };
    let read = match file.to_str() {
        Some(path) => s.read(path).map_err(|e| e.kind()),
        // The readers name this refusal themselves, unless nothing is there.
        None if std::fs::metadata(&file).is_err_and(|e| e.kind() == ErrorKind::NotFound) => {
            Err(ErrorKind::NotFound)
        }
        None => Err(ErrorKind::InvalidData),
    };
    if read == Err(ErrorKind::NotFound) {
        return Err(absent());
    }
    let sha256 = read.as_ref().ok().map(|b| crate::host::digest(b));
    let w = Once { file, read };
    let at = |reader, result: Result<(), Failure>| {
        result.map_err(|failure| Refusal {
            reader: Some(reader),
            failure,
        })
    };
    at("models", run::policy(&w).map(drop))?;
    at("quota", quota_config(&w).map(drop))?;
    // The same reading of the file as one object, for the readers of a member.
    let value = policy(&w).map_err(|failure| Refusal {
        reader: Some("models"),
        failure,
    })?;
    let value = value.unwrap_or_default();
    at("units", units(&value).map(drop))?;
    at("reviews", reviews_policy(&w).map(drop))?;
    match value.get("repositories") {
        None => {}
        Some(Value::Object(all)) => {
            for key in all.keys() {
                at("repositories", clone_of(&w, key).map(drop))?;
                at("repositories", resolvable(key, &all[key]).map(drop))?;
            }
        }
        // Not an object: the reader refuses for any name.
        Some(_) => at("repositories", clone_of(&w, "").map(drop))?,
    }
    at("work", work(&value).map(drop))?;
    at("check", crate::check::hosts(&value).map(drop))?;
    at("routing", reviewable(&value))?;
    at(
        "quota_routing",
        crate::status::quota::config(&value).map(drop),
    )?;
    at(
        "measure",
        crate::measure::policy_domain_clis(&value).map(drop),
    )?;
    at("merge", merge(&value).map(drop))?;
    at("merge", train_release(&value).map(drop))?;
    at("roles", roles(&value).map(drop))?;
    at(
        "ontology",
        ontology(&value).and_then(|q| match q {
            Some(q) => check_ontology_routing_schema(&value, &q),
            None => Ok(()),
        }),
    )?;
    at("scheduling", scheduling(&value).map(drop))?;
    let path = w.file.to_str().unwrap_or_default();
    Ok(json!({"status": "ok", "path": path, "sha256": sha256, "readers": READERS}))
}

pub fn cli(argv: &[OsString]) -> ExitCode {
    if argv.first().is_some_and(|w| w == "guard") {
        let (value, status) = match guard_cli(&mut Host, &argv[1..]) {
            Ok(v) => (v, 0),
            Err(e) => (
                json!({"error": {"code": store::code(&e), "field": e.field, "detail": e.detail}}),
                2,
            ),
        };
        let written = if status == 0 {
            writeln!(std::io::stdout(), "{value}")
        } else {
            writeln!(std::io::stderr(), "{value}")
        };
        return ExitCode::from(if written.is_ok() { status } else { 4 });
    }
    let result = match argv {
        [word] if word == "check" => check(&Host, None),
        [word, file] if word == "check" => check(&Host, Some(Path::new(file))),
        _ => Err(Refusal {
            reader: None,
            failure: error("usage", "args"),
        }),
    };
    let (value, status) = match result {
        Ok(v) => (v, 0),
        Err(Refusal { reader, failure: e }) => (
            json!({"error": {"code": e.code, "field": e.field, "detail": e.detail, "reader": reader}}),
            2,
        ),
    };
    let written = if status == 0 {
        writeln!(std::io::stdout(), "{value}")
    } else {
        writeln!(std::io::stderr(), "{value}")
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}
