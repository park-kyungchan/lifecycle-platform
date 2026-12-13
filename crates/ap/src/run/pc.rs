//! A look on the PC (`specs/ap/run.md` R57 to R63, R78, R83): the placement by one ping and one
//! probe, the launch through `tailscale ssh` of the fixed script `check/stage.sh` with one payload,
//! the fetch of the proxy's lines and, for an author, the return of its commits. Everything that
//! reaches the PC is that script, its arguments, the probe's, the fetch's and the return's texts and
//! the payload; every `tailscale` child gets `PATH`, `HOME`, `USER` and `LOGNAME` alone.
use super::{Request, egress::pc as proxy, record_path};
use crate::check::{self, Ctx, Pc, Stage, Stages, quote};
use crate::host::{System, digest, new_session_id};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, UNIX_EPOCH},
};

/// The PC's side of a look, run as `bash -c` (R59, R60).
const SCRIPT: &str = include_str!("../check/stage.sh");
/// The probe (R58): the stage account's login environment, then the CPU count, the one-minute load and
/// `MemAvailable` in kB; whether `PATH` finds `claude`, `bwrap` and a C compiler, the last `yes` only
/// where the compiler and the file it resolves to are regular files in a directory the look's view
/// shows (the system's directories and the toolchain of `check.md` R8); what the proxy's `check`
/// answers (its text is the second argument, sent within the command: nothing is installed); the
/// Claude configuration directory; the end of the access token, which the third argument (a
/// `python3 -I` program) reads out of `<directory>/.credentials.json` as one number or `-`. When that
/// end is a number within now plus the fourth argument (the look's seconds), it first runs the
/// account's own `claude auth status` (bounded to 30 s, its output and exit discarded), which
/// refreshes a sign-in near its end, and reads the end again; it prints the last reading. Then the
/// `HEAD` file of the key's repository, read as text. It runs no Windows program and writes nothing
/// but what `check` and the account's CLI make.
const PROBE: &str = r#"if [ -r "$HOME/.profile" ]; then . "$HOME/.profile" >/dev/null 2>&1 </dev/null; fi
cfg=${CLAUDE_CONFIG_DIR:-$HOME/.claude}
shown() { case $1 in /usr/* | /bin/* | /sbin/* | /lib/* | /lib32/* | /lib64/* | /libx32/* | "${RUSTUP_HOME:-$HOME/.rustup}"/* | "${CARGO_HOME:-$HOME/.cargo}/bin"/*) return 0 ;; esac; return 1; }
found() {
  local p r
  p=$(command -v "$1" 2>/dev/null) || { echo no; return; }
  if [ "$1" = cc ]; then
    case $p in /*) ;; *) echo no; return ;; esac
    r=$(readlink -f -- "$p" 2>/dev/null) || r=
    if [ -f "$p" ] && [ -n "$r" ] && shown "$p" && shown "$r"; then echo yes; else echo no; fi
    return
  fi
  echo yes
}
end() { timeout 10 python3 -I -c "$1" "$cfg/.credentials.json" </dev/null 2>/dev/null | head -n 1; }
printf '%s %s %s\n' "$(nproc)" "$(cut -d ' ' -f 1 /proc/loadavg)" "$(sed -n 's/^MemAvailable: *\([0-9][0-9]*\) kB$/\1/p' /proc/meminfo 2>/dev/null)"
printf 'programs %s %s %s\n' "$(found claude)" "$(found bwrap)" "$(found cc)"
printf 'egress %s\n' "$(timeout 30 python3 -I -c "$2" check </dev/null 2>/dev/null | head -n 1)"
printf 'config %s\n' "$cfg"
e=$(end "$3")
case $4 in '' | *[!0-9]*) ;; *)
  case $e in '' | *[!0-9]*) ;; *)
    if command -v claude >/dev/null 2>&1 && [ "$e" -le $(( ( $(date +%s) + 10#$4 ) * 1000 )) ] 2>/dev/null; then
      CLAUDE_CONFIG_DIR="$cfg" timeout 30 claude auth status </dev/null >/dev/null 2>&1
      e=$(end "$3")
    fi ;;
  esac ;;
esac
printf 'expires %s\n' "$e"
printf 'head '
[ -L "$1/HEAD" ] || head -c 80 -- "$1/HEAD" 2>/dev/null
printf '\n'
exit 0"#;
/// The program that reads the access token's end: only the number `claudeAiOauth.expiresAt`, or `-`.
const EXPIRES: &str = r#"import json, math, sys
try:
    v = json.load(open(sys.argv[1]))["claudeAiOauth"]["expiresAt"]
    ok = isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v)
    print(int(v) if ok else "-")
except Exception:
    print("-")
"#;
/// The fetch (R60): waits for the key's lock, which the PC's side holds to its end, and once it holds
/// it prints the lines file of the launch and removes it; without the lock in time it prints nothing,
/// leaves the file and fails.
const FETCH: &str = r#"work=$1 key=$2 nonce=$3
case $key in ????????????????) ;; *) exit 2 ;; esac
case $key in *[!0-9a-f]*) exit 2 ;; esac
case $nonce in '' | *[!0-9a-f-]*) exit 2 ;; esac
case $work in /*) ;; *) exit 2 ;; esac
mkdir -p -- "$work/locks" || exit 1
exec 9>"$work/locks/$key" || exit 1
flock -w 25 9 || exit 1
f=$work/egress/$nonce.lines
if [ -f "$f" ] && [ ! -L "$f" ]; then cat -- "$f" && rm -f -- "$f" || exit 1; fi
exit 0"#;
/// The return of an author's commits (R83): waits for the key's lock and, once it holds it, prints
/// the bundle the PC's side left for the launch, or `ap-stage-commits: <word>` for its marker, and
/// removes both; without the lock in time, or with neither file, it prints nothing and fails.
const COMMITS: &str = r#"work=$1 key=$2 nonce=$3
case $key in ????????????????) ;; *) exit 2 ;; esac
case $key in *[!0-9a-f]*) exit 2 ;; esac
case $nonce in '' | *[!0-9a-f-]*) exit 2 ;; esac
case $work in /*) ;; *) exit 2 ;; esac
mkdir -p -- "$work/locks" || exit 1
exec 9>"$work/locks/$key" || exit 1
flock -w 20 9 || exit 1
b=$work/egress/$nonce.bundle m=$work/egress/$nonce.marker
rc=1
if [ -f "$b" ] && [ ! -L "$b" ]; then
  cat -- "$b" && rc=0
elif [ -f "$m" ] && [ ! -L "$m" ]; then
  w=$(head -c 16 -- "$m")
  case $w in none | unrelated | over | failed) printf 'ap-stage-commits: %s\n' "$w" && rc=0 ;; esac
fi
rm -f -- "$b" "$m"
exit $rc"#;
/// The bound of the return's answer (R83): the PC's bundle of at most 64 MiB, and 4,096 bytes.
const COMMITS_BOUND: u64 = (64 << 20) + 4096;
/// The bound of the return's call (R83).
const COMMITS_MS: u64 = 120_000;
/// The bound of each run of the host's `pre-commit` on a returned commit (R83).
const ROSTER_BOUND: Duration = Duration::from_secs(300);
/// The scratch directory of an author without `limits` on the PC (R83): under the view's own `/tmp`.
const AUTHOR_SCRATCH: &str = "/tmp/ap-scratch";
/// The names of a GitHub credential that no request with `host` holds in its `env` (R83).
pub(crate) const GITHUB_TOKENS: [&str; 4] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];
/// The bound of the probe (R58): 30 s for the proxy's `check`, 10 s for each of two readings of the
/// token's end, 30 s for `claude auth status` and 10 s for the rest. A refresh past its 30 s is ended
/// by its own `timeout` and the probe still answers, so a slow refresh is never `pc_unreachable`.
const PROBE_MS: u64 = 90_000;
/// What a token must have left for a look to run on the PC (R58): the PC's side refreshes it near its
/// end during the look (R59).
const SIGN_IN_LEFT_MS: u128 = 300_000;
/// The placeholder the PC's side replaces with its proxy socket's path (R59).
const SOCKET: &str = "/ap-egress.sock";

/// Where a look runs: on the PC, with what the probe found, or here, for this reason (R58).
pub(super) enum Place {
    Pc(Box<Placed>),
    Here(&'static str),
}
/// The stage account of a look placed on the PC.
pub(super) struct Placed {
    stages: Stages,
    /// `pc-<the user of stages.ssh>`: the `account` of the launch (R63).
    pub(super) account: String,
    /// `<stages.ssh>:<the Claude configuration directory>` (R63).
    pub(super) config: String,
    /// The `HEAD` of the key's repository on the PC, if it has one.
    head: Option<String>,
    /// The key of the look's `cwd` (`check.md` Interface).
    key: String,
}

/// The words of a `tailscale` call as the port runs them (R58): `/usr/bin/env -i` with the four
/// variables of this process that a `tailscale` child may have, then `tailscale` and its words.
fn through_env(s: &impl System, words: &[&str]) -> (String, Vec<String>) {
    let mut args = vec!["-i".to_owned()];
    args.extend(environment(s).into_iter().map(|(k, v)| format!("{k}={v}")));
    args.push("tailscale".to_owned());
    args.extend(words.iter().map(|w| (*w).to_owned()));
    ("/usr/bin/env".to_owned(), args)
}
/// `PATH`, `HOME`, `USER` and `LOGNAME` of the port's environment, those that are set (the last of a
/// repeated name wins).
pub(super) fn environment(s: &impl System) -> Vec<(String, String)> {
    let all = s.environment();
    check::TAILSCALE_ENV
        .iter()
        .filter_map(|k| {
            all.iter()
                .rev()
                .find(|(n, _)| n == k)
                .map(|(n, v)| (n.clone(), v.clone()))
        })
        .collect()
}
/// One `tailscale` call through the port: its standard output when it succeeded.
fn call(s: &mut impl System, words: &[&str], ms: u64) -> Option<Vec<u8>> {
    let (program, args) = through_env(s, words);
    let reply = s.call(&program, &args, &Value::Null, ms).ok()?;
    reply.success.then_some(reply.stdout)
}
/// The key of a worktree (`check.md` Interface): the first 16 hexadecimal digits of the SHA-256 of its
/// resolved path.
fn key_of(cwd: &str) -> String {
    let real = fs::canonicalize(cwd)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_else(|| cwd.to_owned());
    digest(real.as_bytes())[..16].to_owned()
}
fn host_of(ssh: &str) -> &str {
    ssh.split_once('@').map_or("", |(_, h)| h)
}

/// What the probe printed (R58).
struct Found {
    probe: check::Probe,
    programs: bool,
    ready: bool,
    config: String,
    expires: Option<u64>,
    head: Option<String>,
}
fn parse(text: &str) -> Option<Found> {
    let mut lines = text.lines();
    let probe = check::probe_line(lines.next()?)?;
    let (mut programs, mut ready, mut config, mut expires, mut head) =
        (None, None, None, None, None);
    for line in lines {
        if let Some(rest) = line.strip_prefix("programs ") {
            programs = Some(rest == "yes yes yes");
        } else if let Some(rest) = line.strip_prefix("egress ") {
            ready = Some(rest.starts_with("ap-egress ready "));
        } else if let Some(rest) = line.strip_prefix("config ") {
            config = Some(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix("expires ") {
            expires = Some(rest.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("head ") {
            head = Some(Some(rest.to_owned()).filter(|h| check::is_hex(h)));
        }
    }
    let config = config.filter(|c| c.starts_with('/') && !c.contains('\0'))?;
    Some(Found {
        probe,
        programs: programs?,
        ready: ready?,
        config,
        expires: expires?,
        head: head?,
    })
}
/// The one admission of host `pc` (`specs/ap/run.md` R78): a Claude `reviewer` (`ont_role`
/// `verifier` or none) or `writer`, whose request is `plain`: `limits` of `scratch` and at most
/// `read_only` files of at most 1 MiB, and no `resume`, `mcp_config` or `expect.file`.
pub(crate) fn admitted(runtime: super::Runtime, role: &str, plain: bool) -> bool {
    runtime == super::Runtime::Claude && matches!(role, "reviewer" | "writer") && plain
}
/// The admission of an author on the PC (R83): a Claude `implementer` or `fixer` whose request is
/// `bare`: no `limits`, `resume`, `mcp_config` or `expect.file` (the view of `check/stage.sh` is its
/// view).
pub(crate) fn author_admitted(runtime: super::Runtime, role: &str, bare: bool) -> bool {
    runtime == super::Runtime::Claude && author(role) && bare
}
/// Whether `role` commits: an implementer's or a fixer's stage (R83).
pub(super) fn author(role: &str) -> bool {
    matches!(role, "implementer" | "fixer")
}
/// What an author needs before the ping (R83): `cwd`'s `HEAD` on a branch, and no `SSH_AUTH_SOCK`,
/// `GIT_SSH_COMMAND` or `ONT_` name but `ONT_ROLE` and `ONT_AGENT` in what the PC's side is given.
fn author_ready(s: &mut impl System, q: &Request) -> bool {
    let named = q.pc_env.iter().any(|(k, _)| {
        k == "SSH_AUTH_SOCK"
            || k == "GIT_SSH_COMMAND"
            || (k.starts_with("ONT_") && k != "ONT_ROLE" && k != "ONT_AGENT")
    });
    if named {
        return false;
    }
    let clean = super::base_env(s, &[]);
    super::git(s, &clean, &q.cwd, &["symbolic-ref", "-q", "HEAD"]).is_ok_and(|r| r.success)
}
/// The placement of a look (R58): once per call, after the claim of `out`. For a request with `unit`
/// or `intent` whose probe was parsed, the probe's reading is recorded on the host object of the PC
/// before the decisions (R76), once and without a retry; whether the store took it changes no
/// decision and is the second member (None when nothing was parsed or the request has no target).
pub(super) fn place(s: &mut impl System, q: &Request) -> (Place, Option<bool>) {
    let mut reading = None;
    let place = decide(s, q, &mut reading);
    (place, reading)
}
/// The decisions of `place`, with `reading` set by the recording of R76.
fn decide(s: &mut impl System, q: &Request, reading: &mut Option<bool>) -> Place {
    let Some(
        pc @ Pc {
            stages: Some(stages),
            ..
        },
    ) = &q.pc
    else {
        return Place::Here("no_pc_in_policy");
    };
    if author(&q.role) && !author_ready(s, q) {
        return Place::Here("pc_not_ready");
    }
    let ping = [
        "ping",
        "--c",
        "1",
        "--timeout",
        "10s",
        "--until-direct=false",
        host_of(&stages.ssh),
    ];
    if call(s, &ping, 12_000).is_none() {
        return Place::Here("pc_unreachable");
    }
    let key = key_of(&q.cwd);
    let repo = format!("{}/repos/{key}", stages.work);
    let text = format!(
        "bash -c {} ap-stage-probe {} {} {} {}",
        quote(PROBE),
        quote(&repo),
        quote(proxy::PROGRAM),
        quote(EXPIRES),
        quote(&q.timeout.to_string())
    );
    let Some(out) = call(s, &["ssh", &stages.ssh, &text], PROBE_MS) else {
        return Place::Here("pc_unreachable");
    };
    let Some(found) = parse(&String::from_utf8_lossy(&out)) else {
        return Place::Here("pc_unreachable");
    };
    // One reading of this host's clock: the reading's time and the sign-in test's now, taken
    // before the write so that a slow write moves neither.
    let wall = s.wall().duration_since(UNIX_EPOCH).unwrap_or_default();
    if q.target.is_some() {
        let at = crate::watch::utc(wall.as_secs());
        let r = check::reading_of(&found.probe, found.probe.wsl_mb, &at);
        *reading = Some(check::record_host_readings(
            s,
            q.store.as_deref(),
            "ap-run",
            pc,
            &r,
        ));
    }
    if !found.programs || !found.ready {
        return Place::Here("pc_not_ready");
    }
    let now = wall.as_millis();
    if !found
        .expires
        .is_some_and(|e| u128::from(e) > now + SIGN_IN_LEFT_MS)
    {
        return Place::Here("pc_signed_out");
    }
    if let Some(reason) = check::placement(pc, &found.probe) {
        return Place::Here(reason);
    }
    let user = stages.ssh.split_once('@').map_or("", |(u, _)| u);
    Place::Pc(Box::new(Placed {
        account: format!("pc-{user}"),
        config: format!("{}:{}", stages.ssh, found.config),
        head: found.head,
        key,
        stages: stages.clone(),
    }))
}

/// What a launch on the PC is given besides the CLI's words: the payload on its standard input (a
/// file of this host, removed with the guard) and the words of the call.
pub(super) struct Staged {
    pub(super) input: File,
    pub(super) nonce: String,
    pub(super) words: Vec<String>,
    /// The commit of `cwd`'s `HEAD` the payload sent: an author's commits descend from it (R83).
    head: String,
    /// The branch `cwd`'s `HEAD` named at the launch: the one an author's commits may move (R83).
    branch: Option<String>,
    _stage: Stage,
}
/// A tar of `members` of `dir` into `file`.
fn tar(ctx: &Ctx, dir: &Path, file: &Path, members: &[&str]) -> bool {
    let mut c = ctx.command("tar");
    c.arg("-C")
        .arg(dir)
        .arg("-cf")
        .arg(file)
        .args(members)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    check::status_of(ctx, &mut c)
}
/// The bytes the CLI reads on its standard input: the prompt, with a `lead` before it, or an ask's
/// sentence alone (`input` of `run.rs`, as bytes).
fn cli_input(q: &Request, lead: Option<&str>, ask: bool) -> std::io::Result<Vec<u8>> {
    let mut bytes = lead.map(|l| l.as_bytes().to_vec()).unwrap_or_default();
    if !ask {
        bytes.extend(fs::read(&q.prompt)?);
    }
    Ok(bytes)
}
/// The launch on the PC (R59): the payload, a fresh nonce, and the words after `systemd-run … --` up
/// to the CLI's. `cli` are the CLI's words as R11 and R12 build them, `resume` whether it resumes.
pub(super) fn stage(
    s: &mut impl System,
    q: &Request,
    p: &Placed,
    (lead, ask): (Option<&str>, bool),
    session: &str,
    cli: &[String],
) -> Result<Staged, &'static str> {
    let nonce = new_session_id(s).map_err(|_| "nonce")?;
    let ctx = Ctx::own();
    // An author without `limits` gets the scratch directory under the view's `/tmp` (R83).
    let (scratch, read_only) = match &q.limits {
        Some(l) => (l.scratch.as_str(), l.read_only.as_slice()),
        None if author(&q.role) => (AUTHOR_SCRATCH, &[][..]),
        None => return Err("limits"),
    };
    let dir = ctx.temp_dir().join(format!("ap-stage.{nonce}"));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|_| "stage")?;
    let guard = Stage(dir.clone());
    let tree = check::worktree(&ctx, &q.cwd).map_err(|_| "worktree")?;
    // An author's commits move the branch `HEAD` names now, and no other (R83).
    let branch = check::git(&ctx, &tree.dir, &["symbolic-ref", "-q", "HEAD"])
        .and_then(check::line)
        .filter(|b| b.starts_with("refs/heads/"));
    if author(&q.role) && branch.is_none() {
        return Err("branch");
    }
    let first = check::payload(&ctx, &tree, p.head.as_deref(), &dir).map_err(|_| "payload")?;
    // What `check.md` R7 does not carry: the commit of origin/main and the history the bundle lacks,
    // each read-only file, and the proxy's text.
    let x = dir.join("x");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&x)
        .map_err(|_| "stage")?;
    let git = |words: &[&str]| check::git(&ctx, &tree.dir, words);
    let mut members = vec!["egress.py"];
    fs::write(x.join("egress.py"), proxy::PROGRAM).map_err(|_| "stage")?;
    let main = git(&[
        "rev-parse",
        "-q",
        "--verify",
        "refs/remotes/origin/main^{commit}",
    ])
    .and_then(check::line)
    .filter(|m| check::is_hex(m));
    if let Some(main) = &main {
        fs::write(x.join("main"), main).map_err(|_| "stage")?;
        members.push("main");
        let known = p
            .head
            .as_deref()
            .filter(|h| git(&["cat-file", "-e", &format!("{h}^{{commit}}")]).is_some())
            .map(|h| format!("^{h}"));
        let file = x.join("main.bundle");
        let file_text = file.to_str().ok_or("stage")?;
        let mut words = vec![
            "bundle",
            "create",
            "-q",
            file_text,
            "refs/remotes/origin/main",
            "^HEAD",
        ];
        words.extend(known.as_deref());
        // Empty when origin/main is already in HEAD's history: then the bundle of HEAD holds it.
        if git(&words).is_some() {
            members.push("main.bundle");
        }
    }
    if !read_only.is_empty() {
        fs::create_dir(x.join("ro")).map_err(|_| "stage")?;
        let mut names = vec![];
        for (i, (path, _)) in read_only.iter().enumerate() {
            fs::copy(path, x.join("ro").join(i.to_string())).map_err(|_| "read_only")?;
            names.extend_from_slice(path.as_bytes());
            names.push(0);
        }
        fs::write(x.join("ro-paths"), names).map_err(|_| "stage")?;
        members.extend(["ro", "ro-paths"]);
    }
    let second = dir.join("extra.tar");
    if !tar(&ctx, &x, &second, &members) {
        return Err("tar");
    }
    // One payload: `tar <bytes>`, the worktree's tar, `extra <bytes>`, the extra tar, the CLI's input.
    let frame = dir.join("frame");
    let mut out = File::create(&frame).map_err(|_| "stage")?;
    for (name, file) in [("tar", &first), ("extra", &second)] {
        let mut part = File::open(file).map_err(|_| "stage")?;
        let size = part.metadata().map_err(|_| "stage")?.len();
        writeln!(out, "{name} {size}").map_err(|_| "stage")?;
        std::io::copy(&mut part, &mut out).map_err(|_| "stage")?;
    }
    out.write_all(&cli_input(q, lead, ask).map_err(|_| "stage")?)
        .map_err(|_| "stage")?;
    drop(out);
    let input = File::open(&frame).map_err(|_| "stage")?;
    // The words of the PC's shell: each one quoted, since `tailscale ssh` joins them with spaces.
    let outside = proxy::outside(&q.actor_role, Path::new(SOCKET), &nonce);
    let mut words = vec![
        "bash".to_owned(),
        "-c".to_owned(),
        SCRIPT.to_owned(),
        "ap-stage".to_owned(),
        p.stages.work.clone(),
        p.key.clone(),
        nonce.clone(),
        q.timeout.to_string(),
        q.cwd.clone(),
        scratch.to_owned(),
        session.to_owned(),
    ];
    words.extend(outside);
    words.push(q.pc_env.len().to_string());
    words.extend(q.pc_env.iter().map(|(k, v)| format!("{k}={v}")));
    words.extend(cli.iter().cloned());
    Ok(Staged {
        input,
        nonce,
        words,
        head: tree.head,
        branch,
        _stage: guard,
    })
}
/// The words of a launch on the PC after `systemd-run … --` (R59).
pub(super) fn launch_words(p: &Placed, staged: &Staged) -> Vec<String> {
    let remote: Vec<String> = staged.words.iter().map(|w| quote(w)).collect();
    vec![
        "tailscale".to_owned(),
        "ssh".to_owned(),
        p.stages.ssh.clone(),
        remote.join(" "),
    ]
}
/// The fetch of the proxy's lines (R60), after a launch on the PC has ended: the lines it printed
/// that carry the launch's nonce are appended to the egress log. The count, or None where the fetch
/// failed (no answer, or no lock in time), which appends nothing.
pub(super) fn fetch(s: &mut impl System, q: &Request, p: &Placed, nonce: &str) -> Option<usize> {
    let text = format!(
        "bash -c {} ap-stage-fetch {} {} {}",
        quote(FETCH),
        quote(&p.stages.work),
        quote(&p.key),
        quote(nonce)
    );
    let out = call(s, &["ssh", &p.stages.ssh, &text], 30_000)?;
    let dir: PathBuf = Ctx::own().temp_dir().join(format!("ap-fetch.{nonce}"));
    fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
    let guard = Stage(dir.clone());
    let file = dir.join("lines");
    fs::write(&file, out).ok()?;
    let taken = proxy::take(s, &file, nonce, &record_path(&q.out)).ok();
    drop(guard);
    taken
}
/// The record's `limits` of a launch on the PC (R63): the request's, without `writable`, `bwrap` and
/// `hidden` (this host's view, which the look does not have).
pub(super) fn limits_member(q: &Request) -> Value {
    let mut limits = json!({});
    if let Some(l) = &q.limits {
        limits["scratch"] = json!(l.scratch);
        for (k, v) in &l.given {
            limits[k] = v.clone();
        }
    }
    limits
}

/// What the return of an author's commits found (R83): the attempt's `pc_commits`.
pub(super) struct Commits {
    /// The bundle's `HEAD`, when an answer carried one.
    head: Option<String>,
    applied: bool,
    /// Null when applied; else why not.
    reason: Option<&'static str>,
}
impl Commits {
    fn not(head: Option<String>, reason: &'static str) -> Self {
        Commits {
            head,
            applied: false,
            reason: Some(reason),
        }
    }
    /// The attempt's member `pc_commits`.
    pub(super) fn member(&self) -> Value {
        json!({"head": self.head, "applied": self.applied, "reason": self.reason})
    }
    /// Every reason but null and `none` makes the state `failed`.
    pub(super) fn fails(&self) -> bool {
        !matches!(self.reason, None | Some("none"))
    }
}
/// The return of an author's commits (R83), after R60's fetch: one call of the fixed text
/// `ap-stage-commits`, then here, to the first refusal, the pack's `index-pack --strict`, the fetch
/// of the bundle's `HEAD` to `refs/ap-pc/<nonce>`, the roster check of each commit, and the
/// fast-forward that keeps the PC's commit ids.
pub(super) fn commits(s: &mut impl System, q: &Request, p: &Placed, made: &Staged) -> Commits {
    let text = format!(
        "bash -c {} ap-stage-commits {} {} {}",
        quote(COMMITS),
        quote(&p.stages.work),
        quote(&p.key),
        quote(&made.nonce)
    );
    let (program, args) = through_env(s, &["ssh", &p.stages.ssh, &text]);
    let out = match s.call_limit(&program, &args, &Value::Null, COMMITS_MS, COMMITS_BOUND) {
        Ok(r) if r.success => r.stdout,
        Ok(_) => return Commits::not(None, "fetch"),
        Err(f) if f.detail["cause"] == "output_too_large" => return Commits::not(None, "bound"),
        Err(_) => return Commits::not(None, "fetch"),
    };
    if out.len() as u64 > COMMITS_BOUND {
        return Commits::not(None, "bound");
    }
    if let Some(word) = out.strip_prefix(b"ap-stage-commits: ") {
        let reason = match word {
            b"none\n" => "none",
            b"unrelated\n" => "unrelated",
            b"over\n" => "bound",
            _ => "fetch",
        };
        return Commits::not(None, reason);
    }
    let Some((head, pack)) = bundle(&out) else {
        return Commits::not(None, "fetch");
    };
    let reason = apply(s, q, made, &head, &out, pack);
    // A bundle not applied is kept beside the record, mode 0600 (R83).
    if reason.is_some() {
        let clean = super::base_env(s, &[]);
        keep(q, &clean, &made.nonce, &out);
    }
    Commits {
        applied: reason.is_none(),
        head: Some(head),
        reason,
    }
}
/// Keeps a bundle not applied as `<git common dir>/ap-pc/<nonce>.bundle` of `cwd` (R83), whatever
/// the length of `out`: the directory mode 0700, the file a new one of mode 0600,
/// never one that exists (none is replaced).
fn keep(q: &Request, clean: &[(String, String)], nonce: &str, bytes: &[u8]) {
    let mut c = Ctx::own().command("git");
    c.env_clear()
        .envs(clean.iter().map(|(k, v)| (k, v)))
        .env("LC_ALL", "C")
        .args(crate::review::GIT_SAFE)
        .arg("-C")
        .arg(&q.cwd)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let common = c
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| check::line(o.stdout))
        .filter(|d| d.starts_with('/'));
    let Some(common) = common else {
        return;
    };
    let dir = Path::new(&common).join("ap-pc");
    let _ = fs::DirBuilder::new().mode(0o700).create(&dir);
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return;
    }
    let file = dir.join(format!("{nonce}.bundle"));
    if let Ok(mut f) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)
        && f.write_all(bytes).is_err()
    {
        let _ = fs::remove_file(&file);
    }
}
/// A bundle of one ref, `HEAD` (R83): its commit, and where its pack begins (after the header's
/// first empty line). None for any other answer.
fn bundle(bytes: &[u8]) -> Option<(String, usize)> {
    let end = bytes.windows(2).position(|w| w == b"\n\n")?;
    // Read as bytes: a prerequisite's comment is the subject of its commit, UTF-8 or not.
    let mut lines = bytes[..end].split(|b| *b == b'\n');
    if !matches!(lines.next()?, b"# v2 git bundle" | b"# v3 git bundle") {
        return None;
    }
    let mut head = None;
    for line in lines {
        if line.starts_with(b"-") || line.starts_with(b"@") {
            continue;
        }
        let at = line.iter().position(|b| *b == b' ')?;
        let (id, name) = (std::str::from_utf8(&line[..at]).ok()?, &line[at + 1..]);
        if name != b"HEAD".as_slice() || !check::is_hex(id) || head.is_some() {
            return None;
        }
        head = Some(id.to_owned());
    }
    Some((head?, end + 2))
}
/// A `git` of the return here: its words, its standard input, its index; its output when it succeeded.
type Git<'a> = dyn Fn(&[&str], Option<&Path>, Option<&Path>) -> Option<Vec<u8>> + 'a;
/// The same `git`, whose words may be any bytes (a path of the worktree).
type GitOs<'a> = dyn Fn(&[&OsStr], Option<&Path>, Option<&Path>) -> Option<Vec<u8>> + 'a;
/// Whether the files of `to` can be placed over `from` in the worktree `cwd` without overwriting
/// anything `from` does not track there (R83): for each path added since `from`, its directories
/// are read from the top, never through a link: below one that is absent, or below a file or link
/// `from` tracks (one that becomes a directory), Git's view of the worktree holds nothing; an
/// untracked file or link above it is refused; at the path itself lies nothing, or a directory of
/// no untracked entry (a directory that becomes a file). Paths are bytes, UTF-8 or not.
fn room(git: &GitOs, cwd: &str, from: &str, to: &str) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let os = OsStr::new;
    let words = [
        os("diff"),
        os("--name-only"),
        os("-z"),
        os("--no-renames"),
        os("--diff-filter=A"),
        os(from),
        os(to),
    ];
    let (Some(added), Ok(root)) = (git(&words, None, None), fs::canonicalize(cwd)) else {
        return false;
    };
    let tracked = |a: &Path| {
        let mut spec = std::ffi::OsString::from(format!("{from}:"));
        spec.push(a.as_os_str());
        git(&[os("cat-file"), os("-e"), &spec], None, None).is_some()
    };
    // Nothing Git does not track under the directory `a` (ignored entries included).
    let only_tracked = |a: &Path| {
        let words = [
            os("--literal-pathspecs"),
            os("ls-files"),
            os("--others"),
            os("-z"),
            os("--"),
            a.as_os_str(),
        ];
        git(&words, None, None).is_some_and(|o| o.is_empty())
    };
    added.split(|b| *b == 0).filter(|p| !p.is_empty()).all(|p| {
        let p = Path::new(OsStr::from_bytes(p));
        let mut above: Vec<&Path> = p
            .ancestors()
            .skip(1)
            .filter(|a| !a.as_os_str().is_empty())
            .collect();
        above.reverse();
        for a in above {
            match fs::symlink_metadata(root.join(a)) {
                Err(_) => return true,
                Ok(m) if m.is_dir() => {}
                Ok(_) => return tracked(a),
            }
        }
        match fs::symlink_metadata(root.join(p)) {
            Err(_) => true,
            Ok(m) => m.is_dir() && only_tracked(p),
        }
    })
}
/// The four steps of R83 here, to the first refusal: None when the commits were applied, else the
/// reason.
fn apply(
    s: &mut impl System,
    q: &Request,
    made: &Staged,
    head: &str,
    bytes: &[u8],
    pack: usize,
) -> Option<&'static str> {
    let ctx = Ctx::own();
    let clean = super::base_env(s, &[]);
    let dir = ctx.temp_dir().join(format!("ap-commits.{}", made.nonce));
    if fs::DirBuilder::new().mode(0o700).create(&dir).is_err() {
        return Some("fetch");
    }
    let _guard = Stage(dir.clone());
    let private = |name: &str, bytes: &[u8]| -> Option<PathBuf> {
        let file = dir.join(name);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)
            .ok()?;
        f.write_all(bytes).ok()?;
        Some(file)
    };
    let (Some(whole), Some(pack)) = (private("bundle", bytes), private("pack", &bytes[pack..]))
    else {
        return Some("fetch");
    };
    // Each `git` here: this process's fixed short list alone, no hook or fsmonitor program.
    let run = |words: &[&OsStr], input: Option<&Path>, index: Option<&Path>| -> Option<Vec<u8>> {
        let mut c: Command = ctx.command("git");
        c.env_clear()
            .envs(clean.iter().map(|(k, v)| (k, v)))
            .env("LC_ALL", "C")
            .args(crate::review::GIT_SAFE)
            .arg("-C")
            .arg(&q.cwd)
            .args(words)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(index) = index {
            c.env("GIT_INDEX_FILE", index);
        }
        match input {
            Some(file) => c.stdin(File::open(file).ok()?),
            None => c.stdin(Stdio::null()),
        };
        let out = c.output().ok()?;
        out.status.success().then_some(out.stdout)
    };
    let git = |words: &[&str], input: Option<&Path>, index: Option<&Path>| {
        let words: Vec<&OsStr> = words.iter().map(OsStr::new).collect();
        run(&words, input, index)
    };
    // `HEAD` still names the launch's branch, and that branch is still the launch's head.
    let unmoved = |git: &Git| {
        let on = git(&["symbolic-ref", "-q", "HEAD"], None, None).and_then(check::line);
        let now = git(
            &["rev-parse", "-q", "--verify", "HEAD^{commit}"],
            None,
            None,
        )
        .and_then(check::line);
        made.branch.is_some() && on == made.branch && now.as_deref() == Some(made.head.as_str())
    };
    // a. The pack, checked whole.
    let indexed = git(
        &["index-pack", "--strict", "--fix-thin", "--stdin"],
        Some(&pack),
        None,
    );
    if indexed.is_none() {
        return Some("fetch");
    }
    // b. The bundle's `HEAD` to the launch's own ref (its prerequisites and connectivity checked).
    let Some(whole) = whole.to_str() else {
        return Some("fetch");
    };
    let target = format!("refs/ap-pc/{}", made.nonce);
    let spec = format!("HEAD:{target}");
    let fetched = git(
        &[
            "fetch",
            "-q",
            "--no-tags",
            "--no-write-fetch-head",
            whole,
            &spec,
        ],
        None,
        None,
    );
    let at = git(
        &[
            "rev-parse",
            "-q",
            "--verify",
            &format!("{target}^{{commit}}"),
        ],
        None,
        None,
    )
    .and_then(check::line);
    if fetched.is_none() || at.as_deref() != Some(head) {
        return Some("fetch");
    }
    // c. The roster check: the host's `pre-commit` once for each commit since the launch's head,
    // on an index of that commit, so each run sees the commit's change since that head.
    if let Some(hooks) = s.git_hooks() {
        let file = hooks.join("pre-commit");
        if fs::metadata(&file).is_ok_and(|m| m.is_file()) {
            let range = format!("{}..{target}", made.head);
            let Some(list) = git(&["rev-list", "--reverse", &range], None, None) else {
                return Some("roster");
            };
            let real = fs::canonicalize(&q.cwd).ok();
            let (Ok(list), Some(real)) = (
                String::from_utf8(list),
                real.as_deref().and_then(Path::to_str),
            ) else {
                return Some("roster");
            };
            let index = dir.join("index");
            let vars = s.environment();
            for c in list.lines() {
                // Each run sees `c`'s change since the launch's head only while `HEAD` is that head.
                if !unmoved(&git) {
                    return Some("moved");
                }
                let _ = fs::remove_file(&index);
                // The index is made mode 0600 before Git writes into it (its lock file is set
                // so at once, whatever the umask), in this call's own directory (mode 0700).
                let read = git(
                    &["-c", "core.sharedRepository=0600", "read-tree", c],
                    None,
                    Some(&index),
                );
                if read.is_none()
                    || fs::set_permissions(&index, fs::Permissions::from_mode(0o600)).is_err()
                {
                    return Some("roster");
                }
                let code = crate::door::pre_commit_once(&file, real, &vars, &index, ROSTER_BOUND);
                if code != Some(0) {
                    return Some("roster");
                }
            }
        }
    }
    // d. The fast-forward: only from the launch's head on the launch's branch, to a descendant,
    // overwriting no untracked or ignored file, in the run's worktree found clean by the last read
    // before the ref moves (every untracked file and submodule counted, whatever the
    // configuration says).
    if !unmoved(&git) {
        return Some("moved");
    }
    if git(
        &["merge-base", "--is-ancestor", &made.head, &target],
        None,
        None,
    )
    .is_none()
    {
        return Some("unrelated");
    }
    // No path the commit adds lies in the worktree, and no directory it needs is a file there: the
    // worktree is clean, so such a path is an ignored one, which nothing here overwrites.
    if !room(&run, &q.cwd, &made.head, head) {
        return Some("merge");
    }
    // The launch's branch alone moves, from its head to the fetched commit (a compare-and-swap
    // of that ref, never the branch some later checkout names); then the index and the files go
    // from the head to that commit while `HEAD` still names the branch, else the branch goes back.
    let Some(branch) = made.branch.as_deref() else {
        return Some("moved");
    };
    // No index entry hides a change from the read below (assume-unchanged or skip-worktree): every
    // entry's tag is `H`.
    let flags = git(&["ls-files", "-v", "-z"], None, None);
    let plain = flags.is_some_and(|o| {
        o.split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .all(|e| e.starts_with(b"H "))
    });
    if !plain {
        return Some("dirty");
    }
    let status = git(
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
        None,
        None,
    );
    if !status.is_some_and(|o| o.is_empty()) {
        return Some("dirty");
    }
    let moved = git(
        &[
            "update-ref",
            "-m",
            "ap run: pc commits",
            branch,
            head,
            &made.head,
        ],
        None,
        None,
    );
    if moved.is_none() {
        return Some("moved");
    }
    let back = || {
        let _ = git(
            &[
                "update-ref",
                "-m",
                "ap run: pc commits back",
                branch,
                &made.head,
                head,
            ],
            None,
            None,
        );
    };
    let on = git(&["symbolic-ref", "-q", "HEAD"], None, None).and_then(check::line);
    if on.as_deref() != Some(branch) {
        back();
        return Some("moved");
    }
    // A two-way read-tree from the head, whose index and files the clean worktree holds.
    if git(&["read-tree", "-m", "-u", &made.head, head], None, None).is_none() {
        back();
        return Some("merge");
    }
    let after = git(
        &[
            "rev-parse",
            "-q",
            "--verify",
            &format!("{branch}^{{commit}}"),
        ],
        None,
        None,
    )
    .and_then(check::line);
    if after.as_deref() != Some(head) {
        return Some("merge");
    }
    let _ = git(&["update-ref", "-d", &target], None, None);
    None
}
