//! `ap unit run <key>`: one unit of the store driven from `ready`, `stopped` or a cut run to
//! `accepted` or `stopped`, its repairs and the updates of its branch inside, then a `plain` or
//! approved unit merged and its worktree removed (`specs/ap/unit-run.md`); `ap unit approve|reject`,
//! the Lead's word on an accepted unit. The stages are `ap run`'s code, the gate is `ap gate`'s, the
//! acceptance checks run as `ap unit ready` runs them, and the review of a head is recorded as
//! `ap unit review` records one.
use super::object::{self, branch_ok, clone_of};
use super::page_review::{self, key_ok, stage_unit, unit_ended};
use super::render::{self, Role};
use super::scan;
use crate::host::{Failure, Host, System, args, digest, error, fail, new_session_id};
use crate::policy;
use crate::review::{self, DIFF_OPTIONS, GIT_SAFE};
use crate::status::quota::{self, Avoid, SelectedRoute, select_judged_route};
use crate::store::work::{self, Action, Id, ObjectType, actions, objects, properties, values};
use crate::store::{self, Actor, Applied, at};
use serde_json::{Map, Value, json};
use std::{
    ffi::OsString,
    fs::File,
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, UNIX_EPOCH},
};

const FIXER: &str = include_str!("frames/fixer.md");
/// The line that names a verifier round's description file, after `## The change` (R19).
/// The seconds a verifier's `ap check` may take, a queue wait included: under the stage's Bash bound of
/// 600 s (`specs/ap/run.md` R87), so a wait ends typed before the tool cuts it.
const VERIFIER_CHECK_SECONDS: &str = "540";
const DESCRIPTION: &str = "Description of the pull request: ";
const DESCRIPTION_TAIL: &str =
    " (its body as the run read it before this round; a CLAIM to check, not a fact)";
/// The form of a stage token: `github_pat_` and 1 to 255 of these (R41).
const PAT: &str = "github_pat_";
const SECOND_LOOK: &str = include_str!("frames/second-look.md");
const CONTINUE: &str = include_str!("frames/continue.md");
/// The frame of the read-only post-merge audit stage (R48).
const AUDIT: &str = include_str!("frames/audit.md");
/// The frame after the others of an author stage that asks for the PC: files only, no commit, no
/// push, no pull request; its final message is the description (R59).
const PATCH: &str = include_str!("frames/patch.md");
/// The line after the page of a fresh author round that runs here because the pull request's head
/// conflicts with the base (R59 (1)).
const CONFLICT: &str = "The branch conflicts with main: merge origin/main into the branch, resolve every conflict inside the write set, commit, and push nothing else.";
/// The line before the frame of an author stage that starts fresh instead of resuming a record of an
/// author that asked for the PC, whose session is not resumed (R59).
const PATCH_FRESH: &str = "This is a new session, not a resumption: the earlier author's work came back as a patch, and its session is not resumed; this line overrides every statement of the frame below that this is your own earlier, resumed session. The worktree holds that work as the run committed it: read git status and git log origin/main..HEAD in the worktree to see it.";
/// The committer of the one commit of an author that asked for the PC (R59).
const COMMITTER: [&str; 2] = [
    "GIT_COMMITTER_NAME=ap unit run",
    "GIT_COMMITTER_EMAIL=ap-unit@agents.invalid",
];
/// The most bytes of a pull request's description the run opens (R59), below the hosting service's
/// bound of 65,536 characters.
const BODY: usize = 60_000;
/// The line before the frame of an author stage that starts fresh on the page's runtime instead of
/// resuming a record of another runtime (R11).
const NEW_SESSION: &str = "This is a new session on another runtime, not a resumption; this line overrides every statement of the frame below that this is your own earlier, resumed session. Read git status and git log origin/main..HEAD in the worktree to see what the earlier stage left.";
const UNITS: &str = "/var/lib/agent-platform/units";
const REVIEWS: &str = "/var/lib/agent-platform/reviews";
/// The bound of each stage by role, in seconds (R3).
const TIMEOUTS: [(&str, u64); 3] = [
    ("implementer", 10_800),
    ("verifier", 7_200),
    ("fixer", 7_200),
];
/// The most bytes of a stop's detail (R22).
const DETAIL: usize = 1000;
/// The most updates of a branch in one call (R26).
const UPDATES: u32 = 5;
/// The author and committer of the update's merge (R26).
const MERGER: [&str; 4] = [
    "GIT_AUTHOR_NAME=ap unit run",
    "GIT_AUTHOR_EMAIL=ap-unit@agents.invalid",
    "GIT_COMMITTER_NAME=ap unit run",
    "GIT_COMMITTER_EMAIL=ap-unit@agents.invalid",
];

/// The most bytes of a materialized GitHub Actions failure log (`<n>.failure.log`).
const FAILURE_LOG_LIMIT: usize = 65_536;
/// Whether `url` is a GitHub Actions workflow run URL (`.../actions/runs/...`).
fn is_github_actions_run_url(url: &str) -> bool {
    url.contains("/actions/runs/")
}
/// The sibling `<n>.failure.log` path of a `<n>.check-repair.md` report path.
fn failure_log_path(report: &str) -> Option<String> {
    let p = Path::new(report);
    let name = p.file_name()?.to_str()?;
    let n = name.strip_suffix(".check-repair.md")?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then(|| {
        p.with_file_name(format!("{n}.failure.log"))
            .to_string_lossy()
            .into_owned()
    })
}
/// Extracts `(name, state, run)` from a `<n>.check-repair.md` report.
fn check_repair_fields(text: &str) -> (String, String, String) {
    let field = |prefix: &str, default: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(prefix))
            .unwrap_or(default)
            .to_owned()
    };
    (
        field("Check: ", "unknown"),
        field("State: ", "FAILURE"),
        field("Run: ", "none"),
    )
}
/// Assembles `<n>.failure.log` header + body, redacts the entire text with `unit::redact_full`,
/// and caps the final UTF-8 size at `FAILURE_LOG_LIMIT` (64 KiB): keeps the redacted header and
/// tail-trims the redacted body on a UTF-8 char boundary, clamping the header only if it alone
/// exceeds 64 KiB.
fn format_failure_log(name: &str, state: &str, run: &str, body: &str) -> String {
    let header = format!("Check: {name}\nState: {state}\nRun: {run}\n\n");
    let redacted = crate::unit::redact_full(format!("{header}{body}").as_bytes());
    if redacted.len() <= FAILURE_LOG_LIMIT {
        return redacted;
    }
    let redacted_header = crate::unit::redact_full(header.as_bytes());
    let (h, b) = if redacted.starts_with(&redacted_header) {
        redacted.split_at(redacted_header.len())
    } else {
        let mut h_end = redacted_header.len().min(redacted.len());
        while h_end > 0 && !redacted.is_char_boundary(h_end) {
            h_end -= 1;
        }
        redacted.split_at(h_end)
    };
    if h.len() >= FAILURE_LOG_LIMIT {
        let mut end = FAILURE_LOG_LIMIT;
        while end > 0 && !h.is_char_boundary(end) {
            end -= 1;
        }
        return h[..end].to_owned();
    }
    let keep = FAILURE_LOG_LIMIT - h.len();
    let mut from = b.len().saturating_sub(keep);
    while from < b.len() && !b.is_char_boundary(from) {
        from += 1;
    }
    format!("{h}{}", &b[from..])
}
/// Writes `text` to `path` with mode 0600, refusing symlinks/non-files and replacing an empty file.
fn write_private_file(path: &str, text: &str) -> Step<()> {
    let p = Path::new(path);
    if let Ok(meta) = std::fs::symlink_metadata(p) {
        if meta.is_file() && meta.len() == 0 {
            std::fs::remove_file(p).map_err(|_| Halt::Stop("io_error".into(), path.into()))?;
        } else {
            return stop(
                "fixer_failure_log_unavailable",
                json!({"reason": "invalid_path"}),
            );
        }
    }
    let mut options = std::fs::OpenOptions::new();
    let file = options.write(true).create_new(true).mode(0o600).open(p);
    let written = file.and_then(|mut f| f.write_all(text.as_bytes()));
    written.map_err(|_| Halt::Stop("io_error".into(), path.into()))
}
/// Stages `<n>.check-repair.md` and `<n>.failure.log` inside a mode-0700 sibling directory
/// `<home>/<n>.repair/` so both files mount read-only via one `limits.read_only` entry within
/// `run.rs`'s 8-entry cap (7 fixed Git entries + 1 repair dir).
/// Returns `(mount_dir, mounted_report_path, mounted_failure_log_path)`.
fn stage_check_repair_ro_dir(report: &str, failure_log: &str) -> Step<(String, String, String)> {
    let report_p = Path::new(report);
    let log_p = Path::new(failure_log);
    let (Some(parent), Some(report_name), Some(log_name)) =
        (report_p.parent(), report_p.file_name(), log_p.file_name())
    else {
        return stop(
            "fixer_failure_log_unavailable",
            json!({"reason": "invalid_path"}),
        );
    };
    let n = report_name
        .to_str()
        .and_then(|s| s.strip_suffix(".check-repair.md"))
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| {
            Halt::Stop(
                "fixer_failure_log_unavailable".into(),
                json!({"reason": "invalid_path"}).to_string(),
            )
        })?;
    let dir = parent.join(format!("{n}.repair"));
    if let Err(e) = std::fs::DirBuilder::new().mode(0o700).create(&dir)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(Halt::Stop(
            "io_error".into(),
            dir.to_string_lossy().into_owned(),
        ));
    }
    if !real_dir(&dir) {
        return stop(
            "fixer_failure_log_unavailable",
            json!({"reason": "invalid_path"}),
        );
    }
    let place = |src: &Path, name: &std::ffi::OsStr| -> Step<String> {
        let dst = dir.join(name);
        if let Ok(meta) = std::fs::symlink_metadata(&dst) {
            if !meta.is_file() {
                return stop(
                    "fixer_failure_log_unavailable",
                    json!({"reason": "invalid_path"}),
                );
            }
            std::fs::remove_file(&dst)
                .map_err(|_| Halt::Stop("io_error".into(), dst.to_string_lossy().into_owned()))?;
        }
        if std::fs::hard_link(src, &dst).is_err() {
            std::fs::copy(src, &dst)
                .map_err(|_| Halt::Stop("io_error".into(), dst.to_string_lossy().into_owned()))?;
            let perms =
                <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o600);
            let _ = std::fs::set_permissions(&dst, perms);
        }
        Ok(dst.to_string_lossy().into_owned())
    };
    let mounted_report = place(report_p, report_name)?;
    let mounted_log = place(log_p, log_name)?;
    Ok((
        dir.to_string_lossy().into_owned(),
        mounted_report,
        mounted_log,
    ))
}
/// What `gate` answers on a head (R17): either the required check passed (and, on an accepted head,
/// no review thread is unresolved), or a required check failed and goes to repair (R21).
enum GateEnd {
    Passed,
    /// A required check failed: its record and the attribution of the failure the report states
    /// (R65): `diff` (the head's own) or `unknown`.
    CheckFailed(Value, &'static str),
}
/// The summary of the finding of a chance failure of the required check (R65), at most 600 bytes.
fn flaky_ci_summary(check: &str, unit: &str) -> String {
    let tail = format!(" failed once and passed on the rerun of its failed jobs, unit {unit}");
    let mut name = check;
    while format!("flaky CI: {name}{tail}").len() > SUMMARY {
        let mut cut = name.len() - 1;
        while !name.is_char_boundary(cut) {
            cut -= 1;
        }
        name = &name[..cut];
    }
    format!("flaky CI: {name}{tail}")
}
/// The numeric id of the workflow run of a required check's `run` URL (`.../actions/runs/<id>`).
fn failed_run_id(check: &Value) -> Option<&str> {
    let rest = check["run"].as_str()?.split_once("/actions/runs/")?.1;
    let id = rest.split(['/', '?', '#']).next()?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}
/// The last `max` bytes of `bytes`, advancing past any leading UTF-8 continuation bytes.
fn tail_bytes(bytes: &[u8], max: usize) -> String {
    let mut from = bytes.len().saturating_sub(max);
    while from < bytes.len() && (bytes[from] & 0xC0) == 0x80 {
        from += 1;
    }
    String::from_utf8_lossy(&bytes[from..]).into_owned()
}
/// The bound of a flaky finding's summary (R65).
const SUMMARY: usize = 600;
/// The first 12 hexadecimal digits of the SHA-256 of `text`.
fn hex12(text: &str) -> String {
    digest(text.as_bytes())[..12].to_owned()
}
/// A refusal (R25): exit 2 before the run applied anything, else 3.
#[derive(Debug)]
pub struct Refusal {
    pub code: String,
    pub field: String,
    pub detail: Value,
    pub status: u8,
}
/// What ends the loop early: a stop the store records, or a refusal or failure that ends the call (R22).
enum Halt {
    Stop(String, String),
    /// A stop of a failed `gh` call: the cause, the detail and the call's reply, redacted (R22, R25).
    Said(String, String, String),
    Fail(Failure),
}
impl From<Failure> for Halt {
    fn from(f: Failure) -> Self {
        Self::Fail(f)
    }
}
type Step<T = ()> = Result<T, Halt>;
/// The paths a unit of class `plain` may not change (R36), every name lower-case: exactly these
/// whole paths.
pub(super) const PROTECTED_EXACT: [&str; 2] = ["check", "review.md"];
/// The last component, in any directory: Cargo, rustfmt and rustup read the configuration files
/// below the root too, and a build script or a manifest of any package runs or steers a build that
/// delivery makes as root.
pub(super) const PROTECTED_NAMES: [&str; 9] = [
    "clippy.toml",
    ".clippy.toml",
    "rustfmt.toml",
    ".rustfmt.toml",
    "rust-toolchain",
    "rust-toolchain.toml",
    "build.rs",
    "cargo.toml",
    "cargo.lock",
];
/// The last two components, in any directory: Cargo's configuration below the root.
pub(super) const PROTECTED_CONFIGS: [&str; 2] = [".cargo/config.toml", ".cargo/config"];
/// The first component: the path itself or anything under it.
pub(super) const PROTECTED_TREES: [&str; 12] = [
    "ci", ".github", "specs", "scripts", ".cargo", "deploy", "etc", "content", "github",
    "ontology", "engine", "host",
];
/// Whether the first component of `path` is one of the protected trees, compared without case: the
/// path itself and everything under it is protected (R36).
pub(super) fn protected_tree(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or(path).to_lowercase();
    PROTECTED_TREES.contains(&first.as_str())
}
/// A path a unit of class `plain` may not change (R36): `path` is repository-relative, and every
/// name is compared without case (`CI/x`, `.GitHub/…`).
pub(super) fn protected(path: &str) -> bool {
    let path = path.to_lowercase();
    let last = path.rsplit('/').next().unwrap_or(&path);
    let config = PROTECTED_CONFIGS
        .iter()
        .any(|c| path == *c || path.ends_with(&format!("/{c}")));
    PROTECTED_EXACT.contains(&path.as_str())
        || PROTECTED_NAMES.contains(&last)
        || protected_tree(&path)
        || config
}
/// The changed paths of `git diff --no-renames --name-status -z`, each with its status letter
/// (`A`, `M`, `D`, `T`, ...; R16, R46). A status of two paths (`R`, `C`, which `--no-renames` does
/// not print) gives both, each with that status.
fn name_status(diff: &str) -> Vec<(&str, &str)> {
    let mut fields = diff.split_terminator('\0');
    let mut out = vec![];
    while let Some(status) = fields.next() {
        let two = status.starts_with(['R', 'C']);
        for _ in 0..if two { 2 } else { 1 } {
            if let Some(path) = fields.next() {
                out.push((status, path));
            }
        }
    }
    out
}
/// The file the scoped run is (`specs/ap/scope.md` R5).
const SCOPED_RUN: &str = "crates/ap/src/check/scoped.py";
/// The tests of each component of a `map.json` text, by component name; a text that does not parse is none.
fn map_tests(text: &str) -> Vec<(String, Vec<String>)> {
    let map: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let strings = |v: &Value| -> Vec<String> {
        (v.as_array().into_iter().flatten())
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect()
    };
    (map["components"].as_array().into_iter().flatten())
        .filter_map(|c| Some((c["name"].as_str()?.to_owned(), strings(&c["tests"]))))
        .collect()
}
/// The packet's line on the scoped run (`specs/ap/scope.md` R5): `None` unless the diff changes
/// `crates/ap/src/check/scoped.py` or removes a test from the `tests` of a component of `map.json`
/// (a component dropped with its tests too), else the line naming which, without its newline.
/// `base_map` and `head_map` are the texts of `map.json` at the two commits (`None`: not read).
pub fn scoped_run_line(
    paths: &[&str],
    base_map: Option<&str>,
    head_map: Option<&str>,
) -> Option<String> {
    let mut named = vec![];
    if paths.contains(&SCOPED_RUN) {
        named.push(format!("{SCOPED_RUN} changed"));
    }
    if let (Some(base), Some(head)) = (base_map, head_map) {
        let after = map_tests(head);
        for (name, tests) in map_tests(base) {
            let kept = after.iter().find(|(n, _)| *n == name).map(|(_, t)| t);
            let gone: Vec<&str> = (tests.iter())
                .filter(|t| !kept.is_some_and(|k| k.contains(t)))
                .map(String::as_str)
                .collect();
            if !gone.is_empty() {
                named.push(format!("component {name} lost {}", gone.join(", ")));
            }
        }
    }
    match named.is_empty() {
        true => None,
        false => Some(format!("scoped run weakened: {}", named.join("; "))),
    }
}
/// A path under `ci/` or under a directory `tests` (`tests/**`, `**/tests/**`; R46).
fn ci_or_test(path: &str) -> bool {
    path.starts_with("ci/") || path.starts_with("tests/") || path.contains("/tests/")
}
/// Whether the changes guard the head by `units.approval.guarded` (R46): a path that is not a
/// ci-or-test path guards when it meets a pattern; a ci-or-test path the head adds (`A`) guards only
/// when it equals an exact entry (one without `/**`); a ci-or-test path of any other status always
/// guards, so an existing test or ci file is never weakened or removed under approval by policy.
fn guarded_by_policy(guarded: &[String], changes: &[(&str, &str)]) -> bool {
    let exact: Vec<String> = (guarded.iter())
        .filter(|g| !g.ends_with("/**"))
        .cloned()
        .collect();
    changes.iter().any(|&(status, path)| {
        let meets = |patterns: &[String]| review::outside(patterns, &[path]).is_empty();
        match (ci_or_test(path), status) {
            (false, _) => meets(guarded),
            (true, "A") => meets(&exact),
            (true, _) => true,
        }
    })
}
/// The table of the declared skips of `./check` in a unit's repository (`specs/ap/check.md` R23).
pub(crate) const SKIPS: &str = "ci/skips.json";
/// One row of `ci/skips.json` as its readers take it: its id, its `runs_on` as written (`vps-root`,
/// `vps` or `ci`), and its covers (`specs/ap/unit-run.md` R49, `specs/ap/check.md` R27).
pub(crate) type SkipRow = (String, String, Vec<String>);
/// The rows of a text of `ci/skips.json`, or `None` when the text is not of its form: exactly
/// `{"rows": [...]}`, each row exactly `id` (lower-case letters, digits and hyphens, unique), `file`
/// (an exact path of the write-set grammar), `covers` (1 to 20 patterns of that grammar), `runs_on`
/// (`vps-root`, `vps` or `ci`) and `how` (one line, not blank) (`specs/ap/check.md` R23).
pub(crate) fn skip_rows(text: &str) -> Option<Vec<SkipRow>> {
    let table: Value = serde_json::from_str(text).ok()?;
    let table = table.as_object().filter(|m| m.len() == 1)?;
    let mut seen = std::collections::BTreeSet::new();
    let mut rows = vec![];
    for row in table.get("rows")?.as_array()? {
        let r = row.as_object().filter(|r| r.len() == 5)?;
        let id = r.get("id")?.as_str()?;
        let id_ok = !id.is_empty()
            && (id.bytes()).all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !id_ok || !seen.insert(id) {
            return None;
        }
        let file = r.get("file")?.as_str()?;
        if !review::write_set_pattern(file).grammar || file.ends_with("/**") {
            return None;
        }
        let covers = r.get("covers")?.as_array()?;
        if !(1..=20).contains(&covers.len()) {
            return None;
        }
        let covers = (covers.iter())
            .map(|c| c.as_str().filter(|c| review::write_set_pattern(c).grammar))
            .map(|c| c.map(str::to_owned))
            .collect::<Option<Vec<String>>>()?;
        let runs_on = r.get("runs_on")?.as_str()?;
        if !["vps-root", "vps", "ci"].contains(&runs_on) {
            return None;
        }
        let how = r.get("how")?.as_str()?;
        if how.trim().is_empty() || how.chars().any(char::is_control) {
            return None;
        }
        rows.push((id.to_owned(), runs_on.to_owned(), covers));
    }
    Some(rows)
}
/// The changed paths that meet the covers of a row that counts, the rows of the base and of the head
/// taken together: an id counts when `counts` holds for its `runs_on` in either table, and then with
/// the covers of both. `ap unit run` counts every `runs_on` but `ci` (R49, R50); the door counts
/// `vps` alone (`specs/ap/check.md` R27). `None` when the table of either is not of its form.
pub(crate) fn skip_hits<'p>(
    at_base: Option<Vec<SkipRow>>,
    at_head: Option<Vec<SkipRow>>,
    paths: &[&'p str],
    counts: &dyn Fn(&str) -> bool,
) -> Option<Vec<&'p str>> {
    let rows: Vec<SkipRow> = at_base?.into_iter().chain(at_head?).collect();
    let host = |id: &str| rows.iter().any(|(i, r, _)| i == id && counts(r));
    let covers: Vec<String> = (rows.iter())
        .filter(|(id, _, _)| host(id))
        .flat_map(|(_, _, c)| c.iter().cloned())
        .collect();
    let outside = review::outside(&covers, paths);
    Some(
        paths
            .iter()
            .filter(|p| !outside.contains(p))
            .copied()
            .collect(),
    )
}
/// The polling interval while waiting on a merge object or its unit landing (R31).
const MERGE_POLL: Duration = Duration::from_secs(30);
/// Minutes added to `merge.check_minutes` for the overall merge wait bound (R31).
const MERGE_EXTRA_MINUTES: u64 = 30;
/// Maximum time after a merge closes `landed` to wait for the train's `merge_unit` (R31).
const MERGE_LANDED_WAIT: Duration = Duration::from_secs(5 * 60);
/// Whether Git's message says a ref was locked by another process: two fetches into one clone at
/// once (two units of one repository), the one cause of a failed fetch that a second try removes.
pub(crate) fn racing(message: &[u8]) -> bool {
    message.windows(15).any(|w| w == b"cannot lock ref")
}
/// Whether the redacted reply of a failed `gh` call names a transient failure of the service (R9).
fn transient(reply: &str) -> bool {
    const SAYS: [&str; 9] = [
        "i/o timeout",
        "connection reset",
        "tls handshake timeout",
        "http 502",
        "http 503",
        "http 504",
        "http 500",
        "bad credentials",
        "could not resolve host",
    ];
    let reply = reply.to_lowercase();
    SAYS.iter().any(|t| reply.contains(t))
}
/// A stop that keeps the redacted reply of the failed `gh` call that caused it.
fn said<T>(cause: &str, detail: impl ToString, reply: String) -> Step<T> {
    Err(Halt::Said(cause.to_owned(), detail.to_string(), reply))
}
fn stop<T>(cause: &str, detail: impl ToString) -> Step<T> {
    Err(Halt::Stop(cause.to_owned(), detail.to_string()))
}
/// A stage record `ap run` ended at the token ceiling of its role (`specs/ap/run.md` R86): the unit
/// stops `token_ceiling` with the role, the limit, the sum and the record, and runs nothing more
/// for it (`specs/ap/run.md` R86); the worktree and the branch stay as they are.
fn ceiling(role: &str, rec: &Value, out: &str) -> Step<()> {
    if rec["unmet"] != "token_ceiling" {
        return Ok(());
    }
    let detail = json!({
        "role": role,
        "limit": rec["token_ceiling"]["limit"],
        "spent": rec["token_ceiling"]["spent"],
        "record": format!("{out}.run.json"),
    });
    stop("token_ceiling", detail)
}
fn failed<T>(code: &'static str, field: &str, detail: Value) -> Step<T> {
    Err(Halt::Fail(fail(code, field, detail)))
}
/// A stage `ap run` refused (R11).
fn refused(f: Failure) -> Halt {
    let detail = json!({"code": f.code, "field": f.field});
    Halt::Stop("stage_refused".into(), detail.to_string())
}
/// What the read of R40 found.
#[derive(Debug, PartialEq)]
enum Links {
    Clear,
    /// The symbolic links found, in the order of their raw bytes: every one, and the count.
    Found(Vec<PathBuf>),
    /// The first entry the walk could not read, or `<A>` for the bound.
    Unreadable(PathBuf),
}
/// The most entries below `<A>` that R40 reads.
const ENTRIES: usize = 10_000;
/// Whether `e` says the entry is not there (R40).
fn absent(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
}
/// The read of R40: the components of the branch's ref and reflog below `<G>/refs/heads` and
/// `<G>/logs/refs/heads`, then `<A>` (when it exists) and every entry below it, each by `lstat`,
/// no link followed or entered, no recursion, no program and no Git call.
fn read_links(g: &str, admin: Option<&str>, branch: &str) -> Links {
    let mut links: Vec<PathBuf> = vec![];
    for root in [format!("{g}/refs/heads"), format!("{g}/logs/refs/heads")] {
        let mut at = PathBuf::from(root);
        for part in branch.split('/') {
            at.push(part);
            match at.symlink_metadata() {
                Ok(m) if m.file_type().is_symlink() => {
                    links.push(at.clone());
                    break;
                }
                Ok(m) if m.is_dir() => {}
                Ok(_) => break,
                Err(e) if absent(&e) => break,
                Err(_) => return Links::Unreadable(at),
            }
        }
    }
    if let Some(admin) = admin {
        let mut todo = vec![PathBuf::from(admin)];
        let mut seen = 0;
        while let Some(dir) = todo.pop() {
            let listing = match std::fs::read_dir(&dir) {
                Ok(l) => l,
                Err(e) if absent(&e) => continue,
                Err(_) => return Links::Unreadable(dir),
            };
            for entry in listing {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) if absent(&e) => continue,
                    Err(_) => return Links::Unreadable(dir),
                };
                seen += 1;
                if seen > ENTRIES {
                    return Links::Unreadable(PathBuf::from(admin));
                }
                let path = entry.path();
                match path.symlink_metadata() {
                    Ok(m) if m.file_type().is_symlink() => links.push(path),
                    Ok(m) if m.is_dir() => todo.push(path),
                    Ok(_) => {}
                    Err(e) if absent(&e) => {}
                    Err(_) => return Links::Unreadable(path),
                }
            }
        }
    }
    links.sort_by(|a, b| a.as_os_str().as_bytes().cmp(b.as_os_str().as_bytes()));
    match links.is_empty() {
        true => Links::Clear,
        false => Links::Found(links),
    }
}
/// What the walk of a unit's objects directory found (R51, `specs/ap/door.md` R9).
#[derive(Debug, PartialEq)]
pub(crate) enum Walked {
    /// No link and nothing that is neither a regular file nor a directory, `info/alternates` the
    /// run's bytes and no `info/http-alternates`: the regular files, each with its path below the
    /// directory.
    Clear(Vec<(PathBuf, PathBuf)>),
    /// The links, the entries of another kind, `info/http-alternates` and an `info/alternates` of
    /// other bytes, in the order of their raw bytes.
    Found(Vec<PathBuf>),
    /// The first entry the walk could not read, or the directory for the bound.
    Unreadable(PathBuf),
}
/// The walk of a unit's objects directory `dir`, as R40 walks `<A>`: each entry by `lstat`, no link
/// followed or entered, no recursion, at most 10,000 entries; then `info/alternates` must hold
/// exactly `alternates` and `info/http-alternates` must not exist (R51).
pub(crate) fn walk_objects(dir: &Path, alternates: &[u8]) -> Walked {
    match dir.symlink_metadata() {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Walked::Found(vec![dir.to_path_buf()]),
        Err(_) => return Walked::Unreadable(dir.to_path_buf()),
    }
    let (mut found, mut files) = (vec![], vec![]);
    let mut todo = vec![dir.to_path_buf()];
    let mut seen = 0;
    while let Some(at) = todo.pop() {
        let Ok(listing) = std::fs::read_dir(&at) else {
            return Walked::Unreadable(at);
        };
        for entry in listing {
            let Ok(entry) = entry else {
                return Walked::Unreadable(at);
            };
            seen += 1;
            if seen > ENTRIES {
                return Walked::Unreadable(dir.to_path_buf());
            }
            let path = entry.path();
            match path.symlink_metadata() {
                Ok(m) if m.is_dir() => todo.push(path),
                Ok(m) if m.is_file() => {
                    let below = path.strip_prefix(dir).map(Path::to_path_buf);
                    files.push((path.clone(), below.unwrap_or_default()));
                }
                Ok(_) => found.push(path),
                Err(e) if absent(&e) => {}
                Err(_) => return Walked::Unreadable(path),
            }
        }
    }
    let info = dir.join("info");
    if info.join("http-alternates").symlink_metadata().is_ok() {
        found.push(info.join("http-alternates"));
    }
    let named = info.join("alternates");
    let ours = files.iter().any(|(p, _)| *p == named)
        && std::fs::read(&named).is_ok_and(|b| b == alternates);
    if !ours && !found.contains(&named) {
        found.push(named);
    }
    found.sort_by(|a, b| a.as_os_str().as_bytes().cmp(b.as_os_str().as_bytes()));
    match found.is_empty() {
        true => Walked::Clear(files),
        false => Walked::Found(found),
    }
}
/// A file of the unit's directory as the import reads it (R51): absent, its bytes (a regular file
/// opened without following a link), or unreadable.
#[derive(Debug)]
enum Read {
    Absent,
    Bytes(Vec<u8>),
    Unreadable,
}
impl Read {
    fn of(p: &Path) -> Self {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        let mut file = match options.open(p) {
            Ok(f) => f,
            Err(e) if absent(&e) => return Self::Absent,
            Err(_) => return Self::Unreadable,
        };
        let mut bytes = vec![];
        let regular = file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 4_096);
        match regular && std::io::Read::read_to_end(&mut file, &mut bytes).is_ok() {
            true => Self::Bytes(bytes),
            false => Self::Unreadable,
        }
    }
    /// Two reads are the same only when both are absent or both hold the same bytes.
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Absent, Self::Absent) => true,
            (Self::Bytes(a), Self::Bytes(b)) => a == b,
            _ => false,
        }
    }
    /// The commit of a ref's file: exactly 40 hexadecimal digits and a line feed.
    fn commit(&self) -> Option<String> {
        let Self::Bytes(b) = self else { return None };
        let text = std::str::from_utf8(b.strip_suffix(b"\n")?).ok()?;
        hex40(text).then(|| text.to_owned())
    }
}
/// The script that runs `git` with R39's words in the repository `$1`, reading its standard input
/// from the file `$2` and writing its standard output to the file `$3`, with the command words
/// after them (R51): the list of the fresh repository's objects and its pack.
const GIT_FILES: &str = "d=$1 i=$2 o=$3; shift 3; exec git --no-replace-objects -C \"$d\" -c core.hooksPath=/dev/null -c core.fsmonitor=false \"$@\" <\"$i\" >\"$o\"";
/// The names under `<directory>/<key>` of the unit's objects, of the directories that stand for
/// the directories of its ref and its reflog, of the view of `<G>/objects`, and of the run's own
/// record of the commit it wrote into the stage's ref (R38, R51).
const OBJECTS: &str = "objects";
const HEADS: &str = "heads";
const LOGS: &str = "logs";
const BASE: &str = "base";
const WRITTEN: &str = "written";
/// The fresh repository of an import, removed after it.
const IMPORT: &str = "import";
/// A new file of the run's own at `new`, in a directory no stage can write, with `text`, renamed
/// over `to`; a directory a stage left at `to` is first removed, without following a link (R38).
fn renamed(new: &Path, to: &Path, text: &[u8]) -> std::io::Result<()> {
    if to.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        std::fs::remove_dir_all(to)?;
    }
    let _ = std::fs::remove_file(new);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    options.open(new)?.write_all(text)?;
    std::fs::rename(new, to)
}
/// A path as UTF-8, U+FFFD in place of a byte sequence that is not (R40).
fn shown(p: &Path) -> String {
    String::from_utf8_lossy(p.as_os_str().as_bytes()).into_owned()
}
/// The detail of `git_dir_link` (R40): the paths that keep the JSON within R22's bound, and the count.
fn link_detail(links: &[PathBuf]) -> String {
    let all: Vec<String> = links.iter().map(|p| shown(p)).collect();
    let mut kept = all.len();
    loop {
        let paths = Value::from(all[..kept].to_vec());
        let text = format!("{{\"paths\":{paths},\"count\":{}}}", all.len());
        if text.len() <= DETAIL || kept == 0 {
            return text;
        }
        kept -= 1;
    }
}
/// The point of an implementer's answer whose first line is `Stop: page_cannot_hold: <point>`, the point
/// 1 to 300 bytes of one line (R58); the line ends at the first line feed, a carriage return before it
/// dropped, and a point holding a control character is no line of text, so that `{"point"}` stays whole
/// within the 1,000 bytes of R22. Any other answer has none.
fn page_cannot_hold(answer: &[u8]) -> Option<&str> {
    let line = answer.split(|b| *b == b'\n').next().unwrap_or_default();
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let point = std::str::from_utf8(line.strip_prefix(b"Stop: page_cannot_hold: ")?).ok()?;
    ((1..=300).contains(&point.len()) && !point.chars().any(char::is_control)).then_some(point)
}
/// The first `max` bytes of `t`, cut back to a character boundary.
fn cut(t: &str, max: usize) -> String {
    let mut end = t.len().min(max);
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    t[..end].to_owned()
}
/// `body` byte for byte, but each match of `gh[opsur]_[A-Za-z0-9]+` or `github_pat_[A-Za-z0-9_]+`
/// (R22's first two patterns) replaced by `<redacted>`, and nothing cut (R19).
fn scrubbed(body: &str) -> String {
    let b = body.as_bytes();
    let run = |from: usize, keep: fn(u8) -> bool| {
        let end = (from..b.len()).find(|j| !keep(b[*j])).unwrap_or(b.len());
        (end > from).then_some(end)
    };
    let (mut out, mut kept, mut i) = (String::with_capacity(body.len()), 0, 0);
    while i < b.len() {
        let r = &b[i..];
        let login = r.len() > 4 && r.starts_with(b"gh") && b"opsur".contains(&r[2]) && r[3] == b'_';
        let end = match () {
            _ if r.starts_with(PAT.as_bytes()) => {
                run(i + PAT.len(), |c| c.is_ascii_alphanumeric() || c == b'_')
            }
            _ if login => run(i + 4, |c| c.is_ascii_alphanumeric()),
            _ => None,
        };
        match end {
            // A match begins and ends on ASCII bytes, so on character boundaries.
            Some(end) => {
                out.push_str(&body[kept..i]);
                out.push_str("<redacted>");
                (kept, i) = (end, end);
            }
            None => i += 1,
        }
    }
    out.push_str(&body[kept..]);
    out
}
fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str().filter(|t| !t.is_empty())
}
/// The session a record names: 1 to 200 bytes.
fn session(rec: &Value) -> Option<&str> {
    text(rec, "session").filter(|t| t.len() <= 200)
}
/// The runtime of a tier or a record, an absent member read as `claude` (as `ap run` reads it).
fn runtime_of(v: &Value) -> Option<&str> {
    v.get("runtime").map_or(Some("claude"), Value::as_str)
}
fn hex40(h: &str) -> bool {
    h.len() == 40
        && h.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
/// The key of a unit as `ap unit add` makes one (R2).
pub(crate) fn key_form(key: &str) -> bool {
    let byte = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-';
    let first = key.starts_with(|c: char| c.is_ascii_lowercase());
    (1..=59).contains(&key.len()) && first && key.bytes().all(byte)
}
/// A directory, and not a link.
fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}
fn json_file(path: &str) -> Option<Value> {
    let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    v.is_object().then_some(v)
}
fn invalid(member: &str, why: &str) -> Failure {
    fail("policy_invalid", "policy", json!(format!("{member} {why}")))
}
/// Words without spaces (a validated repository, branch and number), separated by one space.
fn w(words: &str) -> Vec<&str> {
    words.split(' ').collect()
}

/// The refusal an `ont action validate` answers, in the form of the store's refusal of an apply.
fn not_valid(checked: &Value) -> Option<Value> {
    let criteria = checked["result"]["criteria"].as_array().into_iter();
    let no: Vec<&Value> = criteria
        .flatten()
        .filter(|c| c["passed"] == false)
        .map(|c| &c["code"])
        .collect();
    let detail = json!({"status": "refused", "code": "submission_criteria", "failed": no});
    (checked["result"]["valid"] != true).then_some(detail)
}
/// The arguments after `run`: `<key> [--store <absolute path>]` (R1).
pub fn arguments(argv: &[OsString]) -> Result<(String, Option<String>), Failure> {
    let words: Option<Vec<&str>> = argv.iter().map(|a| a.to_str()).collect();
    match words.as_deref() {
        Some([key]) if !key.starts_with('-') => Ok(((*key).to_owned(), None)),
        Some([key, "--store", p]) if !key.starts_with('-') && p.starts_with('/') => {
            Ok(((*key).to_owned(), Some((*p).to_owned())))
        }
        _ => Err(error("usage", "args")),
    }
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    let result = arguments(argv)
        .map_err(|f| refusal(f, 2, false))
        .and_then(|(key, store)| execute(&mut Host, store.as_deref(), &key));
    let key = argv.first().and_then(|k| k.to_str());
    let (written, status) = match result {
        Ok((v, status)) => (writeln!(std::io::stdout(), "{v}"), status),
        Err(e) => {
            let v = json!({"error": {"code": e.code, "field": e.field, "detail": e.detail, "unit": key}});
            (crate::host::say_refusal(v), e.status)
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}
/// Before the run a refusal of the store keeps the store's code (R6); after its first apply it is
/// `store_refused` with the store's refusal as `detail` (R22).
fn refusal(f: Failure, status: u8, running: bool) -> Box<Refusal> {
    let code = if running {
        f.code.to_owned()
    } else {
        store::code(&f)
    };
    let (field, detail) = (f.field, f.detail);
    Box::new(Refusal {
        code,
        field,
        detail,
        status,
    })
}
/// One call: the answer and its exit, or the refusal.
pub fn execute(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
) -> Result<(Value, u8), Box<Refusal>> {
    let (mut run, _lock) = prepare(s, store, key).map_err(|f| refusal(f, 2, false))?;
    let state = run.u["state"].as_str().unwrap_or_default().to_owned();
    run.resumed_not_started = state == "stopped" && run.u["stop_cause"] == "check_not_started";
    let ended = state == "merged" || state == "dropped";
    let begun = match state.as_str() {
        // The Lead's rejection is undone by an amendment or a drop, never by a run (R6).
        "stopped" if run.u["stop_cause"] == "lead_rejected" => {
            let detail = run.u["stop_detail"].as_str().unwrap_or_default().to_owned();
            let answered = run.answer(s, Some(("lead_rejected", &detail)), &Outcome::default());
            return answered.map_err(|f| refusal(f, 3, true));
        }
        "ready" | "stopped" => run.begin(s),
        "running" => run.held(s),
        "accepted" | "merged" | "dropped" => Ok(()),
        other => Err(fail("unit_not_runnable", "unit", json!(other))),
    };
    begun.map_err(|f| refusal(f, 2, false))?;
    run.clear_last_refusal();
    let driven = run.leftovers(s).and_then(|()| match ended {
        true => Ok(Outcome {
            cleanup: Some(run.cleanup(s)),
            ..Outcome::default()
        }),
        false => run.drive(s),
    });
    let driven = driven.map_err(|h| match h {
        Halt::Said(cause, detail, reply) => (Halt::Stop(cause, detail), Some(reply)),
        other => (other, None),
    });
    let answered = match driven {
        Ok(out) => run.answer(s, None, &out),
        // A unit that is not running is not stopped: the answer names the refusal, and the reply
        // of a failed `gh` call that caused it as `detail` (R22, R25, R30).
        Err((Halt::Stop(cause, _), reply)) if run.u["state"] != "running" => {
            let out = Outcome {
                refused: Some(cause),
                detail: reply,
                ..Outcome::default()
            };
            run.answer(s, None, &out)
        }
        Err((Halt::Stop(cause, detail), _)) => {
            let detail = cut(&detail, DETAIL);
            let stop = actions::StopUnit {
                cause: cause.clone(),
                detail: Some(detail.clone()),
                unit: Id::new(key),
            };
            let stopped = run.apply(s, &stop);
            stopped.and_then(|_| run.answer(s, Some((&cause, &detail)), &Outcome::default()))
        }
        Err((Halt::Fail(f), _)) => Err(f),
        Err((Halt::Said(..), _)) => unreachable!("a stop with a reply was taken apart above"),
    };
    let status = if run.applied || ended { 3 } else { 2 };
    answered.map_err(|f| refusal(f, status, true))
}
/// How a verifier's review closes: the verdict, the session that closes it (the recovery session when none), the
/// report with its SHA-256 and the account of the stage.
struct Closing {
    verdict: &'static str,
    session: Option<String>,
    report: Option<String>,
    sha: Option<String>,
    account: Option<String>,
}
impl Closing {
    fn abandoned(session: Option<String>) -> Self {
        Closing {
            verdict: "abandoned",
            session,
            report: None,
            sha: None,
            account: None,
        }
    }
}
/// How a call that did not stop ended: the merge, the cleanup, the refusal that left the unit as
/// it is (R25).
#[derive(Default)]
struct Outcome {
    merged_commit: Option<String>,
    cleanup: Option<Value>,
    refused: Option<String>,
    /// The redacted reply of the failed `gh` call that caused `refused`.
    detail: Option<String>,
}

/// An author record under `<directory>/<key>/`: `<n>.implementer.md.run.json` or `<n>.fixer.md.run.json`.
struct Author {
    role: String,
    path: String,
    rec: Value,
}
/// The worktree as read: clean, its HEAD, on the unit's branch, its commits beyond the base.
struct Tree {
    clean: bool,
    head: String,
    on_branch: bool,
    ahead: String,
    changed: usize,
    /// `<G>` and `<A>` of this read, for the reads of R40 before the pass's merges.
    dirs: (String, String),
}
impl Tree {
    fn shown(&self) -> String {
        let (changed, commits, on_branch) = (self.changed, &self.ahead, self.on_branch);
        json!({"changed": changed, "commits": commits, "on_branch": on_branch, "head": self.head})
            .to_string()
    }
}
/// The reviews of kind `packet` of the unit, by `started_at`, and what counts of them (R18).
struct Verdicts {
    list: Vec<(String, Value)>,
    amended: String,
}
impl Verdicts {
    fn counted(&self) -> impl Iterator<Item = &(String, Value)> {
        let counts = |v: &Value| {
            let verdict = v["verdict"] == "accept" || v["verdict"] == "repair";
            v["status"] == "closed" && verdict && self.later(v)
        };
        self.list.iter().filter(move |(_, v)| counts(v))
    }
    fn later(&self, v: &Value) -> bool {
        v["started_at"]
            .as_str()
            .is_some_and(|t| t > self.amended.as_str())
    }
    /// A carried review is a verdict but not a round: the counts leave it out (R18, R37).
    fn rounds(&self) -> usize {
        let judged = |(_, v): &&(String, Value)| v["carried_from"].is_null();
        self.counted().filter(judged).count()
    }
    fn repairs(&self) -> usize {
        self.counted()
            .filter(|(_, v)| v["verdict"] == "repair")
            .count()
    }
    fn newest(&self) -> Option<&(String, Value)> {
        self.counted().last()
    }
    fn of(&self, head: &str) -> Option<&(String, Value)> {
        self.counted().filter(|(_, v)| v["head"] == head).last()
    }
}

/// What this call did so far: its request ids, the steps it takes once, the head its own fixer moved
/// from (R12, R13, R19).
#[derive(Default)]
struct Done {
    count: u32,
    settled: bool,
    turned: bool,
    moved: bool,
    own: Option<Own>,
    checks: u32,
    updates: u32,
    /// The last accept this call carried to an updated head: `{review, from, file}` (R25, R37).
    carried: Option<Value>,
    /// The credential of each author stage this call admitted (R25, R41).
    credentials: Vec<Value>,
    /// The answer file of the newest fixer stage of this call (R19).
    fixer_answer: Option<String>,
    /// The head whose checks passed in this call and the `guarded` recorded for it (R46, R47).
    guarded: Option<(String, bool)>,
    /// Whether this call already triggered one automatic `gh run rerun <id> --failed` on a `check_not_started` resume.
    reran_not_started: bool,
    /// The heads whose failed required check this call already had rerun by its failed jobs
    /// (R65): one rerun a head.
    reran_failed: std::collections::BTreeSet<String>,
}
/// The heads this call's own fixer and updates moved, one after the other, from the head `from`
/// (R19).
struct Own {
    from: String,
    to: String,
    repair: bool,
    update: bool,
}
/// One call's unit and its places.
struct Run {
    store: Option<String>,
    key: String,
    session: String,
    prefix: String,
    u: Value,
    rev: String,
    repo: String,
    branch: String,
    clone: String,
    home: PathBuf,
    wt: String,
    reviews: PathBuf,
    implementer: Tier,
    verifier: Tier,
    policy: Value,
    timeouts: Map<String, Value>,
    /// `units.compact_window` and `units.compact_percent` of the policy, those present (R3, R4).
    compaction: Map<String, Value>,
    /// The file of the repository's stage token, when `units.github.stage_tokens` names it (R41).
    token_file: Option<String>,
    /// `units.approval` of the policy (R46 to R48).
    approval: Option<Approval>,
    /// `merge.check_minutes` of the policy (default 90, R31).
    merge_check_minutes: u64,
    /// The generated and shared documentation files the policy declares for the repository (R26, R37).
    resolvable: crate::policy::Resolvable,
    base: String,
    /// The pull request's head this pass read, none without a pull request (R9, R59 (1)).
    pr_head: Option<String>,
    applied: bool,
    /// True when this call resumed a unit stopped with `check_not_started`.
    resumed_not_started: bool,
    done: Done,
}
/// The member `units` (R3): the directory and the timeouts by role.
pub(crate) fn units(policy: &Value) -> Result<(String, Map<String, Value>), Failure> {
    let mut timeouts: Map<String, Value> = TIMEOUTS
        .iter()
        .map(|(k, t)| ((*k).to_owned(), json!(t)))
        .collect();
    let Some(m) = policy.get("units") else {
        return Ok((UNITS.to_owned(), timeouts));
    };
    let m = m
        .as_object()
        .ok_or_else(|| invalid("units", "is not an object"))?;
    let mut directory = UNITS.to_owned();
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
                    return Err(invalid(
                        "units.compact_window",
                        "is not an integer from 100000 to 1000000",
                    ));
                }
            }
            // Retired (`specs/ap/policy.md` R23): admitted, so that a file installed before stays valid.
            ("check_rerun", _) => {}
            ("compact_percent", n) => {
                if !n.as_u64().is_some_and(|n| (1..=100).contains(&n)) {
                    return Err(invalid(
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
                        return Err(invalid(&member, "is not a timeout of 1 to 86,400 seconds"));
                    }
                    timeouts.insert(name.clone(), n.clone());
                }
            }
            _ => {
                return Err(invalid(
                    &format!("units.{k}"),
                    "is not a member of this form",
                ));
            }
        }
    }
    Ok((directory, timeouts))
}
/// `units.compact_window` and `units.compact_percent` of the policy, those present (R3, R4): what
/// every stage on Claude Code gets. Called only after `units` passed on the same policy.
pub(crate) fn compaction(policy: &Value) -> Map<String, Value> {
    ["compact_window", "compact_percent"]
        .into_iter()
        .filter_map(|k| Some((k.to_owned(), policy.get("units")?.get(k)?.clone())))
        .collect()
}
/// The member `units.github` (R3): the Lead's App, and the file of each repository's stage token.
#[derive(Default)]
pub(crate) struct Github {
    /// The App's id and the path of its private key (R42).
    pub lead_app: Option<(u64, String)>,
    /// The path of the stage token's file by repository (R41).
    pub stage_tokens: Map<String, Value>,
}
/// A path of the form `units.directory` has (R3).
fn path_form(d: &str) -> bool {
    d.starts_with('/')
        && (2..=400).contains(&d.len())
        && d.bytes().all(|c| (b'!'..=b'~').contains(&c))
}
/// `<owner>/<name>` of `specs/ap/unit.md` R9.
fn repository_form(t: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    matches!(t.split_once('/'), Some((o, n)) if part(o) && part(n) && n != "." && n != "..")
}
/// `units.github.lead_app`: exactly `{"id": <1 to 4,294,967,295>, "key": <path>}` (R3, R42).
pub(crate) fn lead_app(v: &Value) -> Result<(u64, String), Failure> {
    let m = v.as_object().filter(|m| m.len() == 2);
    let id = m.and_then(|m| m.get("id")?.as_u64());
    let id = id.filter(|n| (1..=u64::from(u32::MAX)).contains(n));
    let key = m.and_then(|m| m.get("key")?.as_str().filter(|k| path_form(k)));
    let why = "is not {\"id\": an integer of 1 to 4,294,967,295, \"key\": a path}";
    id.zip(key.map(str::to_owned))
        .ok_or_else(|| invalid("units.github.lead_app", why))
}
/// The member `units.github` read by its form alone: no file it names is opened (R3).
fn github_member(g: &Value) -> Result<Github, Failure> {
    let g = g
        .as_object()
        .ok_or_else(|| invalid("units.github", "is not an object"))?;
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
                    _ => return Err(invalid("units.github.stage_tokens", why)),
                }
            }
            other => {
                let member = format!("units.github.{other}");
                return Err(invalid(&member, "is not a member of this form"));
            }
        }
    }
    Ok(out)
}
/// The member `units.approval` (`specs/ap/policy.md` R20; R46 to R48): who approves an accepted
/// head of a `contract` unit, the paths that leave it to the Lead, and how often a merge so approved
/// opens a finding.
#[derive(Clone, Debug)]
pub(crate) struct Approval {
    /// `contract` is `verifier`: the run approves a `contract` unit's unguarded head (R47).
    pub by_verifier: bool,
    pub guarded: Vec<String>,
    pub sample: u64,
}
/// `units.approval` read by its form: exactly `contract`, `guarded` and `sample`.
fn approval_member(v: &Value) -> Result<Approval, Failure> {
    let m = v
        .as_object()
        .ok_or_else(|| invalid("units.approval", "is not an object"))?;
    for k in m.keys() {
        if !["contract", "guarded", "sample"].contains(&k.as_str()) {
            let member = format!("units.approval.{k}");
            return Err(invalid(&member, "is not a member of this form"));
        }
    }
    let by_verifier = match m.get("contract").and_then(Value::as_str) {
        Some("verifier") => true,
        Some("lead") => false,
        _ => {
            return Err(invalid(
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
        return Err(invalid("units.approval.guarded", why));
    };
    let sample = m.get("sample").and_then(Value::as_u64);
    let Some(sample) = sample.filter(|n| (2..=100).contains(n)) else {
        let why = "is not an integer of 2 to 100";
        return Err(invalid("units.approval.sample", why));
    };
    Ok(Approval {
        by_verifier,
        guarded,
        sample,
    })
}
/// `units.approval` of the policy, or none (R46 to R48).
pub(crate) fn approval(policy: &Value) -> Result<Option<Approval>, Failure> {
    match policy.get("units").and_then(|u| u.get("approval")) {
        None => Ok(None),
        Some(a) => approval_member(a).map(Some),
    }
}
/// `units.github` of the policy, or none (R3, R41).
pub(crate) fn github(policy: &Value) -> Result<Github, Failure> {
    match policy.get("units").and_then(|u| u.get("github")) {
        None => Ok(Github::default()),
        Some(g) => github_member(g),
    }
}
struct Tier {
    route: SelectedRoute,
    omit_effort: bool,
}

/// The static tier and its accounts by `specs/ap/policy.md` R6 (R4).
fn tier(u: &Value, which: &str, role: &str, policy: &Value) -> Result<Tier, Failure> {
    let t = &u[which];
    let (runtime, model) = (text(t, "runtime").unwrap_or_default(), text(t, "model"));
    if !matches!(runtime, "claude" | "agy" | "codex") {
        return Err(fail("tier_not_supported", which, json!(runtime)));
    }
    let model = model.unwrap_or_default();
    let keys = [
        format!("{runtime}/{role}"),
        format!("{runtime}/{model}"),
        runtime.into(),
    ];
    let accounts = &policy["accounts"];
    let key = keys.iter().find(|k| accounts.get(k.as_str()).is_some());
    let key = key.ok_or_else(|| error("account_not_mapped", which))?;
    let list = accounts[key.as_str()]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let paths: Vec<String> = list
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if paths.is_empty() || paths.len() > 5 || paths.len() != list.len() {
        return Err(invalid(&format!("accounts.{key}"), "is not 1 to 5 paths"));
    }
    let route = SelectedRoute {
        runtime: runtime.into(),
        model: model.into(),
        effort: t["effort"].as_str().unwrap_or_default().into(),
        accounts: paths,
    };
    Ok(Tier {
        route,
        omit_effort: t["effort"].is_null(),
    })
}

impl Tier {
    /// Select a live route for a stage about to launch and build its request members.
    fn live(
        &self,
        s: &mut impl System,
        policy: &Value,
        store: Option<&str>,
        role: &str,
        implementer_kind: Option<&str>,
        avoid: &[String],
    ) -> Result<Value, Failure> {
        let avoid = Avoid {
            runtimes: avoid,
            family: None,
        };
        let qualify_schema = implementer_kind == Some("schema");
        self.judged(
            s,
            policy,
            store,
            role,
            implementer_kind,
            qualify_schema,
            &avoid,
        )
        .map(|(req, _)| req)
    }
    /// [`Tier::live`] for a look that knows the family of the work it judges: the request members, and whether a
    /// look on that family was admitted (`quota::select_judged_route`, `specs/ap/policy.md` R22).
    #[allow(
        clippy::too_many_arguments,
        reason = "a judged route's inputs include schema qualification alongside bar checks"
    )]
    fn judged(
        &self,
        s: &mut impl System,
        policy: &Value,
        store: Option<&str>,
        role: &str,
        implementer_kind: Option<&str>,
        qualify_schema: bool,
        avoid: &Avoid<'_>,
    ) -> Result<(Value, Option<bool>), Failure> {
        let live = select_judged_route(
            s,
            policy,
            store,
            role,
            &self.route,
            implementer_kind,
            qualify_schema,
            None,
            avoid,
        )?;
        let selected = live.route;
        // Claude stages can resume on another account. AGY and Codex use one account per stage.
        let claude = selected.runtime == "claude";
        let mode = if claude { "auto" } else { "bypassPermissions" };
        let effort = if self.omit_effort
            && selected.runtime == self.route.runtime
            && selected.model == self.route.model
        {
            Value::Null
        } else {
            json!(selected.effort)
        };
        let mut req = json!({"runtime": selected.runtime, "model": selected.model, "effort": effort,
            "account": selected.accounts[0], "permission_mode": mode});
        if selected.accounts.len() > 1 && claude {
            req["next_accounts"] = json!(selected.accounts[1..]);
        }
        Ok((req, live.same_family))
    }
}
/// One word of a shell command line, single-quoted.
fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}
/// The pathspec that names exactly `path`, from the root (R26).
fn literal(path: &str) -> String {
    format!(":(top,literal){path}")
}
/// The policy file as one JSON object, or null.
fn policy_of(s: &impl System) -> Value {
    let file = s
        .policy_file()
        .and_then(|p| s.read(&p.to_string_lossy()).ok());
    file.and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
/// The directories and the lock of the unit `key`, of a checked form (R3, R5, R35): the units
/// directory is resolved once; `<key>/wt` is appended to it unresolved (R8).
fn locked(directory: &str, key: &str) -> Result<(PathBuf, File), Failure> {
    let io = |what: &str| fail("io_error", "directory", json!(what));
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true).mode(0o700);
    dirs.create(directory)
        .map_err(|_| io("the units directory cannot be made"))?;
    let root = std::fs::canonicalize(directory).map_err(|_| io("the units directory"))?;
    let home = root.join(key);
    match dirs.recursive(false).create(&home) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(io("the unit's")),
        _ if !real_dir(&home) => return Err(fail("worktree_failed", "directory", json!(home))),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).mode(0o600);
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let lock = options
        .open(home.join("lock"))
        .map_err(|_| io("the lock"))?;
    let held = rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive);
    held.map_err(|_| error("unit_run_active", "unit"))?;
    Ok((home, lock))
}
/// What the checks of a unit read before any action give (R2 to R4): its places and its tiers.
pub(crate) struct Checked {
    repo: String,
    branch: String,
    clone: String,
    reviews: Map<String, Value>,
    directory: String,
    timeouts: Map<String, Value>,
    compaction: Map<String, Value>,
    implementer: Tier,
    verifier: Tier,
    policy: Value,
    github: Github,
    approval: Option<Approval>,
    merge_check_minutes: u64,
    resolvable: crate::policy::Resolvable,
}
/// The checks `ap unit run` makes on the unit `u` of the key `key` before any action (R2 to R4): the
/// key, the repository, the branch, the policy's entries and the tiers. The dispatch pass
/// (`specs/ap/work.md` R10) calls the same function and checks bars separately (R27).
pub(crate) fn checked(s: &mut impl System, key: &str, u: &Value) -> Result<Checked, Failure> {
    if !key_form(key) {
        return Err(error("invalid_input", "unit"));
    }
    let repo = text(u, "repository").ok_or_else(|| error("no_repository", "unit"))?;
    let branch = text(u, "branch").map_or_else(|| format!("unit/{key}"), str::to_owned);
    // `git check-ref-format` only for a name of R10's form, which never begins with `-`.
    let format = args(&["check-ref-format", "--branch", &branch]);
    let named = branch_ok(&branch)
        && (s.call("git", &format, &Value::Null, 10_000)).is_ok_and(|r| r.success);
    if !named {
        return Err(fail("invalid_branch", "branch", json!(branch)));
    }
    let clone = clone_of(s, repo)?;
    // `clone_of` read the file as one JSON object.
    let policy = policy_of(s);
    let reviews = page_review::policy(s)?;
    let (directory, timeouts) = units(&policy)?;
    let compaction = compaction(&policy);
    let github = github(&policy)?;
    let approval = approval(&policy)?;
    let merge_check_minutes = crate::policy::merge(&policy)?.check_minutes;
    let resolvable = crate::policy::resolvable_of(&policy, repo)?;
    let implementer = tier(u, "implementer", "implementer", &policy)?;
    quota::config(&policy)?;
    let verifier = tier(u, "verifier", "reviewer", &policy)?;
    Ok(Checked {
        resolvable,
        github,
        approval,
        merge_check_minutes,
        repo: repo.to_owned(),
        branch,
        clone,
        reviews,
        directory,
        timeouts,
        compaction,
        implementer,
        verifier,
        policy,
    })
}
/// The checks before any effect (R1 to R4), then the directories and the lock (R3, R5).
fn prepare(s: &mut impl System, store: Option<&str>, key: &str) -> Result<(Run, File), Failure> {
    if object::lead_in_environment(s) {
        return Err(error("role_in_environment", "ONT_ROLE"));
    }
    if !key_form(key) {
        return Err(error("invalid_input", "unit"));
    }
    let u = at(store::get_of::<objects::Unit>(s, store, key), "unit")?;
    let u = u.ok_or_else(|| error("unknown_unit", "unit"))?;
    let c = checked(s, key, &u)?;
    // The status needs the Lead's App; the run alone refuses its absence, before the lock (R41).
    if c.github.lead_app.is_none() {
        return Err(error("github_not_mapped", "lead_app"));
    }
    let token_file = object::member_of(&c.github.stage_tokens, &c.repo).map(|(_, v)| v);
    let token_file = token_file.and_then(Value::as_str).map(str::to_owned);
    let (home, lock) = locked(&c.directory, key)?;
    let drawn = new_session_id(s)?.replace('-', "");
    let dir = c.reviews.get("directory").and_then(Value::as_str);
    let run = Run {
        store: store.map(str::to_owned),
        key: key.to_owned(),
        session: format!("u-{key}"),
        prefix: format!("ur-{}", &drawn[..16]),
        repo: c.repo,
        branch: c.branch,
        clone: c.clone,
        wt: home.join("wt").to_string_lossy().into_owned(),
        home,
        reviews: PathBuf::from(dir.unwrap_or(REVIEWS)),
        implementer: c.implementer,
        verifier: c.verifier,
        policy: c.policy,
        timeouts: c.timeouts,
        compaction: c.compaction,
        token_file,
        approval: c.approval,
        merge_check_minutes: c.merge_check_minutes,
        resolvable: c.resolvable,
        u,
        rev: String::new(),
        base: String::new(),
        pr_head: None,
        applied: false,
        resumed_not_started: false,
        done: Done::default(),
    };
    Ok((run, lock))
}

/// Whether an author record is of a stage that asked for the PC: its record has `host`
/// (`specs/ap/run.md` R63), whether it ran there or here (R59).
fn asked_pc(rec: &Value) -> bool {
    rec.get("host").is_some_and(|h| !h.is_null())
}

fn author_new_session(previous: &Value, tier: &Value) -> Option<&'static str> {
    let runtime = runtime_of(tier);
    if asked_pc(previous) {
        Some(PATCH_FRESH)
    } else if runtime_of(previous) != runtime {
        Some(NEW_SESSION)
    } else if runtime == Some("codex") {
        Some(
            "This is a fresh Codex session. Use the worktree as your previous context for this frame. Read git status and git log origin/main..HEAD to see what the earlier stage left.",
        )
    } else if runtime == Some("agy") && previous["account"] != tier["account"] {
        Some(
            "This is a fresh AGY session on the selected account. Use the worktree as your previous context for this frame. Read git status and git log origin/main..HEAD to see what the earlier stage left.",
        )
    } else if runtime == Some("agy") && previous["model"] != tier["model"] {
        Some(
            "This is a fresh AGY session on the selected model. Use the worktree as your previous context for this frame. Read git status and git log origin/main..HEAD to see what the earlier stage left.",
        )
    } else if runtime == Some("claude") && previous["model"] != tier["model"] {
        Some(
            "This is a fresh Claude session on the selected model. Use the worktree as your previous context for this frame. Read git status and git log origin/main..HEAD to see what the earlier stage left.",
        )
    } else {
        None
    }
}

impl Run {
    fn store(&self) -> Option<&str> {
        self.store.as_deref()
    }
    /// One apply as the client `ap`, the agent `ap-unit`, the session `u-<key>` and the role `dispatch` (R1).
    fn apply<A: Action>(&mut self, s: &mut impl System, action: &A) -> Result<Applied, Failure> {
        let rid = self.rid();
        self.apply_as(s, rid, action)
    }
    fn apply_as<A: Action>(
        &mut self,
        s: &mut impl System,
        rid: String,
        action: &A,
    ) -> Result<Applied, Failure> {
        let actor = Actor {
            agent: "ap-unit",
            session: &self.session,
            role: "dispatch",
        };
        let applied = store::apply_action(s, self.store.as_deref(), &actor.call(rid), action);
        self.applied |= applied.is_ok();
        at(applied, A::NAME)
    }
    /// One apply of `apply_as` with the role the action's grant names: a role is a claim among root
    /// callers (`specs/ap/roles.md` R6), and `record_approval_packet` (R64) claims `lead`.
    fn apply_claiming<A: Action>(
        &mut self,
        s: &mut impl System,
        rid: String,
        role: &str,
        action: &A,
    ) -> Result<Applied, Failure> {
        let actor = Actor {
            agent: "ap-unit",
            session: &self.session,
            role,
        };
        let applied = store::apply_action(s, self.store.as_deref(), &actor.call(rid), action);
        self.applied |= applied.is_ok();
        at(applied, A::NAME)
    }
    /// The `intent` of an action of an objective unit, copied from the unit's head; the head is the store's, so
    /// what `Id::from_value` does not read ends the form before the action (`name`), nothing applied.
    fn intent(&self, name: &str) -> Result<Option<Id<objects::Intent>>, Failure> {
        match self.u["lane"] == "objective" {
            true => store::id_of(&self.u["intent"], name),
            false => Ok(None),
        }
    }
    /// A new request id `ur-<16 hex>-<counter>` (R1).
    fn rid(&mut self) -> String {
        self.done.count += 1;
        format!("{}-{}", self.prefix, self.done.count)
    }
    fn reread(&mut self, s: &mut impl System) -> Result<(), Failure> {
        let u = at(
            store::head_of::<objects::Unit>(s, self.store(), &self.key),
            "unit",
        )?;
        let (rev, u) = u.ok_or_else(|| error("store_answer_unreadable", "unit"))?;
        self.u = u;
        self.rev = rev;
        Ok(())
    }
    /// Write `<units_dir>/<key>/last_refusal.json` (mode 0600, atomic rename) on a refused run.
    fn write_last_refusal(&self, code: &str, wall: std::time::SystemTime) {
        let new = self.home.join("last_refusal.json.new");
        let target = self.home.join("last_refusal.json");
        let _ = std::fs::remove_file(&new);
        let body = json!({
            "code": code,
            "revision": self.rev,
            "at": crate::run::stamp(wall),
        });
        let Ok(bytes) = serde_json::to_vec(&body) else {
            return;
        };
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        if options
            .open(&new)
            .and_then(|mut f| f.write_all(&bytes))
            .is_ok()
        {
            let _ = std::fs::rename(&new, &target);
        } else {
            let _ = std::fs::remove_file(&new);
        }
    }
    /// Remove `<units_dir>/<key>/last_refusal.json` when a run starts or ends merged/accepted/stopped.
    fn clear_last_refusal(&self) {
        let _ = std::fs::remove_file(self.home.join("last_refusal.json"));
    }
    /// `start_unit` from `ready`, `resume_unit` from `stopped` (R6).
    fn begin(&mut self, s: &mut impl System) -> Result<(), Failure> {
        let unit = Id::new(&self.key);
        if self.u["state"] == "ready" {
            let intent = self.intent(actions::StartUnit::NAME)?;
            self.apply(s, &actions::StartUnit { intent, unit })?;
        } else {
            let intent = self.intent(actions::ResumeUnit::NAME)?;
            self.apply(s, &actions::ResumeUnit { intent, unit })?;
        }
        self.u["state"] = json!("running");
        Ok(())
    }
    /// The take-over of a cut run applies nothing: an active hold whose subject is the unit or its intent
    /// refuses it (R6).
    fn held(&mut self, s: &mut impl System) -> Result<(), Failure> {
        let active =
            json!({"eq": [properties::Hold::Status.name(), values::HoldStatus::Active.as_str()]});
        let holds = at(
            store::search_of::<objects::Hold>(s, self.store(), vec![active]),
            "holds",
        )?;
        let intent = self.u["intent"]["native_key"].as_str();
        let named = |f: &Value| {
            let subject = &f[properties::Hold::Subject.name()];
            let key = subject["native_key"].as_str();
            match subject["object_type"].as_str() {
                Some(objects::Unit::NAME) => key == Some(self.key.as_str()),
                Some(objects::Intent::NAME) => key.is_some() && key == intent,
                _ => false,
            }
        };
        match holds.iter().find(|(_, f)| named(f)) {
            Some((key, _)) => Err(fail("held", "unit", json!(key))),
            None => Ok(()),
        }
    }

    /// The author records by `<n>` (R3).
    fn authors(&self) -> Vec<Author> {
        let mut list = vec![];
        for e in std::fs::read_dir(&self.home)
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some((n, rest)) = name.split_once('.') else {
                continue;
            };
            let role = rest
                .strip_suffix(".md.run.json")
                .filter(|r| ["implementer", "fixer"].contains(r));
            let path = self.home.join(&name).to_string_lossy().into_owned();
            if let (Ok(n), Some(role), Some(rec)) = (n.parse::<u64>(), role, json_file(&path)) {
                list.push((
                    n,
                    Author {
                        role: role.to_owned(),
                        path,
                        rec,
                    },
                ));
            }
        }
        list.sort_by_key(|(n, _)| *n);
        list.into_iter().map(|(_, a)| a).collect()
    }
    /// The next stage's `<n>`: one more than any `<n>.` of the unit's directory.
    fn next(&self) -> u64 {
        let entries = std::fs::read_dir(&self.home)
            .into_iter()
            .flatten()
            .flatten();
        let numbers = entries.filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.split_once('.')
                .and_then(|(n, _)| n.parse::<u64>().ok())
        });
        numbers.max().unwrap_or(0) + 1
    }
    /// A new prompt file of mode 0600 under `<directory>/<key>/`.
    fn prompt(&self, name: &str, text: &str) -> Step<String> {
        let path = self.home.join(name);
        let mut options = std::fs::OpenOptions::new();
        let file = options.write(true).create_new(true).mode(0o600).open(&path);
        let written = file.and_then(|mut f| f.write_all(text.as_bytes()));
        written.map_err(|_| Halt::Stop("io_error".into(), name.into()))?;
        Ok(path.to_string_lossy().into_owned())
    }
    /// A stage's end state and the first bytes of its answer.
    fn answered(out: &str, rec: &Value) -> String {
        let answer = std::fs::read(out).unwrap_or_default();
        let state = rec["state"].as_str().unwrap_or("failed");
        cut(
            &format!("{state}: {}", String::from_utf8_lossy(&answer)),
            DETAIL,
        )
    }
    /// The `ap run` request of a stage of `tier` in the worktree (R4, R11, R19).
    fn stage(&self, tier: &Value, role: &str, timeout: &str, (prompt, out): (&str, &str)) -> Value {
        let mut req = tier.clone();
        (req["role"], req["cwd"], req["prompt"]) = (json!(role), json!(self.wt), json!(prompt));
        (req["out"], req["unit"]) = (json!(out), json!(self.key));
        req["timeout_seconds"] = self.timeouts[timeout].clone();
        if let Some(store) = &self.store {
            req["store"] = json!(store);
        }
        self.compact(&mut req);
        req
    }
    /// The compaction of `units` for a stage on Claude Code by the request's runtime, none for
    /// another runtime (R4).
    fn compact(&self, req: &mut Value) {
        let Some(m) = req.as_object_mut() else {
            return;
        };
        if m.get("runtime").and_then(Value::as_str) == Some("claude") {
            m.extend(self.compaction.clone());
        } else {
            m.remove("compact_window");
            m.remove("compact_percent");
        }
    }

    /// The reviews of the unit of any kind in `reviews_of_unit` (R7, R18).
    fn reviews_of(&mut self, s: &mut impl System) -> Step<Vec<(String, Value)>> {
        let args = json!({"unit": self.key});
        let keys = at(
            store::view_keys(s, self.store(), "reviews_of_unit", args),
            "reviews",
        )?;
        let mut list = vec![];
        for k in keys {
            let v = at(
                store::get_of::<objects::Review>(s, self.store(), &k),
                "reviews",
            )?;
            if let Some(v) = v {
                list.push((k, v));
            }
        }
        Ok(list)
    }
    /// The reviews of kind `packet` of the unit (R18).
    fn verdicts(&mut self, s: &mut impl System) -> Step<Verdicts> {
        let mut list: Vec<_> = self
            .reviews_of(s)?
            .into_iter()
            .filter(|(_, v)| v["kind"] == "packet")
            .collect();
        let started = |v: &Value| v["started_at"].as_str().map(str::to_owned);
        list.sort_by_key(|(k, v)| (started(v), v["round"].as_u64(), k.clone()));
        let amended = self.u["amended_at"].as_str().unwrap_or_default().to_owned();
        Ok(Verdicts { list, amended })
    }
    /// A review's report path, by its key (checked) and never by a member of the store (R3).
    fn report(&self, key: &str) -> Option<String> {
        let path = self.reviews.join(format!("{key}.md"));
        key_ok(key).then(|| path.to_string_lossy().into_owned())
    }
    /// `close_unit_review`; a session the store refuses as a writer closes `abandoned` with the
    /// session `u-<key>:recovery` (R7). True when the review closed as asked.
    fn close(&mut self, s: &mut impl System, review: &str, e: Closing) -> Step<bool> {
        let recovery = format!("{}:recovery", self.session);
        let session = e.session.unwrap_or_else(|| recovery.clone());
        let action = actions::CloseUnitReview {
            account: e.account,
            report: e.report.map(values::FilePath),
            report_sha256: e.sha.map(values::Sha256Hex),
            review: Id::new(review),
            session: Some(session.clone()),
            unit: Some(Id::new(&self.key)),
            verdict: values::ReviewVerdict(e.verdict.to_owned()),
        };
        match self.apply(s, &action) {
            Ok(_) => Ok(true),
            Err(f) if store::code(&f) == "writer_cannot_review" && session != recovery => self
                .close(s, review, Closing::abandoned(Some(recovery)))
                .map(|_| false),
            Err(f) => Err(f.into()),
        }
    }

    /// The leftovers of a cut run, before the loop (R7), covering both `packet` and
    /// `integration` (R48) reviews left `running`.
    fn leftovers(&mut self, s: &mut impl System) -> Step {
        for a in self.authors() {
            self.end_stage(s, &a.path, &a.rec)?;
        }
        let reviews = self.reviews_of(s)?;
        for (k, _) in reviews.iter().filter(|(_, r)| {
            r["status"] == "running" && matches!(r["kind"].as_str(), Some("packet" | "integration"))
        }) {
            let record = self.report(k).map(|out| format!("{out}.run.json"));
            let rec = record.as_deref().and_then(json_file);
            if let (Some(path), Some(rec)) = (&record, &rec) {
                self.end_stage(s, path, rec)?;
            }
            let session = rec.as_ref().and_then(session);
            self.close(s, k, Closing::abandoned(session.map(str::to_owned)))?;
        }
        // No stage of the unit lives now: every scratch directory goes, the one a killed `ap run`
        // left (its record still `running`) among them; no link is followed (R7).
        let scratch = self.home.join("scratch");
        if real_dir(&scratch) {
            for e in std::fs::read_dir(&scratch).into_iter().flatten().flatten() {
                let p = e.path();
                let _ = match p.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    true => std::fs::remove_dir_all(&p),
                    false => std::fs::remove_file(&p),
                };
            }
        }
        Ok(())
    }
    /// A stage of a cut run: its unit stopped and read as ended, its run closed (R7).
    fn end_stage(&mut self, s: &mut impl System, path: &str, rec: &Value) -> Step {
        let running = rec["state"] == "running";
        if let Some(name) = rec["unit"].as_str().filter(|_| running)
            && !(stage_unit(name) && unit_ended(s, name, true))
        {
            return failed("run_still_active", "record", json!(name));
        }
        let closed = ["applied", "already_applied"].map(|c| rec["run_object"]["close"] == c);
        let run = rec["run_object"]["key"]
            .as_str()
            .filter(|_| closed == [false, false]);
        let Some(run) = run else { return Ok(()) };
        let found = store::get_of::<objects::Run>(s, self.store(), run)
            .ok()
            .flatten();
        if !found.is_some_and(|r| r["record"] == path && r["status"] == "running") {
            return Ok(());
        }
        let state = if running {
            "killed"
        } else {
            rec["state"].as_str().unwrap_or("failed")
        };
        let action = actions::CloseRun {
            cache_read_tokens: None,
            cache_write_tokens: None,
            duration_seconds: crate::run::duration_seconds(rec, Some(s.wall())),
            input_tokens: None,
            limit: None,
            output_tokens: None,
            record: None,
            run: Id::new(run),
            served_by: None,
            session: session(rec).map(str::to_owned),
            settled_usd_micros: None,
            state: state.to_owned(),
            stream: None,
        };
        let out = path.strip_suffix(".run.json").unwrap_or(path);
        let rid = format!("run-{}-close", &digest(out.as_bytes())[..32]);
        // The stage's own request id; the store's answer is the run's, and a later call tries again.
        let _ = store::close_run_action(s, self.store(), rid, &action);
        Ok(())
    }

    fn git(&self, s: &mut impl System, dir: &str, words: &[&str]) -> Step<String> {
        let out = review::git(s, dir, words);
        let out = out.map_err(|_| Halt::Stop("git_failed".into(), words.join(" ")))?;
        Ok(out.trim_end().to_owned())
    }
    fn git_ok(&self, s: &mut impl System, dir: &str, words: &[&str]) -> bool {
        review::git(s, dir, words).is_ok()
    }
    /// `git fetch origin <what>` in the clone within 120 seconds (R8, R12), no hook run (R39).
    fn fetch(&self, s: &mut impl System, what: &str) -> Step {
        let mut words = vec!["--no-replace-objects", "-C", &self.clone];
        words.extend(GIT_SAFE);
        words.extend(["fetch", "--quiet", "origin", what]);
        let mut fetched = s.call("git", &args(&words), &Value::Null, 120_000);
        // A fetch of `main` that raced another one on the same clone is tried once more (R8).
        if what == "main"
            && fetched
                .as_ref()
                .is_ok_and(|r| !r.success && racing(&r.bytes))
        {
            s.pause(Duration::from_secs(1));
            fetched = s.call("git", &args(&words), &Value::Null, 120_000);
        }
        match fetched.is_ok_and(|r| r.success) {
            true => Ok(()),
            false => stop("fetch_failed", what),
        }
    }
    fn gh(&self, s: &mut impl System, words: &str) -> Step<Value> {
        // A transient failure of the hosting service is tried again, twice at most, after 10 and
        // then 30 seconds (R9); a retry adds nothing to the store.
        let mut reply = crate::gate::call_gh(
            s,
            &self.policy,
            Some(&self.repo),
            &args(&w(words)),
            &Value::Null,
            60_000,
        );
        for pause in [10, 30] {
            let transient = match &reply {
                Ok(r) if r.success => false,
                Ok(r) => transient(&crate::unit::redact(&r.bytes)),
                Err(f) if f.code == "stage_token_unreadable" => false,
                Err(_) => true,
            };
            if !transient {
                break;
            }
            s.pause(Duration::from_secs(pause));
            reply = crate::gate::call_gh(
                s,
                &self.policy,
                Some(&self.repo),
                &args(&w(words)),
                &Value::Null,
                60_000,
            );
        }
        if let Err(f) = &reply
            && f.code == "stage_token_unreadable"
        {
            return stop("stage_token_unreadable", f.detail.clone());
        }
        // A call that ran and failed keeps its reply, redacted, in the detail (R22, R25).
        if let Some(r) = reply.as_ref().ok().filter(|r| !r.success) {
            let reply = crate::unit::redact(&r.bytes);
            let detail = json!({"call": &words[..7], "reply": reply});
            return said("github_unreadable", detail, reply);
        }
        let v = reply.ok();
        let v = v.and_then(|r| serde_json::from_slice::<Value>(&r.stdout).ok());
        v.map_or_else(|| stop("github_unreadable", &words[..7]), Ok)
    }
    /// The open pull request of the branch against `main` from the repository itself (R9).
    fn list(&self, s: &mut impl System) -> Step<Option<(u64, String)>> {
        let fields = "number,headRefOid,headRefName,baseRefName,isCrossRepository,headRepositoryOwner,headRepository";
        let (repo, branch) = (&self.repo, &self.branch);
        let words = format!(
            "pr list --repo {repo} --head {branch} --base main --state open --json {fields}"
        );
        let v = self.gh(s, &words)?;
        let own = |p: &&Value| p["baseRefName"] == "main" && self.of_branch(p);
        let list: Vec<&Value> = v.as_array().into_iter().flatten().filter(own).collect();
        let [p] = list.as_slice() else {
            return match list.len() {
                0 => Ok(None),
                n => stop("pull_request_ambiguous", json!({"count": n})),
            };
        };
        let n = p["number"].as_u64().filter(|n| *n > 0);
        let head = p["headRefOid"]
            .as_str()
            .filter(|h| hex40(h))
            .map(str::to_owned);
        n.zip(head)
            .map_or_else(|| stop("github_unreadable", "pr list"), |p| Ok(Some(p)))
    }
    /// A pull request whose head branch is the unit's branch of the repository itself (R9, R10).
    fn of_branch(&self, p: &Value) -> bool {
        let (owner, name) = self.repo.split_once('/').unwrap_or_default();
        let same = |a: &Value, b: &str| a.as_str().is_some_and(|a| a.eq_ignore_ascii_case(b));
        p["headRefName"] == self.branch.as_str()
            && p["isCrossRepository"] == false
            && same(&p["headRepositoryOwner"]["login"], owner)
            && same(&p["headRepository"]["name"], name)
    }
    /// Pull request `n` as the hosting service shows it: its state and head (checked), its base, its
    /// head branch and repository, its merge commit.
    fn pull(&self, s: &mut impl System, n: u64) -> Step<Value> {
        let fields = "state,baseRefName,headRefOid,headRefName,isCrossRepository,headRepositoryOwner,headRepository,mergeCommit";
        let v = self.gh(
            s,
            &format!("pr view {n} --repo {} --json {fields}", self.repo),
        )?;
        let head = v["headRefOid"].as_str().is_some_and(hex40);
        match (v["state"].is_string(), head) {
            (true, true) => Ok(v),
            _ => stop("github_unreadable", "pr view"),
        }
    }
    /// The state and the head of pull request `n`.
    fn view(&self, s: &mut impl System, n: u64) -> Step<(String, String)> {
        let v = self.pull(s, n)?;
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        Ok((text("state"), text("headRefOid")))
    }
    /// The read of the hosting service at the start of a pass (R9).
    fn read(&mut self, s: &mut impl System) -> Step<Option<(u64, String)>> {
        if let Some(n) = self.u["pull_request"].as_u64() {
            let (state, head) = self.view(s, n)?;
            if state != "OPEN" {
                return stop(
                    "pull_request_not_open",
                    json!({"pull_request": n, "state": state}),
                );
            }
            return Ok(Some((n, head)));
        }
        let found = self.list(s)?;
        if let (Some((n, _)), true) = (&found, self.authors().is_empty()) {
            return stop("branch_in_use", json!({"pull_request": n}));
        }
        Ok(found)
    }
    /// After an author stage, its local head seen as the pull request's head within 120 seconds
    /// (R20); without a pull request, until one shows or the bound passes.
    fn wait(&mut self, s: &mut impl System) -> Step {
        let local = self.git(s, &self.wt, &["rev-parse", "HEAD"])?;
        let deadline = s.now() + Duration::from_secs(120);
        loop {
            let seen = match self.u["pull_request"].as_u64() {
                Some(n) => self.view(s, n).ok().map(|(_, h)| h),
                None => self.list(s).ok().flatten().map(|(_, h)| h),
            };
            match seen {
                Some(h) if h == local => return Ok(()),
                None if s.now() >= deadline && self.u["pull_request"].is_null() => return Ok(()),
                _ if s.now() >= deadline => return stop("head_not_seen", json!({"head": local})),
                _ => s.pause(Duration::from_secs(5)),
            }
        }
    }

    /// The clone's worktree entry whose path is exactly `wt` (R8).
    fn entry(&self, s: &mut impl System) -> Step<Option<String>> {
        let list = self.git(s, &self.clone, &["worktree", "list", "--porcelain"])?;
        let first = format!("worktree {}", self.wt);
        let found = list
            .split("\n\n")
            .find(|e| e.lines().next() == Some(first.as_str()));
        Ok(found.map(str::to_owned))
    }
    /// No worktree: a new branch from the base, or the unit's own branch as it is (R10).
    fn make_worktree(&mut self, s: &mut impl System) -> Step {
        let (clone, wt, branch) = (&self.clone, &self.wt, &self.branch);
        let reference = format!("refs/heads/{branch}");
        let exists = self.git_ok(s, clone, &["rev-parse", "--verify", "--quiet", &reference]);
        let added = if exists {
            let entry = self.entry(s)?;
            let own = entry.is_some_and(|e| e.lines().any(|l| l == format!("branch {reference}")));
            // A pull request the unit holds makes the branch its own only as that one's head branch.
            let held = match self.u["pull_request"].as_u64().filter(|_| !own) {
                Some(n) => self.of_branch(&self.pull(s, n)?),
                None => own,
            };
            if !held {
                return stop("branch_in_use", json!({"branch": branch}));
            }
            self.no_links_to_come(s)?;
            self.git(s, clone, &["worktree", "add", "--quiet", wt, branch])
        } else {
            self.no_links_to_come(s)?;
            self.git(
                s,
                clone,
                &["worktree", "add", "--quiet", "-b", branch, wt, &self.base],
            )
        };
        added
            .map(|_| ())
            .or_else(|_| stop("worktree_failed", "git worktree add"))
    }
    /// R40's read before `git worktree add`: `<G>` by one Git call, the two branch paths alone.
    fn no_links_to_come(&self, s: &mut impl System) -> Step {
        let g = self.common_dir(s)?;
        self.no_links(&g, None)
    }
    /// The worktree as read, after its guards (R8).
    fn tree(&self, s: &mut impl System) -> Step<Tree> {
        if !real_dir(&self.home) || !real_dir(Path::new(&self.wt)) {
            return stop("worktree_failed", "not a directory");
        }
        let Some(entry) = self.entry(s)? else {
            return stop("worktree_failed", "no worktree of the clone at this path");
        };
        let dirs = self.git_dirs(s)?;
        self.no_links(&dirs.0, Some(&dirs.1))?;
        let on_branch = entry
            .lines()
            .any(|l| l == format!("branch refs/heads/{}", self.branch));
        let wt = self.wt.as_str();
        let status = self.git(
            s,
            wt,
            &[
                "status",
                "--porcelain",
                "--untracked-files=normal",
                "--ignore-submodules=all",
            ],
        )?;
        let head = self.git(s, wt, &["rev-parse", "HEAD"])?;
        let ahead = self.git(
            s,
            wt,
            &["rev-list", "--count", &format!("{}..HEAD", self.base)],
        )?;
        let changed = status.lines().count();
        Ok(Tree {
            clean: changed == 0,
            head,
            on_branch,
            ahead,
            changed,
            dirs,
        })
    }

    /// `<G>`: what `git rev-parse --path-format=absolute --git-common-dir` prints in the clone (R8).
    fn common_dir(&self, s: &mut impl System) -> Step<String> {
        let words = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        self.git(s, &self.clone, &words)
    }
    /// The read of R40 for the unit's branch: a stop `git_dir_link` or `worktree_failed`.
    fn no_links(&self, g: &str, admin: Option<&str>) -> Step {
        match read_links(g, admin, &self.branch) {
            Links::Clear => Ok(()),
            Links::Found(links) => stop("git_dir_link", link_detail(&links)),
            Links::Unreadable(at) => stop(
                "worktree_failed",
                format!("git directory unreadable: {}", shown(&at)),
            ),
        }
    }
    /// The clone's Git directory `<G>` and the worktree's administrative directory `<A>`, after the
    /// guard that the worktree names its own Git directory and nothing else (R8).
    fn git_dirs(&self, s: &mut impl System) -> Step<(String, String)> {
        let g = self.common_dir(s)?;
        // The one line of a regular file that is not a link.
        let line = |p: &Path| -> Option<String> {
            p.symlink_metadata()
                .ok()
                .filter(|m| m.file_type().is_file())?;
            let text = std::fs::read_to_string(p).ok()?;
            let text = text.strip_suffix('\n').unwrap_or(&text);
            (!text.contains('\n')).then(|| text.to_owned())
        };
        let dotgit = Path::new(&self.wt).join(".git");
        let admin = line(&dotgit).and_then(|l| l.strip_prefix("gitdir: ").map(str::to_owned));
        let Some(admin) = admin else {
            return stop("worktree_failed", "git directory");
        };
        let name = admin.strip_prefix(&format!("{g}/worktrees/"));
        let one = name.is_some_and(|n| !n.is_empty() && !n.contains('/') && n != "." && n != "..");
        let at = Path::new(&admin);
        let back = dotgit.to_string_lossy();
        let named = one
            && at.symlink_metadata().is_ok_and(|m| m.is_dir())
            && line(&at.join("gitdir")).as_deref() == Some(&*back)
            && line(&at.join("commondir")).as_deref() == Some("../..");
        match named {
            true => Ok((g, admin)),
            false => stop("worktree_failed", "git directory"),
        }
    }
    /// The `limits` and the `env` of the stage `<n>` (R38): a scratch directory of its own, a Cargo
    /// home in the scratch directory, the state of `gh` shown only to an author with the host's login
    /// (`host`, R41); for an author also the worktree and what a commit, a merge, a fetch and a push
    /// write of the clone's Git directory, after the run made those paths and set the `origin/main`
    /// of the stage's own view to the base; then, read-only, the files its prompt names (`files`:
    /// the verifier's report for a fixer, the description and the author's answer for a verifier).
    fn limits(
        &self,
        s: &mut impl System,
        n: u64,
        author: bool,
        host: bool,
        files: &[String],
    ) -> Step<(Value, Value)> {
        let mut dirs = std::fs::DirBuilder::new();
        dirs.mode(0o700);
        let made = |dirs: &std::fs::DirBuilder, p: &Path| match dirs.create(p) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
            _ => Ok(()),
        };
        let scratch = self.home.join("scratch");
        made(&dirs, &scratch).map_err(|_| Halt::Stop("io_error".into(), "scratch".into()))?;
        let at = scratch.join(n.to_string()).to_string_lossy().into_owned();
        let env = json!({"CARGO_HOME": format!("{at}/cargo")});
        let mut limits = json!({"scratch": at});
        if author && host {
            limits["show"] = json!(["~/.config/gh"]);
        }
        if !author {
            if !files.is_empty() {
                limits["read_only"] = json!(files);
            }
            return Ok((limits, env));
        }
        // The directories of the ref and the reflog are bound over: a branch of one component would
        // put the unit's own directories over every branch of the clone (R38).
        if !self.branch.contains('/') {
            return stop("invalid_input", json!({"field": "branch"}));
        }
        let (g, admin) = self.git_dirs(s)?;
        // The commits of an earlier stage reach `<G>` before the run writes the stage's ref (R51).
        self.import(s)?;
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let (gp, branch) = (Path::new(&g), Path::new(&self.branch));
        // A relative line of `<G>`'s alternates would be read against the view's `base` (R38).
        let lines = std::fs::read_to_string(gp.join("objects/info/alternates")).unwrap_or_default();
        if (lines.lines()).any(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('/')) {
            return stop("worktree_failed", "git directory alternates");
        }
        let holder = |p: PathBuf| p.parent().map(Path::to_path_buf).unwrap_or(p);
        let refs = holder(gp.join("refs/heads").join(branch));
        let logs = holder(gp.join("logs/refs/heads").join(branch));
        let targets = [
            gp.join("refs/remotes/origin"),
            gp.join("logs/refs/remotes/origin"),
            gp.join("refs/tags"),
        ];
        let failed = |what: &str| Halt::Stop("worktree_failed".into(), what.into());
        let info = gp.join("objects/info");
        for d in [&refs, &logs, &info].into_iter().chain(&targets) {
            std::fs::create_dir_all(d).map_err(|_| failed("git directory"))?;
        }
        // The unit's own objects, the directories of its ref and its reflog, and the place of the
        // clone's objects in the view, each a directory of mode 0700 and not a link (R38).
        let own = [OBJECTS, HEADS, LOGS, BASE].map(|d| self.home.join(d));
        let own_info = own[0].join("info");
        for d in own.iter().chain([&own_info]) {
            made(&dirs, d).map_err(|_| failed("objects"))?;
            if !real_dir(d) {
                return stop("worktree_failed", "objects");
            }
        }
        let remotes = self.home.join("remotes");
        let sources = ["refs", "logs", "tags"].map(|d| remotes.join(d));
        made(&dirs, &remotes).map_err(|_| failed("remotes"))?;
        if !real_dir(&remotes) {
            return stop("worktree_failed", "remotes");
        }
        for d in &sources {
            made(&dirs, d).map_err(|_| failed("remotes"))?;
        }
        let worktree_config = Path::new(&admin).join("config.worktree");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o644);
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        match options.open(&worktree_config) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                return stop("worktree_failed", "git directory");
            }
            _ => {}
        }
        // `origin/main` of the stage's view is the base: a new file of the run's own, renamed over
        // the name a stage could have made a link or a directory (R38).
        let main = sources[0].join("main");
        if main.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            std::fs::remove_dir_all(&main).map_err(|_| failed("remotes"))?;
        }
        let new = remotes.join("main.new");
        let _ = std::fs::remove_file(&new);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        let written = options
            .open(&new)
            .and_then(|mut f| f.write_all(format!("{}\n", self.base).as_bytes()));
        written.map_err(|_| failed("remotes"))?;
        std::fs::rename(&new, &main).map_err(|_| failed("remotes"))?;
        // The stage's ref is `<G>`'s value of the branch, which the run also keeps in `written`;
        // the alternates of the unit's objects name the clone's objects as the view shows them.
        let reference = format!("refs/heads/{}", self.branch);
        let value = self.git(
            s,
            &self.clone,
            &["rev-parse", "--verify", "--quiet", &reference],
        )?;
        if !hex40(&value) {
            return stop("worktree_failed", "heads");
        }
        let line = format!("{value}\n");
        let new = self.home.join("heads.new");
        renamed(&new, &self.heads_file(), line.as_bytes()).map_err(|_| failed("heads"))?;
        let new = self.home.join("written.new");
        renamed(&new, &self.home.join(WRITTEN), line.as_bytes()).map_err(|_| failed("heads"))?;
        let new = self.home.join("alternates.new");
        let alternates = self.alternates();
        renamed(&new, &own_info.join("alternates"), alternates.as_bytes())
            .map_err(|_| failed("objects"))?;
        let wt = Path::new(&self.wt);
        let a = Path::new(&admin);
        // The clone's objects, ref and reflog of the branch are reached only through the `over`
        // pairs: the stage writes its own directories, never `<G>` (R38).
        limits["write"] = json!([self.wt, admin]);
        let mut pairs: Vec<Value> = (sources.iter().zip(&targets))
            .map(|(from, to)| json!([text(from), text(to)]))
            .collect();
        pairs.push(json!([text(&own[0]), text(&gp.join("objects"))]));
        pairs.push(json!([text(&own[1]), text(&refs)]));
        pairs.push(json!([text(&own[2]), text(&logs)]));
        limits["over"] = json!(pairs);
        let mut read_only = vec![
            json!(text(&wt.join(".git"))),
            json!(text(&a.join("commondir"))),
            json!(text(&a.join("gitdir"))),
            json!(text(&worktree_config)),
            json!(text(&a.join("HEAD"))),
            json!([text(&gp.join("objects")), text(&own[3])]),
            json!([text(&own_info), text(&info)]),
        ];
        read_only.extend(files.iter().map(|f| json!(f)));
        limits["read_only"] = json!(read_only);
        Ok((limits, env))
    }
    /// The file of the unit's branch in `<directory>/<key>/heads`: its last component (R38).
    fn heads_file(&self) -> PathBuf {
        let leaf = self.branch.rsplit('/').next().unwrap_or(&self.branch);
        self.home.join(HEADS).join(leaf)
    }
    /// The bytes of `<directory>/<key>/objects/info/alternates` (R38).
    fn alternates(&self) -> String {
        format!("{}\n", self.home.join(BASE).to_string_lossy())
    }
    /// A call with no `GIT_` variable: `env -i` with the port's `PATH` alone, then `words` (R51).
    fn plain(&self, s: &mut impl System, words: &[&str]) -> bool {
        let env = s.environment();
        let path = env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.as_str());
        let path = format!("PATH={}", path.unwrap_or("/usr/bin:/bin"));
        let mut argv = vec!["-i", &path];
        argv.extend(words);
        let answer = s.call("env", &args(&argv), &Value::Null, 600_000);
        answer.is_ok_and(|r| r.success)
    }
    /// `git` with R39's words in `dir`, with no `GIT_` variable (R51).
    fn plain_git(&self, s: &mut impl System, dir: &str, words: &[&str]) -> bool {
        let mut argv = vec!["git", "--no-replace-objects", "-C", dir];
        argv.extend(GIT_SAFE);
        argv.extend(words);
        self.plain(s, &argv)
    }
    /// Whether an import is due (R51): the stage's ref differs from what the run wrote, or the unit's
    /// objects directory holds an entry besides `info` and `info/alternates`.
    fn import_due(&self) -> bool {
        let heads = Read::of(&self.heads_file());
        if !heads.same(&Read::of(&self.home.join(WRITTEN))) {
            return true;
        }
        let objects = self.home.join(OBJECTS);
        match objects.symlink_metadata() {
            Err(e) if absent(&e) => return false,
            Ok(m) if m.is_dir() => {}
            _ => return true,
        }
        let names = |p: &Path| -> Option<Vec<OsString>> {
            let list = std::fs::read_dir(p).ok()?;
            list.map(|e| e.ok().map(|e| e.file_name())).collect()
        };
        let Some(top) = names(&objects) else {
            return true;
        };
        let info = objects.join("info");
        let inner = || real_dir(&info).then(|| names(&info)).flatten();
        top.iter().any(|n| n != "info")
            || (!top.is_empty() && inner().is_none_or(|i| i.iter().any(|n| n != "alternates")))
    }
    /// The import (R51): the stage's commits and objects in the unit's objects directory reach
    /// `<G>` through a fresh repository of the run and `index-pack --strict` of the clone, then the
    /// branch moves from what the run wrote to the stage's ref, and the unit's objects go.
    fn import(&self, s: &mut impl System) -> Step {
        if !self.import_due() {
            return Ok(());
        }
        let failed = |step: &str| {
            let detail = json!({"step": step}).to_string();
            Halt::Stop("objects_import_failed".into(), detail)
        };
        let heads = Read::of(&self.heads_file());
        let written = Read::of(&self.home.join(WRITTEN));
        let moved = match heads.same(&written) {
            true => None,
            false => {
                let value = heads.commit().ok_or_else(|| failed("heads"))?;
                Some((value, written.commit().ok_or_else(|| failed("written"))?))
            }
        };
        let g = self.common_dir(s)?;
        let objects = self.home.join(OBJECTS);
        let files = match objects.symlink_metadata() {
            Err(e) if absent(&e) => vec![],
            _ => match walk_objects(&objects, self.alternates().as_bytes()) {
                Walked::Clear(files) => files,
                Walked::Found(found) => return stop("git_dir_link", link_detail(&found)),
                Walked::Unreadable(_) => return Err(failed("walk")),
            },
        };
        // The fresh repository: the unit's loose objects and packs copied, no link followed.
        let fresh = self.home.join(IMPORT);
        match fresh.symlink_metadata() {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(&fresh).map_err(|_| failed("copy"))?,
            Ok(_) => std::fs::remove_file(&fresh).map_err(|_| failed("copy"))?,
            Err(_) => {}
        }
        let at = fresh.to_string_lossy().into_owned();
        if !self.plain(s, &["git", "init", "--quiet", "--bare", &at]) {
            return Err(failed("copy"));
        }
        let loose = |p: &Path| {
            let parts: Vec<_> = p
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect();
            match parts.as_slice() {
                [d, f] if d.len() == 2 && f.len() == 38 => hex40(&format!("{d}{f}")),
                [d, _] => d == "pack",
                _ => false,
            }
        };
        for (path, below) in files.iter().filter(|(_, b)| loose(b)) {
            let to = fresh.join("objects").join(below);
            let copied = (|| -> std::io::Result<()> {
                let mut options = std::fs::OpenOptions::new();
                options.read(true);
                options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
                let mut from = options.open(path)?;
                if !from.metadata()?.is_file() {
                    return Err(std::io::ErrorKind::InvalidInput.into());
                }
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut out = std::fs::File::create_new(&to)?;
                std::io::copy(&mut from, &mut out).map(|_| ())
            })();
            copied.map_err(|_| failed("copy"))?;
        }
        // Every object of the fresh repository's own directory, then a pack of those `<G>` lacks.
        let list = fresh.join("list").to_string_lossy().into_owned();
        let check = "--batch-check=%(objectname)";
        let listed = ["cat-file", "--batch-all-objects", check];
        let script = ["sh", "-c", GIT_FILES, "sh", &at, "/dev/null", &list];
        if !self.plain(s, &[&script[..], &listed[..]].concat()) {
            return Err(failed("pack"));
        }
        let any = std::fs::metadata(&list).map_err(|_| failed("pack"))?.len() > 0;
        if any {
            let alternate = format!("{g}/objects\n");
            let info = fresh.join("objects/info");
            let _ = std::fs::create_dir_all(&info);
            std::fs::write(info.join("alternates"), alternate).map_err(|_| failed("pack"))?;
            let pack = fresh.join("out.pack").to_string_lossy().into_owned();
            let script = ["sh", "-c", GIT_FILES, "sh", &at, &list, &pack];
            let packed = ["pack-objects", "--local", "--stdout", "-q"];
            if !self.plain(s, &[&script[..], &packed[..]].concat()) {
                return Err(failed("pack"));
            }
            // The pack's header counts its objects: none when `<G>` had them all.
            let header = std::fs::read(&pack).map_err(|_| failed("pack"))?;
            let count = header
                .get(8..12)
                .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]));
            let count = count.ok_or_else(|| failed("pack"))?;
            let script = ["sh", "-c", GIT_FILES, "sh", &self.clone, &pack, "/dev/null"];
            let indexed = ["index-pack", "--strict", "--stdin"];
            if count > 0 && !self.plain(s, &[&script[..], &indexed[..]].concat()) {
                return Err(failed("index-pack"));
            }
        }
        if let Some((value, since)) = &moved {
            let clone = self.clone.clone();
            let proof = ["rev-list", "--objects", "--quiet", value, "--not", since];
            if !self.plain_git(s, &clone, &proof) {
                return Err(failed("rev-list"));
            }
            if !self.plain_git(s, &clone, &["merge-base", "--is-ancestor", since, value]) {
                return Err(failed("descent"));
            }
            let reference = format!("refs/heads/{}", self.branch);
            let now = review::git(s, &clone, &["rev-parse", "--verify", "--quiet", &reference]);
            if now.map(|n| n.trim().to_owned()).as_deref().ok() != Some(value.as_str()) {
                self.no_links(&g, None)?;
                let words = [
                    "update-ref",
                    "-m",
                    "ap unit run: import",
                    &reference,
                    value,
                    since,
                ];
                if !self.plain_git(s, &clone, &words) {
                    return Err(failed("update-ref"));
                }
            }
            let new = self.home.join("written.new");
            let to = self.home.join(WRITTEN);
            renamed(&new, &to, format!("{value}\n").as_bytes()).map_err(|_| failed("written"))?;
        }
        // Every loose object and pack of the unit's objects goes, `info/alternates` stays.
        for (path, below) in &files {
            if below != Path::new("info/alternates") {
                std::fs::remove_file(path).map_err(|_| failed("unlink"))?;
            }
        }
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&objects)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name() != Some(std::ffi::OsStr::new("info")))
            .collect();
        dirs.sort();
        for d in dirs {
            if real_dir(&d) {
                std::fs::remove_dir_all(&d).map_err(|_| failed("unlink"))?;
            }
        }
        let _ = std::fs::remove_dir_all(&fresh);
        Ok(())
    }
    /// The page of a stage of `role` with the stage packet read from the worktree between the page and
    /// the frame (R61); `ap unit page` and the page's digest stay as they are.
    fn page(&mut self, s: &mut impl System, role: Role) -> Step<String> {
        let u = self.u.clone();
        let packet = super::packet::build(&u, Path::new(&self.wt));
        let (text, _) =
            render::page_text_packed(s, self.store(), &self.key, &u, Some(role), &packet)?;
        Ok(text)
    }
    /// One author stage of `role` with `git_author`, resuming `from` when given, reading `files`
    /// beside its worktree: its record and its answer's path (R11 to R13, R21, R38). Its text is the
    /// page, then the frame when there is one. A `from` of another runtime than the page's
    /// implementer tier starts a fresh stage, as do Codex authors and AGY authors that change
    /// accounts. A fresh lane keeps the worktree and reads the previous author's work (R11).
    fn author(
        &mut self,
        s: &mut impl System,
        role: &str,
        from: Option<&Author>,
        (page, frame): (&str, &str),
        files: &[String],
    ) -> Step<(Value, String)> {
        let tier = self.implementer.live(
            s,
            &self.policy,
            self.store(),
            "implementer",
            text(&self.u, "kind"),
            &[],
        )?;
        let new_session = from.and_then(|previous| author_new_session(&previous.rec, &tier));
        // A fixer of an author that asked for the PC starts fresh with the report in its prompt (R59).
        let inline = from.is_some_and(|a| asked_pc(&a.rec)) && role == "fixer";
        let from = from.filter(|_| new_session.is_none());
        // A fresh stage asks for the PC when its worktree has nothing to commit and the request is
        // one that `ap run` admits there (R59, `specs/ap/run.md` R84); a resume never asks.
        let mut asks = from.is_none()
            && self.nothing_to_commit(s)?
            && super::pc::author(s, &self.stage(&tier, role, role, ("", "")), files);
        // A head that does not merge cleanly with the base keeps the round here, with R38's limits
        // and the Git directory, so that its author can take `main` in and resolve (R59 (1)).
        let conflict = asks && self.conflicts(s);
        asks &= !conflict;
        let page = match conflict {
            true => format!("{page}\n{CONFLICT}\n"),
            false => page.to_owned(),
        };
        let mut base = match (frame.is_empty(), new_session) {
            (true, _) => page,
            (false, None) => format!("{page}\n{frame}"),
            (false, Some(line)) => format!("{page}\n{line}\n\n{frame}"),
        };
        if inline {
            for file in files {
                let paths = if Path::new(file).is_dir() {
                    let mut entries: Vec<_> = std::fs::read_dir(file)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
                        .collect();
                    entries.sort();
                    entries
                } else {
                    vec![PathBuf::from(file)]
                };
                for path in paths {
                    let report = std::fs::read(&path).unwrap_or_default();
                    let report = String::from_utf8_lossy(&report[..report.len().min(1 << 20)]);
                    base.push_str(&format!(
                        "\n## The report, written here\n\nThe file named under \"The round\", as the run read it:\n\n{report}\n"
                    ));
                }
            }
        }
        loop {
            let n = self.next();
            let out = self
                .home
                .join(format!("{n}.{role}.md"))
                .to_string_lossy()
                .into_owned();
            // The head before a stage that asks, against which a launch here is read (R59 (6)).
            let before = match asks {
                true => Some(self.git(s, &self.wt, &["rev-parse", "HEAD"])?),
                false => None,
            };
            let mut text = base.clone();
            if asks {
                text.push_str(&format!("\n{PATCH}"));
            }
            // The credential: the stage token read anew, or the host's login; named in its file
            // (R41). A stage that asks for the PC holds none (R59).
            let token = match asks {
                true => None,
                false => self.stage_token(s)?,
            };
            let credential = match (asks, &token) {
                (true, _) => "none",
                (false, Some(_)) => "token",
                (false, None) => "host",
            };
            self.prompt(&format!("{n}.credential"), &format!("{credential}\n"))?;
            let (limits, mut env) = self.limits(s, n, !asks, token.is_none() && !asks, files)?;
            if let Some(t) = token {
                env["GH_TOKEN"] = json!(t);
            }
            let prompt = self.prompt(&format!("{n}.{role}.prompt.md"), &text)?;
            let mut req = self.stage(&tier, role, role, (&prompt, &out));
            req["git_author"] = json!(true);
            (req["limits"], req["env"]) = (limits, env);
            if asks {
                req["host"] = json!("pc");
            }
            if new_session.is_some() {
                req["continue_dirty"] = json!(true);
            }
            if let Some(a) = from {
                for k in ["model", "effort", "runtime"]
                    .iter()
                    .filter(|k| a.rec[**k].is_string())
                {
                    req[*k] = a.rec[*k].clone();
                }
                req["resume"] = json!({"record": a.path});
                // The members follow the runtime the resume settled (R4).
                self.compact(&mut req);
            }
            let (rec, _) = crate::run::execute(s, &req).map_err(refused)?;
            let admitted = json!({"stage": n, "role": role, "credential": credential});
            self.done.credentials.push(admitted);
            // The stage's commits reach `<G>` before anything reads the branch (R51).
            self.import(s)?;
            // A stage ended at its token ceiling is not run again, resumed or settled.
            ceiling(role, &rec, &out)?;
            if role == "fixer" {
                self.done.fixer_answer = Some(out.clone());
            }
            // A stage that asked for the PC and did not complete there (`ap run` never falls back
            // to this host for an author, `specs/ap/run.md` R84: `host_reason` names the placement
            // reason or `pc_lost`, or `host` is not `pc`) is not published: the round runs once
            // more without `host`, as an author here does today; both records stay (R59). One that
            // moved the branch's head here did an author's work as today and is not run again.
            if asks && (rec["host"] != "pc" || !rec["host_reason"].is_null()) {
                let now = self.git(s, &self.wt, &["rev-parse", "HEAD"])?;
                if before.as_deref() == Some(now.as_str()) {
                    asks = false;
                    continue;
                }
                return Ok((rec, out));
            }
            // The work of a stage that ran on the PC is committed and pushed by the run, and the
            // pull request opened with its answer (R59).
            if asks {
                self.publish(s, n, role, &rec, &out)?;
            }
            return Ok((rec, out));
        }
    }
    /// Whether the pull request's head conflicts with the base (R59 (1)): `git merge-tree
    /// --write-tree <base> <head>` in the clone, which changes no worktree and no ref. No pull request
    /// and a head that contains the base do not conflict; any end of `merge-tree` but a clean one
    /// (exit 1, another exit, a failed call) is read as a conflict, so the round runs here.
    fn conflicts(&self, s: &mut impl System) -> bool {
        let Some(head) = self.pr_head.clone() else {
            return false;
        };
        if self.contains_base(s, &head) {
            return false;
        }
        let words = ["merge-tree", "--write-tree", &self.base, &head];
        !self.git_ok(s, &self.clone, &words)
    }
    /// Whether the worktree has nothing to commit, as `ap run` reads it for an author with `host`
    /// (`specs/ap/run.md` R84).
    fn nothing_to_commit(&self, s: &mut impl System) -> Step<bool> {
        let words = ["status", "--porcelain", "--ignore-submodules=all"];
        Ok(self.git(s, &self.wt, &words)?.is_empty())
    }
    /// The one commit of the work of an author stage that ran on the PC and ended `ok`, then the push
    /// of the branch and the draft pull request with the stage's answer as its description, or the
    /// push alone to an open one (R59). An implementer's answer of the form of
    /// R58 and a worktree with nothing to commit publish nothing; a failed step stops the unit with
    /// the worktree as it is.
    fn publish(&mut self, s: &mut impl System, n: u64, role: &str, rec: &Value, out: &str) -> Step {
        if rec["state"] != "ok" {
            return Ok(());
        }
        let answer = std::fs::read(out).unwrap_or_default();
        if role == "implementer" && page_cannot_hold(&answer).is_some() {
            return Ok(());
        }
        let t = self.tree(s)?;
        if t.clean {
            return Ok(());
        }
        let failed = |step: &str, reply: &[u8]| {
            let reply = cut(&crate::unit::redact(reply), 600);
            stop("commit_failed", json!({"step": step, "reply": reply}))
        };
        if !t.on_branch {
            return failed("branch", b"");
        }
        let wt = self.wt.clone();
        let mut add = vec!["-C", wt.as_str()];
        add.extend(GIT_SAFE);
        add.extend(["add", "-A"]);
        let added = s.call("git", &args(&add), &Value::Null, 120_000);
        match added {
            Ok(r) if r.success => {}
            Ok(r) => return failed("add", &r.bytes),
            Err(_) => return failed("add", b""),
        }
        // The author named as `ap run` names a stage's commits (`specs/ap/run-object.md` R5), the run
        // as the committer; this host's ordinary `git commit`, so the repository's hooks run.
        let model = rec["model"].as_str().unwrap_or("unknown");
        let clean = |t: String| -> String {
            let keep = |c: &char| c.is_ascii_alphanumeric() || ".-".contains(*c);
            t.chars().map(|c| if keep(&c) { c } else { '-' }).collect()
        };
        let name = format!("GIT_AUTHOR_NAME={role} {model}");
        let email = format!(
            "GIT_AUTHOR_EMAIL={}@agents.invalid",
            clean(format!("{role}.{model}"))
        );
        let subject = match role {
            "implementer" => self.title(),
            _ => format!("Repair: {}", self.title()),
        };
        let body = format!("The {role}'s work of stage {n}, committed by ap unit run.");
        let mut words = vec![name.as_str(), email.as_str(), COMMITTER[0], COMMITTER[1]];
        words.extend([
            "git", "-C", &wt, "commit", "--quiet", "-m", &subject, "-m", &body,
        ]);
        let committed = s.call("env", &args(&words), &Value::Null, 600_000);
        let refused = match committed {
            Ok(r) if r.success => None,
            Ok(r) => Some(r.bytes),
            Err(_) => Some(vec![]),
        };
        if let Some(reply) = refused {
            // The index back to `HEAD`: the files stay as the author left them.
            let _ = review::git(s, &wt, &["reset", "--quiet"]);
            return failed("commit", &reply);
        }
        let head = self.git(s, &wt, &["rev-parse", "HEAD"])?;
        let to = format!("HEAD:refs/heads/{}", self.branch);
        let mut push = vec!["--no-replace-objects", "-C", wt.as_str()];
        push.extend(GIT_SAFE);
        push.extend(["push", "--quiet", "origin", to.as_str()]);
        let pushed = s.call("git", &args(&push), &Value::Null, 120_000);
        if !pushed.is_ok_and(|r| r.success) {
            return stop("push_failed", json!({"head": head}));
        }
        let open = match self.u["pull_request"].as_u64() {
            Some(n) => Some(n),
            None => self.list(s)?.map(|(n, _)| n),
        };
        if open.is_some() {
            return Ok(());
        }
        let text = scrubbed(&String::from_utf8_lossy(&answer));
        let file = self.prompt(&format!("{n}.{role}.body.md"), &cut(&text, BODY))?;
        let create = [
            "pr",
            "create",
            "--repo",
            &self.repo,
            "--base",
            "main",
            "--head",
            &self.branch,
            "--draft",
            "--title",
            &self.title(),
            "--body-file",
            &file,
        ];
        match crate::gate::call_gh(
            s,
            &self.policy,
            Some(&self.repo),
            &args(&create),
            &Value::Null,
            60_000,
        ) {
            Ok(r) if r.success => Ok(()),
            Ok(r) => {
                let reply = crate::unit::redact(&r.bytes);
                said(
                    "pull_request_failed",
                    json!({"head": head, "reply": reply}),
                    reply,
                )
            }
            Err(f) if f.code == "stage_token_unreadable" => {
                stop("stage_token_unreadable", f.detail)
            }
            Err(_) => stop("pull_request_failed", json!({"head": head})),
        }
    }
    /// The title of the pull request and the subject of the commit the run makes (R59): the
    /// objective's first sentence, at most 72 bytes, else the unit's key.
    fn title(&self) -> String {
        let objective = text(&self.u, "objective").unwrap_or_default();
        let first = objective.lines().next().unwrap_or_default();
        let first = first.split(". ").next().unwrap_or_default();
        let first = cut(first.trim().trim_end_matches('.'), 72);
        match first.trim().is_empty() {
            true => self.key.clone(),
            false => first.trim().to_owned(),
        }
    }
    /// The stage token of the unit's repository, read anew through the port, or `None` for the host's
    /// login (R41): a file that cannot be read, or text of another form, stops the unit.
    fn stage_token(&self, s: &impl System) -> Step<Option<String>> {
        let Some(path) = &self.token_file else {
            return Ok(None);
        };
        let unreadable = |reason: &str| stop("stage_token_unreadable", json!({"reason": reason}));
        let Ok(bytes) = s.read(path) else {
            return unreadable("read");
        };
        let text = match bytes.strip_suffix(b"\n") {
            Some(t) => t.strip_suffix(b"\r").unwrap_or(t),
            None => &bytes[..],
        };
        let rest = text.strip_prefix(PAT.as_bytes());
        let ok = rest.is_some_and(|r| {
            (1..=255).contains(&r.len())
                && r.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
        });
        match ok {
            true => Ok(Some(String::from_utf8_lossy(text).into_owned())),
            false => unreadable("form"),
        }
    }
    /// Resume after `push_failed` (R11/R12): when there is no open pull request and the worktree is
    /// clean, on the unit branch, and ahead of base with an existing completed author stage, push
    /// `HEAD:refs/heads/<branch>` (never forced) and open the draft pull request with the last
    /// completed author's answer file as body, before calling `implement()`.
    fn publish_ahead(&mut self, s: &mut impl System, author: &Author) -> Step {
        let head = self.git(s, &self.wt, &["rev-parse", "HEAD"])?;
        let to = format!("HEAD:refs/heads/{}", self.branch);
        let mut push = vec!["--no-replace-objects", "-C", self.wt.as_str()];
        push.extend(GIT_SAFE);
        push.extend(["push", "--quiet", "origin", to.as_str()]);
        let pushed = s.call("git", &args(&push), &Value::Null, 120_000);
        if !pushed.is_ok_and(|r| r.success) {
            return stop("push_failed", json!({"head": head}));
        }
        let answer_path = author
            .path
            .strip_suffix(".run.json")
            .unwrap_or(&author.path);
        let answer = std::fs::read(answer_path).unwrap_or_default();
        let text = scrubbed(&String::from_utf8_lossy(&answer));
        let n = self.next();
        let file = self.prompt(&format!("{n}.{}.body.md", author.role), &cut(&text, BODY))?;
        let create = [
            "pr",
            "create",
            "--repo",
            &self.repo,
            "--base",
            "main",
            "--head",
            &self.branch,
            "--draft",
            "--title",
            &self.title(),
            "--body-file",
            &file,
        ];
        match crate::gate::call_gh(
            s,
            &self.policy,
            Some(&self.repo),
            &args(&create),
            &Value::Null,
            60_000,
        ) {
            Ok(r) if r.success => {}
            Ok(r) => {
                let reply = crate::unit::redact(&r.bytes);
                return said(
                    "pull_request_failed",
                    json!({"head": head, "reply": reply}),
                    reply,
                );
            }
            Err(f) if f.code == "stage_token_unreadable" => {
                return stop("stage_token_unreadable", f.detail);
            }
            Err(_) => return stop("pull_request_failed", json!({"head": head})),
        }
        self.wait(s)
    }
    /// No pull request: the implementer, fresh or resumed (R11), stopped `page_cannot_hold` by the first
    /// line of its answer (R58).
    fn implement(&mut self, s: &mut impl System, t: &Tree) -> Step {
        let authors = self.authors();
        let named = |a: &&Author| a.role == "implementer" && session(&a.rec).is_some();
        let from = authors.iter().rev().find(named);
        let page = self.page(s, Role::Implementer)?;
        let frame = match from {
            Some(_) => CONTINUE,
            None if !t.clean || !t.on_branch || t.ahead != "0" => {
                return stop("worktree_dirty", t.shown());
            }
            None => "",
        };
        let (rec, out) = self.author(s, "implementer", from, (&page, frame), &[])?;
        self.wait(s)?;
        match self.list(s)? {
            None => match page_cannot_hold(&std::fs::read(&out).unwrap_or_default()) {
                Some(point) => stop("page_cannot_hold", json!({"point": point})),
                None => stop("no_pull_request", Self::answered(&out, &rec)),
            },
            Some(_) => Ok(()),
        }
    }
    /// A worktree a cut author stage left: its author settles it, once in a call (R12).
    fn settle(&mut self, s: &mut impl System, t: &Tree) -> Step {
        if self.done.settled {
            return stop("worktree_dirty", t.shown());
        }
        self.done.settled = true;
        let authors = self.authors();
        let v = self.verdicts(s)?;
        let newest = authors.last();
        if let Some(a) = newest
            && a.role == "fixer"
            && a.rec["state"] != "ok"
        {
            if let Some((k, r)) = v.newest()
                && r["verdict"] == "repair"
            {
                let judged = r["head"].as_str().unwrap_or_default();
                return self.repair(s, k, judged, &v);
            }
            if let Some((judged, report)) = self.check_repairs().into_iter().last() {
                let repairs = self.total_repairs(&v);
                if repairs >= 3 {
                    return stop("repair_limit", json!({"repairs": repairs}));
                }
                let failure_log = self.ensure_check_repair_failure_log(s, &report)?;
                return self.run_fixer(s, &judged, "Check report", &report, failure_log.as_deref());
            }
        }
        match newest.filter(|a| session(&a.rec).is_some()) {
            Some(a) => self.turn(s, a),
            None => stop("worktree_dirty", t.shown()),
        }
    }
    /// The settling stage: the session of `a` resumed under its role with `continue.md` (R12, R13),
    /// or a fresh stage on the page's runtime when `a` ran on another one (R11).
    fn turn(&mut self, s: &mut impl System, a: &Author) -> Step {
        let page = self.page(s, Role::Implementer)?;
        self.author(s, &a.role, Some(a), (&page, CONTINUE), &[])?;
        self.wait(s)
    }
    /// The newest author record, when the author's one turn on an amended page is due (R13).
    fn amended_turn(&self) -> Option<Author> {
        let amended = self.u["amended_at"].as_str().unwrap_or_default();
        let authors = self.authors();
        let started = |a: &Author| a.rec["start"].as_str().unwrap_or_default().to_owned();
        let done = authors
            .iter()
            .any(|a| started(a).as_str() > amended && a.rec["state"] == "ok");
        let newest = authors.into_iter().last()?;
        let due = amended > started(&newest).as_str() && session(&newest.rec).is_some();
        (due && !done && !self.done.turned).then_some(newest)
    }
    /// `record_head` with the union of the unit's writers and every author session (R14), and `extra` (R20).
    fn record_head(
        &mut self,
        s: &mut impl System,
        n: u64,
        head: &str,
        extra: Option<&str>,
        guarded: Option<bool>,
    ) -> Step {
        let held = self.u["writers"].as_array().into_iter().flatten();
        let mut writers: Vec<String> = held.filter_map(|w| w.as_str().map(str::to_owned)).collect();
        let mut sessions = vec![];
        for a in self.authors() {
            let attempts = a.rec["attempts"].as_array().cloned().unwrap_or_default();
            let all = attempts.iter().chain([&a.rec]).filter_map(session);
            sessions.extend(all.map(str::to_owned));
        }
        for w in sessions.into_iter().chain(extra.map(str::to_owned)) {
            if !writers.contains(&w) {
                writers.push(w);
            }
        }
        let rounds = self.verdicts(s)?.rounds();
        let name = actions::RecordHead::NAME;
        let action = actions::RecordHead {
            delivered_lines: None,
            guarded,
            head: values::CommitOrDigest(head.to_owned()),
            pull_request: Some(store::integer(n, name)?),
            rounds: Some(store::integer(rounds, name)?),
            unit: Id::new(&self.key),
            writers,
        };
        self.apply(s, &action)?;
        Ok(self.reread(s)?)
    }

    fn clean_at(&self, s: &mut impl System, head: &str) -> Step {
        let t = self.tree(s)?;
        match t.clean && t.head == head && t.on_branch {
            true => Ok(()),
            false => stop("worktree_dirty", t.shown()),
        }
    }
    /// The deterministic checks on the head (R16); with `units.approval`, whether a changed path
    /// meets a guarded pattern (R46).
    fn checks(&mut self, s: &mut impl System, head: &str) -> Step<Option<bool>> {
        self.clean_at(s, head)?;
        let (wt, base) = (self.wt.as_str(), self.base.as_str());
        // R16, R36, R46: one reading of the changed paths, each with its status letter.
        let mut words = vec!["diff"];
        words.extend(DIFF_OPTIONS.into_iter().map(|w| match w {
            "--name-only" => "--name-status",
            w => w,
        }));
        words.extend([base, head]);
        let diff = self.git(s, wt, &words)?;
        let changes = name_status(&diff);
        let paths: Vec<&str> = changes.iter().map(|(_, p)| *p).collect();
        let set = self.u["write_set"].as_array().into_iter().flatten();
        let set: Vec<String> = set.filter_map(|p| p.as_str().map(str::to_owned)).collect();
        let by_policy = (self.approval.as_ref()).map(|a| guarded_by_policy(&a.guarded, &changes));
        // R60: a head that changes a guarded model list of the policy's source is guarded; a failed
        // read counts as a change.
        let by_policy = match by_policy {
            Some(false) if paths.contains(&policy::POLICY_SOURCE) => {
                let (b, h) = (policy_at(s, wt, base), policy_at(s, wt, head));
                let changed = match (b, h) {
                    (Ok(b), Ok(h)) => !policy::changes(&b, &h).is_empty(),
                    _ => true,
                };
                Some(changed)
            }
            other => other,
        };
        let outside = review::outside(&set, &paths);
        if !outside.is_empty() {
            let shown: Vec<&&str> = outside.iter().take(10).collect();
            return stop(
                "path_outside_write_set",
                json!({"paths": shown, "count": outside.len()}),
            );
        }
        let plain = self.u["class"] == "plain";
        // R49, R50: the rows of `ci/skips.json` at the base and at the head, read from the clone.
        let skips = match plain || self.approval.is_some() {
            true => {
                let base = self.base.clone();
                let at_base = self.skip_rows_at(s, &base)?;
                let at_head = self.skip_rows_at(s, head)?;
                Some(skip_hits(at_base, at_head, &paths, &|r| r != "ci"))
            }
            false => None,
        };
        if plain {
            let by_skip = |p: &str| matches!(&skips, Some(Some(h)) if h.contains(&p));
            let mut hit: Vec<&str> = (paths.iter().copied())
                .filter(|p| protected(p) || by_skip(p))
                .collect();
            if matches!(skips, Some(None)) && !hit.contains(&SKIPS) {
                hit.push(SKIPS);
            }
            if !hit.is_empty() {
                let shown: Vec<&&str> = hit.iter().take(10).collect();
                return stop(
                    "protected_path_changed",
                    json!({"paths": shown, "count": hit.len()}),
                );
            }
        }
        let by_skip = match &skips {
            Some(Some(hit)) => !hit.is_empty(),
            Some(None) => true,
            None => false,
        };
        let guarded = by_policy.map(|g| g || by_skip);
        // R44: the lines the head adds, before the acceptance checks, the gate and the verifier.
        let notes = self.u["notes"].as_str().unwrap_or_default();
        if let Err(e) = scan::scan(s, wt, base, head, notes) {
            return stop(e.cause, e.detail);
        }
        let merge_base = self.git(s, wt, &["merge-base", base, head])?;
        self.done.checks += 1;
        let list = self.u["acceptance"].as_array().cloned().unwrap_or_default();
        for (i, c) in list.iter().enumerate().map(|(i, c)| (i + 1, c)) {
            let name = format!("{}-{}-{i}.check.out", self.prefix, self.done.checks);
            let output = self.home.join(name).to_string_lossy().into_owned();
            let check = c["check"].as_str().unwrap_or_default();
            let status = object::run_check(s, &self.wt, (&merge_base, head), &output, check);
            let status = status.map_err(|f| Halt::Stop(f.code.into(), f.detail.to_string()))?;
            let cause = match status {
                Some(0) => continue,
                None => "acceptance_not_runnable",
                Some(124 | 137) => "acceptance_timeout",
                Some(_) => "acceptance_failed",
            };
            let bytes = std::fs::read(&output).unwrap_or_default();
            let tail = tail_bytes(&bytes, 600);
            return stop(cause, json!({"index": i, "status": status, "output": tail}));
        }
        self.clean_at(s, head)?;
        Ok(guarded)
    }
    /// The rows of `ci/skips.json` at `commit` in the clone (R49): none without the file, `None` when
    /// it is not of its form (`specs/ap/check.md` R23) or is not a regular file there.
    fn skip_rows_at(&self, s: &mut impl System, commit: &str) -> Step<Option<Vec<SkipRow>>> {
        let clone = self.clone.as_str();
        let listed = self.git(s, clone, &["ls-tree", "-z", commit, "--", SKIPS])?;
        if listed.is_empty() {
            return Ok(Some(vec![]));
        }
        if !listed.starts_with("100644 blob ") && !listed.starts_with("100755 blob ") {
            return Ok(None);
        }
        let shown = review::git(s, clone, &["show", &format!("{commit}:{SKIPS}")]);
        Ok(shown.ok().and_then(|text| skip_rows(&text)))
    }
    /// `open_finding` of kind `incident`, detector `ap-unit`, severity `act`, the unit as subject
    /// (R65); a key the store already holds (`revision_conflict`) is no stop, any other refusal or
    /// failure ends the call (R22).
    fn open_incident(&mut self, s: &mut impl System, key: &str, summary: String) -> Step {
        let action = actions::OpenFinding {
            detector: "ap-unit".to_owned(),
            evidence: None,
            finding: Id::new(key),
            kind: values::FindingKind::Incident,
            severity: values::FindingSeverity::Act,
            subject: store::subject_of("unit", &self.key),
            summary,
        };
        match self.apply(s, &action) {
            Err(f) if f.code != store::REFUSED || store::code(&f) != "revision_conflict" => {
                Err(f.into())
            }
            _ => Ok(()),
        }
    }
    /// The required check on the hosting service, without the automatic reviewer (R17,
    /// `specs/ap/ci.md` R7): before a verifier round (`accepted` false) a draft stays a draft, unless its
    /// repository's workflow skips drafts; after an accept a draft is marked ready once and an
    /// unresolved review thread stops the unit. A failed required check returns
    /// `GateEnd::CheckFailed` so the caller sends the unit back to its implementer.
    /// On a resume after `check_not_started`, allows one automatic `gh run rerun <id> --failed` before stopping.
    fn gate(
        &mut self,
        s: &mut impl System,
        number: u64,
        head: &str,
        accepted: bool,
    ) -> Step<GateEnd> {
        let req = json!({"repository": self.repo, "pull_request": number, "head": head});
        // The name of the required check whose failed jobs this gate had rerun (R65).
        let mut rerun_of: Option<String> = None;
        loop {
            let gated = match accepted {
                true => crate::gate::execute(s, &req),
                false => crate::gate::execute_draft(s, &req),
            };
            let (a, _) = match gated {
                Ok(v) => v,
                Err(f) if f.code == "stage_token_unreadable" => {
                    return stop("stage_token_unreadable", f.detail);
                }
                Err(f) => return Err(Halt::Stop("github_unreadable".into(), f.code.into())),
            };
            let end = a["end"].as_str().unwrap_or("github_unreadable");
            if end == "check_not_started"
                && self.resumed_not_started
                && !self.done.reran_not_started
                && let Some(run_id) = a["run_id"].as_str()
            {
                self.done.reran_not_started = true;
                let rerun = args(&["run", "rerun", run_id, "--failed", "--repo", &self.repo]);
                if crate::gate::call_gh_host_login(s, &rerun, &Value::Null, 60_000)
                    .is_ok_and(|r| r.success)
                {
                    continue;
                }
            }
            if end == "check_failed" {
                let failed = a["failed_check"].clone();
                // R65: one rerun of the failed jobs a head, unless a report of that head already
                // holds the attribution of an earlier call.
                if self.done.reran_failed.contains(head)
                    || self.check_repairs().iter().any(|(h, _)| h == head)
                {
                    return Ok(GateEnd::CheckFailed(failed, "diff"));
                }
                let Some(run_id) = failed_run_id(&failed) else {
                    return Ok(GateEnd::CheckFailed(failed, "unknown"));
                };
                self.done.reran_failed.insert(head.to_owned());
                let rerun = args(&["run", "rerun", run_id, "--failed", "--repo", &self.repo]);
                if !crate::gate::call_gh_host_login(s, &rerun, &Value::Null, 60_000)
                    .is_ok_and(|r| r.success)
                {
                    return Ok(GateEnd::CheckFailed(failed, "unknown"));
                }
                rerun_of = Some(failed["name"].as_str().unwrap_or("unknown").to_owned());
                // The hosting service may still show the failed run for a moment.
                s.pause(Duration::from_secs(5));
                continue;
            }
            if end != "passed" {
                let mut detail = json!({"head": a["head"], "failed_check": a["failed_check"]});
                if !a["run_id"].is_null() {
                    detail["run_id"] = a["run_id"].clone();
                }
                return stop(end, detail);
            }
            if let Some(name) = rerun_of.take() {
                // A chance failure (R65): an incident finding, no repair counted; a held key is
                // no stop.
                let key = format!(
                    "flaky-ci-{}-{}",
                    hex12(&format!("{}\n{name}", self.repo)),
                    self.key
                );
                self.open_incident(s, &key, flaky_ci_summary(&name, &self.key))?;
            }
            let threads = a["threads"].as_array();
            if accepted && !threads.is_some_and(Vec::is_empty) {
                let ids: Vec<&Value> = threads.into_iter().flatten().map(|t| &t["id"]).collect();
                return stop("unresolved_threads", json!({"threads": ids}));
            }
            // The check stands as the merge request will judge it, also after a change of the pull
            // request's base (`specs/ap/merge.md` R2).
            return match crate::merge::require_head_check(s, &self.repo, number, head) {
                Ok(()) => Ok(GateEnd::Passed),
                Err(f) => match f.code {
                    "check_not_passed" | "head_differs" | "stage_token_unreadable" => {
                        stop(f.code, f.detail)
                    }
                    _ => stop("github_unreadable", f.detail),
                },
            };
        }
    }

    /// This call's own fixer or update moved the head `from` to `to` (R19).
    fn moved(&mut self, from: &str, to: &str, repair: bool) {
        let own = match self.done.own.take() {
            Some(o) if o.to == from => o,
            _ => Own {
                from: from.to_owned(),
                to: String::new(),
                repair: false,
                update: false,
            },
        };
        self.done.own = Some(Own {
            to: to.to_owned(),
            repair: own.repair || repair,
            update: own.update || !repair,
            ..own
        });
    }
    /// The record of the newest verdict's session, the head it judged and what moved it, when the
    /// round on `head` resumes it (R19): only when this call's own fixer and updates moved the judged
    /// head to `head`, and no move of another since.
    fn second_look(
        &self,
        v: &Verdicts,
        head: &str,
        tier: &Value,
    ) -> Option<(String, String, &'static str, bool)> {
        let since = v.list.iter().rfind(|(_, r)| v.later(r));
        let abandoned = since.is_some_and(|(_, r)| r["verdict"] == "abandoned");
        let (k, r) = v.newest()?;
        let (judged, session) = (r["head"].as_str()?, r["session"].as_str()?);
        let writers = self.u["writers"].as_array();
        let writer = writers.is_some_and(|w| w.iter().any(|w| w == session));
        let own = self
            .done
            .own
            .as_ref()
            .filter(|o| o.from == judged && o.to == head);
        let what = match own.map(|o| (o.repair, o.update)) {
            Some((true, true)) => "the author's repair and a merge of origin/main",
            Some((true, false)) => "the author's repair",
            _ => "a merge of origin/main",
        };
        let record = format!("{}.run.json", self.report(k)?);
        let fit = own.is_some() && !self.done.moved && !abandoned && !writer;
        // A verifier can resume a local Claude or AGY look that still fits the selected tier.
        let runtime = runtime_of(tier);
        let fit = fit
            && runtime != Some("codex")
            && json_file(&record).is_some_and(|r| {
                r["host"] != "pc"
                    && runtime_of(&r) == runtime
                    && r["model"] == tier["model"]
                    && (r["account"] == tier["account"]
                        || tier["next_accounts"]
                            .as_array()
                            .is_some_and(|a| a.contains(&r["account"])))
            });
        let repaired = own.is_some_and(|o| o.repair);
        fit.then(|| (record, judged.to_owned(), what, repaired))
    }
    /// The body of pull request `number`, read with the host's login and written to
    /// `<directory>/<key>/<n>.description.md` with every login and stage token redacted (R19): its path.
    fn description(&self, s: &mut impl System, number: u64, n: u64) -> Step<String> {
        let v = self.gh(
            s,
            &format!("pr view {number} --repo {} --json body", self.repo),
        )?;
        let Some(body) = v["body"].as_str() else {
            return stop("github_unreadable", json!({"call": "pr view"}));
        };
        self.prompt(&format!("{n}.description.md"), &scrubbed(body))
    }
    /// One validate naming the review's key, the admission of the stage, the start (R19).
    fn start_review(
        &mut self,
        s: &mut impl System,
        (call, action): (&work::Call, &actions::StartUnitReview),
        req: &mut Value,
    ) -> Step<String> {
        let checked = at(
            store::validate_action(s, self.store(), call, action),
            "start",
        )?;
        if let Some(detail) = not_valid(&checked) {
            return failed(store::REFUSED, "start", detail);
        }
        let edits = checked["result"]["edits"].as_array().into_iter().flatten();
        let mut made =
            edits.filter(|e| e["change"] == "initial" && e["id"]["object_type"] == "review");
        let key = made.next().and_then(|e| e["id"]["native_key"].as_str());
        let key = key.filter(|k| key_ok(k)).map(str::to_owned);
        let review = key.ok_or_else(|| error("store_answer_unreadable", "start"))?;
        let out = self.report(&review).unwrap_or_default();
        if Path::new(&out).symlink_metadata().is_ok() {
            return failed("request_id_reused", "start", json!(review));
        }
        req["out"] = json!(out);
        let mut dirs = std::fs::DirBuilder::new();
        let made = dirs.recursive(true).mode(0o700).create(&self.reviews);
        made.map_err(|_| Halt::Stop("io_error".into(), "the reviews directory".into()))?;
        crate::run::admit_stage(s, req).map_err(refused)?;
        // The store compares strictly: a review in the second of the amendment would not count.
        let amended = self.u["amended_at"].as_str().unwrap_or_default().to_owned();
        self.past(s, &amended)?;
        let started = at(store::apply_action(s, self.store(), call, action), "start")?;
        self.applied = true;
        let key = started
            .made("review")
            .and_then(|i| i["native_key"].as_str());
        if started.outcome != "applied" || key != Some(review.as_str()) {
            return failed("request_id_reused", "start", json!(review));
        }
        Ok(review)
    }
    /// A verifier round on `head`: its verdict and its review (R19, R20).
    fn verify(
        &mut self,
        s: &mut impl System,
        number: u64,
        head: &str,
        v: &Verdicts,
    ) -> Step<(String, String)> {
        // The verifier never runs on the implementer's runtime (`specs/ap/policy.md` R22).
        // With `routing.cross_family`, never the runtime of the work judged: the implementer's tier and every author
        // stage as it ran (a quota route may have moved it), `specs/ap/policy.md` R22.
        let mut avoid = vec![];
        if crate::unit::routing::cross_family(&self.policy) {
            avoid.push(self.implementer.route.runtime.clone());
            for a in self.authors() {
                if let Some(r) = a.rec["runtime"].as_str()
                    && !avoid.iter().any(|x| x == r)
                {
                    avoid.push(r.to_owned());
                }
            }
        }
        // The work judged is of the family of the last author stage as it ran, with a run object (R55).
        let (author_run, author_word) = self
            .authors()
            .into_iter()
            .rev()
            .find_map(|a| {
                let key = a.rec["run_object"]["key"]
                    .as_str()
                    .filter(|k| !k.is_empty())?;
                let family = a.rec["model"].as_str().and_then(crate::review::family_of);
                Some((Some(Id::new(key)), family))
            })
            .unwrap_or((None, None));
        let author_family = author_word.and_then(values::ModelFamily::parse);
        let cross = self
            .policy
            .pointer("/routing/cross_family")
            .and_then(Value::as_bool);
        if cross == Some(true) && author_word.is_none() {
            return stop(
                "cross_family_unavailable",
                json!({"reason": "author_family_unknown"}),
            );
        }
        // With `cross_family` true, avoids are never lifted via `others_short` (fail-closed, `specs/ap/policy.md` R22).
        let judged = Avoid {
            runtimes: &avoid,
            family: author_word.filter(|_| cross == Some(true)),
        };
        let (tier, _same_family) = match self.verifier.judged(
            s,
            &self.policy,
            self.store(),
            "reviewer",
            None,
            text(&self.u, "kind") == Some("schema"),
            &judged,
        ) {
            Ok(selected) => selected,
            Err(f) if matches!(f.code, "cross_family_unavailable" | "verifier_same_family") => {
                return stop(f.code, f.detail);
            }
            Err(f) => return Err(f.into()),
        };
        // Under `cross_family` true, never admit same-family; fail closed if either family is unknown or equal (R19).
        // Under `cross_family` false, same-family records `same_family_admitted: true`; without the member nothing is recorded.
        let look_family = tier["model"].as_str().and_then(crate::review::family_of);
        let on_author_family = look_family.is_some() && look_family == author_word;
        let same_family_admitted = match cross {
            Some(true) => {
                if author_word.is_none() || look_family.is_none() {
                    let detail = json!({
                        "author_family": author_word,
                        "family": look_family,
                        "runtime": tier["runtime"],
                    });
                    return stop("cross_family_unavailable", detail);
                }
                if on_author_family {
                    let detail = json!({"family": author_word, "runtime": tier["runtime"]});
                    return stop("verifier_same_family", detail);
                }
                None
            }
            Some(false) if on_author_family => Some(true),
            _ => None,
        };
        let resumed = self.second_look(v, head, &tier);
        let n = self.next();
        // The description as the run read it with the host's login, before the round (R19).
        let description = self.description(s, number, n)?;
        let mut text = self.page(s, Role::Verifier)?;
        text.push_str(&format!("{DESCRIPTION}{description}{DESCRIPTION_TAIL}\n"));
        // The files the prompt names, read-only in the stage's view (R38).
        let mut files = vec![description];
        if let Some((_, judged, what, repaired)) = &resumed {
            let mut round = format!("Head judged before: {judged}\nWhat moved it: {what}\n");
            if *repaired {
                let answer = self.done.fixer_answer.as_deref().filter(|p| {
                    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0)
                });
                if let Some(a) = answer {
                    files.push(a.to_owned());
                }
                let answer = answer.unwrap_or("none");
                round.push_str(&format!("Answer of the author: {answer}\n"));
            }
            text.push_str(&format!("\n{SECOND_LOOK}\n## The round\n\n{round}"));
        }
        let prompt = self.prompt(&format!("{n}.verifier.prompt.md"), &text)?;
        // The tier is the policy's: a model or an effort that is no text ends the form before the start.
        let name = actions::StartUnitReview::NAME;
        let word = |k: &str| tier[k].as_str().map(str::to_owned);
        let word = |k: &str| word(k).ok_or_else(|| error("store_answer_unreadable", name));
        let model = word("model")?;
        let runtime = runtime_of(&tier).map(str::to_owned);
        let family = crate::review::family_of(&model).and_then(values::ModelFamily::parse);
        let action = actions::StartUnitReview {
            author_family,
            author_run,
            base: Some(values::CommitOrDigest(self.base.clone())),
            effort: word("effort")?,
            family,
            head: values::CommitOrDigest(head.to_owned()),
            intent: None,
            kind: values::ReviewKind::Packet,
            model,
            prompt: values::FilePath(prompt.clone()),
            prompt_sha256: values::Sha256Hex(digest(text.as_bytes())),
            pull_request: Some(store::integer(number, name)?),
            repository: Some(self.repo.clone()),
            round: Some(store::integer(v.rounds() + 1, name)?),
            runtime,
            same_family_admitted,
            unit: Some(Id::new(&self.key)),
        };
        let rid = self.rid();
        let actor = Actor {
            agent: "ap-unit",
            session: &self.session,
            role: "dispatch",
        };
        let call = actor.call(rid);
        let mut req = self.stage(&tier, "reviewer", "verifier", (&prompt, ""));
        (req["ont_role"], req["expect"]) = (json!("verifier"), json!({"first_line": "Verdict: *"}));
        (req["limits"], req["env"]) = self.limits(s, n, false, false, &files)?;
        if let Some((record, ..)) = &resumed {
            req["resume"] = json!({"record": record});
        } else if let Some(command) = self.u["verifier_questions"]
            .as_str()
            .and_then(super::pc::unserved)
        {
            // A question the PC cannot answer keeps the look here, and its record says which (R67).
            req["not_on_pc"] = json!(command);
        } else if super::pc::free(s, &req, &files) {
            req["host"] = json!("pc");
        }
        // `ap check` ends its own wait before the Bash bound of the stage cuts the call.
        req["env"]["AP_CHECK_MAX_SECONDS"] = json!(VERIFIER_CHECK_SECONDS);
        let review = self.start_review(s, (&call, &action), &mut req)?;
        let out = req["out"].as_str().unwrap_or_default().to_owned();
        let rec = match crate::run::execute(s, &req) {
            Ok((rec, _)) => rec,
            Err(f) => {
                self.close(s, &review, Closing::abandoned(None))?;
                return Err(refused(f));
            }
        };
        let session = session(&rec).map(str::to_owned);
        let abandon = || Closing::abandoned(session.clone());
        // A verifier that wrote or pushed becomes a writer before the unit stops; a read that fails
        // closes the review first (R20).
        let read = self
            .tree(s)
            .and_then(|t| self.view(s, number).map(|v| (t, v)));
        let (t, (state, now)) = match read {
            Ok(read) => read,
            Err(h) => {
                self.close(s, &review, abandon())?;
                return Err(h);
            }
        };
        if !t.clean || t.head != head || now != head || !t.on_branch || state != "OPEN" {
            self.close(s, &review, abandon())?;
            self.record_head(s, number, &now, session.as_deref(), None)?;
            let detail = json!({"review": review, "head": now, "worktree": t.shown()});
            return stop("verifier_wrote", detail);
        }
        if let Err(h) = ceiling("verifier", &rec, &out) {
            self.close(s, &review, abandon())?;
            return Err(h);
        }
        let bytes = std::fs::read(&out).unwrap_or_default();
        let sha = digest(&bytes);
        let named = rec["answer"]["path"] == *out && rec["answer"]["sha256"] == *sha;
        let report = String::from_utf8_lossy(&bytes);
        let mut lines = report.split('\n').map(|l| l.trim_end_matches('\r'));
        let verdict = match lines.next() {
            Some("Verdict: accept") => Some("accept"),
            Some("Verdict: repair") => Some("repair"),
            _ => None,
        };
        let head_line = super::names_head(lines.next(), head);
        let Some(verdict) = verdict.filter(|_| rec["state"] == "ok" && named && head_line) else {
            self.close(s, &review, abandon())?;
            return stop(
                "verifier_failed",
                json!({"review": review, "state": rec["state"]}),
            );
        };
        let account = rec["account"]
            .as_str()
            .and_then(|a| Path::new(a).file_name()?.to_str());
        let closing = Closing {
            verdict,
            session: session.clone(),
            report: Some(out.clone()),
            sha: Some(sha),
            account: account.filter(|a| a.len() <= 40).map(str::to_owned),
        };
        if !self.close(s, &review, closing)? {
            let detail = json!({"review": review, "cause": "writer_cannot_review"});
            return stop("verifier_failed", detail);
        }
        // The report as ONE comment, through `gate::call_gh`; its failure changes nothing (R43).
        let n = number.to_string();
        let words = [
            "pr",
            "comment",
            &n,
            "--repo",
            &self.repo,
            "--body-file",
            &out,
        ];
        let _ = crate::gate::call_gh(
            s,
            &self.policy,
            Some(&self.repo),
            &args(&words),
            &Value::Null,
            60_000,
        );
        // The moves of this call are counted again from this verdict.
        self.done.own = None;
        Ok((verdict.to_owned(), review))
    }
    /// Required-check failures recorded after `amended_at` (`<n>.check-repair.md`), one per distinct
    /// head in `<n>` order: `(head, report_path)` (R17, R18, R21, `specs/ap/ci.md` R7).
    fn check_repairs(&self) -> Vec<(String, String)> {
        let amended = self.u["amended_at"].as_str().unwrap_or_default();
        let mut entries: Vec<(u64, String, String)> = vec![];
        for e in std::fs::read_dir(&self.home)
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some((n, rest)) = name.split_once('.') else {
                continue;
            };
            if rest != "check-repair.md" {
                continue;
            }
            let Ok(n) = n.parse::<u64>() else {
                continue;
            };
            let path = self.home.join(&name);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let head = text
                .lines()
                .find_map(|l| l.strip_prefix("Head: "))
                .filter(|h| hex40(h));
            let at = text.lines().find_map(|l| l.strip_prefix("Recorded at: "));
            if let (Some(h), Some(ts)) = (head, at)
                && ts > amended
            {
                entries.push((n, h.to_owned(), path.to_string_lossy().into_owned()));
            }
        }
        entries.sort_by_key(|(n, _, _)| *n);
        let mut seen = std::collections::BTreeSet::new();
        let mut out = vec![];
        for (_, h, p) in entries {
            if seen.insert(h.clone()) {
                out.push((h, p));
            }
        }
        out
    }
    /// All repairs counted since `amended_at`: verifier `repair` verdicts plus distinct heads whose
    /// required check failed (R18, R21, `specs/ap/ci.md` R7).
    fn total_repairs(&self, v: &Verdicts) -> usize {
        v.repairs() + self.check_repairs().len()
    }
    /// Fetches failed GitHub Actions job logs on the host via `gate::call_gh` (R21).
    /// Tries `gh run view <run_id> --repo <repo> --log-failed`, falling back to
    /// `repos/{repo}/actions/runs/{run_id}/jobs?per_page=100` + `repos/{repo}/actions/jobs/{job_id}/logs`.
    fn fetch_failed_job_logs(&self, s: &mut impl System, run: &str) -> Step<String> {
        let Some(run_id) = crate::gate::workflow_run_id(run) else {
            return stop(
                "fixer_failure_log_unavailable",
                json!({
                    "reason": "invalid_run_id",
                    "run": crate::unit::redact(run.as_bytes()),
                }),
            );
        };
        let mut last_reply = Vec::new();
        let primary = args(&["run", "view", run_id, "--repo", &self.repo, "--log-failed"]);
        match crate::gate::call_gh(
            s,
            &self.policy,
            Some(&self.repo),
            &primary,
            &Value::Null,
            60_000,
        ) {
            Ok(r) if r.success => {
                let text = String::from_utf8_lossy(&r.stdout).into_owned();
                if !text.trim().is_empty() {
                    return Ok(text);
                }
            }
            Ok(r) => last_reply = r.bytes,
            Err(f) if f.code == "stage_token_unreadable" => {
                return stop("stage_token_unreadable", f.detail);
            }
            Err(_) => {}
        }
        let jobs_path = format!(
            "repos/{}/actions/runs/{run_id}/jobs?per_page=100",
            self.repo
        );
        let jobs_reply = match crate::gate::call_gh(
            s,
            &self.policy,
            Some(&self.repo),
            &args(&["api", &jobs_path]),
            &Value::Null,
            60_000,
        ) {
            Ok(r) => r,
            Err(f) if f.code == "stage_token_unreadable" => {
                return stop("stage_token_unreadable", f.detail);
            }
            Err(_) => {
                return stop(
                    "fixer_failure_log_unavailable",
                    json!({
                        "reason": "fetch_failed",
                        "run_id": run_id,
                        "reply": crate::unit::redact(&last_reply),
                    }),
                );
            }
        };
        if !jobs_reply.success {
            return stop(
                "fixer_failure_log_unavailable",
                json!({
                    "reason": "fetch_failed",
                    "run_id": run_id,
                    "reply": crate::unit::redact(&jobs_reply.bytes),
                }),
            );
        }
        let jobs_json: Value = serde_json::from_slice(&jobs_reply.stdout).unwrap_or(Value::Null);
        let jobs = jobs_json["jobs"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut failed_jobs: Vec<(u64, &str)> = jobs
            .iter()
            .filter(|j| {
                matches!(
                    j["conclusion"].as_str(),
                    Some("failure" | "timed_out" | "startup_failure")
                )
            })
            .filter_map(|j| Some((j["id"].as_u64()?, j["name"].as_str().unwrap_or("job"))))
            .collect();
        if failed_jobs.is_empty() {
            failed_jobs = jobs
                .iter()
                .filter(|j| j["conclusion"].as_str() == Some("cancelled"))
                .filter_map(|j| Some((j["id"].as_u64()?, j["name"].as_str().unwrap_or("job"))))
                .collect();
        }
        let mut sections = Vec::new();
        for (job_id, job_name) in failed_jobs {
            let log_api = format!("repos/{}/actions/jobs/{job_id}/logs", self.repo);
            match crate::gate::call_gh(
                s,
                &self.policy,
                Some(&self.repo),
                &args(&["api", &log_api]),
                &Value::Null,
                60_000,
            ) {
                Ok(r) if r.success => {
                    let text = String::from_utf8_lossy(&r.stdout);
                    if !text.trim().is_empty() {
                        sections.push(format!("=== {job_name} (job {job_id}) ===\n{text}\n"));
                    }
                }
                Ok(r) => last_reply = r.bytes,
                Err(f) if f.code == "stage_token_unreadable" => {
                    return stop("stage_token_unreadable", f.detail);
                }
                Err(_) => {}
            }
        }
        if !sections.is_empty() {
            return Ok(sections.join("\n"));
        }
        let mut detail = json!({"reason": "empty", "run_id": run_id});
        if !last_reply.is_empty() {
            detail["reason"] = json!("fetch_failed");
            detail["reply"] = json!(crate::unit::redact(&last_reply));
        }
        stop("fixer_failure_log_unavailable", detail)
    }
    /// Fetches, redacts, caps (`<= 64 KiB` UTF-8), and writes `<n>.failure.log` with mode 0600.
    fn materialize_failure_log(
        &self,
        s: &mut impl System,
        log_path: &str,
        name: &str,
        state: &str,
        run: &str,
    ) -> Step<()> {
        let body = self.fetch_failed_job_logs(s, run)?;
        let content = format_failure_log(name, state, run, &body);
        write_private_file(log_path, &content)
    }
    /// Ensures the sibling `<n>.failure.log` exists on disk for a GitHub Actions `<n>.check-repair.md`,
    /// re-fetching and re-materializing it if missing or empty (R21).
    fn ensure_check_repair_failure_log(
        &self,
        s: &mut impl System,
        report: &str,
    ) -> Step<Option<String>> {
        let text = std::fs::read_to_string(report)
            .map_err(|_| Halt::Stop("io_error".into(), report.into()))?;
        let (name, state, run) = check_repair_fields(&text);
        if !is_github_actions_run_url(&run) {
            return Ok(None);
        }
        let Some(log_path) = failure_log_path(report) else {
            return stop(
                "fixer_failure_log_unavailable",
                json!({"reason": "invalid_path"}),
            );
        };
        if let Ok(meta) = std::fs::symlink_metadata(&log_path) {
            if meta.is_file() && meta.len() > 0 {
                return Ok(Some(log_path));
            }
            if !meta.is_file() {
                return stop(
                    "fixer_failure_log_unavailable",
                    json!({"reason": "invalid_path"}),
                );
            }
        }
        self.materialize_failure_log(s, &log_path, &name, &state, &run)?;
        Ok(Some(log_path))
    }
    /// Ensures `<n>.check-repair.md` (and `<n>.failure.log` for GitHub Actions runs) exists for
    /// `head` after `amended_at`, writing `<n>.check-repair.md` once per head and re-materializing
    /// an absent `<n>.failure.log` on resume (R17, R21).
    fn ensure_check_repair_report(
        &mut self,
        s: &mut impl System,
        head: &str,
        failed_check: &Value,
        attribution: &str,
    ) -> Step<(String, Option<String>)> {
        if let Some((_, existing)) = self.check_repairs().into_iter().find(|(h, _)| h == head) {
            let failure_log = self.ensure_check_repair_failure_log(s, &existing)?;
            return Ok((existing, failure_log));
        }
        let amended = self.u["amended_at"].as_str().unwrap_or_default().to_owned();
        let mut recorded_at = crate::run::stamp(s.wall());
        if recorded_at.as_str() <= amended.as_str() {
            s.pause(Duration::from_secs(1));
            recorded_at = crate::run::stamp(s.wall());
        }
        let name = failed_check["name"].as_str().unwrap_or("unknown");
        let state = failed_check["state"].as_str().unwrap_or("FAILURE");
        let run = failed_check["run"].as_str().unwrap_or("none");
        let n = self.next();
        let (safe_name, safe_state, safe_run) = (
            crate::unit::redact_full(name.as_bytes()),
            crate::unit::redact_full(state.as_bytes()),
            crate::unit::redact_full(run.as_bytes()),
        );
        let failure_log = if is_github_actions_run_url(run) {
            let log_path = self
                .home
                .join(format!("{n}.failure.log"))
                .to_string_lossy()
                .into_owned();
            self.materialize_failure_log(s, &log_path, name, state, run)?;
            Some(log_path)
        } else {
            None
        };
        let log_line = failure_log
            .as_deref()
            .map(|p| format!("Failure log: {p}\n"))
            .unwrap_or_default();
        let text = format!(
            "# Required check failed\n\nHead: {head}\nRecorded at: {recorded_at}\nCheck: {safe_name}\nState: {safe_state}\nRun: {safe_run}\n{log_line}Attribution: {attribution}\n\nThe hosting service's required check failed on this head. Fix the cause of the failure, commit and push a new head.\n"
        );
        let report = self.prompt(&format!("{n}.check-repair.md"), &text)?;
        Ok((report, failure_log))
    }
    /// Launches the fixer stage for `judged` with `report` (and optional `failure_log`) mounted
    /// read-only under `label` (R21).
    fn run_fixer(
        &mut self,
        s: &mut impl System,
        judged: &str,
        label: &str,
        report: &str,
        failure_log: Option<&str>,
    ) -> Step {
        let authors = self.authors();
        let Some(from) = authors.last().filter(|a| session(&a.rec).is_some()) else {
            return stop("stage_refused", json!({"code": "no_author_session"}));
        };
        let page = self.page(s, Role::Implementer)?;
        let mut round = format!("Head judged: {judged}\n");
        let files = if let Some(log) = failure_log {
            let (mount_dir, mounted_report, mounted_log) = stage_check_repair_ro_dir(report, log)?;
            round.push_str(&format!(
                "{label}: {mounted_report}\nFailure log: {mounted_log}\n"
            ));
            vec![mount_dir]
        } else {
            round.push_str(&format!("{label}: {report}\n"));
            vec![report.to_owned()]
        };
        let frame = format!("{FIXER}\n## The round\n\n{round}");
        let (rec, out) = self.author(s, "fixer", Some(from), (&page, &frame), &files)?;
        let now = self.git(s, &self.wt, &["rev-parse", "HEAD"])?;
        if now == judged {
            return stop("repair_refused", Self::answered(&out, &rec));
        }
        self.moved(judged, &now, true);
        self.wait(s)
    }
    /// The repair step after a verifier `repair` verdict (R21).
    fn repair(&mut self, s: &mut impl System, review: &str, judged: &str, v: &Verdicts) -> Step {
        let repairs = self.total_repairs(v);
        if repairs >= 3 {
            return stop("repair_limit", json!({"repairs": repairs}));
        }
        let report = self.report(review).unwrap_or_default();
        self.run_fixer(s, judged, "Verifier report", &report, None)
    }
    /// The repair step after the hosting service's required check failed on a head (R17,
    /// R21, `specs/ap/ci.md` R7).
    fn check_repair(
        &mut self,
        s: &mut impl System,
        head: &str,
        failed_check: &Value,
        attribution: &str,
        v: &Verdicts,
    ) -> Step {
        let (report, failure_log) =
            self.ensure_check_repair_report(s, head, failed_check, attribution)?;
        let repairs = self.total_repairs(v);
        if repairs >= 3 {
            return stop("repair_limit", json!({"repairs": repairs}));
        }
        self.run_fixer(s, head, "Check report", &report, failure_log.as_deref())
    }

    /// The accept of the head the run's own updates moved from, carried to `head` without a verifier
    /// (R37): `(review, from, update_text)` when carried (the caller writes `<n>.update.md` after
    /// R17's gate passes on `head`), or `None` when a condition fails or the store refuses the
    /// carry, and the head goes to a verifier round (R19).
    fn carry(
        &mut self,
        s: &mut impl System,
        head: &str,
        v: &Verdicts,
    ) -> Step<Option<(String, String, String)>> {
        // (a) The newest verdict is `accept`, by a review that started after the amendment.
        let Some((from, r)) = v.newest().filter(|(_, r)| r["verdict"] == "accept") else {
            return Ok(None);
        };
        let (from, started) = (from.clone(), r["started_at"].as_str().unwrap_or_default());
        // The admission of a same-family look is carried with it, and only when the review holds it (R37).
        let admitted = (r["same_family_admitted"] == true).then_some(true);
        let Some(judged) = r["head"].as_str().filter(|h| hex40(h) && *h != head) else {
            return Ok(None);
        };
        let (judged, started) = (judged.to_owned(), started.to_owned());
        // (b) Only the run's own merges from the accepted head to this one; (d) each without a conflict.
        let Some(bases) = self.updates_since(s, head, &judged) else {
            return Ok(None);
        };
        let (wt, base) = (self.wt.clone(), self.base.clone());
        let before = review::git(s, &wt, &["merge-base", &judged, &base]).ok();
        let Some(before) = before.map(|b| b.trim_end().to_owned()) else {
            return Ok(None);
        };
        let same = self.patch(s, &before, &judged);
        if same.is_none() || same != self.patch(s, &base, head) {
            return Ok(None);
        }
        // (c) No path the other side changed meets the write set.
        let first = review::git(s, &wt, &["merge-base", &judged, &bases[0]]).ok();
        let Some(first) = first.map(|b| b.trim_end().to_owned()) else {
            return Ok(None);
        };
        let mut words = vec!["diff"];
        words.extend(
            DIFF_OPTIONS
                .into_iter()
                .chain([first.as_str(), base.as_str()]),
        );
        let Ok(diff) = review::git(s, &wt, &words) else {
            return Ok(None);
        };
        // The declared generated and shared files the other side changed are left out of (c) (R37).
        let (resolved, theirs): (Vec<&str>, Vec<&str>) = diff
            .split_terminator('\0')
            .partition(|p| self.resolvable.declares(p));
        let set = self.u["write_set"].as_array().into_iter().flatten();
        let set: Vec<String> = set.filter_map(|p| p.as_str().map(str::to_owned)).collect();
        if review::outside(&set, &theirs).len() != theirs.len() {
            return Ok(None);
        }
        // The store compares by the second: the carried review starts after the one it carries.
        self.past(s, &started)?;
        let action = actions::CarryReview {
            head: values::CommitOrDigest(head.to_owned()),
            review: Id::new(&from),
            same_family_admitted: admitted,
            unit: Id::new(&self.key),
        };
        let applied = match self.apply(s, &action) {
            Ok(a) => a,
            Err(f) if f.code == store::REFUSED => return Ok(None),
            Err(f) => return Err(f.into()),
        };
        let made = applied
            .made("review")
            .and_then(|i| i["native_key"].as_str());
        let made = made.filter(|k| key_ok(k)).map(str::to_owned);
        let review =
            made.ok_or_else(|| error("store_answer_unreadable", actions::CarryReview::NAME))?;
        let mut text = format!(
            "# The accept of {judged} carried to {head}\n\nUnit: {key}\nAccepted head: {judged}\nIts review: {from}\nHead now: {head}\nCarried review: {review}\n\nUpdates, the base each merged, oldest first:\n",
            key = self.key
        );
        for b in &bases {
            text.push_str(&format!("- {b}\n"));
        }
        text.push_str(&format!(
            "\nPaths the other side changed (git diff --name-only {first} {base}):\n"
        ));
        for path in &theirs {
            text.push_str(&format!("- {path}\n"));
        }
        let conflict = if resolved.is_empty() {
            "Every update merged without a conflict."
        } else {
            text.push_str("\nResolved generated and shared files:\n");
            for path in &resolved {
                text.push_str(&format!("- {path}\n"));
            }
            "Every update merged without a conflict outside the declared generated and shared files."
        };
        let outside = match self.resolvable.paths().is_empty() {
            true => "",
            false => " outside the declared generated and shared files",
        };
        text.push_str(&format!(
            "\nNone of these paths meets the unit's write set.\n{conflict}\nThe unit's patch is unchanged{outside}: git diff {before} {judged} and git diff {base} {head} are byte for byte the same.\nR16 on {head}: passed (the write set, the protected paths, the acceptance checks, the worktree clean).\nR17 on {head}: passed (the required check, no unresolved review thread).\n"
        ));
        Ok(Some((review, from, text)))
    }
    /// The bases the run's own merges took on the first-parent chain from `head` back to `judged`,
    /// oldest first: each a merge with the message of R26, the previous head as its first parent and as
    /// its second an ancestor of the present base (R26 to R28, R37). `None` when another commit is on it.
    fn updates_since(&self, s: &mut impl System, head: &str, judged: &str) -> Option<Vec<String>> {
        let mut bases = vec![];
        let mut at = head.to_owned();
        while at != judged {
            let parents = review::git(s, &self.wt, &["rev-list", "--parents", "-n", "1", &at]);
            let parents = parents.ok()?;
            let [_, first, second] = parents.split_whitespace().collect::<Vec<_>>()[..] else {
                return None;
            };
            let message = review::git(s, &self.wt, &["log", "-1", "--format=%B", &at]).ok()?;
            let ancestor = ["merge-base", "--is-ancestor", second, &self.base];
            if message.trim_end() != self.merge_message() || !self.git_ok(s, &self.wt, &ancestor) {
                return None;
            }
            bases.push(second.to_owned());
            at = first.to_owned();
            if bases.len() > 100 {
                return None;
            }
        }
        bases.reverse();
        (!bases.is_empty()).then_some(bases)
    }
    /// The bytes of `git diff <from> <to>`, every option that could vary it fixed (R37).
    fn patch(&self, s: &mut impl System, from: &str, to: &str) -> Option<Vec<u8>> {
        let words = [
            "--no-replace-objects",
            "-C",
            &self.wt,
            GIT_SAFE[0],
            GIT_SAFE[1],
            GIT_SAFE[2],
            GIT_SAFE[3],
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=none",
            "--binary",
            "--full-index",
            from,
            to,
        ];
        let mut words = args(&words);
        // The declared generated and shared files are left out of the comparison (R37 (b)).
        let declared = self.resolvable.paths();
        if !declared.is_empty() {
            words.push("--".into());
            words.extend(
                declared
                    .iter()
                    .map(|p| format!(":(top,exclude,literal){p}")),
            );
        }
        let out = s.call("git", &words, &Value::Null, 120_000).ok()?;
        out.success.then_some(out.stdout)
    }
    /// One second passes when the store's clock reads `floor` or earlier: the store writes and compares
    /// times by the second (R19, R37).
    fn past(&mut self, s: &mut impl System, floor: &str) -> Step {
        let read = at(
            store::head_now_of::<objects::Unit>(s, self.store(), &self.key),
            "unit",
        )?;
        let now = read.and_then(|(_, _, n)| n);
        let read_at = now.map(|n| crate::run::stamp(UNIX_EPOCH + Duration::from_secs(n)));
        if read_at.is_none_or(|t| t.as_str() <= floor) {
            s.pause(Duration::from_secs(1));
        }
        Ok(())
    }

    /// One base commit: `refs/remotes/origin/main` after a fetch (R8, R30).
    fn take_base(&mut self, s: &mut impl System) -> Step {
        self.fetch(s, "main")?;
        let main = ["rev-parse", "--verify", "refs/remotes/origin/main^{commit}"];
        self.base = self.git(s, &self.clone, &main)?;
        if !hex40(&self.base) {
            return stop("fetch_failed", "refs/remotes/origin/main");
        }
        Ok(())
    }
    fn contains_base(&self, s: &mut impl System, head: &str) -> bool {
        let words = ["merge-base", "--is-ancestor", &self.base, head];
        self.git_ok(s, &self.clone, &words)
    }
    /// The clone's `gc.packRefs` set `false` when it does not read `false` (R53), so that no gc in
    /// the clone packs the unit's loose ref and removes the directory a stage's view holds (R38).
    fn no_pack_refs(&self, s: &mut impl System) -> Step {
        fn off(s: &mut impl System, clone: &str) -> bool {
            let read = review::git(s, clone, &["config", "--local", "--get", "gc.packRefs"]);
            read.is_ok_and(|v| v.trim() == "false")
        }
        if off(s, &self.clone) {
            return Ok(());
        }
        let write = ["config", "--local", "gc.packRefs", "false"];
        // A failed write can be another run's, holding `<G>/config.lock`: one read more.
        if review::git(s, &self.clone, &write).is_ok() || off(s, &self.clone) {
            return Ok(());
        }
        stop("git_failed", "config gc.packRefs")
    }
    /// The loop: each pass reads, then takes the first step that applies (R8 to R21, R26 to R30).
    fn drive(&mut self, s: &mut impl System) -> Step<Outcome> {
        // Before R51's import and before any write of the unit's branch in the clone (R53).
        self.no_pack_refs(s)?;
        // What a stage of a cut call left in the unit's objects reaches `<G>` first (R51).
        if self.u["state"] == "running" {
            self.import(s)?;
        }
        loop {
            if self.u["state"] == "accepted" {
                match self.land(s)? {
                    Some(out) => return Ok(out),
                    None => continue,
                }
            }
            self.take_base(s)?;
            let pr = self.read(s)?;
            self.pr_head = pr.as_ref().map(|(_, head)| head.clone());
            if Path::new(&self.wt).symlink_metadata().is_err() {
                self.make_worktree(s)?;
                continue;
            }
            let t = self.tree(s)?;
            let Some((number, head)) = pr else {
                if t.clean
                    && t.on_branch
                    && t.ahead != "0"
                    && let Some(author) = self
                        .authors()
                        .into_iter()
                        .rev()
                        .find(|a| a.rec["state"] == "ok")
                {
                    self.publish_ahead(s, &author)?;
                } else {
                    self.implement(s, &t)?;
                }
                continue;
            };
            let pending = self.own_merge(s, &t, &head);
            if pending.is_none() && (t.head != head || !t.clean || !t.on_branch) {
                let forward = t.clean && t.on_branch && {
                    self.fetch(s, &format!("refs/heads/{}", self.branch))?;
                    self.git_ok(
                        s,
                        &self.wt,
                        &["merge-base", "--is-ancestor", &t.head, &head],
                    )
                };
                if forward {
                    self.no_links(&t.dirs.0, Some(&t.dirs.1))?;
                    self.git(s, &self.wt, &["merge", "--ff-only", "--quiet", &head])?;
                    self.done.moved = true;
                } else {
                    self.settle(s, &t)?;
                }
                continue;
            }
            if let Some(a) = self.amended_turn().filter(|_| pending.is_none()) {
                self.done.turned = true;
                self.turn(s, &a)?;
                continue;
            }
            if self.u["head"] != *head || self.u["pull_request"] != number {
                self.record_head(s, number, &head, None, None)?;
            }
            // A head judged `repair` goes to its author before any update (R29).
            let v = self.verdicts(s)?;
            if let Some((k, r)) = v.of(&head).filter(|_| pending.is_none())
                && r["verdict"] == "repair"
            {
                let k = k.clone();
                self.repair(s, &k, &head, &v)?;
                continue;
            }
            if !self.contains_base(s, &head) {
                self.update(s, number, &head, pending, &t)?;
                continue;
            }
            // R46: the head's checks passed; with `units.approval`, its `guarded` is recorded.
            if let Some(guarded) = self.checks(s, &head)? {
                self.record_head(s, number, &head, None, Some(guarded))?;
                self.done.guarded = Some((head.clone(), guarded));
            }
            let v = self.verdicts(s)?;
            let mut carried_note: Option<(String, String, String)> = None;
            let (verdict, review) = match v.of(&head) {
                Some((k, r)) => (
                    r["verdict"].as_str().unwrap_or_default().to_owned(),
                    k.clone(),
                ),
                None => match self.carry(s, &head, &v)? {
                    Some((review, from, text)) => {
                        carried_note = Some((review.clone(), from, text));
                        ("accept".to_owned(), review)
                    }
                    // R17: no verifier round before the hosted check passed on exactly this head.
                    None => match self.gate(s, number, &head, false)? {
                        GateEnd::Passed => self.verify(s, number, &head, &v)?,
                        GateEnd::CheckFailed(failed_check, attribution) => {
                            self.check_repair(s, &head, &failed_check, attribution, &v)?;
                            continue;
                        }
                    },
                },
            };
            if verdict == "accept" {
                // R17: after accept (and before `accept_unit`, approval, and merge request), mark
                // a draft pull request ready once and wait for the hosting service's required check.
                match self.gate(s, number, &head, true)? {
                    GateEnd::Passed => {}
                    GateEnd::CheckFailed(failed_check, attribution) => {
                        let v = self.verdicts(s)?;
                        self.check_repair(s, &head, &failed_check, attribution, &v)?;
                        continue;
                    }
                }
                if let Some((review, from, text)) = carried_note {
                    let file = self.prompt(&format!("{}.update.md", self.next()), &text)?;
                    self.done.carried = Some(json!({"review": review, "from": from, "file": file}));
                }
                let accepted = actions::AcceptUnit {
                    head: values::CommitOrDigest(head.to_string()),
                    unit: Id::new(&self.key),
                };
                self.apply(s, &accepted)?;
                self.reread(s)?;
                // A `plain` unit goes on to its merge in this call (R18, R30), and so does a
                // `contract` unit when the policy's verifier approves it (R47).
                if self.u["class"] != "plain" && !self.by_verifier() {
                    return Ok(Outcome::default());
                }
                continue;
            }
            let v = self.verdicts(s)?;
            self.repair(s, &review, &head, &v)?;
        }
    }

    /// The message of the update's own merges (R26, R27).
    fn merge_message(&self) -> String {
        format!("Merge origin/main into {} (ap unit run)", self.branch)
    }
    /// A clean worktree on the branch whose HEAD is the update's own merge of `head` with the base or
    /// an ancestor of it, made by a call cut before its push (R27).
    fn own_merge(&self, s: &mut impl System, t: &Tree, head: &str) -> Option<String> {
        if !t.clean || !t.on_branch || t.head == head {
            return None;
        }
        let parents = review::git(s, &self.wt, &["rev-list", "--parents", "-n", "1", &t.head]);
        let parents = parents.ok()?;
        let [_, first, second] = parents.split_whitespace().collect::<Vec<_>>()[..] else {
            return None;
        };
        let message = review::git(s, &self.wt, &["log", "-1", "--format=%B", &t.head]).ok()?;
        let ours = first == head && message.trim_end() == self.merge_message();
        let ancestor = ["merge-base", "--is-ancestor", second, &self.base];
        (ours && self.git_ok(s, &self.wt, &ancestor)).then(|| t.head.clone())
    }
    /// The update of a head behind the base: the base merged into the branch in the worktree (or the
    /// run's own unpushed merge taken), the writers recorded, the push, the wait (R26 to R28).
    fn update(
        &mut self,
        s: &mut impl System,
        number: u64,
        head: &str,
        pending: Option<String>,
        t: &Tree,
    ) -> Step {
        if self.done.updates >= UPDATES {
            return stop("update_limit", json!({"updates": self.done.updates}));
        }
        let merged = match pending {
            Some(m) => m,
            None => self.merge_base(s, t)?,
        };
        let word = format!("{}:update", self.session);
        let writers = self.u["writers"].as_array();
        let known = writers.is_some_and(|w| w.iter().any(|w| *w == *word));
        if self.u["head"] != *head || !known {
            self.record_head(s, number, head, Some(&word), None)?;
        }
        let to = format!("HEAD:refs/heads/{}", self.branch);
        let push = [
            "--no-replace-objects",
            "-C",
            &self.wt,
            GIT_SAFE[0],
            GIT_SAFE[1],
            GIT_SAFE[2],
            GIT_SAFE[3],
            "push",
            "--quiet",
            "origin",
            &to,
        ];
        let pushed = s.call("git", &args(&push), &Value::Null, 120_000);
        if !pushed.is_ok_and(|r| r.success) {
            return stop("push_failed", json!({"head": merged}));
        }
        self.done.updates += 1;
        self.moved(head, &merged, false);
        self.wait(s)
    }
    /// The base merged into the worktree's HEAD by the run's own author; a conflict is aborted (R26).
    fn merge_base(&self, s: &mut impl System, t: &Tree) -> Step<String> {
        self.no_links(&t.dirs.0, Some(&t.dirs.1))?;
        let message = self.merge_message();
        let mut words = MERGER.to_vec();
        words.extend(["git", "--no-replace-objects", "-C", &self.wt]);
        words.extend(GIT_SAFE);
        words.extend(["merge", "--no-ff"]);
        words.extend(["--no-edit", "--quiet", "-m", &message, &self.base]);
        let merged = s.call("env", &args(&words), &Value::Null, 120_000);
        if merged.is_ok_and(|r| r.success) {
            return self.git(s, &self.wt, &["rev-parse", "HEAD"]);
        }
        let unmerged = self.unmerged(s);
        let r = &self.resolvable;
        let declared = !unmerged.is_empty() && unmerged.iter().all(|p| r.declares(p));
        if !declared {
            let paths = [
                "diff",
                "--ignore-submodules=all",
                "--name-only",
                "--diff-filter=U",
            ];
            let paths = review::git(s, &self.wt, &paths).unwrap_or_default();
            self.git(s, &self.wt, &["merge", "--abort"])?;
            let paths: Vec<&str> = paths.lines().take(10).collect();
            return stop("merge_conflict", json!({"base": self.base, "paths": paths}));
        }
        // Every conflicting path is declared: resolved, added and committed as the run's merge (R26).
        let resolved = match self.resolve(s, t, &unmerged, &message) {
            Ok(()) => return self.git(s, &self.wt, &["rev-parse", "HEAD"]),
            Err(r) => r,
        };
        self.git(s, &self.wt, &["merge", "--abort"])?;
        let (path, cause) = resolved;
        let paths: Vec<&str> = unmerged.iter().take(10).map(String::as_str).collect();
        let detail = json!({"base": self.base, "paths": paths,
            "resolved": {"path": path, "cause": cause}});
        stop("merge_conflict", detail)
    }
    /// The paths the merge in progress left unmerged, each once, in Git's order.
    fn unmerged(&self, s: &mut impl System) -> Vec<String> {
        let words = [
            "diff",
            "--ignore-submodules=all",
            "--no-relative",
            "--name-only",
            "-z",
            "--diff-filter=U",
        ];
        let out = review::git(s, &self.wt, &words).unwrap_or_default();
        let mut paths: Vec<String> = vec![];
        for p in out.split_terminator('\0') {
            if !paths.iter().any(|q| q == p) {
                paths.push(p.to_owned());
            }
        }
        paths
    }
    /// The conflict of the merge in progress on declared paths only, resolved (R26): each shared
    /// document by `git merge-file --union` of its three stages, then each generated file written again
    /// by its `regenerate` in the worktree's root (as an acceptance check runs: within 300 seconds,
    /// without a network), each added; then the merge committed with R26's message and author. The
    /// path and the cause of the first failure, the merge left in progress for the caller's abort.
    fn resolve(
        &self,
        s: &mut impl System,
        t: &Tree,
        unmerged: &[String],
        message: &str,
    ) -> Result<(), (String, &'static str)> {
        let r = &self.resolvable;
        for path in unmerged.iter().filter(|p| r.is_shared(p)) {
            self.union(s, path).map_err(|c| (path.clone(), c))?;
        }
        let generated = r.generated.iter().filter(|(p, _)| unmerged.contains(p));
        for (i, (path, argv)) in generated.enumerate() {
            let quoted: Vec<String> = argv.iter().map(|w| shell_quote(w)).collect();
            let command = format!("exec {}", quoted.join(" "));
            let name = format!("{}-{}-{i}.regenerate.out", self.prefix, self.done.updates);
            let output = self.home.join(name).to_string_lossy().into_owned();
            let commits = (t.head.as_str(), self.base.as_str());
            let status = object::run_check(s, &self.wt, commits, &output, &command);
            let cause = match status {
                Ok(Some(0)) => None,
                Ok(Some(124 | 137)) => Some("regenerate_timeout"),
                Ok(Some(_)) => Some("regenerate_failed"),
                Ok(None) | Err(_) => Some("regenerate_not_runnable"),
            };
            if let Some(cause) = cause {
                return Err((path.clone(), cause));
            }
            let file = std::path::Path::new(&self.wt).join(path);
            let is_file = std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_file());
            let added = is_file && self.git_ok(s, &self.wt, &["add", "--", &literal(path)]);
            if !added {
                return Err((path.clone(), "absent"));
            }
        }
        if let Some(left) = self.unmerged(s).into_iter().next() {
            return Err((left, "unmerged"));
        }
        let mut words = MERGER.to_vec();
        words.extend(["git", "--no-replace-objects", "-C", &self.wt]);
        words.extend(GIT_SAFE);
        words.extend(["commit", "--no-verify", "--quiet", "-m", message]);
        let committed = s.call("env", &args(&words), &Value::Null, 120_000);
        if !committed.is_ok_and(|r| r.success) {
            return Err((unmerged[0].clone(), "commit_failed"));
        }
        Ok(())
    }
    /// One shared document of the merge in progress resolved by Git's union merge of its three stages
    /// (an absent base read as empty), written to the index and the worktree; the cause otherwise.
    fn union(&self, s: &mut impl System, path: &str) -> Result<(), &'static str> {
        let spec = literal(path);
        let listed = review::git(s, &self.wt, &["ls-files", "-u", "-z", "--", &spec]);
        let listed = listed.map_err(|_| "unmerged")?;
        // Each entry: `<mode> <object> <stage>\t<path>`.
        let mut stages: [Option<(String, String)>; 3] = [None, None, None];
        for entry in listed.split_terminator('\0') {
            let Some((head, named)) = entry.split_once('\t') else {
                return Err("unmerged");
            };
            let [mode, object, stage] = head.split(' ').collect::<Vec<_>>()[..] else {
                return Err("unmerged");
            };
            let at = match stage {
                "1" => 0,
                "2" => 1,
                "3" => 2,
                _ => return Err("unmerged"),
            };
            if named == path {
                stages[at] = Some((mode.to_owned(), object.to_owned()));
            }
        }
        let regular = |m: &(String, String)| m.0 == "100644" || m.0 == "100755";
        let [base, Some(ours), Some(theirs)] = stages else {
            return Err("absent");
        };
        if !regular(&ours) || !regular(&theirs) || base.as_ref().is_some_and(|b| !regular(b)) {
            return Err("absent");
        }
        // The three stages as files of the unit's directory, outside the worktree, merged by
        // `git merge-file -p --union` (every Git release has it); the files removed after.
        let file = |part: &str| {
            let name = format!("{}-{}.union.{part}", self.prefix, self.done.updates);
            self.home.join(name)
        };
        let files = [file("base"), file("ours"), file("theirs"), file("merged")];
        let merged = self.union_files(s, [base.map(|b| b.1), Some(ours.1), Some(theirs.1)], &files);
        for f in &files {
            let _ = std::fs::remove_file(f);
        }
        let merged = merged?;
        let info = format!("{},{merged},{path}", ours.0);
        let words = ["update-index", "--cacheinfo", &info];
        if !self.git_ok(s, &self.wt, &words) {
            return Err("union_failed");
        }
        if !self.git_ok(s, &self.wt, &["checkout-index", "-f", "--", path]) {
            return Err("union_failed");
        }
        Ok(())
    }
    /// The union of the blobs `stages` (base, ours, theirs; an absent base read as empty) through the
    /// files `files` (base, ours, theirs, merged), written to the object store: its object id.
    fn union_files(
        &self,
        s: &mut impl System,
        stages: [Option<String>; 3],
        files: &[PathBuf; 4],
    ) -> Result<String, &'static str> {
        for (object, file) in stages.iter().zip(files) {
            let bytes = match object {
                Some(object) => {
                    let mut words = args(&["--no-replace-objects", "-C", &self.wt]);
                    words.extend(args(&GIT_SAFE));
                    words.extend(args(&["cat-file", "blob", object]));
                    let out = s.call("git", &words, &Value::Null, 30_000);
                    let out = out.ok().filter(|r| r.success).ok_or("union_failed")?;
                    out.stdout
                }
                None => vec![],
            };
            std::fs::write(file, bytes).map_err(|_| "union_failed")?;
        }
        let path = |i: usize| files[i].to_string_lossy().into_owned();
        let (base, ours, theirs, merged) = (path(0), path(1), path(2), path(3));
        let mut words = args(&["--no-replace-objects", "-C", &self.wt]);
        words.extend(args(&GIT_SAFE));
        words.extend(args(&[
            "merge-file",
            "-p",
            "--union",
            &ours,
            &base,
            &theirs,
        ]));
        let out = s.call("git", &words, &Value::Null, 30_000);
        // A union merge writes no conflict marker: an exit of 1 to 127 (a count of conflicts in
        // some releases) still gives the merged text; an exit of 128 or more, or none, is a failure.
        let out = out
            .ok()
            .filter(|r| r.success || r.exit.is_some_and(|e| (1..128).contains(&e)));
        let out = out.ok_or("union_failed")?;
        std::fs::write(&merged, out.stdout).map_err(|_| "union_failed")?;
        let words = ["hash-object", "-w", "--no-filters", "--", &merged];
        let object = review::git(s, &self.wt, &words).map_err(|_| "union_failed")?;
        let object = object.trim_end();
        match hex40(object) {
            true => Ok(object.to_owned()),
            false => Err("union_failed"),
        }
    }

    /// An accepted unit: the pull request read, then the merge through the train, the reopen on a
    /// moved head or conflict, or the wait for the Lead's approval (R30). `None` when the unit runs
    /// again (reopened `head_moved` or `merge_conflict`).
    fn land(&mut self, s: &mut impl System) -> Step<Option<Outcome>> {
        let head = self.u["head"].as_str().unwrap_or_default().to_owned();
        let Some(n) = self.u["pull_request"].as_u64() else {
            return stop("pull_request_not_open", json!({"pull_request": null}));
        };
        let p = self.pull(s, n)?;
        let (state, now) = (p["state"].as_str().unwrap_or_default(), &p["headRefOid"]);
        // Only a pull request against `main` is merged or recorded merged; one moved off it is not.
        if p["baseRefName"] != "main" {
            let detail = json!({"pull_request": n, "state": state, "base": p["baseRefName"]});
            return stop("pull_request_not_open", detail);
        }
        match state {
            "MERGED" if *now == *head => {
                let merges = self.unit_merges(s, &head)?;
                if let Some((key, _)) = merges
                    .iter()
                    .find(|(_, m)| matches!(m["status"].as_str(), Some("queued" | "started")))
                {
                    return self.wait_merge(s, key, &head);
                }
                // Decision (7): a `landed` merge in the store while the unit is still not `merged`
                // means the train's `merge_unit` was refused; apply nothing.
                if merges
                    .iter()
                    .any(|(_, m)| m["status"] == "closed" && m["outcome"] == "landed")
                {
                    return stop("merge_unconfirmed", json!({"head": head}));
                }
                // External merge outside the train: apply `merge_unit` with GitHub's merge commit.
                let commit = p["mergeCommit"]["oid"].as_str().filter(|c| hex40(c));
                let Some(commit) = commit else {
                    return stop("github_unreadable", "mergeCommit");
                };
                let rid = self.rid();
                let action = self.merge_action(&head, commit)?;
                self.record_merge(s, rid, action).map(Some)
            }
            "OPEN" if *now != *head => self.reopen(s, "head_moved").map(|()| None),
            "OPEN" if self.u["class"] == "plain" || self.u["approved_head"] == *head => {
                self.merged(s, n, &head)
            }
            "OPEN" if self.unguarded(&head) => match self.approve_by_policy(s, &head)? {
                true => self.merged(s, n, &head),
                false => Ok(Some(Outcome::default())),
            },
            "OPEN" => Ok(Some(Outcome::default())),
            _ => stop(
                "pull_request_not_open",
                json!({"pull_request": n, "state": state, "head": now}),
            ),
        }
    }
    /// A `contract` unit whose accepted head the policy's verifier approves (R47).
    fn by_verifier(&self) -> bool {
        self.u["class"] == "contract" && self.approval.as_ref().is_some_and(|a| a.by_verifier)
    }
    /// This call ran the checks of R16 on `head` and recorded `guarded` false for it (R46, R47): a
    /// stored `guarded` another call recorded never approves.
    fn unguarded(&self, head: &str) -> bool {
        self.by_verifier()
            && self
                .done
                .guarded
                .as_ref()
                .is_some_and(|(h, g)| h == head && !*g)
    }
    /// `approve_unit_by_policy` on the head: true when applied, false when the store refuses it, and
    /// the unit then waits for the Lead's approve (R47).
    fn approve_by_policy(&mut self, s: &mut impl System, head: &str) -> Step<bool> {
        let action = actions::ApproveUnitByPolicy {
            head: values::CommitOrDigest(head.to_owned()),
            unit: Id::new(&self.key),
        };
        match self.apply(s, &action) {
            Err(f) if f.code == store::REFUSED => Ok(false),
            other => {
                other?;
                self.reread(s)?;
                Ok(true)
            }
        }
    }
    /// The merge of R31, then, for a unit the policy approved, the sample audit of R48. `None` when
    /// the train closed `conflict` and the unit was reopened (R31).
    fn merged(&mut self, s: &mut impl System, n: u64, head: &str) -> Step<Option<Outcome>> {
        let out = self.merge(s, n, head)?;
        if let Some(o) = out.as_ref().filter(|o| o.cleanup.is_some())
            && self.u["approved_by"] == "policy"
        {
            let commit = o
                .merged_commit
                .as_deref()
                .or_else(|| self.u["merged_commit"].as_str())
                .filter(|c| !c.is_empty())
                .unwrap_or(head)
                .to_owned();
            self.sample(s, n, &commit);
        }
        Ok(out)
    }
    /// R48: after a merge the policy approved, the units so approved that are `merged` or `done`
    /// are counted; every `sample`-th runs one read-only cross-family post-merge audit. Nothing of
    /// it changes the call's answer or exit.
    fn sample(&mut self, s: &mut impl System, n: u64, commit: &str) {
        let Some(every) = self.approval.as_ref().map(|a| a.sample) else {
            return;
        };
        let all = vec![
            json!({"eq": ["approved_by", "policy"]}),
            json!({"in": ["state", ["merged", "done"]]}),
        ];
        let Ok(found) = store::search_of::<objects::Unit>(s, self.store(), all) else {
            return;
        };
        let count = found.len() as u64;
        if count == 0 || !count.is_multiple_of(every) {
            return;
        }
        let _ = self.audit(s, n, commit);
    }
    /// One read-only cross-family post-merge audit on `commit` (R48), recorded as a review of kind
    /// `integration`. Opens `policy-audit-<unit>` only when the verdict is not `accept`.
    fn audit(&mut self, s: &mut impl System, number: u64, commit: &str) -> Step {
        let mut avoid = vec![];
        if crate::unit::routing::cross_family(&self.policy) {
            avoid.push(self.implementer.route.runtime.clone());
            for a in self.authors() {
                if let Some(r) = a.rec["runtime"].as_str()
                    && !avoid.iter().any(|x| x == r)
                {
                    avoid.push(r.to_owned());
                }
            }
        }
        let (author_run, author_word) = self
            .authors()
            .into_iter()
            .rev()
            .find_map(|a| {
                let key = a.rec["run_object"]["key"]
                    .as_str()
                    .filter(|k| !k.is_empty())?;
                let family = a.rec["model"].as_str().and_then(crate::review::family_of);
                Some((Some(Id::new(key)), family))
            })
            .unwrap_or((None, None));
        let author_family = author_word.and_then(values::ModelFamily::parse);
        let cross = self
            .policy
            .pointer("/routing/cross_family")
            .and_then(Value::as_bool);
        if cross == Some(true) && author_word.is_none() {
            return stop(
                "cross_family_unavailable",
                json!({"reason": "author_family_unknown"}),
            );
        }
        let judged = Avoid {
            runtimes: &avoid,
            family: author_word.filter(|_| cross == Some(true)),
        };
        let (tier, _same_family) = match self.verifier.judged(
            s,
            &self.policy,
            self.store(),
            "reviewer",
            None,
            text(&self.u, "kind") == Some("schema"),
            &judged,
        ) {
            Ok(selected) => selected,
            Err(f) if matches!(f.code, "cross_family_unavailable" | "verifier_same_family") => {
                return stop(f.code, f.detail);
            }
            Err(f) => return Err(f.into()),
        };
        let look_family = tier["model"].as_str().and_then(crate::review::family_of);
        let on_author_family = look_family.is_some() && look_family == author_word;
        let same_family_admitted = match cross {
            Some(true) => {
                if author_word.is_none() || look_family.is_none() {
                    let detail = json!({
                        "author_family": author_word,
                        "family": look_family,
                        "runtime": tier["runtime"],
                    });
                    return stop("cross_family_unavailable", detail);
                }
                if on_author_family {
                    let detail = json!({"family": author_word, "runtime": tier["runtime"]});
                    return stop("verifier_same_family", detail);
                }
                None
            }
            Some(false) if on_author_family => Some(true),
            _ => None,
        };
        let n = self.next();
        let mut text = self.page(s, Role::Verifier)?;
        text.push_str(&format!(
            "\n## The change\n\n- Repository: {}\n- Pull request: {number}\n- Base: {}\n- Merged commit: {commit}\n\n{AUDIT}\n",
            self.repo, self.base
        ));
        let prompt = self.prompt(&format!("{n}.audit.prompt.md"), &text)?;
        let name = actions::StartUnitReview::NAME;
        let word = |k: &str| tier[k].as_str().map(str::to_owned);
        let word = |k: &str| word(k).ok_or_else(|| error("store_answer_unreadable", name));
        let model = word("model")?;
        let runtime = runtime_of(&tier).map(str::to_owned);
        let family = crate::review::family_of(&model).and_then(values::ModelFamily::parse);
        let action = actions::StartUnitReview {
            author_family,
            author_run,
            base: Some(values::CommitOrDigest(self.base.clone())),
            effort: word("effort")?,
            family,
            head: values::CommitOrDigest(commit.to_owned()),
            intent: None,
            kind: values::ReviewKind::Integration,
            model,
            prompt: values::FilePath(prompt.clone()),
            prompt_sha256: values::Sha256Hex(digest(text.as_bytes())),
            pull_request: Some(store::integer(number, name)?),
            repository: Some(self.repo.clone()),
            round: None,
            runtime,
            same_family_admitted,
            unit: Some(Id::new(&self.key)),
        };
        let rid = self.rid();
        let actor = Actor {
            agent: "ap-unit",
            session: &self.session,
            role: "dispatch",
        };
        let call = actor.call(rid);
        let mut req = self.stage(&tier, "reviewer", "verifier", (&prompt, ""));
        req["cwd"] = json!(self.clone);
        (req["ont_role"], req["expect"]) = (json!("verifier"), json!({"first_line": "Verdict: *"}));
        (req["limits"], req["env"]) = self.limits(s, n, false, false, &[])?;
        let review = self.start_review(s, (&call, &action), &mut req)?;
        let out = req["out"].as_str().unwrap_or_default().to_owned();
        let rec = match crate::run::execute(s, &req) {
            Ok((rec, _)) => rec,
            Err(f) => {
                let _ = self.close(s, &review, Closing::abandoned(None));
                return Err(refused(f));
            }
        };
        let session = session(&rec).map(str::to_owned);
        let abandon = || Closing::abandoned(session.clone());
        if let Err(h) = ceiling("verifier", &rec, &out) {
            let _ = self.close(s, &review, abandon());
            return Err(h);
        }
        let bytes = std::fs::read(&out).unwrap_or_default();
        let sha = digest(&bytes);
        let named = rec["answer"]["path"] == *out && rec["answer"]["sha256"] == *sha;
        let report = String::from_utf8_lossy(&bytes);
        let mut lines = report.split('\n').map(|l| l.trim_end_matches('\r'));
        let verdict = match lines.next() {
            Some("Verdict: accept") => Some("accept"),
            Some("Verdict: repair") => Some("repair"),
            _ => None,
        };
        let head_line = super::names_head(lines.next(), commit);
        let Some(verdict) = verdict.filter(|_| rec["state"] == "ok" && named && head_line) else {
            let _ = self.close(s, &review, abandon());
            return stop(
                "verifier_failed",
                json!({"review": review, "state": rec["state"]}),
            );
        };
        let account = rec["account"]
            .as_str()
            .and_then(|a| Path::new(a).file_name()?.to_str());
        let closing = Closing {
            verdict,
            session: session.clone(),
            report: Some(out.clone()),
            sha: Some(sha),
            account: account.filter(|a| a.len() <= 40).map(str::to_owned),
        };
        match self.close(s, &review, closing) {
            Ok(true) => {}
            Ok(false) => {
                let detail = json!({"review": review, "cause": "writer_cannot_review"});
                return stop("verifier_failed", detail);
            }
            Err(h) => {
                let _ = self.close(s, &review, abandon());
                return Err(h);
            }
        }
        if verdict == "accept" {
            return Ok(());
        }
        let finding = actions::OpenFinding {
            detector: "ap-unit".to_owned(),
            evidence: None,
            finding: Id::new(format!("policy-audit-{}", self.key)),
            kind: values::FindingKind::Bottleneck,
            severity: values::FindingSeverity::Act,
            subject: store::subject_of("unit", &self.key),
            summary: audit_summary(&self.key, verdict, &report, &out),
        };
        let _ = self.apply(s, &finding);
        Ok(())
    }
    /// `reopen_unit` with `cause`; the store's refusal ends the call with the unit `accepted` (R30).
    fn reopen(&mut self, s: &mut impl System, cause: &str) -> Step {
        let action = actions::ReopenUnit {
            cause: cause.to_owned(),
            intent: self.intent(actions::ReopenUnit::NAME)?,
            unit: Id::new(&self.key),
        };
        match self.apply(s, &action) {
            Err(f) if f.code == store::REFUSED => stop(&store::code(&f), f.detail),
            other => {
                other?;
                Ok(self.reread(s)?)
            }
        }
    }
    fn merge_action(&self, head: &str, commit: &str) -> Result<actions::MergeUnit, Failure> {
        Ok(actions::MergeUnit {
            head: values::CommitOrDigest(head.to_owned()),
            intent: self.intent(actions::MergeUnit::NAME)?,
            merged_commit: values::CommitOrDigest(commit.to_owned()),
            unit: Id::new(&self.key),
        })
    }
    /// Every merge object of this unit at `head` read from the store (R30, R31).
    fn unit_merges(&self, s: &mut impl System, head: &str) -> Step<Vec<store::Found>> {
        let all = vec![json!({"eq": ["head", head]})];
        let found = at(
            store::search_of::<objects::Merge>(s, self.store(), all),
            "merges",
        )?;
        Ok(found
            .into_iter()
            .filter(|(_, m)| m["unit"]["native_key"].as_str() == Some(self.key.as_str()))
            .collect())
    }
    /// The newest merge of this unit at `head`, preferring an open merge over closed ones, then
    /// ordering by `(queued_at, closed_at, key)`.
    fn newest_merge(merges: Vec<store::Found>) -> Option<store::Found> {
        fn rank<'a>(k: &'a str, m: &'a Value) -> (bool, &'a str, &'a str, &'a str) {
            let open = matches!(m["status"].as_str(), Some("queued" | "started"));
            (
                open,
                m["queued_at"].as_str().unwrap_or(""),
                m["closed_at"].as_str().unwrap_or(""),
                k,
            )
        }
        merges
            .into_iter()
            .max_by(|(k1, m1), (k2, m2)| rank(k1, m1).cmp(&rank(k2, m2)))
    }
    /// The merge through the train (`specs/ap/merge.md` R2, R15; `specs/ap/unit-run.md` R31):
    /// reads any existing merge of this unit at `head` first (waiting on an open one, refusing
    /// without re-requesting a closed terminal outcome, retrying once after `base_moved`), else
    /// requests a new merge via `crate::merge::request` as `dispatch` and waits for it to close.
    fn merge(&mut self, s: &mut impl System, n: u64, head: &str) -> Step<Option<Outcome>> {
        let merges = self.unit_merges(s, head)?;
        let base_moved_count = merges
            .iter()
            .filter(|(_, m)| {
                m["status"] == "closed"
                    && matches!(m["outcome"].as_str(), Some("base_moved" | "head_moved"))
            })
            .count();
        if let Some((merge_key, m)) = Self::newest_merge(merges) {
            match m["status"].as_str() {
                Some("queued" | "started") => {
                    return self.wait_merge(s, &merge_key, head);
                }
                Some("closed") => match m["outcome"].as_str() {
                    Some("landed") => return self.wait_landed(s, &merge_key, head),
                    Some("conflict") => return self.reopen(s, "merge_conflict").map(|()| None),
                    Some("base_moved" | "head_moved") if base_moved_count < 2 => {
                        // Single retry on the next call after the first `base_moved` / `head_moved`.
                    }
                    other => return self.closed_refusal(&merge_key, head, other),
                },
                _ => {
                    return stop(
                        "merge_unconfirmed",
                        json!({"head": head, "merge": merge_key}),
                    );
                }
            }
        }
        // Invariant: a held unit or intent requests no merge.
        if let Err(f) = self.held(s) {
            if f.code == "held" {
                return stop("held", f.detail);
            }
            return Err(f.into());
        }
        let mut req = json!({
            "repository": self.repo,
            "pull_request": n,
            "head": head,
            "agent": "ap-unit",
            "session": self.session,
            "unit": self.key,
        });
        if self.u["lane"] == "objective"
            && let Some(intent) = self.u["intent"]["native_key"].as_str()
        {
            req["intent"] = json!(intent);
        }
        let rid = self.rid();
        let ans = match crate::merge::request(s, self.store(), &req, "dispatch", Some(rid)) {
            Ok((ans, _)) => {
                self.applied = true;
                ans
            }
            Err(f) => return self.request_error(s, head, f),
        };
        let Some(merge_key) = ans["merge"].as_str() else {
            return Err(error("store_answer_unreadable", "request_merge").into());
        };
        self.wait_merge(s, merge_key, head)
    }
    /// Maps a refusal or failure from `crate::merge::request` into R31's answer.
    fn request_error(
        &mut self,
        s: &mut impl System,
        head: &str,
        f: Failure,
    ) -> Step<Option<Outcome>> {
        match f.code {
            "merge_open" => {
                let merges = self.unit_merges(s, head)?;
                if let Some((key, _)) = merges
                    .iter()
                    .find(|(_, m)| matches!(m["status"].as_str(), Some("queued" | "started")))
                {
                    return self.wait_merge(s, key, head);
                }
                stop("merge_open", f.detail)
            }
            "head_differs" => self.reopen(s, "head_moved").map(|()| None),
            "closed" | "cross_repository" | "base_differs" => {
                stop("pull_request_not_open", f.detail)
            }
            "review_missing" => stop("merge_review_missing", f.detail),
            "stage_token_unreadable" => stop("stage_token_unreadable", f.detail),
            "process_failed" if f.field == "gh" => {
                let reply = f.detail.as_str().unwrap_or_default().to_owned();
                said("github_unreadable", json!({"call": "pr view"}), reply)
            }
            "check_not_passed"
            | "held"
            | "unit_held"
            | "not_approved"
            | "head_not_reviewed"
            | "unit_not_accepted"
            | "already_landed"
            | "unit_intent_required"
            | "review_same_family"
            | "review_not_accepting"
            | "unknown_trunk" => stop(f.code, f.detail),
            c if c == store::REFUSED => stop(&store::code(&f), f.detail),
            _ => Err(Halt::Fail(f)),
        }
    }
    /// Polls the merge object every 30 s up to `merge.check_minutes + 30` minutes (R31).
    fn wait_merge(
        &mut self,
        s: &mut impl System,
        merge_key: &str,
        head: &str,
    ) -> Step<Option<Outcome>> {
        let bound = Duration::from_secs((self.merge_check_minutes + MERGE_EXTRA_MINUTES) * 60);
        let deadline = s.now() + bound;
        loop {
            let m = at(
                store::get_of::<objects::Merge>(s, self.store(), merge_key),
                "merge",
            )?;
            let Some(m) = m else {
                return stop(
                    "merge_unconfirmed",
                    json!({"head": head, "merge": merge_key}),
                );
            };
            match m["status"].as_str() {
                Some("closed") => {
                    return match m["outcome"].as_str() {
                        Some("landed") => self.wait_landed(s, merge_key, head),
                        Some("conflict") => self.reopen(s, "merge_conflict").map(|()| None),
                        other => self.closed_refusal(merge_key, head, other),
                    };
                }
                Some("queued" | "started") => {
                    if s.now() >= deadline {
                        return stop(
                            "merge_unconfirmed",
                            json!({"head": head, "merge": merge_key}),
                        );
                    }
                    s.pause(MERGE_POLL);
                }
                _ => {
                    return stop(
                        "merge_unconfirmed",
                        json!({"head": head, "merge": merge_key}),
                    );
                }
            }
        }
    }
    /// After a merge closes `landed`, waits up to 5 minutes for the train's `merge_unit` to move
    /// the unit to `merged`, then runs cleanup (R31, R32). Never applies `merge_unit` itself.
    fn wait_landed(
        &mut self,
        s: &mut impl System,
        merge_key: &str,
        head: &str,
    ) -> Step<Option<Outcome>> {
        let deadline = s.now() + MERGE_LANDED_WAIT;
        loop {
            self.reread(s)?;
            if self.u["state"] == "merged" {
                return Ok(Some(Outcome {
                    cleanup: Some(self.cleanup(s)),
                    ..Outcome::default()
                }));
            }
            if self.u["state"] != "accepted" || s.now() >= deadline {
                return stop(
                    "merge_unconfirmed",
                    json!({"head": head, "merge": merge_key}),
                );
            }
            s.pause(MERGE_POLL);
        }
    }
    /// Maps a non-landed, non-conflict closed merge outcome to its `refused` code (R31).
    fn closed_refusal(
        &self,
        merge_key: &str,
        head: &str,
        outcome: Option<&str>,
    ) -> Step<Option<Outcome>> {
        let code = match outcome {
            Some("check_failed") => "merge_check_failed",
            Some("needs_approval") => "merge_needs_approval",
            Some("review_missing") => "merge_review_missing",
            Some("held") => "merge_held",
            Some("base_moved" | "head_moved") => "merge_base_moved",
            // `failed`, `withdrawn`, or any unexpected closed outcome.
            _ => "merge_failed",
        };
        stop(
            code,
            json!({"head": head, "merge": merge_key, "outcome": outcome}),
        )
    }
    /// `merge_unit` applied, then the cleanup; the store's refusal leaves the unit as it reads (R30,
    /// R31, R35).
    fn record_merge(
        &mut self,
        s: &mut impl System,
        rid: String,
        action: actions::MergeUnit,
    ) -> Step<Outcome> {
        let mut out = Outcome {
            merged_commit: Some(action.merged_commit.0.clone()),
            ..Outcome::default()
        };
        match self.apply_as(s, rid, &action) {
            Err(f) if f.code == store::REFUSED => out.refused = Some(store::code(&f)),
            Err(f) => return Err(f.into()),
            Ok(_) => {
                self.reread(s)?;
                out.cleanup = Some(self.cleanup(s));
            }
        }
        self.reread(s)?;
        Ok(out)
    }
    /// The cleanup of a merged or dropped unit: the one worktree, the one branch, and for a dropped
    /// unit its pull request named when it is open (R32).
    fn cleanup(&mut self, s: &mut impl System) -> Value {
        let dropped = self.u["state"] == "dropped";
        let mut c = json!({});
        let wt = Path::new(&self.wt);
        let worktree: Result<&str, String> = if wt.symlink_metadata().is_err() {
            Ok("nothing")
        } else if !real_dir(&self.home) || !real_dir(wt) {
            Err("not a directory".to_owned())
        } else {
            match self.entry(s) {
                // A worktree that does not name its own Git directory is not removed (R8).
                Ok(Some(_)) => match self.git_dirs(s) {
                    Err(_) => Err("git directory".to_owned()),
                    // Nor is one whose Git directory holds a link or cannot be read (R40).
                    Ok((g, admin)) => match read_links(&g, Some(&admin), &self.branch) {
                        Links::Found(links) => {
                            Err(format!("link in the git directory: {}", shown(&links[0])))
                        }
                        Links::Unreadable(at) => {
                            Err(format!("git directory unreadable: {}", shown(&at)))
                        }
                        Links::Clear => {
                            let mut words = vec!["worktree", "remove"];
                            words.extend(dropped.then_some("--force"));
                            words.push(&self.wt);
                            match self.git_ok(s, &self.clone, &words) {
                                true => Ok("removed"),
                                false => {
                                    Err("git worktree remove refused: the worktree is not clean"
                                        .to_owned())
                                }
                            }
                        }
                    },
                },
                Ok(None) => Err("no worktree of the clone at this path".to_owned()),
                Err(_) => Err("git worktree list failed".to_owned()),
            }
        };
        match worktree {
            Ok(w) => c["worktree"] = json!(w),
            Err(why) => {
                (c["worktree"], c["worktree_reason"]) = (json!("worktree_kept"), json!(why))
            }
        }
        let made = !self.u["pull_request"].is_null() || !self.authors().is_empty();
        let branch = if made {
            self.drop_branch(s)
        } else {
            Ok("nothing")
        };
        match branch {
            Ok(b) => c["branch"] = json!(b),
            Err(why) => (c["branch"], c["branch_reason"]) = (json!("kept"), json!(why)),
        }
        if let Some(n) = self.u["pull_request"].as_u64().filter(|_| dropped)
            && self.view(s, n).is_ok_and(|(state, _)| state == "OPEN")
        {
            c["pull_request_open"] = json!(n);
        }
        // The stages' scratch directories and the remote-tracking refs of their views: only a
        // directory that is not a link, and no link inside it followed (R32); the unit's objects,
        // heads, logs and base only after the worktree went (or was never made), with no import.
        let gone = matches!(c["worktree"].as_str(), Some("removed" | "nothing"));
        let own = [OBJECTS, HEADS, LOGS, BASE, IMPORT]
            .into_iter()
            .filter(|_| gone);
        for d in ["scratch", "remotes"]
            .into_iter()
            .chain(own)
            .map(|d| self.home.join(d))
        {
            if real_dir(&d) {
                let _ = std::fs::remove_dir_all(&d);
            }
        }
        c
    }
    /// The unit's branch deleted only when a fetch now shows its tip in `main` (R32).
    fn drop_branch(&mut self, s: &mut impl System) -> Result<&'static str, &'static str> {
        let (clone, branch) = (self.clone.clone(), self.branch.clone());
        let reference = format!("refs/heads/{branch}");
        let tip = review::git(s, &clone, &["rev-parse", "--verify", "--quiet", &reference]);
        let Ok(tip) = tip.map(|t| t.trim().to_owned()) else {
            return Ok("nothing");
        };
        if self.fetch(s, "main").is_err() {
            return Err("fetch_failed");
        }
        let merged = [
            "merge-base",
            "--is-ancestor",
            &tip,
            "refs/remotes/origin/main",
        ];
        if !self.git_ok(s, &clone, &merged) {
            return Err("not merged into main");
        }
        let deleted = self.git_ok(s, &clone, &["branch", "-d", &branch])
            || self.git_ok(s, &clone, &["branch", "-D", &branch]);
        deleted
            .then_some("removed")
            .ok_or("git branch -D refused: the branch is checked out")
    }

    /// Whether the accepted unit waits for the Lead's `approve_unit` on its head (R30, R47): a unit
    /// of class `contract` or `effect` whose head no approval, the policy's included, covers.
    fn waits_for_approve(&self) -> bool {
        let u = &self.u;
        let kind = u["class"] == "contract" || u["class"] == "effect";
        let approved = u["approved_head"].is_string() && u["approved_head"] == u["head"];
        u["state"] == "accepted" && kind && !approved
    }
    /// R64: the approval packet of the head the unit waits on, written beside the unit's files and
    /// recorded by `record_approval_packet`: its path, and a line when the record was not made. Nothing
    /// here changes the unit's state, the worktree's files or a ref, and nothing approves.
    fn approval_packet(
        &mut self,
        s: &mut impl System,
        v: &Verdicts,
    ) -> Option<(String, Option<String>)> {
        let head = self.u["head"].as_str().filter(|h| hex40(h))?.to_owned();
        let path = self.home.join(format!("{head}.approval.md"));
        let shown = path.to_string_lossy().into_owned();
        // A packet this head already has, recorded with its own digest, stands.
        let kept = std::fs::read(&path).ok().map(|b| digest(&b));
        if kept.is_some() && kept.as_deref() == self.u["approval_packet_digest"].as_str() {
            return Some((shown, None));
        }
        // A call that began on an accepted unit went to the landing without taking the base: the
        // diff, the changed paths and the owed skips are read against it, so it is taken here.
        if !hex40(&self.base) && self.take_base(s).is_err() {
            return Some((
                shown,
                Some("approval packet not written: base unread".into()),
            ));
        }
        let text = self.packet_text(s, v, &head);
        let new = self.home.join(format!("{head}.approval.md.new"));
        if renamed(&new, &path, text.as_bytes()).is_err() {
            let _ = std::fs::remove_file(&new);
            return Some((shown, Some("approval packet not written".into())));
        }
        let action = actions::RecordApprovalPacket {
            digest: values::Sha256Hex(digest(text.as_bytes())),
            unit: Id::new(&self.key),
        };
        let rid = self.rid();
        let line = match self.apply_claiming(s, rid, "lead", &action) {
            Ok(_) => None,
            Err(f) => Some(format!("record_approval_packet: {}", f.code)),
        };
        Some((shown, line))
    }
    /// The text of the packet of `head` (R64), its six sections in their order. A step that fails
    /// leaves a line of its own in its section and never ends the others.
    fn packet_text(&mut self, s: &mut impl System, v: &Verdicts, head: &str) -> String {
        let (wt, base) = (self.wt.clone(), self.base.clone());
        let mut words = vec!["diff"];
        words.extend(DIFF_OPTIONS.into_iter().chain([base.as_str(), head]));
        let listed = review::git(s, &wt, &words);
        let names = listed.as_deref().unwrap_or_default();
        let paths: Vec<&str> = names.split_terminator('\0').collect();
        let matched = match &self.approval {
            Some(a) => {
                let outside = review::outside(&a.guarded, &paths);
                paths
                    .iter()
                    .filter(|p| !outside.contains(p))
                    .copied()
                    .collect()
            }
            None => vec![],
        };
        let review = v.of(head).or_else(|| v.newest()).cloned();
        let field = |r: &Value, k: &str| r[k].as_str().map_or("-".to_owned(), str::to_owned);
        let nothing = (String::new(), Value::Null);
        let (review_key, r) = review.clone().unwrap_or(nothing);
        let list = |items: &[&str]| match items.is_empty() {
            true => "none".to_owned(),
            false => items.join(", "),
        };
        let scoped = {
            let mut show = |commit: &str| match paths.contains(&"map.json") {
                true => review::git(s, &wt, &["show", &format!("{commit}:map.json")]).ok(),
                false => None,
            };
            let (before, after) = (show(&base), show(head));
            scoped_run_line(&paths, before.as_deref(), after.as_deref())
        };
        let mut out = String::from("# Approval packet\n\n## Summary\n\n");
        let native = self.u["intent"]["native_key"].as_str().unwrap_or("-");
        let pull = self.u["pull_request"]
            .as_u64()
            .map_or("-".to_owned(), |n| n.to_string());
        for (k, val) in [
            ("unit", self.key.clone()),
            ("intent", native.to_owned()),
            ("repository", self.repo.clone()),
            ("pull_request", pull),
            ("base", base.clone()),
            ("head", head.to_owned()),
            ("guarded patterns matched", list(&matched)),
            ("review", review_key.clone()),
            ("author_family", field(&r, "author_family")),
            ("verifier family", field(&r, "family")),
            (
                "round",
                r["round"]
                    .as_u64()
                    .map_or("-".to_owned(), |n| n.to_string()),
            ),
            ("verdict", field(&r, "verdict")),
        ] {
            out.push_str(&format!("- {k}: {val}\n"));
        }
        if let Some(line) = &scoped {
            out.push_str(&format!("- {line}\n"));
        }
        if let Err(f) = &listed {
            out.push_str(&format!("- error: changed paths unread ({})\n", f.code));
        }
        out.push_str("\n## Page\n\n");
        let u = self.u.clone();
        match render::page_text(s, self.store(), &self.key, &u, None) {
            Ok((page, _)) => {
                out.push_str(page.trim_end());
                let asked = u["verifier_questions"]
                    .as_str()
                    .filter(|q| !q.trim().is_empty());
                if let Some(q) = asked.filter(|_| !page.contains("## Verifier questions")) {
                    out.push_str(&format!("\n\n## Verifier questions\n\n{}", q.trim_end()));
                }
                out.push('\n');
            }
            Err(f) => out.push_str(&format!("error: page not rendered ({})\n", f.code)),
        }
        out.push_str("\n## Cited Specifications\n\n");
        out.push_str(&self.packet_specs(s, head));
        out.push_str("\n## Checks and Owed Skips\n\n");
        out.push_str(&self.packet_checks(s, head, &paths));
        out.push_str("\n## Verifier Report\n\n");
        let read = self.report(&review_key).map(std::fs::read);
        match read {
            Some(Ok(b)) => out.push_str(String::from_utf8_lossy(&b).trim_end()),
            Some(Err(_)) => out.push_str("error: the verifier report is unreadable"),
            None => out.push_str("error: no accepting review of this head"),
        }
        out.push_str("\n\n## Diff\n\n");
        let mut words = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color"];
        words.extend(["--no-renames", "--ignore-submodules=none", &base, head]);
        match review::git(s, &wt, &words) {
            Ok(d) => out.push_str(&cut_diff(&d, PACKET_DIFF_BYTES)),
            Err(f) => out.push_str(&format!("error: diff not read ({})\n", f.code)),
        }
        out
    }
    /// The exact text of each clause the page cites as `<path>#R<n>`, read from `head`.
    fn packet_specs(&mut self, s: &mut impl System, head: &str) -> String {
        let mut out = String::new();
        let entries = self.u["specs"].as_array().cloned().unwrap_or_default();
        for entry in entries.iter().filter_map(Value::as_str) {
            out.push_str(&format!("### {entry}\n\n"));
            let number = entry.split_once('#').map(|(p, a)| (p, a.strip_prefix('R')));
            let Some((file, Some(n))) = number.filter(|(_, n)| {
                n.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            }) else {
                out.push_str("error: not of the form <path>#R<n>\n\n");
                continue;
            };
            match review::git(s, &self.wt, &["show", &format!("{head}:{file}")]) {
                Err(f) => out.push_str(&format!(
                    "error: {file} unread at the head ({})\n\n",
                    f.code
                )),
                Ok(text) => match clause_text(&text, n) {
                    Some(c) => out.push_str(&format!("{c}\n\n")),
                    None => out.push_str(&format!("error: no clause R{n} in {file}\n\n")),
                },
            }
        }
        if entries.is_empty() {
            out.push_str("none\n");
        }
        out
    }
    /// The required check, the acceptance checks and the owed skips of the head, each skip row's command run
    /// in the worktree's sandbox within 300 seconds when the head's tree is clean (R64).
    fn packet_checks(&mut self, s: &mut impl System, head: &str, paths: &[&str]) -> String {
        // `accept_unit` is applied only after R17's gate passed on the head.
        let mut out =
            String::from("- required check: passed on the hosting service on this head\n");
        out.push_str("- acceptance checks (each passed before the verifier round):\n");
        let list = self.u["acceptance"].as_array().cloned().unwrap_or_default();
        for (i, c) in list.iter().enumerate() {
            let (kind, check) = (c["kind"].as_str().unwrap_or("-"), c["check"].as_str());
            out.push_str(&format!("  {}. [{kind}] {}\n", i + 1, check.unwrap_or("-")));
        }
        out.push_str("\n### Owed skips\n\n");
        let base = self.base.clone();
        let mut tables = vec![];
        for commit in [base.as_str(), head] {
            let text = review::git(s, &self.clone, &["show", &format!("{commit}:{SKIPS}")]);
            let none = review::git(s, &self.clone, &["ls-tree", commit, "--", SKIPS]);
            let table = match (text, none) {
                (_, Ok(l)) if l.is_empty() => vec![],
                (Ok(t), _) => match skip_rows(&t) {
                    Some(rows) => skip_hows(&t, rows),
                    None => {
                        out.push_str(&format!("error: {SKIPS} at {commit} is not of its form\n"));
                        vec![]
                    }
                },
                _ => {
                    out.push_str(&format!("error: {SKIPS} unread at {commit}\n"));
                    vec![]
                }
            };
            tables.push(table);
        }
        let owed = owed_skips(&tables[0], &tables[1], paths);
        if owed.is_empty() {
            out.push_str("none\n");
            return out;
        }
        let merge_base = review::git(s, &self.wt, &["merge-base", &base, head]);
        let merge_base = merge_base.map(|m| m.trim_end().to_owned()).unwrap_or(base);
        let clean = match self.tree(s) {
            Ok(t) => t.clean && t.head == head,
            Err(_) => false,
        };
        let mut ran = false;
        for (n, (row, hit)) in owed.iter().enumerate() {
            out.push_str(&format!(
                "- `{}` runs_on {}: covers {}; paths {}\n",
                row.id,
                row.runs_on,
                row.covers.join(", "),
                hit.join(", ")
            ));
            out.push_str(&format!("  - how: {}\n", row.how));
            if !clean {
                out.push_str("  - not run: the worktree is not clean at the head\n");
                continue;
            }
            let name = format!("{}-packet-{}.check.out", self.prefix, n + 1);
            let output = self.home.join(name).to_string_lossy().into_owned();
            let status = object::run_check(s, &self.wt, (&merge_base, head), &output, &row.how);
            ran = true;
            let result = match status {
                Err(f) => format!("not run ({})", f.code),
                Ok(None) => "not runnable here".to_owned(),
                Ok(Some(0)) => "passed (exit 0)".to_owned(),
                Ok(Some(c @ (124 | 137))) => format!("timed out (exit {c}, bound 300 seconds)"),
                Ok(Some(c)) => format!("failed (exit {c})"),
            };
            out.push_str(&format!("  - result: {result}\n"));
            let bytes = std::fs::read(&output).unwrap_or_default();
            let tail = tail_bytes(&bytes, 1000);
            if !tail.trim().is_empty() {
                out.push_str(&format!(
                    "  - output tail:\n\n```\n{}\n```\n",
                    tail.trim_end().replace("```", "'''")
                ));
            }
        }
        if ran && !matches!(self.tree(s), Ok(t) if t.clean && t.head == head) {
            out.push_str(
                "\nerror: the commands left the worktree changed; it is restored to the head\n",
            );
            let _ = review::git(s, &self.wt, &["reset", "--hard", "--quiet", head]);
            let _ = review::git(s, &self.wt, &["clean", "-fdq"]);
        }
        out
    }
    /// The answer (R25).
    fn answer(
        &mut self,
        s: &mut impl System,
        stopped: Option<(&str, &str)>,
        out: &Outcome,
    ) -> Result<(Value, u8), Failure> {
        self.reread(s)?;
        let v = match self.verdicts(s) {
            Ok(v) => v,
            Err(Halt::Fail(f)) => return Err(f),
            Err(Halt::Stop(..) | Halt::Said(..)) => {
                return Err(error("store_answer_unreadable", "reviews"));
            }
        };
        let one = |(k, r): &(String, Value)| json!({"key": k, "round": r["round"], "head": r["head"], "verdict": r["verdict"]});
        let u = &self.u;
        let merged = out
            .merged_commit
            .as_ref()
            .map_or(u["merged_commit"].clone(), |c| json!(c));
        let mut a = json!({"unit": self.key, "state": u["state"], "head": u["head"],
            "pull_request": u["pull_request"], "rounds": v.rounds(), "repairs": self.total_repairs(&v),
            "reviews": v.list.iter().map(one).collect::<Vec<_>>(), "updates": self.done.updates,
            "merged_commit": merged});
        if let Some(c) = &self.done.carried {
            a["carried"] = c.clone();
        }
        if !self.done.credentials.is_empty() {
            a["credentials"] = json!(self.done.credentials);
        }
        if let Some(c) = &out.cleanup {
            a["cleanup"] = c.clone();
        }
        if let Some((cause, detail)) = stopped {
            self.clear_last_refusal();
            (a["stop_cause"], a["stop_detail"]) = (json!(cause), json!(detail));
            return Ok((a, 3));
        }
        if let Some(code) = &out.refused {
            self.write_last_refusal(code, s.wall());
            a["refused"] = json!(code);
            if let Some(reply) = &out.detail {
                a["detail"] = json!(reply);
            }
            return Ok((a, 3));
        }
        if matches!(u["state"].as_str(), Some("merged" | "accepted" | "stopped")) {
            self.clear_last_refusal();
        }
        if u["state"] == "accepted" {
            let approve = u["class"] == "contract" || u["class"] == "effect";
            a["waits_for"] = json!(if approve { "approve" } else { "merge" });
        }
        // R64: the packet of a head that waits for the Lead's approval; the accept stands without it.
        if self.waits_for_approve()
            && let Some((path, line)) = self.approval_packet(s, &v)
        {
            a["approval_packet"] = json!(path);
            if let Some(line) = line {
                a["approval_packet_error"] = json!(line);
            }
        }
        Ok((a, 0))
    }
}

/// The most of the diff the approval packet keeps (R64).
const PACKET_DIFF_BYTES: usize = 200 * 1024;
/// One row of `ci/skips.json` with its command, for the packet (R64).
struct OwedRow {
    id: String,
    runs_on: String,
    covers: Vec<String>,
    how: String,
}
/// The rows of a valid text of `ci/skips.json` with the `how` each declares.
fn skip_hows(text: &str, rows: Vec<SkipRow>) -> Vec<OwedRow> {
    let table: Value = serde_json::from_str(text).unwrap_or_default();
    let hows = table["rows"].as_array().cloned().unwrap_or_default();
    let hows = hows
        .iter()
        .map(|r| r["how"].as_str().unwrap_or_default().to_owned());
    let rows = rows.into_iter().zip(hows);
    rows.map(|((id, runs_on, covers), how)| OwedRow {
        id,
        runs_on,
        covers,
        how,
    })
    .collect()
}
/// The rows owed at the head, each with the changed paths it covers (`specs/ap/check.md` R24): an id
/// counts when its `runs_on` is not `ci` in the table of the base or of the head, with the covers of
/// both, and its command is the head's when the head's row counts, else the base's.
fn owed_skips<'p>(
    at_base: &[OwedRow],
    at_head: &[OwedRow],
    paths: &[&'p str],
) -> Vec<(OwedRow, Vec<&'p str>)> {
    let mut ids: Vec<&str> = vec![];
    for r in at_head.iter().chain(at_base) {
        if !ids.contains(&r.id.as_str()) {
            ids.push(&r.id);
        }
    }
    let mut owed = vec![];
    for id in ids {
        let (b, h) = (
            at_base.iter().find(|r| r.id == id),
            at_head.iter().find(|r| r.id == id),
        );
        let counts = |r: Option<&OwedRow>| r.is_some_and(|r| r.runs_on != "ci");
        if !counts(b) && !counts(h) {
            continue;
        }
        let covers: Vec<String> = [b, h]
            .into_iter()
            .flatten()
            .flat_map(|r| r.covers.clone())
            .collect();
        let outside = review::outside(&covers, paths);
        let hit: Vec<&str> = paths
            .iter()
            .filter(|p| !outside.contains(p))
            .copied()
            .collect();
        if hit.is_empty() {
            continue;
        }
        let Some(row) = (if counts(h) { h } else { b }) else {
            continue;
        };
        owed.push((
            OwedRow {
                id: row.id.clone(),
                runs_on: row.runs_on.clone(),
                covers,
                how: row.how.clone(),
            },
            hit,
        ));
    }
    owed
}
/// The paragraph `- R<n>:` (or `- R<n> [`) of a text: its line and the lines after it up to an empty
/// line, a heading or the next item.
fn clause_text(text: &str, number: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let (colon, draft) = (format!("- R{number}:"), format!("- R{number} ["));
    let at = lines
        .iter()
        .position(|l| l.starts_with(&colon) || l.starts_with(&draft))?;
    let rest = lines[at + 1..]
        .iter()
        .take_while(|l| !(l.trim().is_empty() || l.starts_with("- ") || l.starts_with('#')));
    Some(
        std::iter::once(&lines[at])
            .chain(rest)
            .copied()
            .collect::<Vec<_>>()
            .join("\n"),
    )
}
/// A diff of at most `max` bytes: longer, it ends at the last whole line and says what it left out.
fn cut_diff(diff: &str, max: usize) -> String {
    if diff.len() <= max {
        return diff.to_owned();
    }
    let mut end = max;
    while !diff.is_char_boundary(end) {
        end -= 1;
    }
    let kept = diff[..end].rfind('\n').map_or("", |i| &diff[..=i]);
    let (bytes, lines) = (diff.len(), diff.lines().count());
    let shown = (kept.len(), kept.lines().count());
    format!(
        "{kept}\n[diff truncated: {} of {bytes} bytes and {} of {lines} lines shown]\n",
        shown.0, shown.1
    )
}
/// The policy's source at `commit` in the repository `dir` (R60): an absent file, or one that is not
/// one JSON object, reads as holding no member.
fn policy_at(s: &mut impl System, dir: &str, commit: &str) -> Result<Value, Failure> {
    let path = policy::POLICY_SOURCE;
    let listed = review::git(s, dir, &["ls-tree", commit, "--", path])?;
    if listed.trim().is_empty() {
        return Ok(json!({}));
    }
    let text = review::git(s, dir, &["show", &format!("{commit}:{path}")])?;
    let v = serde_json::from_str::<Value>(&text).ok();
    Ok(v.filter(Value::is_object).unwrap_or_else(|| json!({})))
}
/// The members of a unit's page whose text may cite an owner request or an eval run (R60).
const PAGE_TEXT: [&str; 8] = [
    "objective",
    "interface",
    "invariants",
    "not_built",
    "notes",
    "use",
    "report",
    "verifier_questions",
];
/// R60: when the diff from the merge base of `refs/remotes/origin/main` and `head` to `head` changes
/// a guarded model list of the policy's source, the unit's page cites a current, verified owner
/// request in the store (and a stored eval run for a qualification list), else the guard's refusal:
/// `model_list_requires_owner_request` or `qualification_requires_eval_run`, and `policy_diff_unread`
/// for a failed read of the clone.
fn model_lists_cited(
    s: &mut impl System,
    store: Option<&str>,
    u: &Value,
    head: &str,
) -> Result<(), Failure> {
    let Some(repository) = u["repository"].as_str() else {
        return Ok(());
    };
    let Ok(clone) = clone_of(s, repository) else {
        return Ok(());
    };
    let unread = |_| error("policy_diff_unread", "head");
    let main = "refs/remotes/origin/main";
    let base = review::git(s, &clone, &["merge-base", main, head]).map_err(unread)?;
    let base = base.trim().to_owned();
    let path = policy::POLICY_SOURCE;
    let words = [
        "diff",
        "--no-renames",
        "--name-only",
        "-z",
        &base,
        head,
        "--",
        path,
    ];
    let names = review::git(s, &clone, &words).map_err(unread)?;
    if !names.split('\0').any(|n| n == path) {
        return Ok(());
    }
    let before = policy_at(s, &clone, &base).map_err(unread)?;
    let after = policy_at(s, &clone, head).map_err(unread)?;
    let mut text = String::new();
    for member in PAGE_TEXT {
        if let Some(v) = u[member].as_str() {
            text.push_str(v);
            text.push('\n');
        }
    }
    if let Some(origin) = u["origin"]["native_key"].as_str() {
        text.push_str(origin);
    }
    let cited = policy::citations(&text);
    policy::guard(s, store, &before, &after, &cited, true).map(drop)
}
/// The arguments after `approve` or `reject`: none, or `--store <absolute path>` (R33).
fn store_argument(argv: &[OsString]) -> Result<Option<String>, Failure> {
    let words: Option<Vec<&str>> = argv.iter().map(|a| a.to_str()).collect();
    match words.as_deref() {
        Some([]) => Ok(None),
        Some(["--store", p]) if p.starts_with('/') => Ok(Some((*p).to_owned())),
        _ => Err(error("usage", "args")),
    }
}
/// `ap unit approve|reject [--store <path>] < request.json`: the answer, or the refusal on standard
/// error with `after` and `unit`, exit 2 (R33, R34).
pub fn decide_cli(op: &str, argv: &[OsString]) -> ExitCode {
    let mut after = None;
    let mut unit = None;
    let result = match store_argument(argv) {
        Ok(store) => object::request().and_then(|r| {
            unit = r["unit"].as_str().map(str::to_owned);
            decide(&mut Host, store.as_deref(), op, &r, &mut after)
        }),
        // The key form of `approve`, read beside the request form (R52).
        Err(_) if op == "approve" => approve_key_form(&mut Host, argv, &mut after, &mut unit),
        Err(f) => Err(f),
    };
    let (written, status) = match result {
        Ok(v) => (writeln!(std::io::stdout(), "{v}"), 0),
        Err(f) => {
            let code = store::code(&f);
            let v = json!({"error": {"code": code, "field": f.field, "detail": f.detail,
                "after": after, "unit": unit}});
            (crate::host::say_refusal(v), 2)
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}
/// `ap unit approve <key> --head <hex> --reason <text>` with `--store`, `--session` and `--agent` in any
/// order (R52): the request the words stand for, its `head` 7 to 40 lower-case hexadecimal digits,
/// decided as the request form is; no standard input is read. `unit` the key once the request is made.
pub fn approve_key_form(
    s: &mut impl System,
    argv: &[OsString],
    after: &mut Option<String>,
    unit: &mut Option<String>,
) -> Result<Value, Failure> {
    let form = super::key_arguments(argv, &["head", "reason"])?;
    let (Some(key), Some(head), Some(reason)) = (
        form.key.as_deref(),
        form.named.get("head"),
        form.named.get("reason"),
    ) else {
        return Err(error("usage", "args"));
    };
    let mut r = form.request(s)?;
    (r["unit"], r["head"], r["reason"]) = (json!(key), json!(head), json!(reason));
    *unit = Some(key.to_owned());
    decide_as(s, form.store.as_deref(), "approve", &r, after, true)
}
/// One `approve` or `reject` (R33 to R35): every check before the lock, the lock, the Lead read, the
/// applies. `after` is the suffix of the last action applied.
pub fn decide(
    s: &mut impl System,
    store: Option<&str>,
    op: &str,
    r: &Value,
    after: &mut Option<String>,
) -> Result<Value, Failure> {
    decide_as(s, store, op, r, after, false)
}
/// The session that holds the lease of the wave of the unit `u` (R63): the wave's `lead_session` when its
/// `lead_lease_until` is after the store's now. The wave is the one `wave_ref` names, else the waves of the
/// unit's intent (view `waves_of_intent`) with the unit's number `wave`; a unit with neither reads nothing.
/// None when no wave has a lease ahead: the caller keeps its check of the intent's Lead.
pub fn wave_lease_holder(
    s: &mut impl System,
    store: Option<&str>,
    u: &Value,
) -> Result<Option<String>, Failure> {
    let mut seen = store::Seen::default();
    let waves = if let Some(key) = u["wave_ref"]["native_key"].as_str() {
        let read = at(store::head_now_of::<objects::Wave>(s, store, key), "wave")?;
        read.map(|(_, w, now)| {
            seen.now = now;
            w
        })
        .into_iter()
        .collect()
    } else if let (Some(number), Some(intent)) =
        (u["wave"].as_u64(), u["intent"]["native_key"].as_str())
    {
        let args = json!({ "intent": intent });
        let rows = at(store::view_rows(s, store, "waves_of_intent", args), "wave")?;
        let mut waves = vec![];
        for row in rows {
            let key = row.get("Key").and_then(Value::as_str).unwrap_or_default();
            let n = row.get("Number").and_then(Value::as_str);
            if key.is_empty() || n.and_then(|n| n.parse::<u64>().ok()) != Some(number) {
                continue;
            }
            let read = at(store::head_now_of::<objects::Wave>(s, store, key), "wave")?;
            if let Some((_, w, now)) = read {
                seen.now = seen.now.or(now);
                waves.push(w);
            }
        }
        waves
    } else {
        vec![]
    };
    let now = seen.now.unwrap_or_else(|| {
        let since = s.wall().duration_since(std::time::UNIX_EPOCH);
        since.map_or(0, |d| d.as_secs())
    });
    let ahead = |w: &Value| -> Option<String> {
        let until = w["lead_lease_until"].as_str().and_then(crate::watch::epoch);
        let holder = w["lead_session"].as_str().filter(|h| !h.is_empty());
        holder
            .filter(|_| until.is_some_and(|t| t > now))
            .map(str::to_owned)
    };
    Ok(waves.iter().find_map(ahead))
}
/// A head of the key form of `approve` (R52): 7 to 40 lower-case hexadecimal digits.
fn head_prefix(h: &str) -> bool {
    (7..=40).contains(&h.len())
        && h.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
/// `decide`; with `prefix` (the key form of R52) the head may be a prefix, resolved from the unit read
/// after the lock.
fn decide_as(
    s: &mut impl System,
    store: Option<&str>,
    op: &str,
    r: &Value,
    after: &mut Option<String>,
    prefix: bool,
) -> Result<Value, Failure> {
    let approve = op == "approve";
    let members = match approve {
        true => "request_id agent session unit head reason",
        false => "request_id agent session unit reason",
    };
    if !r.is_object() {
        return Err(store::bad("stdin"));
    }
    store::only(r, members, "")?;
    let rid = store::shaped(r, "request_id", 44, "._-")?;
    let actor = Actor {
        agent: store::shaped(r, "agent", 64, "._:-")?,
        session: store::shaped(r, "session", 64, "._:-")?,
        role: "lead",
    };
    let key = r["unit"].as_str().filter(|k| key_form(k));
    let key = key.ok_or_else(|| store::bad("unit"))?;
    let limit = if approve { 600 } else { DETAIL };
    let reason = r["reason"].as_str().ok_or_else(|| store::bad("reason"))?;
    if reason.len() > limit {
        let detail = json!({"bytes": reason.len(), "limit": limit});
        return Err(fail("invalid_input", "reason", detail));
    }
    let head = r["head"]
        .as_str()
        .filter(|h| hex40(h) || (prefix && head_prefix(h)));
    if approve && head.is_none() {
        return Err(store::bad("head"));
    }
    // `reject` sends no role: the engine would give it the role of the environment.
    if !approve && object::lead_in_environment(s) {
        return Err(error("role_in_environment", "ONT_ROLE"));
    }
    // The policy by the reader of `specs/ap/work.md` R2: a file not of its form is refused before
    // the lock and before any call to the store; an absent one gives the defaults (R35).
    let policy = crate::work::policy(s)?.unwrap_or_default();
    let (directory, _) = units(&policy)?;
    let (_, _lock) = locked(&directory, key)?;
    let u = at(store::get_of::<objects::Unit>(s, store, key), "unit")?;
    let u = u.ok_or_else(|| error("unknown_unit", "unit"))?;
    let intent = u["intent"]["native_key"].as_str();
    let intent = intent.ok_or_else(|| error("no_intent", "unit"))?;
    // R63: the session that holds the lease of the unit's wave, when one is ahead, decides alone.
    let holder = wave_lease_holder(s, store, &u)?;
    if let Some(holder) = holder.as_deref()
        && holder != actor.session
    {
        return Err(fail("not_the_lead", "session", json!(holder)));
    }
    let read = at(
        store::head_of::<objects::Intent>(s, store, intent),
        "intent",
    )?;
    let (revision, i) = read.ok_or_else(|| error("unknown_intent", "intent"))?;
    if holder.is_none() && i["lead_session"].as_str() != Some(actor.session) {
        return Err(fail("not_the_lead", "session", i["lead_session"].clone()));
    }
    if approve {
        // A prefix names the unit's head when that head begins with it, else a head that is not the
        // unit's, for the store to judge in its own order (R52).
        let head = head.unwrap_or_default();
        let head = match u["head"].as_str() {
            _ if head.len() == 40 => head.to_owned(),
            Some(full) if hex40(full) && full.starts_with(head) => full.to_owned(),
            _ => format!("{head:0<40}"),
        };
        // R60: the guard of the policy's model lists, on the head the unit holds.
        if u["state"] == "accepted" && u["head"].as_str() == Some(head.as_str()) {
            model_lists_cited(s, store, &u, &head)?;
        }
        let action = actions::ApproveUnit {
            head: values::CommitOrDigest(head),
            reason: reason.to_owned(),
            unit: Id::new(key),
        };
        // The Lead's apply carries the intent's revision as `expected`.
        let call = work::Call {
            expected: vec![(u["intent"].clone(), revision)],
            ..actor.call(format!("{rid}-approve"))
        };
        let applied = at(store::apply_action(s, store, &call, &action), "approve")?;
        *after = Some("approve".into());
        let back = at(store::get_of::<objects::Unit>(s, store, key), "unit")?.unwrap_or_default();
        return Ok(
            json!({"unit": key, "outcome": applied.outcome, "state": back["state"],
            "approved_head": back["approved_head"]}),
        );
    }
    // No action clears an approval: an approved head is not rejected (R34).
    if u["approved_head"].is_string() && u["approved_head"] == u["head"] {
        return Err(fail("approved", "unit", u["head"].clone()));
    }
    let intent = match u["lane"] == "objective" {
        true => store::id_of(&u["intent"], actions::ReopenUnit::NAME)?,
        false => None,
    };
    let reopen = actions::ReopenUnit {
        cause: "rejected by the Lead".to_owned(),
        intent,
        unit: Id::new(key),
    };
    let reopened = store::apply_action(s, store, &actor.call(format!("{rid}-reopen")), &reopen);
    at(reopened, "reopen")?;
    *after = Some("reopen".into());
    let stop = actions::StopUnit {
        cause: "lead_rejected".to_owned(),
        detail: Some(reason.to_owned()),
        unit: Id::new(key),
    };
    let stopped = store::apply_action(s, store, &actor.call(format!("{rid}-stop")), &stop);
    let applied = at(stopped, "stop")?;
    *after = Some("stop".into());
    let mut posted = Value::Null;
    if let (Some(_), Some(head), Some(repo)) = (
        u["pull_request"].as_u64(),
        u["head"].as_str(),
        u["repository"].as_str(),
    ) {
        let target = json!({"repository": repo, "head": head});
        let sent = review::post(s, &target, "failure", "rejected by the Lead");
        posted = json!(if sent.is_ok() {
            "failure"
        } else {
            "not_posted"
        });
    }
    let back = at(store::get_of::<objects::Unit>(s, store, key), "unit")?.unwrap_or_default();
    Ok(
        json!({"unit": key, "outcome": applied.outcome, "state": back["state"],
        "lead_review": posted}),
    )
}

/// Summary for a post-merge audit defect finding (R48), keeping the report path intact within the
/// store's 600-byte limit.
fn audit_summary(key: &str, verdict: &str, report: &str, out: &str) -> String {
    let mut lines = report.split('\n').map(|l| l.trim_end_matches('\r'));
    let _ = (lines.next(), lines.next());
    let detail = lines
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(verdict);
    let prefix = format!("audit {verdict} of {key}: ");
    let suffix = format!(" ({out})");
    let budget = 600usize.saturating_sub(prefix.len() + suffix.len());
    let detail = if detail.len() > budget {
        if budget < 3 {
            String::new()
        } else {
            let mut end = budget - 3;
            while !detail.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}...", &detail[..end])
        }
    } else {
        detail.to_owned()
    };
    let mut summary = format!("{prefix}{detail}{suffix}");
    if summary.len() > 600 {
        let mut end = 600;
        while !summary.is_char_boundary(end) {
            end -= 1;
        }
        summary.truncate(end);
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::{PROTECTED_CONFIGS, PROTECTED_EXACT, PROTECTED_NAMES, PROTECTED_TREES, protected};
    use crate::host::{Answer, Reply, System};
    use serde_json::{Value, json};

    struct RoutingStore(&'static str);

    impl System for RoutingStore {
        fn call(&mut self, program: &str, args: &[String], input: &Value, _: u64) -> Answer {
            assert_eq!(program, "ont");
            assert_eq!(args, ["search", "--store", "/test/routing-store"]);
            let field = |v: Value| json!({"kind": "value", "value": v});
            let objects = match input["object_type"].as_str() {
                Some("finding") => {
                    assert_eq!(
                        input["where"]["all"],
                        json!([{"eq": ["detector", "ap-routing"]}])
                    );
                    vec![
                        json!({"id": {"native_key": "routing-bar-claude-opus-rust"}, "head": {"fields": {
                            "detector": field(json!("ap-routing")), "state": field(json!(self.0))
                        }}}),
                    ]
                }
                Some("run") => [("sonnet-account", 0.6), ("opus-account", 0.1)]
                    .map(|(account, used)| {
                        let limit = json!({"window": "five_hour", "utilization": used});
                        json!({"id": {"native_key": account}, "head": {"fields": {
                            "account": field(json!(account)),
                            "ended_at": field(json!("2026-01-01T00:00:00Z")),
                            "limit": field(json!(limit.to_string()))
                        }}})
                    })
                    .to_vec(),
                _ => panic!("unexpected query: {input}"),
            };
            let answer = json!({"status": "ok", "result": {"basis": {"qualified": true}, "objects": objects}});
            Ok(Reply {
                success: true,
                exit: Some(0),
                bytes: answer.to_string().into_bytes(),
                stdout: vec![],
            })
        }
    }

    // spec: specs/ap/unit-run.md#R4
    // spec: specs/ap/routing.md#R8
    #[test]
    fn implementer_quota_routing_skips_active_bars_for_the_units_kind() {
        let tiers = json!({"implementer": ["claude", "sonnet"], "verifier": ["claude", "sonnet"]});
        let policy = json!({
            "models": {"allowed": ["sonnet", "opus"], "never": []},
            "accounts": {"claude/sonnet": ["/sonnet-account"], "claude/opus": ["/opus-account"]},
            "routing": {"order": [["claude", "sonnet"], ["claude", "opus"]], "large_lines": 500,
                "map": {"default": {"small": tiers, "large": tiers}},
                "bar": {"rate": 0.25, "window_days": 7, "min_merged": 2}},
            "quota_routing": {"tiers": {"large": [
                {"runtime": "claude", "model": "sonnet", "effort": "high"},
                {"runtime": "claude", "model": "opus", "effort": "high"}
            ]}}
        });
        let mut unit = json!({"kind": "rust", "implementer": {"runtime": "claude", "model": "sonnet", "effort": "high"}});
        let select = |state, unit: &Value| {
            super::tier(unit, "implementer", "implementer", &policy)
                .unwrap()
                .live(
                    &mut RoutingStore(state),
                    &policy,
                    Some("/test/routing-store"),
                    "implementer",
                    super::text(unit, "kind"),
                    &[],
                )
                .unwrap()
        };
        assert_eq!(select("open", &unit)["model"], "sonnet");
        assert_eq!(select("planned", &unit)["account"], "/sonnet-account");
        // No bar: the static route keeps its turn while it has quota (40% left), `specs/ap/policy.md` R22.
        assert_eq!(select("closed", &unit)["model"], "sonnet");
        unit["kind"] = json!("python");
        assert_eq!(select("open", &unit)["model"], "sonnet");
        // A short static route (sonnet at 5%) moves to the candidate with the most quota.
        let short = |state, unit: &Value| {
            let mut p = policy.clone();
            p["quota_routing"]["min_remaining_percent"] = json!(50);
            super::tier(unit, "implementer", "implementer", &p)
                .unwrap()
                .live(
                    &mut RoutingStore(state),
                    &p,
                    Some("/test/routing-store"),
                    "implementer",
                    super::text(unit, "kind"),
                    &[],
                )
                .unwrap()
        };
        assert_eq!(short("closed", &unit)["model"], "opus");
    }

    // spec: specs/ap/unit-run.md#R11
    // spec: specs/ap/unit-run.md#R21
    // spec: specs/ap/routing.md#R8
    #[test]
    fn author_new_session_starts_fresh_on_agy_model_change_same_account() {
        let prev = json!({
            "runtime": "agy",
            "account": "/root/.agy-template-b",
            "model": "gemini-4-neon-high"
        });
        let switched_model = json!({
            "runtime": "agy",
            "account": "/root/.agy-template-b",
            "model": "gemini-4-neon-low"
        });
        let same = json!({
            "runtime": "agy",
            "account": "/root/.agy-template-b",
            "model": "gemini-4-neon-high"
        });
        let switched_account = json!({
            "runtime": "agy",
            "account": "/root/.agy-template",
            "model": "gemini-4-neon-high"
        });
        assert!(super::author_new_session(&prev, &switched_model).is_some());
        assert!(super::author_new_session(&prev, &switched_account).is_some());
        assert!(super::author_new_session(&prev, &same).is_none());
    }

    /// Every protected path of R36, and the neighbours that are not (`specs/ap/unit-run.md` R36).
    #[test]
    fn r36_the_protected_paths_are_pinned() {
        // The lists themselves, so that a path added or taken away fails here without this change.
        assert_eq!(PROTECTED_EXACT, ["check", "review.md"]);
        assert_eq!(
            PROTECTED_NAMES,
            [
                "clippy.toml",
                ".clippy.toml",
                "rustfmt.toml",
                ".rustfmt.toml",
                "rust-toolchain",
                "rust-toolchain.toml",
                "build.rs",
                "cargo.toml",
                "cargo.lock",
            ]
        );
        assert_eq!(PROTECTED_CONFIGS, [".cargo/config.toml", ".cargo/config"]);
        assert_eq!(
            PROTECTED_TREES,
            [
                "ci", ".github", "specs", "scripts", ".cargo", "deploy", "etc", "content",
                "github", "ontology", "engine", "host",
            ]
        );
        let held = [
            "host/etc/agent-platform/policy.json",
            "Host/scripts/install-etc.sh",
            "host",
            "content/SHA256SUMS",
            "Content/AGENTS.md",
            "content/skills/lead/SKILL.md",
            "github/apply",
            "github/ruleset-main.json",
            "ontology",
            "ontology/migrate",
            "ontology/json.py",
            "ontology/work.schema.json",
            "Ontology/README.md",
            "build.rs",
            "crates/ap/build.rs",
            "crates/x/Build.rs",
            "Cargo.toml",
            "crates/ap/Cargo.toml",
            "crates/x/CARGO.TOML",
            "Cargo.lock",
            "sub/Cargo.lock",
            "check",
            "REVIEW.md",
            "review.md",
            "rust-toolchain",
            "rust-toolchain.toml",
            "crates/x/rust-toolchain.toml",
            "sub/rust-toolchain",
            "ontology/rehearsal.sh",
            "ontology/notes.md",
            "clippy.toml",
            ".clippy.toml",
            "crates/x/clippy.toml",
            "rustfmt.toml",
            ".rustfmt.toml",
            "crates/x/.rustfmt.toml",
            "ci",
            "ci/x",
            "CI/x",
            ".github/workflows/rust.yml",
            ".GitHub/workflows/rust.yml",
            "specs/ap/unit.md",
            "scripts/",
            "scripts/install-ap.sh",
            ".cargo",
            ".cargo/config.toml",
            "crates/x/.cargo/config.toml",
            "crates/x/.cargo/config",
            "crates/x/.Cargo/Config.toml",
            "deploy",
            "deploy/ap-deliver.timer",
            "Deploy/x",
            "etc",
            "etc/agent-platform/policy.json",
        ];
        for path in held {
            assert!(protected(path), "{path}");
        }
        let free = [
            "checks/x",
            "docs/specs/x",
            "crates/ci/x",
            "crates/x/deploy/x",
            "src/etc/x",
            "REVIEW.md.bak",
            "crates/x/cargo/config.toml",
            "crates/x/.cargo/other.toml",
            "rust-toolchain.txt",
            "deployment/x",
            "etcetera",
            "contents/x",
            "github.md",
            "githubs/x",
            "ontologies/x",
            "hosts/x",
            "crates/x/host/x",
            "docs/content/x",
            "crates/ap/src/main.rs",
            "crates/x/build.rs.bak",
            "crates/x/cargo.lock.txt",
            "crates/x/mybuild.rs",
        ];
        for path in free {
            assert!(!protected(path), "{path}");
        }
    }

    // spec: specs/ap/unit-run.md#R21
    #[test]
    fn r21_format_failure_log_redacts_header_and_body_and_caps_utf8() {
        use super::{FAILURE_LOG_LIMIT, format_failure_log};
        let pat = format!("github_pat_{}", "a".repeat(30));
        let ghs = format!("ghs_{}", "b".repeat(36));
        let jwt = format!(
            "eyJ{}.eyJ{}.{}",
            "c".repeat(20),
            "d".repeat(20),
            "e".repeat(20)
        );
        let out = format_failure_log(
            &format!("rust {pat}"),
            "FAILURE",
            &format!("https://github.com/o/r/actions/runs/42?token={ghs}"),
            &format!("line1 {jwt}\nline2 ok\n"),
        );
        assert!(!out.contains(&pat), "{out}");
        assert!(!out.contains(&ghs), "{out}");
        assert!(!out.contains(&jwt), "{out}");
        assert!(out.contains("line2 ok"), "{out}");

        // Tail-trim on UTF-8 char boundary while preserving the redacted header.
        let body = format!("{}{}TAIL_MARK", "한글".repeat(12_000), "x".repeat(100));
        let capped = format_failure_log(
            "rust",
            "FAILURE",
            "https://github.com/o/r/actions/runs/42",
            &body,
        );
        assert!(capped.len() <= FAILURE_LOG_LIMIT, "len={}", capped.len());
        assert!(capped.starts_with(
            "Check: rust\nState: FAILURE\nRun: https://github.com/o/r/actions/runs/42\n\n"
        ));
        assert!(capped.ends_with("TAIL_MARK"));

        // Header alone exceeding 64 KiB is clamped on a UTF-8 char boundary.
        let big_name = "é".repeat(40_000);
        let header_capped = format_failure_log(
            &big_name,
            "FAILURE",
            "https://github.com/o/r/actions/runs/42",
            "ignored",
        );
        assert!(
            header_capped.len() <= FAILURE_LOG_LIMIT,
            "len={}",
            header_capped.len()
        );
        assert!(header_capped.starts_with("Check: "));
    }
    // spec: specs/ap/unit-run.md#R21
    #[test]
    fn r21_failure_log_path_and_url_helpers() {
        use super::{failure_log_path, is_github_actions_run_url};
        assert_eq!(
            failure_log_path("/var/lib/u/3.check-repair.md").as_deref(),
            Some("/var/lib/u/3.failure.log")
        );
        assert_eq!(failure_log_path("/var/lib/u/notnum.check-repair.md"), None);
        assert_eq!(failure_log_path("/var/lib/u/3.other.md"), None);
        assert!(is_github_actions_run_url(
            "https://github.com/o/r/actions/runs/123"
        ));
        assert!(is_github_actions_run_url(
            "https://github.com/o/r/actions/runs/abc"
        ));
        assert!(!is_github_actions_run_url("https://example.invalid/1"));
        assert!(!is_github_actions_run_url("none"));
    }
}
