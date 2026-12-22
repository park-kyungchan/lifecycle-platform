//! `ap deliver`: one call brings the pair `ap` and content of this repository to the accepted tip
//! of `main` and leaves its record in the store (README "Delivery"). Every program it starts goes
//! through `System`; the lock is the only file it holds, `<state>` the only directory it writes,
//! except that a request with `checkouts` may fast-forward those checkouts and an install writes the
//! unit files of `deploy/` under `AP_UNIT_DIR` (`specs/ap/deliver.md` R48 to R51) and the two batch runners of `scripts/` under `AP_INSTALL_DIR` (R77 to R79). With the member `etc`
//! it also runs the installer of the operations repository's clone at its accepted tip (R53 to R57),
//! which alone writes the host's configuration files; an `etc` that names the delivered repository
//! itself runs `host/scripts/install-etc.sh` of its clone at the tip T (R71 to R74).
use crate::host::{Host, LIMIT, System, args, complete_id, digest, id, ont, refused};
use crate::review::{accepting, field, objects};
use crate::run::{stamp, write};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    os::unix::process::ExitStatusExt,
    path::{Component, Path},
    process::ExitCode,
    time::{Instant, SystemTime},
};

const MEMBERS: &str = "repository url state build_lock build_wait_seconds by reason past rollback engine etc checkouts pc pc_stage cloud ci_gate ci_override";
const DEFAULT_CI_REPO: &str = "park-kyungchan/lifecycle-platform";
const DEFAULT_CI_CHECK: &str = "rust";
const DEFAULT_CI_APP_ID: u64 = 15368;
const TARGET: &str = "/usr/local/bin/ap";
const ENGINE: &str = "/usr/local/bin/ont";
const MARKER: &str = "migrate.pending";
/// Atomic deploy-state marker tracking the 5-window rollout/recovery state machine under `<state>`.
const DEPLOY_STATE: &str = "deploy-state.json";
/// The last `etc.tip` a same-repository call recorded, under `<state>` (R72).
const ETC_TIP: &str = "etc.tip";
const SCHEMA: &str = "ontology/work.schema.json";
/// The paths a build of `ap` reads, one per line: the source key is made of their Git entries (R87).
const INPUTS: &str = "crates/ap/source-inputs";
/// The deploy state of this host's delivery (`deploy/deliver.json`, `state`), which names K (R88).
pub(crate) const HOST_STATE: &str = "/var/lib/agent-platform/deliver/deploy-state.json";
const MAIN: &str = "+refs/heads/main:refs/remotes/origin/main";
const CLIENT: [&str; 4] = ["action", "apply", "--client", "ap-deliver"];
const FREE_MIB: u64 = 10_240;
const KEPT_BYTES: usize = 65_536;
const KEPT_FILES: usize = 20;
const PC_PROBE_MS: u64 = 15_000;
const PC_PUSH_MS: u64 = 60_000;
const PC_PROBE_SCRIPT: &str = r#"p=$1; if [ ! -e "$p" ] && [ ! -L "$p" ]; then printf 'ABSENT\n'; exit 0; fi; if [ ! -f "$p" ] || [ -L "$p" ]; then printf 'NOT_REGULAR\n'; exit 0; fi; h=$(sha256sum -- "$p" 2>/dev/null | awk '{print $1}') || exit 1; v=$("$p" --version </dev/null 2>/dev/null | head -n 1) || v=; printf 'SHA256 %s\nVERSION %s\n' "$h" "$v""#;
const PC_INSTALL_SCRIPT: &str = r#"set -eu
bin=$1
want_sha=$2
want_commit=$3
dir=$(dirname -- "$bin")
mkdir -p -- "$dir" || { printf 'RESULT failed_restored mkdir_failed\n'; exit 1; }
if [ -L "$bin" ] || { [ -e "$bin" ] && [ ! -f "$bin" ]; }; then
  printf 'RESULT failed_restored target_not_regular\n'
  exit 1
fi
tmp="${bin}.new.$$"
trap 'rm -f -- "$tmp"' EXIT
umask 022
cat > "$tmp" || { printf 'RESULT failed_restored write_failed\n'; exit 1; }
chmod 0755 -- "$tmp" || { printf 'RESULT failed_restored chmod_failed\n'; exit 1; }
got_sha=$(sha256sum -- "$tmp" | awk '{print $1}')
if [ "$got_sha" != "$want_sha" ]; then
  printf 'RESULT failed_restored sha256_mismatch\n'
  exit 1
fi
backup=
old_sha=
if [ -f "$bin" ] && [ ! -L "$bin" ]; then
  old_sha=$(sha256sum -- "$bin" | awk '{print $1}')
  old_12=$(printf '%s' "$old_sha" | cut -c1-12)
  backup="${bin}.before-${old_12}"
  bk_tmp="${backup}.tmp.$$"
  if ! ( cp -p -- "$bin" "$bk_tmp" && chmod 0755 -- "$bk_tmp" && mv -f -- "$bk_tmp" "$backup" ); then
    rm -f -- "$bk_tmp"
    printf 'RESULT failed_restored backup_failed\n'
    exit 1
  fi
fi
if ! mv -f -- "$tmp" "$bin"; then
  printf 'RESULT failed_restored rename_failed %s\n' "$backup"
  exit 1
fi
after_sha=$(sha256sum -- "$bin" 2>/dev/null | awk '{print $1}' || true)
after_ver=$("$bin" --version </dev/null 2>/dev/null | head -n 1 || true)
ver_ok=0
set -f
set -- $after_ver
set +f
if [ "$#" -eq 3 ] && [ "$1" = "ont" ] && [ "$3" = "$want_commit" ]; then
  ver_ok=1
fi
if [ "$after_sha" = "$want_sha" ] && [ "$ver_ok" = 1 ]; then
  printf 'RESULT installed ok %s\n' "$backup"
  exit 0
fi
if [ -n "$backup" ] && [ -f "$backup" ]; then
  rb_tmp="${bin}.rb.$$"
  if cp -p -- "$backup" "$rb_tmp" && chmod 0755 -- "$rb_tmp" && mv -f -- "$rb_tmp" "$bin"; then
    rb_sha=$(sha256sum -- "$bin" 2>/dev/null | awk '{print $1}' || true)
    if [ "$rb_sha" = "$old_sha" ]; then
      printf 'RESULT failed_restored readback_failed %s\n' "$backup"
      exit 1
    fi
  fi
  rm -f -- "$rb_tmp"
  printf 'RESULT failed readback_restore_failed %s\n' "$backup"
  exit 1
fi
rm -f -- "$bin" 2>/dev/null || true
if [ ! -e "$bin" ]; then
  printf 'RESULT failed_restored readback_failed\n'
  exit 1
fi
printf 'RESULT failed readback_failed\n'
exit 1"#;

/// The optional `pc`, `pc_stage` or `cloud` member of a delivery request (`specs/ap/deliver.md` R60).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RemoteTarget {
    pub(crate) host: String,
    pub(crate) ssh: String,
    pub(crate) bin: String,
}

/// Parameters for one gated remote engine push (`specs/ap/deliver.md` R62, R63, R69).
pub(crate) struct RemotePush<'a> {
    pub(crate) target: &'a RemoteTarget,
    /// `"pc"` (for `pc` and `pc_stage`) or `"cloud"` — selects the unreachable/push_failed code
    /// prefix.
    pub(crate) label: &'a str,
    /// Store selector object (`{"store": ...}` or `{}`).
    pub(crate) store_req: &'a Value,
    pub(crate) env: &'a [(String, String)],
    pub(crate) scratch: &'a Path,
    pub(crate) by: &'a Value,
    pub(crate) reason: &'a Value,
    pub(crate) default_repo: &'a str,
    pub(crate) enforce_timer_limits: bool,
    /// When `Some(pin)`, refuse without pushing if local `ont` does not name `pin`.
    pub(crate) expected_pin: Option<&'a str>,
    /// When true, close any dead running attempts for `target.host` before pushing.
    pub(crate) close_dead_first: bool,
}

/// Parameters for one bounded `tailscale ssh` call through `System::launch` (R62, `watch.md` R33).
pub(crate) struct SshCall<'a> {
    pub env: &'a [(String, String)],
    pub cwd: &'a str,
    pub ssh: &'a str,
    pub cmd: &'a str,
    pub stdin: Option<&'a [u8]>,
    pub ms: u64,
    pub scratch: &'a Path,
}

/// A refusal: its code and its `detail`.
#[derive(Debug)]
struct No(&'static str, Value);
type Step<T> = Result<T, No>;
fn store_unreadable(store: Value) -> No {
    No("store_unreadable", json!({ "store": store }))
}

/// One call: the request, the paths it names and the installers' variables, and the record.
struct Call<'a> {
    r: &'a Value,
    state: String,
    clone: String,
    dir: String,
    backup: String,
    dst: String,
    bk: String,
    env: Vec<(String, String)>,
    rec: Value,
    /// `by` of the record and the attempt: the request's, or the timer's invocation.
    by: Value,
    /// The host lock; installers inherit it.
    lock: Option<File>,
    /// `AP_UNIT_DIR`: the host's directory of unit files (`specs/ap/deliver.md` R48).
    units: String,
    /// `content/SHA256SUMS` of each commit read so far: a commit's file never changes.
    sums: RefCell<HashMap<String, String>>,
    /// The engine installer's two directories, `ONT_INSTALL_BIN_DIR` and `ONT_INSTALL_STATE_DIR`, read
    /// with its own defaults on every call (R37).
    ont_dir: String,
    ont_state: String,
    /// With `etc`: the clone of the operations repository, `<state>/<etc name>` (R53); the
    /// repository's own clone when `etc` names the delivered repository (R71).
    etc: Option<String>,
    /// `etc` names the delivered repository itself (R71).
    etc_same: bool,
    /// With `pc`: the PC checks account target (R60).
    pc: Option<RemoteTarget>,
    /// With `pc_stage`: the PC stage account target (R60).
    pc_stage: Option<RemoteTarget>,
    /// With `cloud`: the cloud checks account target (R60).
    cloud: Option<RemoteTarget>,
    /// What the first installer that failed in the current attempt wrote, its last `KEPT_BYTES`
    /// bytes, standard output then standard error (R65).
    failed: Option<Vec<u8>>,
    /// The pair's installed commit and the `from` commit this run moved from, once step 4 ran (R76).
    pair_installed: Option<(String, Option<String>)>,
    /// The first-parent commits of `from..tip` walked in step 6 for the delivered repository (R76).
    step6_commits: Vec<String>,
    /// For each commit validated in step 6, its second parent and accepting packet review (R44).
    step6_reviews: HashMap<String, (String, Value)>,
    /// `base` and `to` of the scripts step (R77), set where the read found the pair at `to` after an
    /// install or a rollback, or at T on `current`.
    scripts_at: Option<(String, String)>,
    /// `AP_INSTALL_LOCK`, the lock of `scripts/install-ap.sh` (R77).
    install_lock: String,
    /// `AP_LIB_DIR`, the install directory for `scripts/backup-store.sh` and `archive/` bundle.
    lib_dir: String,
    /// True once `archive_scripts` has run in this call (before `units()` on install/rollback).
    archive_scripts_ran: bool,
    /// Validated single-use `owner_word` id for `ci_override` (E-1: attached ONLY to `deliver_pair` `TARGET`).
    ci_override_word: Option<Value>,
    /// Pre-build lock/coalescing wait seconds measured in `room()`; `None` if unreached.
    deliver_wait_seconds: Option<i64>,
    /// Wall-clock timestamp captured at `start()` of the active install attempt.
    attempt_start_wall: Option<SystemTime>,
    /// Seconds spent compiling/installing target artifacts; `None` if unreached.
    build_seconds: Option<i64>,
}
/// What one installer did: its exit (128 plus the signal for a signal), its code, and for the
/// content/backup installers the backup path and SHA-256 they printed.
struct Ran {
    exit: Option<i32>,
    code: Value,
    tarball: Option<String>,
    backup_path: Option<String>,
    backup_sha256: Option<String>,
}

fn hex40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}
fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}
/// 1 to 128 of `[A-Za-z0-9._:-]`, the first alphanumeric (`engine/specs/ont/schema-plan.md` R13).
fn valid_accepted_by(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key.as_bytes()[0].is_ascii_alphanumeric()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}
fn valid_pc_host(s: &str) -> bool {
    (1..=59).contains(&s.len())
        && s != "local"
        && matches!(s.as_bytes()[0], b'a'..=b'z' | b'0'..=b'9')
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}
/// `apcheck@<node>` where `<node>` is 1..=128 `[A-Za-z0-9.-]` starting with alphanumeric (R60).
pub(crate) fn valid_pc_ssh(s: &str) -> bool {
    let Some(node) = s.strip_prefix("apcheck@") else {
        return false;
    };
    (1..=128).contains(&node.len())
        && node.as_bytes()[0].is_ascii_alphanumeric()
        && node
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}
/// The SSH form of a delivery target (R60): `apcheck@<node>` as `valid_pc_ssh` says, or
/// `apstage@<node>` (the PC stage account) with the same `<node>`; any other user is refused.
fn valid_remote_ssh(s: &str) -> bool {
    valid_pc_ssh(s)
        || s.strip_prefix("apstage@")
            .is_some_and(|node| valid_pc_ssh(&format!("apcheck@{node}")))
}
/// Absolute path, 2..=400 printable ASCII bytes without space, NUL or `..` components (R60).
pub(crate) fn valid_pc_bin(s: &str) -> bool {
    s.starts_with('/')
        && (2..=400).contains(&s.len())
        && s.bytes().all(|b| (0x21..=0x7e).contains(&b))
        && !Path::new(s).components().any(|c| c == Component::ParentDir)
}
fn check_remote(v: Option<&Value>, member: &str) -> Result<(), String> {
    let Some(v) = v else {
        return Ok(());
    };
    let o = v.as_object().ok_or_else(|| member.to_owned())?;
    for k in o.keys() {
        if !["host", "ssh", "bin"].contains(&k.as_str()) {
            return Err(format!("{member}.{k}"));
        }
    }
    if !o
        .get("host")
        .and_then(Value::as_str)
        .is_some_and(valid_pc_host)
    {
        return Err(format!("{member}.host"));
    }
    if !o
        .get("ssh")
        .and_then(Value::as_str)
        .is_some_and(valid_remote_ssh)
    {
        return Err(format!("{member}.ssh"));
    }
    if !o
        .get("bin")
        .and_then(Value::as_str)
        .is_some_and(valid_pc_bin)
    {
        return Err(format!("{member}.bin"));
    }
    Ok(())
}
fn absolute(p: &str) -> bool {
    let path = Path::new(p);
    path.is_absolute() && !p.contains('\0') && !path.components().any(|c| c == Component::ParentDir)
}
/// The member `checkouts`: 1 to 20 distinct absolute paths with no `.` or `..` component, no control
/// character and no trailing `/`.
fn checkouts(v: &Value) -> bool {
    let path = |p: &Value| {
        p.as_str().is_some_and(|p| {
            p.len() <= 4096
                && p.starts_with('/')
                && !p.ends_with('/')
                && !p.chars().any(char::is_control)
                && !p.split('/').any(|part| part == "." || part == "..")
        })
    };
    v.as_array().is_some_and(|a| {
        let distinct: HashSet<&str> = a.iter().filter_map(Value::as_str).collect();
        (1..=20).contains(&a.len()) && a.iter().all(path) && distinct.len() == a.len()
    })
}
/// Strict check-run name character set for `ci_gate.required_check` (`^[A-Za-z0-9._-]{1,100}$`, E-9).
fn valid_ci_check_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
/// Safe native key characters for `ci_override` (`owner_word` native key).
fn valid_ci_override_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 512
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}
/// Effective CI-gate policy `(required_check, app_id)` for a delivery request (E-2).
fn effective_ci_policy(r: &Value) -> Option<(String, u64)> {
    if r["repository"]
        .as_str()
        .is_some_and(|repo| repo.eq_ignore_ascii_case(DEFAULT_CI_REPO))
    {
        return Some((DEFAULT_CI_CHECK.to_owned(), DEFAULT_CI_APP_ID));
    }
    let g = r.get("ci_gate")?.as_object()?;
    let check_name = g.get("required_check")?.as_str()?;
    let app_id = g.get("app_id")?.as_u64()?;
    if valid_ci_check_name(check_name) && app_id > 0 {
        Some((check_name.to_owned(), app_id))
    } else {
        None
    }
}
/// The member that makes the request unusable, if one does.
fn check(r: &Value) -> Result<(), String> {
    let o = r.as_object().ok_or("stdin")?;
    if let Some(k) = o.keys().find(|k| !MEMBERS.split(' ').any(|m| m == *k)) {
        return Err(k.clone());
    }
    let text = |k: &str, max: usize| r[k].as_str().filter(|v| !v.is_empty() && v.len() <= max);
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    fn named_by(v: &Value, part: impl Fn(&str) -> bool) -> Option<(&str, &str)> {
        let name = v.as_str().filter(|v| !v.is_empty() && v.len() <= 200);
        name.and_then(|v| v.split_once('/')).filter(|(o, n)| {
            part(o)
                && part(n)
                && ![".", "..", "target", "last.json", ETC_TIP, DEPLOY_STATE].contains(n)
        })
    }
    let url_of = |v: &Value| {
        let u = v.as_str().filter(|v| !v.is_empty() && v.len() <= 4096);
        u.is_some_and(|u| !u.starts_with('-') && !u.chars().any(char::is_control))
    };
    let named = named_by(&r["repository"], part).is_some();
    let url = url_of(&r["url"]);
    // The clone lies beside the marker in `<state>`.
    let own = named_by(&r["repository"], part).map_or("", |(_, n)| n);
    // The member `engine` is read no more (R14): any object is accepted and ignored.
    let engine = r.get("engine").is_none_or(Value::is_object);
    // The operations repository's clone lies beside the repository's and the marker (R53); an `etc`
    // whose `owner/name` is the request's own is the delivered repository itself (R71).
    let etc = r.get("etc").is_none_or(|e| {
        let members = e.as_object().is_some_and(|o| o.len() == 2);
        let name = named_by(&e["repository"], part).map(|(_, n)| n);
        let same = e["repository"].as_str().is_some() && e["repository"] == r["repository"];
        let free = |n: &str| same || (n != own && n != MARKER);
        members && url_of(&e["url"]) && name.is_some_and(free)
    });
    let is_default_ci_repo = r["repository"]
        .as_str()
        .is_some_and(|repo| repo.eq_ignore_ascii_case(DEFAULT_CI_REPO));
    let ci_gate_ok = r.get("ci_gate").is_none_or(|g| {
        let Some(obj) = g.as_object() else {
            return false;
        };
        if obj.len() != 2 {
            return false;
        }
        let Some(check_name) = obj.get("required_check").and_then(Value::as_str) else {
            return false;
        };
        let Some(app_id) = obj.get("app_id").and_then(Value::as_u64) else {
            return false;
        };
        if !valid_ci_check_name(check_name) || app_id == 0 {
            return false;
        }
        // E-2: refuse explicit weakening of default repo policy.
        !is_default_ci_repo || (check_name == DEFAULT_CI_CHECK && app_id == DEFAULT_CI_APP_ID)
    });
    // Three forms: a Lead's install, a Lead's rollback (no `past`), the timer's (none of the five).
    let lead = ["by", "reason", "past", "rollback", "ci_override"]
        .iter()
        .any(|k| o.contains_key(*k));
    let ci_override_ok = r.get("ci_override").is_none_or(|v| {
        !o.contains_key("rollback")
            && v.as_str().is_some_and(valid_ci_override_key)
            && effective_ci_policy(r).is_some()
    });
    let checks = [
        ("repository", named),
        ("url", url),
        ("state", text("state", 4096).is_some_and(absolute)),
        ("build_lock", text("build_lock", 4096).is_some_and(absolute)),
        (
            "build_wait_seconds",
            r.get("build_wait_seconds")
                .is_none_or(|v| v.as_u64().is_some_and(|n| n <= 900)),
        ),
        ("rollback", r.get("rollback").is_none_or(|v| *v == true)),
        // Validate `ci_gate` and `ci_override` before Lead fields so E-5 always reports
        // `field: "ci_override"` on unconfigured repos even without `by`/`reason`.
        ("ci_gate", ci_gate_ok),
        ("ci_override", ci_override_ok),
        ("by", !lead || text("by", 200).is_some()),
        ("reason", !lead || text("reason", 400).is_some()),
        (
            "past",
            r.get("past").is_none_or(|p| {
                !o.contains_key("rollback")
                    && p.as_array().is_some_and(|a| {
                        a.len() <= 50 && a.iter().all(|c| c.as_str().is_some_and(hex40))
                    })
            }),
        ),
        ("repository", own != MARKER),
        ("engine", engine),
        ("etc", etc),
        ("checkouts", r.get("checkouts").is_none_or(checkouts)),
    ];
    match checks.iter().find(|(_, ok)| !ok) {
        Some((k, _)) => Err((*k).to_owned()),
        None => {
            check_remote(r.get("pc"), "pc")?;
            check_remote(r.get("pc_stage"), "pc_stage")?;
            check_remote(r.get("cloud"), "cloud")?;
            // The targets' `host` values differ pairwise; the later member names the clash.
            let host = |m: &str| r.get(m).and_then(|t| t["host"].as_str());
            let members = ["pc", "pc_stage", "cloud"];
            for (i, later) in members.iter().enumerate() {
                if let Some(h) = host(later)
                    && members[..i].iter().any(|m| host(m) == Some(h))
                {
                    return Err(format!("{later}.host"));
                }
            }
            Ok(())
        }
    }
}
/// A variable of the installers, as they read it: unset or empty takes the default.
fn var(env: &[(String, String)], key: &str, default: &str) -> String {
    let v = env
        .iter()
        .find(|(k, _)| k == key)
        .map_or("", |(_, v)| v.as_str());
    let v = if v.is_empty() { default } else { v };
    let trimmed = v.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".into()
    } else {
        trimmed.into()
    }
}
/// The host deliver lock (`/run/lock/ap-deliver.lock`, or `AP_DELIVER_LOCK`), taken without
/// waiting; `None` when another caller holds it or it cannot be opened (`specs/ap/deliver.md` R62).
pub(crate) fn take_deliver_lock(env: &[(String, String)]) -> Option<File> {
    take(&var(env, "AP_DELIVER_LOCK", "/run/lock/ap-deliver.lock"))
}
/// The host lock, taken without waiting; None when another holds it or it cannot be opened.
fn take(path: &str) -> Option<File> {
    // A child another thread forked while the previous holder's descriptor was open holds that lock's open file
    // description until its exec; a spawn finishes under the launch lock, so none is in flight here.
    let _quiet = crate::host::LAUNCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .ok()?;
    rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive).ok()?;
    Some(f)
}
/// The stdout of a program that exited 0.
fn run(s: &mut impl System, program: &str, argv: Vec<String>, ms: u64) -> Option<String> {
    let reply = s
        .call(program, &argv, &Value::Null, ms)
        .ok()
        .filter(|r| r.success)?;
    String::from_utf8(reply.stdout).ok()
}
/// `git -C <clone>` for a file's bytes: the stdout of a call that exited 0, as it is.
fn git_bytes(s: &mut impl System, c: &Call, words: &[&str]) -> Option<Vec<u8>> {
    let mut argv = args(&["-C", &c.clone]);
    argv.extend(args(words));
    let reply = s.call("git", &argv, &Value::Null, 60_000).ok()?;
    reply.success.then_some(reply.stdout)
}
/// `git -C <clone>`; a fetch may take ten minutes, anything else one.
fn git(s: &mut impl System, c: &Call, words: &[&str]) -> Option<String> {
    git_at(s, &c.clone, words)
}
fn git_at(s: &mut impl System, clone: &str, words: &[&str]) -> Option<String> {
    let mut argv = args(&["-C", clone]);
    argv.extend(args(words));
    let ms = if words[0] == "fetch" { 600_000 } else { 60_000 };
    run(s, "git", argv, ms)
}
/// `git checkout` of a clone at a commit it judged (R47): the only checkout of the command.
fn checkout(s: &mut impl System, clone: &str, commit: &str) -> bool {
    git_at(
        s,
        clone,
        &["checkout", "--quiet", "--force", "--detach", commit],
    )
    .is_some()
}
/// The strings of an array member (`past`).
fn strs(v: &Value) -> Vec<&str> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}
/// A string property of an object of a search's answer, empty when absent.
fn prop(o: &Value, k: &str) -> String {
    field(o, k).as_str().unwrap_or_default().to_owned()
}
/// The native key of an `install` object's `host` reference, if present.
fn host_key(o: &Value) -> Option<&str> {
    field(o, "host")["native_key"].as_str()
}
/// Whether an `install` object belongs to the local VPS (`host` is `local` or absent for legacy records, R61).
fn is_local_host(o: &Value) -> bool {
    matches!(host_key(o), None | Some("local"))
}
/// Whether an `install` object belongs to the named non-local host (R61).
fn is_host(o: &Value, host: &str) -> bool {
    host_key(o) == Some(host)
}
/// What the first line of `ap --version` names (R87): the commit of the tree it was built from, or the
/// source key delivery gave the build.
pub(crate) fn named(version: &str) -> Option<String> {
    let words: Vec<&str> = version.lines().next()?.split_whitespace().collect();
    let known = words.len() == 3 && words[0] == "ap" && (hex40(words[2]) || hex64(words[2]));
    known.then(|| words[2].to_owned())
}
/// K, the commit delivery brought the host to (R88): the commit the file names, else the one the deploy
/// state holds: its target once `committed`, and its `from` in every other state.
pub(crate) fn delivered(name: &str, state: impl FnOnce() -> Option<Vec<u8>>) -> Option<String> {
    if hex40(name) {
        return Some(name.to_owned());
    }
    let state: Value = serde_json::from_slice(&state()?).ok()?;
    let at = match state["state"] == "committed" {
        true => "target_commit",
        false => "from_commit",
    };
    let commit = state[at].as_str().filter(|k| hex40(k))?;
    Some(commit.to_owned())
}
/// What `ap --version` of the installed file names.
fn version(s: &mut impl System, c: &Call) -> Option<String> {
    let out = run(s, &format!("{}/ap", c.dir), args(&["--version"]), 10_000)?;
    named(&out)
}
/// The source key of `commit` (R87): the SHA-256 of the lines `git ls-tree` prints for the paths its own
/// list names. A commit without the list has none, and its build names the commit.
fn source_key(s: &mut impl System, c: &Call, commit: &str) -> Option<String> {
    let inputs = git(s, c, &["show", &format!("{commit}:{INPUTS}")])?;
    let mut words = vec!["ls-tree", commit, "--"];
    words.extend(inputs.lines());
    git(s, c, &words).map(|entries| digest(entries.as_bytes()))
}
/// Whether the installed file is the `ap` of `commit`: it names the commit, or the commit's source key.
fn file_at(s: &mut impl System, c: &Call, file: &Option<String>, commit: &str) -> bool {
    file.as_deref().is_some_and(|name| {
        name == commit || (hex64(name) && source_key(s, c, commit).as_deref() == Some(name))
    })
}
/// `content/SHA256SUMS` of `commit`, read from the clone; a failed read is read again next time.
fn manifest(s: &mut impl System, c: &Call, commit: &str) -> Option<String> {
    if let Some(m) = c.sums.borrow().get(commit) {
        return Some(m.clone());
    }
    let m = git(s, c, &["show", &format!("{commit}:content/SHA256SUMS")])?;
    c.sums.borrow_mut().insert(commit.into(), m.clone());
    Some(m)
}
/// Whether `digest_of(path)` is the digest of every line of the manifest of `commit` (at least one).
fn passes<S: System>(
    s: &mut S,
    c: &Call,
    commit: &str,
    digest_of: impl Fn(&S, &str) -> Option<String>,
) -> bool {
    let Some(sums) = manifest(s, c, commit) else {
        return false;
    };
    let mut lines = sums.lines().filter(|l| !l.is_empty()).peekable();
    lines.peek().is_some()
        && lines.all(|l| match (l.get(..64), l.get(64..66), l.get(66..)) {
            (Some(hash), Some("  " | " *"), Some(path)) => {
                digest_of(s, path).as_deref() == Some(hash)
            }
            _ => false,
        })
}
/// Whether the content tree passes `content/SHA256SUMS` of `commit`, read from the clone.
fn tree_at(s: &mut impl System, c: &Call, commit: &str) -> bool {
    let dst = c.dst.clone();
    passes(s, c, commit, |s, p| {
        s.read(&format!("{dst}/{p}")).ok().map(|b| digest(&b))
    })
}
/// The regular files of a tar archive (GNU, ustar or pax names) and their digests; None when it
/// cannot be read to its end. The archive is read, never extracted.
fn members(b: &[u8]) -> Option<HashMap<String, String>> {
    let (mut out, mut at, mut long) = (HashMap::new(), 0, None);
    let text =
        |b: &[u8]| String::from_utf8_lossy(b.split(|x| *x == 0).next().unwrap_or(b)).into_owned();
    while let Some(h) = b.get(at..at + 512) {
        if h.iter().all(|x| *x == 0) {
            return Some(out);
        }
        let size = usize::from_str_radix(text(&h[124..136]).trim(), 8).ok()?;
        let data = b.get(at + 512..at + 512 + size)?;
        let name = long
            .take()
            .unwrap_or_else(|| match (&h[257..263], text(&h[345..500])) {
                (b"ustar\0", p) if !p.is_empty() => format!("{p}/{}", text(&h[..100])),
                _ => text(&h[..100]),
            });
        match h[156] {
            b'L' => long = Some(text(data)),
            b'x' => {
                long = text(data)
                    .lines()
                    .find_map(|l| Some(l.split_once(" path=")?.1.to_owned()))
            }
            b'0' | 0 => drop(out.insert(name.trim_start_matches("./").to_owned(), digest(data))),
            _ => {}
        }
        at += 512 + size.div_ceil(512) * 512;
    }
    None
}
/// The content handle of an attempt from `from` (README "Delivery"): a tarball that holds the tree
/// of `from`, by the check the tree is read with, and that the installer takes back (`takes_back`).
/// The tarball `given` (printed by the installer in
/// this call, or recorded) when it passes; with none given, the oldest tarball of the content backup
/// directory stamped not older than `since` that passes. A tarball that does not pass never is one.
fn content_handle(
    s: &mut impl System,
    c: &Call,
    from: &str,
    given: Option<String>,
    since: Option<&str>,
) -> Option<String> {
    let candidates = match (given, since) {
        (Some(t), _) => vec![t],
        (None, Some(since)) => tarballs(&c.bk, since),
        (None, None) => vec![],
    };
    candidates.into_iter().find(|t| {
        let files = s.read(t).ok().and_then(|b| members(&b));
        files.is_some_and(|f| passes(s, c, from, |_, p| f.get(p).cloned())) && takes_back(s, c, t)
    })
}
/// Whether the content installer of the clone, the script a rollback would call, takes the tarball
/// back: `install-content.sh rollback-check` reads nothing of the target and writes nothing. A script
/// that does not know the verb answers exit 2, so the tarball is no handle.
fn takes_back(s: &mut impl System, c: &Call, tarball: &str) -> bool {
    let script = format!("{}/scripts/install-content.sh", c.clone);
    let argv = args(&[&script, "rollback-check", tarball]);
    s.call("bash", &argv, &Value::Null, 60_000)
        .is_ok_and(|r| r.success)
}
/// Whether the pair is at `commit`: the file is the one of `commit` and the tree passes its manifest. A
/// pair can be at several commits at once, so every read names the one commit it asks about.
fn pair_at(s: &mut impl System, c: &Call, file: &Option<String>, commit: &str) -> bool {
    file_at(s, c, file, commit) && tree_at(s, c, commit)
}
/// The commit delivery brought the pair to (R88), when the pair is still at it.
fn pair_commit(s: &mut impl System, c: &Call, file: &Option<String>) -> Option<String> {
    let state = format!("{}/{DEPLOY_STATE}", c.state);
    let commit = delivered(file.as_deref()?, || s.read(&state).ok())?;
    pair_at(s, c, file, &commit).then_some(commit)
}
/// A rollback has no staging: once the pair is at `to`, the deploy state names it as delivered (R88).
fn rolled_back(c: &Call, install: &str, from: &str, to: &str) -> Step<()> {
    let ds = json!({"schema": 1, "install_id": install, "state": "committed", "from_commit": from,
        "target_commit": to});
    write_deploy_state(&c.state, &ds)
        .map_err(|_| No("deploy_state_write_failed", json!({"stage": "rollback"})))
}
/// The store's code of an answer that did not apply.
fn store_code(v: &Value) -> Value {
    let failed = strs(&v["failed"]);
    if !failed.is_empty() {
        json!(failed.join(" "))
    } else if v["result"]["outcome"] == "already_applied" {
        json!("already_applied")
    } else {
        v["code"].clone()
    }
}
/// One action of the client and agent `ap-deliver`; only the answer `applied` is Ok.
fn apply_req(
    s: &mut impl System,
    r: &Value,
    action: &str,
    request: String,
    p: Value,
) -> Step<Value> {
    let body = json!({"action_type": action, "request_id": request, "agent": "ap-deliver", "role": "deliver", "parameters": p});
    let answer = ont(s, r, &CLIENT, &body).ok();
    let v: Value = answer
        .and_then(|reply| serde_json::from_slice(&reply.bytes).ok())
        .ok_or_else(|| store_unreadable(Value::Null))?;
    if v["status"] == "ok" && v["result"]["outcome"] == "applied" {
        return Ok(v);
    }
    match refused(&v) || v["result"]["outcome"] == "already_applied" {
        true => Err(No("store_refused", json!({"store": store_code(&v)}))),
        false => Err(store_unreadable(store_code(&v))),
    }
}
fn apply(s: &mut impl System, c: &Call, action: &str, request: String, p: Value) -> Step<Value> {
    apply_req(s, c.r, action, request, p)
}
fn search_req(
    s: &mut impl System,
    r: &Value,
    kind: &str,
    filter: &[(&str, Value)],
) -> Step<(Vec<Value>, Value)> {
    let all = filter.iter().map(|(k, v)| json!({"eq": [k, v]})).collect();
    objects(s, r, kind, all).map_err(|_| store_unreadable(Value::Null))
}
fn search(
    s: &mut impl System,
    c: &Call,
    kind: &str,
    filter: &[(&str, Value)],
) -> Step<(Vec<Value>, Value)> {
    search_req(s, c.r, kind, filter)
}
/// `ok` or `failed`: the index run of the installed files.
fn index(s: &mut impl System, c: &Call) -> &'static str {
    let reply = ont(
        s,
        c.r,
        &["index", "--source", "installed_binaries"],
        &Value::Null,
    )
    .ok();
    let v = reply
        .filter(|r| r.success)
        .and_then(|r| serde_json::from_slice::<Value>(&r.stdout).ok());
    let ok = v.is_some_and(|v| {
        v["status"] == "ok"
            && v["result"]["sources"]
                .as_array()
                .is_some_and(|a| a.iter().all(|x| x["status"] == "ok"))
    });
    if ok { "ok" } else { "failed" }
}
/// The kept copy of the file whose digest is `sha`, as `install-ap.sh` names it.
fn kept(c: &Call, sha: &str) -> String {
    format!(
        "{}/ap.before-{}",
        c.backup,
        sha.get(..7).unwrap_or_default()
    )
}
/// The tarballs `agents-before-<YYYYmmddTHHMMSSZ>-<pid>.tar` of the content backup directory stamped
/// not older than `since` (UTC, RFC 3339), oldest first.
fn tarballs(dir: &str, since: &str) -> Vec<String> {
    let since: String = since.chars().filter(|c| *c != '-' && *c != ':').collect();
    let names = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut stamped: Vec<(String, String)> = names
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            let stamp = n.strip_prefix("agents-before-")?.strip_suffix(".tar")?;
            let stamp = stamp.split('-').next()?.to_owned();
            (stamp.len() == 16 && stamp >= since).then_some((stamp, n))
        })
        .collect();
    stamped.sort();
    stamped
        .into_iter()
        .map(|(_, n)| format!("{dir}/{n}"))
        .collect()
}
/// The file handle of an attempt: the kept copy named by `from_sha256`, only when its whole digest
/// is `from_sha256`.
fn kept_copy(s: &impl System, c: &Call, sha: &str) -> Option<String> {
    let copy = kept(c, sha);
    let same = s
        .read(&copy)
        .is_ok_and(|b| !sha.is_empty() && digest(&b) == sha);
    same.then_some(copy)
}
/// Removes the members that are null: the store takes an absent parameter, not a null one.
fn drop_nulls(p: &mut Value) {
    if let Some(o) = p.as_object_mut() {
        o.retain(|_, v| !v.is_null());
    }
}
/// The request id of an attempt: `ap.<commit>.<attempt>`, `ap.<commit>.rb<attempt>` for a rollback.
fn request_id(kind: &str, commit: &str, attempt: &Value) -> String {
    let rb = if kind == "rollback" { "rb" } else { "" };
    format!("ap.{commit}.{rb}{attempt}")
}
/// The first installer code of an attempt's rows.
fn first_code(ran: &[Ran]) -> Value {
    let code = ran.iter().map(|r| r.code.clone()).find(|c| !c.is_null());
    code.unwrap_or(Value::Null)
}
/// Where the pair is after a read decided `outcome` (not `installed`): `from`, or `neither`.
fn left_at<'a>(outcome: &str, from: &'a str) -> &'a str {
    if outcome == "failed" { "neither" } else { from }
}
type Handles = (Option<String>, Option<String>);
/// The command's rollback of a forward attempt to `from` with the attempt's handles: the file when it
/// is not at `from`, then the tree when it is not at `from`; then the read. `file` is the last read.
fn restore(
    s: &mut impl System,
    c: &mut Call,
    file: Option<String>,
    from: &str,
    handles: &Handles,
    ran: &mut Vec<Ran>,
) -> (&'static str, Option<String>) {
    if let Some(copy) = &handles.0
        && !file_at(s, c, &file, from)
    {
        ran.push(installer(s, c, "ap-rollback", &["rollback", copy]));
    }
    if let Some(t) = &handles.1
        && !tree_at(s, c, from)
    {
        ran.push(installer(s, c, "content-rollback", &["rollback", t]));
    }
    let file = version(s, c);
    let at = pair_at(s, c, &file, from);
    (if at { "failed_restored" } else { "failed" }, file)
}
fn elapsed_secs(now: Instant, start: Instant) -> Option<i64> {
    i64::try_from(now.saturating_duration_since(start).as_secs()).ok()
}
fn elapsed_wall_secs(now: SystemTime, start: SystemTime) -> Option<i64> {
    let dur = now.duration_since(start).ok()?;
    i64::try_from(dur.as_secs()).ok()
}
fn duration_since_rfc3339(now: SystemTime, started_at: &str) -> Option<i64> {
    let start_ep = crate::run::parse_rfc3339(started_at)?;
    let now_ep = now.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    if now_ep < start_ep {
        return None;
    }
    i64::try_from(now_ep.saturating_sub(start_ep)).ok()
}
/// `close_install` of one attempt with its handles (absent members dropped), and the record's members
/// of the attempt. The record's `end` is the outcome, or `unrecorded` when the store did not apply it.
fn close(s: &mut impl System, c: &mut Call, request: &str, mut p: Value, h: Handles) {
    (p["rollback_binary"], p["rollback_content"]) = (json!(h.0), json!(h.1));
    if let Some(dur) = c
        .attempt_start_wall
        .and_then(|st| elapsed_wall_secs(s.wall(), st))
    {
        p["duration_seconds"] = json!(dur);
    }
    if let Some(wait) = c.deliver_wait_seconds {
        p["deliver_wait_seconds"] = json!(wait);
    }
    if let Some(build) = c.build_seconds {
        p["build_seconds"] = json!(build);
    }
    c.attempt_start_wall = None;
    c.build_seconds = None;
    for k in [
        "install",
        "outcome",
        "to",
        "code",
        "rollback_binary",
        "rollback_content",
    ] {
        c.rec[k] = p[k].clone();
    }
    drop_nulls(&mut p);
    let closed = apply(s, c, "close_install", format!("{request}.close"), p).is_ok();
    let end = if closed {
        c.rec["outcome"].clone()
    } else {
        json!("unrecorded")
    };
    c.rec["end"] = end;
}
/// Step 2: the running attempt of a dead call, closed by a read of the pair; a forward attempt at
/// neither of its commits is repaired. `Ok(true)`: the call ends here (`failed` or `unrecorded`).
fn dead(s: &mut impl System, c: &mut Call, a: &Value) -> Step<bool> {
    let f = |k: &str| prop(a, k);
    let (commit, from, kind) = (f("commit"), f("from"), f("kind"));
    let request = match a["id"]["native_key"].as_str().filter(|k| !k.is_empty()) {
        Some(key) => key.to_owned(),
        None => request_id(&kind, &commit, field(a, "attempt")),
    };
    let running = || No("attempt_running", json!({"install": a["id"]}));
    let file = version(s, c);
    let at = [&from, &commit]
        .into_iter()
        .find(|k| pair_at(s, c, &file, k))
        .cloned();
    let mut p = json!({"install": a["id"], "to": at});
    match at {
        Some(v) if v == from => {
            (p["outcome"], p["code"]) = (json!("not_started"), json!("dead_call"))
        }
        Some(_) => {
            // The handle's `rollback-check` runs from the clone's tree, at the commit read (R47).
            if !checkout(s, &c.clone, &commit) {
                return Err(running());
            }
            if kind == "rollback" {
                rolled_back(c, &request, &from, &commit)?;
            }
            p["outcome"] = json!("installed");
            (p["rollback_binary"], p["rollback_content"]) = (
                json!(kept_copy(s, c, &f("from_sha256"))),
                json!(content_handle(s, c, &from, None, Some(&f("started_at")))),
            );
            drop_nulls(&mut p);
        }
        None => {
            // A dead rollback, or a clone with no manifest of either commit, is not repaired.
            let none = |s: &mut _, x: &str| manifest(s, c, x).is_none();
            if kind != "forward" || none(s, &commit) || none(s, &from) {
                return Err(running());
            }
            // The repair runs the scripts of the attempt's commit, which step 6 accepted (R47).
            if !checkout(s, &c.clone, &commit) {
                return Err(running());
            }
            return Ok(repair(s, c, a, &request));
        }
    }
    if let Some(dur) = duration_since_rfc3339(s.wall(), &f("started_at")) {
        p["duration_seconds"] = json!(dur);
    }
    drop_nulls(&mut p);
    apply(s, c, "close_install", format!("{request}.close"), p.clone()).map_err(|_| running())?;
    c.rec["closed"] = json!({"install": a["id"], "outcome": p["outcome"]});
    Ok(false)
}
/// The repair of a dead forward attempt at neither of its commits: its installers again for the part
/// not at its commit (only when the clone's `origin/main` is that commit), the read, else the
/// command's rollback with the attempt's handles. True when the call ends here.
fn repair(s: &mut impl System, c: &mut Call, a: &Value, request: &str) -> bool {
    let f = |k: &str| prop(a, k);
    let (commit, from) = (f("commit"), f("from"));
    let origin = git(
        s,
        c,
        &["rev-parse", "--verify", "refs/remotes/origin/main^{commit}"],
    );
    let mut ran = vec![];
    if origin.as_deref().map(str::trim) == Some(commit.as_str()) {
        let t_build = s.now();
        let mut built = false;
        let file = version(s, c);
        if !file_at(s, c, &file, &commit) {
            built = true;
            ran.push(installer(s, c, "ap", &["install", &commit]));
        }
        if ran.iter().all(|r| r.exit == Some(0)) && !tree_at(s, c, &commit) {
            built = true;
            ran.push(installer(s, c, "content", &["install", &commit]));
        }
        if built {
            c.build_seconds = elapsed_secs(s.now(), t_build);
        }
    }
    c.attempt_start_wall = crate::run::parse_rfc3339(&f("started_at"))
        .map(|ep| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(ep));
    // A tarball the repair made of a half-swapped tree does not hold the tree of `from`.
    let tarball = content_handle(s, c, &from, None, Some(&f("started_at")));
    let h = (kept_copy(s, c, &f("from_sha256")), tarball);
    let file = version(s, c);
    let (outcome, to) = if pair_at(s, c, &file, &commit) {
        ("installed", commit.as_str())
    } else {
        let (outcome, file) = restore(s, c, file, &from, &h, &mut ran);
        let at = outcome == "failed" && pair_at(s, c, &file, &commit);
        (
            outcome,
            if at {
                commit.as_str()
            } else {
                left_at(outcome, &from)
            },
        )
    };
    let p = json!({"install": a["id"], "outcome": outcome, "to": to, "code": first_code(&ran)});
    close(s, c, request, p, h);
    (c.rec["closed"], c.rec["attempt"], c.rec["from"]) = (
        json!({"install": a["id"], "outcome": outcome}),
        field(a, "attempt").clone(),
        json!(from),
    );
    c.rec["index"] = json!({"before": null, "after": index(s, c)});
    let ends = c.rec["end"] != "installed" && c.rec["end"] != "failed_restored";
    if !ends {
        for k in [
            "install",
            "attempt",
            "from",
            "outcome",
            "to",
            "code",
            "rollback_binary",
            "rollback_content",
            "end",
        ] {
            c.rec[k] = record()[k].clone();
        }
    }
    ends
}
/// The chain of a clone: its first-parent commits after `from` up to `tip`, the commits of `past`
/// stepped over, the refusal's code.
struct Chain<'a> {
    clone: &'a str,
    repository: &'a str,
    past: Vec<&'a str>,
    code: &'static str,
}
/// The head of a tip, its accepting review, the accepting reviews oldest first, and the repository the
/// tip's review names, which the attempt names (R25, R27).
type Accepted = (String, Value, Vec<Value>, String);
/// Step 6: the head of the tip, its accepting review, and the accepting reviews oldest first. A review
/// stored under an old name of the regroup accepts a commit of the new one (`specs/ap/unit.md` R55).
fn accepted(
    s: &mut impl System,
    c: &Call,
    w: &Chain,
    from: &str,
    tip: &str,
    walked: Option<&mut Vec<String>>,
    validated: Option<&mut HashMap<String, (String, Value)>>,
) -> Step<Accepted> {
    let (past, repository) = (&w.past, w.repository);
    let range = format!("{from}..{tip}");
    let lines = git_at(
        s,
        w.clone,
        &["rev-list", "--first-parent", "--parents", &range],
    );
    let lines = lines.unwrap_or_default();
    let mut chain: Vec<Vec<&str>> = lines.lines().map(|l| l.split(' ').collect()).collect();
    chain.reverse();
    let no = |commit: &str, why: &str| No(w.code, json!({"commit": commit, "why": why}));
    if chain.first().and_then(|l| l.get(1)) != Some(&from)
        || chain.last().map(|l| l[0]) != Some(tip)
    {
        return Err(no(from, "not_on_chain"));
    }
    if let Some(p) = past.iter().find(|p| !chain.iter().any(|l| l[0] == **p)) {
        return Err(No("past_not_on_chain", json!({ "commit": p })));
    }
    if let Some(out) = walked {
        out.clear();
        out.extend(chain.iter().map(|l| l[0].to_owned()));
    }
    let mut validated = validated;
    if let Some(map) = validated.as_deref_mut() {
        map.clear();
    }
    let (mut reviews, mut last) = (vec![], (String::new(), Value::Null, String::new()));
    for l in &chain {
        let commit = l[0];
        if commit != tip && past.contains(&commit) {
            continue;
        }
        if l.len() != 3 {
            return Err(no(commit, "not_a_merge"));
        }
        let kind = crate::accept::tree(s, w.clone, commit);
        match kind {
            crate::accept::Tree::SecondParent | crate::accept::Tree::MachineMerge => {}
            crate::accept::Tree::NotAMerge => return Err(no(commit, "not_a_merge")),
            crate::accept::Tree::Differs | crate::accept::Tree::Unreadable => {
                return Err(no(commit, "tree_differs"));
            }
        }
        let found =
            accepting(s, c.r, repository, l[2], None).map_err(|_| store_unreadable(Value::Null))?;
        let closed = |o: &&Value| prop(o, "closed_at");
        let review = found
            .iter()
            .max_by_key(closed)
            .ok_or_else(|| no(commit, "no_accepting_review"))?;
        if commit == tip {
            let report = field(review, "report")
                .as_str()
                .and_then(|p| s.read(p).ok());
            let report = report.ok_or_else(|| no(commit, "report_missing"))?;
            if field(review, "report_sha256").as_str() != Some(digest(&report).as_str()) {
                return Err(no(commit, "report_differs"));
            }
        }
        if kind == crate::accept::Tree::MachineMerge && !checked_merge(s, c, repository, commit)? {
            return Err(no(commit, "no_checked_merge"));
        }
        reviews.push(review["id"].clone());
        if let Some(map) = validated.as_deref_mut() {
            map.insert(commit.to_owned(), (l[2].to_owned(), review.clone()));
        }
        let named = field(review, "repository").as_str().unwrap_or(repository);
        last = (l[2].to_owned(), review["id"].clone(), named.to_owned());
    }
    Ok((last.0, last.1, reviews, last.2))
}
/// Whether the store holds a `merge` closed `landed` with `merged_commit == commit`,
/// `check_conclusion == "success"`, and `repository` naming the same repository (`specs/ap/deliver.md` R75).
fn checked_merge(s: &mut impl System, c: &Call, repository: &str, commit: &str) -> Step<bool> {
    let (found, _) = search(
        s,
        c,
        "merge",
        &[
            ("outcome", json!("landed")),
            ("merged_commit", json!(commit)),
            ("check_conclusion", json!("success")),
        ],
    )?;
    Ok(found.iter().any(|o| {
        field(o, "status") == "closed"
            && field(o, "outcome") == "landed"
            && field(o, "merged_commit") == commit
            && field(o, "check_conclusion") == "success"
            && field(o, "repository")
                .as_str()
                .is_some_and(|r| crate::unit::object::same_repository(r, repository))
            && complete_id(&o["id"])
    }))
}
/// One installer from the clone, with the command's environment (and so its lock) and the build
/// directory; its stdout and stderr go to unlinked files of `<state>`.
/// The engine's installer and `ontology/migrate` get the command's environment unchanged.
fn installer(s: &mut impl System, c: &mut Call, name: &str, words: &[&str]) -> Ran {
    let kind = name.split('-').next().unwrap_or_default();
    let (mut argv, cwd, mut env) = match kind {
        // The engine's installer is this repository's, from its clone (R67, R68).
        "ont" => {
            let script = format!("{}/engine/scripts/install-ont.sh", c.clone);
            (args(&["bash", &script]), c.clone.clone(), c.env.clone())
        }
        "migrate" => {
            let argv = vec![format!("{}/ontology/migrate", c.clone)];
            (argv, c.clone.clone(), c.env.clone())
        }
        "etc" => {
            let clone = c.etc.clone().unwrap_or_default();
            let script = if c.etc_same {
                format!("{clone}/host/scripts/install-etc.sh")
            } else {
                format!("{clone}/scripts/install-etc.sh")
            };
            (args(&["bash", &script]), clone, c.env.clone())
        }
        _ => {
            let script = if kind == "ap" {
                "install-ap.sh"
            } else {
                "install-content.sh"
            };
            let argv = args(&["bash", &format!("{}/scripts/{script}", c.clone)]);
            let env = c.env.iter().filter(|(k, _)| k != "CARGO_TARGET_DIR");
            (argv, c.clone.clone(), env.cloned().collect())
        }
    };
    argv.extend(args(words));
    if !matches!(kind, "ont" | "migrate" | "etc") {
        env.push(("CARGO_TARGET_DIR".into(), format!("{}/target", c.state)));
    }
    let scratch = || {
        (0..8).find_map(|n| {
            let p = format!("{}/.deliver-{}-{n}.tmp", c.state, std::process::id());
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&p)
                .ok()?;
            std::fs::remove_file(&p).ok().map(|()| f)
        })
    };
    let back = |mut f: File| {
        let mut b = vec![];
        let _ = f.rewind().and_then(|()| f.read_to_end(&mut b));
        String::from_utf8_lossy(&b).into_owned()
    };
    let ran = (|| {
        let (out, err) = (scratch()?, scratch()?);
        let files = [
            File::open("/dev/null").ok()?,
            out.try_clone().ok()?,
            err.try_clone().ok()?,
        ];
        // The installer inherits the lock: it stays held while one lives.
        // The guard sets close-on-exec again when the launch ends, on every path out of it.
        // The process-wide launch lock is held for the whole window, so no other spawn of this process can
        // inherit the descriptor; it is declared before `_inherit` and so dropped after the guard that
        // sets close-on-exec again.
        let child = {
            let _launching = crate::host::LAUNCH
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _inherit = c.lock.as_ref().map(|l| {
                let _ = rustix::io::fcntl_setfd(l, rustix::io::FdFlags::empty());
                std::mem::DropGuard::new(l, |l| {
                    let _ = rustix::io::fcntl_setfd(l, rustix::io::FdFlags::CLOEXEC);
                })
            });
            s.launch(&argv, &env, &cwd, files)
        };
        let status = child.ok()?.wait().ok()?;
        let exit = status.code().or_else(|| status.signal().map(|n| 128 + n))?;
        Some((exit, back(out), back(err)))
    })();
    let (exit, out, err) = match ran {
        Some((exit, out, err)) => (Some(exit), out, err),
        None => (None, String::new(), String::new()),
    };
    let ap_code = || {
        err.lines().rev().find_map(|l| {
            let (word, rest) = l.split_once('@')?;
            let word_ok = !word.is_empty()
                && word
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'));
            (word_ok && rest.starts_with("install-ap.sh:")).then(|| json!(word))
        })
    };
    // The configuration installer's code: the first word of the last line it wrote on stderr (R56).
    let etc_code = |n: i32| {
        let last = err.lines().rev().find(|l| !l.trim().is_empty());
        let word = last.and_then(|l| l.split_whitespace().next()).filter(|w| {
            w.bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
        });
        json!(word.map_or(format!("etc_exit_{n}"), str::to_owned))
    };
    let code = match (kind, exit) {
        (_, Some(0) | None) => Value::Null,
        ("etc", Some(1)) if name == "etc-check" => Value::Null,
        ("etc", Some(n)) => etc_code(n),
        ("ap", _) => ap_code().unwrap_or(Value::Null),
        ("ont", Some(2)) => json!("engine_refused"),
        ("ont", Some(n)) => json!(format!("engine_exit_{n}")),
        ("migrate", Some(n)) => json!(format!("migrate_exit_{n}")),
        (_, Some(2)) => json!("content_refused"),
        (_, Some(1)) => json!("content_failed_restored"),
        (_, Some(n)) => json!(format!("content_exit_{n}")),
    };
    let after = |text: &str, marker: &str| {
        let path = text
            .lines()
            .rev()
            .find_map(|l| l.split_once(marker).map(|(_, p)| p.trim().to_owned()));
        path.filter(|p| p.starts_with('/'))
    };
    let sha_after = |text: &str, marker: &str| {
        let sha = text
            .lines()
            .rev()
            .find_map(|l| l.split_once(marker).map(|(_, p)| p.trim().to_owned()));
        sha.filter(|v| hex64(v))
    };
    let tarball = match (name, exit) {
        ("content", Some(0)) => after(&out, "backup="),
        ("content", Some(1)) => after(&err, "kept copy "),
        _ => None,
    };
    let backup_path = match (name, exit) {
        ("ap-backup" | "content-backup", Some(0)) => after(&out, "backup="),
        _ => None,
    };
    let backup_sha256 = match (name, exit) {
        ("ap-backup" | "content-backup", Some(0)) => sha_after(&out, "sha256="),
        _ => None,
    };
    // A failed installer's output is kept for the attempt's file (R65); `etc-check` exits 1 to say
    // "differs", which is no failure.
    if c.failed.is_none() && exit != Some(0) && !(name == "etc-check" && exit == Some(1)) {
        let mut text = out.into_bytes();
        text.extend_from_slice(err.as_bytes());
        let from = text.len().saturating_sub(KEPT_BYTES);
        c.failed = Some(text.split_off(from));
    }
    if let Some(rows) = c.rec["installers"].as_array_mut() {
        rows.push(json!({"name": name, "exit": exit, "code": code}));
    }
    Ran {
        exit,
        code,
        tarball,
        backup_path,
        backup_sha256,
    }
}
/// Atomically write raw bytes to `<state>/deploy-state.json` (mode 0600, temp + fsync + rename +
/// parent dir fsync).
fn write_deploy_state_bytes(state_dir: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = Path::new(state_dir).join(DEPLOY_STATE);
    let nanos = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut opened = None;
    for n in 0..8 {
        let tmp = Path::new(state_dir).join(format!(
            ".{DEPLOY_STATE}.{}-{nanos}-{n}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(f) => {
                opened = Some((tmp, f));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    let (tmp, mut f) = opened.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "deploy-state tmp exhausted",
        )
    })?;
    let res = (|| {
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &path)?;
        File::open(state_dir)?.sync_all()?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Atomically write `<state>/deploy-state.json` (mode 0600, temp + fsync + rename + parent dir fsync).
fn write_deploy_state(state_dir: &str, marker: &Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(marker).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    write_deploy_state_bytes(state_dir, &bytes)
}

/// Ensure `<state>/deploy-state.json` and its parent directory are fsynced before closing the store.
fn fsync_deploy_state_and_dir(state_dir: &str) -> std::io::Result<()> {
    let path = Path::new(state_dir).join(DEPLOY_STATE);
    File::open(&path)?.sync_all()?;
    File::open(state_dir)?.sync_all()?;
    Ok(())
}

/// If writing `staging` failed (e.g. rename succeeded and parent dir fsync failed), restore the
/// prior marker bytes or remove the newly-written un-fsynced `staging` marker for `install_key`
/// before closing `not_started`. Returns `Err` if cleanup cannot complete or the marker is unreadable.
fn cleanup_failed_staging_marker(
    state_dir: &str,
    install_key: &str,
    prior_bytes: Option<&[u8]>,
) -> std::io::Result<()> {
    match read_deploy_state(state_dir) {
        Ok(Some(m)) if m["state"] == "staging" && m["install_id"].as_str() == Some(install_key) => {
            match prior_bytes {
                Some(bytes) => write_deploy_state_bytes(state_dir, bytes),
                None => remove_deploy_state(state_dir),
            }
        }
        Ok(_) => Ok(()),
        Err(()) => Err(std::io::Error::other(
            "deploy-state unreadable after staging write failure",
        )),
    }
}

/// Read and validate `<state>/deploy-state.json` (schema == 1, string native `install_id`, known state).
fn read_deploy_state(state_dir: &str) -> Result<Option<Value>, ()> {
    let path = Path::new(state_dir).join(DEPLOY_STATE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| ())?;
    if !v.is_object() {
        return Err(());
    }
    if v["schema"].as_u64() != Some(1) {
        return Err(());
    }
    if !v["install_id"].as_str().is_some_and(|s| !s.is_empty()) {
        return Err(());
    }
    let state = v["state"].as_str().ok_or(())?;
    if !matches!(
        state,
        "staging" | "committed" | "rolled_back" | "rollback_failed"
    ) {
        return Err(());
    }
    let from = v["from_commit"].as_str().ok_or(())?;
    let target = v["target_commit"].as_str().ok_or(())?;
    if !hex40(from) || !hex40(target) {
        return Err(());
    }
    Ok(Some(v))
}

fn remove_deploy_state(state_dir: &str) -> std::io::Result<()> {
    let path = Path::new(state_dir).join(DEPLOY_STATE);
    match std::fs::remove_file(&path) {
        Ok(()) => File::open(state_dir)?.sync_all(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn fsync_file_if_present(path: &Path) -> std::io::Result<()> {
    match File::open(path) {
        Ok(f) => f.sync_all(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Fsync swapped/restored binary + content files + all parent directories strictly before writing
/// terminal `committed` / `rolled_back` state.
fn fsync_pair_artifacts(s: &mut impl System, c: &Call, commit: &str) -> std::io::Result<()> {
    let mut dirs = HashSet::<std::path::PathBuf>::new();
    let bin = Path::new(&c.dir).join("ap");
    if bin.exists() {
        fsync_file_if_present(&bin)?;
    }
    let bin_dir = Path::new(&c.dir);
    if bin_dir.is_dir() {
        fsync_file_if_present(bin_dir)?;
    }
    let dst = Path::new(&c.dst);
    if dst.is_dir() {
        if let Some(sums) = manifest(s, c, commit) {
            for line in sums.lines().filter(|l| !l.is_empty()) {
                if let Some(rel) = line.get(66..) {
                    let full = dst.join(rel);
                    if full.exists() {
                        fsync_file_if_present(&full)?;
                    }
                    let mut cur = full.parent();
                    while let Some(p) = cur {
                        if p.is_dir() {
                            dirs.insert(p.to_path_buf());
                        }
                        if p == dst {
                            break;
                        }
                        cur = p.parent();
                    }
                }
            }
        }
        let owned = dst.join(".content-paths");
        if owned.exists() {
            fsync_file_if_present(&owned)?;
        }
        dirs.insert(dst.to_path_buf());
    }
    for dir in dirs {
        fsync_file_if_present(&dir)?;
    }
    Ok(())
}

/// Verify an `ap` backup file exists inside `c.backup`, matches its expected 64-hex SHA-256,
/// and matches its `ap.before-<7-hex>` filename prefix.
fn verify_ap_backup(s: &impl System, c: &Call, path: &str, expected_sha: &str) -> bool {
    if path.is_empty() || !hex64(expected_sha) {
        return false;
    }
    let want = kept(c, expected_sha);
    if path != want {
        return false;
    }
    s.read(path).is_ok_and(|b| digest(&b) == expected_sha)
}

/// Verify a content backup bundle: readable tarball matching `expected_sha` (when provided),
/// tar members pass `from` manifest, and `install-content.sh rollback-check` exits 0.
fn verify_content_backup(
    s: &mut impl System,
    c: &Call,
    from: &str,
    path: &str,
    expected_sha: Option<&str>,
) -> bool {
    if path.is_empty() {
        return false;
    }
    let Ok(bytes) = s.read(path) else {
        return false;
    };
    if let Some(sha) = expected_sha
        && (!hex64(sha) || digest(&bytes) != sha)
    {
        return false;
    }
    let Some(files) = members(&bytes) else {
        return false;
    };
    passes(s, c, from, |_, p| files.get(p).cloned()) && takes_back(s, c, path)
}

fn opt_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

const CONTENT_BUNDLE_SUFFIXES: [&str; 9] = [
    "",
    ".sha256",
    ".paths",
    ".owned-before",
    ".owned-before.sha256",
    ".hooks",
    ".hooks.sha256",
    ".symlinks",
    ".symlinks.sha256",
];

const ROLLBACK_PATH_KEYS: [&str; 4] = [
    "rollback_content",
    "rollback_binary",
    "content_backup_path",
    "ap_backup_path",
];

fn path_in_set(keep: &HashSet<String>, path: &str) -> bool {
    if keep.contains(path) {
        return true;
    }
    let target = Path::new(path);
    let target_canon = std::fs::canonicalize(target).ok();
    keep.iter().any(|k| {
        let kp = Path::new(k);
        if kp.components().eq(target.components()) {
            return true;
        }
        match (&target_canon, std::fs::canonicalize(kp).ok()) {
            (Some(tc), Some(kc)) => *tc == kc,
            _ => false,
        }
    })
}

fn collect_referenced_rollback_paths(
    s: &mut impl System,
    c: &Call,
    marker: Option<&Value>,
) -> Step<HashSet<String>> {
    let mut set = HashSet::new();
    if let Some(m) = marker {
        for k in ROLLBACK_PATH_KEYS {
            if let Some(p) = opt_str(m, k) {
                set.insert(p.to_owned());
            }
        }
    }
    let (all, _) = search(
        s,
        c,
        "install",
        &[("target", id("installed_artifact", TARGET))],
    )?;
    for obj in all {
        for k in ROLLBACK_PATH_KEYS {
            let p = prop(&obj, k);
            if !p.is_empty() {
                set.insert(p);
            }
        }
    }
    Ok(set)
}

fn remove_file_checked(path: &Path) -> Result<(), (String, String)> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err((path.to_string_lossy().into_owned(), e.to_string())),
    }
}

fn remove_dir_all_checked(path: &Path) -> Result<(), (String, String)> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err((path.to_string_lossy().into_owned(), e.to_string())),
    }
}

fn remove_content_bundle(tarball: &str) -> Vec<(String, String)> {
    let mut errors = Vec::new();
    for suffix in CONTENT_BUNDLE_SUFFIXES {
        let p = format!("{tarball}{suffix}");
        if let Err(err) = remove_file_checked(Path::new(&p)) {
            errors.push(err);
        }
    }
    errors
}

fn clean_orphan_tarballs_since(
    bk: &str,
    since: &str,
    keep: &HashSet<String>,
) -> Vec<(String, String)> {
    let mut errors = Vec::new();
    for tb in tarballs(bk, since) {
        if path_in_set(keep, &tb) {
            continue;
        }
        errors.extend(remove_content_bundle(&tb));
    }
    errors
}

fn has_orphan_backup_candidates(c: &Call, clean_tarballs: bool) -> bool {
    if let Ok(entries) = std::fs::read_dir(&c.backup) {
        for e in entries.flatten() {
            if e.file_name().to_string_lossy().starts_with(".ap.backup.") {
                return true;
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(&c.bk) {
        for e in entries.flatten() {
            let name = e.file_name();
            let s = name.to_string_lossy();
            if s.starts_with(".meta-") {
                return true;
            }
            if clean_tarballs && s.starts_with("agents-before-") && s.ends_with(".tar") {
                let full = format!("{}/{s}", c.bk);
                let sha_ok = Path::new(&format!("{full}.sha256")).is_file();
                let paths_ok = Path::new(&format!("{full}.paths")).is_file();
                if !sha_ok || !paths_ok {
                    return true;
                }
            }
        }
    }
    false
}

/// Window 1 cleanup: remove orphan backup temp files/dirs and (when `clean_tarballs` is true)
/// incomplete content backup bundles left before `deploy-state.json` was written (never touching
/// backups/bundles referenced by `keep`). Returns any deletion failures instead of ignoring them.
fn clean_orphan_backups(
    c: &Call,
    keep: &HashSet<String>,
    clean_tarballs: bool,
) -> Vec<(String, String)> {
    let mut errors = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&c.backup) {
        for e in entries.flatten() {
            let name = e.file_name();
            let s = name.to_string_lossy();
            if s.starts_with(".ap.backup.") {
                let full = format!("{}/{s}", c.backup);
                if path_in_set(keep, &full) {
                    continue;
                }
                if let Err(err) = remove_file_checked(&e.path()) {
                    errors.push(err);
                }
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(&c.bk) {
        for e in entries.flatten() {
            let name = e.file_name();
            let s = name.to_string_lossy();
            if s.starts_with(".meta-") {
                if let Err(err) = remove_dir_all_checked(&e.path()) {
                    errors.push(err);
                }
                continue;
            }
            if clean_tarballs && s.starts_with("agents-before-") && s.ends_with(".tar") {
                let full = format!("{}/{s}", c.bk);
                if path_in_set(keep, &full) {
                    continue;
                }
                let sha_ok = Path::new(&format!("{full}.sha256")).is_file();
                let paths_ok = Path::new(&format!("{full}.paths")).is_file();
                if !sha_ok || !paths_ok {
                    errors.extend(remove_content_bundle(&full));
                }
            }
        }
    }
    errors
}

fn clean_orphan_backups_checked(
    s: &mut impl System,
    c: &Call,
    marker: Option<&Value>,
    clean_tarballs: bool,
) -> Step<()> {
    if !has_orphan_backup_candidates(c, clean_tarballs) {
        return Ok(());
    }
    let keep = collect_referenced_rollback_paths(s, c, marker)?;
    let errors = clean_orphan_backups(c, &keep, clean_tarballs);
    if !errors.is_empty() {
        return Err(No("orphan_cleanup_failed", json!({"errors": errors})));
    }
    Ok(())
}

/// Window 1 pre-staging cleanup for a `running` local forward attempt sitting at `from`
/// (with no `staging` marker for that attempt): cleans orphan backups/tarballs created since
/// `started_at` (never touching paths referenced by `marker` or any store `install` record),
/// propagates any deletion errors, and closes the dead attempt with `<native_key>.close`.
fn reconcile_w1_pre_staging(
    s: &mut impl System,
    c: &mut Call,
    marker: Option<&Value>,
    running: &[Value],
    exclude_key: Option<&str>,
) -> Step<Option<Value>> {
    if c.r.get("rollback").is_some() {
        return Ok(None);
    }
    let Some(a) = running
        .iter()
        .filter(|a| {
            is_local_host(a)
                && prop(a, "kind") == "forward"
                && exclude_key.is_none_or(|k| a["id"]["native_key"].as_str() != Some(k))
        })
        .max_by_key(|a| prop(a, "started_at"))
    else {
        return Ok(None);
    };
    let from = prop(a, "from");
    let commit = prop(a, "commit");
    let started = prop(a, "started_at");
    let file = version(s, c);
    if from.is_empty() || from == commit || !pair_at(s, c, &file, &from) {
        return Ok(None);
    }
    let has_since = !started.is_empty() && !tarballs(&c.bk, &started).is_empty();
    if has_since || has_orphan_backup_candidates(c, true) {
        let keep = collect_referenced_rollback_paths(s, c, marker)?;
        let mut errors = clean_orphan_backups(c, &keep, true);
        if !started.is_empty() {
            errors.extend(clean_orphan_tarballs_since(&c.bk, &started, &keep));
        }
        if !errors.is_empty() {
            return Err(No("orphan_cleanup_failed", json!({"errors": errors})));
        }
    }
    let req = match a["id"]["native_key"].as_str().filter(|k| !k.is_empty()) {
        Some(key) => key.to_owned(),
        None => request_id(&prop(a, "kind"), &commit, field(a, "attempt")),
    };
    let mut p = json!({
        "install": a["id"],
        "outcome": "not_started",
        "to": from,
        "code": "dead_call",
    });
    if let Some(dur) = duration_since_rfc3339(s.wall(), &started) {
        p["duration_seconds"] = json!(dur);
    }
    drop_nulls(&mut p);
    apply(s, c, "close_install", format!("{req}.close"), p)
        .map_err(|_| No("attempt_running", json!({"install": a["id"]})))?;
    c.rec["closed"] = json!({"install": a["id"], "outcome": "not_started"});
    Ok(Some(a["id"].clone()))
}

/// Reconcile `<state>/deploy-state.json` across all 5 crash windows before any mutation:
/// - W1: orphan backup temps / incomplete bundles (and tarballs after `started_at` when a `running`
///   pre-staging forward attempt sits at `from`) -> clean & close unstarted attempt cleanly.
/// - W2: `staging` & `!pair_at(&target)` -> verify bundle & unconditionally restore content + binary -> W4.
/// - W3: `staging` & `pair_at(&target)` -> fsync swapped artifacts -> `committed` (0 rollback) and idempotent `close_install`; OR terminal marker with store `install_id` still `running` closes idempotently with exact `to` and both rollback handles.
/// - W4: rollback verification -> `rolled_back` (`failed_restored`, `from_commit`) or
///   `rollback_failed` (`failed`, `"neither"`) halting further auto-rollouts.
/// - W5: old marker-unaware `ap` downgrade/move -> reconcile stale `committed`/`rolled_back` marker
///   against `pair_at(&from)`, `pair_at(&target)`, or a third commit `C` (closing any stranded
///   `running` `install_id` and removing the stale `A->B` marker).
fn reconcile_deploy_state<S: System>(
    s: &mut S,
    c: &mut Call,
    running: &[Value],
) -> Step<Option<Value>> {
    let marker = match read_deploy_state(&c.state) {
        Ok(Some(m)) => m,
        Ok(None) => {
            let clean_tarballs =
                c.r.get("rollback").is_none() && !running.iter().any(is_local_host);
            clean_orphan_backups_checked(s, c, None, clean_tarballs)?;
            return reconcile_w1_pre_staging(s, c, None, running, None);
        }
        Err(()) => {
            let path = Path::new(&c.state).join(DEPLOY_STATE);
            return Err(No(
                "deploy_state_unreadable",
                json!({"path": path.to_string_lossy()}),
            ));
        }
    };
    let mut ds = marker.clone();
    let state = marker["state"].as_str().unwrap_or_default();
    let from = marker["from_commit"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let target = marker["target_commit"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let install_key = marker["install_id"].as_str().unwrap_or_default().to_owned();
    let ap_bk = opt_str(&marker, "ap_backup_path").map(str::to_owned);
    let ap_sha = opt_str(&marker, "ap_backup_sha256").map(str::to_owned);
    let cnt_bk = opt_str(&marker, "content_backup_path").map(str::to_owned);
    let cnt_sha = opt_str(&marker, "content_backup_sha256").map(str::to_owned);
    let rb_bin_rec = opt_str(&marker, "rollback_binary")
        .map(str::to_owned)
        .or_else(|| ap_bk.clone());
    // Never blindly adopt `content_backup_path` as `rollback_content` without rollback-check.
    let rb_cnt_rec = opt_str(&marker, "rollback_content").map(str::to_owned);

    let matched = running
        .iter()
        .find(|a| is_local_host(a) && a["id"]["native_key"].as_str() == Some(install_key.as_str()));
    let install_oid = matched
        .map(|a| a["id"].clone())
        .unwrap_or_else(|| id("install", &install_key));

    let close_started_at = matched
        .map(|a| prop(a, "started_at"))
        .filter(|st| !st.is_empty())
        .or_else(|| opt_str(&marker, "started_at").map(str::to_owned));

    let send_close = |s: &mut S,
                      c: &mut Call,
                      outcome: &str,
                      to: &str,
                      code: Value,
                      h: (&Option<String>, &Option<String>)|
     -> Step<()> {
        let mut p = json!({
            "install": install_oid,
            "outcome": outcome,
            "to": to,
            "code": code,
            "rollback_binary": h.0,
            "rollback_content": h.1,
        });
        if let Some(dur) = close_started_at
            .as_deref()
            .and_then(|st| duration_since_rfc3339(s.wall(), st))
        {
            p["duration_seconds"] = json!(dur);
        }
        if let Some(wait) = marker
            .get("deliver_wait_seconds")
            .and_then(Value::as_i64)
            .filter(|&n| n >= 0)
        {
            p["deliver_wait_seconds"] = json!(wait);
        }
        if let Some(build) = marker
            .get("build_seconds")
            .and_then(Value::as_i64)
            .filter(|&n| n >= 0)
        {
            p["build_seconds"] = json!(build);
        }
        drop_nulls(&mut p);
        apply(s, c, "close_install", format!("{install_key}.close"), p).map(|_| ())
    };

    match state {
        "rollback_failed" => {
            if matched.is_some() {
                if fsync_deploy_state_and_dir(&c.state).is_err() {
                    return Err(No(
                        "fsync_failed",
                        json!({"stage": "reconcile_rollback_failed"}),
                    ));
                }
                let file = version(s, c);
                let to = if !target.is_empty() && pair_at(s, c, &file, &target) {
                    target.as_str()
                } else {
                    left_at("failed", &from)
                };
                let verified_cnt = rb_cnt_rec
                    .as_deref()
                    .filter(|p| takes_back(s, c, p))
                    .map(str::to_owned);
                let _ = send_close(
                    s,
                    c,
                    "failed",
                    to,
                    json!("rollback_failed"),
                    (&rb_bin_rec, &verified_cnt),
                );
                c.rec["closed"] = json!({"install": install_oid, "outcome": "failed"});
            }
            Err(No(
                "rollback_failed",
                json!({"install": install_oid, "from_commit": from, "target_commit": target}),
            ))
        }
        "staging" => {
            let file = version(s, c);
            if pair_at(s, c, &file, &target) {
                // W3a: verify store install_id is still running before transitioning staging -> committed.
                if matched.is_none() {
                    return Err(No(
                        "deploy_state_unreadable",
                        json!({
                            "path": Path::new(&c.state).join(DEPLOY_STATE).to_string_lossy(),
                            "install": install_oid,
                            "why": "install_not_running",
                        }),
                    ));
                }
                // staging & pair_at(&target) -> fsync swapped artifacts -> committed, 0 rollback.
                if fsync_pair_artifacts(s, c, &target).is_err() {
                    return Err(No("fsync_failed", json!({"stage": "reconcile_committed"})));
                }
                let bin_h = ap_bk
                    .as_deref()
                    .zip(ap_sha.as_deref())
                    .filter(|(p, sha)| verify_ap_backup(s, c, p, sha))
                    .map(|(p, _)| p.to_owned())
                    .or_else(|| rb_bin_rec.clone());
                let cnt_h = cnt_bk
                    .as_deref()
                    .filter(|p| verify_content_backup(s, c, &from, p, cnt_sha.as_deref()))
                    .map(str::to_owned)
                    .or_else(|| {
                        rb_cnt_rec
                            .as_deref()
                            .filter(|p| {
                                cnt_bk.as_deref() != Some(*p)
                                    && verify_content_backup(s, c, &from, p, None)
                            })
                            .map(str::to_owned)
                    });
                ds["state"] = json!("committed");
                ds["rollback_binary"] = json!(bin_h);
                ds["rollback_content"] = json!(cnt_h);
                if write_deploy_state(&c.state, &ds).is_err() {
                    return Err(No(
                        "deploy_state_write_failed",
                        json!({"stage": "reconcile_committed"}),
                    ));
                }
                send_close(s, c, "installed", &target, Value::Null, (&bin_h, &cnt_h))
                    .map_err(|_| No("attempt_running", json!({"install": install_oid})))?;
                c.rec["closed"] = json!({"install": install_oid, "outcome": "installed"});
                Ok(Some(install_oid))
            } else {
                // W2 -> W4: staging & !pair_at(&target) -> verify bundle & unconditionally restore content + binary.
                if manifest(s, c, &target).is_none() && manifest(s, c, &from).is_none() {
                    return Err(No("attempt_running", json!({"install": install_oid})));
                }
                if !checkout(s, &c.clone, &target) && !checkout(s, &c.clone, &from) {
                    return Err(No("attempt_running", json!({"install": install_oid})));
                }
                let fallback_from_sha = matched.map(|a| prop(a, "from_sha256"));
                let ap_sha_eff = ap_sha
                    .as_deref()
                    .or_else(|| fallback_from_sha.as_deref().filter(|s| hex64(s)));
                let valid_bin = ap_bk
                    .as_deref()
                    .zip(ap_sha_eff)
                    .filter(|(p, sha)| verify_ap_backup(s, c, p, sha))
                    .map(|(p, _)| p.to_owned());
                let valid_cnt = cnt_bk
                    .as_deref()
                    .filter(|p| verify_content_backup(s, c, &from, p, cnt_sha.as_deref()))
                    .map(str::to_owned);
                // Always run content rollback even if tree_at(&from) appears true (catches additive
                // skills / updated .content-paths / hooks / symlinks).
                let content_rb_ok = valid_cnt.as_ref().is_some_and(|t| {
                    installer(s, c, "content-rollback", &["rollback", t]).exit == Some(0)
                });
                let file = version(s, c);
                let bin_rb_ok = if file_at(s, c, &file, &from) {
                    true
                } else {
                    valid_bin.as_ref().is_some_and(|b| {
                        installer(s, c, "ap-rollback", &["rollback", b]).exit == Some(0)
                    })
                };
                let after_file = version(s, c);
                let out_bin = valid_bin.or(rb_bin_rec);
                let out_cnt = valid_cnt.or_else(|| {
                    rb_cnt_rec
                        .as_deref()
                        .filter(|p| {
                            cnt_bk.as_deref() != Some(*p)
                                && verify_content_backup(s, c, &from, p, None)
                        })
                        .map(str::to_owned)
                });
                if content_rb_ok && bin_rb_ok && pair_at(s, c, &after_file, &from) {
                    if fsync_pair_artifacts(s, c, &from).is_err() {
                        return Err(No(
                            "fsync_failed",
                            json!({"stage": "reconcile_rolled_back"}),
                        ));
                    }
                    ds["state"] = json!("rolled_back");
                    ds["rollback_binary"] = json!(out_bin);
                    ds["rollback_content"] = json!(out_cnt);
                    if write_deploy_state(&c.state, &ds).is_err() {
                        return Err(No(
                            "deploy_state_write_failed",
                            json!({"stage": "reconcile_rolled_back"}),
                        ));
                    }
                    if matched.is_some() {
                        send_close(
                            s,
                            c,
                            "failed_restored",
                            &from,
                            json!("dead_call"),
                            (&out_bin, &out_cnt),
                        )
                        .map_err(|_| No("attempt_running", json!({"install": install_oid})))?;
                        c.rec["closed"] =
                            json!({"install": install_oid, "outcome": "failed_restored"});
                        return Ok(Some(install_oid));
                    }
                    Ok(None)
                } else {
                    ds["state"] = json!("rollback_failed");
                    ds["rollback_binary"] = json!(out_bin);
                    ds["rollback_content"] = json!(out_cnt);
                    if write_deploy_state(&c.state, &ds).is_err() {
                        return Err(No(
                            "deploy_state_write_failed",
                            json!({"stage": "reconcile_rollback_failed"}),
                        ));
                    }
                    if matched.is_some() {
                        let _ = send_close(
                            s,
                            c,
                            "failed",
                            "neither",
                            json!("rollback_failed"),
                            (&out_bin, &out_cnt),
                        );
                        c.rec["closed"] = json!({"install": install_oid, "outcome": "failed"});
                    }
                    Err(No(
                        "rollback_failed",
                        json!({"install": install_oid, "from_commit": from, "target_commit": target}),
                    ))
                }
            }
        }
        "committed" | "rolled_back" => {
            let clean_tarballs =
                c.r.get("rollback").is_none() && !running.iter().any(is_local_host);
            clean_orphan_backups_checked(s, c, Some(&marker), clean_tarballs)?;
            let file = version(s, c);
            // W5b: old marker-unaware ap moved host to commit C (C != from && C != target). Its build names C;
            // a file that names a source key was put there by a call that wrote the marker (R88).
            if let Some(cur) = file.as_deref().filter(|name| hex40(name))
                && cur != from
                && cur != target
                && pair_at(s, c, &file, cur)
            {
                if fsync_pair_artifacts(s, c, cur).is_err() {
                    return Err(No(
                        "fsync_failed",
                        json!({"stage": "reconcile_stale_marker"}),
                    ));
                }
                if matched.is_some() {
                    let (outcome, to) = if state == "committed" {
                        ("installed", target.as_str())
                    } else {
                        ("failed_restored", from.as_str())
                    };
                    let rb_cnt_verified = rb_cnt_rec
                        .as_deref()
                        .filter(|p| takes_back(s, c, p))
                        .map(str::to_owned);
                    send_close(
                        s,
                        c,
                        outcome,
                        to,
                        Value::Null,
                        (&rb_bin_rec, &rb_cnt_verified),
                    )
                    .map_err(|_| No("attempt_running", json!({"install": install_oid})))?;
                    c.rec["closed"] = json!({"install": install_oid, "outcome": outcome});
                }
                if remove_deploy_state(&c.state).is_err() {
                    return Err(No(
                        "deploy_state_write_failed",
                        json!({"stage": "reconcile_stale_marker"}),
                    ));
                }
                if matched.is_some() {
                    return Ok(Some(install_oid));
                }
                return reconcile_w1_pre_staging(s, c, Some(&marker), running, Some(&install_key));
            }
            if matched.is_some() {
                // W3b: terminal marker with store install_id still running -> ensure marker and
                // parent dir are durable (recovering a rename-ok/dir-fsync-failed write) before
                // idempotent close_install.
                if fsync_deploy_state_and_dir(&c.state).is_err() {
                    return Err(No(
                        "fsync_failed",
                        json!({"stage": "reconcile_terminal_marker"}),
                    ));
                }
                let (outcome, to) = if state == "committed" {
                    ("installed", target.as_str())
                } else {
                    ("failed_restored", from.as_str())
                };
                let verified_cnt = rb_cnt_rec
                    .as_deref()
                    .filter(|p| takes_back(s, c, p))
                    .map(str::to_owned);
                send_close(s, c, outcome, to, Value::Null, (&rb_bin_rec, &verified_cnt))
                    .map_err(|_| No("attempt_running", json!({"install": install_oid})))?;
                c.rec["closed"] = json!({"install": install_oid, "outcome": outcome});
                return Ok(Some(install_oid));
            }
            // W5a: old marker-unaware ap downgrade -> reconcile stale marker against pair_at(&from) / pair_at(&target).
            if manifest(s, c, &from).is_some() && manifest(s, c, &target).is_some() {
                if state == "committed"
                    && !pair_at(s, c, &file, &target)
                    && pair_at(s, c, &file, &from)
                {
                    if fsync_pair_artifacts(s, c, &from).is_err() {
                        return Err(No("fsync_failed", json!({"stage": "reconcile_downgrade"})));
                    }
                    ds["state"] = json!("rolled_back");
                    if write_deploy_state(&c.state, &ds).is_err() {
                        return Err(No(
                            "deploy_state_write_failed",
                            json!({"stage": "reconcile_downgrade"}),
                        ));
                    }
                } else if state == "rolled_back"
                    && !pair_at(s, c, &file, &from)
                    && pair_at(s, c, &file, &target)
                {
                    if fsync_pair_artifacts(s, c, &target).is_err() {
                        return Err(No("fsync_failed", json!({"stage": "reconcile_upgrade"})));
                    }
                    ds["state"] = json!("committed");
                    if write_deploy_state(&c.state, &ds).is_err() {
                        return Err(No(
                            "deploy_state_write_failed",
                            json!({"stage": "reconcile_upgrade"}),
                        ));
                    }
                }
            }
            // W1 with an older terminal marker A->B: a running B->C install that crashed pre-staging
            // while pair_at(&from) holds must still clean orphan backups/tarballs (preserving A->B's
            // and all store-referenced handles) and close with `<native_key>.close`.
            reconcile_w1_pre_staging(s, c, Some(&marker), running, Some(&install_key))
        }
        _ => {
            let path = Path::new(&c.state).join(DEPLOY_STATE);
            Err(No(
                "deploy_state_unreadable",
                json!({"path": path.to_string_lossy()}),
            ))
        }
    }
}

/// Steps 2 to 12 of README "Delivery"; a refusal ends the call, every other end is in the record.
fn deliver(s: &mut impl System, c: &mut Call) -> Step<()> {
    let target = id("installed_artifact", TARGET);
    let (running, answer) = search(
        s,
        c,
        "install",
        &[("target", target.clone()), ("status", json!("running"))],
    )?;
    let schema = answer["schema"]["work"]["version"].clone();
    let handled_id = reconcile_deploy_state(s, c, &running)?;
    let started = |o: &&Value| prop(o, "started_at");
    if let Some(a) = running
        .iter()
        .filter(|a| is_local_host(a) && handled_id.as_ref() != Some(&a["id"]))
        .max_by_key(started)
        && dead(s, c, a)?
    {
        return Ok(());
    }
    pc_dead(s, c)?;
    if engine_dead(s, c)? {
        return Ok(());
    }
    if c.r.get("rollback").is_some() {
        return rollback(s, c, &target);
    }
    // 3. The clone at the fetched tip.
    let url = c.r["url"].as_str().unwrap_or_default();
    let refspec = "+refs/heads/main:refs/remotes/origin/main";
    let fetched = run(s, "git", args(&["init", "--quiet", &c.clone]), 30_000).is_some()
        && git(s, c, &["fetch", "--quiet", "--no-tags", url, refspec]).is_some();
    let tip = fetched.then(|| {
        git(
            s,
            c,
            &["rev-parse", "--verify", "refs/remotes/origin/main^{commit}"],
        )
    });
    let tip = tip
        .flatten()
        .map(|t| t.trim().to_owned())
        .filter(|t| hex40(t));
    let tip = tip.ok_or(No("fetch_failed", Value::Null))?;
    c.rec["tip"] = json!(tip);
    // Steps 4 to 7 read the clone's objects only; its tree moves to T only once T is judged (R47).
    // 4. The pair.
    let file = version(s, c);
    let from = match pair_commit(s, c, &file) {
        Some(v) if v == tip => {
            // An owed migration is acted on first; the empty chain counts as accepted.
            if marked(c) {
                if c.r.get("by").is_none() {
                    limits(s, c, &target, None)?;
                }
                room(s, c)?;
                judged(s, c, &tip)?;
                marker(s, c, &tip)?;
            }
            c.scripts_at = Some((tip.clone(), tip.clone()));
            c.pair_installed = Some((tip, None));
            // F4-2 + Bootstrap Tick 3: never early-return "current" before checking PG DDL state.
            // Note: from == tip does NOT reinstall the engine when engine_at() != pin, respecting ont-rollback.
            match pg_ddl_step(s, c, PgDdlStage::Activate)? {
                PgDdlOutcome::Activated => c.rec["end"] = json!("ddl_activated"),
                PgDdlOutcome::NotConfigured
                | PgDdlOutcome::Current
                | PgDdlOutcome::HeldLegacy
                | PgDdlOutcome::NoOp => c.rec["end"] = json!("current"),
            }
            return Ok(());
        }
        Some(v) => v,
        None => return Err(differs(s, c, &target)),
    };
    c.rec["from"] = json!(from);
    // 5. The engine and the schema the tip names: the engine is named by the Git tree id of `engine/`
    // (R66); a tree without `engine/` is refused before any attempt.
    let pin = match engine_tree(s, c, &tip) {
        Tree::Id(id) => Some(id),
        Tree::Unreadable => None,
        Tree::Missing => {
            let why = "no engine/";
            return Err(No("engine_missing", json!({"tip": tip, "why": why})));
        }
    };
    let engine = engine_at(s, c);
    let differ = |tip: &Value, installed: &Value| {
        let what = json!({"tip": tip, "installed": installed});
        move |code| No(code, what)
    };
    let pin_ok = pin.as_deref().is_some_and(hex40) && engine.is_some();
    let engine_moves = pin_ok && pin != engine;
    if !engine_moves && (pin.is_none() || pin != engine) {
        return Err(differ(&json!(pin), &json!(engine))("engine_differs"));
    }
    let tip_schema = git(s, c, &["show", &format!("{tip}:{SCHEMA}")]);
    let tip_schema = tip_schema
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map(|v| v["version"].clone());
    let tip_schema = tip_schema.unwrap_or(Value::Null);
    // A higher version is installed below; a lower or unreadable one stays refused.
    let (to_v, from_v) = (tip_schema.as_u64(), schema.as_u64());
    let higher = to_v.zip(from_v).is_some_and(|(t, f)| t > f);
    if tip_schema.is_null() || (tip_schema != schema && !higher) {
        return Err(differ(&tip_schema, &schema)("schema_differs"));
    }
    // 6. Accepted; the timer's limits; 7. room and the build lock.
    let repository = c.r["repository"].as_str().unwrap_or_default();
    let own = Chain {
        clone: &c.clone,
        repository,
        past: strs(&c.r["past"]),
        code: "not_accepted",
    };
    let mut step6_commits = vec![];
    let mut step6_reviews = HashMap::new();
    let accepted = accepted(
        s,
        c,
        &own,
        &from,
        &tip,
        Some(&mut step6_commits),
        Some(&mut step6_reviews),
    )?;
    c.step6_commits = step6_commits;
    c.step6_reviews = step6_reviews;
    // Step 6.5: post-merge CI truth gate (`specs/ap/deliver.md` R82, R83, R85).
    ci_gate_step(s, c, repository, &tip, &target)?;
    let pin = pin.unwrap_or_default();
    if c.r.get("by").is_none() {
        limits(s, c, &target, Some(&tip))?;
        if engine_moves {
            c.rec["target"] = json!(ENGINE);
            limits(s, c, &id("installed_artifact", ENGINE), Some(&pin))?;
            c.rec["target"] = json!(TARGET);
        }
    }
    // R89: a pair whose `ap` keeps its source key starts no build, so it asks for no room and no build lock.
    let key = source_key(s, c, &tip);
    let builds = key.is_none() || key != file;
    if builds || engine_moves || higher || marked(c) {
        room(s, c)?;
    }
    judged(s, c, &tip)?;
    marker(s, c, &tip)?;
    if engine_moves {
        // The review that accepts T accepts its engine (R67); the pair stays at `from` until the next call.
        c.pair_installed = Some((from, None));
        c.step6_commits.clear();
        return engine_install(s, c, &pin, &engine.unwrap_or_default(), accepted);
    }
    roles_step(s, c, &tip)?;
    if let (true, Some(to_v), Some(from_v)) = (higher, to_v, from_v) {
        // F4-3: clear any intermediate PG DDL phase BEFORE schema_step() so
        // store_busy cannot wedge delivery after a crash during backfill.
        let _ = pg_ddl_step(s, c, PgDdlStage::PreSchema)?;
        schema_step(s, c, &from, &tip, from_v, to_v)?;
    }
    // 8. The attempt, applied before any installer.
    deliver_pair(s, c, &target, &tip, &from, accepted, (key, builds))
}
/// Reads the host policy file as JSON (`Value::Null` when absent, unreadable, or non-JSON).
fn policy_of(s: &impl System) -> Value {
    let file = s
        .policy_file()
        .and_then(|p| s.read(&p.to_string_lossy()).ok());
    file.and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Verdict of GitHub's check runs on the tip (`specs/ap/deliver.md` R82, R83).
enum CiGateVerdict {
    Unconfigured,
    Passed {
        check_run_id: Option<u64>,
        required_check: String,
        app_id: u64,
    },
    Pending {
        check_run_id: Option<u64>,
        required_check: String,
        app_id: u64,
        detail: Value,
    },
    Failed {
        check_run_id: Option<u64>,
        required_check: String,
        app_id: u64,
        detail: Value,
    },
    Unverified {
        required_check: String,
        app_id: u64,
        detail: Value,
    },
}

/// Evaluates the fail-closed post-merge CI truth gate for `tip` against `request`'s effective CI
/// policy (`effective_ci_policy`, `filter=all`, required check + `app_id`, newest `check_run_id`,
/// missing/truncated fail-closed, `cancelled` pending) using `crate::gate::call_gh`
/// (`stage_tokens[repo]`). Asked only for a tip the train has no landing record of (R83).
fn evaluate_ci_gate(s: &mut impl System, request: &Value, tip: &str) -> CiGateVerdict {
    let Some((required_check, app_id)) = effective_ci_policy(request) else {
        return CiGateVerdict::Unconfigured;
    };
    let repository = request["repository"].as_str().unwrap_or_default();
    // E-4: always pass `filter=all` so reruns cannot be masked by `filter=latest`.
    let endpoint = format!(
        "/repos/{repository}/commits/{tip}/check-runs?check_name={required_check}&filter=all&per_page=100"
    );
    let policy = policy_of(s);
    let gh_args = args(&["api", &endpoint]);
    match crate::gate::call_gh(s, &policy, Some(repository), &gh_args, &Value::Null, 15_000) {
        Err(f) => {
            let why = if f.code == "stage_token_unreadable" {
                "stage_token_unreadable"
            } else {
                "gh_error"
            };
            CiGateVerdict::Unverified {
                detail: json!({"why": why, "repository": repository, "tip": tip, "required_check": required_check}),
                required_check,
                app_id,
            }
        }
        Ok(reply) if !reply.success => CiGateVerdict::Unverified {
            detail: json!({"why": "gh_exit", "exit": reply.exit, "repository": repository, "tip": tip, "required_check": required_check}),
            required_check,
            app_id,
        },
        Ok(reply) => match serde_json::from_slice::<Value>(&reply.stdout) {
            Err(_) => CiGateVerdict::Unverified {
                detail: json!({"why": "invalid_json", "repository": repository, "tip": tip, "required_check": required_check}),
                required_check,
                app_id,
            },
            Ok(body) => {
                let runs = body.get("check_runs").and_then(Value::as_array);
                let total = body.get("total_count").and_then(Value::as_u64);
                match (runs, total) {
                    (None, _) | (_, None) => CiGateVerdict::Unverified {
                        detail: json!({"why": "missing_check_runs", "repository": repository, "tip": tip, "required_check": required_check}),
                        required_check,
                        app_id,
                    },
                    (Some(runs), Some(total)) if total > runs.len() as u64 => {
                        CiGateVerdict::Unverified {
                            detail: json!({"why": "truncated_check_runs", "total_count": total, "returned": runs.len(), "repository": repository, "tip": tip, "required_check": required_check}),
                            required_check,
                            app_id,
                        }
                    }
                    (Some(runs), Some(_)) => {
                        let matching: Vec<&Value> = runs
                            .iter()
                            .filter(|r| {
                                r["name"].as_str() == Some(required_check.as_str())
                                    && r["app"]["id"].as_u64() == Some(app_id)
                            })
                            .collect();
                        if matching
                            .iter()
                            .any(|r| r["id"].as_u64().is_none_or(|id| id == 0))
                        {
                            CiGateVerdict::Unverified {
                                detail: json!({"why": "invalid_check_run_id", "repository": repository, "tip": tip, "required_check": required_check, "app_id": app_id}),
                                required_check,
                                app_id,
                            }
                        } else {
                            let latest = matching
                                .into_iter()
                                .max_by_key(|r| r["id"].as_u64().unwrap_or(0));
                            match latest {
                                None => CiGateVerdict::Pending {
                                    check_run_id: None,
                                    detail: json!({"why": "no_matching_check_run", "repository": repository, "tip": tip, "required_check": required_check, "app_id": app_id}),
                                    required_check,
                                    app_id,
                                },
                                Some(run) => {
                                    let run_id = run["id"].as_u64();
                                    let status = run["status"].as_str().unwrap_or("");
                                    let conclusion = run["conclusion"].as_str();
                                    if status == "completed" && conclusion == Some("success") {
                                        CiGateVerdict::Passed {
                                            check_run_id: run_id,
                                            required_check,
                                            app_id,
                                        }
                                    } else if status != "completed"
                                        || conclusion == Some("cancelled")
                                    {
                                        // E-3: map `cancelled` to `deliver_ci_pending` (30m watch grace).
                                        CiGateVerdict::Pending {
                                            check_run_id: run_id,
                                            detail: json!({"status": status, "conclusion": run["conclusion"], "check_run_id": run_id, "repository": repository, "tip": tip, "required_check": required_check, "app_id": app_id}),
                                            required_check,
                                            app_id,
                                        }
                                    } else {
                                        CiGateVerdict::Failed {
                                            check_run_id: run_id,
                                            detail: json!({"status": status, "conclusion": run["conclusion"], "check_run_id": run_id, "repository": repository, "tip": tip, "required_check": required_check, "app_id": app_id}),
                                            required_check,
                                            app_id,
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        },
    }
}

/// Step 6.5: the fail-closed CI gate (`specs/ap/deliver.md` R82, R83, R85). The train lands a commit
/// only after its check passed and records that in `merge`; GitHub is asked for any other tip.
fn ci_gate_step(
    s: &mut impl System,
    c: &mut Call,
    repository: &str,
    tip: &str,
    target: &Value,
) -> Step<()> {
    c.ci_override_word = None;
    // The record speaks for the train's own check only, so another configured check asks GitHub.
    let train_check = (DEFAULT_CI_CHECK.to_owned(), DEFAULT_CI_APP_ID);
    if effective_ci_policy(c.r) == Some(train_check) && checked_merge(s, c, repository, tip)? {
        c.rec["ci_gate"] = json!({
            "state": "passed",
            "source": "merge",
            "conclusion": "success",
            "required_check": DEFAULT_CI_CHECK,
            "app_id": DEFAULT_CI_APP_ID
        });
        return Ok(());
    }
    let (state, code, detail, check_run_id, required_check, app_id): (
        &str,
        &'static str,
        Value,
        Option<u64>,
        String,
        u64,
    ) = match evaluate_ci_gate(s, c.r, tip) {
        CiGateVerdict::Unconfigured => {
            c.rec["ci_gate"] = json!({"state": "unconfigured"});
            return Ok(());
        }
        CiGateVerdict::Passed {
            check_run_id,
            required_check,
            app_id,
        } => {
            // E-5: CI passed; do not consume `owner_word` even if `ci_override` was supplied.
            c.rec["ci_gate"] = json!({
                "state": "passed",
                "source": "github",
                "check_run_id": check_run_id,
                "conclusion": "success",
                "required_check": required_check,
                "app_id": app_id
            });
            c.ci_override_word = None;
            return Ok(());
        }
        CiGateVerdict::Pending {
            check_run_id,
            required_check,
            app_id,
            detail,
        } => (
            "pending",
            "deliver_ci_pending",
            detail,
            check_run_id,
            required_check,
            app_id,
        ),
        CiGateVerdict::Failed {
            check_run_id,
            required_check,
            app_id,
            detail,
        } => (
            "failed",
            "deliver_ci_failed",
            detail,
            check_run_id,
            required_check,
            app_id,
        ),
        CiGateVerdict::Unverified {
            required_check,
            app_id,
            detail,
        } => (
            "unverified",
            "deliver_ci_unverified",
            detail,
            None,
            required_check,
            app_id,
        ),
    };
    let Some(override_key) = c.r.get("ci_override").and_then(Value::as_str) else {
        c.rec["ci_gate"] = json!({
            "state": state,
            "check_run_id": check_run_id,
            "required_check": required_check,
            "app_id": app_id
        });
        return Err(No(code, detail));
    };
    let owner_word_id = id("owner_word", override_key);
    let word = crate::review::fields(
        s,
        c.r,
        &owner_word_id,
        "deliver_ci_override_invalid",
        "owner_word",
    )
    .map_err(|_| {
        No(
            "deliver_ci_override_invalid",
            json!({"why": "missing_or_unreadable", "owner_word": override_key}),
        )
    })?;
    if word["status"].as_str() != Some("granted") {
        return Err(No(
            "deliver_ci_override_invalid",
            json!({"why": "status_not_granted", "owner_word": override_key}),
        ));
    }
    if word["act_class"].as_str() != Some("host_install") {
        return Err(No(
            "deliver_ci_override_invalid",
            json!({"why": "act_class_mismatch", "owner_word": override_key}),
        ));
    }
    if word["artifact"] != *target {
        return Err(No(
            "deliver_ci_override_invalid",
            json!({"why": "artifact_mismatch", "owner_word": override_key}),
        ));
    }
    let expected_target = format!("ci_override:{repository}@{tip}");
    if word["target"].as_str() != Some(expected_target.as_str()) {
        return Err(No(
            "deliver_ci_override_invalid",
            json!({"why": "target_mismatch", "owner_word": override_key, "expected": expected_target}),
        ));
    }
    let (prior, _) =
        search(s, c, "install", &[("owner_word", owner_word_id.clone())]).map_err(|_| {
            No(
                "deliver_ci_override_invalid",
                json!({"why": "store_unreadable", "owner_word": override_key}),
            )
        })?;
    if !prior.is_empty() {
        return Err(No(
            "deliver_ci_override_invalid",
            json!({"why": "already_used", "owner_word": override_key}),
        ));
    }
    // E-5: record the overridden CI state and check_run_id in `last.json`.
    c.rec["ci_gate"] = json!({
        "state": "overridden",
        "overridden_state": state,
        "check_run_id": check_run_id,
        "owner_word": override_key,
        "target": expected_target
    });
    c.ci_override_word = Some(owner_word_id);
    Ok(())
}
/// The engine of a commit of the clone (R66): the Git tree id of its `engine/`, read from the clone's
/// objects only (`git ls-tree <commit> -- engine`). Any other entry of the commit is not read: a file of an
/// older rule beside `engine/` changes nothing.
enum Tree {
    Id(String),
    /// The entry cannot be read: `engine_differs`, as an engine whose revision cannot be read.
    Unreadable,
    /// The commit holds no tree `engine/`.
    Missing,
}
fn engine_tree(s: &mut impl System, c: &Call, commit: &str) -> Tree {
    let Some(list) = git(s, c, &["ls-tree", commit, "--", "engine"]) else {
        return Tree::Unreadable;
    };
    let id = list.lines().find_map(|line| {
        let id = line
            .strip_prefix("040000 tree ")?
            .strip_suffix("\tengine")?;
        hex40(id).then(|| id.to_owned())
    });
    id.map_or(Tree::Missing, Tree::Id)
}
/// The clone's tree at T, after step 7 and before the marker, the schema and step 8 (R47, R28).
fn judged(s: &mut impl System, c: &Call, tip: &str) -> Step<()> {
    match checkout(s, &c.clone, tip) {
        true => Ok(()),
        false => Err(No("fetch_failed", Value::Null)),
    }
}
/// Step 7: room where `<state>` lies, and the build lock free or freed within the bound.
fn room(s: &mut impl System, c: &mut Call) -> Step<()> {
    let free = run(s, "df", args(&["-BM", "--output=avail", &c.state]), 10_000);
    let free = free.and_then(|o| {
        o.lines()
            .last()?
            .trim()
            .trim_end_matches('M')
            .parse::<u64>()
            .ok()
    });
    if free.is_none_or(|f| f < FREE_MIB) {
        return Err(No("disk_low", Value::Null));
    }
    let t_wait = s.now();
    let build_lock = c.r["build_lock"].as_str().unwrap_or_default();
    if run(s, "flock", args(&["-n", build_lock, "true"]), 10_000).is_none() {
        let seconds = c.r["build_wait_seconds"].as_u64().unwrap_or(0);
        if seconds == 0 {
            return Err(No("build_busy", Value::Null));
        }
        eprintln!(
            "{}",
            json!({"at": stamp(SystemTime::now()), "waiting": "build_lock", "seconds": seconds})
        );
        run(
            s,
            "flock",
            args(&["-w", &seconds.to_string(), build_lock, "true"]),
            seconds * 1_000 + 10_000,
        )
        .ok_or(No("build_busy", Value::Null))?;
    }
    c.deliver_wait_seconds = elapsed_secs(s.now(), t_wait);
    Ok(())
}
/// Steps 8 to 12: the attempt of the pair, its installers, the reads, the close.
fn deliver_pair(
    s: &mut impl System,
    c: &mut Call,
    target: &Value,
    tip: &str,
    from: &str,
    (head, review, reviews, named): Accepted,
    (key, builds): (Option<String>, bool),
) -> Step<()> {
    let (tip, from) = (tip.to_owned(), from.to_owned());
    c.rec["index"] = json!({"before": index(s, c), "after": null});
    let (same, _) = search(
        s,
        c,
        "install",
        &[("target", target.clone()), ("commit", json!(tip))],
    )?;
    let attempt = same.iter().filter(|a| is_local_host(a)).count() + 1;
    let from_sha256 = s.read(&format!("{}/ap", c.dir)).map(|b| digest(&b));
    let Ok(from_sha256) = from_sha256 else {
        return Err(differs(s, c, target));
    };
    // The attempt names the repository of its review, as the store's `start_install` compares it (R27).
    let mut p = json!({"target": target, "kind": "forward", "repository": named, "commit": tip,
        "attempt": attempt, "from": from, "from_sha256": from_sha256, "by": c.by, "reason": c.r["reason"],
        "head": head, "review": review, "reviews": reviews});
    let past = strs(&c.r["past"]);
    if !past.is_empty() {
        p["past"] = json!(past.join(" "));
    }
    // E-1: attach `ci_override` owner_word ONLY to `deliver_pair` (`TARGET`), never `engine_install`.
    if let Some(word) = &c.ci_override_word {
        p["owner_word"] = word.clone();
    }
    start(
        s,
        c,
        id("host", "local"),
        format!("ap.{tip}.{attempt}"),
        p,
        attempt,
    )?;
    let started_at = stamp(s.wall());
    let install_id = c.rec["install"].clone();
    let request = install_id["native_key"]
        .as_str()
        .filter(|k| !k.is_empty())
        .map_or_else(|| format!("ap.{tip}.{attempt}"), str::to_owned);
    // 9. 4-stage atomic rollout:
    //    (a) Backup BEFORE any mutation: install-ap.sh backup (fsync + SHA-256 readback) and
    //        install-content.sh backup (full bundle + fsync + SHA-256 + rollback-check).
    let mut ran = vec![installer(s, c, "ap-backup", &["backup"])];
    if ran[0].exit != Some(0) {
        let file = version(s, c);
        let at_from = pair_at(s, c, &file, &from);
        let (outcome, to) = if at_from {
            ("not_started", from.as_str())
        } else {
            ("failed", "neither")
        };
        let code = if ran[0].code.is_null() {
            json!("ap_backup_failed")
        } else {
            ran[0].code.clone()
        };
        let p = json!({"install": install_id, "outcome": outcome, "to": to, "code": code});
        let h = (kept_copy(s, c, &from_sha256), None);
        close(s, c, &request, p, h);
        c.rec["index"]["after"] = json!(index(s, c));
        return Ok(());
    }
    let ap_bk_path = ran[0].backup_path.clone();
    let ap_bk_sha = ran[0].backup_sha256.clone();
    let ap_bk_ok = match (&ap_bk_path, &ap_bk_sha) {
        (Some(p), Some(sha)) if sha == &from_sha256 => verify_ap_backup(s, c, p, sha),
        _ => false,
    };
    if !ap_bk_ok {
        let p = json!({
            "install": install_id,
            "outcome": "not_started",
            "to": from,
            "code": "ap_backup_sha256_mismatch",
        });
        close(s, c, &request, p, (kept_copy(s, c, &from_sha256), None));
        c.rec["index"]["after"] = json!(index(s, c));
        return Ok(());
    }
    let ap_backup_path = ap_bk_path.unwrap_or_default();
    let ap_backup_sha256 = ap_bk_sha.unwrap_or_default();

    ran.push(installer(s, c, "content-backup", &["backup", &tip]));
    if ran[1].exit != Some(0) {
        let code = if ran[1].code.is_null() {
            json!("content_backup_failed")
        } else {
            ran[1].code.clone()
        };
        let p = json!({"install": install_id, "outcome": "not_started", "to": from, "code": code});
        close(s, c, &request, p, (Some(ap_backup_path), None));
        c.rec["index"]["after"] = json!(index(s, c));
        return Ok(());
    }
    let cnt_bk_path = ran[1].backup_path.clone();
    let cnt_bk_sha = ran[1].backup_sha256.clone();
    let cnt_sha_ok = match (&cnt_bk_path, &cnt_bk_sha) {
        (Some(p), Some(sha)) => s.read(p).is_ok_and(|b| digest(&b) == *sha),
        _ => false,
    };
    if !cnt_sha_ok {
        let p = json!({
            "install": install_id,
            "outcome": "not_started",
            "to": from,
            "code": "content_backup_sha256_mismatch",
        });
        close(s, c, &request, p, (Some(ap_backup_path), None));
        c.rec["index"]["after"] = json!(index(s, c));
        return Ok(());
    }
    let content_backup_path = cnt_bk_path.unwrap_or_default();
    let content_backup_sha256 = cnt_bk_sha.unwrap_or_default();
    if !verify_content_backup(
        s,
        c,
        &from,
        &content_backup_path,
        Some(&content_backup_sha256),
    ) {
        let p = json!({
            "install": install_id,
            "outcome": "not_started",
            "to": from,
            "code": "rollback_check_failed",
        });
        close(s, c, &request, p, (Some(ap_backup_path), None));
        c.rec["index"]["after"] = json!(index(s, c));
        return Ok(());
    }

    //    (b) Write deploy-state.json (state: "staging") atomically (mode 0600).
    let prior_marker_bytes = match std::fs::read(Path::new(&c.state).join(DEPLOY_STATE)) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => {
            return Err(No(
                "deploy_state_unreadable",
                json!({"path": Path::new(&c.state).join(DEPLOY_STATE).to_string_lossy()}),
            ));
        }
    };
    let mut ds = json!({
        "schema": 1,
        "install_id": request,
        "state": "staging",
        "from_commit": from,
        "target_commit": tip,
        "started_at": started_at,
        "rollback_binary": ap_backup_path,
        "rollback_content": content_backup_path,
        "ap_backup_path": ap_backup_path,
        "ap_backup_sha256": ap_backup_sha256,
        "content_backup_path": content_backup_path,
        "content_backup_sha256": content_backup_sha256,
    });
    if let Some(wait) = c.deliver_wait_seconds {
        ds["deliver_wait_seconds"] = json!(wait);
    }
    if write_deploy_state(&c.state, &ds).is_err() {
        if cleanup_failed_staging_marker(&c.state, &request, prior_marker_bytes.as_deref()).is_err()
        {
            return Err(No("deploy_state_write_failed", json!({"stage": "staging"})));
        }
        let p = json!({
            "install": install_id,
            "outcome": "not_started",
            "to": from,
            "code": "deploy_state_write_failed",
        });
        close(
            s,
            c,
            &request,
            p,
            (Some(ap_backup_path), Some(content_backup_path)),
        );
        c.rec["index"]["after"] = json!(index(s, c));
        return Ok(());
    }

    //    (c) Swap content FIRST, binary LAST (parent holds only AP_DELIVER_LOCK).
    let content_idx = ran.len();
    let t_build = s.now();
    ran.push(installer(s, c, "content", &["install", &tip]));
    if ran[content_idx].exit == Some(0) {
        // The build is named by the tip's source key; a tip without one names its commit (R87).
        let words: Vec<&str> = ["install", &tip]
            .into_iter()
            .chain(key.as_deref())
            .collect();
        ran.push(installer(s, c, "ap", &words));
    }
    c.build_seconds = elapsed_secs(s.now(), t_build);

    // 10. Verify pair_at(..., &tip).
    let file = version(s, c);
    let printed = ran[content_idx].tarball.clone();
    let bin_handle = kept_copy(s, c, &from_sha256);
    let cnt_handle =
        if content_handle(s, c, &from, Some(content_backup_path.clone()), None).is_some() {
            Some(content_backup_path.clone())
        } else {
            content_handle(s, c, &from, printed, None)
        };
    let mut h = (bin_handle, cnt_handle);
    let mut code = first_code(&ran[content_idx..]);
    // Without a build the file cannot tell the tip from `from`, so the installers' exits count too (R89).
    let done = builds || ran[content_idx..].iter().all(|r| r.exit == Some(0));
    let (outcome, to) = if done && pair_at(s, c, &file, &tip) {
        // Activate/verify PG DDL before marking committed and closing installed.
        if let Err(e) = pg_ddl_step(s, c, PgDdlStage::Activate) {
            ds["state"] = json!("rollback_failed");
            ds["rollback_binary"] = json!(h.0);
            ds["rollback_content"] = json!(h.1);
            if let Some(build) = c.build_seconds {
                ds["build_seconds"] = json!(build);
            }
            if write_deploy_state(&c.state, &ds).is_err() {
                return Err(No(
                    "deploy_state_write_failed",
                    json!({"stage": "pg_ddl_activate_failed"}),
                ));
            }
            let p =
                json!({"install": c.rec["install"], "outcome": "failed", "to": tip, "code": e.0});
            close(s, c, &request, p, h);
            c.rec["index"]["after"] = json!(index(s, c));
            return Err(e);
        }
        // Fsync swapped binary + swapped content/ files + parent dirs strictly before writing committed.
        // On fsync or terminal marker write failure, leave marker=staging and store=running so the next
        // startup's W3a retries fsync -> committed -> close_install(installed).
        if fsync_pair_artifacts(s, c, &tip).is_err() {
            return Err(No("fsync_failed", json!({"stage": "committed"})));
        }
        ds["state"] = json!("committed");
        ds["rollback_binary"] = json!(h.0);
        ds["rollback_content"] = json!(h.1);
        if let Some(build) = c.build_seconds {
            ds["build_seconds"] = json!(build);
        }
        if write_deploy_state(&c.state, &ds).is_err() {
            return Err(No(
                "deploy_state_write_failed",
                json!({"stage": "committed"}),
            ));
        }
        ("installed", tip.as_str())
    } else {
        // Verify rollback bundle (SHA-256 + rollback-check), unconditionally restore content
        // (catches additive new skills / updated .content-paths even when tree_at(&from) appears true)
        // and binary if needed, then verify pair_at(&from) and fsync before writing rolled_back.
        let busy = ran
            .get(content_idx + 1)
            .is_some_and(|r| r.code == "install_busy");
        let rb_bin = verify_ap_backup(s, c, &ap_backup_path, &ap_backup_sha256)
            .then(|| ap_backup_path.clone());
        let rb_cnt = verify_content_backup(
            s,
            c,
            &from,
            &content_backup_path,
            Some(&content_backup_sha256),
        )
        .then(|| content_backup_path.clone())
        .or_else(|| h.1.clone());
        let content_rb_ok = if let Some(t) = &rb_cnt {
            let r = installer(s, c, "content-rollback", &["rollback", t]);
            let ok = r.exit == Some(0);
            ran.push(r);
            ok
        } else {
            false
        };
        let bin_rb_ok = if file_at(s, c, &file, &from) {
            true
        } else if let Some(b) = &rb_bin {
            let r = installer(s, c, "ap-rollback", &["rollback", b]);
            let ok = r.exit == Some(0);
            ran.push(r);
            ok
        } else {
            false
        };
        if code.is_null() {
            code = first_code(&ran[content_idx..]);
        }
        let after_file = version(s, c);
        h = (rb_bin.or(h.0), rb_cnt.or(h.1));
        if content_rb_ok && bin_rb_ok && pair_at(s, c, &after_file, &from) {
            if fsync_pair_artifacts(s, c, &from).is_err() {
                return Err(No("fsync_failed", json!({"stage": "rolled_back"})));
            }
            ds["state"] = json!("rolled_back");
            ds["rollback_binary"] = json!(h.0);
            ds["rollback_content"] = json!(h.1);
            if let Some(build) = c.build_seconds {
                ds["build_seconds"] = json!(build);
            }
            if write_deploy_state(&c.state, &ds).is_err() {
                return Err(No(
                    "deploy_state_write_failed",
                    json!({"stage": "rolled_back"}),
                ));
            }
            (
                if busy {
                    "not_started"
                } else {
                    "failed_restored"
                },
                from.as_str(),
            )
        } else {
            ds["state"] = json!("rollback_failed");
            ds["rollback_binary"] = json!(h.0);
            ds["rollback_content"] = json!(h.1);
            if let Some(build) = c.build_seconds {
                ds["build_seconds"] = json!(build);
            }
            if write_deploy_state(&c.state, &ds).is_err() {
                return Err(No(
                    "deploy_state_write_failed",
                    json!({"stage": "rollback_failed"}),
                ));
            }
            ("failed", left_at("failed", &from))
        }
    };
    // The unit files, only when the read found the pair at T (R48); then 11. the close, after the
    // read; 12. the index again.
    if outcome == "installed" {
        c.pair_installed = Some((tip.clone(), Some(from.clone())));
        c.scripts_at = Some((from.clone(), tip.clone()));
        let archive_ready = archive_scripts(s, c, &from, &tip);
        let units = units(s, c, &from, &tip, false, archive_ready);
        if code.is_null() {
            code = units;
        }
    }
    let p = json!({"install": c.rec["install"], "outcome": outcome, "to": to, "code": code});
    close(s, c, &request, p, h);
    c.rec["index"]["after"] = json!(index(s, c));
    Ok(())
}
/// `start_install` (absent members dropped); only an answer `applied` that names the created
/// attempt goes on. Local attempts also populate the call record's `install` and `attempt` (R61).
fn start(
    s: &mut impl System,
    c: &mut Call,
    host: Value,
    request: String,
    mut p: Value,
    attempt: usize,
) -> Step<Value> {
    let local = host["native_key"] == "local";
    p["host"] = host;
    drop_nulls(&mut p);
    let v = apply(s, c, "start_install", request, p)?;
    let edit = &v["result"]["edits"][0];
    let created = edit["change"] == "initial"
        && complete_id(&edit["id"])
        && edit["id"]["object_type"] == "install";
    if !created {
        return Err(store_unreadable(Value::Null));
    }
    if local {
        c.attempt_start_wall = Some(s.wall());
        c.build_seconds = None;
        (c.rec["install"], c.rec["attempt"]) = (edit["id"].clone(), json!(attempt));
        c.failed = None;
    }
    Ok(edit["id"].clone())
}
/// Every attempt of the target for one host (`None` = local VPS or legacy absent host; `Some(h)` =
/// host `h`), newest first, as the view `installs` orders them (R61).
fn attempts_for(
    s: &mut impl System,
    c: &Call,
    target: &Value,
    host: Option<&str>,
) -> Step<Vec<Value>> {
    let (all, _) = search(s, c, "install", &[("target", target.clone())])?;
    let mut filtered: Vec<Value> = all
        .into_iter()
        .filter(|a| match host {
            None => is_local_host(a),
            Some(h) => is_host(a, h),
        })
        .collect();
    filtered.sort_by_key(|a| std::cmp::Reverse((prop(a, "started_at"), prop(a, "closed_at"))));
    Ok(filtered)
}
/// The timer's limits, from the local attempts of the target newest first (README "Delivery").
fn attempts(s: &mut impl System, c: &Call, target: &Value) -> Step<Vec<Value>> {
    attempts_for(s, c, target, None)
}
/// `pair_differs`; for the timer it names the newest attempt that did not end `not_started` (exit 3).
fn differs(s: &mut impl System, c: &Call, target: &Value) -> No {
    let timer = c.r.get("by").is_none();
    let all = if timer {
        attempts(s, c, target).unwrap_or_default()
    } else {
        vec![]
    };
    let ended = |a: &&Value| !matches!(prop(a, "outcome").as_str(), "" | "not_started");
    let newest = all.iter().find(ended).map(|a| json!({"install": a["id"]}));
    No("pair_differs", newest.unwrap_or(Value::Null))
}
/// Timer attempt limits over an already-filtered, newest-first slice of attempts (R32, R41, R62).
fn limits_over(all: &[Value], tip: Option<&str>) -> Step<()> {
    let is = |a: &Value, k: &str, v: &[&str]| v.contains(&prop(a, k).as_str());
    let no = |code, a: &Value| Err(No(code, json!({"install": a["id"]})));
    let ended = ["installed", "failed_restored", "failed"];
    if let Some(a) = all.iter().find(|a| is(a, "outcome", &ended)) {
        if is(a, "outcome", &ended[1..]) {
            return no("suppressed", a);
        }
        if is(a, "kind", &["rollback"]) {
            return no("held_by_rollback", a);
        }
    }
    let Some(tip) = tip else {
        return Ok(());
    };
    let on_tip: Vec<&Value> = all
        .iter()
        .filter(|a| is(a, "kind", &["forward"]) && is(a, "commit", &[tip]))
        .collect();
    if let Some(a) = on_tip.iter().find(|a| is(a, "outcome", &ended)) {
        return no("attempt_exists", a);
    }
    let not_started: Vec<_> = on_tip
        .iter()
        .filter(|a| is(a, "outcome", &["not_started"]))
        .collect();
    match not_started.first() {
        Some(a) if not_started.len() >= 3 => no("attempts_exhausted", a),
        _ => Ok(()),
    }
}
/// With no `tip` (the pair is at T already) only the two limits that are not about T.
fn limits(s: &mut impl System, c: &Call, target: &Value, tip: Option<&str>) -> Step<()> {
    let all = attempts(s, c, target)?;
    limits_over(&all, tip)
}
/// A Lead's rollback of the newest install (README "Delivery"): the content first, the file only
/// after the content step exited 0.
fn rollback(s: &mut impl System, c: &mut Call, target: &Value) -> Step<()> {
    let file = version(s, c);
    let here = pair_commit(s, c, &file).ok_or(No("pair_differs", Value::Null))?;
    c.rec["from"] = json!(here);
    // The scripts of C, the commit this call read the pair at, before `rollback-check` (R47).
    if !checkout(s, &c.clone, &here) {
        return Err(No("fetch_failed", Value::Null));
    }
    let nothing = || No("nothing_to_roll_back", Value::Null);
    let kind = |k: &str| ("kind", json!(k));
    let (found, _) = search(
        s,
        c,
        "install",
        &[
            ("target", target.clone()),
            ("commit", json!(here)),
            kind("forward"),
        ],
    )?;
    let a = found
        .iter()
        .filter(|a| is_local_host(a) && prop(a, "outcome") == "installed");
    let a = a
        .max_by_key(|a| prop(a, "started_at"))
        .ok_or_else(nothing)?;
    let back = prop(a, "from");
    let bin = kept_copy(s, c, &prop(a, "from_sha256")).ok_or_else(nothing)?;
    let recorded = field(a, "rollback_content").as_str().map(str::to_owned);
    let tar = recorded.and_then(|t| content_handle(s, c, &back, Some(t), None));
    if tar.is_none() {
        let (one, two) = (manifest(s, c, &back), manifest(s, c, &here));
        if one.is_none() || one != two {
            return Err(nothing());
        }
    }
    c.rec["index"] = json!({"before": index(s, c), "after": null});
    let (same, _) = search(
        s,
        c,
        "install",
        &[
            ("target", target.clone()),
            ("commit", json!(back)),
            kind("rollback"),
        ],
    )?;
    let attempt = same.iter().filter(|a| is_local_host(a)).count() + 1;
    let from_sha256 = s.read(&format!("{}/ap", c.dir)).map(|b| digest(&b));
    let from_sha256 = from_sha256.map_err(|_| No("pair_differs", Value::Null))?;
    let p = json!({"target": target, "kind": "rollback", "repository": c.r["repository"], "commit": back,
        "attempt": attempt, "from": here, "from_sha256": from_sha256, "rolls_back": a["id"], "by": c.by,
        "reason": c.r["reason"]});
    let request = format!("ap.{back}.rb{attempt}");
    start(s, c, id("host", "local"), request.clone(), p, attempt)?;
    let mut ran = vec![];
    if let Some(t) = &tar {
        ran.push(installer(s, c, "content-rollback", &["rollback", t]));
    }
    let content = ran.first().map_or(Some(0), |r| r.exit);
    let outcome = if content == Some(0) {
        ran.push(installer(s, c, "ap-rollback", &["rollback", &bin]));
        let file = version(s, c);
        if pair_at(s, c, &file, &back) {
            let key = c.rec["install"]["native_key"].as_str();
            rolled_back(c, key.unwrap_or(&request), &here, &back)?;
            "installed"
        } else if pair_at(s, c, &file, &here) {
            "failed_restored"
        } else {
            "failed"
        }
    } else if let file = version(s, c)
        && pair_at(s, c, &file, &here)
    {
        if content == Some(2) {
            "not_started"
        } else {
            "failed_restored"
        }
    } else {
        "failed"
    };
    let to = if outcome == "installed" {
        back.as_str()
    } else {
        left_at(outcome, &here)
    };
    let mut code = first_code(&ran);
    if outcome == "installed" {
        c.scripts_at = Some((here.clone(), back.clone()));
        let archive_ready = archive_scripts(s, c, &here, &back);
        let units = units(s, c, &here, &back, true, archive_ready);
        if code.is_null() {
            code = units;
        }
    }
    let p = json!({"install": c.rec["install"], "outcome": outcome, "to": to, "code": code});
    let h = (kept_copy(s, c, &from_sha256), None);
    close(s, c, &request, p, h);
    c.rec["index"]["after"] = json!(index(s, c));
    Ok(())
}
/// The commit `<ONT_INSTALL_BIN_DIR>/ont --version` names (README "The engine and the schema").
fn engine_at(s: &mut impl System, c: &Call) -> Option<String> {
    let out = run(
        s,
        &format!("{}/ont", c.ont_dir),
        args(&["--version"]),
        10_000,
    )?;
    let words: Vec<&str> = out.lines().next()?.split_whitespace().collect();
    (words.len() == 3 && words[0] == "ont" && hex40(words[2])).then(|| words[2].to_owned())
}
/// The copy of the engine file whose digest is `sha` that `install-ont.sh` keeps, when it is one.
fn engine_kept(s: &impl System, c: &Call, sha: &str) -> Option<String> {
    let copy = format!("{}/install/ont.before-{}", c.ont_state, sha.get(..12)?);
    let same = s.read(&copy).is_ok_and(|b| digest(&b) == sha);
    same.then_some(copy)
}
/// Step 2 for the engine target: its running attempt, of a dead call, closed by a read of the
/// engine; at neither of its commits the engine's `rollback` once. True when the call ends here.
fn engine_dead(s: &mut impl System, c: &mut Call) -> Step<bool> {
    let target = id("installed_artifact", ENGINE);
    let filter = [("target", target), ("status", json!("running"))];
    let (running, _) = search(s, c, "install", &filter)?;
    let Some(a) = running
        .iter()
        .filter(|a| is_local_host(a))
        .max_by_key(|o| prop(o, "started_at"))
    else {
        return Ok(false);
    };
    let f = |k: &str| prop(a, k);
    let (commit, from) = (f("commit"), f("from"));
    let request = format!("ont.{commit}.{}", field(a, "attempt"));
    let running = || No("attempt_running", json!({"install": a["id"]}));
    let now = engine_at(s, c);
    let kept = engine_kept(s, c, &f("from_sha256"));
    let mut p = json!({"install": a["id"], "to": now});
    if now.as_deref() == Some(&commit) {
        (p["outcome"], p["rollback_binary"]) = (json!("installed"), json!(kept));
        drop_nulls(&mut p);
    } else if now.as_deref() == Some(&from) {
        (p["outcome"], p["code"]) = (json!("not_started"), json!("dead_call"));
    } else {
        // The rollback is this repository's installer, from the clone as it stands, with no checkout and
        // no rev-list, whatever repository the attempt names (R68).
        let script = format!("{}/engine/scripts/install-ont.sh", c.clone);
        if s.read(&script).is_err() {
            return Err(running());
        }
        c.rec["target"] = json!(ENGINE);
        c.attempt_start_wall = crate::run::parse_rfc3339(&f("started_at"))
            .map(|ep| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(ep));
        let t_build = s.now();
        let ran = vec![installer(s, c, "ont-rollback", &["rollback"])];
        c.build_seconds = elapsed_secs(s.now(), t_build);
        let now = engine_at(s, c);
        let (outcome, to) = match now.as_deref() {
            Some(v) if v == from => ("failed_restored", from.as_str()),
            Some(v) if v == commit => ("failed", commit.as_str()),
            _ => ("failed", "neither"),
        };
        let p = json!({"install": a["id"], "outcome": outcome, "to": to, "code": first_code(&ran)});
        close(s, c, &request, p, (kept, None));
        if outcome == "failed_restored" {
            match detect_store_backend(s, &pg_store_dir(c)) {
                StoreBackend::Pg if !ont_supports_pg_ddl(s, c) => {
                    c.rec["pg_ddl_readback"] = json!({"mode": "legacy_smoke"});
                }
                StoreBackend::Unknown => {
                    // M8: failure-diagnostic call site treats Unknown as false with warning.
                    c.rec["pg_ddl_readback"] = json!({"warning": "unknown_backend"});
                }
                _ => {}
            }
        }
        (c.rec["closed"], c.rec["attempt"], c.rec["from"]) = (
            json!({"install": a["id"], "outcome": outcome}),
            field(a, "attempt").clone(),
            json!(from),
        );
        c.rec["index"] = json!({"before": null, "after": index(s, c)});
        let ends = c.rec["end"] != "failed_restored";
        if !ends {
            for k in [
                "target", "install", "attempt", "from", "outcome", "to", "code",
            ] {
                c.rec[k] = record()[k].clone();
            }
            for k in ["rollback_binary", "rollback_content", "end"] {
                c.rec[k] = record()[k].clone();
            }
        }
        return Ok(ends);
    }
    if let Some(dur) = duration_since_rfc3339(s.wall(), &f("started_at")) {
        p["duration_seconds"] = json!(dur);
    }
    drop_nulls(&mut p);
    apply(s, c, "close_install", format!("{request}.close"), p.clone()).map_err(|_| running())?;
    c.rec["closed"] = json!({"install": a["id"], "outcome": p["outcome"]});
    Ok(false)
}
/// The engine at the tree id of `engine/` at T (R67): no engine clone, no fetch, no ancestor test;
/// `engine/scripts/install-ont.sh install <T>` from the clone at T, and the attempt names the repository
/// of the review of T's chain (`own`), the tree id and that review. The call ends here.
fn engine_install(
    s: &mut impl System,
    c: &mut Call,
    pin: &str,
    from: &str,
    own: Accepted,
) -> Step<()> {
    (c.rec["target"], c.rec["from"]) = (json!(ENGINE), json!(from));
    let tip = c.rec["tip"].as_str().unwrap_or_default().to_owned();
    let words = ["install".to_owned(), tip];
    engine_attempt(s, c, pin, from, own, &words)
}
/// The engine's attempt (R67): the index run, `start_install`, the installer with `words`, the read,
/// the rollback when at neither, the close, the index run.
fn engine_attempt(
    s: &mut impl System,
    c: &mut Call,
    pin: &str,
    from: &str,
    (head, review, reviews, repository): Accepted,
    words: &[String; 2],
) -> Step<()> {
    let target = id("installed_artifact", ENGINE);
    c.rec["index"] = json!({"before": index(s, c), "after": null});
    let filter = [("target", target.clone()), ("commit", json!(pin))];
    let attempt = search(s, c, "install", &filter)?
        .0
        .iter()
        .filter(|a| is_local_host(a))
        .count()
        + 1;
    let from_sha256 = s.read(&format!("{}/ont", c.ont_dir)).map(|b| digest(&b));
    let from_sha256 =
        from_sha256.map_err(|_| No("engine_differs", json!({"tip": pin, "installed": from})))?;
    let p = json!({"target": target, "kind": "forward", "repository": repository, "commit": pin,
        "attempt": attempt, "from": from, "from_sha256": from_sha256, "by": c.by, "reason": c.r["reason"],
        "head": head, "review": review, "reviews": reviews});
    let request = format!("ont.{pin}.{attempt}");
    start(s, c, id("host", "local"), request.clone(), p, attempt)?;
    let t_build = s.now();
    let mut ran = vec![installer(s, c, "ont", &[&words[0], &words[1]])];
    c.build_seconds = elapsed_secs(s.now(), t_build);
    let (outcome, to) = match engine_at(s, c) {
        Some(v) if v == pin => ("installed", pin),
        Some(v) if v == from => ("failed_restored", from),
        _ => {
            ran.push(installer(s, c, "ont-rollback", &["rollback"]));
            match engine_at(s, c) {
                Some(v) if v == from => ("failed_restored", from),
                Some(v) if v == pin => ("failed", pin),
                _ => ("failed", "neither"),
            }
        }
    };
    let p = json!({"install": c.rec["install"], "outcome": outcome, "to": to, "code": first_code(&ran)});
    let kept = engine_kept(s, c, &from_sha256);
    close(s, c, &request, p, (kept, None));
    c.rec["index"]["after"] = json!(index(s, c));
    if outcome == "installed" {
        restart_ont_serve(s, c);
    }
    Ok(())
}
/// The installed version of the work schema, as a store's answer names it.
fn store_version(s: &mut impl System, c: &Call) -> Step<Value> {
    let filter = [
        ("target", id("installed_artifact", TARGET)),
        ("status", json!("running")),
    ];
    let (_, answer) = search(s, c, "install", &filter)?;
    Ok(answer["schema"]["work"]["version"].clone())
}
/// Whether T holds `ontology/migrate` as an executable file.
/// None when the entry cannot be read: that is no answer "absent".
fn executable(s: &mut impl System, c: &Call, tip: &str) -> Option<bool> {
    let entry = git(s, c, &["ls-tree", tip, "--", "ontology/migrate"])?;
    Some(entry.starts_with("100755 blob ") && entry.trim_end().ends_with("\tontology/migrate"))
}
/// The answer of an `ont` command that answered `ok`; a schema install may take ten minutes.
fn ont_ok(s: &mut impl System, words: &[&str]) -> Option<Value> {
    let reply = s.call("ont", &args(words), &Value::Null, 600_000).ok()?;
    let v: Value = serde_json::from_slice(&reply.stdout).ok()?;
    (reply.success && v["status"] == "ok").then_some(v)
}
fn marked(c: &Call) -> bool {
    std::fs::symlink_metadata(format!("{}/{MARKER}", c.state)).is_ok()
}
/// `ontology/migrate` of T from `from` to `to`: true when it exited 0, and the marker is gone.
fn migrate(s: &mut impl System, c: &mut Call, from: u64, to: u64) -> bool {
    let store = format!("{}/ont/v2", c.ont_state);
    let ran = installer(
        s,
        c,
        "migrate",
        &[&store, &from.to_string(), &to.to_string()],
    );
    let ok = ran.exit == Some(0) && std::fs::remove_file(format!("{}/{MARKER}", c.state)).is_ok();
    c.rec["schema"]["migrate"] = json!(if ok { "ok" } else { "failed" });
    ok
}
/// Acting on the marker (README "The engine and the schema"); no marker, nothing to do.
fn marker(s: &mut impl System, c: &mut Call, tip: &str) -> Step<()> {
    if !marked(c) {
        return Ok(());
    }
    let path = format!("{}/{MARKER}", c.state);
    let m: Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    let store = store_version(s, c)?;
    let failed = No(
        "migrate_failed",
        json!({"from": m["from"], "to": m["to"], "store": store}),
    );
    match (m["from"].as_u64(), m["to"].as_u64(), store.as_u64()) {
        (Some(from), Some(_), Some(v)) if v == from => {
            std::fs::remove_file(&path).map_err(|_| failed)
        }
        (Some(from), Some(to), Some(v))
            if v == to && from < to && executable(s, c, tip) == Some(true) =>
        {
            c.rec["schema"] = json!({"from": from, "to": to, "backup": null, "migrate": "none"});
            if migrate(s, c, from, to) {
                Ok(())
            } else {
                Err(failed)
            }
        }
        _ => Err(failed),
    }
}
/// The roles file (R58): `deploy/roles.json` of T, from the clone's objects, against `roles.json` in the
/// directory of the store's path, the file the engine reads. Absent at T: nothing is written; equal bytes:
/// `same`; else the host's regular file is kept beside it as `roles.json.before-<12 hex>` and T's bytes are
/// written through a temporary name and read back. A host entry that is no regular file, or any failure, ends
/// the call `roles_install_failed` and leaves that entry as it was.
fn roles_step(s: &mut impl System, c: &mut Call, tip: &str) -> Step<()> {
    let dir = format!("{}/ont/v2", c.ont_state);
    let path = format!("{dir}/roles.json");
    let before = file_digest(&path);
    let result = roles_result(s, c, tip, &dir);
    c.rec["roles"] = json!({"before": before, "after": file_digest(&path), "result": result});
    match result {
        "failed" => Err(No("roles_install_failed", json!({ "path": path }))),
        _ => Ok(()),
    }
}
fn roles_result(s: &mut impl System, c: &Call, tip: &str, dir: &str) -> &'static str {
    const BLOB: &str = "deploy/roles.json";
    let path = format!("{dir}/roles.json");
    let Some(listed) = git(s, c, &["ls-tree", tip, "--", BLOB]) else {
        return "failed";
    };
    let listed = listed.trim_end();
    let wanted = if listed.is_empty() {
        None
    } else if listed.starts_with("100644 blob ") && listed.ends_with(&format!("\t{BLOB}")) {
        Some(())
    } else {
        return "failed";
    };
    let host = entry(&path);
    if matches!(host, Entry::Other) {
        return "failed";
    }
    if wanted.is_none() {
        return "absent";
    }
    let Some(text) = git(s, c, &["show", &format!("{tip}:{BLOB}")]) else {
        return "failed";
    };
    let bytes = text.into_bytes();
    if let Entry::File(old) = &host {
        if *old == bytes {
            return "same";
        }
        let kept = format!("roles.json.before-{}", &digest(old)[..12]);
        if !put(dir, &kept, old, 0o644) {
            return "failed";
        }
    }
    if put(dir, "roles.json", &bytes, 0o644)
        && matches!(entry(&path), Entry::File(b) if digest(&b) == digest(&bytes))
    {
        "written"
    } else {
        "failed"
    }
}
/// Resolves `--accepted-by` for a breaking schema plan (R44): explicit deliver request `by` when
/// valid for `--accepted-by`, else every first-parent merge commit on `from_commit..tip` that
/// touched `ontology/work.schema.json` must have a step-6 accepting packet review naming a unit
/// whose `ont get` has `approved_by == "lead"` and `approved_head == commit second parent`, using
/// the newest such commit's accepting review native key.
fn resolve_schema_accepted_by(
    s: &mut impl System,
    c: &Call,
    from_commit: &str,
    tip: &str,
) -> Option<String> {
    if let Some(by) =
        c.r.get("by")
            .and_then(Value::as_str)
            .filter(|b| valid_accepted_by(b))
    {
        return Some(by.to_owned());
    }
    let range = format!("{from_commit}..{tip}");
    let touched = git(s, c, &["rev-list", "--first-parent", &range, "--", SCHEMA])?;
    let commits: Vec<&str> = touched
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if commits.is_empty() {
        return None;
    }
    let mut newest_key: Option<String> = None;
    for (idx, commit) in commits.iter().enumerate() {
        let (second_parent, review) = c.step6_reviews.get(*commit)?;
        let unit = field(review, "unit");
        if !complete_id(unit) || unit["object_type"] != "unit" {
            return None;
        }
        let unit_fields = crate::review::fields(s, c.r, unit, "store_unreadable", "unit").ok()?;
        if unit_fields["approved_by"].as_str() != Some("lead")
            || unit_fields["approved_head"].as_str() != Some(second_parent.as_str())
        {
            return None;
        }
        if idx == 0 {
            let key = review["id"]["native_key"]
                .as_str()
                .filter(|k| valid_accepted_by(k))?;
            newest_key = Some(key.to_owned());
        }
    }
    newest_key
}
/// The schema from `from` up to T's `to`: plan first, verify breaking acceptance before any effect,
/// then the backup, the marker when T holds `ontology/migrate`, the install, the read back, the
/// migration (R44).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PgDdlStage {
    /// F4-3: clear intermediate DDL phases (`backfilling`, `validating_not_null`,
    /// `swapping`, `rolling_back`) before `schema_step()`.
    PreSchema,
    /// Full activation / drift-check / `held_legacy` handling.
    Activate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PgDdlOutcome {
    NotConfigured,
    Current,
    HeldLegacy,
    Activated,
    NoOp,
}

/// F4-2: Exact capability probe matching `pg check-ddl` in `ont help`.
fn ont_supports_pg_ddl(s: &mut impl System, c: &Call) -> bool {
    let ont = format!("{}/ont", c.ont_dir);
    let Some(out) = run(s, &ont, args(&["help"]), 10_000) else {
        return false;
    };
    help_lists_pg_check_ddl(&out)
}

/// W18: Exact capability probe matching `pg reconcile-indexes` in `ont help`.
fn ont_supports_pg_reconcile_indexes(s: &mut impl System, c: &Call) -> bool {
    let ont = format!("{}/ont", c.ont_dir);
    let Some(out) = run(s, &ont, args(&["help"]), 10_000) else {
        return false;
    };
    help_lists_pg_reconcile_indexes(&out)
}

pub(crate) fn help_lists_pg_command(help_stdout: &str, command: &str) -> bool {
    if let Ok(v) = serde_json::from_str::<Value>(help_stdout)
        && let Some(cmds) = v.get("commands").and_then(Value::as_array)
    {
        return cmds
            .iter()
            .any(|c| c.get("command").and_then(Value::as_str) == Some(command));
    }
    help_stdout
        .split(['"', '\'', '\n', '\r', ','])
        .any(|tok| tok.trim() == command)
}

pub(crate) fn help_lists_pg_check_ddl(help_stdout: &str) -> bool {
    help_lists_pg_command(help_stdout, "pg check-ddl")
}

pub(crate) fn help_lists_pg_reconcile_indexes(help_stdout: &str) -> bool {
    help_lists_pg_command(help_stdout, "pg reconcile-indexes")
}

fn pg_store_dir(c: &Call) -> String {
    var(&c.env, "ONT_STORE_DIR", "/var/lib/ontology-platform/ont/v2")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreBackend {
    Pg,
    Sqlite,
    Unknown,
}

const PG_ARCHIVE_TIMER: &str = "ap-store-archive.timer";
const SCHEMA_BACKUP_LOCK_WAIT_SEC: u64 = 180;

const WORK_PG_DOMAIN: PgDomainSpec = PgDomainSpec {
    domain: "work",
    database: "corpus",
    pg_schema: "work",
    reader_role: None,
};

pub(crate) fn detect_store_backend(s: &impl System, store_dir: &str) -> StoreBackend {
    let path = format!("{store_dir}/backend.json");
    match s.read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if s.path_exists(store_dir) {
                StoreBackend::Sqlite
            } else {
                StoreBackend::Unknown
            }
        }
        Err(_) => StoreBackend::Unknown,
        Ok(bytes) => {
            let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
                return StoreBackend::Unknown;
            };
            match v.get("backend").and_then(Value::as_str) {
                Some("postgresql") => StoreBackend::Pg,
                Some("sqlite") => StoreBackend::Sqlite,
                _ => StoreBackend::Unknown,
            }
        }
    }
}

struct PgDomainSpec {
    domain: &'static str,
    database: &'static str,
    pg_schema: &'static str,
    reader_role: Option<&'static str>,
}

fn pg_ddl_domains(s: &mut impl System, _c: &Call, _store_dir: &str) -> Step<Vec<PgDomainSpec>> {
    // Always manage `work`; include `corpus` when present in `corpus` DB.
    // W10C-F8: distinguish domain discovery failure from corpus not installed.
    let mut domains = vec![WORK_PG_DOMAIN];
    let reply = s
        .call(
            "docker",
            &args(&[
                "exec",
                "--user",
                "postgres",
                "ap-pg",
                "psql",
                "-U",
                "postgres",
                "-d",
                "corpus",
                "-At",
                "-c",
                "SELECT 1 FROM pg_namespace WHERE nspname = 'corpus'",
            ]),
            &Value::Null,
            15_000,
        )
        .map_err(|_| {
            No(
                "pg_ddl_failed",
                json!({"step": "discover-domains", "domain": "corpus"}),
            )
        })?;
    if reply.exit != Some(0) {
        return Err(No(
            "pg_ddl_failed",
            json!({"step": "discover-domains", "domain": "corpus", "exit": reply.exit}),
        ));
    }
    let out = String::from_utf8_lossy(&reply.stdout);
    let trimmed = out.trim();
    if trimmed == "1" {
        domains.push(PgDomainSpec {
            domain: "corpus",
            database: "corpus",
            pg_schema: "corpus",
            reader_role: Some("corpus_reader"),
        });
    } else if !trimmed.is_empty() {
        return Err(No(
            "pg_ddl_failed",
            json!({"step": "discover-domains", "domain": "corpus", "out": trimmed}),
        ));
    }
    Ok(domains)
}

fn run_ont_pg_raw(
    s: &mut impl System,
    c: &Call,
    store_dir: &str,
    spec: &PgDomainSpec,
    subcmd: &[&str],
    timeout_ms: u64,
) -> Option<(Option<i32>, String)> {
    let (program, cmd) = if spec.domain == "corpus" {
        let img = run(
            s,
            "docker",
            args(&["inspect", "ap-pg", "--format", "{{.Config.Image}}"]),
            15_000,
        )?
        .trim()
        .to_owned();
        if img.is_empty() {
            return None;
        }
        let corpus_mount = format!(
            "{}/ont-pg-corpus:/usr/local/bin/ont-pg-corpus:ro",
            c.ont_dir
        );
        let mut cmd = vec![
            "run".to_owned(),
            "--rm".to_owned(),
            "--network".to_owned(),
            "none".to_owned(),
            "--user".to_owned(),
            "999:999".to_owned(),
            "-v".to_owned(),
            "/run/ap-pg/socket:/var/run/postgresql".to_owned(),
            "-v".to_owned(),
            corpus_mount,
            "-v".to_owned(),
            "/var/lib/agent-platform/pg/ddl-backups:/var/lib/agent-platform/pg/ddl-backups:ro"
                .to_owned(),
            img,
            "/usr/local/bin/ont-pg-corpus".to_owned(),
        ];
        for part in subcmd {
            cmd.push((*part).to_owned());
        }
        cmd.extend([
            "--pg-socket-dir".to_owned(),
            "/var/run/postgresql".to_owned(),
            "--pg-port".to_owned(),
            "5432".to_owned(),
            "--pg-database".to_owned(),
            spec.database.to_owned(),
            "--pg-user".to_owned(),
            "postgres".to_owned(),
            "--pg-schema".to_owned(),
            spec.pg_schema.to_owned(),
            "--domain".to_owned(),
            spec.domain.to_owned(),
        ]);
        if let Some(rr) = spec.reader_role {
            cmd.extend(["--reader-role".to_owned(), rr.to_owned()]);
        }
        ("docker".to_owned(), cmd)
    } else {
        let ont = format!("{}/ont", c.ont_dir);
        let mut cmd = vec!["pg".to_owned()];
        for part in subcmd {
            cmd.push((*part).to_owned());
        }
        cmd.extend([
            "--sql-store".to_owned(),
            store_dir.to_owned(),
            "--domain".to_owned(),
            spec.domain.to_owned(),
        ]);
        (ont, cmd)
    };
    let reply = s.call(&program, &cmd, &Value::Null, timeout_ms).ok()?;
    let out = if !reply.stdout.is_empty() {
        String::from_utf8_lossy(&reply.stdout).into_owned()
    } else {
        String::from_utf8_lossy(&reply.bytes).into_owned()
    };
    Some((reply.exit, out))
}

fn run_ont_pg(
    s: &mut impl System,
    c: &Call,
    store_dir: &str,
    spec: &PgDomainSpec,
    subcmd: &[&str],
    timeout_ms: u64,
) -> Option<String> {
    let (exit, out) = run_ont_pg_raw(s, c, store_dir, spec, subcmd, timeout_ms)?;
    (exit == Some(0)).then_some(out)
}

fn ap_pg_backup_and_verify(
    s: &mut impl System,
    c: &Call,
    database: &str,
    pg_schema: &str,
) -> Step<(String, String)> {
    ap_pg_backup_and_verify_wait(s, c, database, pg_schema, None)
}

fn ap_pg_backup_and_verify_wait(
    s: &mut impl System,
    c: &Call,
    database: &str,
    pg_schema: &str,
    lock_wait_sec: Option<u64>,
) -> Step<(String, String)> {
    let script = format!("{}/scripts/ap-pg", c.clone);
    let mut argv = vec![
        "-I".to_owned(),
        "-B".to_owned(),
        script.clone(),
        "dump-domain".to_owned(),
        "--database".to_owned(),
        database.to_owned(),
        "--schema".to_owned(),
        pg_schema.to_owned(),
    ];
    if let Some(sec) = lock_wait_sec {
        argv.push("--lock-wait-sec".to_owned());
        argv.push(sec.to_string());
    }
    let dump_timeout_ms = if lock_wait_sec.is_some() {
        900_000
    } else {
        600_000
    };
    let dump_reply = s
        .call("/usr/bin/python3", &argv, &Value::Null, dump_timeout_ms)
        .map_err(|_| {
            No(
                "pg_ddl_failed",
                json!({"step": "dump-domain", "schema": pg_schema}),
            )
        })?;
    let dump_last = std::str::from_utf8(&dump_reply.stdout)
        .ok()
        .and_then(|txt| txt.lines().last())
        .unwrap_or_default();
    let dump_json: Value = serde_json::from_str(dump_last).map_err(|_| {
        No(
            "pg_ddl_failed",
            json!({"step": if dump_reply.success { "dump-domain-json" } else { "dump-domain" }, "schema": pg_schema}),
        )
    })?;
    if !dump_reply.success || dump_json.get("ok") != Some(&json!(true)) {
        return Err(No(
            "pg_ddl_failed",
            json!({"step": "dump-domain", "out": dump_json}),
        ));
    }
    let dump_file = dump_json
        .get("file")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            No(
                "pg_ddl_failed",
                json!({"step": "dump-domain", "out": dump_json}),
            )
        })?
        .to_owned();
    let verify_out = run(
        s,
        "/usr/bin/python3",
        args(&[
            "-I",
            "-B",
            &script,
            "verify-dump",
            "--file",
            &dump_file,
            "--database",
            database,
            "--schema",
            pg_schema,
            "--verify-restore",
        ]),
        900_000,
    )
    .ok_or_else(|| {
        No(
            "pg_ddl_failed",
            json!({"step": "verify-dump", "schema": pg_schema}),
        )
    })?;
    let verify_json: Value = serde_json::from_str(verify_out.lines().last().unwrap_or_default())
        .map_err(|_| {
            No(
                "pg_ddl_failed",
                json!({"step": "verify-dump-json", "schema": pg_schema}),
            )
        })?;
    let manifest = verify_json
        .get("manifest")
        .and_then(Value::as_str)
        .filter(|_| {
            verify_json.get("ok") == Some(&json!(true))
                && verify_json.get("staging_restore_verified") == Some(&json!(true))
        })
        .ok_or_else(|| {
            No(
                "pg_ddl_failed",
                json!({"step": "verify-dump", "out": verify_json}),
            )
        })?
        .to_owned();
    let dump_sha = verify_json
        .get("dump_sha256")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok((manifest, dump_sha))
}

pub(crate) enum CorpusDdlCap {
    Ready,
    Legacy,
    Failed,
}

pub(crate) fn classify_corpus_help(exit: Option<i32>, stdout: &str, stderr: &str) -> CorpusDdlCap {
    if exit == Some(0) && stdout.contains("check-ddl") && stderr.trim().is_empty() {
        CorpusDdlCap::Ready
    } else if exit == Some(2)
        && stdout.is_empty()
        && stderr.contains("usage: ont-pg-corpus")
        && !stderr.contains("check-ddl")
    {
        CorpusDdlCap::Legacy
    } else {
        CorpusDdlCap::Failed
    }
}

fn corpus_ddl_capability(s: &mut impl System, c: &Call) -> CorpusDdlCap {
    let bin = format!("{}/ont-pg-corpus", c.ont_dir);
    let Ok(reply) = s.call(&bin, &args(&["help"]), &Value::Null, 10_000) else {
        return CorpusDdlCap::Failed;
    };
    let stdout = String::from_utf8_lossy(&reply.stdout);
    let stderr = if reply.stdout.is_empty() {
        String::from_utf8_lossy(&reply.bytes)
    } else {
        std::borrow::Cow::Borrowed("")
    };
    classify_corpus_help(reply.exit, &stdout, &stderr)
}

fn corpus_supports_reconcile_indexes(s: &mut impl System, c: &Call) -> bool {
    let bin = format!("{}/ont-pg-corpus", c.ont_dir);
    let Ok(reply) = s.call(&bin, &args(&["help"]), &Value::Null, 10_000) else {
        return false;
    };
    let stdout = String::from_utf8_lossy(&reply.stdout);
    let stderr = if reply.stdout.is_empty() {
        String::from_utf8_lossy(&reply.bytes)
    } else {
        std::borrow::Cow::Borrowed("")
    };
    reply.exit == Some(0)
        && (stdout.contains("reconcile-indexes") || stderr.contains("reconcile-indexes"))
}

/// W18 (`M-1`, `MF-6c`, `S-1`, `S-7`): Run online `CONCURRENTLY` index
/// reconciliation for one domain during `PgDdlStage::Activate`.
/// Parent `ap` holds zero open PG connections or transactions while invoking
/// the subprocess. `busy` / `build_invalid` warn and defer for the next
/// deliver without rolling back binaries; `definition_mismatch` halts loudly.
fn reconcile_domain_indexes(
    s: &mut impl System,
    c: &Call,
    store_dir: &str,
    spec: &PgDomainSpec,
    has_cap: bool,
) -> Step<Value> {
    let skip_env = var(&c.env, "ONT_SKIP_ENGINE_INDEX_RECONCILE", "") == "1"
        || c.r
            .get("skip_engine_index_reconcile")
            .and_then(Value::as_bool)
            == Some(true);
    if skip_env {
        return Ok(json!({
            "result": "skipped_by_env",
            "opt_out": true,
        }));
    }
    if !has_cap {
        let _ = writeln!(
            std::io::stderr(),
            "ap-deliver: warning: domain={} lacks reconcile-indexes capability; skipping",
            spec.domain
        );
        return Ok(json!({
            "result": "skipped_no_capability",
        }));
    }
    let Some((exit, raw_out)) =
        run_ont_pg_raw(s, c, store_dir, spec, &["reconcile-indexes"], 330_000)
    else {
        return Err(No(
            "pg_ddl_failed",
            json!({"step": "reconcile-indexes", "domain": spec.domain, "why": "spawn_failed"}),
        ));
    };
    let parsed: Value = serde_json::from_str(raw_out.lines().last().unwrap_or_default())
        .unwrap_or_else(|_| json!({}));
    if exit == Some(0) {
        return Ok(parsed);
    }
    let code = parsed
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("reconcile_failed");
    let message = parsed
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if matches!(
        code,
        "engine_index_reconcile_busy" | "engine_index_build_invalid"
    ) {
        let _ = writeln!(
            std::io::stderr(),
            "ap-deliver: warning: domain={} engine index reconcile deferred ({code}): {message}",
            spec.domain
        );
        return Ok(json!({
            "result": "deferred",
            "code": code,
            "message": message,
        }));
    }
    Err(No(
        "pg_ddl_failed",
        json!({
            "step": "reconcile-indexes",
            "domain": spec.domain,
            "code": code,
            "message": message,
        }),
    ))
}

fn verify_legacy_rollback_state(
    s: &mut impl System,
    c: &Call,
    store_dir: &str,
    spec: &PgDomainSpec,
    expect_reason: Option<&str>,
    expect_hold: bool,
) -> Step<Value> {
    let leg_out = run_ont_pg(
        s,
        c,
        store_dir,
        spec,
        &["check-ddl", "--expect-legacy"],
        30_000,
    )
    .ok_or_else(|| {
        No(
            "pg_ddl_failed",
            json!({"step": "rollback-readback", "domain": spec.domain}),
        )
    })?;
    let leg: Value =
        serde_json::from_str(leg_out.lines().last().unwrap_or_default()).map_err(|_| {
            No(
                "pg_ddl_failed",
                json!({"step": "rollback-readback-json", "domain": spec.domain}),
            )
        })?;
    let ok = leg.get("ok").and_then(Value::as_bool) == Some(true)
        && leg.get("phase").and_then(Value::as_str) == Some("rolled_back")
        && leg.get("hot_pack_version").and_then(Value::as_u64) == Some(0)
        && leg.get("hold_auto_reactivate").and_then(Value::as_bool) == Some(expect_hold)
        && leg.get("needs_full_recompute").and_then(Value::as_bool) == Some(true)
        && expect_reason
            .is_none_or(|r| leg.get("rollback_reason").and_then(Value::as_str) == Some(r));
    if !ok {
        return Err(No(
            "pg_ddl_failed",
            json!({"step": "rollback-readback", "domain": spec.domain, "out": leg}),
        ));
    }
    Ok(leg)
}

fn run_refresh_and_verify(
    s: &mut impl System,
    c: &Call,
    store_dir: &str,
    spec: &PgDomainSpec,
    manifest: &str,
    expected_pack: Option<u64>,
) -> Step<Value> {
    let ref_out = run_ont_pg(
        s,
        c,
        store_dir,
        spec,
        &["refresh-ddl", "--verified-backup", manifest],
        1_800_000,
    )
    .ok_or_else(|| {
        No(
            "pg_ddl_failed",
            json!({"step": "refresh-ddl", "domain": spec.domain}),
        )
    })?;
    let ref_json: Value = serde_json::from_str(ref_out.lines().last().unwrap_or_default())
        .map_err(|_| {
            No(
                "pg_ddl_failed",
                json!({"step": "refresh-ddl-json", "domain": spec.domain}),
            )
        })?;
    if ref_json.get("status").and_then(Value::as_str) != Some("ok") {
        return Err(No(
            "pg_ddl_failed",
            json!({"step": "refresh-ddl", "domain": spec.domain, "out": ref_json}),
        ));
    }
    let post_out = run_ont_pg(s, c, store_dir, spec, &["check-ddl"], 30_000).ok_or_else(|| {
        No(
            "pg_ddl_failed",
            json!({"step": "post-check-ddl", "domain": spec.domain}),
        )
    })?;
    let post: Value =
        serde_json::from_str(post_out.lines().last().unwrap_or_default()).map_err(|_| {
            No(
                "pg_ddl_failed",
                json!({"step": "post-check-ddl-json", "domain": spec.domain}),
            )
        })?;
    let version_ok = match expected_pack {
        Some(want) => post.get("hot_pack_version").and_then(Value::as_u64) == Some(want),
        None => false,
    };
    if post.get("ok").and_then(Value::as_bool) != Some(true)
        || post.get("phase").and_then(Value::as_str) != Some("active")
        || !version_ok
    {
        return Err(No(
            "pg_ddl_failed",
            json!({"step": "post-check-ddl", "domain": spec.domain, "out": post}),
        ));
    }
    Ok(ref_json)
}

fn pg_ddl_step(s: &mut impl System, c: &mut Call, stage: PgDdlStage) -> Step<PgDdlOutcome> {
    let store_dir = pg_store_dir(c);
    match detect_store_backend(s, &store_dir) {
        StoreBackend::Sqlite => return Ok(PgDdlOutcome::NotConfigured),
        StoreBackend::Unknown => {
            // M8: fail closed on unreadable/corrupt/unknown backend.json.
            return Err(No("pg_ddl_failed", json!({"why": "unknown_backend"})));
        }
        StoreBackend::Pg => {}
    }
    // F4-2: Check ont capability BEFORE making ANY `ont pg` call.
    if !ont_supports_pg_ddl(s, c) {
        c.rec["pg_ddl"] = json!({
            "result": "held_legacy",
            "mode": "engine_lacks_pg",
            "readback": "legacy_smoke",
        });
        return Ok(PgDdlOutcome::HeldLegacy);
    }
    let domains = pg_ddl_domains(s, c, &store_dir)?;
    let ont_reconcile_cap =
        stage == PgDdlStage::Activate && ont_supports_pg_reconcile_indexes(s, c);
    let mut results = Vec::new();
    let mut any_activated = false;
    let mut any_held = false;
    let mut work_expected_pack: Option<u64> = None;
    for spec in &domains {
        let domain_reconcile_cap = if stage != PgDdlStage::Activate {
            false
        } else if spec.domain == "corpus" {
            corpus_supports_reconcile_indexes(s, c)
        } else {
            ont_reconcile_cap
        };
        if spec.domain == "corpus" {
            let mut cap = corpus_ddl_capability(s, c);
            if !matches!(cap, CorpusDdlCap::Ready)
                && c.r.get("rollback").is_none()
                && let Some(tip) = c.rec["tip"].as_str().map(str::to_owned)
                && hex40(&tip)
            {
                ont_pg_corpus(s, c, &tip);
                cap = corpus_ddl_capability(s, c);
            }
            match cap {
                CorpusDdlCap::Ready => {}
                CorpusDdlCap::Legacy => {
                    if c.r.get("rollback").is_some() {
                        any_held = true;
                        results.push(json!({
                            "domain": spec.domain,
                            "result": "held_legacy",
                            "mode": "corpus_lacks_pg_ddl",
                        }));
                        continue;
                    }
                    // W10C-F8: fail closed on forward delivery when corpus binary cannot report DDL version.
                    return Err(No(
                        "pg_ddl_failed",
                        json!({"step": "corpus-capability-missing", "domain": spec.domain}),
                    ));
                }
                CorpusDdlCap::Failed => {
                    return Err(No(
                        "pg_ddl_failed",
                        json!({"step": "corpus-probe", "domain": spec.domain}),
                    ));
                }
            }
            // W10C-F8: verify installed ont-pg-corpus tree matches engine_at() when known.
            if c.r.get("rollback").is_none()
                && let Some(want_tree) = engine_at(s, c)
            {
                let marker = format!("{}/ont-pg-corpus.tree", c.state);
                let got_tree = std::fs::read_to_string(&marker)
                    .ok()
                    .map(|t| t.trim().to_owned());
                if got_tree.as_deref() != Some(want_tree.as_str()) {
                    if let Some(tip) = c.rec["tip"].as_str().map(str::to_owned)
                        && hex40(&tip)
                    {
                        ont_pg_corpus(s, c, &tip);
                    }
                    let got_after = std::fs::read_to_string(&marker)
                        .ok()
                        .map(|t| t.trim().to_owned());
                    if got_after.as_deref() != Some(want_tree.as_str()) {
                        return Err(No(
                            "pg_ddl_failed",
                            json!({
                                "step": "corpus-tree-mismatch",
                                "domain": spec.domain,
                                "want_tree": want_tree,
                                "got_tree": got_after,
                            }),
                        ));
                    }
                }
            }
        }
        let chk_out =
            run_ont_pg(s, c, &store_dir, spec, &["check-ddl"], 30_000).ok_or_else(|| {
                No(
                    "pg_ddl_failed",
                    json!({"step": "check-ddl", "domain": spec.domain}),
                )
            })?;
        let mut chk: Value = serde_json::from_str(chk_out.lines().last().unwrap_or_default())
            .map_err(|_| {
                No(
                    "pg_ddl_failed",
                    json!({"step": "check-ddl-json", "domain": spec.domain}),
                )
            })?;
        // W10C-F8: enforce ont (work) and ont-pg-corpus (corpus) pack-version parity.
        if spec.domain == "work" {
            work_expected_pack = chk.get("expected_hot_pack_version").and_then(Value::as_u64);
        } else if spec.domain == "corpus"
            && let Some(want_pack) = work_expected_pack
        {
            let got_pack = chk.get("expected_hot_pack_version").and_then(Value::as_u64);
            if got_pack != Some(want_pack) {
                if c.r.get("rollback").is_none()
                    && let Some(tip) = c.rec["tip"].as_str().map(str::to_owned)
                    && hex40(&tip)
                {
                    ont_pg_corpus(s, c, &tip);
                    let re_out = run_ont_pg(s, c, &store_dir, spec, &["check-ddl"], 30_000)
                        .ok_or_else(|| {
                            No(
                                "pg_ddl_failed",
                                json!({"step": "corpus-recheck-ddl", "domain": spec.domain}),
                            )
                        })?;
                    chk = serde_json::from_str(re_out.lines().last().unwrap_or_default()).map_err(
                        |_| {
                            No(
                                "pg_ddl_failed",
                                json!({"step": "corpus-recheck-ddl-json", "domain": spec.domain}),
                            )
                        },
                    )?;
                }
                let got_after = chk.get("expected_hot_pack_version").and_then(Value::as_u64);
                if got_after != Some(want_pack) {
                    return Err(No(
                        "pg_ddl_failed",
                        json!({
                            "step": "corpus-pack-version-mismatch",
                            "domain": spec.domain,
                            "work_expected_hot_pack_version": want_pack,
                            "corpus_expected_hot_pack_version": got_after,
                        }),
                    ));
                }
            }
        }

        let phase = chk
            .get("phase")
            .and_then(Value::as_str)
            .unwrap_or("legacy_v0");
        let ok = chk.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let held = chk
            .get("hold_auto_reactivate")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let rollback_reason = chk.get("rollback_reason").and_then(Value::as_str);
        let hot_pack_version = chk
            .get("hot_pack_version")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        // W10C-F6/F8: require version-capable check-ddl metadata before any
        // automatic DDL decision so an emergency v1 binary rollback fails closed.
        let Some(expected_pack) = chk
            .get("expected_hot_pack_version")
            .and_then(Value::as_u64)
            .filter(|v| *v >= 1)
        else {
            return Err(No(
                "pg_ddl_failed",
                json!({"step": "check-ddl-missing-version-metadata", "domain": spec.domain, "field": "expected_hot_pack_version"}),
            ));
        };
        let Some(pack_upgrade_required) = chk.get("pack_upgrade_required").and_then(Value::as_bool)
        else {
            return Err(No(
                "pg_ddl_failed",
                json!({"step": "check-ddl-missing-version-metadata", "domain": spec.domain, "field": "pack_upgrade_required"}),
            ));
        };
        let Some(pack_version_newer) = chk.get("pack_version_newer").and_then(Value::as_bool)
        else {
            return Err(No(
                "pg_ddl_failed",
                json!({"step": "check-ddl-missing-version-metadata", "domain": spec.domain, "field": "pack_version_newer"}),
            ));
        };

        // W10C-F6: fail closed on binary downgrade BEFORE any mutation.
        if pack_version_newer {
            return Err(No(
                "pg_pack_version_downgrade",
                json!({
                    "domain": spec.domain,
                    "hot_pack_version": hot_pack_version,
                    "expected_hot_pack_version": expected_pack,
                    "target_pack_version": chk.get("target_pack_version"),
                }),
            ));
        }

        // W10C-F5: handle `rolling_back` BEFORE hold check so interrupted operator
        // rollbacks always finish instead of wedging `store_busy`.
        if phase == "rolling_back" {
            if rollback_reason == Some("pack_upgrade") && !held {
                let (manifest, dump_sha) =
                    ap_pg_backup_and_verify(s, c, spec.database, spec.pg_schema)?;
                let rb_out = run_ont_pg(
                    s,
                    c,
                    &store_dir,
                    spec,
                    &[
                        "rollback-ddl",
                        "--target",
                        "legacy-fields-v0",
                        "--reason",
                        "pack-upgrade",
                        "--verified-backup",
                        &manifest,
                    ],
                    600_000,
                )
                .ok_or_else(|| {
                    No(
                        "pg_ddl_failed",
                        json!({"step": "rollback-resume-pack-upgrade", "domain": spec.domain}),
                    )
                })?;
                verify_legacy_rollback_state(s, c, &store_dir, spec, Some("pack_upgrade"), false)?;
                if stage == PgDdlStage::PreSchema {
                    results.push(json!({
                        "domain": spec.domain,
                        "result": "pack_upgrade_rollback_resumed_for_schema",
                        "out": rb_out.lines().last(),
                    }));
                    continue;
                }
                let ref_json =
                    run_refresh_and_verify(s, c, &store_dir, spec, &manifest, Some(expected_pack))?;
                let engine_indexes =
                    reconcile_domain_indexes(s, c, &store_dir, spec, domain_reconcile_cap)?;
                any_activated = true;
                results.push(json!({
                    "domain": spec.domain,
                    "result": "activated",
                    "from_phase": phase,
                    "to_phase": "active",
                    "ddl_digest": ref_json["ddl_digest"],
                    "backup_manifest": manifest,
                    "backup_sha256": dump_sha,
                    "elapsed_ms": ref_json["elapsed_ms"],
                    "engine_indexes": engine_indexes,
                }));
                continue;
            }
            // Operator or legacy no-reason `rolling_back`: complete as operator rollback -> HeldLegacy.
            let rb_out = run_ont_pg(
                s,
                c,
                &store_dir,
                spec,
                &["rollback-ddl", "--target", "legacy-fields-v0"],
                600_000,
            )
            .ok_or_else(|| {
                No(
                    "pg_ddl_failed",
                    json!({"step": "rollback-resume", "domain": spec.domain}),
                )
            })?;
            verify_legacy_rollback_state(s, c, &store_dir, spec, Some("operator"), true)?;
            any_held = true;
            let engine_indexes = if stage == PgDdlStage::Activate {
                reconcile_domain_indexes(s, c, &store_dir, spec, domain_reconcile_cap)?
            } else {
                Value::Null
            };
            results.push(json!({
                "domain": spec.domain,
                "result": "held_legacy",
                "phase": "rolled_back",
                "mode": "rollback_resumed_operator",
                "out": rb_out.lines().last(),
                "engine_indexes": engine_indexes,
            }));
            continue;
        }

        // W10C-F5: operator hold wins across all non-rolling_back phases.
        if held {
            if stage == PgDdlStage::PreSchema {
                continue;
            }
            let engine_indexes =
                reconcile_domain_indexes(s, c, &store_dir, spec, domain_reconcile_cap)?;
            any_held = true;
            results.push(json!({
                "domain": spec.domain,
                "result": "held_legacy",
                "phase": phase,
                "rollback_reason": rollback_reason,
                "engine_indexes": engine_indexes,
            }));
            continue;
        }

        // W10C-F6 + W10C-F7 + W10C-F9: automated 2-step pack-version upgrade
        // (verified backup -> rollback-ddl --reason pack-upgrade -> expect-legacy check -> refresh-ddl).
        if pack_upgrade_required {
            let (manifest, dump_sha) =
                ap_pg_backup_and_verify(s, c, spec.database, spec.pg_schema)?;
            let _rb_out = run_ont_pg(
                s,
                c,
                &store_dir,
                spec,
                &[
                    "rollback-ddl",
                    "--target",
                    "legacy-fields-v0",
                    "--reason",
                    "pack-upgrade",
                    "--verified-backup",
                    &manifest,
                ],
                600_000,
            )
            .ok_or_else(|| {
                No(
                    "pg_ddl_failed",
                    json!({"step": "pack-upgrade-rollback", "domain": spec.domain}),
                )
            })?;
            verify_legacy_rollback_state(s, c, &store_dir, spec, Some("pack_upgrade"), false)?;
            if stage == PgDdlStage::PreSchema {
                results.push(json!({
                    "domain": spec.domain,
                    "result": "pack_upgrade_rolled_back_for_schema",
                    "from_phase": phase,
                    "from_pack_version": hot_pack_version,
                }));
                continue;
            }
            let ref_json =
                run_refresh_and_verify(s, c, &store_dir, spec, &manifest, Some(expected_pack))?;
            let engine_indexes =
                reconcile_domain_indexes(s, c, &store_dir, spec, domain_reconcile_cap)?;
            any_activated = true;
            results.push(json!({
                "domain": spec.domain,
                "result": "activated",
                "from_phase": phase,
                "from_pack_version": hot_pack_version,
                "to_phase": "active",
                "to_pack_version": expected_pack,
                "ddl_digest": ref_json["ddl_digest"],
                "backup_manifest": manifest,
                "backup_sha256": dump_sha,
                "elapsed_ms": ref_json["elapsed_ms"],
                "engine_indexes": engine_indexes,
            }));
            continue;
        }

        // Crash Point 2: rolled_back with rollback_reason = pack_upgrade and hold = false.
        // W10C-F9: always verify all 6 legacy rollback fields before resuming schema/refresh!
        if phase == "rolled_back" && rollback_reason == Some("pack_upgrade") {
            verify_legacy_rollback_state(s, c, &store_dir, spec, Some("pack_upgrade"), false)?;
            if stage == PgDdlStage::PreSchema {
                continue;
            }
            let (manifest, dump_sha) =
                ap_pg_backup_and_verify(s, c, spec.database, spec.pg_schema)?;
            let ref_json =
                run_refresh_and_verify(s, c, &store_dir, spec, &manifest, Some(expected_pack))?;
            let engine_indexes =
                reconcile_domain_indexes(s, c, &store_dir, spec, domain_reconcile_cap)?;
            any_activated = true;
            results.push(json!({
                "domain": spec.domain,
                "result": "activated",
                "from_phase": phase,
                "to_phase": "active",
                "to_pack_version": expected_pack,
                "ddl_digest": ref_json["ddl_digest"],
                "backup_manifest": manifest,
                "backup_sha256": dump_sha,
                "elapsed_ms": ref_json["elapsed_ms"],
                "engine_indexes": engine_indexes,
            }));
            continue;
        }

        if stage == PgDdlStage::PreSchema
            && !matches!(phase, "backfilling" | "validating_not_null" | "swapping")
        {
            continue;
        }
        if ok && phase == "active" && hot_pack_version == expected_pack {
            // M-1: Unconditionally reconcile online engine indexes on EVERY
            // Activate pass even when hot_fields ddl_digest is already current!
            let engine_indexes =
                reconcile_domain_indexes(s, c, &store_dir, spec, domain_reconcile_cap)?;
            results.push(json!({
                "domain": spec.domain,
                "result": "current",
                "phase": phase,
                "hot_pack_version": hot_pack_version,
                "ddl_digest": chk["installed_ddl_digest"],
                "engine_indexes": engine_indexes,
            }));
            continue;
        }
        let (manifest, dump_sha) = ap_pg_backup_and_verify(s, c, spec.database, spec.pg_schema)?;
        let ref_json =
            run_refresh_and_verify(s, c, &store_dir, spec, &manifest, Some(expected_pack))?;
        let engine_indexes =
            reconcile_domain_indexes(s, c, &store_dir, spec, domain_reconcile_cap)?;
        any_activated = true;
        results.push(json!({
            "domain": spec.domain,
            "result": "activated",
            "from_phase": phase,
            "to_phase": "active",
            "to_pack_version": expected_pack,
            "ddl_digest": ref_json["ddl_digest"],
            "backup_manifest": manifest,
            "backup_sha256": dump_sha,
            "elapsed_ms": ref_json["elapsed_ms"],
            "engine_indexes": engine_indexes,
        }));
    }
    if stage == PgDdlStage::PreSchema {
        if !results.is_empty() {
            c.rec["pg_ddl_pre_schema"] = json!(results);
        }
        return Ok(PgDdlOutcome::NoOp);
    }
    c.rec["pg_ddl"] = json!({
        "status": if any_activated { "activated" } else if any_held { "held_legacy" } else { "current" },
        "domains": results,
    });
    Ok(if any_activated {
        PgDdlOutcome::Activated
    } else if any_held {
        PgDdlOutcome::HeldLegacy
    } else {
        PgDdlOutcome::Current
    })
}

fn schema_step(
    s: &mut impl System,
    c: &mut Call,
    from_commit: &str,
    tip: &str,
    from: u64,
    to: u64,
) -> Step<()> {
    c.rec["schema"] = json!({
        "from": from,
        "to": to,
        "backup": null,
        "backup_manifest": null,
        "backup_sha256": null,
        "backup_error": null,
        "migrate": "none",
        "breaking": null,
        "plan_sha256": null,
        "accepted_by": null,
    });
    let failed = |store: Value| {
        No(
            "schema_install_failed",
            json!({"from": from, "to": to, "store": store}),
        )
    };
    // Whether a migration is owed is read before any effect: unreadable is not "absent".
    let owed = executable(s, c, tip).ok_or_else(|| failed(json!(from)))?;
    let schema_path = format!("{}/{SCHEMA}", c.clone);
    let plan = ont_ok(s, &["schema", "plan", &schema_path]).ok_or_else(|| failed(json!(from)))?;
    let breaking = plan["breaking"]
        .as_bool()
        .ok_or_else(|| failed(json!(from)))?;
    let plan_sha256 = plan["plan_sha256"]
        .as_str()
        .filter(|d| hex64(d))
        .ok_or_else(|| failed(json!(from)))?
        .to_owned();
    let uncovered = plan["uncovered"]
        .as_array()
        .ok_or_else(|| failed(json!(from)))?;
    c.rec["schema"]["breaking"] = json!(breaking);
    c.rec["schema"]["plan_sha256"] = json!(plan_sha256);
    let accepted_by = if breaking {
        if !uncovered.is_empty() {
            return Err(No(
                "schema_install_failed",
                json!({
                    "from": from,
                    "to": to,
                    "store": from,
                    "plan_sha256": plan_sha256,
                    "uncovered": uncovered,
                }),
            ));
        }
        let Some(key) = resolve_schema_accepted_by(s, c, from_commit, tip) else {
            return Err(No(
                "schema_install_failed",
                json!({
                    "from": from,
                    "to": to,
                    "store": from,
                    "plan_sha256": plan_sha256,
                    "why": "plan_not_accepted",
                }),
            ));
        };
        c.rec["schema"]["accepted_by"] = json!(key);
        Some(key)
    } else {
        None
    };
    match detect_store_backend(s, &pg_store_dir(c)) {
        StoreBackend::Pg => {
            // M1/M2: explicit match (never `?`), keep `backup_manifest` distinct from `backup`,
            // paired with `backup_sha256` (dump sha256) matching `pg_ddl_step`.
            match ap_pg_backup_and_verify_wait(
                s,
                c,
                WORK_PG_DOMAIN.database,
                WORK_PG_DOMAIN.pg_schema,
                Some(SCHEMA_BACKUP_LOCK_WAIT_SEC),
            ) {
                Ok((manifest, dump_sha)) => {
                    c.rec["schema"]["backup_manifest"] = json!(manifest);
                    c.rec["schema"]["backup_sha256"] = json!(dump_sha);
                }
                Err(err) => {
                    // M2: preserve inner ap-pg error code (e.g. lock_timeout, lock_busy, pg_dump_failed).
                    let inner = err
                        .1
                        .get("out")
                        .and_then(|o| o.get("error"))
                        .and_then(Value::as_str)
                        .unwrap_or(err.0);
                    c.rec["schema"]["backup_error"] = json!(inner);
                    return Err(No(
                        "schema_install_failed",
                        json!({
                            "from": from,
                            "to": to,
                            "store": from,
                            "why": "backup_failed",
                            "backup_error": inner,
                        }),
                    ));
                }
            }
        }
        StoreBackend::Unknown => {
            return Err(No(
                "schema_install_failed",
                json!({
                    "from": from,
                    "to": to,
                    "store": from,
                    "why": "unknown_backend",
                }),
            ));
        }
        StoreBackend::Sqlite => {
            let backup = ont_ok(s, &["backup"]).and_then(|v| {
                if let Some(files) = v["result"]["files"].as_array() {
                    files
                        .iter()
                        .find(|f| f["domain"] == "work")
                        .or_else(|| files.first())
                        .and_then(|f| f["path"].as_str())
                        .map(str::to_owned)
                } else {
                    v["result"]["path"].as_str().map(str::to_owned)
                }
            });
            c.rec["schema"]["backup"] = json!(backup.ok_or_else(|| failed(json!(from)))?);
        }
    }
    let pending = json!({"from": from, "to": to}).to_string();
    if owed && write(&format!("{}/{MARKER}", c.state), pending.as_bytes()).is_err() {
        return Err(failed(json!(from)));
    }
    let clone = c.clone.clone();
    let mut words = vec![
        "schema", "install", "--from", &clone, "--commit", tip, "--path", SCHEMA,
    ];
    if let Some(ref key) = accepted_by {
        words.push("--accepted-by");
        words.push(key);
    }
    let installed = ont_ok(s, &words).is_some();
    let store = store_version(s, c).unwrap_or(Value::Null);
    if !installed || store != to {
        return Err(failed(store));
    }
    if owed && !migrate(s, c, from, to) {
        let detail = json!({"from": from, "to": to, "store": store});
        return Err(No("migrate_failed", detail));
    }
    restart_ont_serve(s, c);
    Ok(())
}
/// Restart `ont-serve.service` when installed under `c.units` so it reloads the updated `ont`
/// binary or schema cleanly.
fn restart_ont_serve(s: &mut impl System, c: &Call) {
    if matches!(
        entry(&format!("{}/ont-serve.service", c.units)),
        Entry::File(_)
    ) {
        let _ = systemctl(s, &["try-restart", "ont-serve.service"]);
    }
}
/// One command of the fast-forward on a checkout (`specs/ap/deliver.md` R3): `git` with no optional
/// lock, no hook and no automatic maintenance; the stdout of a command that exited 0 within `ms`.
fn at(s: &mut impl System, path: &str, words: &[&str], ms: u64) -> Option<String> {
    let mut argv = args(&[
        "--no-optional-locks",
        "-C",
        path,
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=false",
    ]);
    argv.extend(args(words));
    run(s, "git", argv, ms)
}
/// The commit `spec` names in the checkout: 40 hex digits.
fn commit_at(s: &mut impl System, path: &str, spec: &str) -> Option<String> {
    let out = at(s, path, &["rev-parse", "--verify", spec], 30_000)?;
    Some(out.trim_end().to_owned()).filter(|c| hex40(c))
}
/// The steps of one checkout (R3); `from` and `to` are the record's, set where the steps read them.
fn steps(
    s: &mut impl System,
    path: &str,
    from: &mut Option<String>,
    to: &mut Option<String>,
) -> &'static str {
    let line = |o: Option<String>| o.map(|o| o.strip_suffix('\n').unwrap_or(&o).to_owned());
    let top = line(at(s, path, &["rev-parse", "--show-toplevel"], 30_000));
    if top.as_deref() != Some(path) {
        return "not_a_checkout";
    }
    let branch = line(at(
        s,
        path,
        &["symbolic-ref", "--short", "-q", "HEAD"],
        30_000,
    ));
    if branch.as_deref() != Some("main") {
        return "not_on_main";
    }
    match at(
        s,
        path,
        &["status", "--porcelain", "--untracked-files=no"],
        30_000,
    ) {
        None => return "git_failed",
        Some(changes) if !changes.is_empty() => return "dirty",
        Some(_) => {}
    }
    let refspec = "+refs/heads/main:refs/remotes/origin/main";
    let fetch = ["fetch", "--quiet", "--no-tags", "origin", refspec];
    if at(s, path, &fetch, 60_000).is_none() {
        return "fetch_failed";
    }
    *from = commit_at(s, path, "HEAD^{commit}");
    let Some(head) = from.clone() else {
        return "git_failed";
    };
    let Some(tip) = commit_at(s, path, "refs/remotes/origin/main^{commit}") else {
        return "git_failed";
    };
    if head == tip {
        *to = Some(head);
        return "current";
    }
    if at(
        s,
        path,
        &["merge-base", "--is-ancestor", &head, &tip],
        30_000,
    )
    .is_none()
    {
        return "diverged";
    }
    // The read after the merge decides, whatever the merge's exit.
    let _ = at(s, path, &["merge", "--ff-only", "--quiet", &tip], 600_000);
    *to = commit_at(s, path, "HEAD^{commit}");
    if to.as_deref() == Some(tip.as_str()) {
        "forwarded"
    } else {
        "git_failed"
    }
}
/// The record's row of one checkout.
fn forward(s: &mut impl System, path: &str) -> Value {
    let (mut from, mut to) = (None, None);
    let result = steps(s, path, &mut from, &mut to);
    json!({"path": path, "from": from, "to": to, "result": result})
}
/// The configuration files (`specs/ap/deliver.md` R53 to R57): the clone of the operations repository
/// at its fetched tip E, the merges after its `HEAD` F judged by the rule of step 6, the checkout of E,
/// then its installer `scripts/install-etc.sh`: `check`, and unless that answered the host at an E
/// already checked out, `install` and `check` again. The record's member `etc`; it changes nothing
/// else of the record, the pair or the store.
fn configuration(s: &mut impl System, c: &mut Call) -> Value {
    if c.etc_same {
        return same_repository(s, c);
    }
    let e = &c.r["etc"];
    let repository = e["repository"].as_str().unwrap_or_default().to_owned();
    let url = e["url"].as_str().unwrap_or_default().to_owned();
    let clone = c.etc.clone().unwrap_or_default();
    let mut out = json!({"repository": repository, "from": null, "tip": null,
        "result": "fetch_failed", "code": null, "detail": null});
    let commit = |o: Option<String>| o.map(|t| t.trim().to_owned()).filter(|t| hex40(t));
    if run(s, "git", args(&["init", "--quiet", &clone]), 30_000).is_none() {
        return out;
    }
    let from = commit(git_at(
        s,
        &clone,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    ));
    out["from"] = json!(from);
    let fetched = git_at(s, &clone, &["config", "remote.origin.url", &url]).is_some()
        && git_at(s, &clone, &["config", "remote.origin.fetch", MAIN]).is_some()
        && git_at(
            s,
            &clone,
            &["fetch", "--quiet", "--no-tags", "origin", MAIN],
        )
        .is_some();
    let read = || ["rev-parse", "--verify", "refs/remotes/origin/main^{commit}"];
    let tip = if fetched {
        commit(git_at(s, &clone, &read()))
    } else {
        None
    };
    let Some(tip) = tip else {
        return out;
    };
    out["tip"] = json!(tip);
    // The merges after F up to E, or E alone from its first parent for a new clone.
    if from.as_deref() != Some(tip.as_str()) {
        let base = match &from {
            Some(f) => Ok(f.clone()),
            None => {
                let line = git_at(s, &clone, &["rev-list", "--parents", "-n", "1", &tip]);
                let Some(line) = line else {
                    return out;
                };
                let words: Vec<&str> = line.split_whitespace().collect();
                match words.get(1) {
                    Some(parent) => Ok((*parent).to_owned()),
                    None => Err(No(
                        "not_accepted",
                        json!({"commit": tip, "why": "not_a_merge"}),
                    )),
                }
            }
        };
        let chain = Chain {
            clone: &clone,
            repository: &repository,
            past: vec![],
            code: "not_accepted",
        };
        match base.and_then(|b| accepted(s, c, &chain, &b, &tip, None, None)) {
            Ok(_) => {}
            Err(No("store_unreadable", _)) => {
                (out["result"], out["code"]) = (json!("failed"), json!("store_unreadable"));
                return out;
            }
            Err(No(_, detail)) => {
                (out["result"], out["detail"]) = (json!("not_accepted"), detail);
                return out;
            }
        }
    }
    // No program of the clone runs before its tree is at E (R47).
    if !checkout(s, &clone, &tip) {
        return out;
    }
    let (result, code) = programs(s, c, from.as_deref(), &tip);
    (out["result"], out["code"]) = (json!(result), code);
    out
}
/// The configuration step of an `etc` that names the delivered repository (R71 to R74): E is the tip T
/// of this call, F the last `etc.tip` a same-repository call recorded (`<state>/etc.tip`), no clone
/// but the repository's own, no fetch and no judgement of its own (T's chain was judged); the clone is
/// checked out at T when its `HEAD` is not T, then `host/scripts/install-etc.sh` runs as R56 says.
fn same_repository(s: &mut impl System, c: &mut Call) -> Value {
    let file = format!("{}/{ETC_TIP}", c.state);
    let from = std::fs::read_to_string(&file)
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| hex40(t));
    let tip = c.rec["tip"]
        .as_str()
        .filter(|t| hex40(t))
        .map(str::to_owned);
    let mut out = json!({"repository": c.r["etc"]["repository"], "from": from, "tip": tip,
        "result": "fetch_failed", "code": null, "detail": null});
    let Some(tip) = tip else {
        return out;
    };
    // F follows every call that records a tip, so that a call whose record has `etc` null keeps it.
    let _ = write(&file, format!("{tip}\n").as_bytes());
    let clone = c.clone.clone();
    let head = git_at(s, &clone, &["rev-parse", "--verify", "HEAD^{commit}"]);
    let at_tip = head.is_some_and(|h| h.trim() == tip);
    // No program of the clone runs before its tree is at T (R47).
    if !at_tip && !checkout(s, &clone, &tip) {
        return out;
    }
    let (result, code) = programs(s, c, from.as_deref(), &tip);
    (out["result"], out["code"]) = (json!(result), code);
    out
}
/// The programs of the configuration step (R56): `check <E>`; when it exits 0 and E is F nothing more,
/// else on exit 0 or 1 `install <E>` and `check <E>` again. The result the last `check` decides (R57)
/// and the first code of the rows.
fn programs(
    s: &mut impl System,
    c: &mut Call,
    from: Option<&str>,
    tip: &str,
) -> (&'static str, Value) {
    let first = installer(s, c, "etc-check", &["check", tip]);
    let new = from != Some(tip);
    let mut ran = vec![];
    let mut installed = false;
    let goes_on = match first.exit {
        Some(0) => new,
        Some(1) => true,
        _ => false,
    };
    ran.push(first);
    if goes_on {
        let install = installer(s, c, "etc", &["install", tip]);
        installed = install.exit == Some(0);
        ran.push(install);
        ran.push(installer(s, c, "etc-check", &["check", tip]));
    }
    // The last `check` decides, never the exit of `install`.
    let result = match ran.last().and_then(|r| r.exit) {
        Some(0) if installed => "installed",
        Some(0) => "same",
        Some(1) => "differs",
        _ => "failed",
    };
    (result, first_code(&ran))
}

fn scratch_file(dir: &Path) -> Option<File> {
    use std::os::unix::fs::OpenOptionsExt;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..16 {
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = dir.join(format!(".ap-ts-{pid}-{n}.tmp"));
        if let Ok(f) = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&p)
        {
            let _ = std::fs::remove_file(&p);
            return Some(f);
        }
    }
    None
}

/// Runs `tailscale <tailscale_args...>` via `System::launch` with only `TAILSCALE_ENV` and a hard
/// deadline (`specs/ap/deliver.md` R62, `specs/ap/check.md` R4/R7, `specs/ap/watch.md` R33).
/// Returns `Some((success, stdout, stderr))`, or `None` when spawn failed or the deadline elapsed.
pub(crate) fn tailscale_run(
    s: &mut impl System,
    env: &[(String, String)],
    cwd: &str,
    tailscale_args: &[&str],
    stdin: Option<&[u8]>,
    ms: u64,
    scratch: &Path,
) -> Option<(bool, String, String)> {
    let stdin_file = match stdin {
        Some(bytes) => {
            let mut f = scratch_file(scratch)?;
            f.write_all(bytes).ok()?;
            f.rewind().ok()?;
            f
        }
        None => File::open("/dev/null").ok()?,
    };
    let out = scratch_file(scratch)?;
    let err = scratch_file(scratch)?;
    let files = [stdin_file, out.try_clone().ok()?, err.try_clone().ok()?];
    let ts_env: Vec<(String, String)> = env
        .iter()
        .filter(|(k, _)| crate::check::TAILSCALE_ENV.contains(&k.as_str()))
        .cloned()
        .collect();
    let mut argv = Vec::with_capacity(tailscale_args.len() + 1);
    argv.push("tailscale".to_owned());
    argv.extend(tailscale_args.iter().map(|a| (*a).to_owned()));
    let launched = {
        // Every launch of a System runs under the process-wide launch lock (see `host::LAUNCH`).
        let _launching = crate::host::LAUNCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.launch(&argv, &ts_env, cwd, files)
    };
    let mut child = launched.ok()?;
    let pid = child.id();
    let deadline = s.now() + std::time::Duration::from_millis(ms);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if s.now() < deadline => s.pause(std::time::Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    s.launched_finished(pid);
    let status = status?;
    let read_capped = |mut f: File| -> String {
        let mut b = vec![];
        let _ = f.rewind().and_then(|()| f.take(LIMIT).read_to_end(&mut b));
        String::from_utf8_lossy(&b).into_owned()
    };
    Some((status.success(), read_capped(out), read_capped(err)))
}

/// Runs `tailscale ssh <ssh> <cmd>` via `System::launch` with only `TAILSCALE_ENV` and a hard
/// deadline (`specs/ap/deliver.md` R62, `specs/ap/watch.md` R33). Returns `Some((success, stdout,
/// stderr))`, or `None` when spawn failed or the deadline elapsed.
pub(crate) fn tailscale_ssh(
    s: &mut impl System,
    call: &SshCall<'_>,
) -> Option<(bool, String, String)> {
    tailscale_run(
        s,
        call.env,
        call.cwd,
        &["ssh", call.ssh, call.cmd],
        call.stdin,
        call.ms,
        call.scratch,
    )
}

fn ont_version_commit(out: &str) -> Option<String> {
    let words: Vec<&str> = out.lines().next()?.split_whitespace().collect();
    (words.len() == 3 && words[0] == "ont" && hex40(words[2])).then(|| words[2].to_owned())
}

fn ont_local_env(
    s: &mut impl System,
    env: &[(String, String)],
) -> Option<(Vec<u8>, String, String)> {
    let dir = var(env, "ONT_INSTALL_BIN_DIR", "/usr/local/bin");
    let path = format!("{dir}/ont");
    let bytes = s.read(&path).ok()?;
    let sha = digest(&bytes);
    let out = run(s, &path, args(&["--version"]), 10_000)?;
    let commit = ont_version_commit(&out)?;
    Some((bytes, sha, commit))
}

enum RemoteOnt {
    Absent,
    NotRegular,
    Present {
        sha256: String,
        commit: Option<String>,
    },
}

fn pc_probe_with(
    s: &mut impl System,
    env: &[(String, String)],
    scratch: &Path,
    target: &RemoteTarget,
) -> Option<RemoteOnt> {
    let cmd = format!(
        "sh -c {} ap-deliver-pc-probe {}",
        crate::check::quote(PC_PROBE_SCRIPT),
        crate::check::quote(&target.bin)
    );
    let cwd = scratch.to_str().unwrap_or("/");
    let (ok, out, _) = tailscale_ssh(
        s,
        &SshCall {
            env,
            cwd,
            ssh: &target.ssh,
            cmd: &cmd,
            stdin: None,
            ms: PC_PROBE_MS,
            scratch,
        },
    )?;
    if !ok {
        return None;
    }
    let mut lines = out.lines();
    let first = lines.next()?.trim();
    if first == "ABSENT" {
        return Some(RemoteOnt::Absent);
    }
    if first == "NOT_REGULAR" {
        return Some(RemoteOnt::NotRegular);
    }
    let sha = first.strip_prefix("SHA256 ")?.trim();
    if !hex64(sha) {
        return None;
    }
    let ver = lines
        .next()
        .and_then(|l| l.strip_prefix("VERSION "))
        .and_then(ont_version_commit);
    Some(RemoteOnt::Present {
        sha256: sha.to_owned(),
        commit: ver,
    })
}

/// Closes running `install` attempts of `/usr/local/bin/ont` whose `host` is neither `local` nor
/// absent (R61). When `only_host` is `Some(h)`, closes only running attempts of host `h`.
fn reconcile_dead_remote(
    s: &mut impl System,
    store_req: &Value,
    env: &[(String, String)],
    scratch: &Path,
    targets: &[&RemoteTarget],
    only_host: Option<&str>,
) -> Step<()> {
    let target = id("installed_artifact", ENGINE);
    let filter = [("target", target), ("status", json!("running"))];
    let (running, _) = search_req(s, store_req, "install", &filter)?;
    let dead_pc: Vec<Value> = running
        .into_iter()
        .filter(|a| {
            host_key(a).is_some_and(|h| h != "local" && only_host.is_none_or(|want| h == want))
        })
        .collect();
    if dead_pc.is_empty() {
        return Ok(());
    }
    let zeros = "0".repeat(40);
    let mut probed: HashMap<String, Option<RemoteOnt>> = HashMap::new();
    let mut local_ont: Option<Option<(String, String)>> = None;
    for a in &dead_pc {
        let Some(host) = host_key(a) else { continue };
        let (commit, from, from_sha) = (prop(a, "commit"), prop(a, "from"), prop(a, "from_sha256"));
        let request = format!("pc.{host}.{commit}.{}", field(a, "attempt"));
        let mut p = json!({"install": a["id"]});
        let matches_req = targets.iter().copied().find(|t| t.host == host);
        if let Some(remote) = matches_req {
            let probe = probed
                .entry(host.to_owned())
                .or_insert_with(|| pc_probe_with(s, env, scratch, remote));
            let local = &*local_ont
                .get_or_insert_with(|| ont_local_env(s, env).map(|(_, sha, ver)| (sha, ver)));
            let at_commit = matches!(
                (&*probe, local),
                (
                    Some(RemoteOnt::Present { sha256, commit: Some(rc) }),
                    Some((lsha, lcommit)),
                ) if *rc == commit && *lcommit == commit && sha256 == lsha
            );
            let at_from = match &*probe {
                Some(RemoteOnt::Absent) => from == zeros && from_sha.is_empty(),
                Some(RemoteOnt::Present { sha256, commit: rc }) => {
                    if from == zeros {
                        !from_sha.is_empty() && *sha256 == from_sha
                    } else {
                        rc.as_deref() == Some(from.as_str())
                            && (from_sha.is_empty() || *sha256 == from_sha)
                    }
                }
                _ => false,
            };
            if at_commit {
                (p["outcome"], p["to"]) = (json!("installed"), json!(commit));
            } else if at_from {
                (p["outcome"], p["code"], p["to"]) =
                    (json!("not_started"), json!("dead_call"), json!(from));
            } else {
                (p["outcome"], p["code"], p["to"]) =
                    (json!("failed"), json!("dead_call"), json!("neither"));
            }
        } else {
            (p["outcome"], p["code"], p["to"]) =
                (json!("failed"), json!("dead_call"), json!("neither"));
        }
        if let Some(dur) = duration_since_rfc3339(s.wall(), &prop(a, "started_at")) {
            p["duration_seconds"] = json!(dur);
        }
        drop_nulls(&mut p);
        apply_req(s, store_req, "close_install", format!("{request}.close"), p)
            .map_err(|_| No("attempt_running", json!({"install": a["id"]})))?;
    }
    Ok(())
}

/// Step 2 for remote (`pc`/`cloud`) install attempts (R61): closes every running `install` attempt
/// of `/usr/local/bin/ont` whose `host` is neither `local` nor absent, so `install_running` never
/// deadlocks local VPS delivery or a new remote push.
fn pc_dead(s: &mut impl System, c: &mut Call) -> Step<()> {
    let mut targets: Vec<&RemoteTarget> = Vec::new();
    if let Some(pc) = c.pc.as_ref() {
        targets.push(pc);
    }
    if let Some(stage) = c.pc_stage.as_ref() {
        targets.push(stage);
    }
    if let Some(cloud) = c.cloud.as_ref() {
        targets.push(cloud);
    }
    reconcile_dead_remote(s, c.r, &c.env, Path::new(&c.state), &targets, None)
}

/// Resolves the closed accepting packet review for the engine's id `pin` (R63, R69): the newest closed
/// `installed` attempt of `/usr/local/bin/ont` on host `local` at `pin` gives its `head`, `review` and
/// `reviews`. Without one, returns the exact blocking constraint code (`no_local_installed_attempt` or
/// `local_attempt_missing_review`) and makes no rev-list of any clone.
fn pc_accepted(same_commit: &[Value]) -> Result<Accepted, &'static str> {
    let mut local_installed: Vec<&Value> = same_commit
        .iter()
        .filter(|a| {
            is_local_host(a) && prop(a, "status") == "closed" && prop(a, "outcome") == "installed"
        })
        .collect();
    if local_installed.is_empty() {
        return Err("no_local_installed_attempt");
    }
    local_installed
        .sort_by_key(|a| std::cmp::Reverse((prop(a, "started_at"), prop(a, "closed_at"))));
    local_installed
        .into_iter()
        .find_map(|a| {
            let head = prop(a, "head");
            let review = field(a, "review");
            (hex40(&head) && complete_id(review)).then(|| {
                let reviews: Vec<Value> = field(a, "reviews")
                    .as_array()
                    .filter(|v| !v.is_empty())
                    .cloned()
                    .unwrap_or_else(|| vec![review.clone()]);
                (head, review.clone(), reviews, prop(a, "repository"))
            })
        })
        .ok_or("local_attempt_missing_review")
}

/// Starts a remote `install` attempt (non-local `host`), returning its created `install` id.
fn start_remote(
    s: &mut impl System,
    store_req: &Value,
    host: Value,
    request: String,
    mut p: Value,
) -> Step<Value> {
    p["host"] = host;
    drop_nulls(&mut p);
    let v = apply_req(s, store_req, "start_install", request, p)?;
    let edit = &v["result"]["edits"][0];
    let created = edit["change"] == "initial"
        && complete_id(&edit["id"])
        && edit["id"]["object_type"] == "install";
    if !created {
        return Err(store_unreadable(Value::Null));
    }
    Ok(edit["id"].clone())
}

/// Returns true when the newest ended `install` attempt on a remote host left that host at `pin`,
/// so no new engine push (Plan) is needed after waking it (`palantir/docs/apollo/core/plans-and-constraints.md:170-173`).
fn ended_attempt_left_host_at(attempt: &Value, pin: &str) -> bool {
    if pin.bytes().all(|b| b == b'0') {
        return false;
    }
    let outcome = prop(attempt, "outcome");
    let to = prop(attempt, "to");
    match outcome.as_str() {
        "installed" => {
            if !to.is_empty() {
                to == pin
            } else {
                prop(attempt, "commit") == pin
            }
        }
        "failed_restored" => {
            if !to.is_empty() {
                to == pin
            } else {
                prop(attempt, "from") == pin
            }
        }
        _ => false,
    }
}

/// Returns the timer limit refusal code when automatic pushes of `pin` to remote `host` are
/// currently suppressed over all `host` install attempts (`limits_over(&on_host, Some(pin))`,
/// covering `suppressed`, `held_by_rollback`, `attempts_exhausted`, and `attempt_exists`), ONLY
/// when a push would actually be needed — returning `None` when the newest ended attempt on `host`
/// left the host at `pin` (whether `installed` at `pin` or `failed_restored` back to `pin`), so a
/// stopped cloud VM that already holds `pin` still wakes (`specs/ap/check.md` R4, R19;
/// `specs/ap/deliver.md` R41).
pub(crate) fn remote_pin_suppressed(
    s: &mut impl System,
    store_req: &Value,
    host: &str,
    pin: &str,
) -> Option<&'static str> {
    let target = id("installed_artifact", ENGINE);
    let Ok((all, _)) = search_req(s, store_req, "install", &[("target", target)]) else {
        return None;
    };
    let mut on_host: Vec<Value> = all.into_iter().filter(|a| is_host(a, host)).collect();
    on_host.sort_by_key(|a| std::cmp::Reverse((prop(a, "started_at"), prop(a, "closed_at"))));
    let ended = ["installed", "failed_restored", "failed"];
    if on_host
        .iter()
        .find(|a| ended.contains(&prop(a, "outcome").as_str()))
        .is_some_and(|newest| ended_attempt_left_host_at(newest, pin))
    {
        return None;
    }
    match limits_over(&on_host, Some(pin)) {
        Ok(()) => None,
        Err(No(code, _)) => Some(code),
    }
}

/// Shared reviewed-attempt gated remote engine push (`specs/ap/deliver.md` R62, R63, R69),
/// used by `ap deliver` (for `pc` and `cloud`) and by `ap check` when waking `cloud` whose
/// engine differs (`specs/ap/check.md` R19). Never starts a stopped instance.
pub(crate) fn push_remote_engine(s: &mut impl System, req: &RemotePush<'_>) -> Value {
    let target_host = req.target;
    let unreach_code = if req.label == "cloud" {
        "cloud_unreachable"
    } else {
        "pc_unreachable"
    };
    let push_fail_code = if req.label == "cloud" {
        "cloud_push_failed"
    } else {
        "pc_push_failed"
    };
    let make =
        |from: Value, to: Value, sha256: Value, install: Value, result: &str, code: Value| {
            json!({
                "host": target_host.host,
                "target": target_host.bin,
                "from": from,
                "to": to,
                "sha256": sha256,
                "install": install,
                "result": result,
                "code": code,
            })
        };
    // Active holds targeting `req.label` (`pc` for `pc` and `pc_stage`, `cloud` for `cloud`) skip
    // the remote SSH push before probing or starting an install, for both `ap deliver` and
    // `ap check`'s direct `push_remote_engine` call; unreadable/missing store fails open (same
    // convention as `check.rs` and `watch/detect.rs`).
    if crate::store::host_active_holds(s, req.store_req["store"].as_str(), req.label)
        .is_ok_and(|n| n > 0)
    {
        return make(
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            "held",
            json!("pc_held"),
        );
    }
    let Some((ont_bytes, local_sha, pin)) = ont_local_env(s, req.env) else {
        return make(
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            "failed",
            json!("engine_unreadable"),
        );
    };
    if let Some(want) = req.expected_pin
        && want != pin
    {
        return make(
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            "failed",
            json!("engine_differs"),
        );
    }
    if req.close_dead_first
        && reconcile_dead_remote(
            s,
            req.store_req,
            req.env,
            req.scratch,
            &[target_host],
            Some(&target_host.host),
        )
        .is_err()
    {
        return make(
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            "store_unreadable",
            json!("store_unreadable"),
        );
    }
    let Some(remote) = pc_probe_with(s, req.env, req.scratch, target_host) else {
        return make(
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            "unreachable",
            json!(unreach_code),
        );
    };
    let (remote_sha, remote_commit) = match remote {
        RemoteOnt::Present { sha256, commit } => (Some(sha256), commit),
        RemoteOnt::Absent | RemoteOnt::NotRegular => (None, None),
    };
    if remote_sha.as_deref() == Some(local_sha.as_str())
        && remote_commit.as_deref() == Some(pin.as_str())
    {
        return make(
            json!(pin),
            json!(pin),
            json!(local_sha),
            Value::Null,
            "same",
            Value::Null,
        );
    }
    let target = id("installed_artifact", ENGINE);
    if req.enforce_timer_limits {
        let all = match search_req(s, req.store_req, "install", &[("target", target.clone())]) {
            Ok((all, _)) => {
                let mut filtered: Vec<Value> = all
                    .into_iter()
                    .filter(|a| is_host(a, &target_host.host))
                    .collect();
                filtered.sort_by_key(|a| {
                    std::cmp::Reverse((prop(a, "started_at"), prop(a, "closed_at")))
                });
                filtered
            }
            Err(_) => {
                return make(
                    json!(remote_commit),
                    json!(remote_commit),
                    json!(remote_sha),
                    Value::Null,
                    "store_unreadable",
                    json!("store_unreadable"),
                );
            }
        };
        if let Err(No(reason, _)) = limits_over(&all, Some(&pin)) {
            return make(
                json!(remote_commit),
                json!(remote_commit),
                json!(remote_sha),
                Value::Null,
                "suppressed",
                json!(reason),
            );
        }
    }
    let same_commit = match search_req(
        s,
        req.store_req,
        "install",
        &[("target", target.clone()), ("commit", json!(pin))],
    ) {
        Ok((rows, _)) => rows,
        Err(_) => {
            return make(
                json!(remote_commit),
                json!(remote_commit),
                json!(remote_sha),
                Value::Null,
                "store_unreadable",
                json!("store_unreadable"),
            );
        }
    };
    let (head, review, reviews, named) = match pc_accepted(&same_commit) {
        Ok(accepted) => accepted,
        Err(code) => {
            return make(
                json!(remote_commit),
                json!(remote_commit),
                json!(remote_sha),
                Value::Null,
                "not_accepted",
                json!(code),
            );
        }
    };
    let attempt = same_commit
        .iter()
        .filter(|a| is_host(a, &target_host.host))
        .count()
        + 1;
    // The remote attempt names the repository of the local attempt whose review it carries, else
    // the caller's default (R69).
    let repository = if named.is_empty() {
        req.default_repo
    } else {
        &named
    };
    let from_param = remote_commit.clone().unwrap_or_else(|| "0".repeat(40));
    let request = format!("pc.{}.{pin}.{attempt}", target_host.host);
    let p = json!({
        "target": target,
        "kind": "forward",
        "repository": repository,
        "commit": pin,
        "attempt": attempt,
        "from": from_param,
        "from_sha256": remote_sha,
        "by": req.by,
        "reason": req.reason,
        "head": head,
        "review": review,
        "reviews": reviews,
    });
    let t_start = s.now();
    let install_id = match start_remote(
        s,
        req.store_req,
        id("host", &target_host.host),
        request.clone(),
        p,
    ) {
        Ok(id) => id,
        Err(No("store_unreadable", _)) => {
            return make(
                json!(remote_commit),
                json!(remote_commit),
                json!(remote_sha),
                Value::Null,
                "store_unreadable",
                json!("store_unreadable"),
            );
        }
        Err(No(code, _)) => {
            return make(
                json!(remote_commit),
                json!(remote_commit),
                json!(remote_sha),
                Value::Null,
                "failed",
                json!(code),
            );
        }
    };
    let install_cmd = format!(
        "sh -c {} ap-deliver-pc {} {} {}",
        crate::check::quote(PC_INSTALL_SCRIPT),
        crate::check::quote(&target_host.bin),
        crate::check::quote(&local_sha),
        crate::check::quote(&pin),
    );
    let cwd = req.scratch.to_str().unwrap_or("/");
    let t_build = s.now();
    let pushed = tailscale_ssh(
        s,
        &SshCall {
            env: req.env,
            cwd,
            ssh: &target_host.ssh,
            cmd: &install_cmd,
            stdin: Some(&ont_bytes),
            ms: PC_PUSH_MS,
            scratch: req.scratch,
        },
    );
    let parsed = pushed.and_then(|(ok, out, _)| {
        let line = out.lines().rev().find(|l| l.starts_with("RESULT "))?;
        let parts: Vec<&str> = line.split_whitespace().collect();
        let outcome = (*parts.get(1)?).to_owned();
        let code = (*parts.get(2)?).to_owned();
        let backup = parts
            .get(3)
            .filter(|b| b.starts_with('/') && b.len() <= 400)
            .map(|b| (*b).to_owned());
        Some((ok, outcome, code, backup))
    });
    let build_seconds = if parsed.is_some() {
        elapsed_secs(s.now(), t_build)
    } else {
        None
    };
    let (outcome, close_to, rec_to, close_code, backup, after_sha) = match parsed {
        Some((true, ref o, _, backup)) if o == "installed" => (
            "installed",
            pin.clone(),
            json!(pin),
            Value::Null,
            backup,
            json!(local_sha),
        ),
        Some((_, ref o, code, backup)) if o == "failed_restored" => (
            "failed_restored",
            from_param.clone(),
            json!(remote_commit),
            json!(code),
            backup,
            json!(remote_sha),
        ),
        Some((_, ref o, code, backup)) if o == "failed" => (
            "failed",
            "neither".to_owned(),
            json!("neither"),
            json!(code),
            backup,
            Value::Null,
        ),
        _ => (
            "failed",
            "neither".to_owned(),
            json!("neither"),
            json!(push_fail_code),
            None,
            Value::Null,
        ),
    };
    let mut close_p = json!({
        "install": install_id,
        "outcome": outcome,
        "to": close_to,
        "code": close_code,
        "rollback_binary": backup,
    });
    if let Some(dur) = elapsed_secs(s.now(), t_start) {
        close_p["duration_seconds"] = json!(dur);
    }
    if let Some(build) = build_seconds {
        close_p["build_seconds"] = json!(build);
    }
    drop_nulls(&mut close_p);
    let closed = apply_req(
        s,
        req.store_req,
        "close_install",
        format!("{request}.close"),
        close_p,
    )
    .is_ok();
    if closed {
        make(
            json!(remote_commit),
            rec_to,
            after_sha,
            install_id,
            outcome,
            close_code,
        )
    } else {
        make(
            json!(remote_commit),
            rec_to,
            after_sha,
            install_id,
            "store_unreadable",
            json!("store_unreadable"),
        )
    }
}

/// Pushes the local VPS `ont` binary to a remote checks account (`specs/ap/deliver.md` R62, R63).
/// Returns the record's `pc` or `cloud` object; never changes VPS `end`, `code` or exit.
fn pc_push(s: &mut impl System, c: &mut Call, target: &RemoteTarget, label: &str) -> Value {
    let default_repo = c.r["repository"].as_str().unwrap_or_default();
    push_remote_engine(
        s,
        &RemotePush {
            target,
            label,
            store_req: c.r,
            env: &c.env,
            scratch: Path::new(&c.state),
            by: &c.by,
            reason: &c.r["reason"],
            default_repo,
            enforce_timer_limits: c.r.get("by").is_none(),
            expected_pin: None,
            close_dead_first: false,
        },
    )
}
/// A host entry under `AP_UNIT_DIR`: none, a regular file and its bytes, or anything else (a link, a
/// directory, a file that cannot be read).
enum Entry {
    Absent,
    File(Vec<u8>),
    Other,
}
fn entry(path: &str) -> Entry {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Entry::Absent,
        Ok(m) if m.file_type().is_file() => std::fs::read(path).map_or(Entry::Other, Entry::File),
        _ => Entry::Other,
    }
}
/// The SHA-256 of the regular file at `path`; null for no regular file.
fn file_digest(path: &str) -> Value {
    match entry(path) {
        Entry::File(b) => json!(digest(&b)),
        _ => Value::Null,
    }
}
/// The name of a unit file: ASCII letters, digits, `@`, `_`, `.` and `-`, ending in `.service` or
/// `.timer`.
fn unit_name(n: &str) -> bool {
    (n.ends_with(".service") || n.ends_with(".timer"))
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@_.-".contains(&b))
}
/// The unit files of commit `k` (R48): the blobs of mode 100644 directly in `deploy/` that have a
/// unit file's name, from the clone's objects; None when the clone cannot answer.
fn unit_files(s: &mut impl System, c: &Call, k: &str) -> Option<Vec<String>> {
    Some(unit_entries(&git(s, c, &["ls-tree", k, "deploy/"])?))
}
/// The unit files an answer of `git ls-tree <K> deploy/` lists (R48), sorted: the one test of a unit
/// file's name and mode, which the watch's detector `drift` also calls (`specs/ap/watch.md` R28).
pub(crate) fn unit_entries(out: &str) -> Vec<String> {
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|l| {
            let (meta, path) = l.split_once('\t')?;
            let name = path.strip_prefix("deploy/")?;
            let meta: Vec<&str> = meta.split(' ').collect();
            let blob = meta.len() == 3 && meta[0] == "100644" && meta[1] == "blob";
            (blob && unit_name(name)).then(|| name.to_owned())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}
/// Whether `bytes` are those `deploy/<name>` has at `base` or had at a commit of the first-parent
/// chain of `base` (R49), from the clone's objects; None when the clone cannot answer.
fn had(s: &mut impl System, c: &Call, base: &str, name: &str, bytes: &[u8]) -> Option<bool> {
    had_path(s, c, base, &format!("deploy/{name}"), bytes)
}
/// `had` for the file `path` of the clone (R49, R77).
fn had_path(s: &mut impl System, c: &Call, base: &str, path: &str, bytes: &[u8]) -> Option<bool> {
    // Every version the chain held is the file at one of the commits that changed it.
    let changed = git(s, c, &["rev-list", "--first-parent", base, "--", path])?;
    let mut seen = HashSet::new();
    for commit in changed.lines().filter(|l| !l.is_empty()) {
        let listed = git(s, c, &["ls-tree", commit, path])?;
        let blob = listed.lines().next().and_then(|l| {
            let meta: Vec<&str> = l.split_once('\t')?.0.split(' ').collect();
            (meta.len() == 3 && meta[1] == "blob").then(|| meta[2].to_owned())
        });
        // No blob at that commit: the commit removed the file.
        let Some(blob) = blob else { continue };
        if !seen.insert(blob) {
            continue;
        }
        let old = git_bytes(s, c, &["show", &format!("{commit}:{path}")])?;
        if old == bytes {
            return Some(true);
        }
    }
    Some(false)
}
/// One `systemctl` call through the call's `System`, bound to 120 seconds (R50): its stdout when it
/// exited 0.
fn systemctl(s: &mut impl System, words: &[&str]) -> Option<String> {
    run(s, "systemctl", args(words), 120_000)
}
/// The bytes under a temporary name of `dir`, mode `mode`, renamed over `<name>`; a write that fails
/// leaves the previous file.
fn put(dir: &str, name: &str, bytes: &[u8], mode: u32) -> bool {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let tmp = format!("{dir}/.{name}.ap-deliver-{}.tmp", std::process::id());
    let _ = std::fs::remove_file(&tmp);
    let wrote = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        std::fs::rename(&tmp, format!("{dir}/{name}"))
    })();
    if wrote.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    wrote.is_ok()
}
/// One row of the unit step and what the step does with it.
struct Unit {
    name: String,
    before: Value,
    result: &'static str,
    enabled: Value,
    /// The bytes of `to`, for a file to write.
    bytes: Option<Vec<u8>>,
    /// The host had no entry of the name.
    new: bool,
}
/// The unit files of `to` on the host, from `base` (R48 to R51): the record's `units`, and the
/// step's code. Both forward installs and rollbacks retire unit files present in `base` that are
/// absent from `to` (disabling and stopping removed timers and standalone services before removing
/// their unit files). It changes neither the outcome nor the end.
fn units(
    s: &mut impl System,
    c: &mut Call,
    base: &str,
    to: &str,
    _rollback: bool,
    archive_ready: bool,
) -> Value {
    let dir = c.units.clone();
    let names = unit_files(s, c, to);
    let gone: Option<Vec<String>> = match &names {
        Some(n) => {
            unit_files(s, c, base).map(|b| b.into_iter().filter(|x| !n.contains(x)).collect())
        }
        None => None,
    };
    let (Some(names), Some(gone)) = (names, gone) else {
        c.rec["units"] = json!([]);
        return json!("units_failed");
    };
    let mut rows = vec![];
    let all = names.into_iter().map(|n| (n, true));
    for (name, kept) in all.chain(gone.into_iter().map(|n| (n, false))) {
        let host = entry(&format!("{dir}/{name}"));
        let before = match &host {
            Entry::File(b) => json!(digest(b)),
            _ => Value::Null,
        };
        let new = matches!(host, Entry::Absent);
        let mut bytes = None;
        let result = if kept {
            match (git(s, c, &["show", &format!("{to}:deploy/{name}")]), host) {
                (None, _) => "failed",
                (Some(w), Entry::File(b)) if w.as_bytes() == b => "same",
                (Some(w), Entry::Absent) => {
                    bytes = Some(w.into_bytes());
                    "written"
                }
                (Some(w), Entry::File(b)) => match had(s, c, base, &name, &b) {
                    Some(true) => {
                        bytes = Some(w.into_bytes());
                        "written"
                    }
                    Some(false) => "host_differs",
                    None => "failed",
                },
                (Some(_), Entry::Other) => "host_differs",
            }
        } else {
            // A name of `base` that `to` does not have: an absent file is as `to` has it.
            match host {
                Entry::Absent => "same",
                Entry::Other => "host_differs",
                Entry::File(b) => match had(s, c, base, &name, &b) {
                    Some(true) => "removed",
                    Some(false) => "host_differs",
                    None => "failed",
                },
            }
        };
        rows.push(Unit {
            name,
            before,
            result,
            enabled: Value::Null,
            bytes,
            new,
        });
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    let mut failed = rows.iter().any(|r| r.result == "failed");
    // A timer (or standalone service with no companion timer) to remove is disabled and stopped
    // before any file is written or removed; when that fails its file stays.
    let removed_timers: HashSet<String> = rows
        .iter()
        .filter(|r| r.result == "removed" && r.name.ends_with(".timer"))
        .map(|r| r.name.trim_end_matches(".timer").to_owned())
        .collect();
    for r in &mut rows {
        let disable_target = r.result == "removed"
            && (r.name.ends_with(".timer")
                || r.name
                    .strip_suffix(".service")
                    .is_some_and(|stem| !removed_timers.contains(stem)));
        if disable_target && systemctl(s, &["disable", "--now", &r.name]).is_none() {
            (r.result, failed) = ("failed", true);
        }
    }
    // Fail closed: never deploy or enable archive-runner units when the archive bundle failed
    // preparation/verification (or when the unit references the installed bundle before it exists).
    for r in &mut rows {
        if r.result == "written" && ARCHIVE_UNITS.contains(&r.name.as_str()) {
            let needs_installed_bundle = r.bytes.as_deref().is_some_and(|b| {
                String::from_utf8_lossy(b).contains("/archive/current/ap-disk-auto-prune")
            });
            if !archive_ready
                || (needs_installed_bundle && !archive_bundle_present_on_disk(&c.lib_dir))
            {
                r.result = "failed";
                r.bytes = None;
                failed = true;
            }
        }
    }
    let mut changed = false;
    for r in &mut rows {
        let done = match (r.result, &r.bytes) {
            ("written", Some(b)) => put(&dir, &r.name, b, 0o644),
            ("removed", _) => std::fs::remove_file(format!("{dir}/{}", r.name)).is_ok(),
            _ => continue,
        };
        changed |= done;
        if !done {
            (r.result, failed) = ("failed", true);
        }
    }
    // A reload only after a file was written or removed; one that fails ends the step.
    let reloaded = changed && systemctl(s, &["daemon-reload"]).is_some();
    failed |= changed && !reloaded;
    let store_backend = detect_store_backend(s, &pg_store_dir(c));
    if reloaded {
        let present_timers: HashSet<String> = rows
            .iter()
            .filter(|r| r.result != "removed" && r.name.ends_with(".timer"))
            .map(|r| r.name.trim_end_matches(".timer").to_owned())
            .collect();
        for r in rows.iter_mut().filter(|r| r.result == "written") {
            let is_timer = r.name.ends_with(".timer");
            let is_standalone_installable = r
                .name
                .strip_suffix(".service")
                .is_some_and(|stem| !present_timers.contains(stem))
                && r.bytes
                    .as_deref()
                    .is_some_and(|b| String::from_utf8_lossy(b).contains("[Install]"));
            if !is_timer && !is_standalone_installable {
                continue;
            }
            if is_timer
                && r.name == PG_ARCHIVE_TIMER
                && matches!(store_backend, StoreBackend::Pg | StoreBackend::Unknown)
            {
                // M4: never enable SQLite archive timer on PG17 (or unknown backend);
                // reversibly disable if currently enabled/active.
                let was_enabled = systemctl(s, &["is-enabled", &r.name])
                    .is_some_and(|o| o.trim_end() == "enabled");
                let was_active =
                    systemctl(s, &["is-active", &r.name]).is_some_and(|o| o.trim_end() == "active");
                if was_enabled || was_active {
                    let disabled = systemctl(s, &["disable", "--now", &r.name]).is_some();
                    r.enabled = json!(if disabled {
                        "disabled_pg_archive_timer"
                    } else {
                        "disable_failed"
                    });
                    failed |= !disabled;
                } else {
                    r.enabled = json!("skipped_pg_archive_timer");
                }
                continue;
            }
            if is_timer {
                // M4: changed timers take effect via `daemon-reload` ONLY; never `restart` or
                // `try-restart` active timers during deploy, and never re-enable an existing
                // timer that an operator intentionally disabled. Call `enable --now` ONLY on new timers.
                if r.new {
                    let started = systemctl(s, &["enable", "--now", &r.name]).is_some();
                    let enabled = systemctl(s, &["is-enabled", &r.name])
                        .is_some_and(|o| o.trim_end() == "enabled");
                    r.enabled = json!(enabled);
                    failed |= !started || !enabled;
                } else {
                    let enabled = systemctl(s, &["is-enabled", &r.name])
                        .is_some_and(|o| o.trim_end() == "enabled");
                    r.enabled = json!(enabled);
                }
            } else if r.new {
                let started = systemctl(s, &["enable", "--now", &r.name]).is_some();
                let enabled = systemctl(s, &["is-enabled", &r.name])
                    .is_some_and(|o| o.trim_end() == "enabled");
                r.enabled = json!(enabled);
                failed |= !started || !enabled;
            } else if systemctl(s, &["try-restart", &r.name]).is_none() {
                failed = true;
            }
        }
    }
    // Each file read back: a written one must have the digest of `to`.
    let mut out = vec![];
    for r in &rows {
        let after = file_digest(&format!("{dir}/{}", r.name));
        if r.result == "written"
            && r.bytes.as_deref().map(|b| json!(digest(b))) != Some(after.clone())
        {
            failed = true;
        }
        out.push(
            json!({"name": r.name, "before": r.before, "after": after, "result": r.result,
            "enabled": r.enabled}),
        );
    }
    c.rec["units"] = json!(out);
    if failed {
        json!("units_failed")
    } else if rows.iter().any(|r| r.result == "host_differs") {
        json!("units_host_differs")
    } else {
        Value::Null
    }
}
/// The scripts of the delivered commit that are installed beside `ap` (R77), by name.
const SCRIPTS: [&str; 3] = ["ap-adhoc-run", "ap-batch-claude", "ap-batch-vertex"];
/// The archive runner bundle installed atomically under `{AP_LIB_DIR}/archive/rev-<to12>/` with
/// `{AP_LIB_DIR}/archive/current` symlink swapped before `units()` runs.
const ARCHIVE_SCRIPTS: [(&str, &str, u32); 3] = [
    ("ap-disk-auto-prune", "100755", 0o755),
    ("ap-archive", "100755", 0o755),
    ("ap_storage_denylist.py", "100644", 0o644),
];
/// Units whose deployment is gated on a verified archive runner bundle.
const ARCHIVE_UNITS: [&str; 2] = ["ap-disk-auto-prune.service", "ap-disk-auto-prune.timer"];
/// Monotonic counter for unique staging directories and temp symlinks within a process.
static ARCHIVE_STAGE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Whether the file at `path` is a regular file of exact mode `expected` (no special bits).
fn mode_eq(path: &str, expected: u32) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.file_type().is_file() && m.permissions().mode() & 0o7777 == expected)
}
/// Whether the file at `path` is a regular file of mode 0755.
fn mode_755(path: &str) -> bool {
    mode_eq(path, 0o755)
}
/// Whether `{lib_dir}/archive/current` is a symlink whose 3 bundle files exist with exact modes.
fn archive_bundle_present_on_disk(lib_dir: &str) -> bool {
    let current = format!("{lib_dir}/archive/current");
    let is_link = std::fs::symlink_metadata(&current).is_ok_and(|m| m.file_type().is_symlink());
    is_link
        && ARCHIVE_SCRIPTS
            .iter()
            .all(|(name, _, fs_mode)| mode_eq(&format!("{current}/{name}"), *fs_mode))
}
/// Writes all 3 archive bundle files into a fresh staging directory, verifies every file's bytes
/// and mode, promotes the directory to `{archive_root}/{rev_name}`, atomically replaces
/// `{archive_root}/current` via a temp symlink + `rename(2)`, verifies readback through `current`,
/// and prunes old `rev-*` directories keeping the active target plus the 2 newest prior releases.
/// On any error, staging artifacts are removed and any previous `current` symlink stays untouched.
fn stage_and_swap_archive_bundle(
    archive_root: &str,
    rev_name: &str,
    files: &[(&'static str, u32, Vec<u8>)],
) -> bool {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
    if std::fs::create_dir_all(archive_root).is_err() {
        return false;
    }
    let seq = ARCHIVE_STAGE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    let stage_dir = format!("{archive_root}/.stage-{rev_name}-{pid}-{seq}");
    let tmp_link = format!("{archive_root}/.current.link.{pid}.{seq}");
    let rev_dir = format!("{archive_root}/{rev_name}");
    let current_link = format!("{archive_root}/current");
    let _ = std::fs::remove_dir_all(&stage_dir);
    let _ = std::fs::remove_file(&tmp_link);

    let ok = (|| -> std::io::Result<()> {
        std::fs::create_dir(&stage_dir)?;
        std::fs::set_permissions(&stage_dir, std::fs::Permissions::from_mode(0o755))?;
        for (name, fs_mode, bytes) in files {
            let dst = format!("{stage_dir}/{name}");
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(*fs_mode)
                .open(&dst)?;
            f.write_all(bytes)?;
            f.set_permissions(std::fs::Permissions::from_mode(*fs_mode))?;
            f.sync_all()?;
        }
        // Readback verify all 3 staged files before publishing rev_dir or flipping `current`.
        for (name, fs_mode, bytes) in files {
            let dst = format!("{stage_dir}/{name}");
            if !mode_eq(&dst, *fs_mode) || std::fs::read(&dst)? != *bytes {
                return Err(std::io::Error::other("staged_readback_mismatch"));
            }
        }
        let rev_matches = files.iter().all(|(name, fs_mode, bytes)| {
            let p = format!("{rev_dir}/{name}");
            mode_eq(&p, *fs_mode) && std::fs::read(&p).is_ok_and(|b| b == *bytes)
        });
        if std::fs::symlink_metadata(&rev_dir).is_ok() {
            if rev_matches {
                let _ = std::fs::remove_dir_all(&stage_dir);
            } else {
                let stale = format!("{archive_root}/.stale-{rev_name}-{pid}-{seq}");
                let _ = std::fs::remove_dir_all(&stale);
                std::fs::rename(&rev_dir, &stale)?;
                if let Err(e) = std::fs::rename(&stage_dir, &rev_dir) {
                    let _ = std::fs::rename(&stale, &rev_dir);
                    return Err(e);
                }
                let _ = std::fs::remove_dir_all(&stale);
            }
        } else {
            std::fs::rename(&stage_dir, &rev_dir)?;
        }
        // Atomic bundle flip: single POSIX rename(2) replacing `current` symlink.
        let prev_link = std::fs::read_link(&current_link).ok();
        symlink(rev_name, &tmp_link)?;
        std::fs::rename(&tmp_link, &current_link)?;
        // Final readback through `{archive_root}/current/<name>`; restore prior symlink on failure.
        for (name, fs_mode, bytes) in files {
            let p = format!("{current_link}/{name}");
            let matched = mode_eq(&p, *fs_mode) && std::fs::read(&p).is_ok_and(|b| b == *bytes);
            if !matched {
                let restore_link = format!("{archive_root}/.current.restore.{pid}.{seq}");
                let _ = std::fs::remove_file(&restore_link);
                if let Some(prev) = &prev_link {
                    if symlink(prev, &restore_link).is_ok() {
                        let _ = std::fs::rename(&restore_link, &current_link);
                    }
                    let _ = std::fs::remove_file(&restore_link);
                } else {
                    let _ = std::fs::remove_file(&current_link);
                }
                return Err(std::io::Error::other("current_readback_mismatch"));
            }
        }
        Ok(())
    })();
    if ok.is_err() {
        let _ = std::fs::remove_dir_all(&stage_dir);
        let _ = std::fs::remove_file(&tmp_link);
        return false;
    }
    // Keep the active rev plus the 2 newest prior `rev-*` dirs so in-flight runners finish safely.
    if let Ok(entries) = std::fs::read_dir(archive_root) {
        let mut priors: Vec<(std::time::SystemTime, String, std::path::PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_owned();
                if !name.starts_with("rev-") || name == rev_name {
                    return None;
                }
                let m = e.metadata().ok()?;
                if !m.is_dir() {
                    return None;
                }
                let mtime = m.modified().unwrap_or(std::time::UNIX_EPOCH);
                Some((mtime, name, e.path()))
            })
            .collect();
        priors.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, _, path) in priors.into_iter().skip(2) {
            let _ = std::fs::remove_dir_all(path);
        }
    }
    true
}
/// Installs the 3-file archive runner bundle (`scripts/ap-disk-auto-prune` `0755`,
/// `scripts/ap-archive` `0755`, `scripts/ap_storage_denylist.py` `0644`) of `to` into
/// `{AP_LIB_DIR}/archive/rev-<to12>/` and atomically flips `{AP_LIB_DIR}/archive/current` BEFORE
/// `units()` runs on forward install and rollback (and on `current` sync).
/// Returns `true` when the bundle is ready (or absent from pre-archive commits), and `false` on
/// any failure/lock contention/hand-edit so `units()` fails closed for archive-runner units.
fn archive_scripts(s: &mut impl System, c: &mut Call, base: &str, to: &str) -> bool {
    c.archive_scripts_ran = true;
    let archive_root = format!("{}/archive", c.lib_dir);
    let current_link = format!("{archive_root}/current");
    let current_path = |n: &str| format!("{current_link}/{n}");
    let before_map: [Value; 3] = [
        file_digest(&current_path(ARCHIVE_SCRIPTS[0].0)),
        file_digest(&current_path(ARCHIVE_SCRIPTS[1].0)),
        file_digest(&current_path(ARCHIVE_SCRIPTS[2].0)),
    ];
    let record_uniform = |c: &mut Call, res: &str| {
        let out: Vec<Value> = ARCHIVE_SCRIPTS
            .iter()
            .enumerate()
            .map(|(i, (name, _, _))| {
                let after = file_digest(&current_path(name));
                json!({"name": name, "before": before_map[i], "after": after, "result": res})
            })
            .collect();
        c.rec["archive_scripts"] = json!(out);
    };
    let Some(listed) = git(
        s,
        c,
        &[
            "ls-tree",
            to,
            "--",
            "scripts/ap-disk-auto-prune",
            "scripts/ap-archive",
            "scripts/ap_storage_denylist.py",
        ],
    ) else {
        // Never omit `ls-tree` failures: record explicit `failed` rows for AP_PASS and block units().
        record_uniform(c, "failed");
        return false;
    };
    let present: [bool; 3] = std::array::from_fn(|i| {
        let (name, git_mode, _) = ARCHIVE_SCRIPTS[i];
        let wanted = format!("scripts/{name}");
        listed.lines().any(|x| {
            x.split_once('\t').is_some_and(|(meta, p)| {
                p == wanted && meta.split(' ').take(2).eq([git_mode, "blob"])
            })
        })
    });
    if present.iter().all(|&p| !p) {
        return true;
    }
    if !present.iter().all(|&p| p) {
        // Incomplete bundle (1 or 2 files missing): never install a partial bundle; report failure.
        let out: Vec<Value> = ARCHIVE_SCRIPTS
            .iter()
            .enumerate()
            .map(|(i, (name, _, _))| {
                let after = file_digest(&current_path(name));
                let res = if present[i] { "failed" } else { "absent" };
                json!({"name": name, "before": before_map[i], "after": after, "result": res})
            })
            .collect();
        c.rec["archive_scripts"] = json!(out);
        return false;
    }
    let Some(_lock) = take(&c.install_lock) else {
        record_uniform(c, "busy");
        return false;
    };
    let mut files: Vec<(&'static str, u32, Vec<u8>)> = Vec::with_capacity(3);
    for (name, _, fs_mode) in ARCHIVE_SCRIPTS {
        let wanted = format!("scripts/{name}");
        let Some(w) = git_bytes(s, c, &["show", &format!("{to}:{wanted}")]) else {
            record_uniform(c, "failed");
            return false;
        };
        files.push((name, fs_mode, w));
    }
    let mut manifest = String::new();
    for (name, fs_mode, w) in &files {
        manifest.push_str(&format!("{name} {fs_mode:04o} {}\n", digest(w)));
    }
    let bundle_sha = digest(manifest.as_bytes());
    let rev_name = format!("rev-{}", &bundle_sha[..12]);
    match std::fs::symlink_metadata(&current_link) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Ok(m) if m.file_type().is_symlink() => {
            let link_matches = std::fs::read_link(&current_link)
                .is_ok_and(|t| t == std::path::Path::new(&rev_name));
            let all_same = link_matches
                && files.iter().all(|(name, fs_mode, w)| {
                    let p = current_path(name);
                    mode_eq(&p, *fs_mode) && std::fs::read(&p).is_ok_and(|b| b == *w)
                });
            if all_same {
                record_uniform(c, "same");
                return true;
            }
            // Check every live file for operator hand-edits before touching anything.
            for (name, _, w) in &files {
                let p = current_path(name);
                let wanted = format!("scripts/{name}");
                match entry(&p) {
                    Entry::Absent => {}
                    Entry::File(b) if b == *w => {}
                    Entry::File(b) => match had_path(s, c, base, &wanted, &b) {
                        Some(true) => {}
                        Some(false) => {
                            record_uniform(c, "host_differs");
                            return false;
                        }
                        None => {
                            record_uniform(c, "failed");
                            return false;
                        }
                    },
                    Entry::Other => {
                        record_uniform(c, "host_differs");
                        return false;
                    }
                }
            }
        }
        Ok(_) => {
            // `current` exists but is not a symlink; never clobber an operator file/directory.
            record_uniform(c, "host_differs");
            return false;
        }
        Err(_) => {
            record_uniform(c, "failed");
            return false;
        }
    }
    if !stage_and_swap_archive_bundle(&archive_root, &rev_name, &files) {
        record_uniform(c, "failed");
        return false;
    }
    record_uniform(c, "written");
    true
}
/// Self-healing retry for `ARCHIVE_UNITS` on `current` sync: once `archive_scripts()` succeeds on
/// a `current` run, if any `ARCHIVE_UNITS` file carried by `to` is missing or differs from the
/// host copy (e.g. held back on a prior run due to `busy` or transient failure), deploys those
/// unit files, reloads systemd, and enables any newly installed timer.
fn retry_archive_units(s: &mut impl System, c: &mut Call, base: &str, to: &str) {
    if c.rec.get("archive_scripts").is_none() || !archive_bundle_present_on_disk(&c.lib_dir) {
        return;
    }
    let dir = c.units.clone();
    let mut rows = vec![];
    for name in ARCHIVE_UNITS {
        let wanted_path = format!("deploy/{name}");
        let Some(listed) = git(s, c, &["ls-tree", to, &wanted_path]) else {
            continue;
        };
        let is_unit_blob = listed.lines().any(|l| {
            l.split_once('\t').is_some_and(|(meta, p)| {
                p == wanted_path && meta.split(' ').take(2).eq(["100644", "blob"])
            })
        });
        if !is_unit_blob {
            continue;
        }
        let host = entry(&format!("{dir}/{name}"));
        let before = match &host {
            Entry::File(b) => json!(digest(b)),
            _ => Value::Null,
        };
        let new = matches!(host, Entry::Absent);
        let mut bytes = None;
        let result = match (git(s, c, &["show", &format!("{to}:{wanted_path}")]), host) {
            (None, _) => "failed",
            (Some(w), Entry::File(b)) if w.as_bytes() == b => "same",
            (Some(w), Entry::Absent) => {
                bytes = Some(w.into_bytes());
                "written"
            }
            (Some(w), Entry::File(b)) => match had(s, c, base, name, &b) {
                Some(true) => {
                    bytes = Some(w.into_bytes());
                    "written"
                }
                Some(false) => "host_differs",
                None => "failed",
            },
            (Some(_), Entry::Other) => "host_differs",
        };
        rows.push(Unit {
            name: name.to_owned(),
            before,
            result,
            enabled: Value::Null,
            bytes,
            new,
        });
    }
    if rows.is_empty() || rows.iter().all(|r| r.result == "same") {
        return;
    }
    let mut changed = false;
    for r in &mut rows {
        let done = match (r.result, &r.bytes) {
            ("written", Some(b)) => put(&dir, &r.name, b, 0o644),
            _ => continue,
        };
        changed |= done;
        if !done {
            r.result = "failed";
        }
    }
    let reloaded = changed && systemctl(s, &["daemon-reload"]).is_some();
    if changed && !reloaded {
        for r in rows.iter_mut().filter(|r| r.result == "written") {
            r.result = "failed";
        }
    } else if reloaded {
        for r in rows.iter_mut().filter(|r| r.result == "written") {
            if !r.name.ends_with(".timer") {
                continue;
            }
            if r.new {
                let started = systemctl(s, &["enable", "--now", &r.name]).is_some();
                let enabled = systemctl(s, &["is-enabled", &r.name])
                    .is_some_and(|o| o.trim_end() == "enabled");
                r.enabled = json!(enabled);
                if !started || !enabled {
                    r.result = "failed";
                }
            } else {
                let enabled = systemctl(s, &["is-enabled", &r.name])
                    .is_some_and(|o| o.trim_end() == "enabled");
                r.enabled = json!(enabled);
            }
        }
    }
    let mut out = vec![];
    for r in rows {
        let after = file_digest(&format!("{dir}/{}", r.name));
        out.push(json!({"name": r.name, "before": r.before, "after": after, "result": r.result, "enabled": r.enabled}));
    }
    c.rec["units"] = json!(out);
}
/// The runners `scripts/ap-adhoc-run`, `scripts/ap-batch-claude` and `scripts/ap-batch-vertex` of
/// `to` on the host, from `base` (R77, R78): the record's `scripts`. It sets no code and changes
/// neither the outcome nor the end. Nothing is written when the lock `AP_INSTALL_LOCK` is busy
/// (every row `busy`).
fn scripts(s: &mut impl System, c: &mut Call, base: &str, to: &str) {
    let dir = c.dir.clone();
    let path = |n: &str| format!("{dir}/{n}");
    let lock = take(&c.install_lock);
    let listed = match lock {
        Some(_) => git(
            s,
            c,
            &[
                "ls-tree",
                to,
                "--",
                "scripts/ap-adhoc-run",
                "scripts/ap-batch-claude",
                "scripts/ap-batch-vertex",
            ],
        ),
        None => None,
    };
    // One row per name: `failed` when the clone cannot answer, `busy` without the lock.
    let mut rows: Vec<(&str, Value, &'static str, Option<Vec<u8>>)> = vec![];
    for name in SCRIPTS {
        let before = file_digest(&path(name));
        let wanted = format!("scripts/{name}");
        let mut bytes = None;
        let result = match (&lock, &listed) {
            (None, _) => "busy",
            (Some(_), None) => "failed",
            (Some(_), Some(l)) => {
                let blob = l.lines().any(|x| {
                    x.split_once('\t').is_some_and(|(meta, p)| {
                        p == wanted && meta.split(' ').take(2).eq(["100755", "blob"])
                    })
                });
                if !blob {
                    "absent"
                } else if let Some(w) = git_bytes(s, c, &["show", &format!("{to}:{wanted}")]) {
                    let host = entry(&path(name));
                    let result = match host {
                        Entry::Absent => "written",
                        Entry::File(b) if b == w => {
                            if mode_755(&path(name)) {
                                "same"
                            } else {
                                "written"
                            }
                        }
                        Entry::File(b) => match had_path(s, c, base, &wanted, &b) {
                            Some(true) => "written",
                            Some(false) => "host_differs",
                            None => "failed",
                        },
                        Entry::Other => "host_differs",
                    };
                    if result == "written" {
                        bytes = Some(w);
                    }
                    result
                } else {
                    "failed"
                }
            }
        };
        rows.push((name, before, result, bytes));
    }
    let mut out = vec![];
    for (name, before, mut result, bytes) in rows {
        if let Some(b) = &bytes
            && !put(&dir, name, b, 0o755)
        {
            result = "failed";
        }
        let after = file_digest(&path(name));
        if result == "written"
            && (bytes.as_deref().map(|b| json!(digest(b))) != Some(after.clone())
                || !mode_755(&path(name)))
        {
            result = "failed";
        }
        out.push(json!({"name": name, "before": before, "after": after, "result": result}));
    }
    c.rec["scripts"] = json!(out);
}
/// Installs `scripts/backup-store.sh` of `to` into `AP_LIB_DIR` (default
/// `/usr/local/lib/agent-platform/backup-store.sh`, mode `0755`) whenever the commit carries it.
/// Leaves `end`, `code`, and exit unchanged. Omits `rec["backup_script"]` when the commit lacks
/// `scripts/backup-store.sh`.
fn backup_script(s: &mut impl System, c: &mut Call, base: &str, to: &str) {
    const WANTED: &str = "scripts/backup-store.sh";
    const NAME: &str = "backup-store.sh";
    let Some(listed) = git(s, c, &["ls-tree", to, "--", WANTED]) else {
        return;
    };
    let blob = listed.lines().any(|x| {
        x.split_once('\t')
            .is_some_and(|(meta, p)| p == WANTED && meta.split(' ').take(2).eq(["100755", "blob"]))
    });
    if !blob {
        return;
    }
    let dir = c.lib_dir.clone();
    let target = format!("{dir}/{NAME}");
    let before = file_digest(&target);
    let Some(_lock) = take(&c.install_lock) else {
        c.rec["backup_script"] =
            json!({"name": NAME, "before": before, "after": before, "result": "busy"});
        return;
    };
    let mut bytes = None;
    let mut result = match git_bytes(s, c, &["show", &format!("{to}:{WANTED}")]) {
        None => "failed",
        Some(w) => match entry(&target) {
            Entry::Absent => {
                bytes = Some(w);
                "written"
            }
            Entry::File(b) if b == w => {
                if mode_755(&target) {
                    "same"
                } else {
                    bytes = Some(w);
                    "written"
                }
            }
            Entry::File(b) => match had_path(s, c, base, WANTED, &b) {
                Some(true) => {
                    bytes = Some(w);
                    "written"
                }
                Some(false) => "host_differs",
                None => "failed",
            },
            Entry::Other => "host_differs",
        },
    };
    if let Some(b) = &bytes
        && (std::fs::create_dir_all(&dir).is_err() || !put(&dir, NAME, b, 0o755))
    {
        result = "failed";
    }
    let after = file_digest(&target);
    if result == "written"
        && (bytes.as_deref().map(|b| json!(digest(b))) != Some(after.clone()) || !mode_755(&target))
    {
        result = "failed";
    }
    c.rec["backup_script"] =
        json!({"name": NAME, "before": before, "after": after, "result": result});
}
/// Builds and installs `ont-pg-corpus` alongside `ont` into `c.ont_dir` (default
/// `/usr/local/bin/ont-pg-corpus`, mode `0755`) whenever `tip` carries
/// `engine/crates/ont-pg/src/bin/ont-pg-corpus.rs`. Skips rebuild when `<state>/ont-pg-corpus.tree`
/// matches the Git tree id of `engine/` at `tip` and the binary is already mode `0755`. Keeps a
/// rollback copy `<state>/ont-pg-corpus.before-<sha12>` and verifies readback SHA-256 and mode.
/// Leaves `end`, `code`, and exit unchanged.
fn ont_pg_corpus(s: &mut impl System, c: &mut Call, tip: &str) {
    const SRC: &str = "engine/crates/ont-pg/src/bin/ont-pg-corpus.rs";
    const NAME: &str = "ont-pg-corpus";
    let Some(listed) = git(s, c, &["ls-tree", tip, "--", SRC]) else {
        return;
    };
    let present = listed
        .lines()
        .any(|x| x.split_once('\t').is_some_and(|(_, p)| p == SRC));
    if !present {
        return;
    }
    let Tree::Id(tree) = engine_tree(s, c, tip) else {
        c.rec["ont_pg_corpus"] = json!({
            "name": NAME,
            "target": format!("{}/{NAME}", c.ont_dir),
            "before": Value::Null,
            "after": Value::Null,
            "result": "failed",
            "rollback_binary": Value::Null,
            "code": "engine_tree_unreadable",
        });
        return;
    };
    // W10C-F8: never overwrite a parity-verified ont-pg-corpus when engine_at()
    // differs from tip's engine/ tree (e.g. after an engine rollback).
    let installed_engine = engine_at(s, c);
    if installed_engine
        .as_deref()
        .is_some_and(|e| e != tree.as_str())
    {
        return;
    }
    let target = format!("{}/{NAME}", c.ont_dir);
    let marker = format!("{}/{NAME}.tree", c.state);
    let before = file_digest(&target);
    let marker_tree = std::fs::read_to_string(&marker)
        .ok()
        .map(|t| t.trim().to_owned());
    if marker_tree.as_deref() == Some(tree.as_str()) && before.is_string() && mode_755(&target) {
        c.rec["ont_pg_corpus"] = json!({
            "name": NAME,
            "target": target,
            "before": before,
            "after": before,
            "result": "same",
            "rollback_binary": Value::Null,
            "code": Value::Null,
        });
        return;
    }
    let Some(_lock) = take(&c.install_lock) else {
        c.rec["ont_pg_corpus"] = json!({
            "name": NAME,
            "target": target,
            "before": before,
            "after": before,
            "result": "busy",
            "rollback_binary": Value::Null,
            "code": "busy",
        });
        return;
    };
    let build_lock = c.r["build_lock"]
        .as_str()
        .unwrap_or("/var/lib/agent-platform/build.lock");
    let wait_secs = c.r["build_wait_seconds"].as_u64().unwrap_or(480);
    let build_timeout = wait_secs.saturating_add(360).min(860);
    let script = r#"
set -euo pipefail
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR
clone="$1"; tip="$2"; tree="$3"; state="$4"; bin_dir="$5"; build_lock="$6"; wait_secs="$7"; build_timeout="$8"
target="$bin_dir/ont-pg-corpus"
marker="$state/ont-pg-corpus.tree"
tmp=""; tmp_bin=""; tmp_m=""; tmp_rb=""
cleanup() {
  [ -z "$tmp_bin" ] || rm -f -- "$tmp_bin"
  [ -z "$tmp_m" ] || rm -f -- "$tmp_m"
  [ -z "$tmp_rb" ] || rm -f -- "$tmp_rb"
  [ -z "$tmp" ] || rm -rf -- "$tmp"
}
trap cleanup EXIT
mkdir -p -- "$state" "$bin_dir"
[ -d "$state" ] && [ ! -L "$state" ] || { echo "state_invalid" >&2; exit 2; }
[ ! -L "$target" ] || { echo "target_symlink" >&2; exit 2; }
# Sweep stale build directories left by killed runs while holding install_lock.
find "$state" -mindepth 1 -maxdepth 1 -name '.ont-pg-corpus-build.*' -exec rm -rf -- {} +
avail_kb=$(df -Pk -- "$state" | awk 'NR==2 {print $4}')
[[ "$avail_kb" =~ ^[0-9]+$ ]] && [ "$avail_kb" -ge 10485760 ] || { echo "disk_low" >&2; exit 2; }
tmp=$(mktemp -d "$state/.ont-pg-corpus-build.XXXXXX")
chmod 0700 "$tmp"
git -C "$clone" archive "$tip" engine | tar -x -C "$tmp"
(
  cd "$tmp/engine"
  timeout --kill-after=20s "$build_timeout" flock -w "$wait_secs" "$build_lock" \
    env CARGO_TARGET_DIR="$tmp/target" CARGO_BUILD_JOBS=2 ONT_TREE_ID="$tree" \
    cargo build --locked --release -p ont-pg --bin ont-pg-corpus
) > "$tmp/build.log" 2>&1
built="$tmp/target/release/ont-pg-corpus"
[ -f "$built" ] && [ -x "$built" ]
want_sha=$(sha256sum -- "$built" | awk '{print $1}')
rollback=""
if [ -f "$target" ]; then
  old_sha=$(sha256sum -- "$target" | awk '{print $1}')
  rollback="$state/ont-pg-corpus.before-${old_sha:0:12}"
  tmp_rb=$(mktemp "$state/.ont-pg-corpus.before.XXXXXX")
  install -m 0600 -- "$target" "$tmp_rb"
  mv -f -- "$tmp_rb" "$rollback"
  tmp_rb=""
  # Retain the newest 3 rollback copies.
  ls -1t -- "$state"/ont-pg-corpus.before-* 2>/dev/null | tail -n +4 | xargs -r rm -f --
fi
tmp_bin=$(mktemp "$bin_dir/.ont-pg-corpus.XXXXXX")
install -m 0755 -- "$built" "$tmp_bin"
mv -f -- "$tmp_bin" "$target"
tmp_bin=""
got_sha=$(sha256sum -- "$target" | awk '{print $1}')
if [ "$got_sha" != "$want_sha" ]; then
  if [ -n "$rollback" ] && [ -f "$rollback" ]; then
    tmp_bin=$(mktemp "$bin_dir/.ont-pg-corpus.XXXXXX")
    install -m 0755 -- "$rollback" "$tmp_bin"
    mv -f -- "$tmp_bin" "$target"
    tmp_bin=""
  fi
  echo "sha_mismatch" >&2
  exit 1
fi
tmp_m=$(mktemp "$state/.ont-pg-corpus.tree.XXXXXX")
printf '%s\n' "$tree" > "$tmp_m"
chmod 0644 "$tmp_m"
mv -f -- "$tmp_m" "$marker"
tmp_m=""
printf 'OK %s %s\n' "$got_sha" "$rollback"
"#;
    let out = run(
        s,
        "bash",
        args(&[
            "-c",
            script,
            "ap-deliver-ont-pg-corpus",
            &c.clone,
            tip,
            &tree,
            &c.state,
            &c.ont_dir,
            build_lock,
            &wait_secs.to_string(),
            &build_timeout.to_string(),
        ]),
        900_000,
    );
    let after = file_digest(&target);
    match out.and_then(|txt| {
        let line = txt.lines().rev().find(|l| l.starts_with("OK "))?;
        let mut parts = line.splitn(3, ' ');
        let _ = parts.next()?;
        let sha = parts.next()?.to_owned();
        let rb = parts.next().filter(|s| !s.is_empty()).map(str::to_owned);
        Some((sha, rb))
    }) {
        Some((sha, rb)) if after == json!(sha) && mode_755(&target) => {
            c.rec["ont_pg_corpus"] = json!({
                "name": NAME,
                "target": target,
                "before": before,
                "after": after,
                "result": "installed",
                "rollback_binary": rb,
                "code": Value::Null,
            });
        }
        _ => {
            c.rec["ont_pg_corpus"] = json!({
                "name": NAME,
                "target": target,
                "before": before,
                "after": after,
                "result": "failed",
                "rollback_binary": Value::Null,
                "code": "ont_pg_corpus_install_failed",
            });
        }
    }
}
/// Parses `owner/name` from a Git remote URL (HTTPS, SSH, or scp-like) or local path ending in
/// `owner/name[.git]`.
fn repo_from_url(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let path = if let Some((_, rest)) = trimmed.split_once("://") {
        rest.split_once('/')?.1
    } else if let Some((_, rest)) = trimmed.split_once(':') {
        rest.trim_start_matches('/')
    } else {
        trimmed
    };
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let owner = parts[parts.len() - 2];
    let name = parts[parts.len() - 1];
    let valid = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if valid(owner) && valid(name) {
        Some(format!("{owner}/{name}"))
    } else {
        None
    }
}
/// Returns the first-parent commits in `(from, to]` when `from` lies strictly behind `to` on
/// `to`'s first-parent line; `None` if `from` is missing, ahead, or not on the first-parent line.
fn first_parent_chain(
    s: &mut impl System,
    dir: &str,
    checkout_mode: bool,
    from: &str,
    to: &str,
) -> Option<Vec<String>> {
    let range = format!("{from}..{to}");
    let words = ["rev-list", "--first-parent", "--parents", &range];
    let raw = if checkout_mode {
        at(s, dir, &words, 30_000)?
    } else {
        git_at(s, dir, &words)?
    };
    let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.last()?.split(' ').nth(1) != Some(from) {
        return None;
    }
    Some(
        lines
            .iter()
            .filter_map(|l| l.split(' ').next().filter(|h| hex40(h)).map(str::to_owned))
            .collect(),
    )
}
/// Marks landed merges held by the installed chain or a checkout's present commit (`specs/ap/deliver.md` R76).
/// Uses the module's existing `apply` path and never changes `end`, `outcome`, `code`, `detail`, or exit.
fn mark_merges(s: &mut impl System, c: &Call) -> Value {
    let (found, _) = match search(s, c, "merge", &[("outcome", json!("landed"))]) {
        Ok(v) => v,
        Err(No(code, _)) => {
            return json!({"marked": 0, "already": 0, "unrecorded": 0, "failed": 1, "error": code});
        }
    };
    let landed: Vec<&Value> = found
        .iter()
        .filter(|m| {
            field(m, "status") == "closed"
                && field(m, "outcome") == "landed"
                && field(m, "merged_commit").as_str().is_some_and(hex40)
                && field(m, "repository")
                    .as_str()
                    .is_some_and(|r| !r.is_empty())
                && complete_id(&m["id"])
        })
        .collect();
    let now = s
        .wall()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (mut marked, mut already, mut unrecorded, mut failed) = (0u64, 0u64, 0u64, 0u64);
    let mut error: Option<String> = None;
    let mut seen_repos: Vec<String> = vec![];

    let mut process_repo = |s: &mut _,
                            repo: &str,
                            dir: &str,
                            checkout_mode: bool,
                            installed: &str,
                            run_from: Option<&str>,
                            prewalked: &[String],
                            install_id: Option<&Value>| {
        let mut all_commits: HashSet<&str> = HashSet::new();
        let mut unmarked: Vec<&Value> = vec![];
        for m in &landed {
            if field(m, "repository")
                .as_str()
                .is_some_and(|r| crate::unit::object::same_repository(r, repo))
            {
                if let Some(h) = field(m, "merged_commit").as_str() {
                    all_commits.insert(h);
                }
                if field(m, "installed_at").is_null() {
                    unmarked.push(*m);
                }
            }
        }
        let mut walked: HashSet<String> = HashSet::new();
        if !prewalked.is_empty() {
            walked.extend(prewalked.iter().cloned());
        } else if let Some(from) = run_from
            && from != installed
            && let Some(chain) = first_parent_chain(s, dir, checkout_mode, from, installed)
        {
            walked.extend(chain);
        }
        let mut to_mark: Vec<&Value> = vec![];
        for m in unmarked {
            let h = field(m, "merged_commit").as_str().unwrap_or_default();
            if h == installed {
                walked.insert(h.to_owned());
                to_mark.push(m);
            } else if let Some(chain) = first_parent_chain(s, dir, checkout_mode, h, installed) {
                walked.extend(chain);
                walked.insert(h.to_owned());
                to_mark.push(m);
            }
        }
        for commit in &walked {
            if !all_commits.contains(commit.as_str()) {
                unrecorded += 1;
            }
        }
        to_mark.sort_by(|a, b| {
            let ka = (
                prop(a, "closed_at"),
                a["id"]["native_key"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            );
            let kb = (
                prop(b, "closed_at"),
                b["id"]["native_key"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            );
            ka.cmp(&kb)
        });
        for m in to_mark {
            let closed_epoch = field(m, "closed_at")
                .as_str()
                .and_then(crate::run::parse_rfc3339);
            let secs = closed_epoch.map_or(0, |t| now.saturating_sub(t));
            let install_seconds = i64::try_from(secs).unwrap_or(i64::MAX);
            let key = m["id"]["native_key"].as_str().unwrap_or_default();
            let rid = format!(
                "deliver.merge.{}",
                &digest(format!("{key}:{now}").as_bytes())[..32]
            );
            let mut p = json!({
                "merge": m["id"],
                "install_seconds": install_seconds,
            });
            if let Some(inst) = install_id {
                p["install"] = inst.clone();
            }
            match apply(s, c, "mark_merge_installed", rid, p) {
                Ok(_) => marked += 1,
                Err(No("store_refused", detail))
                    if matches!(
                        detail["store"].as_str(),
                        Some("already_applied" | "merge_not_landed")
                    ) =>
                {
                    already += 1;
                }
                Err(No(code, detail)) => {
                    failed += 1;
                    if error.is_none() {
                        error = Some(detail["store"].as_str().unwrap_or(code).to_owned());
                    }
                }
            }
        }
    };

    let delivered_repo = c.r["repository"].as_str().unwrap_or_default();
    if let Some((installed, run_from)) = &c.pair_installed {
        let install_id = (c.rec["end"] == "installed"
            && c.rec["target"] == TARGET
            && complete_id(&c.rec["install"]))
        .then(|| c.rec["install"].clone());
        seen_repos.push(delivered_repo.to_owned());
        process_repo(
            s,
            delivered_repo,
            &c.clone,
            false,
            installed,
            run_from.as_deref(),
            &c.step6_commits,
            install_id.as_ref(),
        );
    }

    let has_other_repo = landed.iter().any(|m| {
        field(m, "repository")
            .as_str()
            .is_some_and(|r| !crate::unit::object::same_repository(r, delivered_repo))
    });
    if has_other_repo && let Some(rows) = c.rec["checkouts"].as_array() {
        for row in rows {
            let Some(path) = row["path"].as_str() else {
                continue;
            };
            let present = row["to"]
                .as_str()
                .filter(|h| hex40(h))
                .or_else(|| row["from"].as_str().filter(|h| hex40(h)));
            let Some(present) = present else {
                continue;
            };
            let Some(url) = at(s, path, &["config", "--get", "remote.origin.url"], 30_000) else {
                continue;
            };
            let Some(co_repo) = repo_from_url(&url) else {
                continue;
            };
            if seen_repos
                .iter()
                .any(|r| crate::unit::object::same_repository(r, &co_repo))
            {
                continue;
            }
            if !landed.iter().any(|m| {
                field(m, "repository")
                    .as_str()
                    .is_some_and(|r| crate::unit::object::same_repository(r, &co_repo))
            }) {
                continue;
            }
            seen_repos.push(co_repo.clone());
            let co_from = (row["result"] == "forwarded")
                .then(|| row["from"].as_str().filter(|h| hex40(h)))
                .flatten();
            process_repo(s, &co_repo, path, true, present, co_from, &[], None);
        }
    }

    json!({
        "marked": marked,
        "already": already,
        "unrecorded": unrecorded,
        "failed": failed,
        "error": error,
    })
}
fn record() -> Value {
    json!({"at": stamp(SystemTime::now()), "by": null, "repository": null, "target": TARGET, "tip": null,
        "from": null, "end": "refused", "outcome": null, "code": null, "detail": null, "install": null,
        "attempt": null, "installers": [], "to": null, "rollback_binary": null, "rollback_content": null,
        "index": null, "closed": null, "units": null, "output": null, "schema": null, "roles": null,
        "merges": null, "scripts": null})
}
fn invalid(field: &str) -> (Value, u8) {
    let mut rec = record();
    (rec["code"], rec["detail"]) = (json!("invalid_input"), json!({ "field": field }));
    (rec, 2)
}
/// The kept output of a failed attempt (R65): `<state>/output/<the attempt's key>.log`, the files beyond
/// the 20 newest of the directory removed first. The path, or null when nothing was kept.
fn keep_output(c: &Call) -> Value {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let key = c.rec["install"]["native_key"].as_str().unwrap_or_default();
    let safe = !key.is_empty()
        && key.len() <= 200
        && !key.starts_with('.')
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    let text = match &c.failed {
        Some(t) if safe && !t.is_empty() => t,
        _ => return Value::Null,
    };
    let dir = format!("{}/output", c.state);
    let path = format!("{dir}/{key}.log");
    let kept = (|| {
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let mut files: Vec<(SystemTime, String)> = std::fs::read_dir(&dir)?
            .filter_map(Result::ok)
            .filter(|e| e.metadata().is_ok_and(|m| m.is_file()))
            .map(|e| {
                let at = e.metadata().and_then(|m| m.modified());
                (
                    at.unwrap_or(SystemTime::UNIX_EPOCH),
                    e.file_name().to_string_lossy().into_owned(),
                )
            })
            .collect();
        files.sort();
        files.reverse();
        for (_, name) in files.iter().skip(KEPT_FILES) {
            std::fs::remove_file(format!("{dir}/{name}"))?;
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(text)?;
        f.sync_all()
    })();
    if kept.is_ok() {
        json!(path)
    } else {
        Value::Null
    }
}
const PASS_PREFIX: &str = "AP_PASS ";
const PASS_SERVICE: &str = "ap-deliver.service";
const PASS_MAX_BYTES: usize = 32 * 1024;
const PASS_MAX_INVOCATION_BYTES: usize = 128;
const PASS_MAX_MEMBER_BYTES: usize = 128;
const PASS_MAX_REASON_BYTES: usize = 128;
const PASS_MAX_DETAIL_BYTES: usize = 512;

struct PassMember {
    member: String,
    member_result: &'static str,
    reason_code: String,
    detail: String,
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn sanitize_pass_str(s: &str, max_bytes: usize) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    truncate_utf8(&cleaned, max_bytes)
}

fn allow_invalid_field(field: &str) -> &'static str {
    match field {
        "repository" => "repository",
        "url" => "url",
        "state" => "state",
        "build_lock" => "build_lock",
        "build_wait_seconds" => "build_wait_seconds",
        "engine" => "engine",
        "etc" => "etc",
        "checkouts" => "checkouts",
        "by" => "by",
        "reason" => "reason",
        "past" => "past",
        "rollback" => "rollback",
        "pc" => "pc",
        "pc.host" => "pc.host",
        "pc.ssh" => "pc.ssh",
        "pc.bin" => "pc.bin",
        "pc_stage" => "pc_stage",
        "pc_stage.host" => "pc_stage.host",
        "pc_stage.ssh" => "pc_stage.ssh",
        "pc_stage.bin" => "pc_stage.bin",
        "cloud" => "cloud",
        "cloud.host" => "cloud.host",
        "cloud.ssh" => "cloud.ssh",
        "cloud.bin" => "cloud.bin",
        "ci_gate" => "ci_gate",
        "ci_override" => "ci_override",
        "args" => "args",
        "stdin" => "stdin",
        _ => "field_invalid",
    }
}

fn allow_why(why: &str) -> &'static str {
    match why {
        "not_on_chain" => "not_on_chain",
        "not_a_merge" => "not_a_merge",
        "tree_differs" => "tree_differs",
        "no_accepting_review" => "no_accepting_review",
        "no_checked_merge" => "no_checked_merge",
        "report_missing" => "report_missing",
        "report_differs" => "report_differs",
        "no engine/" => "no_engine",
        "plan_not_accepted" => "plan_not_accepted",
        "gh_error" => "gh_error",
        "gh_exit" => "gh_exit",
        "invalid_json" => "invalid_json",
        "missing_check_runs" => "missing_check_runs",
        "truncated_check_runs" => "truncated_check_runs",
        "invalid_check_run_id" => "invalid_check_run_id",
        "no_matching_check_run" => "no_matching_check_run",
        "missing_or_unreadable" => "missing_or_unreadable",
        "status_not_granted" => "status_not_granted",
        "act_class_mismatch" => "act_class_mismatch",
        "artifact_mismatch" => "artifact_mismatch",
        "target_mismatch" => "target_mismatch",
        "already_used" => "already_used",
        "store_unreadable" => "store_unreadable",
        _ => "",
    }
}

fn allow_pg_ddl_domain(domain: &str) -> Option<&'static str> {
    match domain {
        "work" => Some("work"),
        "corpus" => Some("corpus"),
        _ => None,
    }
}

fn allow_pg_ddl_step(step: &str) -> Option<&'static str> {
    match step {
        "discover-domains" => Some("discover-domains"),
        "dump-domain" => Some("dump-domain"),
        "dump-domain-json" => Some("dump-domain-json"),
        "verify-dump" => Some("verify-dump"),
        "verify-dump-json" => Some("verify-dump-json"),
        "reconcile-indexes" => Some("reconcile-indexes"),
        "rollback-readback" => Some("rollback-readback"),
        "rollback-readback-json" => Some("rollback-readback-json"),
        "refresh-ddl" => Some("refresh-ddl"),
        "refresh-ddl-json" => Some("refresh-ddl-json"),
        "post-check-ddl" => Some("post-check-ddl"),
        "post-check-ddl-json" => Some("post-check-ddl-json"),
        "corpus-capability-missing" => Some("corpus-capability-missing"),
        "corpus-probe" => Some("corpus-probe"),
        "corpus-tree-mismatch" => Some("corpus-tree-mismatch"),
        "check-ddl" => Some("check-ddl"),
        "check-ddl-json" => Some("check-ddl-json"),
        "corpus-recheck-ddl" => Some("corpus-recheck-ddl"),
        "corpus-recheck-ddl-json" => Some("corpus-recheck-ddl-json"),
        "corpus-pack-version-mismatch" => Some("corpus-pack-version-mismatch"),
        "check-ddl-missing-version-metadata" => Some("check-ddl-missing-version-metadata"),
        "rollback-resume-pack-upgrade" => Some("rollback-resume-pack-upgrade"),
        "rollback-resume" => Some("rollback-resume"),
        "pack-upgrade-rollback" => Some("pack-upgrade-rollback"),
        _ => None,
    }
}

fn allow_pg_ddl_why(why: &str) -> Option<&'static str> {
    match why {
        "unknown_backend" => Some("unknown_backend"),
        "spawn_failed" => Some("spawn_failed"),
        _ => None,
    }
}

fn pg_ddl_failure_detail(rec: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(detail) = rec["detail"].as_object() {
        if let Some(step) = detail
            .get("step")
            .and_then(Value::as_str)
            .and_then(allow_pg_ddl_step)
        {
            parts.push(format!("step={step}"));
        }
        if let Some(domain) = detail
            .get("domain")
            .and_then(Value::as_str)
            .and_then(allow_pg_ddl_domain)
        {
            parts.push(format!("domain={domain}"));
        }
        if let Some(why) = detail
            .get("why")
            .and_then(Value::as_str)
            .and_then(allow_pg_ddl_why)
        {
            parts.push(format!("why={why}"));
        }
    }
    parts.join(",")
}

fn allow_installer_name(name: &str) -> &'static str {
    match name {
        "ap" => "ap",
        "ap-backup" => "ap-backup",
        "content" => "content",
        "content-backup" => "content-backup",
        "ap-rollback" => "ap-rollback",
        "content-rollback" => "content-rollback",
        "ont" => "ont",
        "ont-rollback" => "ont-rollback",
        "migrate" => "migrate",
        "etc-check" => "etc-check",
        "etc" => "etc",
        _ => "unknown",
    }
}

fn allow_installer_code(code: &str, exit: Option<i64>) -> String {
    const ALLOWED: &[&str] = &[
        // deliver.rs & end states
        "installed",
        "current",
        "ddl_activated",
        "not_started",
        "failed_restored",
        "failed",
        "unrecorded",
        "refused",
        "same",
        "differs",
        "dead_call",
        "invalid_input",
        "busy",
        "attempt_running",
        "fetch_failed",
        "pair_differs",
        "engine_differs",
        "schema_differs",
        "engine_missing",
        "not_accepted",
        "deliver_ci_pending",
        "deliver_ci_failed",
        "deliver_ci_unverified",
        "deliver_ci_override_invalid",
        "past_not_on_chain",
        "suppressed",
        "held_by_rollback",
        "attempt_exists",
        "attempts_exhausted",
        "disk_low",
        "build_busy",
        "store_refused",
        "store_unreadable",
        "nothing_to_roll_back",
        "schema_install_failed",
        "migrate_failed",
        "roles_install_failed",
        "pg_ddl_failed",
        "pg_pack_version_downgrade",
        "units_failed",
        "units_host_differs",
        "content_refused",
        "content_failed_restored",
        "engine_refused",
        // scripts/install-ap.sh
        "install_lock_unavailable",
        "install_busy",
        "install_dir_unusable",
        "backup_dir_unusable",
        "build_dir_unsafe",
        "build_dir_unusable",
        "install_requires_expected_commit",
        "invalid_expected_commit",
        "missing_cargo_target_dir",
        "cargo_target_dir_not_absolute",
        "cargo_target_dir_inside_repo",
        "origin_main_unavailable",
        "expected_not_origin_main",
        "worktree_add_failed",
        "build_failed",
        "built_binary_missing",
        "installed_sha_unavailable",
        "backup_failed",
        "install_failed",
        "staged_version_mismatch",
        "install_move_failed",
        "installed_version_mismatch_restored",
        "restore_failed",
        "rollback_requires_before_file",
        "rollback_source_missing",
        "rollback_invalid_before_file",
        "rollback_backup_hash_mismatch",
        "rollback_install_failed",
        "rollback_move_failed",
        "unknown_mode",
        "check_takes_no_arguments",
        // host/scripts/install-etc.sh
        "etc_root_invalid",
        "target_not_regular",
        "record_invalid",
        "repository_invalid",
        "tree_differs",
        "commit_unknown",
        "not_forward",
        "history_unreadable",
        "kept_exists",
        "kept_failed",
        "kept_unreadable",
        "kept_invalid",
        "kept_changed",
        "staged_changed",
        "readback_failed",
        "verify_failed",
        "guard_failed",
        "model_list_requires_owner_request",
        "qualification_requires_eval_run",
        "missing_owner_request",
        "source_missing",
        "target_changed",
        "usage",
    ];
    let is_numeric_exit = |p: &str| {
        code.strip_prefix(p)
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    if ALLOWED.contains(&code)
        || is_numeric_exit("etc_exit_")
        || is_numeric_exit("engine_exit_")
        || is_numeric_exit("migrate_exit_")
        || is_numeric_exit("content_exit_")
        || is_numeric_exit("installer_exit_")
        || is_numeric_exit("exit_")
    {
        return code.to_owned();
    }
    match exit {
        Some(n) => format!("installer_exit_{n}"),
        None => "installer_failed".to_owned(),
    }
}

fn checkout_member_name(path: &str) -> String {
    format!("checkout:{}", &digest(path.as_bytes())[..12])
}

fn invocation_id(env: &[(String, String)]) -> Option<&str> {
    env.iter()
        .find(|(k, v)| k == "INVOCATION_ID" && !v.is_empty())
        .map(|(_, v)| v.as_str())
}

fn format_pass_line(invocation: &str, mut members: Vec<PassMember>) -> String {
    let inv = sanitize_pass_str(invocation, PASS_MAX_INVOCATION_BYTES);
    for m in &mut members {
        m.member = sanitize_pass_str(&m.member, PASS_MAX_MEMBER_BYTES);
        m.reason_code = sanitize_pass_str(&m.reason_code, PASS_MAX_REASON_BYTES);
        m.detail = sanitize_pass_str(&m.detail, PASS_MAX_DETAIL_BYTES);
    }
    let render = |ms: &[PassMember]| -> String {
        let items: Vec<Value> = ms
            .iter()
            .map(|m| {
                json!({
                    "member": m.member,
                    "member_result": m.member_result,
                    "reason_code": m.reason_code,
                    "detail": m.detail,
                })
            })
            .collect();
        let obj = json!({
            "schema": 1,
            "service": PASS_SERVICE,
            "invocation": inv,
            "members": items,
        });
        format!("{PASS_PREFIX}{obj}")
    };
    let mut line = render(&members);
    // Reserve 1 byte for the trailing newline written by writeln!.
    let max_line = PASS_MAX_BYTES - 1;
    if line.len() > max_line {
        // Progressively shrink detail fields while keeping every member, member_result, and
        // reason_code intact.
        for cap in [256, 128, 64, 32, 16, 0] {
            for m in &mut members {
                if m.detail.len() > cap {
                    m.detail = truncate_utf8(&m.detail, cap);
                }
            }
            line = render(&members);
            if line.len() <= max_line {
                break;
            }
        }
    }
    if line.len() > max_line {
        for (i, m) in members.iter_mut().enumerate() {
            if m.member.len() > 64 {
                let h = &digest(m.member.as_bytes())[..12];
                m.member = format!("m{i}:{h}");
            }
            m.reason_code = truncate_utf8(&m.reason_code, 48);
        }
        line = render(&members);
    }
    line
}

fn collect_pass_members_with_verdicts(
    rec: &Value,
    is_rollback: bool,
    spoke_verdicts: &HashMap<&'static str, (&'static str, String)>,
) -> Vec<PassMember> {
    let mut members = Vec::new();
    let end = rec["end"].as_str().unwrap_or("unknown");
    let code = rec["code"].as_str().unwrap_or("");
    let outcome_failed = rec["outcome"] == "failed";
    let not_run_reason = if code == "busy" {
        "busy"
    } else if is_rollback {
        "rollback"
    } else {
        "not_run"
    };

    let (deliver_result, deliver_reason, deliver_detail) = if outcome_failed || end == "failed" {
        (
            "failed",
            allow_installer_code(if code.is_empty() { end } else { code }, None),
            String::new(),
        )
    } else if matches!(end, "installed" | "current" | "ddl_activated") {
        ("ok", end.to_owned(), String::new())
    } else if end == "refused" && matches!(code, "busy" | "attempt_exists") {
        ("skipped", code.to_owned(), String::new())
    } else if end == "refused" && code == "invalid_input" {
        let field = rec["detail"]["field"].as_str().unwrap_or("");
        (
            "failed",
            "invalid_input".to_owned(),
            allow_invalid_field(field).to_owned(),
        )
    } else {
        let reason = allow_installer_code(if code.is_empty() { end } else { code }, None);
        let detail = allow_why(rec["detail"]["why"].as_str().unwrap_or("")).to_owned();
        ("failed", reason, detail)
    };
    members.push(PassMember {
        member: "deliver".to_owned(),
        member_result: deliver_result,
        reason_code: deliver_reason,
        detail: deliver_detail,
    });

    if let Some(installers) = rec["installers"].as_array() {
        let mut by_name: Vec<(&'static str, bool, String, usize)> = Vec::new();
        for row in installers {
            let name = allow_installer_name(row["name"].as_str().unwrap_or(""));
            let exit = row["exit"].as_i64();
            let icode = row["code"].as_str().unwrap_or("");
            let row_failed = !matches!((name, exit), (_, Some(0)) | ("etc-check", Some(1)));
            let row_reason = if !row_failed {
                "ok".to_owned()
            } else if !icode.is_empty() {
                allow_installer_code(icode, exit)
            } else if let Some(n) = exit {
                format!("exit_{n}")
            } else {
                "spawn_failed".to_owned()
            };
            if let Some(entry) = by_name.iter_mut().find(|(n, _, _, _)| *n == name) {
                entry.3 += 1;
                if row_failed && !entry.1 {
                    entry.1 = true;
                    entry.2 = row_reason;
                }
            } else {
                by_name.push((name, row_failed, row_reason, 1));
            }
        }
        for (name, failed, reason, runs) in by_name {
            members.push(PassMember {
                member: format!("installer:{name}"),
                member_result: if failed { "failed" } else { "ok" },
                reason_code: reason,
                detail: if runs > 1 {
                    format!("runs={runs}")
                } else {
                    String::new()
                },
            });
        }
    }

    if let Some(roles) = rec["roles"].as_object() {
        let res = roles
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or("failed");
        members.push(PassMember {
            member: "roles".to_owned(),
            member_result: if res == "failed" { "failed" } else { "ok" },
            reason_code: if res == "failed" {
                "roles_install_failed".to_owned()
            } else {
                res.to_owned()
            },
            detail: String::new(),
        });
    }

    if let Some(schema) = rec["schema"].as_object() {
        let migrate = schema
            .get("migrate")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let (mr, rc) = if migrate == "failed" {
            ("failed", "migrate_failed")
        } else if code == "schema_install_failed" {
            ("failed", "schema_install_failed")
        } else if migrate == "ok" {
            ("ok", "migrated")
        } else {
            ("ok", "ok")
        };
        members.push(PassMember {
            member: "schema".to_owned(),
            member_result: mr,
            reason_code: rc.to_owned(),
            detail: String::new(),
        });
    }

    if let Some(pg_ddl) = rec.get("pg_ddl").and_then(Value::as_object) {
        let status = pg_ddl
            .get("status")
            .or_else(|| pg_ddl.get("result"))
            .and_then(Value::as_str);
        let domains = pg_ddl.get("domains").and_then(Value::as_array);
        let mut failed_domains = 0usize;
        let mut deferred_indexes = 0usize;
        if let Some(ds) = domains {
            for d in ds {
                let dres = d.get("result").and_then(Value::as_str);
                if !matches!(dres, Some("current" | "activated" | "held_legacy" | "ok")) {
                    failed_domains += 1;
                }
                if d.get("engine_indexes")
                    .and_then(|ei| ei.get("result"))
                    .and_then(Value::as_str)
                    == Some("deferred")
                {
                    deferred_indexes += 1;
                }
            }
        }
        let is_pg_fail_code = matches!(code, "pg_ddl_failed" | "pg_pack_version_downgrade");
        let status_ok = matches!(status, Some("current" | "activated" | "held_legacy" | "ok"));
        let (mr, rc, detail) = if is_pg_fail_code || !status_ok || failed_domains > 0 {
            let reason = if code == "pg_pack_version_downgrade" {
                "pg_pack_version_downgrade"
            } else {
                "pg_ddl_failed"
            };
            let det = match domains {
                Some(ds) if failed_domains > 0 => {
                    format!("domains={},failed={failed_domains}", ds.len())
                }
                _ => pg_ddl_failure_detail(rec),
            };
            ("failed", reason.to_owned(), det)
        } else {
            let det = if pg_ddl.get("mode").and_then(Value::as_str) == Some("engine_lacks_pg") {
                "mode=engine_lacks_pg".to_owned()
            } else if let Some(ds) = domains {
                if deferred_indexes > 0 {
                    format!("domains={},deferred={deferred_indexes}", ds.len())
                } else {
                    format!("domains={}", ds.len())
                }
            } else {
                String::new()
            };
            ("ok", status.unwrap_or("ok").to_owned(), det)
        };
        members.push(PassMember {
            member: "pg_ddl".to_owned(),
            member_result: mr,
            reason_code: rc,
            detail,
        });
    } else if matches!(code, "pg_ddl_failed" | "pg_pack_version_downgrade") {
        members.push(PassMember {
            member: "pg_ddl".to_owned(),
            member_result: "failed",
            reason_code: code.to_owned(),
            detail: pg_ddl_failure_detail(rec),
        });
    } else if let Some(pre) = rec
        .get("pg_ddl_pre_schema")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        let failed = pre
            .iter()
            .filter(|d| {
                !matches!(
                    d.get("result").and_then(Value::as_str),
                    Some(
                        "activated"
                            | "held_legacy"
                            | "pack_upgrade_rollback_resumed_for_schema"
                            | "pack_upgrade_rolled_back_for_schema"
                            | "current"
                            | "ok"
                    )
                )
            })
            .count();
        let (mr, rc, detail) = if failed > 0 {
            (
                "failed",
                "pg_ddl_failed".to_owned(),
                format!("domains={},failed={failed}", pre.len()),
            )
        } else {
            (
                "ok",
                "pre_schema".to_owned(),
                format!("domains={}", pre.len()),
            )
        };
        members.push(PassMember {
            member: "pg_ddl".to_owned(),
            member_result: mr,
            reason_code: rc,
            detail,
        });
    }

    if let Some(units) = rec["units"].as_array() {
        let mut failed_count = 0usize;
        let mut differs_count = 0usize;
        for u in units {
            let res = u["result"].as_str().unwrap_or("");
            let enabled = u["enabled"].as_bool();
            if res == "failed" || enabled == Some(false) {
                failed_count += 1;
            } else if res == "host_differs" {
                differs_count += 1;
            }
        }
        let (mr, rc, detail) = if failed_count > 0 || code == "units_failed" {
            ("failed", "units_failed", format!("failed={failed_count}"))
        } else if differs_count > 0 || code == "units_host_differs" {
            (
                "failed",
                "units_host_differs",
                format!("host_differs={differs_count}"),
            )
        } else {
            ("ok", "ok", String::new())
        };
        members.push(PassMember {
            member: "units".to_owned(),
            member_result: mr,
            reason_code: rc.to_owned(),
            detail,
        });
    }

    if let Some(etc) = rec.get("etc") {
        if let Some(obj) = etc.as_object() {
            let res = obj
                .get("result")
                .and_then(Value::as_str)
                .unwrap_or("failed");
            let ecode = obj.get("code").and_then(Value::as_str).unwrap_or("");
            let why = allow_why(
                obj.get("detail")
                    .and_then(|d| d.get("why"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            let (mr, rc) = if matches!(res, "same" | "installed") {
                ("ok", res.to_owned())
            } else {
                let etc_exit = rec["installers"].as_array().and_then(|rows| {
                    rows.iter()
                        .find(|r| {
                            matches!(r["name"].as_str(), Some("etc" | "etc-check"))
                                && r["code"].as_str() == Some(ecode)
                                && !ecode.is_empty()
                        })
                        .and_then(|r| r["exit"].as_i64())
                });
                let raw = if ecode.is_empty() { res } else { ecode };
                ("failed", allow_installer_code(raw, etc_exit))
            };
            members.push(PassMember {
                member: "etc".to_owned(),
                member_result: mr,
                reason_code: rc,
                detail: why.to_owned(),
            });
        } else {
            members.push(PassMember {
                member: "etc".to_owned(),
                member_result: "skipped",
                reason_code: not_run_reason.to_owned(),
                detail: String::new(),
            });
        }
    }

    if let Some(scripts) = rec["scripts"].as_array() {
        for row in scripts {
            let name = match row["name"].as_str().unwrap_or("") {
                "ap-adhoc-run" => "ap-adhoc-run",
                "ap-batch-claude" => "ap-batch-claude",
                "ap-batch-vertex" => "ap-batch-vertex",
                _ => "unknown",
            };
            let res = row["result"].as_str().unwrap_or("failed");
            let mr = match res {
                "same" | "written" | "absent" => "ok",
                "busy" => "skipped",
                _ => "failed",
            };
            members.push(PassMember {
                member: format!("scripts:{name}"),
                member_result: mr,
                reason_code: res.to_owned(),
                detail: String::new(),
            });
        }
    }

    if let Some(archive_rows) = rec.get("archive_scripts").and_then(Value::as_array) {
        for row in archive_rows {
            let name = match row["name"].as_str().unwrap_or("") {
                "ap-disk-auto-prune" => "ap-disk-auto-prune",
                "ap-archive" => "ap-archive",
                "ap_storage_denylist.py" => "ap_storage_denylist.py",
                _ => "unknown",
            };
            let res = row["result"].as_str().unwrap_or("failed");
            let mr = match res {
                "same" | "written" => "ok",
                "busy" => "skipped",
                _ => "failed",
            };
            members.push(PassMember {
                member: format!("archive_scripts:{name}"),
                member_result: mr,
                reason_code: res.to_owned(),
                detail: String::new(),
            });
        }
    }

    if let Some(bs) = rec.get("backup_script").and_then(Value::as_object) {
        let res = bs.get("result").and_then(Value::as_str).unwrap_or("failed");
        let mr = match res {
            "written" | "same" => "ok",
            "busy" => "skipped",
            _ => "failed",
        };
        members.push(PassMember {
            member: "backup_script".to_owned(),
            member_result: mr,
            reason_code: res.to_owned(),
            detail: String::new(),
        });
    }

    if let Some(pgc) = rec.get("ont_pg_corpus").and_then(Value::as_object) {
        let res = pgc
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or("failed");
        let code = pgc
            .get("code")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(res);
        let mr = match res {
            "installed" | "same" => "ok",
            "busy" => "skipped",
            _ => "failed",
        };
        members.push(PassMember {
            member: "ont_pg_corpus".to_owned(),
            member_result: mr,
            reason_code: code.to_owned(),
            detail: String::new(),
        });
    }

    if let Some(checkouts_val) = rec.get("checkouts") {
        if let Some(rows) = checkouts_val.as_array() {
            for row in rows {
                let path = row["path"].as_str().unwrap_or("");
                let res = row["result"].as_str().unwrap_or("git_failed");
                let mr = if matches!(res, "current" | "forwarded") {
                    "ok"
                } else {
                    "failed"
                };
                members.push(PassMember {
                    member: checkout_member_name(path),
                    member_result: mr,
                    reason_code: res.to_owned(),
                    detail: String::new(),
                });
            }
        } else {
            members.push(PassMember {
                member: "checkouts".to_owned(),
                member_result: "skipped",
                reason_code: not_run_reason.to_owned(),
                detail: String::new(),
            });
        }
    }

    if let Some(merges) = rec["merges"].as_object() {
        let failed = merges.get("failed").and_then(Value::as_u64).unwrap_or(0);
        let err = merges.get("error").and_then(Value::as_str).unwrap_or("");
        if failed > 0 {
            members.push(PassMember {
                member: "merges".to_owned(),
                member_result: "failed",
                reason_code: if err.is_empty() {
                    "merges_failed".to_owned()
                } else {
                    err.to_owned()
                },
                detail: format!("failed={failed}"),
            });
        } else {
            members.push(PassMember {
                member: "merges".to_owned(),
                member_result: "ok",
                reason_code: "ok".to_owned(),
                detail: String::new(),
            });
        }
    }

    for spoke in ["pc", "pc_stage", "cloud"] {
        if let Some(val) = rec.get(spoke) {
            if let Some(obj) = val.as_object() {
                if let Some((mr, rc)) = spoke_verdicts.get(spoke) {
                    members.push(PassMember {
                        member: format!("spoke:{spoke}"),
                        member_result: mr,
                        reason_code: rc.clone(),
                        detail: String::new(),
                    });
                } else {
                    let res = obj
                        .get("result")
                        .and_then(Value::as_str)
                        .unwrap_or("failed");
                    let scode = obj.get("code").and_then(Value::as_str).unwrap_or("");
                    let (class, slo_hours) = default_spoke_policy(spoke);
                    let mut entry = SpokeStateEntry::default();
                    let (mr, rc) =
                        evaluate_spoke_pass(res, scode, class, slo_hours, &mut entry, 0, "");
                    members.push(PassMember {
                        member: format!("spoke:{spoke}"),
                        member_result: mr,
                        reason_code: rc,
                        detail: String::new(),
                    });
                }
            } else {
                members.push(PassMember {
                    member: format!("spoke:{spoke}"),
                    member_result: "skipped",
                    reason_code: not_run_reason.to_owned(),
                    detail: String::new(),
                });
            }
        }
    }

    members
}

/// Durable per-spoke availability tracking persisted atomically at `<state>/spoke-state.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpokeStateEntry {
    pub offline_since_epoch: Option<u64>,
    pub last_seen_ok_at: Option<String>,
}

const SPOKE_STATE_FILE: &str = "spoke-state.json";

fn default_spoke_policy(spoke: &str) -> (crate::check::AvailabilityClass, u64) {
    match spoke {
        "pc" | "pc_stage" => (
            crate::check::AvailabilityClass::Intermittent,
            crate::check::DEFAULT_STALENESS_SLO_HOURS,
        ),
        "cloud" => (
            crate::check::AvailabilityClass::OnDemand,
            crate::check::DEFAULT_STALENESS_SLO_HOURS,
        ),
        _ => (crate::check::AvailabilityClass::AlwaysOn, 0),
    }
}

/// Resolves `(availability_class, staleness_slo_hours)` for a spoke from optional host policy JSON.
pub fn spoke_policy_for(
    policy: Option<&Value>,
    spoke: &str,
) -> (crate::check::AvailabilityClass, u64) {
    let host_key = match spoke {
        "pc" | "pc_stage" => "pc",
        "cloud" => "cloud",
        _ => return (crate::check::AvailabilityClass::AlwaysOn, 0),
    };
    if let Some(pol) = policy
        && let Ok(avail) = crate::check::host_availability(pol, host_key)
    {
        return avail;
    }
    default_spoke_policy(spoke)
}

/// Classifies one spoke pass result and updates its durable `SpokeStateEntry`.
///
/// - `unreachable` (`res == "unreachable"` or `pc_unreachable`/`cloud_unreachable`) tracks
///   offline duration.
/// - `installed` / `same`: clears `offline_since_epoch`, sets `last_seen_ok_at`, returns `("ok", code)`.
/// - `held`: preserves `offline_since_epoch`, returns `("skipped", code)`.
/// - `suppressed` (`attempt_exists`): post-probe; clears `offline_since_epoch`, returns `("skipped", code)`.
/// - Other `suppressed` codes: post-probe; clear `offline_since_epoch`, return `("failed", code)`.
/// - `engine_unreadable`: pre-probe local outcome; preserves `offline_since_epoch`, returns `("failed", code)`.
/// - Post-probe non-unreachable failures (e.g. `not_accepted`, `pc_push_failed`):
///   clear `offline_since_epoch`, return `("failed", code)`.
/// - `always_on`: failures/unreachable NEVER map to `expected_offline`.
/// - `intermittent`: unreachable `< slo_hours` -> `("expected_offline", "deferred_offline")`;
///   unreachable `>= slo_hours` -> `("failed", "stale_offline")`.
/// - `on_demand`: unreachable -> `("expected_offline", code)`.
#[allow(
    clippy::too_many_arguments,
    reason = "pure spoke evaluator takes explicit policy, entry, and clock inputs for deterministic tests"
)]
pub fn evaluate_spoke_pass(
    res: &str,
    scode: &str,
    class: crate::check::AvailabilityClass,
    slo_hours: u64,
    entry: &mut SpokeStateEntry,
    now_epoch: u64,
    now_stamp: &str,
) -> (&'static str, String) {
    let reason = if scode.is_empty() {
        res.to_owned()
    } else {
        scode.to_owned()
    };
    match res {
        "installed" | "same" => {
            entry.offline_since_epoch = None;
            if !now_stamp.is_empty() {
                entry.last_seen_ok_at = Some(now_stamp.to_owned());
            }
            ("ok", reason)
        }
        "held" => ("skipped", reason),
        "suppressed" if scode == "attempt_exists" => {
            entry.offline_since_epoch = None;
            ("skipped", reason)
        }
        _ => {
            let is_unreachable =
                res == "unreachable" || matches!(scode, "pc_unreachable" | "cloud_unreachable");
            if !is_unreachable {
                // Pre-probe local outcomes never contacted the spoke; keep offline_since_epoch.
                let is_pre_probe = res == "held" || scode == "engine_unreadable";
                if !is_pre_probe {
                    entry.offline_since_epoch = None;
                }
                return ("failed", reason);
            }
            match class {
                crate::check::AvailabilityClass::AlwaysOn => ("failed", reason),
                crate::check::AvailabilityClass::OnDemand => ("expected_offline", reason),
                crate::check::AvailabilityClass::Intermittent => {
                    let since = entry.offline_since_epoch.unwrap_or(now_epoch);
                    entry.offline_since_epoch = Some(since);
                    let slo_secs = slo_hours.saturating_mul(3_600);
                    if now_epoch.saturating_sub(since) >= slo_secs {
                        ("failed", "stale_offline".to_owned())
                    } else {
                        ("expected_offline", "deferred_offline".to_owned())
                    }
                }
            }
        }
    }
}

fn load_spoke_state_file(path: &Path) -> Result<HashMap<String, SpokeStateEntry>, ()> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(_) => return Err(()),
    };
    let Value::Object(map) = serde_json::from_slice::<Value>(&bytes).map_err(|_| ())? else {
        return Err(());
    };
    let mut out = HashMap::new();
    for (k, v) in map {
        let Some(obj) = v.as_object() else {
            return Err(());
        };
        let offline_since_epoch = match obj.get("offline_since_epoch") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or(())?),
        };
        let last_seen_ok_at = match obj.get("last_seen_ok_at") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_str().ok_or(())?.to_owned()),
        };
        out.insert(
            k,
            SpokeStateEntry {
                offline_since_epoch,
                last_seen_ok_at,
            },
        );
    }
    Ok(out)
}

fn save_spoke_state_file(
    state_dir: &Path,
    entries: &HashMap<String, SpokeStateEntry>,
) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::fs::create_dir_all(state_dir)?;
    let mut map = serde_json::Map::new();
    let mut keys: Vec<&String> = entries.keys().collect();
    keys.sort();
    for k in keys {
        let e = &entries[k];
        map.insert(
            k.clone(),
            json!({
                "offline_since_epoch": e.offline_since_epoch,
                "last_seen_ok_at": e.last_seen_ok_at,
            }),
        );
    }
    let body = serde_json::to_vec_pretty(&Value::Object(map))
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = state_dir.join(format!(
        ".{SPOKE_STATE_FILE}.{}.{seq}.tmp",
        std::process::id()
    ));
    let target = state_dir.join(SPOKE_STATE_FILE);
    let res = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(&body)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &target)?;
        let dir = File::open(state_dir)?;
        dir.sync_all()?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal helper injects load/save for fail-closed durability tests"
)]
fn update_spoke_verdicts_with<L, S>(
    rec: &Value,
    policy: Option<&Value>,
    state_dir: &Path,
    now_epoch: u64,
    now_stamp: &str,
    persist: bool,
    load: L,
    save: S,
) -> HashMap<&'static str, (&'static str, String)>
where
    L: FnOnce(&Path) -> Result<HashMap<String, SpokeStateEntry>, ()>,
    S: FnOnce(&Path, &HashMap<String, SpokeStateEntry>) -> std::io::Result<()>,
{
    let present: Vec<(&'static str, &serde_json::Map<String, Value>)> = ["pc", "pc_stage", "cloud"]
        .into_iter()
        .filter_map(|spoke| {
            rec.get(spoke)
                .and_then(Value::as_object)
                .map(|obj| (spoke, obj))
        })
        .collect();
    if present.is_empty() {
        return HashMap::new();
    }
    let state_path = state_dir.join(SPOKE_STATE_FILE);
    let Ok(mut entries) = load(&state_path) else {
        return present
            .into_iter()
            .map(|(spoke, _)| (spoke, ("failed", "spoke_state_unreadable".to_owned())))
            .collect();
    };
    let mut verdicts = HashMap::new();
    for (spoke, obj) in present {
        let res = obj
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or("failed");
        let scode = obj.get("code").and_then(Value::as_str).unwrap_or("");
        let (class, slo_hours) = spoke_policy_for(policy, spoke);
        let entry = entries.entry(spoke.to_owned()).or_default();
        let verdict =
            evaluate_spoke_pass(res, scode, class, slo_hours, entry, now_epoch, now_stamp);
        verdicts.insert(spoke, verdict);
    }
    if persist && save(state_dir, &entries).is_err() {
        for verdict in verdicts.values_mut() {
            *verdict = ("failed", "spoke_state_unwritable".to_owned());
        }
    }
    verdicts
}

/// Evaluates all spoke objects present in `rec`, persists `<state_dir>/spoke-state.json`
/// atomically when `persist` is true and at least one spoke object was present, and returns
/// the `(member_result, reason_code)` verdict per spoke.
///
/// Fails closed with `("failed", "spoke_state_unreadable")` on any non-`NotFound` read or parse
/// error of an existing `spoke-state.json`, and with `("failed", "spoke_state_unwritable")` for
/// every evaluated spoke when persisting fails (including write, rename, or parent-dir `fsync`).
pub fn update_spoke_verdicts(
    rec: &Value,
    policy: Option<&Value>,
    state_dir: &Path,
    now_epoch: u64,
    now_stamp: &str,
    persist: bool,
) -> HashMap<&'static str, (&'static str, String)> {
    update_spoke_verdicts_with(
        rec,
        policy,
        state_dir,
        now_epoch,
        now_stamp,
        persist,
        load_spoke_state_file,
        save_spoke_state_file,
    )
}

fn emit_pass_line(env: &[(String, String)], rec: &Value, is_rollback: bool) {
    emit_pass_line_with_verdicts(env, rec, is_rollback, &HashMap::new());
}

fn emit_pass_line_with_verdicts(
    env: &[(String, String)],
    rec: &Value,
    is_rollback: bool,
    spoke_verdicts: &HashMap<&'static str, (&'static str, String)>,
) {
    if let Some(inv) = invocation_id(env) {
        let members = collect_pass_members_with_verdicts(rec, is_rollback, spoke_verdicts);
        let line = format_pass_line(inv, members);
        let _ = writeln!(std::io::stderr(), "{line}");
    }
}

/// Whether `last.json` keeps the record of an earlier run of this systemd invocation (R84): that run
/// installed and this one found nothing to do, or a unit file of that run failed, which a later run
/// may leave as it is. A run that fails itself (exit 3, 4 or 5) is always written.
fn earlier_run_says_more(earlier: &Value, rec: &Value, exit: u8) -> bool {
    let etc_failed = rec["etc"]["result"]
        .as_str()
        .is_some_and(|r| !["same", "installed"].contains(&r));
    let nothing_to_do = rec["end"] == "current"
        && !etc_failed
        && rec["merges"]["failed"].as_u64().unwrap_or(0) == 0;
    let installed = ["installed", "ddl_activated"].contains(&earlier["end"].as_str().unwrap_or(""));
    rec["by"].as_str().is_some_and(|b| b.starts_with("timer:"))
        && earlier["by"] == rec["by"]
        && exit <= 2
        && (earlier["code"] == "units_failed" || (installed && nothing_to_do))
}

/// One call: the record and the exit code. The record is in `<state>/last.json` for every end but
/// `invalid_input`, unless an earlier run of the same invocation says more (R84).
pub fn execute(s: &mut impl System, r: &Value) -> (Value, u8) {
    let env = s.environment();
    if let Err(field) = check(r) {
        let out = invalid(&field);
        emit_pass_line(&env, &out.0, false);
        return out;
    }
    let text = |k: &str| r[k].as_str().unwrap_or_default().to_owned();
    let name = text("repository")
        .split_once('/')
        .map(|(_, n)| n.to_owned())
        .unwrap_or_default();
    let state = text("state").trim_end_matches('/').to_owned();
    let mut c = Call {
        r,
        clone: format!("{state}/{name}"),
        state,
        dir: var(&env, "AP_INSTALL_DIR", "/usr/local/bin"),
        backup: var(&env, "AP_BACKUP_DIR", "/var/lib/agent-platform/install"),
        dst: var(&env, "AP_CONTENT_DST", "/root/.agents"),
        units: var(&env, "AP_UNIT_DIR", "/etc/systemd/system"),
        bk: var(
            &env,
            "AP_CONTENT_BACKUP_DIR",
            "/var/backups/agent-platform-content",
        ),
        rec: record(),
        by: r.get("by").cloned().unwrap_or_else(|| {
            let id = env
                .iter()
                .find(|(k, v)| k == "INVOCATION_ID" && !v.is_empty());
            json!(id.map_or("timer".into(), |(_, v)| format!("timer:{v}")))
        }),
        lock: None,
        sums: RefCell::default(),
        ont_dir: var(&env, "ONT_INSTALL_BIN_DIR", "/usr/local/bin"),
        ont_state: var(&env, "ONT_INSTALL_STATE_DIR", "/var/lib/ontology-platform"),
        etc: None,
        etc_same: false,
        pc: None,
        pc_stage: None,
        cloud: None,
        failed: None,
        pair_installed: None,
        step6_commits: vec![],
        step6_reviews: HashMap::new(),
        scripts_at: None,
        install_lock: var(&env, "AP_INSTALL_LOCK", "/run/lock/ap-install.lock"),
        lib_dir: var(&env, "AP_LIB_DIR", "/usr/local/lib/agent-platform"),
        archive_scripts_ran: false,
        ci_override_word: None,
        deliver_wait_seconds: None,
        attempt_start_wall: None,
        build_seconds: None,
        env,
    };
    if let Some(e) = r.get("etc") {
        let name = e["repository"].as_str().and_then(|v| v.split_once('/'));
        c.etc = Some(format!("{}/{}", c.state, name.map_or("", |(_, n)| n)));
        c.etc_same = e["repository"] == r["repository"];
        c.rec["etc"] = Value::Null;
    }
    if r.get("checkouts").is_some() {
        c.rec["checkouts"] = Value::Null;
    }
    // A timer request (no `by`) without a member for a checks account takes it from the host policy's
    // `hosts`, so one value names each worker (`specs/ap/deliver.md` R60, R62).
    let hosts = if r.get("by").is_none() && (r.get("pc").is_none() || r.get("cloud").is_none()) {
        crate::work::policy(s)
            .ok()
            .flatten()
            .and_then(|policy| crate::check::all_hosts(&policy).ok().flatten())
    } else {
        None
    };
    let takes = |name: &str| {
        ["pc", "pc_stage", "cloud"]
            .iter()
            .all(|m| r.get(*m).is_none_or(|t| t["host"] != name))
    };
    if let Some(p) = r.get("pc") {
        c.pc = Some(RemoteTarget {
            host: p["host"].as_str().unwrap_or_default().to_owned(),
            ssh: p["ssh"].as_str().unwrap_or_default().to_owned(),
            bin: p["bin"].as_str().unwrap_or_default().to_owned(),
        });
        c.rec["pc"] = Value::Null;
    } else if takes("pc")
        && let Some(hosts) = &hosts
        && valid_pc_ssh(&hosts.pc.ssh)
    {
        c.pc = Some(RemoteTarget {
            host: "pc".to_owned(),
            ssh: hosts.pc.ssh.clone(),
            bin: crate::watch::drift::DEFAULT_PC_ONT.to_owned(),
        });
        c.rec["pc"] = Value::Null;
    }
    if let Some(p) = r.get("pc_stage") {
        c.pc_stage = Some(RemoteTarget {
            host: p["host"].as_str().unwrap_or_default().to_owned(),
            ssh: p["ssh"].as_str().unwrap_or_default().to_owned(),
            bin: p["bin"].as_str().unwrap_or_default().to_owned(),
        });
        c.rec["pc_stage"] = Value::Null;
    }
    if let Some(cl) = r.get("cloud") {
        c.cloud = Some(RemoteTarget {
            host: cl["host"].as_str().unwrap_or_default().to_owned(),
            ssh: cl["ssh"].as_str().unwrap_or_default().to_owned(),
            bin: cl["bin"].as_str().unwrap_or_default().to_owned(),
        });
        c.rec["cloud"] = Value::Null;
    } else if takes("cloud")
        && let Some(cloud) = hosts.as_ref().and_then(|h| h.cloud.as_ref())
    {
        // Delivery still never starts a stopped VM.
        c.cloud = Some(RemoteTarget {
            host: "cloud".to_owned(),
            ssh: cloud.ssh.clone(),
            bin: crate::check::DEFAULT_CLOUD_ONT.to_owned(),
        });
        c.rec["cloud"] = Value::Null;
    }
    (c.rec["by"], c.rec["repository"]) = (c.by.clone(), r["repository"].clone());
    let made = std::fs::create_dir_all(&c.state).is_ok();
    c.lock = take(&var(&c.env, "AP_DELIVER_LOCK", "/run/lock/ap-deliver.lock"));
    let result = match c.lock {
        Some(_) => deliver(s, &mut c),
        None => Err(No("busy", Value::Null)),
    };
    if let Err(No(code, detail)) = result {
        // The two ends of the schema step come after an effect: a person acts.
        let after = [
            "schema_install_failed",
            "migrate_failed",
            "roles_install_failed",
            "rollback_failed",
        ]
        .contains(&code);
        let end = if after { "failed" } else { "refused" };
        (c.rec["end"], c.rec["code"], c.rec["detail"]) = (json!(end), json!(code), detail);
    }
    let code = c.rec["code"].as_str().unwrap_or_default();
    let exit = match (c.rec["end"].as_str(), c.rec["outcome"] == "failed") {
        (_, true) | (Some("failed"), _) => 4,
        (Some("installed" | "current" | "ddl_activated"), _) => 0,
        (Some("refused"), _) if ["suppressed", "attempts_exhausted"].contains(&code) => 3,
        (Some("refused"), _)
            if ["pair_differs", "attempt_running"].contains(&code) && r.get("by").is_none() =>
        {
            3
        }
        (Some("refused"), _) => 2,
        (Some("not_started" | "failed_restored"), _) => 3,
        _ => 5,
    };
    // The configuration files, then the fast-forward of the listed checkouts: only after an end
    // `current` or `installed` of a call that is no rollback, and neither changes `end`, `code` nor the
    // exit (R54, R2).
    let ended = matches!(
        c.rec["end"].as_str(),
        Some("installed" | "current" | "ddl_activated")
    );
    if ended && r.get("rollback").is_none() && c.etc.is_some() {
        c.rec["etc"] = configuration(s, &mut c);
    }
    if ended && let Some((base, to)) = c.scripts_at.clone() {
        if !c.archive_scripts_ran {
            let ready = archive_scripts(s, &mut c, &base, &to);
            if ready && r.get("rollback").is_none() {
                retry_archive_units(s, &mut c, &base, &to);
            }
        }
        scripts(s, &mut c, &base, &to);
        backup_script(s, &mut c, &base, &to);
    }
    if ended
        && r.get("rollback").is_none()
        && let Some(tip) = c.rec["tip"].as_str().map(str::to_owned)
        && hex40(&tip)
    {
        ont_pg_corpus(s, &mut c, &tip);
    }
    if let (true, None, Some(list)) = (ended, r.get("rollback"), r["checkouts"].as_array()) {
        let rows: Vec<Value> = list
            .iter()
            .filter_map(Value::as_str)
            .map(|p| forward(s, p))
            .collect();
        c.rec["checkouts"] = json!(rows);
    }
    if ended && r.get("rollback").is_none() {
        c.rec["merges"] = mark_merges(s, &c);
    }
    if ended
        && r.get("rollback").is_none()
        && let Some(pc) = c.pc.clone()
    {
        c.rec["pc"] = pc_push(s, &mut c, &pc, "pc");
    }
    // The stage account takes the same bytes, with its own attempts, limits and record (R62).
    if ended
        && r.get("rollback").is_none()
        && let Some(stage) = c.pc_stage.clone()
    {
        c.rec["pc_stage"] = pc_push(s, &mut c, &stage, "pc");
    }
    if ended
        && r.get("rollback").is_none()
        && let Some(cloud) = c.cloud.clone()
    {
        c.rec["cloud"] = pc_push(s, &mut c, &cloud, "cloud");
    }
    if made && !ended {
        c.rec["output"] = keep_output(&c);
    }
    let last = format!("{}/last.json", c.state);
    let earlier: Value = std::fs::read(&last)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if made && !earlier_run_says_more(&earlier, &c.rec, exit) {
        let _ = write(&last, format!("{}\n", c.rec).as_bytes());
    }
    let has_spoke = ["pc", "pc_stage", "cloud"]
        .iter()
        .any(|k| c.rec.get(*k).is_some_and(Value::is_object));
    let spoke_verdicts = if has_spoke {
        let wall = s.wall();
        let now_epoch = wall
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let now_stamp = stamp(wall);
        let policy = crate::work::policy(s).ok().flatten();
        update_spoke_verdicts(
            &c.rec,
            policy.as_ref(),
            Path::new(&c.state),
            now_epoch,
            &now_stamp,
            made,
        )
    } else {
        HashMap::new()
    };
    drop(c.lock);
    emit_pass_line_with_verdicts(&c.env, &c.rec, r.get("rollback").is_some(), &spoke_verdicts);
    (c.rec, exit)
}
/// `ap deliver check`: the request check of `execute` and nothing after it: no state directory, no
/// lock, no call, no record on disk (`specs/ap/deliver.md` R8).
pub fn check_request(r: &Value) -> (Value, u8) {
    match check(r) {
        Ok(()) => (json!({"status": "ok"}), 0),
        Err(field) => invalid(&field),
    }
}
/// `ap deliver accepts --clone <dir> <commit>`: the pinned tree test for one commit of `clone`,
/// with no stdin, no store read, no network call, no lock and no install (`specs/ap/deliver.md` R10, R75).
pub fn accepts_request(s: &mut impl System, clone: &str, commit: &str) -> (Value, u8) {
    let (resolved, verdict) = crate::accept::check(s, clone, commit);
    let shown = resolved.as_deref().unwrap_or(commit);
    let exit = match verdict {
        crate::accept::Tree::SecondParent | crate::accept::Tree::MachineMerge => 0,
        crate::accept::Tree::Differs | crate::accept::Tree::NotAMerge => 1,
        crate::accept::Tree::Unreadable => 2,
    };
    (json!({"commit": shown, "tree": verdict.as_str()}), exit)
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    if argv.first().is_some_and(|a| a == "accepts") {
        let (rec, exit) = match argv {
            [_, flag, clone, commit] if flag == "--clone" => {
                match (clone.to_str(), commit.to_str()) {
                    (Some(clone), Some(commit)) if !clone.is_empty() && !commit.is_empty() => {
                        accepts_request(&mut Host, clone, commit)
                    }
                    _ => invalid("args"),
                }
            }
            _ => invalid("args"),
        };
        let _ = writeln!(std::io::stdout(), "{rec}");
        return ExitCode::from(exit);
    }
    let only_check = argv.len() == 1 && argv[0] == "check";
    let only_plan = argv.len() == 1 && argv[0] == "plan";
    let mut bytes = vec![];
    let read = std::io::stdin()
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .is_ok()
        && bytes.len() as u64 <= LIMIT;
    let (rec, exit) = if !argv.is_empty() && !only_check && !only_plan {
        let out = invalid("args");
        emit_pass_line(&Host.environment(), &out.0, false);
        out
    } else if !read {
        let out = invalid("stdin");
        if !only_check && !only_plan {
            emit_pass_line(&Host.environment(), &out.0, false);
        }
        out
    } else if only_check {
        check_request(&serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    } else if only_plan {
        crate::deliver_apollo::plan_request(&bytes)
    } else {
        execute(
            &mut Host,
            &serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    };
    let _ = writeln!(std::io::stdout(), "{rec}");
    ExitCode::from(exit)
}

#[cfg(test)]
mod pg_ddl_tests {
    // spec: specs/ap/deliver.md#R81
    use super::*;
    use crate::host::{Answer, Reply};
    use std::collections::{BTreeMap, VecDeque};

    struct FakePg {
        has_pg_backend: bool,
        ont_help: String,
        responses: VecDeque<Answer>,
        calls: Vec<(String, Vec<String>)>,
    }

    impl System for FakePg {
        fn call(&mut self, program: &str, args: &[String], _input: &Value, _ms: u64) -> Answer {
            self.calls.push((program.to_owned(), args.to_vec()));
            if program.ends_with("/ont") && args == ["help"] {
                return Ok(Reply {
                    success: true,
                    exit: Some(0),
                    bytes: self.ont_help.as_bytes().to_vec(),
                    stdout: self.ont_help.as_bytes().to_vec(),
                });
            }
            if program == "docker" && args.iter().any(|a| a.contains("pg_namespace")) {
                return Ok(Reply {
                    success: true,
                    exit: Some(0),
                    bytes: Vec::new(),
                    stdout: Vec::new(),
                });
            }
            self.responses.pop_front().unwrap_or_else(|| {
                Ok(Reply {
                    success: false,
                    exit: Some(1),
                    bytes: format!("unexpected call: {program} {args:?}").into_bytes(),
                    stdout: Vec::new(),
                })
            })
        }

        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if path.ends_with("/backend.json") && self.has_pg_backend {
                return Ok(br#"{"backend":"postgresql"}"#.to_vec());
            }
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        }

        fn path_exists(&self, path: &str) -> bool {
            path == "/tmp/store" || !self.has_pg_backend
        }
    }

    fn ok_out(s: &str) -> Answer {
        Ok(Reply {
            success: true,
            exit: Some(0),
            bytes: s.as_bytes().to_vec(),
            stdout: s.as_bytes().to_vec(),
        })
    }

    fn fake_call(r: &Value) -> Call<'_> {
        Call {
            r,
            state: "/tmp/st".into(),
            clone: "/tmp/repo".into(),
            dir: "/tmp/bin".into(),
            backup: "/tmp/bk".into(),
            dst: "/tmp/dst".into(),
            bk: "/tmp/dbk".into(),
            env: vec![("ONT_STORE_DIR".into(), "/tmp/store".into())],
            rec: record(),
            by: Value::Null,
            lock: None,
            units: "/tmp/units".into(),
            sums: RefCell::new(HashMap::new()),
            ont_dir: "/tmp/ont".into(),
            ont_state: "/tmp/ont-st".into(),
            etc: None,
            etc_same: false,
            pc: None,
            pc_stage: None,
            cloud: None,
            failed: None,
            pair_installed: None,
            step6_commits: vec![],
            step6_reviews: HashMap::new(),
            scripts_at: None,
            install_lock: "/tmp/ilock".into(),
            lib_dir: "/tmp/lib".into(),
            archive_scripts_ran: false,
            ci_override_word: None,
            deliver_wait_seconds: None,
            attempt_start_wall: None,
            build_seconds: None,
        }
    }

    #[test]
    fn f4_2_help_token_matching_is_exact() {
        assert!(help_lists_pg_check_ddl(
            r#"{"commands":[{"command":"pg check-ddl"}]}"#
        ));
        assert!(!help_lists_pg_check_ddl(
            r#"{"commands":[{"command":"pg check-ddl-extra"}]}"#
        ));
        assert!(!help_lists_pg_check_ddl(
            r#"{"commands":[{"command":"schema check"}]}"#
        ));
    }

    #[test]
    fn f4_2_legacy_binary_records_held_legacy_with_zero_ont_pg_calls() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"schema check"}]}"#.into(),
            responses: VecDeque::new(),
            calls: vec![],
        };
        let out = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect("must not fail");
        assert_eq!(out, PgDdlOutcome::HeldLegacy);
        assert_eq!(c.rec["pg_ddl"]["result"], "held_legacy");
        assert_eq!(c.rec["pg_ddl"]["mode"], "engine_lacks_pg");
        assert_eq!(c.rec["pg_ddl"]["readback"], "legacy_smoke");
        assert!(
            !s.calls
                .iter()
                .any(|(_, a)| a.first().map(String::as_str) == Some("pg")),
            "must make ZERO ont pg calls on legacy binary: {:?}",
            s.calls
        );
    }

    #[test]
    fn f4_3_pre_schema_finishes_backfilling_before_schema_step() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            responses: VecDeque::from([
                ok_out(
                    r#"{"status":"drift","ok":false,"phase":"backfilling","hot_pack_version":2,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
                ),
                ok_out(r#"{"ok":true,"file":"/var/lib/agent-platform/pg/ddl-backups/w.dump"}"#),
                ok_out(
                    r#"{"ok":true,"manifest":"/var/lib/agent-platform/pg/ddl-backups/w.dump.verify.json","dump_sha256":"aa","staging_restore_verified":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","changed":true,"phase":"active","hot_pack_version":2,"ddl_digest":"dd","elapsed_ms":42}"#,
                ),
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
                ),
            ]),
            calls: vec![],
        };
        let _ = pg_ddl_step(&mut s, &mut c, PgDdlStage::PreSchema).expect("converges");
        assert_eq!(c.rec["pg_ddl_pre_schema"][0]["result"], "activated");
        assert!(
            !s.calls
                .iter()
                .any(|(_, a)| a.iter().any(|t| t == "--allow-unverified-restore")),
            "deliver must never pass --allow-unverified-restore"
        );
    }

    #[test]
    fn f4_3_pre_schema_finishes_rolling_back() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            responses: VecDeque::from([
                ok_out(
                    r#"{"status":"drift","ok":false,"phase":"rolling_back","hot_pack_version":1,"expected_hot_pack_version":2,"hold_auto_reactivate":true,"rollback_reason":"operator","pack_upgrade_required":false,"pack_version_newer":false}"#,
                ),
                ok_out(
                    r#"{"status":"ok","changed":true,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":true,"rollback_reason":"operator","needs_full_recompute":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":true,"rollback_reason":"operator","needs_full_recompute":true}"#,
                ),
            ]),
            calls: vec![],
        };
        let _ = pg_ddl_step(&mut s, &mut c, PgDdlStage::PreSchema).expect("finishes rollback");
        assert_eq!(
            c.rec["pg_ddl_pre_schema"][0]["mode"],
            "rollback_resumed_operator"
        );
        assert_eq!(c.rec["pg_ddl_pre_schema"][0]["result"], "held_legacy");
    }

    #[test]
    fn w10c_f6_pack_version_newer_refuses_downgrade() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            responses: VecDeque::from([ok_out(
                r#"{"status":"drift","ok":false,"phase":"active","hot_pack_version":3,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":true}"#,
            )]),
            calls: vec![],
        };
        let err = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect_err("must refuse");
        assert_eq!(err.0, "pg_pack_version_downgrade");
    }

    #[test]
    fn w10c_f7_pre_schema_resolves_active_v1_mismatch_before_schema_step() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            responses: VecDeque::from([
                ok_out(
                    r#"{"status":"drift","ok":false,"phase":"active","hot_pack_version":1,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":true,"pack_version_newer":false}"#,
                ),
                ok_out(r#"{"ok":true,"file":"/var/lib/agent-platform/pg/ddl-backups/w.dump"}"#),
                ok_out(
                    r#"{"ok":true,"manifest":"/var/lib/agent-platform/pg/ddl-backups/w.dump.verify.json","dump_sha256":"aa","staging_restore_verified":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","changed":true,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":false,"rollback_reason":"pack_upgrade","target_pack_version":2,"needs_full_recompute":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":false,"rollback_reason":"pack_upgrade","target_pack_version":2,"needs_full_recompute":true}"#,
                ),
            ]),
            calls: vec![],
        };
        let _ = pg_ddl_step(&mut s, &mut c, PgDdlStage::PreSchema).expect("rolls back for schema");
        assert_eq!(
            c.rec["pg_ddl_pre_schema"][0]["result"],
            "pack_upgrade_rolled_back_for_schema"
        );
        assert!(
            s.calls
                .iter()
                .any(|(_, a)| a.contains(&"pack-upgrade".to_owned()))
        );
        assert!(
            !s.calls
                .iter()
                .any(|(_, a)| a.iter().any(|t| t == "refresh-ddl")),
            "PreSchema must defer refresh-ddl until after schema_step()"
        );
    }

    #[test]
    fn w10c_f9_pack_upgrade_2_step_rollout_verifies_backup_and_expect_legacy() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            responses: VecDeque::from([
                ok_out(
                    r#"{"status":"drift","ok":false,"phase":"active","hot_pack_version":1,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":true,"pack_version_newer":false}"#,
                ),
                ok_out(r#"{"ok":true,"file":"/var/lib/agent-platform/pg/ddl-backups/w.dump"}"#),
                ok_out(
                    r#"{"ok":true,"manifest":"/var/lib/agent-platform/pg/ddl-backups/w.dump.verify.json","dump_sha256":"cc","staging_restore_verified":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","changed":true,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":false,"rollback_reason":"pack_upgrade","target_pack_version":2,"needs_full_recompute":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":false,"rollback_reason":"pack_upgrade","target_pack_version":2,"needs_full_recompute":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","changed":true,"phase":"active","hot_pack_version":2,"ddl_digest":"ff","elapsed_ms":55}"#,
                ),
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"hold_auto_reactivate":false}"#,
                ),
            ]),
            calls: vec![],
        };
        let out = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect("upgraded");
        assert_eq!(out, PgDdlOutcome::Activated);
        assert_eq!(c.rec["pg_ddl"]["domains"][0]["to_pack_version"], 2);
        let rb_call = s
            .calls
            .iter()
            .find(|(_, a)| a.iter().any(|t| t == "rollback-ddl"))
            .expect("rollback-ddl invoked");
        assert!(rb_call.1.contains(&"--reason".to_owned()));
        assert!(rb_call.1.contains(&"pack-upgrade".to_owned()));
        assert!(rb_call.1.contains(&"--verified-backup".to_owned()));
    }

    #[test]
    fn w10c_crash_point_2_rolled_back_pack_upgrade_resumes_refresh() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            responses: VecDeque::from([
                ok_out(
                    r#"{"status":"drift","ok":false,"phase":"rolled_back","hot_pack_version":0,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"rollback_reason":"pack_upgrade","target_pack_version":2,"pack_upgrade_required":false,"pack_version_newer":false,"needs_full_recompute":true}"#,
                ),
                // W10C-F9: mandatory legacy readback check BEFORE refresh-ddl!
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":false,"rollback_reason":"pack_upgrade","target_pack_version":2,"needs_full_recompute":true}"#,
                ),
                ok_out(r#"{"ok":true,"file":"/var/lib/agent-platform/pg/ddl-backups/w.dump"}"#),
                ok_out(
                    r#"{"ok":true,"manifest":"/var/lib/agent-platform/pg/ddl-backups/w.dump.verify.json","dump_sha256":"dd","staging_restore_verified":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","changed":true,"phase":"active","hot_pack_version":2,"ddl_digest":"gg","elapsed_ms":33}"#,
                ),
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
                ),
            ]),
            calls: vec![],
        };
        let out = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect("resumed refresh");
        assert_eq!(out, PgDdlOutcome::Activated);
        assert!(
            !s.calls
                .iter()
                .any(|(_, a)| a.iter().any(|t| t == "rollback-ddl"))
        );
        assert!(
            s.calls
                .iter()
                .any(|(_, a)| a.iter().any(|t| t == "--expect-legacy"))
        );
    }

    #[test]
    fn w10c_f6_v1_binary_rollback_missing_version_metadata_fails_closed() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            // Exact v1 check-ddl response shape (lacks expected_hot_pack_version / pack_version_newer / pack_upgrade_required).
            responses: VecDeque::from([ok_out(
                r#"{"status":"drift","ok":false,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":false,"needs_full_recompute":true}"#,
            )]),
            calls: vec![],
        };
        let err = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect_err("must fail closed");
        assert_eq!(err.0, "pg_ddl_failed");
        assert_eq!(err.1["step"], "check-ddl-missing-version-metadata");
        assert!(
            !s.calls
                .iter()
                .any(|(_, a)| a.iter().any(|t| t == "refresh-ddl"))
        );
    }

    #[test]
    fn w10c_f7_successive_ticks_schema_bump_then_activate() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            responses: VecDeque::from([
                // PreSchema: active(v1) -> backup -> rollback-ddl pack-upgrade -> expect-legacy
                ok_out(
                    r#"{"status":"drift","ok":false,"phase":"active","hot_pack_version":1,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":true,"pack_version_newer":false}"#,
                ),
                ok_out(r#"{"ok":true,"file":"/var/lib/agent-platform/pg/ddl-backups/w1.dump"}"#),
                ok_out(
                    r#"{"ok":true,"manifest":"/var/lib/agent-platform/pg/ddl-backups/w1.dump.verify.json","dump_sha256":"11","staging_restore_verified":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","changed":true,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":false,"rollback_reason":"pack_upgrade","target_pack_version":2,"needs_full_recompute":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":false,"rollback_reason":"pack_upgrade","target_pack_version":2,"needs_full_recompute":true}"#,
                ),
                // Activate (after schema_step bumped pin): rolled_back(pack_upgrade) -> expect-legacy -> fresh backup -> refresh-ddl -> check-ddl
                ok_out(
                    r#"{"status":"drift","ok":false,"phase":"rolled_back","hot_pack_version":0,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"rollback_reason":"pack_upgrade","target_pack_version":2,"pack_upgrade_required":false,"pack_version_newer":false,"needs_full_recompute":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"rolled_back","hot_pack_version":0,"hold_auto_reactivate":false,"rollback_reason":"pack_upgrade","target_pack_version":2,"needs_full_recompute":true}"#,
                ),
                ok_out(r#"{"ok":true,"file":"/var/lib/agent-platform/pg/ddl-backups/w2.dump"}"#),
                ok_out(
                    r#"{"ok":true,"manifest":"/var/lib/agent-platform/pg/ddl-backups/w2.dump.verify.json","dump_sha256":"22","staging_restore_verified":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","changed":true,"phase":"active","hot_pack_version":2,"ddl_digest":"h2","elapsed_ms":40}"#,
                ),
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
                ),
            ]),
            calls: vec![],
        };
        let _ = pg_ddl_step(&mut s, &mut c, PgDdlStage::PreSchema).expect("PreSchema ok");
        assert_eq!(
            c.rec["pg_ddl_pre_schema"][0]["result"],
            "pack_upgrade_rolled_back_for_schema"
        );
        let out = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect("Activate ok");
        assert_eq!(out, PgDdlOutcome::Activated);
        assert_eq!(c.rec["pg_ddl"]["domains"][0]["backup_sha256"], "22");
    }

    #[test]
    fn w10c_f8_stale_corpus_binary_refuses_false_current() {
        struct FakeCorpusMismatch {
            responses: VecDeque<Answer>,
        }
        impl System for FakeCorpusMismatch {
            fn call(&mut self, program: &str, args: &[String], _input: &Value, _ms: u64) -> Answer {
                if program.ends_with("/ont") && args == ["help"] {
                    return ok_out(r#"{"commands":[{"command":"pg check-ddl"}]}"#);
                }
                if program.ends_with("/ont") && args == ["--version"] {
                    return Ok(Reply {
                        success: false,
                        exit: Some(1),
                        bytes: Vec::new(),
                        stdout: Vec::new(),
                    });
                }
                if program.ends_with("/ont-pg-corpus") && args == ["help"] {
                    return ok_out("usage: ont-pg-corpus check-ddl");
                }
                if program == "docker" && args.iter().any(|a| a.contains("pg_namespace")) {
                    return ok_out("1\n");
                }
                if program == "docker" && args.first().map(String::as_str) == Some("inspect") {
                    return ok_out("pgvector/pgvector:pg17\n");
                }
                self.responses.pop_front().unwrap_or_else(|| {
                    Ok(Reply {
                        success: false,
                        exit: Some(1),
                        bytes: b"unexpected".to_vec(),
                        stdout: Vec::new(),
                    })
                })
            }
            fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
                if path.ends_with("/backend.json") {
                    return Ok(br#"{"backend":"postgresql"}"#.to_vec());
                }
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            }
        }
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakeCorpusMismatch {
            responses: VecDeque::from([
                // work check-ddl (v2)
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false,"installed_ddl_digest":"w2"}"#,
                ),
                // stale corpus check-ddl (v1 binary!)
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":1,"expected_hot_pack_version":1,"hold_auto_reactivate":false,"installed_ddl_digest":"c1"}"#,
                ),
            ]),
        };
        let err = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate)
            .expect_err("must refuse stale corpus");
        assert_eq!(err.0, "pg_ddl_failed");
        assert_eq!(err.1["step"], "corpus-pack-version-mismatch");
    }

    #[test]
    fn w10c_f8_corpus_discovery_failure_fails_closed() {
        struct FakeDiscFail;
        impl System for FakeDiscFail {
            fn call(&mut self, program: &str, args: &[String], _input: &Value, _ms: u64) -> Answer {
                if program.ends_with("/ont") && args == ["help"] {
                    return ok_out(r#"{"commands":[{"command":"pg check-ddl"}]}"#);
                }
                if program.ends_with("/ont") && args == ["--version"] {
                    return Ok(Reply {
                        success: false,
                        exit: Some(1),
                        bytes: Vec::new(),
                        stdout: Vec::new(),
                    });
                }
                Ok(Reply {
                    success: false,
                    exit: Some(1),
                    bytes: b"docker down".to_vec(),
                    stdout: Vec::new(),
                })
            }
            fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
                if path.ends_with("/backend.json") {
                    return Ok(br#"{"backend":"postgresql"}"#.to_vec());
                }
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            }
        }
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakeDiscFail;
        let err = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect_err("must fail closed");
        assert_eq!(err.0, "pg_ddl_failed");
        assert_eq!(err.1["step"], "discover-domains");
    }

    #[test]
    fn post_rollback_hold_emits_held_legacy_without_reactivating() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            responses: VecDeque::from([ok_out(
                r#"{"status":"drift","ok":false,"phase":"rolled_back","hot_pack_version":0,"expected_hot_pack_version":2,"hold_auto_reactivate":true,"rollback_reason":"operator","pack_upgrade_required":false,"pack_version_newer":false}"#,
            )]),
            calls: vec![],
        };
        let out = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect("held_legacy ok");
        assert_eq!(out, PgDdlOutcome::HeldLegacy);
        assert_eq!(c.rec["pg_ddl"]["status"], "held_legacy");
        assert_eq!(c.rec["pg_ddl"]["domains"][0]["result"], "held_legacy");
        assert!(
            !s.calls
                .iter()
                .any(|(_, a)| a.iter().any(|t| t == "refresh-ddl"))
        );
    }

    #[test]
    fn bootstrap_tick_3_activates_legacy_schema_with_verified_backup() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            responses: VecDeque::from([
                ok_out(
                    r#"{"status":"drift","ok":false,"phase":"legacy_v0","hot_pack_version":0,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
                ),
                ok_out(r#"{"ok":true,"file":"/var/lib/agent-platform/pg/ddl-backups/w.dump"}"#),
                ok_out(
                    r#"{"ok":true,"manifest":"/var/lib/agent-platform/pg/ddl-backups/w.dump.verify.json","dump_sha256":"bb","staging_restore_verified":true}"#,
                ),
                ok_out(
                    r#"{"status":"ok","changed":true,"phase":"active","hot_pack_version":2,"ddl_digest":"ee","elapsed_ms":100}"#,
                ),
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
                ),
            ]),
            calls: vec![],
        };
        let out = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect("activated");
        assert_eq!(out, PgDdlOutcome::Activated);
        assert_eq!(c.rec["pg_ddl"]["status"], "activated");
        assert_eq!(c.rec["pg_ddl"]["domains"][0]["result"], "activated");
    }

    #[test]
    fn corpus_help_distinguishes_ready_legacy_and_failure() {
        assert!(matches!(
            classify_corpus_help(Some(0), "usage: ont-pg-corpus check-ddl", ""),
            CorpusDdlCap::Ready
        ));
        assert!(matches!(
            classify_corpus_help(
                Some(2),
                "",
                "ont-pg-corpus: usage: ont-pg-corpus sync-and-bench"
            ),
            CorpusDdlCap::Legacy
        ));
        assert!(matches!(
            classify_corpus_help(Some(127), "", "not found"),
            CorpusDdlCap::Failed
        ));
        assert!(matches!(
            classify_corpus_help(None, "", ""),
            CorpusDdlCap::Failed
        ));
        assert!(matches!(
            classify_corpus_help(Some(0), "usage: ont-pg-corpus check-ddl", "unexpected warn"),
            CorpusDdlCap::Failed
        ));
        assert!(matches!(
            classify_corpus_help(Some(2), "", "permission denied"),
            CorpusDdlCap::Failed
        ));
    }

    #[test]
    fn wave18_current_domain_runs_reconcile_indexes_unconditionally() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help:
                r#"{"commands":[{"command":"pg check-ddl"},{"command":"pg reconcile-indexes"}]}"#
                    .into(),
            responses: VecDeque::from([
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"installed_ddl_digest":"dd","hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
                ),
                ok_out(
                    r#"{"status":"ok","result":"already_valid","pg_schema":"work","warnings":[],"indexes":[{"name":"action_log_by_outcome_seq","result":"already_valid"}]}"#,
                ),
            ]),
            calls: vec![],
        };
        let out = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect("current ok");
        assert_eq!(out, PgDdlOutcome::Current);
        assert_eq!(c.rec["pg_ddl"]["domains"][0]["result"], "current");
        assert_eq!(
            c.rec["pg_ddl"]["domains"][0]["engine_indexes"]["result"],
            "already_valid"
        );
        assert!(
            s.calls
                .iter()
                .any(|(_, a)| a.first().map(String::as_str) == Some("pg")
                    && a.get(1).map(String::as_str) == Some("reconcile-indexes")),
            "M-1: must call pg reconcile-indexes even when ddl_digest is current: {:?}",
            s.calls
        );
    }

    #[test]
    fn wave18_reconcile_indexes_capability_opt_out_and_error_semantics() {
        // 1. Old binary lacking pg reconcile-indexes -> skipped_no_capability.
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = FakePg {
            has_pg_backend: true,
            ont_help: r#"{"commands":[{"command":"pg check-ddl"}]}"#.into(),
            responses: VecDeque::from([ok_out(
                r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"installed_ddl_digest":"dd","hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
            )]),
            calls: vec![],
        };
        let out = pg_ddl_step(&mut s, &mut c, PgDdlStage::Activate).expect("must not fail");
        assert_eq!(out, PgDdlOutcome::Current);
        assert_eq!(
            c.rec["pg_ddl"]["domains"][0]["engine_indexes"]["result"],
            "skipped_no_capability"
        );

        // 2. Opt-out via ONT_SKIP_ENGINE_INDEX_RECONCILE=1 -> skipped_by_env.
        let r_opt = json!({});
        let mut c_opt = fake_call(&r_opt);
        c_opt
            .env
            .push(("ONT_SKIP_ENGINE_INDEX_RECONCILE".into(), "1".into()));
        let mut s_opt = FakePg {
            has_pg_backend: true,
            ont_help:
                r#"{"commands":[{"command":"pg check-ddl"},{"command":"pg reconcile-indexes"}]}"#
                    .into(),
            responses: VecDeque::from([ok_out(
                r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"installed_ddl_digest":"dd","hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
            )]),
            calls: vec![],
        };
        let out = pg_ddl_step(&mut s_opt, &mut c_opt, PgDdlStage::Activate).expect("opt out ok");
        assert_eq!(out, PgDdlOutcome::Current);
        assert_eq!(
            c_opt.rec["pg_ddl"]["domains"][0]["engine_indexes"]["result"],
            "skipped_by_env"
        );
        assert!(
            !s_opt
                .calls
                .iter()
                .any(|(_, a)| a.iter().any(|t| t == "reconcile-indexes"))
        );

        // 3. engine_index_reconcile_busy -> deferred (no deliver failure / rollback).
        let r_busy = json!({});
        let mut c_busy = fake_call(&r_busy);
        let busy_body = r#"{"status":"refused","code":"engine_index_reconcile_busy","message":"snapshot active"}"#;
        let mut s_busy = FakePg {
            has_pg_backend: true,
            ont_help:
                r#"{"commands":[{"command":"pg check-ddl"},{"command":"pg reconcile-indexes"}]}"#
                    .into(),
            responses: VecDeque::from([
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"installed_ddl_digest":"dd","hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
                ),
                Ok(Reply {
                    success: false,
                    exit: Some(2),
                    bytes: busy_body.as_bytes().to_vec(),
                    stdout: busy_body.as_bytes().to_vec(),
                }),
            ]),
            calls: vec![],
        };
        let out = pg_ddl_step(&mut s_busy, &mut c_busy, PgDdlStage::Activate)
            .expect("busy must warn & defer");
        assert_eq!(out, PgDdlOutcome::Current);
        assert_eq!(
            c_busy.rec["pg_ddl"]["domains"][0]["engine_indexes"]["result"],
            "deferred"
        );
        assert_eq!(
            c_busy.rec["pg_ddl"]["domains"][0]["engine_indexes"]["code"],
            "engine_index_reconcile_busy"
        );

        // 4. engine_index_definition_mismatch -> fail loud!
        let r_mm = json!({});
        let mut c_mm = fake_call(&r_mm);
        let mm_body = r#"{"status":"refused","code":"engine_index_definition_mismatch","message":"wrong cols"}"#;
        let mut s_mm = FakePg {
            has_pg_backend: true,
            ont_help:
                r#"{"commands":[{"command":"pg check-ddl"},{"command":"pg reconcile-indexes"}]}"#
                    .into(),
            responses: VecDeque::from([
                ok_out(
                    r#"{"status":"ok","ok":true,"phase":"active","hot_pack_version":2,"expected_hot_pack_version":2,"installed_ddl_digest":"dd","hold_auto_reactivate":false,"pack_upgrade_required":false,"pack_version_newer":false}"#,
                ),
                Ok(Reply {
                    success: false,
                    exit: Some(2),
                    bytes: mm_body.as_bytes().to_vec(),
                    stdout: mm_body.as_bytes().to_vec(),
                }),
            ]),
            calls: vec![],
        };
        let err = pg_ddl_step(&mut s_mm, &mut c_mm, PgDdlStage::Activate)
            .expect_err("definition_mismatch must halt deliver");
        assert_eq!(err.0, "pg_ddl_failed");
        assert_eq!(err.1["code"], "engine_index_definition_mismatch");
    }

    struct SchemaFake {
        backend: Option<Result<Vec<u8>, std::io::ErrorKind>>,
        store_exists: bool,
        responses: VecDeque<Answer>,
        calls: Vec<(String, Vec<String>)>,
    }

    impl System for SchemaFake {
        fn call(&mut self, program: &str, args: &[String], _input: &Value, _ms: u64) -> Answer {
            self.calls.push((program.to_owned(), args.to_vec()));
            if program == "git" && args.iter().any(|a| a == "ls-tree") {
                return ok_out("");
            }
            self.responses.pop_front().unwrap_or_else(|| {
                Ok(Reply {
                    success: false,
                    exit: Some(1),
                    bytes: format!("unexpected call: {program} {args:?}").into_bytes(),
                    stdout: Vec::new(),
                })
            })
        }

        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if path.ends_with("/backend.json") {
                return match &self.backend {
                    Some(Ok(b)) => Ok(b.clone()),
                    Some(Err(k)) => Err(std::io::Error::from(*k)),
                    None => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
                };
            }
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        }

        fn path_exists(&self, path: &str) -> bool {
            self.store_exists && path == "/tmp/store"
        }
    }

    fn schema_plan_ok() -> Answer {
        ok_out(
            &json!({
                "status": "ok",
                "breaking": false,
                "plan_sha256": "a".repeat(64),
                "uncovered": []
            })
            .to_string(),
        )
    }

    fn schema_version_ok(v: u64) -> Answer {
        ok_out(
            &json!({
                "status": "ok",
                "schema": {"work": {"version": v}},
                "result": {
                    "basis": {"qualified": true},
                    "objects": [],
                    "continuation": null
                }
            })
            .to_string(),
        )
    }

    // spec: specs/ap/deliver.md#R44
    #[test]
    fn w16_schema_step_pg_backup_success() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = SchemaFake {
            backend: Some(Ok(br#"{"backend":"postgresql"}"#.to_vec())),
            store_exists: true,
            responses: VecDeque::from([
                schema_plan_ok(),
                ok_out(r#"{"ok":true,"file":"/var/lib/agent-platform/pg/ddl-backups/w.dump"}"#),
                ok_out(
                    r#"{"ok":true,"manifest":"/var/lib/agent-platform/pg/ddl-backups/w.dump.verify.json","dump_sha256":"deadbeef","staging_restore_verified":true}"#,
                ),
                ok_out(r#"{"status":"ok"}"#),
                schema_version_ok(59),
            ]),
            calls: vec![],
        };
        schema_step(&mut s, &mut c, "from", "tip", 58, 59).expect("pg schema step ok");
        assert_eq!(
            c.rec["schema"]["backup_manifest"],
            "/var/lib/agent-platform/pg/ddl-backups/w.dump.verify.json"
        );
        assert_eq!(c.rec["schema"]["backup_sha256"], "deadbeef");
        assert!(c.rec["schema"]["backup"].is_null());
        assert!(
            s.calls.iter().any(|(p, a)| p == "/usr/bin/python3"
                && a.windows(2).any(|w| w == ["--lock-wait-sec", "180"])),
            "schema_step must pass --lock-wait-sec 180 to ap-pg dump-domain"
        );
        assert!(
            !s.calls
                .iter()
                .any(|(p, a)| (p == "ont" || p.ends_with("/ont"))
                    && a.first().map(String::as_str) == Some("backup")),
            "PG schema_step must not call ont backup"
        );
    }

    // spec: specs/ap/deliver.md#R44
    #[test]
    fn w16_schema_step_pg_backup_failure_aborts_ddl() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = SchemaFake {
            backend: Some(Ok(br#"{"backend":"postgresql"}"#.to_vec())),
            store_exists: true,
            responses: VecDeque::from([
                schema_plan_ok(),
                Ok(Reply {
                    success: false,
                    exit: Some(1),
                    bytes: br#"{"ok":false,"error":"lock_timeout"}"#.to_vec(),
                    stdout: br#"{"ok":false,"error":"lock_timeout"}"#.to_vec(),
                }),
            ]),
            calls: vec![],
        };
        let err = schema_step(&mut s, &mut c, "from", "tip", 58, 59).expect_err("must fail");
        assert_eq!(err.0, "schema_install_failed");
        assert_eq!(c.rec["schema"]["backup_error"], "lock_timeout");
        assert_eq!(err.1["backup_error"], "lock_timeout");
        assert!(
            !s.calls
                .iter()
                .any(|(p, a)| (p == "ont" || p.ends_with("/ont"))
                    && a.starts_with(&["schema".to_owned(), "install".to_owned()])),
            "ont schema install must never run when PG backup fails"
        );
    }

    // spec: specs/ap/deliver.md#R44
    #[test]
    fn w16_schema_step_sqlite_preserved() {
        let r = json!({});
        let mut c = fake_call(&r);
        let mut s = SchemaFake {
            backend: None,
            store_exists: true,
            responses: VecDeque::from([
                schema_plan_ok(),
                ok_out(r#"{"status":"ok","result":{"path":"/tmp/store/work.bak"}}"#),
                ok_out(r#"{"status":"ok"}"#),
                schema_version_ok(59),
            ]),
            calls: vec![],
        };
        schema_step(&mut s, &mut c, "from", "tip", 58, 59).expect("sqlite schema step ok");
        assert_eq!(c.rec["schema"]["backup"], "/tmp/store/work.bak");
        assert!(
            s.calls
                .iter()
                .any(|(p, a)| (p == "ont" || p.ends_with("/ont"))
                    && a.first().map(String::as_str) == Some("backup"))
        );
    }

    // spec: specs/ap/deliver.md#R44
    #[test]
    fn w16_schema_step_unknown_backend_fails_closed() {
        for (backend, store_exists) in [
            (Some(Ok(br#"{corrupt"#.to_vec())), true),
            (Some(Ok(br#"{"backend":"mysql"}"#.to_vec())), true),
            (Some(Err(std::io::ErrorKind::PermissionDenied)), true),
            (None, false),
        ] {
            let r = json!({});
            let mut c = fake_call(&r);
            let mut s = SchemaFake {
                backend,
                store_exists,
                responses: VecDeque::from([schema_plan_ok()]),
                calls: vec![],
            };
            let err =
                schema_step(&mut s, &mut c, "from", "tip", 58, 59).expect_err("must fail closed");
            assert_eq!(err.0, "schema_install_failed");
            assert_eq!(err.1["why"], "unknown_backend");
            assert!(
                !s.calls
                    .iter()
                    .any(|(p, a)| (p == "ont" || p.ends_with("/ont"))
                        && a.first().map(String::as_str) == Some("backup")),
                "unknown backend must not run ont backup"
            );
            assert!(
                !s.calls
                    .iter()
                    .any(|(p, a)| (p == "ont" || p.ends_with("/ont"))
                        && a.starts_with(&["schema".to_owned(), "install".to_owned()])),
                "unknown backend must not run ont schema install"
            );
            assert!(
                !s.calls.iter().any(|(p, _)| p == "/usr/bin/python3"),
                "unknown backend must not run ap-pg"
            );
        }
    }

    #[test]
    fn w16_detect_store_backend_three_states() {
        let s_pg = SchemaFake {
            backend: Some(Ok(br#"{"backend":"postgresql"}"#.to_vec())),
            store_exists: true,
            responses: VecDeque::new(),
            calls: vec![],
        };
        assert_eq!(detect_store_backend(&s_pg, "/tmp/store"), StoreBackend::Pg);
        let s_sq = SchemaFake {
            backend: None,
            store_exists: true,
            responses: VecDeque::new(),
            calls: vec![],
        };
        assert_eq!(
            detect_store_backend(&s_sq, "/tmp/store"),
            StoreBackend::Sqlite
        );
        let s_miss = SchemaFake {
            backend: None,
            store_exists: false,
            responses: VecDeque::new(),
            calls: vec![],
        };
        assert_eq!(
            detect_store_backend(&s_miss, "/tmp/missing"),
            StoreBackend::Unknown
        );
    }

    struct UnitsFake {
        backend: Option<Result<Vec<u8>, std::io::ErrorKind>>,
        store_exists: bool,
        is_enabled: bool,
        is_active: bool,
        calls: Vec<(String, Vec<String>)>,
        files_base: BTreeMap<String, String>,
        files_to: BTreeMap<String, String>,
    }

    impl System for UnitsFake {
        fn call(&mut self, program: &str, args: &[String], _input: &Value, _ms: u64) -> Answer {
            self.calls.push((program.to_owned(), args.to_vec()));
            if program == "git" {
                if let Some(pos) = args.iter().position(|a| a == "ls-tree") {
                    let rev = args.get(pos + 1).map(String::as_str).unwrap_or("");
                    let map = if rev == "base" {
                        &self.files_base
                    } else {
                        &self.files_to
                    };
                    let out: String = map
                        .keys()
                        .map(|n| format!("100644 blob {}\tdeploy/{n}\n", "1".repeat(40)))
                        .collect();
                    return ok_out(&out);
                }
                if let Some(pos) = args.iter().position(|a| a == "show") {
                    let spec = args.get(pos + 1).map(String::as_str).unwrap_or("");
                    if let Some((rev, path)) = spec.split_once(":deploy/") {
                        let map = if rev == "base" {
                            &self.files_base
                        } else {
                            &self.files_to
                        };
                        if let Some(body) = map.get(path) {
                            return ok_out(body);
                        }
                    }
                    return Ok(Reply {
                        success: false,
                        exit: Some(128),
                        bytes: Vec::new(),
                        stdout: Vec::new(),
                    });
                }
                if args.iter().any(|a| a == "rev-list") {
                    return ok_out("base\n");
                }
            }
            if program == "systemctl" {
                return match args.first().map(String::as_str) {
                    Some("is-enabled") => Ok(Reply {
                        success: self.is_enabled,
                        exit: Some(if self.is_enabled { 0 } else { 1 }),
                        bytes: if self.is_enabled {
                            b"enabled\n".to_vec()
                        } else {
                            b"disabled\n".to_vec()
                        },
                        stdout: if self.is_enabled {
                            b"enabled\n".to_vec()
                        } else {
                            b"disabled\n".to_vec()
                        },
                    }),
                    Some("is-active") => Ok(Reply {
                        success: self.is_active,
                        exit: Some(if self.is_active { 0 } else { 3 }),
                        bytes: if self.is_active {
                            b"active\n".to_vec()
                        } else {
                            b"inactive\n".to_vec()
                        },
                        stdout: if self.is_active {
                            b"active\n".to_vec()
                        } else {
                            b"inactive\n".to_vec()
                        },
                    }),
                    _ => ok_out(""),
                };
            }
            ok_out("")
        }

        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if path.ends_with("/backend.json") {
                return match &self.backend {
                    Some(Ok(b)) => Ok(b.clone()),
                    Some(Err(k)) => Err(std::io::Error::from(*k)),
                    None => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
                };
            }
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        }

        fn path_exists(&self, path: &str) -> bool {
            self.store_exists && path == "/tmp/store"
        }
    }

    // spec: specs/ap/deliver.md#R50
    #[test]
    fn w16_units_pg_disables_archive_timer_and_never_restarts_changed_active_timer() {
        let tmp = format!("/tmp/w16-units-test-{}", std::process::id());
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let old_archive = "[Timer]\nOnCalendar=*-*-* 04:10:00 UTC\n";
        let new_archive = "[Timer]\nOnCalendar=*-*-* 04:10:00 UTC\nAccuracySec=1s\n";
        let old_watch = "[Timer]\nOnCalendar=*:0/5\n";
        let new_watch = "[Timer]\nOnCalendar=*-*-* *:01/5:30 UTC\nAccuracySec=1s\n";
        std::fs::write(format!("{tmp}/{PG_ARCHIVE_TIMER}"), old_archive).unwrap();
        std::fs::write(format!("{tmp}/ap-watch.timer"), old_watch).unwrap();

        let r = json!({});
        let mut c = fake_call(&r);
        c.units = tmp.clone();
        let mut s = UnitsFake {
            backend: Some(Ok(br#"{"backend":"postgresql"}"#.to_vec())),
            store_exists: true,
            is_enabled: true,
            is_active: true,
            calls: vec![],
            files_base: BTreeMap::from([
                (PG_ARCHIVE_TIMER.to_owned(), old_archive.to_owned()),
                ("ap-watch.timer".to_owned(), old_watch.to_owned()),
            ]),
            files_to: BTreeMap::from([
                (PG_ARCHIVE_TIMER.to_owned(), new_archive.to_owned()),
                ("ap-watch.timer".to_owned(), new_watch.to_owned()),
            ]),
        };

        let code = units(&mut s, &mut c, "base", "to", false, true);
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(code.is_null(), "unexpected units code: {code}");
        let sc: Vec<Vec<String>> = s
            .calls
            .iter()
            .filter(|(p, _)| p == "systemctl")
            .map(|(_, a)| a.clone())
            .collect();
        assert!(
            !sc.iter().any(|a| matches!(
                a.first().map(String::as_str),
                Some("restart" | "try-restart")
            )),
            "M4: changed active timers must NEVER be restarted or try-restarted: {sc:?}"
        );
        assert!(
            sc.iter()
                .any(|a| a == &["disable", "--now", PG_ARCHIVE_TIMER]),
            "M4: enabled ap-store-archive.timer on PG must be disabled --now: {sc:?}"
        );
        assert!(
            !sc.iter()
                .any(|a| a == &["enable", "--now", PG_ARCHIVE_TIMER]),
            "M4: ap-store-archive.timer on PG must NEVER be enabled --now: {sc:?}"
        );
        let archive_row = c.rec["units"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["name"] == PG_ARCHIVE_TIMER)
            .unwrap();
        assert_eq!(archive_row["enabled"], "disabled_pg_archive_timer");
    }

    // spec: specs/ap/deliver.md#R50
    // spec: specs/ap/deliver.md#R51
    #[test]
    fn w16_units_changed_disabled_timer_not_reenabled_and_code_null() {
        let tmp = format!("/tmp/w16-units-dis-{}", std::process::id());
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let old_watch = "[Timer]\nOnCalendar=*:0/5\n";
        let new_watch = "[Timer]\nOnCalendar=*-*-* *:01/5:30 UTC\nAccuracySec=1s\n";
        std::fs::write(format!("{tmp}/ap-watch.timer"), old_watch).unwrap();
        let r = json!({});
        let mut c = fake_call(&r);
        c.units = tmp.clone();
        let mut s = UnitsFake {
            backend: Some(Ok(br#"{"backend":"postgresql"}"#.to_vec())),
            store_exists: true,
            is_enabled: false,
            is_active: false,
            calls: vec![],
            files_base: BTreeMap::from([("ap-watch.timer".to_owned(), old_watch.to_owned())]),
            files_to: BTreeMap::from([("ap-watch.timer".to_owned(), new_watch.to_owned())]),
        };
        let code = units(&mut s, &mut c, "base", "to", false, true);
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(
            code.is_null(),
            "operator-disabled changed timer must not fail units: {code}"
        );
        assert!(
            !s.calls
                .iter()
                .any(|(p, a)| p == "systemctl" && a.first().map(String::as_str) == Some("enable")),
            "changed disabled timer must never be re-enabled"
        );
        assert_eq!(c.rec["units"][0]["enabled"], false);
    }

    #[test]
    fn archive_bundle_second_file_write_failure_preserves_previous_current_intact() {
        let tmp = format!(
            "/tmp/archive-bundle-atomic-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        );
        let _ = std::fs::remove_dir_all(&tmp);
        let root = format!("{tmp}/archive");
        let v1 = vec![
            ("ap-disk-auto-prune", 0o755, b"v1-prune".to_vec()),
            ("ap-archive", 0o755, b"v1-archive".to_vec()),
            ("ap_storage_denylist.py", 0o644, b"v1-denylist".to_vec()),
        ];
        assert!(stage_and_swap_archive_bundle(
            &root,
            "rev-111111111111",
            &v1
        ));
        assert_eq!(
            std::fs::read_link(format!("{root}/current")).unwrap(),
            std::path::PathBuf::from("rev-111111111111")
        );

        // Simulate a failure on the 2nd file write (missing subdirectory inside stage dir).
        let v2_failing = vec![
            ("ap-disk-auto-prune", 0o755, b"v2-prune".to_vec()),
            ("missing-dir/ap-archive", 0o755, b"v2-archive".to_vec()),
            ("ap_storage_denylist.py", 0o644, b"v2-denylist".to_vec()),
        ];
        assert!(!stage_and_swap_archive_bundle(
            &root,
            "rev-222222222222",
            &v2_failing
        ));
        // Previous `current` symlink and all 3 v1 files must remain untouched, with zero staging leftovers.
        assert_eq!(
            std::fs::read_link(format!("{root}/current")).unwrap(),
            std::path::PathBuf::from("rev-111111111111")
        );
        assert_eq!(
            std::fs::read(format!("{root}/current/ap-disk-auto-prune")).unwrap(),
            b"v1-prune"
        );
        assert_eq!(
            std::fs::read(format!("{root}/current/ap-archive")).unwrap(),
            b"v1-archive"
        );
        assert_eq!(
            std::fs::read(format!("{root}/current/ap_storage_denylist.py")).unwrap(),
            b"v1-denylist"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with(".stage-") || n.starts_with(".current.link."))
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover staging files: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // spec: specs/ap/deliver.md#R48
    #[test]
    fn spoke_state_save_error_fails_closed_as_unwritable() {
        let rec_unreach = json!({
            "pc": {"result": "unreachable", "code": "pc_unreachable"}
        });
        let verdicts = update_spoke_verdicts_with(
            &rec_unreach,
            None,
            Path::new("/nonexistent/spoke-state"),
            1_766_000_000,
            "2026-12-17T00:00:00Z",
            true,
            |_| Ok(HashMap::new()),
            |_, _| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "ro",
                ))
            },
        );
        assert_eq!(
            verdicts["pc"],
            ("failed", "spoke_state_unwritable".to_owned())
        );

        let rec_load_err = json!({
            "pc": {"result": "unreachable", "code": "pc_unreachable"}
        });
        let load_err_verdicts = update_spoke_verdicts_with(
            &rec_load_err,
            None,
            Path::new("/nonexistent/spoke-state"),
            1_766_000_000,
            "2026-12-17T00:00:00Z",
            true,
            |_| Err(()),
            |_, _| panic!("must not overwrite unreadable spoke state"),
        );
        assert_eq!(
            load_err_verdicts["pc"],
            ("failed", "spoke_state_unreadable".to_owned())
        );

        // Save failure fails closed unconditionally for every evaluated spoke (including stale,
        // unchanged ok, and skipped entries).
        let mut stale = HashMap::new();
        stale.insert(
            "pc".to_owned(),
            SpokeStateEntry {
                offline_since_epoch: Some(1_000),
                last_seen_ok_at: None,
            },
        );
        let stale_verdicts = update_spoke_verdicts_with(
            &rec_unreach,
            None,
            Path::new("/nonexistent/spoke-state"),
            1_000 + 72 * 3_600,
            "2026-12-17T00:00:00Z",
            true,
            |_| Ok(stale),
            |_, _| Err(std::io::Error::other("dir fsync failed")),
        );
        assert_eq!(
            stale_verdicts["pc"],
            ("failed", "spoke_state_unwritable".to_owned())
        );

        let rec_mixed = json!({
            "pc": {"result": "same", "code": "same"},
            "pc_stage": {"result": "held", "code": "pc_held"}
        });
        let mut unchanged = HashMap::new();
        unchanged.insert(
            "pc".to_owned(),
            SpokeStateEntry {
                offline_since_epoch: None,
                last_seen_ok_at: Some("2026-12-17T00:00:00Z".to_owned()),
            },
        );
        unchanged.insert("pc_stage".to_owned(), SpokeStateEntry::default());
        let mixed_verdicts = update_spoke_verdicts_with(
            &rec_mixed,
            None,
            Path::new("/nonexistent/spoke-state"),
            1_766_000_000,
            "2026-12-17T00:00:00Z",
            true,
            |_| Ok(unchanged),
            |_, _| Err(std::io::Error::other("rename failed")),
        );
        assert_eq!(
            mixed_verdicts["pc"],
            ("failed", "spoke_state_unwritable".to_owned())
        );
        assert_eq!(
            mixed_verdicts["pc_stage"],
            ("failed", "spoke_state_unwritable".to_owned())
        );
    }

    #[test]
    fn r2_cleanup_failed_staging_marker_restores_or_removes_and_fails_closed() {
        let dir = std::env::temp_dir().join(format!(
            "ap-r2-staging-cleanup-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.to_str().unwrap();
        let path = dir.join(DEPLOY_STATE);
        let c0 = format!("{:040x}", 0);
        let c1 = format!("{:040x}", 1);
        let c2 = format!("{:040x}", 2);

        // 1. Prior marker absent, new un-fsynced staging marker for install_key -> removed.
        let staging = json!({
            "schema": 1,
            "install_id": "act-new",
            "state": "staging",
            "from_commit": c1,
            "target_commit": c2,
        });
        write_deploy_state(state, &staging).unwrap();
        cleanup_failed_staging_marker(state, "act-new", None).unwrap();
        assert!(!path.exists());

        // 2. Prior terminal marker present, new un-fsynced staging marker for install_key -> restored verbatim.
        let prior = format!(
            "{{\"schema\":1,\"install_id\":\"act-old\",\"state\":\"committed\",\"from_commit\":\"{c0}\",\"target_commit\":\"{c1}\"}}\n"
        );
        write_deploy_state(state, &staging).unwrap();
        cleanup_failed_staging_marker(state, "act-new", Some(prior.as_bytes())).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), prior);
        fsync_deploy_state_and_dir(state).unwrap();

        // 3. Staging marker belonging to a different install_id is left untouched.
        write_deploy_state(state, &staging).unwrap();
        cleanup_failed_staging_marker(state, "act-other", None).unwrap();
        assert_eq!(
            read_deploy_state(state).unwrap().unwrap()["install_id"],
            "act-new"
        );

        // 4. Unreadable marker path (directory) fails closed so caller leaves store running;
        //    non-fsyncable symlink to /dev/null makes fsync_deploy_state_and_dir fail with EINVAL.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(cleanup_failed_staging_marker(state, "act-new", None).is_err());
        std::fs::remove_dir(&path).unwrap();
        std::os::unix::fs::symlink("/dev/null", &path).unwrap();
        assert!(fsync_deploy_state_and_dir(state).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pg_ddl_pass_members_ok_failed_absent_and_distinct_from_deliver() {
        fn find<'a>(ms: &'a [PassMember], name: &str) -> Option<&'a PassMember> {
            ms.iter().find(|m| m.member == name)
        }

        // 1. Clean `current` with deferred engine index reconcile -> pg_ddl=ok, distinct from deliver=ok.
        let mut rec = record();
        rec["end"] = json!("current");
        rec["pg_ddl"] = json!({
            "status": "current",
            "domains": [{"domain": "work", "result": "current", "engine_indexes": {"result": "deferred"}}],
        });
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        let d = find(&ms, "deliver").unwrap();
        let p = find(&ms, "pg_ddl").unwrap();
        assert_eq!((d.member_result, d.reason_code.as_str()), ("ok", "current"));
        assert_eq!(
            (p.member_result, p.reason_code.as_str(), p.detail.as_str()),
            ("ok", "current", "domains=1,deferred=1")
        );

        // 2. Clean `activated` -> pg_ddl=ok with reason_code=activated.
        let mut rec = record();
        rec["end"] = json!("ddl_activated");
        rec["pg_ddl"] = json!({
            "status": "activated",
            "domains": [{"domain": "work", "result": "activated"}, {"domain": "corpus", "result": "current"}],
        });
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        let p = find(&ms, "pg_ddl").unwrap();
        assert_eq!(
            (p.member_result, p.reason_code.as_str(), p.detail.as_str()),
            ("ok", "activated", "domains=2")
        );

        // 3. `held_legacy` (`engine_lacks_pg`) -> pg_ddl=ok with mode detail.
        let mut rec = record();
        rec["end"] = json!("current");
        rec["pg_ddl"] = json!({
            "result": "held_legacy",
            "mode": "engine_lacks_pg",
            "readback": "legacy_smoke",
        });
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        let p = find(&ms, "pg_ddl").unwrap();
        assert_eq!(
            (p.member_result, p.reason_code.as_str(), p.detail.as_str()),
            ("ok", "held_legacy", "mode=engine_lacks_pg")
        );

        // 4. `pg_ddl` failed while `deliver=ok` -> NEVER overloaded onto deliver=ok.
        let mut rec = record();
        rec["end"] = json!("current");
        rec["pg_ddl"] = json!({"status": "failed"});
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        assert_eq!(find(&ms, "deliver").unwrap().member_result, "ok");
        let p = find(&ms, "pg_ddl").unwrap();
        assert_eq!(
            (p.member_result, p.reason_code.as_str()),
            ("failed", "pg_ddl_failed")
        );

        // 5. Domain-level failure overrides outer status=current.
        let mut rec = record();
        rec["end"] = json!("current");
        rec["pg_ddl"] = json!({
            "status": "current",
            "domains": [{"domain": "work", "result": "failed"}],
        });
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        assert_eq!(find(&ms, "deliver").unwrap().member_result, "ok");
        let p = find(&ms, "pg_ddl").unwrap();
        assert_eq!(
            (p.member_result, p.reason_code.as_str(), p.detail.as_str()),
            ("failed", "pg_ddl_failed", "domains=1,failed=1")
        );

        // 6. Unknown pg_ddl status fails closed.
        let mut rec = record();
        rec["end"] = json!("current");
        rec["pg_ddl"] = json!({"status": "unexpected"});
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        let p = find(&ms, "pg_ddl").unwrap();
        assert_eq!(
            (p.member_result, p.reason_code.as_str()),
            ("failed", "pg_ddl_failed")
        );

        // 7. Absent `pg_ddl` with `code=pg_ddl_failed` emits failed and redacts free-form detail.
        let mut rec = record();
        rec["end"] = json!("refused");
        rec["code"] = json!("pg_ddl_failed");
        rec["detail"] = json!({"step": "check-ddl", "domain": "work", "out": "SECRET_DATA"});
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        let d = find(&ms, "deliver").unwrap();
        let p = find(&ms, "pg_ddl").unwrap();
        assert_eq!(
            (d.member_result, d.reason_code.as_str()),
            ("failed", "pg_ddl_failed")
        );
        assert_eq!(
            (p.member_result, p.reason_code.as_str(), p.detail.as_str()),
            ("failed", "pg_ddl_failed", "step=check-ddl,domain=work")
        );
        let line = format_pass_line("inv-pg-ddl", ms);
        assert!(!line.contains("SECRET_DATA"), "secret leaked: {line}");
        assert!(line.len() < PASS_MAX_BYTES, "line too long: {}", line.len());

        // 8. `pg_pack_version_downgrade` preserves exact reason_code.
        let mut rec = record();
        rec["end"] = json!("refused");
        rec["code"] = json!("pg_pack_version_downgrade");
        rec["detail"] = json!({"domain": "corpus"});
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        let p = find(&ms, "pg_ddl").unwrap();
        assert_eq!(
            (p.member_result, p.reason_code.as_str(), p.detail.as_str()),
            ("failed", "pg_pack_version_downgrade", "domain=corpus")
        );

        // 9. `pg_ddl_pre_schema` emitted when Activate never ran.
        let mut rec = record();
        rec["end"] = json!("failed");
        rec["code"] = json!("schema_install_failed");
        rec["pg_ddl_pre_schema"] = json!([
            {"domain": "work", "result": "pack_upgrade_rolled_back_for_schema"},
        ]);
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        let p = find(&ms, "pg_ddl").unwrap();
        assert_eq!(
            (p.member_result, p.reason_code.as_str(), p.detail.as_str()),
            ("ok", "pre_schema", "domains=1")
        );

        // 10. Pre-schema failure emitted as pg_ddl_failed.
        let mut rec = record();
        rec["end"] = json!("failed");
        rec["code"] = json!("schema_install_failed");
        rec["pg_ddl_pre_schema"] = json!([{"domain": "work", "result": "failed"}]);
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        let p = find(&ms, "pg_ddl").unwrap();
        assert_eq!(
            (p.member_result, p.reason_code.as_str(), p.detail.as_str()),
            ("failed", "pg_ddl_failed", "domains=1,failed=1")
        );

        // 11. Absent (SQLite) and failure-diagnostic `pg_ddl_readback` emit no `pg_ddl` member.
        let mut rec = record();
        rec["end"] = json!("current");
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        assert!(find(&ms, "pg_ddl").is_none(), "unexpected pg_ddl member");
        rec["end"] = json!("failed_restored");
        rec["pg_ddl_readback"] = json!({"mode": "legacy_smoke"});
        let ms = collect_pass_members_with_verdicts(&rec, false, &HashMap::new());
        assert!(find(&ms, "pg_ddl").is_none(), "unexpected pg_ddl member");
    }
}
