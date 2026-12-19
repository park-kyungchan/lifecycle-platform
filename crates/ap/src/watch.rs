//! `ap watch` (`specs/ap/watch.md`): one pass of the detectors of R4 under the lock `pass.lock` of
//! the watch directory. Each detector reads its sources and yields signals, or is `unreadable`; per
//! signal the pass opens, sees again or reopens the finding of its key, and per detector that read
//! it closes each live finding of that detector it did not yield (`open_finding`,
//! `see_finding_again`, `reopen_finding`, `close_finding`, agent `ap-watch`). A finding whose
//! detector does not begin with `watch:` is never read for closing and never changed.
//! `ap watch --record-login` records the login reading the detector `login` compares with.
//! `ap watch --triage-records` matches the hits of the detector `transcripts` with the host's
//! credential values (R54, `record_scan::triage`).
pub mod accounts;
pub mod checks;
pub mod compliance;
pub mod credit_expiry;
pub mod detect;
pub mod drift;
pub mod login;
pub mod quota_feed;
pub mod record_scan;
pub mod runtimes;
pub mod sessions;
pub mod storage;

use crate::host::{Failure, Host, LIMIT, System, digest, fail, id, new_session_id};
use crate::run::stamp;
use crate::store::work::{Action, actions};
use crate::store::{self, Actor};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::File,
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    process::ExitCode,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The watch directory of the host (R1); a test passes its own.
pub const DIRECTORY: &str = "/var/lib/agent-platform/watch";
/// The detectors of R20's order, the first nine of a pass.
pub const DETECTORS: [&str; 9] = [
    "delivery", "login", "services", "host", "records", "accounts", "checks", "runtimes", "drift",
];
/// The detectors in the order of a pass (R4): those of `DETECTORS`, then `storage` (R52), then
/// `transcripts` (R50), then `compliance`, then `sessions`.
pub const PASS_ORDER: [&str; 13] = [
    DETECTORS[0],
    DETECTORS[1],
    DETECTORS[2],
    DETECTORS[3],
    DETECTORS[4],
    DETECTORS[5],
    DETECTORS[6],
    DETECTORS[7],
    DETECTORS[8],
    "storage",
    "transcripts",
    "compliance",
    "sessions",
];
/// Fixed CLI flags `ap run` invokes per runtime (R26).
pub struct RuntimeSpec {
    pub name: &'static str,
    pub flags: &'static [&'static str],
}
/// The runtime CLIs `runtimes` checks: the two `ap run` starts.
pub const RUNTIMES: [RuntimeSpec; 2] = [
    RuntimeSpec {
        name: "claude",
        flags: &[
            "--print",
            "--output-format",
            "--verbose",
            "--model",
            "--effort",
            "--permission-mode",
            "--permission-prompts",
            "--setting-sources",
            "--settings",
            "--disallowedTools",
            "--strict-mcp-config",
            "--mcp-config",
            "--disable-slash-commands",
            "--json-schema",
            "--resume",
            "--session-id",
        ],
    },
    RuntimeSpec {
        name: "agy",
        flags: &[
            "--print",
            "--output-format",
            "--model",
            "--dangerously-skip-permissions",
            "--print-timeout",
            "--conversation",
        ],
    },
];
/// A live finding is seen again when its `last_seen_at` is older than this (R4).
const SEEN_AFTER: u64 = 57 * 60;
/// The bounds of a summary and of an evidence (R9).
const SUMMARY: usize = 600;
const EVIDENCE: usize = 2_000;

/// One signal of a detector: its signature (unique within the detector), severity, summary (which
/// begins with the signature) and evidence.
#[derive(Debug, Clone)]
pub(crate) struct Signal {
    pub(crate) signature: String,
    pub(crate) severity: &'static str,
    pub(crate) summary: String,
    pub(crate) evidence: String,
}
impl Signal {
    pub(crate) fn new(
        signature: String,
        severity: &'static str,
        what: &str,
        evidence: String,
    ) -> Self {
        Signal {
            summary: format!("{signature}: {what}"),
            signature,
            severity,
            evidence,
        }
    }
}
/// What a detector that read its sources yields: its signals, the families its sources did not hold
/// (their findings are neither seen nor closed) and its member of `state.json` after the pass.
#[derive(Debug, Default)]
pub(crate) struct Read {
    pub(crate) signals: Vec<Signal>,
    pub(crate) unknown: Vec<String>,
    pub(crate) state: Option<Value>,
}
/// A detector's reading, or the cause its sources could not be read.
pub(crate) type Reading = Result<Read, String>;

/// The families of a detector (R5): the signature prefixes `specs/ap/watch.md` lists, with
/// `unreadable`.
pub fn families(detector: &str) -> Vec<String> {
    let fixed: &[&str] = match detector {
        "delivery" => &["stale", "end", "checkout", "pc", "pass"],
        "login" => &["no baseline"],
        "services" => &["failed", "timer"],
        "host" => &[
            "disk floor",
            "slice memory high",
            "apt",
            "old cli",
            "pc down",
            "pc flow port",
            "pc flow idle",
            "cpu over",
        ],
        "records" => &["backup stale", "backup copy stale", "pass"],
        "accounts" => &["sign-in", "limit", "unused"],
        "checks" => &[
            "main red",
            "dependabot",
            "settings",
            "token expiry",
            "trunk missing",
        ],
        "runtimes" => &["cli"],
        "drift" => &["drift", "drift pc ont", "drift cloud", "inventory"],
        "storage" => &["stage3"],
        "transcripts" => &["secret"],
        "compliance" => &compliance::FAMILIES,
        "sessions" => &sessions::FAMILIES,
        _ => &[],
    };
    let mut all: Vec<String> = fixed.iter().map(|f| (*f).to_owned()).collect();
    if detector == "login" {
        all.extend(login::PARTS.iter().map(|p| format!("login {p}")));
    }
    all.push("unreadable".to_owned());
    all
}
/// The family of a finding of `detector`: the longest family that is a prefix of its summary.
pub fn family(detector: &str, summary: &str) -> Option<String> {
    let all = families(detector).into_iter();
    all.filter(|f| summary.starts_with(f.as_str()))
        .max_by_key(String::len)
}
/// The native key of a signal's finding: `watch-<detector>-<16 hex of the SHA-256 of the signature>`.
pub fn key(detector: &str, signature: &str) -> String {
    format!("watch-{detector}-{}", &digest(signature.as_bytes())[..16])
}
/// The first `max` bytes of `t`, cut back to a character boundary.
pub(crate) fn cut(t: &str, max: usize) -> String {
    let mut end = t.len().min(max);
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    t[..end].to_owned()
}
/// Seconds since 1970 as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc(secs: u64) -> String {
    stamp(UNIX_EPOCH + Duration::from_secs(secs))
}
/// The seconds since 1970 of `YYYY-MM-DDTHH:MM:SSZ`; None for another form.
pub fn epoch(t: &str) -> Option<u64> {
    let b = t.as_bytes();
    let shape = b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        });
    if !shape {
        return None;
    }
    let n = |a: usize, z: usize| t[a..z].parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let secs = n(11, 13)? * 3_600 + n(14, 16)? * 60 + n(17, 19)?;
    let y = y - i64::from(m <= 2);
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let total = u64::try_from(days * 86_400 + secs).ok()?;
    (utc(total) == t).then_some(total)
}

/// What the arguments ask (R1, R2).
enum Mode {
    Pass,
    Record { totp: String, replace: bool },
    ReadSettings,
    FeedQuota,
    Triage,
}
/// No argument, `--read-settings` alone, `--feed-quota` alone, `--triage-records` alone, or
/// `--record-login --totp-file <absolute path> [--replace]` in any order, each once.
fn arguments(argv: &[OsString]) -> Option<Mode> {
    let words: Vec<&str> = argv.iter().map(|a| a.to_str()).collect::<Option<_>>()?;
    if words == ["--read-settings"] {
        return Some(Mode::ReadSettings);
    }
    if words == ["--feed-quota"] {
        return Some(Mode::FeedQuota);
    }
    if words == ["--triage-records"] {
        return Some(Mode::Triage);
    }
    let (mut record, mut totp, mut replace) = (false, None, false);
    let mut words = words.into_iter();
    while let Some(w) = words.next() {
        match w {
            "--record-login" if !record => record = true,
            "--replace" if !replace => replace = true,
            "--totp-file" if totp.is_none() => {
                totp = Some(words.next().filter(|p| p.starts_with('/'))?.to_owned())
            }
            _ => return None,
        }
    }
    match (record, totp) {
        (false, None) if !replace => Some(Mode::Pass),
        (true, Some(totp)) => Some(Mode::Record { totp, replace }),
        _ => None,
    }
}
pub(crate) fn refusal(code: &str, field: &str, detail: Value, exit: u8) -> (Value, u8) {
    (
        json!({"error": {"code": code, "field": field, "detail": detail}}),
        exit,
    )
}

/// The lock of a pass, let go by an explicit `LOCK_UN` before its descriptor closes (as `ap work`'s).
struct Held(File);
impl Drop for Held {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock);
    }
}
/// The watch directory made (mode 0700), then `name` (`pass.lock`, `settings.lock` or `quota.lock`)
/// taken without waiting: None when another caller holds it (R2).
fn lock(dir: &Path, name: &str) -> Result<Option<Held>, Failure> {
    let io = |what: &str| fail("io_error", "directory", json!(what));
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true).mode(0o700);
    dirs.create(dir)
        .map_err(|_| io("the watch directory cannot be made"))?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).mode(0o600);
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let file = options.open(dir.join(name)).map_err(|_| io("the lock"))?;
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(Held(file))),
        Err(e) if e == rustix::io::Errno::WOULDBLOCK => Ok(None),
        Err(_) => Err(io("the lock")),
    }
}
/// `bytes` written to `dir/name` by a rename of a temporary file of mode 0600.
fn replace_file(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = dir.join(format!(".{name}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, dir.join(name))
}
fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// One call (R1, R2): the answer and its exit. An answer with the member `error` belongs on standard
/// error.
pub fn execute(s: &mut impl System, dir: &Path, argv: &[OsString]) -> (Value, u8) {
    let Some(mode) = arguments(argv) else {
        return refusal("invalid_usage", "args", Value::Null, 2);
    };
    let (lock_name, busy_status) = match mode {
        // The triage takes no lock and writes nothing of the watch directory (R54).
        Mode::Triage => return record_scan::triage(s, dir, Path::new(record_scan::CREDENTIALS)),
        Mode::ReadSettings => ("settings.lock", "settings_busy"),
        Mode::FeedQuota => ("quota.lock", "quota_busy"),
        Mode::Pass | Mode::Record { .. } => ("pass.lock", "watch_busy"),
    };
    let held = match lock(dir, lock_name) {
        Ok(Some(held)) => held,
        Ok(None) => return (json!({"status": busy_status}), 0),
        Err(f) => return refusal(f.code, &f.field, f.detail, 3),
    };
    let answer = match mode {
        Mode::Pass => pass(s, dir),
        Mode::Record { totp, replace } => record(s, dir, &totp, replace),
        Mode::ReadSettings => read_settings(s, dir),
        Mode::FeedQuota => quota_feed::run(s),
        Mode::Triage => unreachable!("the triage is answered before the lock"),
    };
    drop(held);
    answer
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    let (value, exit) = execute(&mut Host, Path::new(DIRECTORY), argv);
    let written = match value.get("error") {
        Some(_) => writeln!(std::io::stderr(), "{value}"),
        None => writeln!(std::io::stdout(), "{value}"),
    };
    ExitCode::from(if written.is_ok() { exit } else { 4 })
}

fn answer_has_failed_repo(ans: &Value) -> bool {
    ans["repositories"]
        .as_array()
        .is_some_and(|repos| repos.iter().any(|entry| entry["result"] == "failed"))
}

/// Extract the previous good settings answer from an existing `settings.json` (if any).
fn prior_last_good(bytes: &[u8]) -> Value {
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(bytes) else {
        return Value::Null;
    };
    let valid_good = |v: &Value| {
        v.as_object().is_some_and(|m| {
            m.get("read_at")
                .and_then(Value::as_str)
                .and_then(epoch)
                .is_some()
                && m.get("answer")
                    .is_some_and(|a| a.is_object() && !answer_has_failed_repo(a))
        })
    };
    if let Some(lg) = obj.get("last_good").filter(|v| valid_good(v)) {
        return lg.clone();
    }
    if obj.get("cause").is_some_and(Value::is_null)
        && obj
            .get("read_at")
            .and_then(Value::as_str)
            .and_then(epoch)
            .is_some()
        && obj
            .get("answer")
            .is_some_and(|a| a.is_object() && !answer_has_failed_repo(a))
    {
        return json!({
            "read_at": obj["read_at"],
            "answer": obj["answer"],
        });
    }
    Value::Null
}

/// `--read-settings` (R1, R2, R25): run `github/apply --check` and write `settings.json`.
fn read_settings(s: &mut impl System, dir: &Path) -> (Value, u8) {
    let prior_bytes = s.read(&dir.join("settings.json").to_string_lossy()).ok();
    let reply = checks::run_settings_check(s);
    let read_at = stamp(s.wall());
    let (exit, cause, answer) = match reply {
        Ok(r) => {
            let code = r.exit.unwrap_or(if r.success { 0 } else { 1 });
            if code == 0 || code == 1 {
                match serde_json::from_slice::<Value>(&r.stdout)
                    .ok()
                    .filter(Value::is_object)
                {
                    Some(ans) if answer_has_failed_repo(&ans) => {
                        (json!(code), json!("failed"), ans)
                    }
                    Some(ans) => (json!(code), Value::Null, ans),
                    None => (json!(code), json!("not_json"), Value::Null),
                }
            } else {
                (json!(code), json!(format!("exit {code}")), Value::Null)
            }
        }
        Err(f) => {
            let cause = f.detail["cause"]
                .as_str()
                .filter(|c| {
                    matches!(
                        *c,
                        "timeout" | "spawn" | "output_too_large" | "output_read" | "stdin"
                    )
                })
                .unwrap_or("spawn");
            (Value::Null, json!(cause), Value::Null)
        }
    };
    let last_good = if cause.is_null() {
        json!({"read_at": read_at, "answer": answer})
    } else {
        prior_bytes.as_deref().map_or(Value::Null, prior_last_good)
    };
    let v = json!({
        "read_at": read_at,
        "exit": exit,
        "cause": cause,
        "answer": answer,
        "last_good": last_good,
    });
    match replace_file(dir, "settings.json", format!("{v}\n").as_bytes()) {
        Ok(()) => (v, 0),
        Err(_) => refusal("io_error", "settings.json", Value::Null, 1),
    }
}

/// `--record-login` (R2): `login.json` from the reading of now and the TOTP file's path.
fn record(s: &mut impl System, dir: &Path, totp: &str, replace: bool) -> (Value, u8) {
    let path = dir.join("login.json");
    if std::fs::symlink_metadata(&path).is_ok() && !replace {
        return refusal("login_recorded", "login.json", Value::Null, 2);
    }
    match detect::kind(s, totp) {
        Ok(Some(t)) if detect::regular(&t) => {}
        Ok(_) => return refusal("totp_file_absent", "totp_file", Value::Null, 2),
        Err(cause) => return refusal("login_unreadable", "totp_file", json!(cause), 3),
    }
    let parts = match login::reading(s, totp) {
        Ok(parts) => parts,
        Err(cause) => return refusal("login_unreadable", "login", json!(cause), 3),
    };
    let v = json!({"recorded_at": stamp(s.wall()), "totp_file": totp, "parts": parts});
    match replace_file(dir, "login.json", format!("{v}\n").as_bytes()) {
        Ok(()) => (v, 0),
        Err(_) => refusal("io_error", "login.json", Value::Null, 3),
    }
}

/// The actions and the answer of one pass.
struct Pass {
    session: String,
    prefix: String,
    count: u32,
    now: u64,
    at: String,
    opened: Vec<String>,
    seen: Vec<String>,
    reopened: Vec<String>,
    closed: Vec<String>,
    failed: Vec<Value>,
}
/// Which list an applied action joins.
#[derive(Clone, Copy)]
enum Done {
    Opened,
    Seen,
    Reopened,
    Closed,
}
/// The subject a signal's finding names (R32): the host `local` for a signal of the detector `host`, but the host
/// `pc` for `pc down` (R30); none for another detector.
fn subject(detector: &str, sig: &Signal) -> Option<Value> {
    if detector != "host" {
        return None;
    }
    let host = if sig.signature == "pc down"
        || sig.signature.starts_with("pc flow port")
        || sig.signature == "pc flow idle"
    {
        "pc"
    } else {
        "local"
    };
    store::subject_of("host", host).map(|s| s.to_value())
}
impl Pass {
    fn apply(
        &mut self,
        s: &mut impl System,
        action: &str,
        key: &str,
        p: Value,
        done: Option<Done>,
    ) -> bool {
        self.count += 1;
        let rid = format!("{}-{}", self.prefix, self.count);
        let actor = Actor {
            agent: "ap-watch",
            session: &self.session,
            role: "watch",
        };
        match store::unit_action(s, None, &actor, action, rid, p) {
            Ok(_) => {
                if let Some(d) = done {
                    match d {
                        Done::Opened => self.opened.push(key.to_owned()),
                        Done::Seen => self.seen.push(key.to_owned()),
                        Done::Reopened => self.reopened.push(key.to_owned()),
                        Done::Closed => self.closed.push(key.to_owned()),
                    }
                }
                true
            }
            Err(f) => {
                self.failed
                    .push(json!({"key": key, "code": store::code(&f)}));
                false
            }
        }
    }
    /// The actions of one detector (R4, R5): per signal by its finding's state, then the closes.
    fn act(&mut self, s: &mut impl System, d: &str, reading: &Reading, unreadable_count: u64) {
        let detector = format!("watch:{d}");
        let kind = match d {
            "login" | "transcripts" => "security",
            "drift" => "drift",
            _ => "incident",
        };
        let all = vec![json!({"eq": ["detector", detector]})];
        let found: BTreeMap<String, Value> = match store::search(s, None, "finding", all) {
            Ok(found) => found
                .into_iter()
                .filter(|(_, f)| f["detector"] == detector.as_str())
                .collect(),
            Err(f) => {
                let code = store::code(&f);
                return self.failed.push(json!({"key": detector, "code": code}));
            }
        };
        let own;
        let (signals, unknown) = match reading {
            Ok(r) => (&r.signals, Some(&r.unknown)),
            Err(cause) => {
                let what = format!("ap watch could not read the sources of the detector {d}");
                let severity = if unreadable_count >= 12 {
                    "urgent"
                } else {
                    "act"
                };
                own = vec![Signal::new(
                    "unreadable".into(),
                    severity,
                    &what,
                    cause.clone(),
                )];
                (&own, None)
            }
        };
        let mut yielded = BTreeSet::new();
        for sig in signals {
            let key = key(d, &sig.signature);
            yielded.insert(key.clone());
            let finding = id("finding", &key);
            let evidence = cut(&sig.evidence, EVIDENCE);
            let f = found.get(&key);
            match f.and_then(|f| f["state"].as_str()) {
                None => {
                    let mut p = json!({"finding": finding, "kind": kind, "detector": detector,
                        "summary": cut(&sig.summary, SUMMARY), "evidence": evidence,
                        "severity": sig.severity});
                    if let Some(subject) = subject(d, sig) {
                        p["subject"] = subject;
                    }
                    self.apply(s, actions::OpenFinding::NAME, &key, p, Some(Done::Opened));
                }
                Some("open" | "planned") => {
                    let f = f.unwrap_or(&Value::Null);
                    let differs = f["severity"] != sig.severity;
                    let last = f["last_seen_at"].as_str().and_then(epoch);
                    let old = last.is_none_or(|t| self.now.saturating_sub(t) > SEEN_AFTER);
                    if differs || old {
                        let mut p = json!({"finding": finding, "evidence": evidence});
                        if differs {
                            p["severity"] = json!(sig.severity);
                        }
                        if let Some(subject) = subject(d, sig) {
                            p["subject"] = subject;
                        }
                        self.apply(s, actions::SeeFindingAgain::NAME, &key, p, Some(Done::Seen));
                    }
                }
                Some("closed") => {
                    let stored = f.map(|f| f["severity"].clone()).unwrap_or(Value::Null);
                    let mut p = json!({"finding": finding.clone(), "evidence": evidence.clone()});
                    if let Some(subject) = subject(d, sig) {
                        p["subject"] = subject;
                    }
                    if self.apply(
                        s,
                        actions::ReopenFinding::NAME,
                        &key,
                        p,
                        Some(Done::Reopened),
                    ) && stored != sig.severity
                    {
                        // reopen_finding keeps the stored severity (R38): set the signal's in the same pass,
                        // keeping the key once in `reopened` (not in `seen`).
                        let mut p = json!({"finding": finding, "evidence": evidence,
                            "severity": sig.severity});
                        if let Some(subject) = subject(d, sig) {
                            p["subject"] = subject;
                        }
                        self.apply(s, actions::SeeFindingAgain::NAME, &key, p, None);
                    }
                }
                Some(_) => {}
            }
        }
        let Some(unknown) = unknown else {
            return;
        };
        for (key, f) in &found {
            let live = matches!(f["state"].as_str(), Some("open" | "planned"));
            let summary = f["summary"].as_str().unwrap_or_default();
            let known = family(d, summary).is_none_or(|fam| !unknown.contains(&fam));
            if live && known && !yielded.contains(key) {
                let reason = format!("not seen by ap watch {d} at {}", self.at);
                let p = json!({"finding": id("finding", key), "reason": reason});
                self.apply(s, "close_finding", key, p, Some(Done::Closed));
            }
        }
    }
}

/// The host's policy file as one JSON object, or None when absent.
fn read_policy(s: &impl System) -> Result<Option<Value>, String> {
    let Some(file) = s.policy_file() else {
        return Ok(None);
    };
    let Some(path) = file.to_str() else {
        let missing = std::fs::metadata(&file).is_err_and(|e| e.kind() == ErrorKind::NotFound);
        return if missing {
            Ok(None)
        } else {
            Err("policy path is not valid UTF-8".to_owned())
        };
    };
    let bytes = match s.read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("policy file cannot be read".to_owned()),
    };
    if bytes.len() as u64 > LIMIT {
        return Err("policy file is too large".to_owned());
    }
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| "policy file is not one JSON object".to_owned())
        .map(Some)
}

/// One pass (R3 to R9, R20 to R31).
fn pass(s: &mut impl System, dir: &Path) -> (Value, u8) {
    let wall = s.wall();
    let (now, at) = (seconds(wall), stamp(wall));
    let drawn = match new_session_id(s) {
        Ok(id) => id.replace('-', ""),
        Err(f) => return refusal(f.code, &f.field, f.detail, 3),
    };
    let prior: Option<Value> = std::fs::read(dir.join("state.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(Value::is_object);
    let member = |d: &str| {
        prior
            .as_ref()
            .and_then(|p| p.get(d))
            .filter(|v| v.is_object())
    };
    let policy = read_policy(s);
    let mut readings: Vec<(&str, Reading)> = vec![];
    // The busy share `host` read beside its reading (R12, R17).
    let mut busy: Option<i64> = None;
    let mut runs_cache: accounts::RunsCache = None;
    let mut pass_failed: Vec<Value> = vec![];
    for d in PASS_ORDER {
        let reading = match d {
            "delivery" => detect::delivery(s, now, member(d), &mut pass_failed),
            "login" => login::detect(s, dir),
            "services" => detect::services(s, now),
            "host" => {
                let (reading, share) = detect::host(s, now, member(d), &policy, &mut runs_cache);
                busy = share;
                reading
            }
            "records" => detect::records(s, now, member(d), &mut pass_failed),
            "accounts" => accounts::detect(s, now, &policy, &mut runs_cache),
            "checks" => checks::detect(s, dir, now, &policy),
            "runtimes" => runtimes::detect(s, member(d)),
            "drift" => drift::detect(s, &policy),
            "storage" => storage::detect(s, now, &policy),
            "compliance" => compliance::detect(s, now, &policy, &mut runs_cache),
            "sessions" => sessions::detect(s, now),
            _ => record_scan::detect(s, now, member(d)),
        };
        readings.push((d, reading));
    }
    let prior_unreadable = prior
        .as_ref()
        .and_then(|p| p.get("unreadable"))
        .and_then(Value::as_object);
    let counts: Vec<u64> = readings
        .iter()
        .map(|(d, reading)| {
            let prev = prior_unreadable
                .and_then(|u| u.get(*d))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if reading.is_err() {
                prev.saturating_add(1)
            } else {
                0
            }
        })
        .collect();
    // `transcripts` idle (R50 (e)): it read, its window holds no record, and the previous pass kept
    // no record and no unreadable count of it, so no finding of it can be live: no search, no
    // action and no entry of the answer.
    let empty = json!({});
    let idle: Vec<bool> = readings
        .iter()
        .map(|(d, reading)| {
            *d == "transcripts"
                && reading.as_ref().is_ok_and(|r| {
                    r.signals.is_empty() && r.state.as_ref().is_some_and(|m| m == &empty)
                })
                && member(d).is_none_or(|m| m == &empty)
                && prior_unreadable.and_then(|u| u.get(*d)).is_none()
        })
        .collect();
    let mut p = Pass {
        session: format!("ww-{}", &drawn[..16]),
        prefix: format!("ww-{}", &drawn[..16]),
        count: 0,
        now,
        at: at.clone(),
        opened: vec![],
        seen: vec![],
        reopened: vec![],
        closed: vec![],
        failed: pass_failed,
    };
    for (((d, reading), &count), &idle) in readings.iter().zip(&counts).zip(&idle) {
        if !idle {
            p.act(s, d, reading, count);
        }
    }
    let mut next = Map::new();
    let mut unreadable = Map::new();
    let mut detectors = Map::new();
    for (((d, reading), &count), &idle) in readings.iter().zip(&counts).zip(&idle) {
        let (state, signals, member) = match reading {
            Ok(r) => ("ok", r.signals.len(), r.state.as_ref()),
            Err(_) => ("unreadable", 1, member(d)),
        };
        if let Some(m) = member {
            next.insert((*d).to_owned(), m.clone());
        }
        if count > 0 {
            unreadable.insert((*d).to_owned(), json!(count));
        }
        let entry = match *d {
            "host" => json!({"state": state, "signals": signals, "busy": busy}),
            _ => json!({"state": state, "signals": signals}),
        };
        if !idle {
            detectors.insert((*d).to_owned(), entry);
        }
    }
    next.insert("unreadable".to_owned(), Value::Object(unreadable));
    let bytes = format!("{}\n", Value::Object(next));
    if replace_file(dir, "state.json", bytes.as_bytes()).is_err() {
        p.failed
            .push(json!({"key": "state.json", "code": "io_error"}));
    }
    let exit = u8::from(!p.failed.is_empty());
    let v = json!({"at": at, "detectors": detectors, "opened": p.opened, "seen": p.seen,
        "reopened": p.reopened, "closed": p.closed, "failed": p.failed});
    (v, exit)
}
