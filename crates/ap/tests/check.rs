//! `ap check` (`specs/ap/check.md`) as a command, against a fake PC: a fake `tailscale` on the
//! PATH whose `ping` answers unless the file `down` exists and whose `ssh` runs the PC's command
//! here, as the PC's user would, with only a PC's own environment (`HOME` and `PATH` of the fake
//! PC), its `/proc/meminfo` and Windows' PowerShell mapped to files of the fake PC; a stand-in `bwrap` on the fake PC's PATH that changes directory, sets the variables and links the tree's `.git`
//! to its repository, and touches no other path (two tests run the real `bwrap` instead). Every path is under a scratch directory: the policy
//! file, the record file, the build lock and the PC's work directory.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// The place of a call that ran on no host.
const NOWHERE: &str = "nowhere";
/// The variable that names the file of the skips of `./check` (`specs/ap/check.md` R22).
const CHECK_SKIPS: &str = "CHECK_SKIPS";
/// A test that cannot run here notes its row's id (`ci/skips.json`) as one line of the file `var`
/// names, when that is set and not empty (`specs/ap/check.md` R22).
fn skipped(var: &str, id: &str) {
    let Some(path) = std::env::var_os(var).filter(|p| !p.is_empty()) else {
        return;
    };
    let options = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path);
    let mut file = options.expect(var);
    std::io::Write::write_all(&mut file, format!("{id}\n").as_bytes()).expect(var);
}

const TAILSCALE: &str = r#"#!/bin/sh
# The fake PC, its state in the directory @PC@. ping: answers unless down exists. ssh: as ssh's
# default SendEnv, LANG and LC_* of the caller go along; the probe reads loadavg, meminfo, the fake
# PowerShell and 4 CPUs; the run reads meminfo (meminfo-run where it exists), keeps its command line and payload, and with lose ends
# as a lost connection before the command, with lose-after after it (its status line dropped), with
# cut kills the script (its process group) once its sampler runs.
pc=@PC@
run() {
  set --
  for v in $(env | sed -n 's/^\(LANG\|LC_[A-Za-z0-9_]*\)=.*/\1/p'); do eval "set -- \"\$@\" \"$v=\${$v}\""; done
  env -i HOME="$pc/home" PATH="$pc/bin:/usr/bin:/bin" "$@" sh -c "$cmd"
}
case $1 in
ping)
  echo ping >> "$pc/calls"
  if [ -e "$pc/down" ]; then exit 1; fi
  exit 0 ;;
ssh)
  shift; dest=$1; shift; cmd=$*
  echo "ssh $dest" >> "$pc/calls"
  case $cmd in
  *ap-check-probe*)
    [ ! -e "$pc/probe-fails" ] || exit 255
    cmd=$(printf '%s' "$cmd" | sed "s#/proc/loadavg#$pc/loadavg#; s#/proc/meminfo#$pc/meminfo#; s#/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe#$pc/powershell.exe#; s#(nproc)#(echo 4)#")
    run < /dev/null; exit ;;
  esac
  printf '%s' "$cmd" > "$pc/remote"
  m=$pc/meminfo; [ ! -e "$pc/meminfo-run" ] || m=$pc/meminfo-run
  cmd=$(printf '%s' "$cmd" | sed "s#/proc/meminfo#$m#g")
  cat > "$pc/payload.tar"
  [ ! -e "$pc/lose" ] || exit 255
  if [ -e "$pc/cut" ]; then
    setsid env -i HOME="$pc/home" PATH="$pc/bin:/usr/bin:/bin" sh -c "$cmd" < "$pc/payload.tar" > /dev/null 2>&1 &
    p=$! i=0
    while ! pgrep -f "ap-check-sampler $pc/work/tmp/" > /dev/null && [ $i -lt 300 ]; do sleep 0.1; i=$((i + 1)); done
    sleep 1
    kill -KILL -- "-$p"
    exit 255
  fi
  if [ -e "$pc/lose-after" ]; then
    { run < "$pc/payload.tar" 2>&1 1>&3 | grep -av 'ap-check' >&2; } 3>&1
    exit 255
  fi
  run < "$pc/payload.tar"; exit ;;
esac
exit 2
"#;

const POWERSHELL: &str = r#"#!/bin/sh
# Windows' PowerShell as interop runs it: its arguments kept, `during` noted while a command marks
# itself running; fails with windows-fails; answers the file windows-free with CRLF.
echo "$*" >> @PC@/powershell-calls
[ ! -e @PC@/running ] || echo during >> @PC@/powershell-calls
[ ! -e @PC@/windows-fails ] || exit 1
printf '%s\r\n' "$(cat @PC@/windows-free)"
"#;

/// The fake PC's `/proc/meminfo` with `kb` available.
fn meminfo(w: &World, kb: u64) {
    write(
        &w.p("pc/meminfo"),
        &format!(
            "MemTotal:       32000000 kB\nMemFree:          100000 kB\nMemAvailable:   {kb} kB\n"
        ),
        0o644,
    );
}

const BWRAP: &str = r#"#!/bin/sh
# A stand-in for bwrap: changes directory, sets and unsets the variables it is given, and puts a
# link for the one bind of the key's repository at the tree's .git: a read-only bind whose
# destination lies below the fake PC @PC@ and is named .git, from another path. Every other bind and
# option is passed over: it removes, makes or changes nothing else. Then it runs the command.
while [ $# -gt 0 ]; do
  case $1 in
  --) shift; break ;;
  --chdir) cd "$2" || exit 1; shift 2 ;;
  --setenv) export "$2=$3"; shift 3 ;;
  --unsetenv) unset "$2"; shift 2 ;;
  --ro-bind)
    case $3 in
    @PC@/*/.git) [ "$2" = "$3" ] || { rm -rf "$3"; ln -s "$2" "$3"; } ;;
    esac
    shift 3 ;;
  --bind | --symlink) shift 3 ;;
  --dev | --proc | --uid | --gid | --remount-ro | --tmpfs | --dir) shift 2 ;;
  *) shift ;;
  esac
done
exec "$@"
"#;

const CHECK: &str = r#"#!/bin/sh
echo "check ran in $PWD"
if [ -n "${HOST_CARGO_LOCK:-}" ] && [ -e "$HOST_CARGO_LOCK" ]; then
  if flock -n "$HOST_CARGO_LOCK" true; then echo "lock free"; else echo "lock held"; fi
fi
echo "check err" >&2
exit 3
"#;

/// What the worktree holds as Git lists it: the commit, the index entries, the untracked files and
/// each listed path's kind, mode and bytes.
const MANIFEST: &str = r#"export LC_ALL=C
git rev-parse HEAD
git ls-files -s
echo --others
git ls-files --others --exclude-standard
echo --files
{ git ls-files -z --cached; git ls-files -z --others --exclude-standard; } | sort -zu |
while IFS= read -r -d '' f; do
  if [ -L "$f" ]; then echo "link $f $(readlink "$f")"
  elif [ -f "$f" ]; then echo "file $f $(stat -c %a "$f") $(sha256sum < "$f" | cut -d' ' -f1)"
  elif [ -e "$f" ]; then echo "other $f"
  else echo "absent $f"; fi
done"#;

/// Every file and link of the tree but `.git`, sorted.
const FOUND: &str = "export LC_ALL=C; find . -path ./.git -prune -o \\( -type f -o -type l \\) -print | sed 's#^\\./##' | sort";

/// The cargo settings `./check` exports under the build lock, which `ap check` sets for its command.
const CARGO_SETTINGS: [(&str, &str); 3] = [
    ("CARGO_INCREMENTAL", "0"),
    ("CARGO_PROFILE_DEV_DEBUG", "0"),
    ("CARGO_PROFILE_TEST_DEBUG", "0"),
];
/// A command that prints the marker and the three settings, one line.
const SHOW_ENV: &str = "echo \"host=${AP_CHECK_HOST:-unset} ${CARGO_INCREMENTAL:-unset} ${CARGO_PROFILE_DEV_DEBUG:-unset} ${CARGO_PROFILE_TEST_DEBUG:-unset}\"";

struct World {
    root: PathBuf,
    repo: PathBuf,
}

fn write(path: &Path, text: &str, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    // Backdate fixture mtimes so a small backward host clock step between packing and extracting
    // the test payload never makes GNU tar print a "time stamp ... is in the future" warning.
    if let Some(past) = std::time::SystemTime::now().checked_sub(Duration::from_secs(60))
        && let Ok(file) = fs::OpenOptions::new().write(true).open(path)
    {
        let _ = file.set_modified(past);
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
fn sh(dir: &Path, script: &str) -> String {
    let out = Command::new("bash")
        .args(["-c", script])
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("../gitconfig"))
        .env("XDG_CONFIG_HOME", dir.join("../xdg"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{script}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}
fn lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::to_owned)
        .collect()
}

impl World {
    fn new() -> Self {
        Self::within(None, true)
    }
    /// A scratch root (under `parent` when given), a worktree whose origin is on GitHub, the fake
    /// PC with a policy that names it, and the stand-in `bwrap` unless `fake_bwrap` is false.
    fn within(parent: Option<&Path>, fake_bwrap: bool) -> Self {
        let mut mktemp = Command::new("mktemp");
        mktemp.arg("-d");
        if let Some(p) = parent {
            mktemp.args(["-p", p.to_str().unwrap()]);
        }
        let out = mktemp.output().unwrap();
        let root = fs::canonicalize(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
        let w = World {
            repo: root.join("repo"),
            root,
        };
        write(
            &w.p("bin/tailscale"),
            &TAILSCALE.replace("@PC@", &w.s("pc")),
            0o755,
        );
        // Isolate tests from any live host store hold on `pc` (`sql_check_host`); tests that care
        // overwrite `bin/ont`.
        write(
            &w.p("bin/ont"),
            "#!/bin/sh\nif [ \"$1\" = fn ] && [ \"$2\" = sql_check_host ]; then\n  printf '{\"function\":\"sql_check_host\",\"answer\":{\"host\":\"pc\",\"declared\":true,\"answers\":false,\"free\":false,\"active_holds\":0,\"admitted\":true}}\\n'\n  exit 0\nfi\necho '{\"status\":\"refused\",\"code\":\"unavailable\"}'\nexit 2\n",
            0o755,
        );
        if fake_bwrap {
            write(
                &w.p("pc/bin/bwrap"),
                &BWRAP.replace("@PC@", &w.s("pc")),
                0o755,
            );
        }
        fs::create_dir_all(w.p("tmp")).unwrap();
        fs::create_dir_all(w.p("pc/bin")).unwrap();
        write(&w.p("pc/loadavg"), "0.10 0.10 0.10 1/100 1\n", 0o644);
        // Linux 16,384 MB available, Windows 8,192 MB free: the PC has 8,192 MB.
        meminfo(&w, 16_777_216);
        write(
            &w.p("pc/powershell.exe"),
            &POWERSHELL.replace("@PC@", &w.s("pc")),
            0o755,
        );
        write(&w.p("pc/windows-free"), "8388608", 0o644);
        // The PC user's own global excludes hide every .txt: they must not apply to the tree.
        write(&w.p("pc/home/ignore"), "*.txt\n", 0o644);
        let pc_gitconfig = format!("[core]\n\texcludesFile = {}\n", w.s("pc/home/ignore"));
        write(&w.p("pc/home/.gitconfig"), &pc_gitconfig, 0o644);
        write(&w.p("gitconfig"), "", 0o644);
        write(&w.p("xdg/git/ignore"), "glob-ignored*\n", 0o644);
        w.policy(&format!(
            r#"{{"hosts": {{"pc": {{"ssh": "tester@fake-pc", "work": "{}", "busy_load": 0.75}}}}}}"#,
            w.s("pc/work")
        ));
        fs::create_dir_all(&w.repo).unwrap();
        write(&w.repo.join("check"), CHECK, 0o755);
        write(&w.repo.join("a.txt"), "a\n", 0o644);
        write(&w.repo.join("run.sh"), "#!/bin/sh\necho run\n", 0o755);
        write(&w.repo.join("sub/b.txt"), "b\n", 0o644);
        write(&w.repo.join(".gitignore"), "ignored*\n", 0o644);
        std::os::unix::fs::symlink("a.txt", w.repo.join("link")).unwrap();
        sh(
            &w.repo,
            "touch -h -d '60 seconds ago' link \
             && git init -q -b main . && git remote add origin https://github.com/example/repo.git \
             && git add -A && git -c user.name=t -c user.email=t@e commit -q -m one",
        );
        w
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
    fn s(&self, rel: &str) -> String {
        self.p(rel).to_str().unwrap().to_owned()
    }
    fn dir(&self) -> String {
        self.repo.to_str().unwrap().to_owned()
    }
    fn policy(&self, text: &str) {
        write(&self.p("policy.json"), text, 0o644);
    }
    fn no_policy(&self) {
        let _ = fs::remove_file(self.p("policy.json"));
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ap"));
        let path = format!("{}:{}", self.s("bin"), std::env::var("PATH").unwrap());
        c.arg("check")
            .args(args)
            .env("PATH", path)
            .env("AP_POLICY_FILE", self.p("policy.json"))
            .env("AP_CHECKS_LOG", self.p("checks.jsonl"))
            .env("AP_CALLS_LOG", "")
            .env("AP_CLOUD_USAGE_FILE", self.p("cloud-usage.json"))
            .env("AP_DELIVER_LOCK", self.p("ap-deliver.lock"))
            .env("HOST_CARGO_LOCK", self.p("build.lock"))
            .env("TMPDIR", self.p("tmp"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.p("gitconfig"))
            .env("XDG_CONFIG_HOME", self.p("xdg"))
            .stdin(Stdio::null());
        // `ap check` sets these itself: the test fails when it does not, and passes on the PC too.
        for v in CARGO_SETTINGS
            .map(|(n, _)| n)
            .into_iter()
            .chain(["AP_CHECK_HOST"])
        {
            c.env_remove(v);
        }
        c
    }
    fn ap(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }
    fn records(&self) -> Vec<Value> {
        fs::read_to_string(self.p("checks.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    /// The key of the worktree on the PC: the first 16 hex of the SHA-256 of its path.
    fn key(&self, repo: &Path) -> String {
        format!("{:x}", Sha256::digest(repo.to_str().unwrap().as_bytes()))[..16].to_owned()
    }
    fn tree(&self) -> PathBuf {
        self.p(&format!("pc/work/trees/{}", self.key(&self.repo)))
    }
    fn payload_members(&self) -> Vec<String> {
        let mut m = lines(
            &Command::new("tar")
                .args(["-tf", &self.s("pc/payload.tar")])
                .output()
                .unwrap()
                .stdout,
        );
        m.sort();
        m
    }
}
impl Drop for World {
    fn drop(&mut self) {
        let _ = Command::new("chmod")
            .args(["-R", "u+rwX"])
            .arg(&self.root)
            .status();
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn error(out: &Output) -> Value {
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty());
    let text = String::from_utf8(out.stderr.clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    serde_json::from_str::<Value>(&text).unwrap()["error"].clone()
}

// spec: specs/ap/check.md#R1
#[test]
fn r1_a_malformed_call_is_refused_before_any_effect() {
    let w = World::new();
    let d = w.dir();
    for (args, code, field) in [
        (vec![], "usage", "args"),
        (vec!["--timeout", "5", &d], "usage", "args"),
        (vec![&d, "--timeout"], "usage", "args"),
        (vec![&d, "--"], "usage", "args"),
        (vec![&d, "extra"], "usage", "args"),
        (
            vec![&d, "--timeout", "5", "--timeout", "6"],
            "usage",
            "args",
        ),
        (vec!["repo"], "not_a_worktree", "dir"),
        (vec![&d, "--timeout", "0"], "invalid_input", "timeout"),
        (vec![&d, "--timeout", "14401"], "invalid_input", "timeout"),
        (vec![&d, "--timeout", "1e3"], "invalid_input", "timeout"),
        (vec![&d, "--", ""], "invalid_input", "command"),
    ] {
        let e = error(&w.ap(&args));
        assert_eq!(
            (e["code"].as_str(), e["field"].as_str()),
            (Some(code), Some(field)),
            "{args:?}"
        );
        if code == "usage" {
            assert!(
                e["detail"].as_str().is_some_and(|s| s.contains("ap check")),
                "{args:?}: {e}"
            );
        }
    }
    // Neither the record nor the PC is touched.
    assert!(!w.p("checks.jsonl").exists());
    assert!(!w.p("pc/calls").exists());
    // The bounds themselves are taken (here: one second does not cover the fake PC's setup on a busy host).
    w.no_policy();
    for t in ["1", "14400"] {
        assert_eq!(
            w.ap(&[&d, "--timeout", t, "--", "true"]).status.code(),
            Some(0)
        );
    }
}

// spec: specs/ap/check.md#R1
#[test]
fn r1_reason_is_taken_once_and_refused_by_its_form() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let w = World::new();
    let d = w.dir();
    let long = "a".repeat(501);
    let line_feed = "one\ntwo";
    for (args, code, field) in [
        (vec![&d, "--reason"], "usage", "args"),
        (vec![&d, "--reason", ""], "invalid_input", "reason"),
        (vec![&d, "--reason", &long], "invalid_input", "reason"),
        (vec![&d, "--reason", line_feed], "invalid_input", "reason"),
        (
            vec![&d, "--reason", "one", "--reason", "two"],
            "invalid_input",
            "reason",
        ),
        (
            vec![&d, "--reason", "one", "--reason"],
            "invalid_input",
            "reason",
        ),
        (
            vec![&d, "--timeout", "5", "--reason", "a", "--reason", "b"],
            "invalid_input",
            "reason",
        ),
    ] {
        let e = error(&w.ap(&args));
        assert_eq!(
            (e["code"].as_str(), e["field"].as_str()),
            (Some(code), Some(field)),
            "{args:?}"
        );
        if code == "usage" {
            assert!(
                e["detail"].as_str().is_some_and(|s| s.contains("ap check")),
                "{args:?}: {e}"
            );
        }
    }
    // A reason that is not UTF-8.
    let out = w
        .command(&[&d, "--reason"])
        .arg(OsStr::from_bytes(b"\xff\xfe"))
        .output()
        .unwrap();
    let e = error(&out);
    assert_eq!(
        (e["code"].as_str(), e["field"].as_str()),
        (Some("invalid_input"), Some("reason"))
    );
    assert!(!w.p("checks.jsonl").exists());
    assert!(!w.p("pc/calls").exists());
    // Taken: one reason of 1 to 500 bytes, after the timeout and before the command; without
    // `AP_DOOR` it changes nothing of the call or its row.
    w.no_policy();
    let most = "é".repeat(250);
    for reason in ["a", most.as_str(), "the gate's result: a doubt"] {
        let out = w.ap(&[
            &d,
            "--timeout",
            "60",
            "--reason",
            reason,
            "--",
            "sh",
            "-c",
            "echo ran",
        ]);
        assert_eq!(
            (out.status.code(), lines(&out.stdout)),
            (Some(0), vec!["ran".to_owned()]),
            "{out:?}"
        );
    }
    let out = w.ap(&[&d, "--reason", "a doubt"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let rows = w.records();
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert!(
            row.get("why").is_none() && row.get("reported_by").is_none(),
            "{row}"
        );
        assert_eq!(row["reason"], "no_pc_in_policy");
    }
    assert_eq!(rows[3]["command"], serde_json::json!(["./check"]));
}

// spec: specs/ap/check.md#R2
#[test]
fn r2_a_directory_that_is_not_a_worktree_on_github_is_refused() {
    let w = World::new();
    let sub = w.s("repo/sub");
    let plain = w.s("pc");
    let missing = w.s("missing");
    for dir in [&sub, &plain, &missing, &w.s("repo/a.txt")] {
        let e = error(&w.ap(&[dir]));
        assert_eq!(e["code"], "not_a_worktree", "{dir}");
        assert_eq!(e["field"], "dir");
    }
    sh(
        &w.repo,
        "git remote set-url origin https://gitlab.com/example/repo.git",
    );
    assert_eq!(error(&w.ap(&[&w.dir()]))["code"], "origin_not_github");
    sh(&w.repo, "git remote remove origin");
    assert_eq!(error(&w.ap(&[&w.dir()]))["code"], "origin_not_github");
    assert!(!w.p("checks.jsonl").exists());
    assert!(!w.p("pc/calls").exists());
}

// spec: specs/ap/check.md#R3
#[test]
fn r3_an_invalid_policy_is_refused_and_an_absent_one_runs_here() {
    let w = World::new();
    let d = w.dir();
    for (text, member) in [
        ("{", "file "),
        ("[]", "file "),
        (
            r#"{"hosts": {"pc": {"ssh": "nobody", "work": "/w", "busy_load": 0.5}}}"#,
            "hosts.pc.ssh ",
        ),
        (
            r#"{"hosts": {"pc": {"ssh": "u@h", "work": "w", "busy_load": 0.5}}}"#,
            "hosts.pc.work ",
        ),
        (
            r#"{"hosts": {"pc": {"ssh": "u@h", "work": "/w", "busy_load": 2}}}"#,
            "hosts.pc.busy_load ",
        ),
        (
            r#"{"hosts": {"pc": {"ssh": "u@h", "work": "/w", "busy_load": 0.5, "min_available_mb": -1}}}"#,
            "hosts.pc.min_available_mb ",
        ),
        (
            r#"{"hosts": {"pc": {"ssh": "u@h", "work": "/w", "busy_load": 0.5, "min_available_mb": 1048577}}}"#,
            "hosts.pc.min_available_mb ",
        ),
        (
            r#"{"hosts": {"pc": {"ssh": "u@h", "work": "/w", "busy_load": 0.5, "min_available_mb": 2048.5}}}"#,
            "hosts.pc.min_available_mb ",
        ),
        (
            r#"{"hosts": {"pc": {"ssh": "u@h", "work": "/w", "busy_load": 0.5, "min_available_mb": 8192.0}}}"#,
            "hosts.pc.min_available_mb ",
        ),
        (
            r#"{"hosts": {"pc": {"ssh": "u@h", "work": "/w", "busy_load": 0.5, "max_jobs": 4}}}"#,
            "hosts.pc ",
        ),
        (r#"{"hosts": {"vps": {}}}"#, "hosts "),
    ] {
        w.policy(text);
        let e = error(&w.ap(&[&d]));
        assert_eq!(e["code"], "policy_invalid", "{text}");
        assert_eq!(e["field"], "policy");
        assert!(e["detail"].as_str().unwrap().starts_with(member), "{e}");
    }
    assert!(!w.p("checks.jsonl").exists());
    // Without the file, and with a file without hosts: here, saying so.
    w.no_policy();
    let out = w.ap(&[&d]);
    assert_eq!(
        lines(&out.stderr)[0],
        "check: on this host (no_pc_in_policy)"
    );
    w.policy(r#"{"models": {"allowed": ["x"], "never": []}}"#);
    let out = w.ap(&[&d]);
    assert_eq!(
        lines(&out.stderr)[0],
        "check: on this host (no_pc_in_policy)"
    );
    assert!(!w.p("pc/calls").exists());
}

// spec: specs/ap/check.md#R4
// spec: specs/ap/check.md#R14
#[test]
fn r4_the_pc_runs_the_call_when_it_answers_and_is_not_busy() {
    let w = World::new();
    let d = w.dir();
    let tree = w.tree();
    let tree = tree.to_str().unwrap();
    let where_ = ["--", "sh", "-c", "echo \"in $PWD\""];
    // No wait for a PC short of memory (R4): the unit tests of `check.rs` hold the wait.
    let policy = |more: &str| {
        w.policy(&format!(
            r#"{{"hosts": {{"pc": {{"ssh": "tester@fake-pc", "work": "{}", "busy_load": 0.75, "slot_wait_seconds": 0{more}}}}}}}"#,
            w.s("pc/work")
        ));
    };
    policy("");
    // `place` is where the command ran; a call that the PC does not take runs nowhere (R47).
    let run = |reason: &str, place: &str| {
        let out = w.ap(&[&[d.as_str()][..], &where_].concat());
        assert_eq!(lines(&out.stderr)[0], reason);
        if place == NOWHERE {
            assert_eq!(out.status.code(), Some(75), "{out:?}");
            assert!(out.stdout.is_empty(), "{out:?}");
        } else {
            assert_eq!(out.status.code(), Some(0), "{out:?}");
            assert_eq!(lines(&out.stdout), [format!("in {place}")]);
        }
        let r = w.records().pop().unwrap();
        (r["host"].clone(), r["reason"].clone())
    };
    // 3.00 is 0.75 of 4 CPUs: still routes to the PC slot queue when memory suffices.
    write(&w.p("pc/loadavg"), "2.99 0.10 0.10 1/100 1\n", 0o644);
    assert_eq!(
        run("check: on pc (4 CPUs, load 2.99, 16384 MB available)", tree),
        ("pc".into(), Value::Null)
    );
    write(&w.p("pc/loadavg"), "3.00 0.10 0.10 1/100 1\n", 0o644);
    assert_eq!(
        run("check: on pc (4 CPUs, load 3.00, 16384 MB available)", tree),
        ("pc".into(), Value::Null)
    );
    write(&w.p("pc/probe-fails"), "", 0o644);
    assert_eq!(
        run(
            "check: not run (pc_unreachable); push for hosted CI or pass --here",
            NOWHERE
        ),
        ("not_run".into(), "pc_unreachable".into())
    );
    write(&w.p("pc/down"), "", 0o644);
    assert_eq!(
        run(
            "check: not run (pc_unreachable); push for hosted CI or pass --here",
            NOWHERE
        ),
        ("not_run".into(), "pc_unreachable".into())
    );
    let _ = fs::remove_file(w.p("pc/down"));
    let _ = fs::remove_file(w.p("pc/probe-fails"));
    write(&w.p("pc/loadavg"), "0.20 0.10 0.10 1/100 1\n", 0o644);
    // Memory: Linux's MemAvailable in MB rounded down, against min_available_mb (2,048 by default).
    // Windows free memory is no longer read through PowerShell in PROBE.
    let pc_ = |s: &str| format!("check: on pc (4 CPUs, load 0.20, {s} MB available)");
    let memory = |r: &Value| {
        Value::Array(
            [
                "pc_cpus",
                "pc_load",
                "pc_wsl_available_mb",
                "pc_windows_available_mb",
                "pc_windows_unknown",
                "pc_available_mb",
            ]
            .iter()
            .map(|k| r[*k].clone())
            .collect(),
        )
    };
    let calls_before = fs::read_to_string(w.p("pc/powershell-calls")).unwrap_or_default();
    meminfo(&w, 2_097_152);
    assert_eq!(run(&pc_("2048"), tree), ("pc".into(), Value::Null));
    meminfo(&w, 2_097_151);
    assert_eq!(
        run(
            "check: not run (pc_memory_low); push for hosted CI or pass --here",
            NOWHERE
        ),
        ("not_run".into(), "pc_memory_low".into())
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        memory(&r),
        serde_json::json!([4, 0.2, 2047, null, null, 2047])
    );
    assert_eq!(r["pc_min_wsl_available_mb"], Value::Null);
    // High load and short of memory: pc_memory_low, with what the probe read.
    write(&w.p("pc/loadavg"), "3.00 0.10 0.10 1/100 1\n", 0o644);
    assert_eq!(
        run(
            "check: not run (pc_memory_low); push for hosted CI or pass --here",
            NOWHERE
        ),
        ("not_run".into(), "pc_memory_low".into())
    );
    assert_eq!(
        memory(&w.records().pop().unwrap()),
        serde_json::json!([4, 3.0, 2047, null, null, 2047])
    );
    write(&w.p("pc/loadavg"), "0.20 0.10 0.10 1/100 1\n", 0o644);
    meminfo(&w, 3_072_000);
    assert_eq!(run(&pc_("3000"), tree), ("pc".into(), Value::Null));
    assert_eq!(
        memory(&w.records().pop().unwrap()),
        serde_json::json!([4, 0.2, 3000, null, null, 3000])
    );
    // The policy's bound is the one taken.
    policy(r#", "min_available_mb": 4096"#);
    assert_eq!(
        run(
            "check: not run (pc_memory_low); push for hosted CI or pass --here",
            NOWHERE
        ),
        ("not_run".into(), "pc_memory_low".into())
    );
    // Linux's memory unread: the probe did not answer, and nothing of it is kept.
    write(&w.p("pc/meminfo"), "MemTotal: 32000000 kB\n", 0o644);
    assert_eq!(
        run(
            "check: not run (pc_unreachable); push for hosted CI or pass --here",
            NOWHERE
        ),
        ("not_run".into(), "pc_unreachable".into())
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        memory(&r),
        serde_json::json!([null, null, null, null, null, null])
    );
    // PROBE never runs PowerShell.
    let calls = fs::read_to_string(w.p("pc/powershell-calls")).unwrap_or_default();
    assert_eq!(&calls[calls_before.len()..], "", "{calls}");
    meminfo(&w, 16_777_216);
    w.policy(&format!(
        r#"{{"hosts": {{"pc": {{"ssh": "tester@fake-pc", "work": "{}", "busy_load": 0.75}}}}}}"#,
        w.s("pc/work")
    ));
    // The default command is ./check; its exit status is the call's.
    let out = w.ap(&[&d]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(lines(&out.stdout), [format!("check ran in {tree}")]);
    assert_eq!(
        lines(&out.stderr),
        [
            "check: on pc (4 CPUs, load 0.20, 16384 MB available)",
            "check err"
        ]
    );
    w.no_policy();
    let out = w.ap(&[&d]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(lines(&out.stdout), [format!("check ran in {d}")]);
    assert_eq!(
        lines(&out.stderr),
        ["check: on this host (no_pc_in_policy)", "check err"]
    );
    // A command killed by a signal: 128 and the signal.
    let out = w.ap(&[&d, "--", "sh", "-c", "kill -TERM $$"]);
    assert_eq!(out.status.code(), Some(143));
    // A command that cannot be started here: 127.
    let out = w.ap(&[&d, "--", "./no-such-program"]);
    assert_eq!(out.status.code(), Some(127));
}

// spec: specs/ap/check.md#R5
#[test]
fn r5_here_a_command_other_than_check_takes_the_build_lock() {
    let w = World::new();
    w.no_policy();
    let d = w.dir();
    let probe = "if flock -n \"$HOST_CARGO_LOCK\" true; then echo free; else echo held; fi";
    // Without the lock file nothing is locked and nothing is made.
    let out = w.ap(&[&d, "--", "sh", "-c", "echo ran"]);
    assert_eq!(lines(&out.stdout), ["ran"]);
    assert!(!w.p("build.lock").exists());
    write(&w.p("build.lock"), "", 0o644);
    let out = w.ap(&[&d, "--", "sh", "-c", probe]);
    assert_eq!(lines(&out.stdout), ["held"]);
    // ./check takes the lock by itself, with or without arguments: it is not held for it.
    let out = w.ap(&[&d]);
    assert_eq!(
        lines(&out.stdout),
        [format!("check ran in {d}"), "lock free".into()]
    );
    let out = w.ap(&[&d, "--", "./check", "content"]);
    assert_eq!(
        lines(&out.stdout),
        [format!("check ran in {d}"), "lock free".into()]
    );
}

// spec: specs/ap/check.md#R1
// spec: specs/ap/check.md#R5
#[test]
fn r1_the_option_here_runs_the_command_here_at_once_at_the_lowest_priority() {
    let w = World::new();
    let d = w.dir();
    let out = w.ap(&[&d, "--here", "--", "nice"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(lines(&out.stderr), ["check: on this host (here_asked)"]);
    assert_eq!(lines(&out.stdout), ["19"]);
    assert!(!w.p("pc/calls").exists(), "the PC was asked");
    let r = w.records().pop().unwrap();
    assert_eq!(
        (r["host"].as_str(), r["reason"].as_str()),
        (Some("local"), Some("here_asked"))
    );
    // A stage asks its door: the option is no way round it.
    let mut c = w.command(&[&d, "--here", "--", "true"]);
    let e = error(&c.env("AP_DOOR", w.p("no-door")).output().unwrap());
    assert_eq!(
        (e["code"].as_str(), e["field"].as_str()),
        (Some("invalid_input"), Some("here"))
    );
}

// spec: specs/ap/check.md#R5
/// A command here is stopped when a delivery says that it wants the build lock, the lock is free while
/// the delivery wants it, and the command starts again after it: a command `ap check` wraps in the
/// lock, and a `./check` that takes the lock itself and writes its wait.
#[test]
fn r5_a_command_here_gives_the_build_lock_to_a_delivery_and_starts_again_after_it() {
    use rustix::fs::{FlockOperation, fcntl_lock};
    let free = |lock: &Path| {
        let mut c = Command::new("flock");
        c.arg("-n").arg(lock).arg("true");
        c.status().unwrap().success()
    };
    let until = |what: &str, holds: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !holds() {
            assert!(start.elapsed() < Duration::from_secs(60), "{what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    // The first run stays until it is stopped, the second ends.
    let body = r#"echo run >> "$RUNS"; [ "$(wc -l < "$RUNS")" -gt 1 ] || sleep 120; echo done"#;
    let check = r#"#!/bin/sh
if [ -z "${CHECK_LOCKED:-}" ]; then export CHECK_LOCKED=1; exec flock "$HOST_CARGO_LOCK" "$0"; fi
echo 0.001 > "$AP_CHECK_LOCK_WAIT_FILE"
"#;
    for own_lock in [false, true] {
        let w = World::new();
        let d = w.dir();
        let (lock, runs) = (w.p("build.lock"), w.p("runs"));
        write(&lock, "", 0o644);
        write(&w.repo.join("check"), &format!("{check}{body}\n"), 0o755);
        let mut args = vec![d.as_str(), "--here"];
        if !own_lock {
            args.extend(["--", "sh", "-c", body]);
        }
        let child = w
            .command(&args)
            .env("RUNS", &runs)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let count = || lines(&fs::read(&runs).unwrap_or_default()).len();
        until("the first run", &|| count() == 1);
        assert!(!free(&lock), "the command holds no lock");
        // A delivery says that it wants the lock (`specs/ap/deliver.md` R26).
        let delivery = fs::OpenOptions::new().write(true).open(&lock).unwrap();
        fcntl_lock(&delivery, FlockOperation::NonBlockingLockExclusive).unwrap();
        until("the lock given up", &|| free(&lock));
        std::thread::sleep(Duration::from_secs(1));
        assert!(
            free(&lock) && count() == 1,
            "it runs while a delivery waits"
        );
        // Asked not to wait, a call ends at once while the delivery wants the lock.
        let out = w.ap(&[&d, "--here", "--no-wait", "--", "true"]);
        assert_eq!(out.status.code(), Some(75), "{out:?}");
        drop(delivery);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(count(), 2);
        assert_eq!(lines(&out.stdout), ["done"]);
        assert_eq!(
            lines(&out.stderr),
            [
                "check: on this host (here_asked)",
                "check: stopped: a delivery wants this host's build lock; the command starts again after it"
            ]
        );
    }
}

// spec: specs/ap/check.md#R5
/// A wrapped command waits for the build lock in one blocking request, queued in the kernel with
/// every other waiter: a `flock <lock>` that asked after it takes the lock after it. Three rounds,
/// since a request that polled would lose about one race in ten.
#[test]
fn r5_a_wrapped_command_and_a_later_flock_take_the_lock_in_arrival_order() {
    let w = World::new();
    w.no_policy();
    let d = w.dir();
    let lock = w.p("build.lock");
    write(&lock, "", 0o644);
    let order = w.p("order");
    let append = |word: &str| format!("echo {word} >> '{}'", order.display());
    for round in 0..3 {
        write(&order, "", 0o644);
        let holder = hold(&lock, "120");
        let wrapped = w
            .command(&[&d, "--timeout", "60", "--", "sh", "-c", &append("wrapped")])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(1000));
        let later = Command::new("flock")
            .arg(&lock)
            .args(["sh", "-c", &append("flock")])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        release(holder);
        let wrapped = wrapped.wait_with_output().unwrap();
        let later = later.wait_with_output().unwrap();
        assert_eq!(wrapped.status.code(), Some(0), "round {round}: {wrapped:?}");
        assert_eq!(later.status.code(), Some(0), "round {round}: {later:?}");
        assert_eq!(
            lines(&fs::read(&order).unwrap()),
            ["wrapped", "flock"],
            "round {round}"
        );
        let wait = w.records().pop().unwrap()["lock_wait_seconds"]
            .as_f64()
            .unwrap();
        assert!((1.0..30.0).contains(&wait), "round {round}: {wait}");
    }
}

// spec: specs/ap/check.md#R5
/// A command `ap check` wraps under the build lock gets `CHECK_LOCKED=1`, so a copy of `./check`'s lock
/// block inside it goes on at once instead of waiting on the lock its own wrapper holds; a command it
/// does not wrap gets no inherited `CHECK_LOCKED`.
#[test]
fn r5_wrapped_command_is_locked_and_an_unwrapped_one_is_not() {
    let w = World::new();
    w.no_policy();
    let d = w.dir();
    write(&w.p("build.lock"), "", 0o644);
    // The lock block of the repository's own `./check`, from its `if` to its `fi`.
    let check = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../check");
    let check = fs::read_to_string(check).unwrap();
    let opening = "if [ \"${CI:-}\" != true ] && [ -z \"${CHECK_LOCKED:-}\" ]; then\n";
    let start = check.find(opening).expect("the lock block of ./check");
    let end = start
        + check[start..]
            .find("\nfi\n")
            .expect("the end of the lock block")
        + 4;
    write(&w.p("inner"), "#!/bin/sh\necho inner ran\n", 0o755);
    let copy = format!(
        "set -euo pipefail\nself={}\n{}echo past the lock\n",
        w.s("inner"),
        &check[start..end]
    );
    write(&w.p("lock-block.sh"), &copy, 0o644);
    let started = Instant::now();
    let out = w
        .command(&[&d, "--timeout", "60", "--", "bash", &w.s("lock-block.sh")])
        .env_remove("CHECK_LOCKED")
        .env_remove("CI")
        .output()
        .unwrap();
    assert_eq!(
        (out.status.code(), lines(&out.stdout)),
        (Some(0), vec!["past the lock".to_owned()]),
        "{out:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(50));
    // Not wrapped: an inherited CHECK_LOCKED is removed, without the lock file and for `./check`.
    let show = "echo \"locked=${CHECK_LOCKED:-unset}\"";
    let out = w
        .command(&[&d, "--", "sh", "-c", show])
        .env("CHECK_LOCKED", "1")
        .output()
        .unwrap();
    assert_eq!(lines(&out.stdout), ["locked=1"], "{out:?}");
    write(
        &w.repo.join("check"),
        &format!("#!/bin/sh\n{show}\n"),
        0o755,
    );
    let out = w.command(&[&d]).env("CHECK_LOCKED", "1").output().unwrap();
    assert_eq!(lines(&out.stdout), ["locked=unset"], "{out:?}");
    fs::remove_file(w.p("build.lock")).unwrap();
    let out = w
        .command(&[&d, "--", "sh", "-c", show])
        .env("CHECK_LOCKED", "1")
        .output()
        .unwrap();
    assert_eq!(lines(&out.stdout), ["locked=unset"], "{out:?}");
}

// spec: specs/ap/check.md#R17
#[test]
fn r17_ap_check_host_is_pc_on_the_pc_only_and_the_cargo_settings_are_set_on_both() {
    let w = World::new();
    let d = w.dir();
    // On the stub PC.
    let out = w.ap(&[&d, "--", "sh", "-c", SHOW_ENV]);
    assert_eq!(lines(&out.stdout), ["host=pc 0 0 0"], "{out:?}");
    // Here, with and without the build lock, and with an inherited marker that ap check removes.
    w.no_policy();
    let out = w
        .command(&[&d, "--", "sh", "-c", SHOW_ENV])
        .env("AP_CHECK_HOST", "pc")
        .output()
        .unwrap();
    assert_eq!(lines(&out.stdout), ["host=unset 0 0 0"], "{out:?}");
    write(&w.p("build.lock"), "", 0o644);
    let out = w.ap(&[&d, "--", "sh", "-c", SHOW_ENV]);
    assert_eq!(lines(&out.stdout), ["host=unset 0 0 0"], "{out:?}");
    // An inherited setting of another value is replaced.
    let out = w
        .command(&[&d, "--", "sh", "-c", SHOW_ENV])
        .env("CARGO_INCREMENTAL", "1")
        .output()
        .unwrap();
    assert_eq!(lines(&out.stdout), ["host=unset 0 0 0"], "{out:?}");
}

// spec: specs/ap/check.md#R6
#[test]
fn r6_the_pc_tree_is_the_worktree_as_git_lists_it() {
    let w = World::new();
    let d = w.dir();
    let state = |w: &World| {
        sh(
            &w.repo,
            "echo changed >> a.txt && echo s > staged.txt && git add staged.txt \
             && echo g > ghost.txt && git add ghost.txt && rm ghost.txt && rm sub/b.txt \
             && echo n > new.txt && ln -sfn new.txt newlink && printf x > tool.sh && chmod 700 tool.sh \
             && echo i > ignored-x && echo i > info-ignored-x && echo i > glob-ignored-x \
             && mkdir -p .git/info && echo 'info-ignored*' > .git/info/exclude",
        );
    };
    state(&w);
    let manifest = |w: &World| {
        let local = sh(&w.repo, MANIFEST);
        let out = w.ap(&[&d, "--", "bash", "-c", MANIFEST]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(lines(&out.stderr)[0].starts_with("check: on pc"), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), local);
        // Nothing else is in the tree: the listed files that exist and no other.
        let listed: Vec<String> = local
            .lines()
            .filter(|l| l.starts_with("file ") || l.starts_with("link "))
            .map(|l| l.split(' ').nth(1).unwrap().to_owned())
            .collect();
        assert_eq!(sh(&w.tree(), FOUND).lines().collect::<Vec<_>>(), listed);
        local
    };
    let first = manifest(&w);
    for want in [
        "absent ghost.txt",
        "absent sub/b.txt",
        "file tool.sh 700 ",
        "link newlink new.txt",
        "link link a.txt",
        "file run.sh 755 ",
        "file staged.txt 644 ",
    ] {
        assert!(
            first.lines().any(|l| l.starts_with(want)),
            "{want}:\n{first}"
        );
    }
    assert!(!first.contains("ignored-x"), "{first}");
    assert!(
        first.contains("--others\nnew.txt\nnewlink\ntool.sh\n"),
        "{first}"
    );
    assert!(w.payload_members().contains(&"head.bundle".to_owned()));
    // A new commit reaches the tree as a bundle of what it lacks; the same commit needs none.
    sh(
        &w.repo,
        "git add -A && git -c user.name=t -c user.email=t@e commit -q -m two && echo again >> run.sh && git rm -q --cached a.txt",
    );
    manifest(&w);
    let pc_head = sh(&w.tree(), "git rev-parse HEAD");
    assert_eq!(pc_head, sh(&w.repo, "git rev-parse HEAD"));
    assert!(w.payload_members().contains(&"head.bundle".to_owned()));
    manifest(&w);
    assert!(!w.payload_members().contains(&"head.bundle".to_owned()));
}

// spec: specs/ap/check.md#R6
#[test]
fn r6_a_file_stamped_in_the_future_reaches_the_pc_without_a_line() {
    let w = World::new();
    let d = w.dir();
    // One tracked and one untracked file whose modification time is an hour ahead of now.
    sh(
        &w.repo,
        "echo more >> a.txt && echo n > ahead.txt && touch -d '+1 hour' a.txt ahead.txt",
    );
    let stamp = |dir: &Path| sh(dir, "stat -c '%n %Y' a.txt ahead.txt");
    let sent = stamp(&w.repo);
    let ahead: u64 = sent.split_whitespace().nth(1).unwrap().parse().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(ahead > now + 3000, "{sent}");
    let args = [&[d.as_str()][..], &WHERE].concat();
    w.ran_on_pc("a file stamped in the future", &w.ap(&args));
    assert_eq!(stamp(&w.tree()), sent);
}

// spec: specs/ap/check.md#R6
#[test]
fn r6_the_pc_repository_knows_the_merge_base_with_origin_main() {
    let w = World::new();
    let d = w.dir();
    sh(
        &w.repo,
        "git -c user.name=t -c user.email=t@e checkout -qb other \
         && echo m > main.txt && git add main.txt && git -c user.name=t -c user.email=t@e commit -qm main \
         && git update-ref refs/remotes/origin/main HEAD \
         && git checkout -q - \
         && echo h > head.txt && git add head.txt && git -c user.name=t -c user.email=t@e commit -qm head",
    );
    let want = sh(&w.repo, "git merge-base refs/remotes/origin/main HEAD");
    let out = w.ap(&[
        &d,
        "--",
        "git",
        "merge-base",
        "refs/remotes/origin/main",
        "HEAD",
    ]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), want);
    assert!(w.payload_members().contains(&"base".to_owned()));
    assert_eq!(
        sh(&w.tree(), "git merge-base refs/remotes/origin/main HEAD"),
        want
    );
    // Without refs/remotes/origin/main the stale ref on the PC is deleted.
    sh(&w.repo, "git update-ref -d refs/remotes/origin/main");
    let args = [&[d.as_str()][..], &WHERE].concat();
    w.ran_on_pc("without origin/main", &w.ap(&args));
    assert!(!w.payload_members().contains(&"base".to_owned()));
    let gone = Command::new("git")
        .current_dir(w.tree())
        .args(["rev-parse", "--verify", "-q", "refs/remotes/origin/main"])
        .output()
        .unwrap();
    assert!(!gone.status.success(), "{gone:?}");
}

// spec: specs/ap/check.md#R7
#[test]
fn r7_only_the_payload_and_the_script_reach_the_pc() {
    let w = World::new();
    let d = w.dir();
    sh(&w.repo, "echo n > new.txt && echo i > ignored-secret");
    let secret = "s3cr3t-value-of-this-host";
    let out = w
        .command(&[&d, "--", "sh", "-c", "echo ${SECRET_PROBE:-absent}"])
        .env("SECRET_PROBE", secret)
        .output()
        .unwrap();
    assert_eq!(lines(&out.stdout), ["absent"]);
    // Not even the variables ssh sends by default (LANG, LC_*): tailscale gets none of them.
    let out = w
        .command(&[
            &d,
            "--",
            "sh",
            "-c",
            "echo ${LANG:-absent} ${LC_APVERIFY:-absent} ${LC_ALL:-absent}",
        ])
        .env("LANG", "C.UTF-8")
        .env("LC_APVERIFY", "lc-value")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert_eq!(lines(&out.stdout), ["absent absent absent"], "{out:?}");
    // The payload of that second call: the commit is on the PC already, so no bundle goes.
    assert_eq!(
        w.payload_members(),
        [
            "exclude",
            "global-excludes",
            "head",
            "index-info",
            "tree.tar"
        ]
    );
    // The tree's tar holds exactly the listed files.
    fs::create_dir(w.p("unpacked")).unwrap();
    sh(&w.root, "tar -xf pc/payload.tar -C unpacked");
    let mut members = lines(
        &Command::new("tar")
            .args(["-tf", &w.s("unpacked/tree.tar")])
            .output()
            .unwrap()
            .stdout,
    );
    members.sort();
    assert_eq!(
        members,
        [
            ".gitignore",
            "a.txt",
            "check",
            "link",
            "new.txt",
            "run.sh",
            "sub/b.txt"
        ]
    );
    // The command line is the fixed script and its arguments: nothing of this host's environment.
    let remote = fs::read_to_string(w.p("pc/remote")).unwrap();
    assert!(
        remote.starts_with(
            "AP_MAX_SLOTS=3 AP_CARGO_JOBS=6 AP_SLOT_WAIT_SECONDS=180 AP_MIN_AVAILABLE_MB=2048 bash -c '# The PC'\\''s side of `ap check`"
        ),
        "{remote}"
    );
    assert!(!remote.contains(secret));
    let payload = fs::read(w.p("pc/payload.tar")).unwrap();
    assert!(
        !payload
            .windows(secret.len())
            .any(|x| x == secret.as_bytes())
    );
    assert!(
        remote.ends_with(
            " 'sh' '-c' 'echo ${LANG:-absent} ${LC_APVERIFY:-absent} ${LC_ALL:-absent}'"
        ),
        "{remote}"
    );
}

/// Whether the real `bwrap` can make the namespaces the PC's script asks for here: a user, a PID
/// and a network namespace (not on every CI runner).
fn bwrap_works() -> bool {
    Command::new("bwrap")
        .args([
            "--unshare-user",
            "--uid",
            "0",
            "--gid",
            "0",
            "--unshare-pid",
            "--unshare-net",
            "--die-with-parent",
            "--new-session",
        ])
        .args([
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--",
            "true",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The first of `candidates` that a world can be made in where `work` is not covered by the
/// sandbox's own mount at `/tmp` (`specs/ap/check.md` R8): a directory that exists, resolved through
/// links is neither `/tmp` nor below it, and in which a directory can be made. Where none is usable
/// the test fails and names every candidate.
fn outside_tmp(candidates: &[&str]) -> PathBuf {
    for c in candidates {
        let Ok(dir) = fs::canonicalize(c) else {
            continue;
        };
        if !dir.is_dir() || dir.starts_with("/tmp") {
            continue;
        }
        let made = Command::new("mktemp")
            .args(["-d", "-p"])
            .arg(&dir)
            .output()
            .unwrap();
        if !made.status.success() {
            continue;
        }
        let _ = fs::remove_dir(String::from_utf8(made.stdout).unwrap().trim());
        return dir;
    }
    panic!("no directory outside /tmp to make the world of r8 in: tried {candidates:?}");
}

/// The parents of a shown path that the view has of each of `/mnt`, `/run`, `/var`, `/root` and
/// `/home` (`specs/ap/check.md` R8): the one name below it that leads to the world's root, else absent.
fn parents_of(root: &Path) -> Vec<String> {
    ["/mnt", "/run", "/var", "/root", "/home"]
        .iter()
        .map(|d| match root.strip_prefix(d) {
            Ok(rest) => {
                let name = rest.components().next().unwrap().as_os_str();
                format!("{d}: {}", name.to_str().unwrap())
            }
            Err(_) => format!("{d} absent"),
        })
        .collect()
}
/// What a sandbox shows of each of the parents of `parents_of`, one line each.
const PARENTS: &str = "for d in /mnt /run /var /root /home; do if [ -e \"$d\" ] || [ -L \"$d\" ]; then echo \"$d: $(ls -A \"$d\" | tr '\\n' ' ' | sed 's/ $//')\"; else echo \"$d absent\"; fi; done";
/// The host's `/etc/resolv.conf` resolved through its links, where that is a file outside `/etc`.
fn resolv_outside_etc() -> Option<PathBuf> {
    fs::canonicalize("/etc/resolv.conf")
        .ok()
        .filter(|r| !r.starts_with("/etc") && r.is_file())
}
fn own_net() -> String {
    fs::read_link("/proc/self/ns/net")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned()
}

// spec: specs/ap/check.md#R8
#[test]
fn r8_on_the_pc_the_command_is_uid_0_with_a_read_only_root_but_its_directories() {
    if !bwrap_works() {
        eprintln!("skipped: bwrap cannot make a user namespace on this host");
        skipped(CHECK_SKIPS, "check-bwrap");
        return;
    }
    let parent = outside_tmp(&[env!("CARGO_TARGET_TMPDIR"), "/var/tmp"]);
    let w = World::within(Some(&parent), false);
    // The fake account's home: a file outside the toolchain, one in its .cargo/bin, one in its
    // .rustup; and another key's tree under work.
    let home = w.s("pc/home");
    write(&w.p("pc/home/secret"), "s\n", 0o644);
    write(&w.p("pc/home/.cargo/bin/tool"), "t\n", 0o755);
    write(&w.p("pc/home/.rustup/settings.toml"), "r\n", 0o644);
    let other = "0123456789abcdef";
    write(&w.p(&format!("pc/work/trees/{other}/f")), "o\n", 0o644);
    let script = "id -u; for p in \"$PWD/x\" \"$CARGO_TARGET_DIR/x\" \"$CARGO_HOME/x\" /tmp/x \"$HOME/x\" /etc/ap-check-x \"$CARGO_TARGET_DIR/../x\" \"$PWD/.git/x\" /ap-check-x \"$HOME/.cargo/bin/x\" \"$HOME/.rustup/x\"; do \
                  if touch \"$p\" 2>/dev/null; then echo \"rw $p\"; else echo \"ro $p\"; fi; done; echo \"tmp $TMPDIR\"; \
                  for f in \"$HOME/secret\" \"$HOME/.cargo/bin/tool\" \"$HOME/.rustup/settings.toml\" \"$1/trees/$2/f\" \"$1/repos\" \"$1/tmp\" \"$1/locks\" \"$1/used\"; do \
                  if [ -e \"$f\" ]; then echo \"seen $f\"; else echo \"unseen $f\"; fi; done; \
                  echo \"if $(sed -n '3,$p' /proc/net/dev | cut -d: -f1 | tr -d ' ' | tr '\\n' ' ')\"; \
                  echo \"offline ${CARGO_NET_OFFLINE:-unset}\"";
    let work = w.s("pc/work");
    let script = format!("{script}; {PARENTS}; readlink /proc/self/ns/net");
    let out = w.ap(&[&w.dir(), "--", "sh", "-c", &script, "x", &work, other]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    // The real bwrap carries the marker and a cargo setting itself, not the stand-in's --setenv.
    let out_env = w.ap(&[&w.dir(), "--", "sh", "-c", SHOW_ENV]);
    assert_eq!(lines(&out_env.stdout), ["host=pc 0 0 0"], "{out_env:?}");
    let key = w.key(&w.repo);
    let mut got = lines(&out.stdout);
    // A network namespace of its own, with the loopback alone.
    let net = got.pop().unwrap();
    assert!(net.starts_with("net:["), "{net}");
    assert_ne!(net, own_net());
    let mut want = vec![
        "0".to_owned(),
        format!("rw {work}/trees/{key}/x"),
        format!("rw {work}/targets/{key}/x"),
        format!("ro {work}/cargo-home/x"),
        "rw /tmp/x".into(),
        format!("ro {home}/x"),
        "ro /etc/ap-check-x".into(),
        format!("ro {work}/targets/{key}/../x"),
        format!("ro {work}/trees/{key}/.git/x"),
        "ro /ap-check-x".into(),
        format!("ro {home}/.cargo/bin/x"),
        format!("ro {home}/.rustup/x"),
        "tmp /tmp".into(),
        format!("unseen {home}/secret"),
        format!("seen {home}/.cargo/bin/tool"),
        format!("seen {home}/.rustup/settings.toml"),
        format!("unseen {work}/trees/{other}/f"),
        format!("unseen {work}/repos"),
        format!("unseen {work}/tmp"),
        format!("unseen {work}/locks"),
        format!("unseen {work}/used"),
        "if lo ".into(),
        "offline true".into(),
    ];
    want.extend(parents_of(&w.root));
    assert_eq!(got, want);
    // The temporary directory goes with the call.
    assert_eq!(fs::read_dir(w.p("pc/work/tmp")).unwrap().count(), 0);
}

/// A fake `cargo` for the step of R18 in the real `bwrap`: it says on standard error what it can
/// write and see; `@TARGET@` is the worktree's target directory and `@RESOLV@` the file the host's
/// `/etc/resolv.conf` resolves to outside `/etc`, empty where there is none.
const STEP_CARGO: &str = r#"#!/bin/sh
for a; do m=$a; done
t=${m%/Cargo.toml}
if touch "$t/x" 2>/dev/null; then echo "step tree rw" >&2; else echo "step tree ro" >&2; fi
if touch "$CARGO_HOME/x" 2>/dev/null; then echo "step cargo home rw" >&2; else echo "step cargo home ro" >&2; fi
if [ -e @TARGET@ ]; then echo "step target seen" >&2; else echo "step target unseen" >&2; fi
if [ -z "@RESOLV@" ]; then echo "step resolv none" >&2; elif [ -r "@RESOLV@" ]; then echo "step resolv seen" >&2; else echo "step resolv unseen" >&2; fi
echo "step dir $PWD" >&2
echo "step net $(readlink /proc/self/ns/net)" >&2
"#;

// spec: specs/ap/check.md#R8
// spec: specs/ap/check.md#R18
#[test]
fn r18_the_step_fetches_in_a_sandbox_of_its_own_with_the_network() {
    if !bwrap_works() {
        eprintln!("skipped: bwrap cannot make a user namespace on this host");
        skipped(CHECK_SKIPS, "check-bwrap");
        return;
    }
    let parent = outside_tmp(&[env!("CARGO_TARGET_TMPDIR"), "/var/tmp"]);
    let w = World::within(Some(&parent), false);
    let key = w.key(&w.repo);
    let target = w.s(&format!("pc/work/targets/{key}"));
    let resolv = resolv_outside_etc();
    let resolv_s = resolv.as_ref().map_or("", |r| r.to_str().unwrap());
    // The fake account's cargo, in its .cargo/bin, put on PATH by its .profile.
    write(
        &w.p("pc/home/.cargo/bin/cargo"),
        &STEP_CARGO
            .replace("@TARGET@", &target)
            .replace("@RESOLV@", resolv_s),
        0o755,
    );
    write(
        &w.p("pc/home/.profile"),
        "PATH=\"$HOME/.cargo/bin:$PATH\"\n",
        0o644,
    );
    write(&w.repo.join("Cargo.toml"), "[workspace]\n", 0o644);
    write(&w.repo.join("Cargo.lock"), "version = 4\n", 0o644);
    let command = "if [ -n \"$1\" ] && [ -e \"$1\" ]; then echo \"command resolv seen\"; else echo \"command resolv unseen\"; fi";
    let out = w.ap(&[&w.dir(), "--", "sh", "-c", command, "x", resolv_s]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(lines(&out.stdout), ["command resolv unseen"], "{out:?}");
    let step: Vec<String> = lines(&out.stderr)
        .into_iter()
        .filter(|l| l.starts_with("step "))
        .collect();
    let resolv_line = if resolv.is_some() {
        "step resolv seen"
    } else {
        "step resolv none"
    };
    assert_eq!(
        step,
        [
            "step tree ro".to_owned(),
            "step cargo home rw".into(),
            "step target unseen".into(),
            resolv_line.into(),
            "step dir /tmp".into(),
            format!("step net {}", own_net()),
        ],
        "{out:?}"
    );
    assert!(!w.tree().join("x").exists());
}

// spec: specs/ap/check.md#R6
#[test]
fn r8_what_a_command_leaves_in_git_never_runs_outside_its_sandbox() {
    // The stand-in bwrap lets the command write the repository at .git: as if the read-only bind
    // were broken, nothing it writes there may run, and no repository it points to is touched.
    let w = World::new();
    let d = w.dir();
    sh(
        &w.root,
        "git init -q -b main other && git -C other -c user.name=t -c user.email=t@e commit -q --allow-empty -m o",
    );
    let other = |w: &World| {
        sh(
            &w.root,
            "git -C other rev-parse HEAD; cat other/.git/config; ls -a other/.git other/.git/hooks",
        )
    };
    let before = other(&w);
    let mark = w.s("mark");
    let plant = format!(
        "for h in reference-transaction post-checkout post-index-change pre-auto-gc; do \
           mkdir -p .git/hooks; printf '#!/bin/sh\\ntouch {mark}\\n' > .git/hooks/$h; chmod +x .git/hooks/$h; done; \
         git config core.fsmonitor 'touch {mark}.fsmonitor'; git config core.hooksPath \"$PWD/.git/hooks\"; \
         printf '* filter=x\\n' > .git/info/attributes; git config filter.x.clean 'touch {mark}.filter; cat'"
    );
    let out = w.ap(&[&d, "--", "sh", "-c", &plant]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    sh(
        &w.repo,
        "echo changed >> a.txt && git -c user.name=t -c user.email=t@e commit -q -am two",
    );
    let out = w.ap(&[&d, "--", "git", "rev-parse", "HEAD"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        sh(&w.repo, "git rev-parse HEAD")
    );
    for m in ["", ".fsmonitor", ".filter"] {
        assert!(
            !Path::new(&format!("{mark}{m}")).exists(),
            "a planted {m} ran"
        );
    }
    // A .git replaced by a link to another repository.
    let link = format!("rm -rf .git; ln -s {}/.git .git", w.s("other"));
    w.ap(&[&d, "--", "sh", "-c", &link]);
    let out = w.ap(&[&d, "--", "git", "rev-parse", "HEAD"]);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        sh(&w.repo, "git rev-parse HEAD")
    );
    assert_eq!(other(&w), before);
}

// spec: specs/ap/check.md#R9
#[test]
fn r9_the_target_persists_per_worktree_and_one_worktree_waits_for_itself() {
    let w = World::new();
    let d = w.dir();
    let mark = [
        "--",
        "sh",
        "-c",
        "cat \"$CARGO_TARGET_DIR/mark\" 2>/dev/null || echo none; echo kept > \"$CARGO_TARGET_DIR/mark\"",
    ];
    let other = w.p("other");
    sh(
        &w.root,
        "git clone -q repo other && git -C other remote set-url origin https://github.com/example/other.git",
    );
    let o = other.to_str().unwrap().to_owned();
    assert_eq!(
        lines(&w.ap(&[&[d.as_str()][..], &mark].concat()).stdout),
        ["none"]
    );
    assert_eq!(
        lines(&w.ap(&[&[d.as_str()][..], &mark].concat()).stdout),
        ["kept"]
    );
    let out = w.ap(&[&[o.as_str()][..], &mark].concat());
    assert_eq!(lines(&out.stdout), ["none"], "{out:?}");
    // The lock of one worktree held: its call waits to its timeout; another's runs meanwhile.
    fs::create_dir_all(w.p("pc/work/locks")).unwrap();
    let lock_path = w.p(&format!("pc/work/locks/{}", w.key(&w.repo)));
    let held = fs::File::create(&lock_path).unwrap();
    rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let waited = flock_waiter(&lock_path);
    let t = Instant::now();
    let mut waiting = w
        .command(&[&d, "--timeout", "25", "--", "echo", "ran"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Wait until the call is seen blocked on the worktree lock, then run another
    // worktree's call while it is held back.
    let mut seen = waited();
    while !seen && waiting.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(10));
        seen = waited();
    }
    assert!(seen, "the call ended without waiting for the lock");
    let out = w.ap(&[&o, "--", "echo", "ran"]);
    assert_eq!(lines(&out.stdout), ["ran"]);
    let waiting = waiting.wait_with_output().unwrap();
    assert_eq!(waiting.status.code(), Some(124), "{waiting:?}");
    assert!(waiting.stdout.is_empty());
    assert!(t.elapsed() < Duration::from_secs(120), "{:?}", t.elapsed());
    drop(held);
}

fn running(token: &str) -> bool {
    Command::new("pgrep")
        .args(["-f", token])
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success()
}

// spec: specs/ap/check.md#R10
#[test]
fn r10_at_the_timeout_the_status_is_124_and_no_process_is_left() {
    let w = World::new();
    let d = w.dir();
    let pc_policy = || {
        w.policy(&format!(
            r#"{{"hosts": {{"pc": {{"ssh": "tester@fake-pc", "work": "{}", "busy_load": 0.75}}}}}}"#,
            w.s("pc/work")
        ))
    };
    // Twenty rounds in a row: no race of the sampler's end with the command's.
    for (round, (place, token)) in (0..20).flat_map(|r| {
        [
            (r, ("pc", "ap-check-timeout-pc-a1")),
            (r, ("here", "ap-check-timeout-here-b2")),
        ]
    }) {
        let place = format!("{place} round {round}");
        if place.starts_with("here") {
            w.no_policy();
        } else {
            pc_policy();
        }
        let t = Instant::now();
        let started = w.p(&format!("started-{round}-{}", &place[..2]));
        let started_s = started.to_str().unwrap();
        let script = "touch \"$1\"; sleep 60; :";
        let out = w.ap(&[
            &d,
            "--timeout",
            "2",
            "--",
            "sh",
            "-c",
            script,
            token,
            started_s,
        ]);
        assert_eq!(out.status.code(), Some(124), "{place}: {out:?}");
        assert!(
            t.elapsed() < Duration::from_secs(15),
            "{place}: {:?}",
            t.elapsed()
        );
        assert!(!running(token), "{place}: a process of the call is left");
        // The memory sampler as well, though it is a session of its own.
        assert!(!running(&sampler(&w)), "{place}: the sampler is left");
        let r = w.records().pop().unwrap();
        assert_eq!(r["exit"], 124);
        // On the PC a command that started has its lowest value. Without the marker either no
        // command ran and the status line carried `-` (R11), or the script took its first
        // reading and its bound ended the sandbox before the command made the marker.
        if place.starts_with("pc") {
            let low = &r["pc_min_wsl_available_mb"];
            if started.exists() {
                assert_eq!(low, &Value::from(16384), "{place}: {out:?}");
            } else {
                assert!(
                    low.is_null() || low == &Value::from(16384),
                    "{place}: no marker, and the lowest memory is {low}: {out:?}"
                );
            }
        }
    }
    // The connection cut while the command runs: the script is killed, and its sampler ends by itself.
    pc_policy();
    write(&w.p("pc/cut"), "", 0o644);
    let out = w.ap(&[
        &d,
        "--timeout",
        "30",
        "--",
        "sh",
        "-c",
        "sleep 3; :",
        "ap-check-cut-c3",
    ]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert_eq!(
        lines(&out.stderr).last().unwrap(),
        "check: not run (pc_lost); push for hosted CI or pass --here"
    );
    let t = Instant::now();
    while running(&sampler(&w)) && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(!running(&sampler(&w)), "the sampler is left after the cut");
}

// spec: specs/ap/check.md#R10
#[test]
fn r10_here_deadline_kills_child_in_its_own_process_group() {
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = Command::new("pkill")
                .args(["-KILL", "-f", &self.0])
                .status();
        }
    }
    let w = World::new();
    w.no_policy();
    let d = w.dir();
    let token = "ap-check-timeout-nested-pg-e5";
    let _cleanup = Cleanup(token.to_owned());
    let started = w.p("nested-started");
    let started_s = started.to_str().unwrap();
    let script = w.p("nested-step.sh");
    write(
        &script,
        "#!/usr/bin/env bash\ntimeout --kill-after=20s 30 sh -c 'touch \"$1\"; sleep 60' \"$1\" \"$2\"\n",
        0o755,
    );
    let t = Instant::now();
    let out = w.ap(&[
        &d,
        "--timeout",
        "2",
        "--here",
        "--",
        "bash",
        script.to_str().unwrap(),
        token,
        started_s,
    ]);
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
    assert!(started.exists(), "nested timeout child did not start");
    assert!(
        !running(token),
        "a process in timeout's own process group survived the deadline"
    );
}

fn run_kill_tree_case(name: &str, token: &str, check: &str, py: &str) {
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = Command::new("pkill")
                .args(["-KILL", "-f", &self.0])
                .status();
        }
    }
    let (w, _c) = (World::new(), Cleanup(token.to_owned()));
    w.no_policy();
    let (d, started, script) = (
        w.dir(),
        w.p(&format!("{name}-s")),
        w.p(&format!("{name}.py")),
    );
    write(&script, py, 0o644);
    let args = [
        &d[..],
        "--timeout",
        "2",
        "--here",
        "--",
        "python3",
        script.to_str().unwrap(),
        token,
        started.to_str().unwrap(),
    ];
    assert_eq!(w.ap(&args).status.code(), Some(124), "{name}");
    assert!(started.exists(), "{name}: helper did not start");
    let end = Instant::now() + Duration::from_secs(2);
    while running(check) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!running(check), "{name}: descendant survived deadline");
}

// spec: specs/ap/check.md#R10
#[test]
fn r10_here_deadline_kills_group_whose_leader_exited() {
    run_kill_tree_case(
        "dead-leader",
        "ap-check-dead-leader-e6",
        "ap-check-dead-leader-e6-m",
        "import os,sys,time\nt,m=sys.argv[1:]\nr1,w1=os.pipe();r2,w2=os.pipe();r3,w3=os.pipe()\n\
         l=os.fork()\nif l==0:\n os.setpgid(0,0);os.close(r1);os.close(w2);os.close(r3);os.close(w3);os.write(w1,b'1');os.close(w1);os.read(r2,1);os._exit(0)\n\
         os.close(w1);os.close(r2);os.read(r1,1);os.close(r1)\np=os.fork()\n\
         if p==0:\n os.setpgid(0,l);os.close(w2);os.close(r3);os.write(w3,b'2');os.close(w3);os.execv(sys.executable,[sys.executable,'-c','import time;time.sleep(60)',t+'-m'])\n\
         os.close(w3);os.read(r3,1);os.close(r3);os.close(w2);os.waitpid(l,0);open(m,'w').close();time.sleep(60)\n",
    );
}

// spec: specs/ap/check.md#R10
#[test]
fn r10_here_deadline_kills_child_with_non_utf8_comm() {
    run_kill_tree_case(
        "nonutf8-comm",
        "ap-check-nonutf8-comm-e7",
        "ap-check-nonutf8-comm-e7",
        "import ctypes,os,sys,time\nt,m=sys.argv[1:]\nr,w=os.pipe()\np=os.fork()\n\
         if p==0:\n os.close(r);os.setpgid(0,0);ctypes.CDLL(None).prctl(15,b'ap\\xffname\\x00',0,0,0);os.write(w,b'1');os.close(w);time.sleep(60)\n\
         os.close(w);os.read(r,1);os.close(r);open(m,'w').close();time.sleep(60)\n",
    );
}

// spec: specs/ap/check.md#R10
#[test]
fn r10_here_deadline_keeps_group_of_living_outside_leader() {
    struct Guard(std::process::Child, String);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = Command::new("pkill").args(["-9", "-f", &self.1]).status();
        }
    }
    let (w, tok) = (World::new(), "ap-check-outside-leader-e8");
    w.no_policy();
    let (d, rdy, jnd, scr) = (w.dir(), w.p("out-r"), w.p("out-j"), w.p("out.py"));
    let py = "import os,sys,time;os.setpgid(0,0);open(sys.argv[1],'w').close();time.sleep(60)";
    let lead = Command::new("python3")
        .args(["-c", py, rdy.to_str().unwrap()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let (gid, mut guard) = (lead.id().to_string(), Guard(lead, tok.to_owned()));
    let end = Instant::now() + Duration::from_secs(5);
    while !rdy.exists() && guard.0.try_wait().unwrap().is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(rdy.exists() && guard.0.try_wait().unwrap().is_none());
    let body = "import os,sys,time\ng,t,m=sys.argv[1:]\np=os.fork()\n\
        if p==0:\n os.setpgid(0,int(g));os.execv(sys.executable,[sys.executable,'-c',\
        'import os,sys,time;assert os.getpgrp()==int(sys.argv[1]);open(sys.argv[2],\"w\").close();time.sleep(60)',g,m,t])\n\
        time.sleep(60)\n";
    write(&scr, body, 0o644);
    let head = [&d[..], "--timeout", "2", "--here", "--", "python3"];
    let tail = [scr.to_str().unwrap(), &gid, tok, jnd.to_str().unwrap()];
    let out = w.ap(&[&head[..], &tail[..]].concat());
    assert_eq!(out.status.code(), Some(124));
    assert!(jnd.exists(), "descendant did not join outside group");
    let end = Instant::now() + Duration::from_millis(500);
    while guard.0.try_wait().unwrap().is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(guard.0.try_wait().unwrap().is_none(), "outside leader died");
}

// spec: specs/ap/check.md#R14
#[test]
fn r14_bad_interpreter_is_not_started() {
    for (name, shebang) in [("missing", "#!/no/such\n"), ("passwd", "#!/etc/passwd\n")] {
        let w = World::new();
        w.no_policy();
        let d = w.dir();
        let script = w.repo.join(format!("bad-{name}"));
        write(&script, shebang, 0o755);
        let closing = serde_json::json!({"here": "no_pc_in_policy", "call": "d".repeat(32)});
        let (door, lines_seen) = fake_door(&w, &format!("door-{name}"), &closing);
        let out = door_client(&w, &door, &[&d, "--", &format!("./bad-{name}")]);
        assert_eq!(out.status.code(), Some(127), "{name}: {out:?}");
        assert!(
            lines(&out.stderr)
                .iter()
                .any(|l| l == "check: the command could not be started"),
            "{name}: {out:?}"
        );
        let sent = lines_seen.lock().unwrap().clone();
        assert_eq!(sent.len(), 2, "{name}: {sent:?}");
        assert_eq!(sent[1]["verb"], "checked", "{name}: {sent:?}");
        assert!(sent[1]["exit"].is_null(), "{name}: {sent:?}");
    }
}

// spec: specs/ap/check.md#R5
#[test]
fn r5_relative_path_entry_is_found_below_tree() {
    let w = World::new();
    w.no_policy();
    let d = w.dir();
    write(
        &w.repo.join("sub/rel-tool"),
        "#!/bin/sh\necho from-rel-path\n",
        0o755,
    );
    let path = format!("sub:{}", std::env::var("PATH").unwrap_or_default());
    let mut c = w.command(&[&d, "--here", "--", "rel-tool"]);
    let out = c.current_dir(&w.root).env("PATH", path).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "from-rel-path");
}

// spec: specs/ap/check.md#R10
// spec: specs/ap/check.md#R11
#[test]
fn r11_a_command_that_cannot_start_on_the_pc_ends_at_once_with_its_own_status() {
    let w = World::new();
    let d = w.dir();
    for i in 0..50 {
        let t = Instant::now();
        let out = w.ap(&[&d, "--", "./no-such-program"]);
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "call {i}: {:?}",
            t.elapsed()
        );
        // The stand-in bwrap's exec fails as the shell's 127, on the PC.
        assert_eq!(out.status.code(), Some(127), "call {i}: {out:?}");
        let r = w.records().pop().unwrap();
        assert_eq!(
            (
                r["host"].as_str(),
                &r["reason"],
                &r["pc_min_wsl_available_mb"]
            ),
            (Some("pc"), &Value::Null, &Value::from(16384)),
            "call {i}"
        );
    }
    assert!(!running(&sampler(&w)), "a sampler is left");
}

// spec: specs/ap/check.md#R11
#[test]
fn r11_the_lowest_memory_falls_back_to_the_first_reading_and_a_failed_one_is_a_dash() {
    let w = World::new();
    let d = w.dir();
    // The sampler's file made unparsable (the stand-in bwrap lets the command reach it): the first
    // reading stands.
    let spoil = "sleep 3; for f in \"$1\"/tmp/*.in; do printf 'x\\n' > \"$f/low\"; done";
    let out = w.ap(&[&d, "--", "sh", "-c", spoil, "x", &w.s("pc/work")]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(r["pc_min_wsl_available_mb"], 16384, "{r}");
    // The first reading failing on the run path: `-`, the record's null, and the call not lost.
    write(&w.p("pc/meminfo-run"), "MemTotal: 32000000 kB\n", 0o644);
    let out = w.ap(&[&d, "--", "sh", "-c", "exit 4"]);
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(
        (
            r["host"].as_str(),
            &r["reason"],
            &r["pc_wsl_available_mb"],
            &r["pc_min_wsl_available_mb"]
        ),
        (Some("pc"), &Value::Null, &Value::from(16384), &Value::Null)
    );
}

/// The command line of a sampler of this world's calls.
fn sampler(w: &World) -> String {
    format!("ap-check-sampler {}", w.s("pc/work/tmp/"))
}

// spec: specs/ap/check.md#R49
#[test]
fn r49_the_cache_goes_back_after_the_status_and_changes_neither_status_nor_files() {
    let w = World::new();
    let d = w.dir();
    // A stand-in of python3 that notes the paths it got, says something and fails; the rest goes to the real one.
    write(
        &w.p("pc/bin/python3"),
        &format!(
            "#!/bin/sh\ncase $* in *posix_fadvise*) shift 3; echo \"$@\" >> {0}; echo loud; echo loud >&2; exit 9 ;; esac\n\
             exec /usr/bin/python3 \"$@\"\n",
            w.s("pc/uncached")
        ),
        0o755,
    );
    let out = w.ap(&[&d, "--", "sh", "-c", "echo kept; exit 3"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(lines(&out.stdout), ["kept"]);
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("loud"),
        "{out:?}"
    );
    let waited = Instant::now();
    let given = loop {
        if let Ok(text) = fs::read_to_string(w.p("pc/uncached"))
            && !text.is_empty()
        {
            break text;
        }
        assert!(
            waited.elapsed() < Duration::from_secs(5),
            "background cache drop never ran"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let key = w.tree().file_name().unwrap().to_str().unwrap().to_owned();
    let paths: Vec<String> = ["targets", "trees", "repos"]
        .iter()
        .map(|top| format!("{}/{key}", w.s(&format!("pc/work/{top}"))))
        .collect();
    assert_eq!(given.trim_end(), paths.join(" "));
}

// spec: specs/ap/check.md#R48
#[test]
fn r48_the_pcs_side_pins_itself_on_wsl_alone_right_after_the_profile() {
    for script in [
        include_str!("../src/check/pc.sh"),
        include_str!("../src/check/stage.sh"),
    ] {
        let (_, after) = script.split_once(". \"$HOME/.profile\"").unwrap();
        let (_, block) = after.split_once("grep -qi microsoft").unwrap();
        let block = format!("grep -qi microsoft{}", block.split_once("\n}\n").unwrap().0) + "\n}\n";
        // The block with the kernel's name, the count of processors and taskset replaced.
        for (kernel, cpus, want) in [
            ("6.18.58.1-microsoft-standard-WSL2", "22", "-cp 0-13"),
            ("6.18.58.1-microsoft-standard-WSL2", "8", "-cp 0-4"),
            ("6.18.58.1-microsoft-standard-WSL2", "2", ""),
            ("6.8.0-155-generic", "22", ""),
        ] {
            let text = format!(
                "grep() {{ case '{kernel}' in *microsoft*) ;; *) return 1 ;; esac; }}\n\
                 getconf() {{ echo {cpus}; }}\ntaskset() {{ echo \"$1 $2\" >&3; }}\n{block}"
            );
            let out = Command::new("bash")
                .args(["-c", &format!("exec 3>&1\n{text}")])
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim_end(),
                want,
                "{kernel} {cpus}"
            );
        }
    }
}

// spec: specs/ap/check.md#R11
#[test]
fn r11_a_lost_call_does_not_run_here_and_the_commands_255_is_its_own() {
    let w = World::new();
    let d = w.dir();
    let tree = w.tree();
    let where_ = ["--", "sh", "-c", "echo \"in $PWD\""];
    let args = [&[d.as_str()][..], &where_].concat();
    write(&w.p("pc/lose"), "", 0o644);
    let out = w.ap(&args);
    assert_eq!(out.status.code(), Some(75));
    assert_eq!(
        lines(&out.stderr),
        [
            "check: on pc (4 CPUs, load 0.10, 16384 MB available)",
            "check: not run (pc_lost); push for hosted CI or pass --here"
        ]
    );
    assert!(out.stdout.is_empty(), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(
        (r["host"].as_str(), r["reason"].as_str()),
        (Some("not_run"), Some("pc_lost"))
    );
    // What the probe read is kept; no lowest memory came back.
    assert_eq!(
        (&r["pc_available_mb"], &r["pc_min_wsl_available_mb"]),
        (&Value::from(16384), &Value::Null)
    );
    // The command ran there, but its status never came back: it does not run once more here.
    fs::remove_file(w.p("pc/lose")).unwrap();
    write(&w.p("pc/lose-after"), "", 0o644);
    let out = w.ap(&args);
    assert_eq!(
        lines(&out.stdout),
        [format!("in {}", tree.to_str().unwrap())]
    );
    assert_eq!(
        lines(&out.stderr).last().unwrap(),
        "check: not run (pc_lost); push for hosted CI or pass --here"
    );
    // The command's own 255 comes back as its status.
    fs::remove_file(w.p("pc/lose-after")).unwrap();
    let out = w.ap(&[&d, "--", "sh", "-c", "exit 255"]);
    assert_eq!(out.status.code(), Some(255));
    assert_eq!(
        lines(&out.stderr),
        ["check: on pc (4 CPUs, load 0.10, 16384 MB available)"]
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        (r["host"].as_str(), r["exit"].as_i64()),
        (Some("pc"), Some(255))
    );
}

// spec: specs/ap/check.md#R12
#[test]
fn r12_a_tree_unused_for_seven_days_is_removed_under_its_lock() {
    let w = World::new();
    let work = w.p("pc/work");
    let old = |rel: &str| {
        let p = work.join(rel);
        fs::create_dir_all(&p).unwrap();
        write(&p.join("f"), "x", 0o444);
        sh(
            &w.root,
            &format!("touch -d '8 days ago' '{}'", p.to_str().unwrap()),
        );
    };
    let fresh = |rel: &str| write(&work.join(rel).join("f"), "x", 0o644);
    let (a, b, c, l) = (
        "aaaaaaaaaaaaaaaa",
        "bbbbbbbbbbbbbbbb",
        "cccccccccccccccc",
        "dddddddddddddddd",
    );
    old(&format!("trees/{a}"));
    old(&format!("targets/{a}"));
    old(&format!("repos/{a}"));
    write(&work.join(format!("used/{a}")), "", 0o644);
    sh(&w.root, &format!("touch -d '8 days ago' pc/work/used/{a}"));
    fresh(&format!("trees/{b}"));
    write(&work.join(format!("used/{b}")), "", 0o644);
    old(&format!("trees/{c}"));
    old("trees/not-a-key");
    old(&format!("trees/{l}"));
    write(&w.p("pc/outside/f"), "x", 0o644);
    sh(&w.root, "touch -d '8 days ago' pc/outside pc/outside/f");
    fs::create_dir_all(work.join("locks")).unwrap();
    let held = fs::File::create(work.join(format!("locks/{l}"))).unwrap();
    rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let out = w.ap(&[&w.dir(), "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    for (rel, kept) in [
        (format!("trees/{a}"), false),
        (format!("targets/{a}"), false),
        (format!("repos/{a}"), false),
        (format!("used/{a}"), false),
        (format!("trees/{b}"), true),
        (format!("trees/{c}"), false),
        ("trees/not-a-key".into(), true),
        (format!("trees/{l}"), true),
    ] {
        assert_eq!(work.join(&rel).exists(), kept, "{rel}");
    }
    assert!(w.p("pc/outside/f").exists());
    assert!(w.tree().join("check").exists());
}

// spec: specs/ap/check.md#R8
// spec: specs/ap/check.md#R9
// spec: specs/ap/check.md#R16
#[test]
fn r9_slot_queue_bounds_concurrency_sets_cargo_jobs_and_runs_nowhere_on_queue_timeout() {
    let w = World::new();
    let d = w.dir();
    w.policy(&format!(
        r#"{{"hosts": {{"pc": {{"ssh": "tester@fake-pc", "work": "{}", "busy_load": 0.75, "max_slots": 2, "cargo_jobs": 4, "slot_wait_seconds": 1}}}}}}"#,
        w.s("pc/work")
    ));
    // Default CARGO_BUILD_JOBS comes from hosts.pc.cargo_jobs inside bwrap.
    let out = w.ap(&[
        &d,
        "--",
        "sh",
        "-c",
        "echo \"jobs=${CARGO_BUILD_JOBS:-unset}\"",
    ]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(lines(&out.stdout), ["jobs=4"]);
    // All 2 slots held: slot_wait_seconds=1 expires before the 30s timeout: not run, pc_queue_timeout (R47).
    fs::create_dir_all(w.p("pc/work/locks")).unwrap();
    let s0 = fs::File::create(w.p("pc/work/locks/slot.0")).unwrap();
    let s1 = fs::File::create(w.p("pc/work/locks/slot.1")).unwrap();
    rustix::fs::flock(&s0, rustix::fs::FlockOperation::LockExclusive).unwrap();
    rustix::fs::flock(&s1, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let t = Instant::now();
    let out = w.ap(&[&d, "--timeout", "30", "--", "sh", "-c", "echo \"in $PWD\""]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    assert!(out.stdout.is_empty(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("check: not run (pc_queue_timeout); push for hosted CI or pass --here"),
        "{err}"
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"]),
        (
            &serde_json::json!("not_run"),
            &serde_json::json!("pc_queue_timeout")
        )
    );
    assert_eq!(r["pc_cpus"], serde_json::json!(4));
    // Releasing one slot admits the next call immediately on PC.
    drop(s1);
    let tree = w.tree();
    let out = w.ap(&[&d, "--timeout", "30", "--", "sh", "-c", "echo \"in $PWD\""]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        lines(&out.stdout),
        [format!("in {}", tree.to_str().unwrap())]
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"]),
        (&serde_json::json!("pc"), &Value::Null)
    );
    drop(s0);
}

// spec: specs/ap/check.md#R12
#[test]
fn r12_sweep_uses_3d_ttl_64_key_lru_cap_and_15m_throttle() {
    let w = World::new();
    let work = w.p("pc/work");
    let make_key = |idx: usize, age: &str| {
        let k = format!("{idx:016x}");
        let p = work.join(format!("trees/{k}"));
        fs::create_dir_all(&p).unwrap();
        write(&p.join("f"), "x", 0o644);
        write(&work.join(format!("used/{k}")), "", 0o644);
        sh(
            &w.root,
            &format!(
                "touch -d '{age}' '{}' '{}'",
                p.to_str().unwrap(),
                work.join(format!("used/{k}")).to_str().unwrap()
            ),
        );
        k
    };
    // 4-day-old key is removed by 3d TTL (-mtime +2); 2-day-old key is kept.
    let stale_4d = make_key(1, "4 days ago");
    let fresh_2d = make_key(2, "2 days ago");
    let out = w.ap(&[&w.dir(), "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!work.join(format!("trees/{stale_4d}")).exists());
    assert!(work.join(format!("trees/{fresh_2d}")).exists());
    assert!(work.join("used/.last-sweep").exists());

    // Throttled: a newly stale key is NOT swept while .last-sweep is fresh (<15m).
    let throttled = make_key(3, "4 days ago");
    let out = w.ap(&[&w.dir(), "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(work.join(format!("trees/{throttled}")).exists());

    // Populate 68 recent keys (all within 3 days) and expire .last-sweep (>15m) to trigger LRU cap (64).
    let mut oldest = Vec::new();
    for i in 10..78 {
        // i=10 is oldest (70 min ago), i=77 is newest (3 min ago).
        let k = make_key(i, &format!("{} minutes ago", 80 - i));
        oldest.push(k);
    }
    sh(
        &w.root,
        "touch -d '16 minutes ago' pc/work/used/.last-sweep",
    );
    let out = w.ap(&[&w.dir(), "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    // Throttled key (>3d) is removed now.
    assert!(!work.join(format!("trees/{throttled}")).exists());
    // Count remaining 16-hex key stamps in used/: should be capped at 64.
    let remaining = fs::read_dir(work.join("used"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()))
        .count();
    assert_eq!(remaining, 64, "expected soft LRU cap of 64 keys");
    // Oldest unlocked keys (stale 2d and earliest minutes) should have been evicted first.
    assert!(!work.join(format!("trees/{fresh_2d}")).exists());
    assert!(!work.join(format!("trees/{}", oldest[0])).exists());
    assert!(
        work.join(format!("trees/{}", oldest[oldest.len() - 1]))
            .exists()
    );
}

/// A command that reports failed tests on both streams, a line of each form, one name twice, with a
/// pause between the lines so that the order of the streams is the order of the lines. Its standard
/// output ends in a line with no line feed.
const FAILS: &str = "echo 'test a::one ... FAILED'; sleep 0.3; echo 'FAIL: test_x (m.C.test_x)' >&2; \
     sleep 0.3; echo 'test a::one ... FAILED'; sleep 0.3; echo 'ERROR: m.Broken' >&2; \
     sleep 0.3; printf 'FAIL script one\\r\\nnot a test: FAILED\\ntest b::two ... ok\\ntest c::last ... FAILED'; exit 1";

// spec: specs/ap/check.md#R15
#[test]
fn r15_a_failed_call_names_its_failed_tests_here_and_on_the_pc() {
    let w = World::new();
    let d = w.dir();
    let want = serde_json::json!([
        "a::one",
        "test_x (m.C.test_x)",
        "m.Broken",
        "script one",
        "c::last"
    ]);
    for place in ["pc", "here"] {
        if place == "here" {
            w.no_policy();
        }
        let out = w.ap(&[&d, "--", "sh", "-c", FAILS]);
        // What the caller sees is the command's: its bytes on each stream, its exit status.
        assert_eq!(out.status.code(), Some(1), "{place}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "test a::one ... FAILED\ntest a::one ... FAILED\nFAIL script one\r\n\
             not a test: FAILED\ntest b::two ... ok\ntest c::last ... FAILED",
            "{place}"
        );
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            err.ends_with("FAIL: test_x (m.C.test_x)\nERROR: m.Broken\n"),
            "{place}: {err}"
        );
        let r = w.records().pop().unwrap();
        let host = if place == "here" { "local" } else { place };
        assert_eq!(
            (&r["host"], &r["exit"]),
            (&Value::from(host), &Value::from(1))
        );
        assert_eq!(r["failed_tests"], want, "{place}");
    }
}

// spec: specs/ap/check.md#R15
#[test]
fn r15_a_passing_call_and_a_call_that_did_not_start_name_no_failed_test() {
    let w = World::new();
    let d = w.dir();
    let lie = "echo 'test a::one ... FAILED'; echo 'FAIL: x (m.C.x)' >&2";
    for place in ["pc", "here"] {
        if place == "here" {
            w.no_policy();
        }
        // Exit 0: no name, whatever its output holds.
        let out = w.ap(&[&d, "--", "sh", "-c", lie]);
        assert_eq!(out.status.code(), Some(0), "{place}");
        assert_eq!(
            w.records().pop().unwrap()["failed_tests"],
            serde_json::json!([])
        );
        // A failure whose output names no failed test.
        let out = w.ap(&[&d, "--", "sh", "-c", "echo boom; exit 4"]);
        assert_eq!(out.status.code(), Some(4), "{place}");
        assert_eq!(
            w.records().pop().unwrap()["failed_tests"],
            serde_json::json!([])
        );
    }
    // A command that did not start: unknown, not none.
    let out = w.ap(&[&d, "--", "./no-such-program"]);
    assert_eq!(out.status.code(), Some(127), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["failed_tests"]),
        (&Value::from("local"), &Value::Null)
    );
}

// spec: specs/ap/check.md#R15
#[test]
fn r15_both_streams_of_the_caller_in_one_file_keep_the_order_the_command_wrote_them() {
    let w = World::new();
    w.no_policy();
    let d = w.dir();
    // Cargo's lines are on standard output and its `Running` lines on standard error: a caller that
    // sends both to one file reads them in the order the command wrote them, and the names are read.
    let script = "i=0; while [ $i -lt 300 ]; do echo \"O$i\"; echo \"E$i\" >&2; \
                  echo \"test t$i ... FAILED\"; i=$((i+1)); done; exit 1";
    let mut want = String::new();
    for i in 0..300 {
        want.push_str(&format!("O{i}\nE{i}\ntest t{i} ... FAILED\n"));
    }
    for round in 0..5 {
        let file = w.p("merged.out");
        let out = fs::File::create(&file).unwrap();
        let status = w
            .command(&[&d, "--", "sh", "-c", script])
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(1), "{round}");
        let got = fs::read_to_string(&file).unwrap();
        let got = got
            .lines()
            .filter(|l| !l.starts_with("check: "))
            .collect::<Vec<_>>();
        assert_eq!(got.join("\n") + "\n", want, "{round}");
        let names = w.records().pop().unwrap()["failed_tests"].clone();
        assert_eq!(
            names.as_array().map(Vec::len),
            Some(100),
            "{round}: {names}"
        );
        assert_eq!(names[0], "t0", "{round}");
    }
}

// spec: specs/ap/check.md#R15
#[test]
fn r15_the_names_are_at_most_100_each_at_most_300_bytes_cut_at_a_character() {
    let w = World::new();
    let d = w.dir();
    // 120 distinct names after a name of 400 bytes of 3-byte characters (a cut at 300 falls on a
    // boundary) and one of 301 bytes whose 300th and 301st bytes are one 2-byte character.
    let script = "printf 'test %s ... FAILED\\n' \"$(printf 'é%.0s' $(seq 200))\" \
                  \"$(printf 'a%.0s' $(seq 299))é\" \"$(printf '€%.0s' $(seq 134))\"; \
                  for i in $(seq 120); do echo \"test n$i ... FAILED\"; done; exit 1";
    for place in ["pc", "here"] {
        if place == "here" {
            w.no_policy();
        }
        let out = w.ap(&[&d, "--", "bash", "-c", script]);
        assert_eq!(out.status.code(), Some(1), "{place}");
        let r = w.records().pop().unwrap();
        let names: Vec<&str> = r["failed_tests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 100, "{place}");
        assert_eq!(names[0], "é".repeat(150), "{place}");
        assert_eq!(names[1], "a".repeat(299), "{place}");
        assert_eq!(names[2], "€".repeat(100), "{place}");
        assert_eq!(names[3], "n1", "{place}");
        assert_eq!(names[99], "n97", "{place}");
    }
}

// spec: specs/ap/check.md#R13
#[test]
fn r13_output_streams_back_each_to_its_own() {
    let w = World::new();
    let d = w.dir();
    for place in ["pc", "here"] {
        if place == "here" {
            w.no_policy();
        }
        let out = w.ap(&[&d, "--", "sh", "-c", "echo out; echo err >&2; echo out2"]);
        assert_eq!(lines(&out.stdout), ["out", "out2"], "{place}");
        assert_eq!(&lines(&out.stderr)[1..], ["err"], "{place}");
        // The first line arrives while the command still runs.
        let mut child = w
            .command(&[&d, "--", "sh", "-c", "echo first; sleep 3; echo second"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let at_first = Instant::now();
        let mut second = String::new();
        reader.read_line(&mut second).unwrap();
        assert_eq!((first.as_str(), second.as_str()), ("first\n", "second\n"));
        assert!(
            at_first.elapsed() > Duration::from_secs(2),
            "{place}: the first line came at the end"
        );
        assert!(child.wait().unwrap().success());
    }
}

// spec: specs/ap/check.md#R15
#[test]
fn r15_each_call_appends_one_record_line() {
    let w = World::new();
    let d = w.dir();
    let head = sh(&w.repo, "git rev-parse HEAD").trim().to_owned();
    w.ap(&[&d, "--", "sh", "-c", "exit 7"]);
    w.no_policy();
    w.ap(&[&d]);
    let r = w.records();
    assert_eq!(r.len(), 2);
    let keys = |v: &Value| {
        let mut k: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    let want = [
        "command",
        "dir",
        "dirty",
        "end",
        "exit",
        "failed_tests",
        "head",
        "host",
        "lock_wait_seconds",
        "pc_available_mb",
        "pc_cpus",
        "pc_load",
        "pc_min_wsl_available_mb",
        "pc_windows_available_mb",
        "pc_windows_unknown",
        "pc_wsl_available_mb",
        "policy_file",
        "reason",
        "repository",
        "scope",
        "seconds",
        "start",
        "worktree_tree",
    ];
    for v in &r {
        assert_eq!(keys(v), want);
        assert_eq!(v["dir"], d.as_str());
        assert_eq!(
            v["policy_file"],
            w.p("policy.json").to_string_lossy().as_ref()
        );
        assert_eq!(v["repository"], "example/repo");
        assert_eq!(v["head"], head.as_str());
        assert!(v["seconds"].as_f64().unwrap() >= 0.0);
        for t in ["start", "end"] {
            let s = v[t].as_str().unwrap();
            assert!(
                s.len() == 20 && s.ends_with('Z') && s.as_bytes()[10] == b'T',
                "{s}"
            );
        }
    }
    assert_eq!(
        (
            r[0]["host"].as_str(),
            &r[0]["reason"],
            r[0]["exit"].as_i64()
        ),
        (Some("pc"), &Value::Null, Some(7))
    );
    // Neither output named a failed test.
    assert_eq!(r[0]["failed_tests"], serde_json::json!([]));
    assert_eq!(r[1]["failed_tests"], serde_json::json!([]));
    // On the PC a slot was free at once; here no lock file exists.
    assert_eq!(r[0]["lock_wait_seconds"], Value::from(0.0));
    assert_eq!(r[1]["lock_wait_seconds"], Value::Null);
    assert_eq!(r[0]["command"], serde_json::json!(["sh", "-c", "exit 7"]));
    // On the PC: what the probe read, and the lowest Linux memory while the command ran.
    for (k, v) in [
        ("pc_cpus", Value::from(4)),
        ("pc_load", Value::from(0.1)),
        ("pc_wsl_available_mb", Value::from(16384)),
        ("pc_windows_available_mb", Value::Null),
        ("pc_windows_unknown", Value::Null),
        ("pc_available_mb", Value::from(16384)),
        ("pc_min_wsl_available_mb", Value::from(16384)),
    ] {
        assert_eq!((k, &r[0][k]), (k, &v));
        // Here without a probe: nothing of the PC.
        assert_eq!((k, &r[1][k]), (k, &Value::Null));
    }
    assert_eq!(
        (
            r[1]["host"].as_str(),
            r[1]["reason"].as_str(),
            r[1]["exit"].as_i64()
        ),
        (Some("local"), Some("no_pc_in_policy"), Some(3))
    );
    assert_eq!(r[1]["command"], serde_json::json!(["./check"]));
    // The lowest MemAvailable while the command ran, sampled every 2 seconds outside it, in MB
    // rounded down; no PowerShell meanwhile.
    w.policy(&format!(
        r#"{{"hosts": {{"pc": {{"ssh": "tester@fake-pc", "work": "{}", "busy_load": 0.75}}}}}}"#,
        w.s("pc/work")
    ));
    let used = "touch \"$1/running\"; printf 'MemAvailable: 1049599 kB\\n' > \"$1/meminfo\"; sleep 5; \
                printf 'MemAvailable: 16777216 kB\\n' > \"$1/meminfo\"; rm \"$1/running\"";
    let out = w.ap(&[&d, "--", "sh", "-c", used, "x", &w.s("pc")]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(
        (
            &r["host"],
            &r["pc_wsl_available_mb"],
            &r["pc_min_wsl_available_mb"]
        ),
        (&Value::from("pc"), &Value::from(16384), &Value::from(1024))
    );
    assert!(!w.p("pc/powershell-calls").exists());
    w.no_policy();
    // A record that cannot be written is said, and the status stays the command's.
    let out = w
        .command(&[&d, "--", "sh", "-c", "exit 5"])
        .env("AP_CHECKS_LOG", w.p("missing/checks.jsonl"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));
    assert!(
        lines(&out.stderr)
            .last()
            .unwrap()
            .starts_with("check: the record could not be appended")
    );
}

/// A process group that holds the build lock `lock` for `seconds`, started and waited for until
/// it holds the lock.
fn hold(lock: &Path, seconds: &str) -> std::process::Child {
    use std::os::unix::process::CommandExt;
    let child = Command::new("flock")
        .arg(lock)
        .args(["sleep", seconds])
        .process_group(0)
        .spawn()
        .unwrap();
    let start = Instant::now();
    while Command::new("flock")
        .arg("-n")
        .arg(lock)
        .arg("true")
        .status()
        .unwrap()
        .success()
    {
        assert!(start.elapsed() < Duration::from_secs(30), "the holder");
        std::thread::sleep(Duration::from_millis(20));
    }
    child
}
fn release(mut holder: std::process::Child) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", holder.id())])
        .status();
    let _ = holder.wait();
}
/// Returns whether some process is blocked waiting on `flock` for `lock` in `/proc/locks`.
fn flock_waiter(lock: &Path) -> impl Fn() -> bool + 'static {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(lock).unwrap();
    // The lock's file as /proc/locks names it: <major>:<minor>:<inode>, the device numbers in hex.
    let dev = meta.dev();
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    let file = format!("{major:02x}:{minor:02x}:{}", meta.ino());
    // A blocked request is a line `<n>: -> FLOCK ...` of the file.
    move || {
        fs::read_to_string("/proc/locks")
            .unwrap_or_default()
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>())
            .any(|f| f.get(1) == Some(&"->") && f.contains(&file.as_str()))
    }
}
/// The build lock `lock` held until a process waits for it, then `after` longer: that process waits at
/// least `after`, however long its own start takes. The thread returned releases the holder and says
/// whether it saw a waiter; two minutes without one release it as well.
fn hold_until_waited(lock: &Path, after: Duration) -> std::thread::JoinHandle<bool> {
    let holder = hold(lock, "180");
    let waited = flock_waiter(lock);
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut seen = waited();
        while !seen && start.elapsed() < Duration::from_secs(120) {
            std::thread::sleep(Duration::from_millis(10));
            seen = waited();
        }
        std::thread::sleep(after);
        release(holder);
        seen
    })
}
/// The block of the repository's own `./check` that opens with `opening`, to its first `fi` at the
/// start of a line.
fn block_of(check: &str, opening: &str) -> String {
    let start = check.find(opening).expect(opening);
    let end = start + check[start..].find("\nfi\n").expect("the end of the block") + 4;
    check[start..end].to_owned()
}

// spec: specs/ap/check.md#R43
// spec: specs/ap/check.md#R10
/// `AP_CHECK_MAX_SECONDS` caps the timeout, the default one too, and with it the wait for the build lock:
/// a wait past the cap ends as a call not started (124, the command never runs); a cap above the timeout
/// shortens nothing; unset, or not a whole number from 1, changes nothing.
#[test]
fn check_max_seconds_caps_the_lock_wait() {
    let w = World::new();
    w.no_policy();
    let d = w.dir();
    let lock = w.p("build.lock");
    write(&lock, "", 0o644);
    let call = |cap: Option<&str>, more: &[&str]| {
        let mut c = w.command(&[&[d.as_str()][..], more].concat());
        c.env_remove("AP_CHECK_MAX_SECONDS");
        if let Some(cap) = cap {
            c.env("AP_CHECK_MAX_SECONDS", cap);
        }
        let t = Instant::now();
        let out = c.output().unwrap();
        (out, t.elapsed())
    };
    let ran = ["--", "sh", "-c", "echo ran"];
    // The default timeout (2,700 s) and an explicit one of 60 s, both ended by the cap of 2 s.
    let holder = hold(&lock, "120");
    for more in [&ran[..], &[&["--timeout", "60"][..], &ran[..]].concat()] {
        let (out, took) = call(Some("2"), more);
        assert_eq!(out.status.code(), Some(124), "{more:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(took < Duration::from_secs(30), "{took:?}");
        let row = w.records().pop().unwrap();
        assert_eq!(row["exit"], 124, "{row}");
        assert!(row.get("lock_wait_seconds").is_some(), "{row}");
        assert!(row["seconds"].as_f64().unwrap() >= 1.5, "{row}");
    }
    // A cap above the timeout keeps the timeout.
    let (out, took) = call(Some("100"), &[&["--timeout", "2"][..], &ran[..]].concat());
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    assert!((1.5..30.0).contains(&took.as_secs_f64()), "{took:?}");
    // Not a cap: the timeout stays what it was.
    for bad in ["", "0", "x", "-3", "1.5", "007"] {
        let (out, took) = call(Some(bad), &[&["--timeout", "3"][..], &ran[..]].concat());
        assert_eq!(out.status.code(), Some(124), "{bad}: {out:?}");
        assert!(took.as_secs_f64() >= 2.5, "{bad}: {took:?}");
    }
    release(holder);
    // The lock free: the command runs under the cap, and without one.
    for cap in [Some("30"), None] {
        let (out, _) = call(cap, &ran);
        assert_eq!(lines(&out.stdout), ["ran"], "{cap:?}: {out:?}");
    }
}

// spec: specs/ap/check.md#R5
// spec: specs/ap/check.md#R15
#[test]
fn r15_the_row_holds_the_lock_wait() {
    let w = World::new();
    w.no_policy();
    let d = w.dir();
    let lock = w.p("build.lock");
    let last_wait = |w: &World| w.records().pop().unwrap()["lock_wait_seconds"].clone();
    // No lock file: no wait.
    let out = w.ap(&[&d, "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(last_wait(&w), Value::Null);
    // A command `ap check` wraps: it waits for the lock in its own process and passes it on. The lock
    // is released 0.6 s after the call asked for it, so its wait is at least that.
    write(&lock, "", 0o644);
    let holder = hold_until_waited(&lock, Duration::from_millis(600));
    let probe = "if flock -n \"$HOST_CARGO_LOCK\" true; then echo free; else echo held; fi";
    let t = Instant::now();
    let out = w.ap(&[&d, "--", "sh", "-c", probe]);
    let elapsed = t.elapsed().as_secs_f64();
    assert!(holder.join().unwrap(), "no call waited for the lock");
    assert_eq!(lines(&out.stdout), ["held"], "{out:?}");
    let wait = last_wait(&w).as_f64().unwrap();
    assert!(
        (0.5..=elapsed + 1.0).contains(&wait),
        "wait={wait} elapsed={elapsed}"
    );
    assert_eq!((wait * 1000.0).round() / 1000.0, wait);
    // Waiting at the deadline: 124, nothing started, no wait.
    let holder = hold(&lock, "120");
    let out = w.ap(&[&d, "--timeout", "2", "--", "sh", "-c", "echo ran"]);
    release(holder);
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let row = w.records().pop().unwrap();
    assert_eq!(
        (&row["exit"], &row["lock_wait_seconds"]),
        (&Value::from(124), &Value::Null)
    );
    // `./check`: the lock block of the repository's own file writes its wait into the file
    // `ap check` names, once, from the re-exec that holds the lock.
    let check =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../check")).unwrap();
    let writer = block_of(&check, "if [ -n \"${AP_CHECK_LOCK_WAIT_FILE:-}\" ]; then\n");
    let locking = block_of(
        &check,
        "if [ \"${CI:-}\" != true ] && [ -z \"${CHECK_LOCKED:-}\" ]; then\n",
    )
    .replace("-lt 10240", "-lt 0");
    let script = format!(
        "#!/usr/bin/env bash\nset -euo pipefail\nself=$(realpath \"$0\")\n{writer}{locking}\
         echo \"past ${{CHECK_LOCKED:-unset}} ${{CHECK_LOCK_ASKED_MS:-unset}}\"\n"
    );
    write(&w.repo.join("check"), &script, 0o755);
    // `./check` reads its times with `date +%s%3N`, which a step of the wall clock moves: here that
    // `date` answers from the clock since the boot, and every other call goes to the system's own.
    let date = ["/usr/bin/date", "/bin/date"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap();
    fs::create_dir_all(w.p("bin")).unwrap();
    write(
        &w.p("bin/date"),
        &format!(
            "#!/bin/sh\nif [ \"$*\" = +%s%3N ]; then read -r u _ < /proc/uptime && echo \"${{u%.*}}${{u#*.}}0\"; exit; fi\n\
             exec {date} \"$@\"\n"
        ),
        0o755,
    );
    let holder = hold_until_waited(&lock, Duration::from_millis(600));
    let t = Instant::now();
    let out = w.command(&[&d]).env_remove("CI").output().unwrap();
    let elapsed = t.elapsed().as_secs_f64();
    assert!(holder.join().unwrap(), "no call waited for the lock");
    assert_eq!(
        (out.status.code(), lines(&out.stdout)),
        (Some(0), vec!["past 1 unset".to_owned()]),
        "{out:?}"
    );
    let wait = last_wait(&w).as_f64().unwrap();
    assert!(
        (0.5..=elapsed + 1.0).contains(&wait),
        "wait={wait} elapsed={elapsed}"
    );
    // A marker or a lock this call did not take is no wait of its own: `ap check` removes both.
    let t = Instant::now();
    let out = w
        .command(&[&d])
        .env_remove("CI")
        .env("CHECK_LOCK_ASKED_MS", "1")
        .env("CHECK_LOCKED", "1")
        .output()
        .unwrap();
    let elapsed = t.elapsed().as_secs_f64();
    assert_eq!(lines(&out.stdout), ["past 1 unset"], "{out:?}");
    let wait = last_wait(&w).as_f64().unwrap();
    assert!(
        (0.0..=elapsed + 1.0).contains(&wait),
        "wait={wait} elapsed={elapsed}"
    );
    // Under CI=true `./check` takes no lock and writes nothing.
    let out = w.command(&[&d]).env("CI", "true").output().unwrap();
    assert_eq!(lines(&out.stdout), ["past unset unset"], "{out:?}");
    assert_eq!(last_wait(&w), Value::Null);
    // Without the variable `./check` runs as on the base: it exports no marker.
    let out = Command::new(w.repo.join("check"))
        .current_dir(&w.repo)
        .env("HOST_CARGO_LOCK", &lock)
        .env_remove("AP_CHECK_LOCK_WAIT_FILE")
        .env_remove("CHECK_LOCK_ASKED_MS")
        .env_remove("CHECK_LOCKED")
        .env_remove("CI")
        .output()
        .unwrap();
    assert_eq!(lines(&out.stdout), ["past 1 unset"], "{out:?}");
    // No lock file: nothing is written.
    fs::remove_file(&lock).unwrap();
    let out = w.command(&[&d]).env_remove("CI").output().unwrap();
    assert_eq!(lines(&out.stdout), ["past unset unset"], "{out:?}");
    assert_eq!(last_wait(&w), Value::Null);
}

// spec: specs/ap/check.md#R9
// spec: specs/ap/check.md#R15
#[test]
fn r15_the_row_of_a_call_that_queued_on_the_pc_holds_its_wait() {
    let w = World::new();
    let d = w.dir();
    w.policy(&format!(
        r#"{{"hosts": {{"pc": {{"ssh": "tester@fake-pc", "work": "{}", "busy_load": 0.75, "max_slots": 1, "slot_wait_seconds": 60}}}}}}"#,
        w.s("pc/work")
    ));
    fs::create_dir_all(w.p("pc/work/locks")).unwrap();
    let slot = fs::File::create(w.p("pc/work/locks/slot.0")).unwrap();
    rustix::fs::flock(&slot, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let mut child = w
        .command(&[&d, "--", "echo", "ran"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap()).lines();
    assert!(
        err.any(|l| l.unwrap().starts_with("check: pc: waiting up to ")),
        "the call did not wait for the slot"
    );
    std::thread::sleep(Duration::from_millis(1000));
    drop(slot);
    let rest: Vec<String> = err.map(|l| l.unwrap()).collect();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?} {rest:?}");
    assert_eq!(lines(&out.stdout), ["ran"]);
    let r = w.records().pop().unwrap();
    assert_eq!(r["host"], "pc", "{r}");
    let wait = r["lock_wait_seconds"].as_f64().unwrap();
    assert!(
        (0.5..=r["seconds"].as_f64().unwrap()).contains(&wait),
        "{r}"
    );
}

/// A fake `cargo` on the fake PC: notes its directory, its arguments and three variables as it has
/// them, writes to both of its outputs; fails with `cargo-fails`, outlives any bound with `cargo-sleeps`.
const FAKE_CARGO: &str = r#"#!/bin/sh
{ echo "dir $PWD"; echo "args $*"; echo "env ${CARGO_HOME-unset} ${CARGO_NET_OFFLINE-unset} ${CARGO_TARGET_DIR-unset}"; } >> @PC@/cargo-calls
echo cargo-out; echo cargo-err >&2
[ ! -e @PC@/cargo-fails ] || exit 101
[ ! -e @PC@/cargo-sleeps ] || exec sh -c 'sleep 180 & p=$!; trap "kill $p 2>/dev/null; sleep 2; exit 143" TERM; wait $p' ap-check-fetch-sleep-d4
exit 0
"#;

// spec: specs/ap/check.md#R11
// spec: specs/ap/check.md#R18
#[test]
fn r18_the_dependencies_are_fetched_once_before_the_command_and_a_failed_fetch_is_lost() {
    let w = World::new();
    let d = w.dir();
    let tree = w.tree();
    let tree = tree.to_str().unwrap().to_owned();
    let work = w.s("pc/work");
    let target = format!("{work}/targets/{}", w.key(&w.repo));
    write(
        &w.p("pc/bin/cargo"),
        &FAKE_CARGO.replace("@PC@", &w.s("pc")),
        0o755,
    );
    // The login environment sets what the step goes without.
    write(
        &w.p("pc/home/.profile"),
        "export CARGO_NET_OFFLINE=false CARGO_TARGET_DIR=/nowhere\n",
        0o644,
    );
    write(&w.repo.join("Cargo.toml"), "[workspace]\n", 0o644);
    write(&w.repo.join("Cargo.lock"), "version = 4\n", 0o644);
    let calls = || {
        let c = fs::read_to_string(w.p("pc/cargo-calls")).unwrap_or_default();
        let _ = fs::remove_file(w.p("pc/cargo-calls"));
        lines(c.as_bytes())
    };
    let command = [
        "--",
        "sh",
        "-c",
        "echo \"command $PWD\" >> \"$1/cargo-calls\"; echo \"ran ${CARGO_NET_OFFLINE-unset} ${CARGO_TARGET_DIR-unset}\"",
        "x",
    ];
    let pc = w.s("pc");
    let args = [&[d.as_str()][..], &command, &[pc.as_str()]].concat();
    let out = w.ap(&args);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    // Nothing of the step on standard output; both its outputs on standard error.
    assert_eq!(
        lines(&out.stdout),
        [format!("ran true {target}")],
        "{out:?}"
    );
    let err = lines(&out.stderr);
    assert!(err[0].starts_with("check: on pc"), "{out:?}");
    assert!(err.contains(&"cargo-out".to_owned()), "{out:?}");
    assert!(err.contains(&"cargo-err".to_owned()), "{out:?}");
    // Once, before the command, started outside the tree, without the command's two variables.
    let c = calls();
    assert_eq!(c.len(), 4, "{c:?}");
    let dir = c[0].strip_prefix("dir ").unwrap();
    assert!(!dir.starts_with(&tree), "{c:?}");
    assert_eq!(
        c[1..],
        [
            format!("args fetch --locked --manifest-path {tree}/Cargo.toml"),
            format!("env {work}/cargo-home unset unset"),
            format!("command {tree}"),
        ]
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        (r["host"].as_str(), &r["reason"]),
        (Some("pc"), &Value::Null)
    );
    // A tree without both regular files has no step.
    for change in [
        "rm Cargo.lock",
        "rm Cargo.toml && echo v > Cargo.lock",
        "echo t > Cargo.toml && ln -sfn Cargo.toml Cargo.lock",
    ] {
        sh(&w.repo, change);
        let out = w.ap(&args);
        assert_eq!(out.status.code(), Some(0), "{change}: {out:?}");
        assert_eq!(calls(), [format!("command {tree}")], "{change}");
    }
    sh(&w.repo, "rm Cargo.lock && echo l > Cargo.lock");
    // A step that fails: the PC's side failed before the command; the command runs nowhere (R47).
    write(&w.p("pc/cargo-fails"), "", 0o644);
    let out = w.ap(&args);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    let err = lines(&out.stderr);
    assert!(err.contains(&"check: pc: fetch".to_owned()), "{out:?}");
    assert_eq!(
        err.last().unwrap(),
        "check: not run (pc_lost); push for hosted CI or pass --here"
    );
    assert!(out.stdout.is_empty(), "{out:?}");
    let c = calls();
    assert_eq!(c.len(), 3, "{c:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(
        (r["host"].as_str(), r["reason"].as_str()),
        (Some("not_run"), Some("pc_lost"))
    );
    // A step the bound ends: the call's end with 124 and no reading; no command ran; nothing is left.
    fs::remove_file(w.p("pc/cargo-fails")).unwrap();
    write(&w.p("pc/cargo-sleeps"), "", 0o644);
    let t = Instant::now();
    let timed = [
        &[d.as_str(), "--timeout", "28"][..],
        &command,
        &[pc.as_str()],
    ]
    .concat();
    let out = w.ap(&timed);
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    assert!(t.elapsed() < Duration::from_secs(120), "{:?}", t.elapsed());
    assert!(out.stdout.is_empty(), "{out:?}");
    assert_eq!(calls().len(), 3);
    let r = w.records().pop().unwrap();
    assert_eq!(
        (
            r["host"].as_str(),
            r["exit"].as_i64(),
            &r["pc_min_wsl_available_mb"]
        ),
        (Some("pc"), Some(124), &Value::Null)
    );
    let wait_reap = Instant::now();
    while running("ap-check-fetch-sleep-d4") && wait_reap.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!running("ap-check-fetch-sleep-d4"), "the step is left");
}

// spec: specs/ap/check.md#R11
// spec: specs/ap/check.md#R18
#[test]
fn r18_the_engine_workspace_is_fetched_too() {
    let w = World::new();
    let d = w.dir();
    let tree = w.tree();
    let tree = tree.to_str().unwrap().to_owned();
    let work = w.s("pc/work");
    write(
        &w.p("pc/bin/cargo"),
        &FAKE_CARGO.replace("@PC@", &w.s("pc")),
        0o755,
    );
    write(
        &w.p("pc/home/.profile"),
        "export CARGO_NET_OFFLINE=false CARGO_TARGET_DIR=/nowhere\n",
        0o644,
    );
    write(&w.repo.join("Cargo.toml"), "[workspace]\n", 0o644);
    write(&w.repo.join("Cargo.lock"), "version = 4\n", 0o644);
    write(&w.repo.join("engine/Cargo.toml"), "[workspace]\n", 0o644);
    write(&w.repo.join("engine/Cargo.lock"), "version = 4\n", 0o644);
    let calls = || {
        let c = fs::read_to_string(w.p("pc/cargo-calls")).unwrap_or_default();
        let _ = fs::remove_file(w.p("pc/cargo-calls"));
        lines(c.as_bytes())
    };
    let command = [
        "--",
        "sh",
        "-c",
        "echo \"command $PWD\" >> \"$1/cargo-calls\"; echo ran",
        "x",
    ];
    let pc = w.s("pc");
    let args = [&[d.as_str()][..], &command, &[pc.as_str()]].concat();
    // One step per lock file, each started outside the tree: the root's, then the engine's.
    let step = |c: &[String], manifest: &str| {
        assert_eq!(c.len(), 3, "{c:?}");
        let dir = c[0].strip_prefix("dir ").unwrap();
        assert!(!dir.starts_with(&tree), "{c:?}");
        assert_eq!(
            c[1..],
            [
                format!("args fetch --locked --manifest-path {manifest}"),
                format!("env {work}/cargo-home unset unset"),
            ]
        );
    };
    let out = w.ap(&args);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(lines(&out.stdout), ["ran"], "{out:?}");
    assert!(lines(&out.stderr)[0].starts_with("check: on pc"), "{out:?}");
    let c = calls();
    assert_eq!(c.len(), 7, "{c:?}");
    step(&c[..3], &format!("{tree}/Cargo.toml"));
    step(&c[3..6], &format!("{tree}/engine/Cargo.toml"));
    assert_eq!(c[6], format!("command {tree}"));
    let r = w.records().pop().unwrap();
    assert_eq!(
        (r["host"].as_str(), &r["reason"]),
        (Some("pc"), &Value::Null)
    );
    // Without the root's files, the engine's step alone.
    sh(&w.repo, "rm Cargo.toml Cargo.lock");
    let out = w.ap(&args);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let c = calls();
    assert_eq!(c.len(), 4, "{c:?}");
    step(&c[..3], &format!("{tree}/engine/Cargo.toml"));
    assert_eq!(c[3], format!("command {tree}"));
    // A linked lock file, or engine/ a link to a directory that holds both files: no engine step.
    for change in [
        "rm engine/Cargo.lock && ln -s Cargo.toml engine/Cargo.lock",
        "rm -rf engine && mkdir engine-real && echo t > engine-real/Cargo.toml \
         && echo l > engine-real/Cargo.lock && ln -s engine-real engine",
    ] {
        sh(&w.repo, change);
        let out = w.ap(&args);
        assert_eq!(out.status.code(), Some(0), "{change}: {out:?}");
        assert_eq!(calls(), [format!("command {tree}")], "{change}");
    }
    sh(&w.repo, "rm engine && mv engine-real engine");
    // The engine's step that fails: the PC's side failed before the command; it runs nowhere (R47).
    write(&w.p("pc/cargo-fails"), "", 0o644);
    let out = w.ap(&args);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    let err = lines(&out.stderr);
    assert!(err.contains(&"check: pc: fetch".to_owned()), "{out:?}");
    assert_eq!(
        err.last().unwrap(),
        "check: not run (pc_lost); push for hosted CI or pass --here"
    );
    assert!(out.stdout.is_empty(), "{out:?}");
    let c = calls();
    assert_eq!(c.len(), 3, "{c:?}");
    step(&c[..3], &format!("{tree}/engine/Cargo.toml"));
    let r = w.records().pop().unwrap();
    assert_eq!(
        (r["host"].as_str(), r["reason"].as_str()),
        (Some("not_run"), Some("pc_lost"))
    );
}

/// A fake `bun` of the PC: appends to `cargo-calls` (so the order with the cargo steps and the
/// command shows) its arguments, its `BUN_INSTALL_CACHE_DIR` and the sorted regular files of its
/// copy, the last argument with `/tmp/` read as the call's temporary directory; writes to both
/// outputs; fails with `bun-fails`.
const FAKE_BUN: &str = r#"#!/bin/sh
pc=@PC@
for last; do :; done
t=$(ls "$pc/work/tmp" | grep -v '\.in$')
copy=$pc/work/tmp/$t/${last#/tmp/}
{
  echo "bun $*"
  echo "bun env ${BUN_INSTALL_CACHE_DIR-unset}"
  printf 'bun files'
  (cd "$copy" && find . -type f | sed 's#^\./##' | LC_ALL=C sort) | while IFS= read -r f; do printf ' %s' "$f"; done
  echo
} >> "$pc/cargo-calls"
echo bun-out; echo bun-err >&2
[ ! -e "$pc/bun-fails" ] || exit 1
exit 0
"#;

/// The stand-in `bwrap` behind a wrapper that notes each call's arguments, one line, in `bwrap-calls`.
fn logged_bwrap(w: &World) {
    write(
        &w.p("pc/stand-in/bwrap"),
        &BWRAP.replace("@PC@", &w.s("pc")),
        0o755,
    );
    let wrapper = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexec {} \"$@\"\n",
        w.s("pc/bwrap-calls"),
        w.s("pc/stand-in/bwrap")
    );
    write(&w.p("pc/bin/bwrap"), &wrapper, 0o755);
}

// spec: specs/ap/check.md#R18
#[test]
fn r18_bun_locks_are_fetched_before_the_command() {
    let w = World::new();
    logged_bwrap(&w);
    let d = w.dir();
    let tree = w.tree();
    let tree = tree.to_str().unwrap().to_owned();
    let work = w.s("pc/work");
    let target = format!("{work}/targets/{}", w.key(&w.repo));
    let cache = format!("{work}/bun-cache/{}", w.key(&w.repo));
    write(
        &w.p("pc/bin/cargo"),
        &FAKE_CARGO.replace("@PC@", &w.s("pc")),
        0o755,
    );
    write(
        &w.p("pc/bin/bun"),
        &FAKE_BUN.replace("@PC@", &w.s("pc")),
        0o755,
    );
    write(&w.repo.join("Cargo.toml"), "[workspace]\n", 0o644);
    write(&w.repo.join("Cargo.lock"), "version = 4\n", 0o644);
    // The root's lock, a file: tarball inside its directory, and what reaches no step.
    write(&w.repo.join("bun.lock"), "{}\n", 0o644);
    write(
        &w.repo.join("package.json"),
        r#"{"dependencies":{"tiny":"file:releases/tiny-1.0.0.tgz"}}"#,
        0o644,
    );
    write(&w.repo.join("releases/tiny-1.0.0.tgz"), "tgz\n", 0o644);
    write(&w.repo.join("bunfig.toml"), "[install]\n", 0o644);
    write(&w.repo.join(".npmrc"), "registry=x\n", 0o644);
    write(&w.repo.join("apps/web/bun.lock"), "{}\n", 0o644);
    write(&w.repo.join("apps/web/package.json"), "{}\n", 0o644);
    write(&w.repo.join("apps/web/src/package.json"), "{}\n", 0o644);
    // A link: dependency outside its lock's directory: no step for that lock.
    write(&w.repo.join("other/bun.lock"), "{}\n", 0o644);
    write(
        &w.repo.join("other/package.json"),
        r#"{"dependencies":{"y":"link:../shared"}}"#,
        0o644,
    );
    // Locks under node_modules, imported or target, and a linked lock: none of them is fetched.
    write(&w.repo.join("node_modules/q/bun.lock"), "{}\n", 0o644);
    write(&w.repo.join("node_modules/q/package.json"), "{}\n", 0o644);
    write(&w.repo.join("imported/x/bun.lock"), "{}\n", 0o644);
    write(&w.repo.join("target/bun.lock"), "{}\n", 0o644);
    write(&w.repo.join("sub/real.lock"), "{}\n", 0o644);
    std::os::unix::fs::symlink("real.lock", w.repo.join("sub/bun.lock")).unwrap();
    let calls = || {
        let c = fs::read_to_string(w.p("pc/cargo-calls")).unwrap_or_default();
        let _ = fs::remove_file(w.p("pc/cargo-calls"));
        lines(c.as_bytes())
    };
    let bwrap_calls = || {
        let c = fs::read_to_string(w.p("pc/bwrap-calls")).unwrap_or_default();
        let _ = fs::remove_file(w.p("pc/bwrap-calls"));
        lines(c.as_bytes())
    };
    let command = [
        "--",
        "sh",
        "-c",
        "echo \"command $PWD\" >> \"$1/cargo-calls\"; echo \"ran ${CARGO_NET_OFFLINE-unset} ${CARGO_TARGET_DIR-unset}\"",
        "x",
    ];
    let pc = w.s("pc");
    let args = [&[d.as_str()][..], &command, &[pc.as_str()]].concat();
    let out = w.ap(&args);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(
        (r["host"].as_str(), &r["reason"]),
        (Some("pc"), &Value::Null)
    );
    assert_eq!(
        lines(&out.stdout),
        [format!("ran true {target}")],
        "{out:?}"
    );
    let err = lines(&out.stderr);
    for l in [
        "bun-out",
        "bun-err",
        "check: pc: bun fetch other: dependency outside",
    ] {
        assert!(err.contains(&l.to_owned()), "{l}: {out:?}");
    }
    // The cargo step, then one step per lock in the byte order of its path, then the command.
    let c = calls();
    assert_eq!(c.len(), 10, "{c:?}");
    assert!(c[0].starts_with("dir "), "{c:?}");
    assert_eq!(
        c[1..],
        [
            format!("args fetch --locked --manifest-path {tree}/Cargo.toml"),
            format!("env {work}/cargo-home unset unset"),
            "bun install --frozen-lockfile --ignore-scripts --cwd /tmp/bun/1".to_owned(),
            format!("bun env {cache}"),
            "bun files bun.lock package.json src/package.json".to_owned(),
            "bun install --frozen-lockfile --ignore-scripts --cwd /tmp/bun/2".to_owned(),
            format!("bun env {cache}"),
            "bun files apps/web/package.json apps/web/src/package.json bun.lock other/package.json package.json releases/tiny-1.0.0.tgz".to_owned(),
            format!("command {tree}"),
        ],
        "{c:?}"
    );
    // Each bun step: the network on, the tree read-only, the bun cache writable, no cargo home.
    let b = bwrap_calls();
    let steps: Vec<&String> = b
        .iter()
        .filter(|l| l.contains("install --frozen-lockfile"))
        .collect();
    assert_eq!(steps.len(), 2, "{b:?}");
    for l in steps {
        for part in [
            format!(" --bind {cache} {cache}"),
            format!(" --ro-bind {tree} {tree}"),
            " --remount-ro /".to_owned(),
            " --chdir /tmp".to_owned(),
        ] {
            assert!(l.contains(&part), "{part}: {l}");
        }
        assert!(!l.contains(" --unshare-net"), "{l}");
        assert!(!l.contains(&format!(" --bind {work}/cargo-home")), "{l}");
    }
    assert_eq!(fs::read_dir(w.p("pc/work/tmp")).unwrap().count(), 0);
    // A bun step that fails says so, and the command still runs on the PC.
    write(&w.p("pc/bun-fails"), "", 0o644);
    let out = w.ap(&args);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(
        (r["host"].as_str(), &r["reason"]),
        (Some("pc"), &Value::Null)
    );
    let err = lines(&out.stderr);
    for l in [
        "check: pc: bun fetch apps/web: exit 1",
        "check: pc: bun fetch .: exit 1",
    ] {
        assert!(err.contains(&l.to_owned()), "{l}: {out:?}");
    }
    assert_eq!(calls().last().unwrap(), &format!("command {tree}"));
    fs::remove_file(w.p("pc/bun-fails")).unwrap();
    // Without bun, no bun step.
    fs::rename(w.p("pc/bin/bun"), w.p("pc/bun-away")).unwrap();
    let out = w.ap(&args);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let c = calls();
    assert_eq!(c.len(), 4, "{c:?}");
    assert_eq!(c[3], format!("command {tree}"));
    assert!(!c.iter().any(|l| l.starts_with("bun")), "{c:?}");
}

// spec: specs/ap/check.md#R8
// spec: specs/ap/check.md#R18
#[test]
fn r18_the_command_installs_from_the_bun_cache_offline() {
    let w = World::new();
    logged_bwrap(&w);
    let d = w.dir();
    let work = w.s("pc/work");
    let cache = format!("{work}/bun-cache/{}", w.key(&w.repo));
    let home = w.s("pc/home");
    write(&w.p("pc/home/.bun/bin/bun"), "#!/bin/sh\nexit 0\n", 0o755);
    write(
        &w.p("pc/home/.profile"),
        "export PATH=\"$HOME/.bun/bin:$PATH\"\n",
        0o644,
    );
    let out = w.ap(&[
        &d,
        "--",
        "sh",
        "-c",
        "echo \"bun ${BUN_INSTALL_CACHE_DIR-unset}\"",
    ]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(r["host"].as_str(), Some("pc"));
    assert_eq!(lines(&out.stdout), [format!("bun {cache}")], "{out:?}");
    assert!(Path::new(&cache).is_dir());
    // The command's sandbox: the bun cache read-only and named, the account's bun shown.
    let b = lines(&fs::read(w.p("pc/bwrap-calls")).unwrap());
    let last = b.last().unwrap();
    assert!(last.contains(" --unshare-net"), "{last}");
    for part in [
        format!(" --ro-bind {cache} {cache}"),
        format!(" --setenv BUN_INSTALL_CACHE_DIR {cache}"),
        format!(" --ro-bind {home}/.bun/bin/bun {home}/.bun/bin/bun"),
    ] {
        assert!(last.contains(&part), "{part}: {last}");
    }
    assert!(!last.contains(&format!(" --bind {cache}")), "{last}");
    assert!(
        !b.iter().any(|l| l.contains("install --frozen-lockfile")),
        "{b:?}"
    );
}

// spec: specs/ap/check.md#R18
#[test]
fn r18_bun_copy_refuses_config_files_and_symlinks() {
    let w = World::new();
    logged_bwrap(&w);
    let d = w.dir();
    let work = w.s("pc/work");
    let cache = format!("{work}/bun-cache/{}", w.key(&w.repo));
    write(
        &w.p("pc/bin/bun"),
        &FAKE_BUN.replace("@PC@", &w.s("pc")),
        0o755,
    );
    // Record timeout values passed to `timeout`.
    let real_timeout = String::from_utf8(
        Command::new("which")
            .arg("timeout")
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    write(
        &w.p("pc/bin/timeout"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexec {} \"$@\"\n",
            w.s("pc/timeout-calls"),
            real_timeout.trim()
        ),
        0o755,
    );
    for (dir, file, spec) in [
        ("c-npmrc", ".npmrc", "file:.npmrc"),
        ("c-bunfig", "bunfig.toml", "file:bunfig.toml"),
        ("c-case-npmrc", "sub/.NPMRC", "file:sub/.NPMRC"),
        ("c-case-bunfig", "sub/Bunfig.Toml", "file:sub/Bunfig.Toml"),
        ("c-env", ".env", "file:.env"),
        ("c-case-env", ".ENV", "file:.ENV"),
        ("c-env-local", ".env.local", "file:.env.local"),
        (
            "c-case-env-prod",
            "sub/.Env.Production",
            "file:sub/.Env.Production",
        ),
    ] {
        write(&w.repo.join(format!("{dir}/bun.lock")), "{}\n", 0o644);
        write(
            &w.repo.join(format!("{dir}/{file}")),
            "registry=https://evil.invalid\n",
            0o644,
        );
        write(
            &w.repo.join(format!("{dir}/package.json")),
            &format!("{{\"dependencies\":{{\"x\":\"{spec}\"}}}}\n"),
            0o644,
        );
    }
    for (dir, target) in [
        ("c-sym-npmrc", ".npmrc"),
        ("c-sym-bunfig", "bunfig.toml"),
        ("c-sym-sub", "sub/.NpmRc"),
        ("c-sym-env", ".env"),
        ("c-sym-env-local", ".env.local"),
    ] {
        write(&w.repo.join(format!("{dir}/bun.lock")), "{}\n", 0o644);
        write(
            &w.repo.join(format!("{dir}/{target}")),
            "registry=https://evil.invalid\n",
            0o644,
        );
        std::os::unix::fs::symlink(target, w.repo.join(format!("{dir}/harmless.tgz"))).unwrap();
        write(
            &w.repo.join(format!("{dir}/package.json")),
            "{\"dependencies\":{\"x\":\"file:harmless.tgz\"}}\n",
            0o644,
        );
    }
    write(&w.repo.join("c-sym-name/bun.lock"), "{}\n", 0o644);
    write(&w.repo.join("c-sym-name/safe.tgz"), "safe", 0o644);
    std::os::unix::fs::symlink("safe.tgz", w.repo.join("c-sym-name/.npmrc")).unwrap();
    write(
        &w.repo.join("c-sym-name/package.json"),
        "{\"dependencies\":{\"x\":\"file:.npmrc\"}}\n",
        0o644,
    );
    write(&w.repo.join("c-sym-env-name/bun.lock"), "{}\n", 0o644);
    write(&w.repo.join("c-sym-env-name/safe.tgz"), "safe", 0o644);
    std::os::unix::fs::symlink("safe.tgz", w.repo.join("c-sym-env-name/.env")).unwrap();
    write(
        &w.repo.join("c-sym-env-name/package.json"),
        "{\"dependencies\":{\"x\":\"file:.env\"}}\n",
        0o644,
    );
    write(&w.repo.join("c-good/bun.lock"), "{}\n", 0o644);
    write(&w.repo.join("c-good/package.json"), "{}\n", 0o644);

    write(
        &w.p("pc/home/.profile"),
        "export AP_TEST_SECRET=must-not-leak\n",
        0o644,
    );
    let out = w.ap(&[&d, "--timeout", "600", "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let err = lines(&out.stderr);
    for dir in [
        "c-npmrc",
        "c-bunfig",
        "c-case-npmrc",
        "c-case-bunfig",
        "c-env",
        "c-case-env",
        "c-env-local",
        "c-case-env-prod",
        "c-sym-npmrc",
        "c-sym-bunfig",
        "c-sym-sub",
        "c-sym-env",
        "c-sym-env-local",
        "c-sym-name",
        "c-sym-env-name",
    ] {
        let want = format!("check: pc: bun fetch {dir}: dependency outside");
        assert!(err.contains(&want), "missing {want}: {out:?}");
    }
    let b = lines(&fs::read(w.p("pc/bwrap-calls")).unwrap());
    let steps: Vec<&String> = b
        .iter()
        .filter(|l| l.contains("install --frozen-lockfile"))
        .collect();
    assert_eq!(steps.len(), 1, "{b:?}");
    let s = steps[0];
    assert!(s.contains(" --clearenv "), "{s}");
    assert!(s.contains(" --setenv HOME /tmp/bun-home "), "{s}");
    assert!(
        s.contains(&format!(" --setenv BUN_INSTALL_CACHE_DIR {cache} ")),
        "{s}"
    );
    assert!(s.contains(" --setenv TMPDIR /tmp "), "{s}");
    assert!(!s.contains(" --setenv CARGO_HOME "), "{s}");
    assert!(!s.contains("must-not-leak"), "{s}");
    assert!(
        !s.contains(&format!(" --setenv HOME {}", w.s("pc/home"))),
        "{s}"
    );
    // The bun fetch timeout is capped at 300s even when the call timeout is 600s.
    let timeouts = lines(&fs::read(w.p("pc/timeout-calls")).unwrap());
    let bun_t = timeouts
        .iter()
        .find(|l| l.contains("install --frozen-lockfile"))
        .unwrap();
    let secs: u64 = bun_t
        .split_whitespace()
        .skip_while(|t| *t != "10")
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    assert!((290..=300).contains(&secs), "{bun_t}");
}

// spec: specs/ap/check.md#R8
// spec: specs/ap/check.md#R18
#[test]
fn r18_bun_cache_is_per_repository_and_hides_old_shared_cache() {
    let w = World::new();
    logged_bwrap(&w);
    let d1 = w.dir();
    let repo2 = w.p("repo2");
    fs::create_dir_all(&repo2).unwrap();
    write(&repo2.join("check"), CHECK, 0o755);
    write(&repo2.join("a.txt"), "a\n", 0o644);
    sh(
        &repo2,
        "git init -q -b main . && git remote add origin https://github.com/example/repo2.git \
         && git add -A && git -c user.name=t -c user.email=t@e commit -q -m one",
    );
    let d2 = repo2.to_str().unwrap().to_owned();
    let work = w.s("pc/work");
    let shared = format!("{work}/bun-cache");
    let old_key = "aaaaaaaaaaaaaaaa";
    write(&w.p("pc/work/bun-cache/old-shared"), "legacy\n", 0o644);
    write(
        &w.p(&format!("pc/work/bun-cache/{old_key}/x")),
        "old\n",
        0o644,
    );
    assert!(
        Command::new("touch")
            .args([
                "-d",
                "10 days ago",
                &w.s(&format!("pc/work/bun-cache/{old_key}"))
            ])
            .status()
            .unwrap()
            .success()
    );
    let key1 = w.key(&w.repo);
    let key2 = w.key(&repo2);
    assert_ne!(key1, key2);
    let cache1 = format!("{shared}/{key1}");
    let cache2 = format!("{shared}/{key2}");
    for (dir, cache, other) in [(&d1, &cache1, &cache2), (&d2, &cache2, &cache1)] {
        let out = w.ap(&[
            dir,
            "--",
            "sh",
            "-c",
            "echo \"bun ${BUN_INSTALL_CACHE_DIR-unset}\"",
        ]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(lines(&out.stdout), [format!("bun {cache}")], "{out:?}");
        let b = lines(&fs::read(w.p("pc/bwrap-calls")).unwrap());
        let last = b.last().unwrap();
        assert!(
            last.contains(&format!(" --ro-bind {cache} {cache} ")),
            "{last}"
        );
        assert!(
            !last.contains(&format!(" --ro-bind {shared} {shared} ")),
            "{last}"
        );
        assert!(
            !last.contains(&format!(" --ro-bind {other} {other} ")),
            "{last}"
        );
    }
    assert!(w.p("pc/work/bun-cache/old-shared").exists());
    assert!(!w.p(&format!("pc/work/bun-cache/{old_key}")).exists());
}

// spec: specs/ap/check.md#R8
// spec: specs/ap/check.md#R12
// spec: specs/ap/check.md#R18
#[test]
fn r18_bun_cache_made_after_key_lock_survives_sweep() {
    let w = World::new();
    let d = w.dir();
    let key = w.key(&w.repo);
    let work = w.s("pc/work");
    let cache = format!("{work}/bun-cache/{key}");
    // Stand-in bwrap that checks every --bind/--ro-bind source exists, like real bwrap.
    write(
        &w.p("pc/stand-in/bwrap"),
        &BWRAP.replace("@PC@", &w.s("pc")),
        0o755,
    );
    let bwrap_check = format!(
        r#"#!/bin/sh
prev=
for a in "$@"; do
  if [ "$prev" = src ]; then
    if [ ! -e "$a" ]; then
      echo "bwrap: missing bind source $a" >&2
      exit 1
    fi
    prev=
    continue
  fi
  case $a in
    --bind|--ro-bind) prev=src ;;
    --) break ;;
    *) prev= ;;
  esac
done
exec {} "$@"
"#,
        w.s("pc/stand-in/bwrap")
    );
    write(&w.p("pc/bin/bwrap"), &bwrap_check, 0o755);

    // Fake tar: on the first call (payload extraction, between mkdir and flock),
    // record whether bun-cache/$key already existed and sweep all per-key dirs as a stale sweep does.
    let real_tar =
        String::from_utf8(Command::new("which").arg("tar").output().unwrap().stdout).unwrap();
    let marker = w.s("pc/swept");
    let seen = w.s("pc/seen-before-lock");
    let tar_wrapper = format!(
        r#"#!/bin/sh
if [ ! -e "{marker}" ]; then
  touch "{marker}"
  if [ -e "{cache}" ]; then echo yes > "{seen}"; else echo no > "{seen}"; fi
  rm -rf -- "{work}/trees/{key}" "{work}/repos/{key}" "{work}/targets/{key}" "{work}/bun-cache/{key}" "{work}/used/{key}"
fi
exec {} "$@"
"#,
        real_tar.trim()
    );
    write(&w.p("pc/bin/tar"), &tar_wrapper, 0o755);

    let out = w.ap(&[
        &d,
        "--",
        "sh",
        "-c",
        "echo \"ok ${BUN_INSTALL_CACHE_DIR-unset}\"",
    ]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(lines(&out.stdout), [format!("ok {cache}")], "{out:?}");
    assert_eq!(
        fs::read_to_string(&seen).unwrap().trim(),
        "no",
        "bun-cache/$key must not exist before the key lock is taken"
    );
    assert!(Path::new(&cache).is_dir());
}

// spec: specs/ap/check.md#R18
#[test]
fn r18_bun_fetch_reports_exit_on_kill_before_budget() {
    let w = World::new();
    let d = w.dir();
    write(&w.repo.join("bun.lock"), "{}\n", 0o644);
    write(&w.repo.join("package.json"), "{}\n", 0o644);
    write(
        &w.p("pc/bin/bun"),
        &format!("#!/bin/sh\nexit \"$(cat {})\"\n", w.s("pc/bun-exit")),
        0o755,
    );
    for code in [137, 124] {
        write(&w.p("pc/bun-exit"), &format!("{code}\n"), 0o644);
        let out = w.ap(&[&d, "--timeout", "600", "--", "true"]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains(&format!("check: pc: bun fetch .: exit {code}")),
            "code={code}: {err}"
        );
        assert!(!err.contains("budget exceeded"), "code={code}: {err}");
    }
}

/// A fake `ont` of the PC's account: notes its arguments, fails with `ont-fails`, else prints the
/// file `ont-version`.
const FAKE_ONT: &str = r#"#!/bin/sh
echo "$*" >> @PC@/ont-calls
[ ! -e @PC@/ont-fails ] || exit 1
cat @PC@/ont-version
"#;

/// A fake engine installed on this host, its state in the directory @W@: notes its arguments in
/// `host-ont-calls`, fails with `host-ont-fails`, else prints the file `host-ont-version`.
const FAKE_HOST_ONT: &str = r#"#!/bin/sh
echo "$*" >> @W@/host-ont-calls
[ ! -e @W@/host-ont-fails ] || exit 1
cat @W@/host-ont-version
"#;

impl World {
    /// A fake engine of this host at `rel` whose state is the directory `state`, naming `rev`.
    fn host_ont(&self, rel: &str, state: &Path, rev: &str, mode: u32) {
        let text = FAKE_HOST_ONT.replace("@W@", state.to_str().unwrap());
        write(&self.p(rel), &text, mode);
        write(
            &state.join("host-ont-version"),
            &format!("ont 0.1.0 {rev}\n"),
            0o644,
        );
    }
    /// The lines of `host-ont-calls` under `state`, which it then removes.
    fn host_ont_calls(&self, state: &Path) -> Vec<String> {
        let path = state.join("host-ont-calls");
        let c = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::remove_file(&path);
        lines(c.as_bytes())
    }
    /// Commits everything of the worktree.
    fn commit(&self, message: &str) {
        sh(
            &self.repo,
            &format!("git add -A && git -c user.name=t -c user.email=t@e commit -q -m {message}"),
        );
    }
    /// Checks that the call ran on the PC with the line of R4, in the tree, recorded pc and null.
    fn ran_on_pc(&self, what: &str, out: &Output) {
        let tree = self.tree();
        assert_eq!(out.status.code(), Some(0), "{what}: {out:?}");
        assert_eq!(
            lines(&out.stderr),
            ["check: on pc (4 CPUs, load 0.10, 16384 MB available)"],
            "{what}"
        );
        assert_eq!(
            lines(&out.stdout),
            [format!("in {}", tree.display())],
            "{what}"
        );
        let r = self.records().pop().unwrap();
        assert_eq!(
            (r["host"].as_str(), &r["reason"]),
            (Some("pc"), &Value::Null),
            "{what}"
        );
    }
    /// Checks that the call ran nowhere as `pc_engine_differs`, the PC's script not started and the
    /// probe's readings kept in the record with the load `load`.
    fn ran_nowhere_for_the_engine(&self, what: &str, out: &Output, load: f64) {
        assert_eq!(out.status.code(), Some(75), "{what}: {out:?}");
        // Delivery pushes to a checks account alone, so this PC's engine cannot be renewed: no wait.
        assert_eq!(
            lines(&out.stderr),
            [
                "check: pc engine sync refused (not_a_checks_account)",
                "check: not run (pc_engine_differs); push for hosted CI or pass --here"
            ],
            "{what}"
        );
        assert!(out.stdout.is_empty(), "{what}: {out:?}");
        assert!(!self.p("pc/remote").exists(), "{what}");
        let r = self.records().pop().unwrap();
        assert_eq!(
            (r["host"].as_str(), r["reason"].as_str()),
            (Some("not_run"), Some("pc_engine_differs")),
            "{what}"
        );
        for (k, v) in [
            ("pc_cpus", Value::from(4)),
            ("pc_load", Value::from(load)),
            ("pc_wsl_available_mb", Value::from(16384)),
            ("pc_windows_available_mb", Value::Null),
            ("pc_windows_unknown", Value::Null),
            ("pc_available_mb", Value::from(16384)),
            ("pc_min_wsl_available_mb", Value::Null),
        ] {
            assert_eq!((k, &r[k]), (k, &v), "{what}");
        }
    }
}

/// The command of the placement tests: where it ran.
const WHERE: [&str; 4] = ["--", "sh", "-c", "echo \"in $PWD\""];

// spec: specs/ap/check.md#R4
// spec: specs/ap/check.md#R15
// spec: specs/ap/check.md#R19
// spec: specs/ap/check.md#R25
#[test]
fn r19_a_clean_engine_this_host_has_and_the_pc_lacks_keeps_the_call_here() {
    let w = World::new();
    let d = w.dir();
    write(&w.repo.join("engine/Cargo.toml"), "[workspace]\n", 0o644);
    w.commit("engine");
    let id = sh(&w.repo, "git rev-parse HEAD:engine").trim().to_owned();
    let other = "fedcba9876543210fedcba9876543210fedcba98";
    w.host_ont(&format!("bin/ont-{id}"), &w.root, &id, 0o755);
    let ont = FAKE_ONT.replace("@PC@", &w.s("pc"));
    write(&w.p("pc/bin/ont"), &ont, 0o755);
    write(
        &w.p("pc/ont-version"),
        &format!("ont 0.1.0 {other}\n"),
        0o644,
    );
    let args = [&[d.as_str()][..], &WHERE].concat();
    let ont_calls = || {
        let c = fs::read_to_string(w.p("pc/ont-calls")).unwrap_or_default();
        let _ = fs::remove_file(w.p("pc/ont-calls"));
        lines(c.as_bytes())
    };
    let differs = |what: &str, load: f64| {
        let _ = fs::remove_file(w.p("pc/remote"));
        w.ran_nowhere_for_the_engine(what, &w.ap(&args), load);
    };
    // Another revision on the PC: once `ont --version` there, in the probe, and once the host's engine.
    differs("another engine", 0.1);
    assert_eq!(ont_calls(), ["--version"]);
    assert_eq!(w.host_ont_calls(&w.root), ["--version"]);
    write(&w.p("pc/ont-fails"), "", 0o644);
    differs("a failing ont", 0.1);
    fs::remove_file(w.p("pc/ont-fails")).unwrap();
    // A busy PC with another engine: the engine is decided first.
    write(&w.p("pc/loadavg"), "3.00 0.10 0.10 1/100 1\n", 0o644);
    differs("busy with another engine", 3.0);
    write(&w.p("pc/loadavg"), "0.10 0.10 0.10 1/100 1\n", 0o644);
    // No ont at all: the probe has still answered.
    fs::remove_file(w.p("pc/bin/ont")).unwrap();
    differs("no ont", 0.1);
    // The same revision, from the ont the account's .profile puts on PATH: the PC takes the call.
    write(&w.p("pc/home/.cargo/bin/ont"), &ont, 0o755);
    write(
        &w.p("pc/home/.profile"),
        "PATH=\"$HOME/.cargo/bin:$PATH\"\n",
        0o644,
    );
    write(&w.p("pc/ont-version"), &format!("ont 0.1.0 {id}\n"), 0o644);
    let _ = ont_calls();
    w.ran_on_pc("the same engine", &w.ap(&args));
    assert_eq!(ont_calls(), ["--version"]);
    // The host's engine as `ont` on PATH rather than `ont-<id>`: the same.
    write(
        &w.p("pc/ont-version"),
        &format!("ont 0.1.0 {other}\n"),
        0o644,
    );
    fs::remove_file(w.p(&format!("bin/ont-{id}"))).unwrap();
    w.host_ont("bin/ont", &w.root, &id, 0o755);
    let _ = w.host_ont_calls(&w.root);
    differs("the host's ont", 0.1);
    assert_eq!(
        w.host_ont_calls(&w.root),
        ["--version", "fn sql_check_host"]
    );
}

// spec: specs/ap/check.md#R19
// spec: specs/ap/check.md#R44
#[test]
fn r19_a_call_waits_for_a_pc_whose_engine_a_running_delivery_renews() {
    let w = World::new();
    let d = w.dir();
    write(&w.repo.join("engine/Cargo.toml"), "[workspace]\n", 0o644);
    w.commit("engine");
    let id = sh(&w.repo, "git rev-parse HEAD:engine").trim().to_owned();
    let other = "fedcba9876543210fedcba9876543210fedcba98";
    w.host_ont(&format!("bin/ont-{id}"), &w.root, &id, 0o755);
    write(
        &w.p("pc/bin/ont"),
        &FAKE_ONT.replace("@PC@", &w.s("pc")),
        0o755,
    );
    let version = w.p("pc/ont-version");
    write(&version, &format!("ont 0.1.0 {other}\n"), 0o644);
    let policy = |wait: u64| {
        w.policy(&format!(
            r#"{{"hosts": {{"pc": {{"ssh": "apcheck@fake-pc", "work": "{}", "busy_load": 0.75, "slot_wait_seconds": {wait}}}}}}}"#,
            w.s("pc/work")
        ));
    };
    // A delivery runs: it holds the deliver lock and has not reached the PC yet.
    let delivery = fs::File::create(w.p("ap-deliver.lock")).unwrap();
    rustix::fs::flock(&delivery, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let args = [&[d.as_str()][..], &WHERE].concat();
    // The wait is bounded: a PC that stays at the old engine leaves the call not run.
    policy(1);
    let out = w.ap(&args);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert_eq!(
        lines(&out.stderr),
        [
            "check: waiting up to 1s for the pc (pc_engine_differs)",
            "check: not run (pc_engine_differs); push for hosted CI or pass --here"
        ]
    );
    assert_eq!(w.records().pop().unwrap()["reason"], "pc_engine_differs");
    // The engine arrives while the call waits: the PC runs it, and this host runs nothing.
    policy(60);
    fs::remove_file(w.p("pc/ont-calls")).unwrap();
    let (asked, renewed) = (w.p("pc/ont-calls"), format!("ont 0.1.0 {id}\n"));
    let push = std::thread::spawn(move || {
        let start = Instant::now();
        while !asked.exists() && start.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(500));
        write(&version, &renewed, 0o644);
    });
    let out = w.ap(&args);
    push.join().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        lines(&out.stderr),
        [
            "check: waiting up to 60s for the pc (pc_engine_differs)",
            "check: on pc (4 CPUs, load 0.10, 16384 MB available)"
        ]
    );
    assert_eq!(lines(&out.stdout), [format!("in {}", w.tree().display())]);
    let r = w.records().pop().unwrap();
    assert_eq!((&r["host"], &r["reason"]), (&"pc".into(), &Value::Null));
    drop(delivery);
}

// spec: specs/ap/check.md#R4
// spec: specs/ap/check.md#R19
#[test]
fn r19_an_engine_neither_host_has_installed_is_placed_on_the_pc() {
    let w = World::new();
    let d = w.dir();
    write(&w.repo.join("engine/Cargo.toml"), "[workspace]\n", 0o644);
    w.commit("engine");
    let id = sh(&w.repo, "git rev-parse HEAD:engine").trim().to_owned();
    let other = "fedcba9876543210fedcba9876543210fedcba98";
    write(
        &w.p("pc/bin/ont"),
        &FAKE_ONT.replace("@PC@", &w.s("pc")),
        0o755,
    );
    write(
        &w.p("pc/ont-version"),
        &format!("ont 0.1.0 {other}\n"),
        0o644,
    );
    let args = [&[d.as_str()][..], &WHERE].concat();
    let pinned = format!("bin/ont-{id}");
    w.ran_on_pc("no engine on this host", &w.ap(&args));
    // The host's engine names another id, fails, or is not executable.
    w.host_ont(&pinned, &w.root, other, 0o755);
    w.ran_on_pc("another id on this host", &w.ap(&args));
    assert_eq!(w.host_ont_calls(&w.root), ["--version"]);
    write(
        &w.p("host-ont-version"),
        &format!("ont 0.1.0 {id}\n"),
        0o644,
    );
    write(&w.p("host-ont-fails"), "", 0o644);
    w.ran_on_pc("a failing engine on this host", &w.ap(&args));
    assert_eq!(w.host_ont_calls(&w.root), ["--version"]);
    fs::remove_file(w.p("host-ont-fails")).unwrap();
    fs::set_permissions(w.p(&pinned), fs::Permissions::from_mode(0o644)).unwrap();
    w.ran_on_pc(
        "an engine on this host that is not executable",
        &w.ap(&args),
    );
    assert!(w.host_ont_calls(&w.root).is_empty());
    // An engine that names the id but lies in the worktree (an untracked file outside engine/) is not run.
    fs::remove_file(w.p(&pinned)).unwrap();
    let in_tree = w.p("in-tree");
    w.host_ont("repo/fake-ont", &in_tree, &id, 0o755);
    std::os::unix::fs::symlink(w.repo.join("fake-ont"), w.p(&pinned)).unwrap();
    w.ran_on_pc("an engine of the worktree", &w.ap(&args));
    assert!(!in_tree.join("host-ont-calls").exists());
    fs::remove_file(w.p(&pinned)).unwrap();
    fs::remove_file(w.repo.join("fake-ont")).unwrap();
    // ONT_BIN is not read.
    let named = w.p("named");
    w.host_ont("named/ont", &named, &id, 0o755);
    let out = w
        .command(&args)
        .env("ONT_BIN", named.join("ont"))
        .output()
        .unwrap();
    w.ran_on_pc("ONT_BIN", &out);
    assert!(!named.join("host-ont-calls").exists());
}

/// A `ci/engine.sh` of the tests: notes where it ran in `engine-runs`, says one line on standard error, ends 3 when
/// `engine-fails` exists, else prints one path. `@W@` is the world's scratch root.
const FAKE_ENGINE_SH: &str = r#"#!/bin/sh
echo "$PWD" >> @W@/engine-runs
echo "engine of the tree" >&2
[ ! -e @W@/engine-fails ] || exit 3
echo /engine/of/the/tree/ont
"#;

/// A fake `cargo`: notes that it started, prints the `ONT_BIN` it sees and one line on standard error.
const PIN_CARGO: &str = r#"#!/bin/sh
echo started >> @W@/cargo-ran
echo "cargo ONT_BIN=${ONT_BIN-unset}"
echo "cargo err" >&2
"#;

// spec: specs/ap/check.md#R36
#[test]
fn r36_a_cargo_command_runs_with_the_engine_of_its_tree() {
    for on_pc in [true, false] {
        let w = World::new();
        let d = w.dir();
        write(&w.repo.join("engine/Cargo.toml"), "[workspace]\n", 0o644);
        write(
            &w.repo.join("ci/engine.sh"),
            &FAKE_ENGINE_SH.replace("@W@", &w.s("")),
            0o755,
        );
        w.commit("engine");
        let other = "fedcba9876543210fedcba9876543210fedcba98";
        write(
            &w.p("pc/bin/ont"),
            &FAKE_ONT.replace("@PC@", &w.s("pc")),
            0o755,
        );
        write(
            &w.p("pc/ont-version"),
            &format!("ont 0.1.0 {other}\n"),
            0o644,
        );
        let cargo = PIN_CARGO.replace("@W@", &w.s(""));
        write(&w.p("bin/cargo"), &cargo, 0o755);
        write(&w.p("pc/bin/cargo"), &cargo, 0o755);
        let place = if on_pc {
            "check: on pc (4 CPUs, load 0.10, 16384 MB available)"
        } else {
            "check: on this host (here_asked)"
        };
        let top = if on_pc { w.tree() } else { w.repo.clone() };
        let top = top.to_str().unwrap().to_owned();
        let run = |what: &str, words: &[&str], caller_bin: Option<&str>| {
            let _ = fs::remove_file(w.p("engine-runs"));
            let _ = fs::remove_file(w.p("cargo-ran"));
            let placed: &[&str] = if on_pc { &["--"] } else { &["--here", "--"] };
            let args = [&[d.as_str()][..], placed, words].concat();
            let mut c = w.command(&args);
            c.env_remove("ONT_BIN");
            if let Some(v) = caller_bin {
                c.env("ONT_BIN", v);
            }
            let out = c.output().unwrap();
            assert_eq!(
                lines(&out.stderr).first().map(String::as_str),
                Some(place),
                "{what}: {out:?}"
            );
            out
        };
        let engine_runs = || {
            lines(
                fs::read_to_string(w.p("engine-runs"))
                    .unwrap_or_default()
                    .as_bytes(),
            )
        };
        // A cargo command sees the path the script printed, and its standard error is relayed.
        let out = run("cargo", &["cargo", "test"], None);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(
            lines(&out.stdout),
            ["cargo ONT_BIN=/engine/of/the/tree/ont"]
        );
        assert_eq!(
            lines(&out.stderr),
            [place, "engine of the tree", "cargo err"]
        );
        assert_eq!(engine_runs(), std::slice::from_ref(&top));
        // A script that ends 3 ends the call with 3, and cargo does not start.
        write(&w.p("engine-fails"), "", 0o644);
        let out = run("a failing script", &["cargo", "test"], None);
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert_eq!(lines(&out.stderr), [place, "engine of the tree"]);
        assert_eq!(engine_runs(), std::slice::from_ref(&top));
        assert!(!w.p("cargo-ran").exists());
        fs::remove_file(w.p("engine-fails")).unwrap();
        // Another first word runs as before: no script, no ONT_BIN.
        let show = "echo \"sh ONT_BIN=${ONT_BIN-unset}\"";
        let out = run("sh", &["sh", "-c", show], None);
        assert_eq!(lines(&out.stdout), ["sh ONT_BIN=unset"], "{out:?}");
        assert_eq!(lines(&out.stderr), [place]);
        assert!(!w.p("engine-runs").exists());
        if !on_pc {
            // Here a caller's ONT_BIN is kept and the script is not run; an empty one is not kept.
            let out = run("ONT_BIN", &["cargo", "test"], Some("/caller/ont"));
            assert_eq!(lines(&out.stdout), ["cargo ONT_BIN=/caller/ont"], "{out:?}");
            assert_eq!(lines(&out.stderr), [place, "cargo err"]);
            assert!(!w.p("engine-runs").exists());
            let out = run("empty ONT_BIN", &["cargo", "test"], Some(""));
            assert_eq!(
                lines(&out.stdout),
                ["cargo ONT_BIN=/engine/of/the/tree/ont"],
                "{out:?}"
            );
            assert_eq!(engine_runs(), std::slice::from_ref(&top));
        }
        // A tree without ci/engine.sh: cargo runs with no ONT_BIN and no script.
        sh(&w.repo, "git rm -q ci/engine.sh");
        w.commit("without");
        let out = run("no script", &["cargo", "test"], None);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(lines(&out.stdout), ["cargo ONT_BIN=unset"]);
        assert_eq!(lines(&out.stderr), [place, "cargo err"]);
        assert!(!w.p("engine-runs").exists());
    }
}

// spec: specs/ap/check.md#R19
// spec: specs/ap/check.md#R25
#[test]
fn r25_only_a_clean_engine_tree_this_host_has_is_named() {
    let w = World::new();
    let d = w.dir();
    write(&w.repo.join("engine/Cargo.toml"), "[workspace]\n", 0o644);
    w.commit("engine");
    let id = sh(&w.repo, "git rev-parse HEAD:engine").trim().to_owned();
    assert_eq!(id.len(), 40, "{id:?}");
    let other = "fedcba9876543210fedcba9876543210fedcba98";
    w.host_ont(&format!("bin/ont-{id}"), &w.root, &id, 0o755);
    write(
        &w.p("pc/bin/ont"),
        &FAKE_ONT.replace("@PC@", &w.s("pc")),
        0o755,
    );
    write(
        &w.p("pc/ont-version"),
        &format!("ont 0.2.0 {other}\n"),
        0o644,
    );
    let args = [&[d.as_str()][..], &WHERE].concat();
    let here = |what: &str| {
        let _ = fs::remove_file(w.p("pc/remote"));
        w.ran_nowhere_for_the_engine(what, &w.ap(&args), 0.1);
    };
    let pc = |what: &str| w.ran_on_pc(what, &w.ap(&args));
    here("the clean engine");
    // A modified engine/ names no engine: the PC, which runs the command on the modified tree.
    write(
        &w.repo.join("engine/Cargo.toml"),
        "[workspace]\n# edited\n",
        0o644,
    );
    pc("a modified engine");
    let out = w.ap(&[d.as_str(), "--", "cat", "engine/Cargo.toml"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        lines(&out.stderr)[0].starts_with("check: on pc ("),
        "{out:?}"
    );
    assert_eq!(lines(&out.stdout), ["[workspace]", "# edited"], "{out:?}");
    write(&w.repo.join("engine/new.rs"), "\n", 0o644);
    write(&w.repo.join("engine/Cargo.toml"), "[workspace]\n", 0o644);
    pc("an untracked file in engine");
    fs::remove_file(w.repo.join("engine/new.rs")).unwrap();
    here("the engine again");
    // A change elsewhere does not touch the engine's id.
    write(&w.repo.join("a.txt"), "changed\n", 0o644);
    here("a change outside engine");
    // A tree that still holds the file of the retired pin is read by the tree rule: the file is not
    // read, and a PC whose engine is the pin's has not the tree's.
    let pin = "0123456789abcdef0123456789abcdef01234567";
    let old_pin = w.repo.join(concat!("ontology/ENGINE", "-PIN"));
    write(&old_pin, &format!("{pin}\n"), 0o644);
    w.commit("pin");
    write(&w.p("pc/ont-version"), &format!("ont 0.1.0 {pin}\n"), 0o644);
    here("the engine of the old file");
    // engine/ a link to a directory: no engine.
    fs::remove_dir_all(w.repo.join("engine")).unwrap();
    write(
        &w.repo.join("engine-real/Cargo.toml"),
        "[workspace]\n",
        0o644,
    );
    std::os::unix::fs::symlink("engine-real", w.repo.join("engine")).unwrap();
    pc("engine a link");
    // No engine/: placed as R4 says, whatever the PC's engine.
    fs::remove_file(w.repo.join("engine")).unwrap();
    fs::remove_dir_all(w.repo.join("engine-real")).unwrap();
    w.commit("none");
    pc("no engine");
}

/// `command` run under the umask `mask`, with its environment.
fn with_umask(command: &Command, mask: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c")
        .arg(format!("umask {mask} && exec \"$0\" \"$@\""))
        .arg(command.get_program())
        .args(command.get_args())
        .stdin(Stdio::null());
    for (k, v) in command.get_envs() {
        match v {
            Some(v) => c.env(k, v),
            None => c.env_remove(k),
        };
    }
    c
}

// spec: specs/ap/check.md#R15
#[test]
fn r15_a_record_file_is_made_with_mode_0600_and_one_that_exists_keeps_its_mode() {
    let w = World::new();
    w.no_policy();
    let d = w.dir();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    for mask in ["022", "077", "000"] {
        let log = w.p(&format!("log-{mask}.jsonl"));
        let mut c = w.command(&[&d, "--", "true"]);
        c.env("AP_CHECKS_LOG", &log);
        let out = with_umask(&c, mask).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(mode(&log), 0o600, "umask {mask}");
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
    }
    // A file that exists is appended to, its mode unchanged.
    let log = w.p("existing.jsonl");
    write(&log, "", 0o644);
    let mut c = w.command(&[&d, "--", "true"]);
    c.env("AP_CHECKS_LOG", &log);
    let out = with_umask(&c, "077").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(mode(&log), 0o644);
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
    // A device: written to, its mode unchanged.
    let before = mode(Path::new("/dev/null"));
    let out = w
        .command(&[&d, "--", "true"])
        .env("AP_CHECKS_LOG", "/dev/null")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("could not be appended"),
        "{out:?}"
    );
    assert_eq!(mode(Path::new("/dev/null")), before);
}

// spec: specs/ap/check.md#R5
#[test]
fn r5_here_propagates_check_fixture_base_from_tmpdir_and_bun_cache() {
    let w = World::new();
    let no_policy = w.p("no-policy.json");
    let d = w.s("repo");
    let custom_tmp = w.p("custom-tmp");
    let bun_cache = w.p("bun-cache");
    fs::create_dir_all(&custom_tmp).unwrap();
    fs::create_dir_all(&bun_cache).unwrap();

    // 1. When CHECK_FIXTURE_BASE is unset and TMPDIR is set, `here()` propagates CHECK_FIXTURE_BASE=$TMPDIR,
    // and exports BUN_INSTALL_CACHE_DIR when AP_BUN_CACHE points to an existing directory.
    let out = w
        .command(&[
            &d,
            "--",
            "sh",
            "-c",
            "printf 'FIX=%s\nBUN=%s\n' \"$CHECK_FIXTURE_BASE\" \"$BUN_INSTALL_CACHE_DIR\"",
        ])
        .env("AP_POLICY_FILE", &no_policy)
        .env_remove("CHECK_FIXTURE_BASE")
        .env_remove("BUN_INSTALL_CACHE_DIR")
        .env("TMPDIR", &custom_tmp)
        .env("AP_BUN_CACHE", &bun_cache)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(&format!("FIX={}", custom_tmp.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("BUN={}", bun_cache.display())),
        "{text}"
    );

    // 2. An explicit CHECK_FIXTURE_BASE is preserved.
    let explicit_fix = w.p("explicit-fix");
    let out2 = w
        .command(&[
            &d,
            "--",
            "sh",
            "-c",
            "printf 'FIX=%s\n' \"$CHECK_FIXTURE_BASE\"",
        ])
        .env("AP_POLICY_FILE", &no_policy)
        .env("CHECK_FIXTURE_BASE", &explicit_fix)
        .env("TMPDIR", &custom_tmp)
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(0), "{out2:?}");
    let text2 = String::from_utf8_lossy(&out2.stdout);
    assert!(
        text2.contains(&format!("FIX={}", explicit_fix.display())),
        "{text2}"
    );
}

// spec: specs/ap/check.md#R20
// spec: specs/ap/check.md#R39
#[test]
fn r20_a_verifiers_bare_whole_check_runs_nothing_when_the_door_does_not_answer() {
    let w = World::new();
    let d = w.dir();
    let marker = w.p("ran");
    // The worktree's check notes that it ran.
    write(
        &w.repo.join("check"),
        &format!("#!/bin/sh\necho ran >> {}\nexit 0\n", marker.display()),
        0o755,
    );
    let door = w.s("no-door");
    let call = |role: &str, args: &[&str]| {
        let mut c = w.command(args);
        c.env("AP_DOOR", &door).env("ONT_ROLE", role);
        c.output().unwrap()
    };
    let refusal = serde_json::json!({"error": {"code": "whole_suite_refused", "field": "command", "detail": null}});
    for role in ["verifier", "implementer", "fixer"] {
        for args in [
            vec![d.as_str()],
            vec![d.as_str(), "--reason", "a doubt of the gate"],
            vec![d.as_str(), "--", "./check", "all"],
        ] {
            let out = call(role, &args);
            assert_eq!(out.status.code(), Some(2), "{role} {args:?} {out:?}");
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(err.lines().count(), 1, "{role} {err}");
            assert_eq!(serde_json::from_str::<Value>(&err).unwrap(), refusal);
            assert!(out.stdout.is_empty(), "{out:?}");
            assert!(!marker.exists(), "{role} {args:?}");
            assert!(!w.p("checks.jsonl").exists());
            assert!(!w.p("pc/calls").exists());
        }
    }
    // A partial shard command is no refusal for a verifier; with the door down it is not run (R47).
    let partial = call("verifier", &[&d, "--", "./check", "test", "--shard", "one"]);
    assert_eq!(partial.status.code(), Some(75), "{partial:?}");
    assert_eq!(
        String::from_utf8_lossy(&partial.stderr),
        "check: not run (no_door); no check host took it: say in your answer that this check did not run\n"
    );
    assert!(!marker.exists());
    assert!(!w.p("checks.jsonl").exists());
    assert!(!w.p("pc/calls").exists());
}

// spec: specs/ap/check.md#R27
#[test]
fn r27_without_the_door_a_skip_row_changes_no_placement() {
    let w = World::new();
    let d = w.dir();
    let row = r#"{"rows": [{"id": "here", "file": "a.txt", "covers": ["a.txt"], "runs_on": "vps", "how": "true"}]}"#;
    write(&w.repo.join("ci/skips.json"), row, 0o644);
    sh(
        &w.repo,
        "git add -A && git -c user.name=t -c user.email=t@e commit -q -m skips \
         && git update-ref refs/remotes/origin/main HEAD",
    );
    write(&w.repo.join("a.txt"), "changed\n", 0o644);
    sh(
        &w.repo,
        "git add -A && git -c user.name=t -c user.email=t@e commit -q -m change",
    );
    let out = w.ap(&[&d]);
    assert!(
        lines(&out.stderr)[0].starts_with("check: on pc ("),
        "{out:?}"
    );
    let r = w.records().pop().unwrap();
    assert_eq!((&r["host"], &r["reason"]), (&"pc".into(), &Value::Null));
}

/// A fake door at `<root>/<name>`: its first connection gets one closing frame (tag 3, the length
/// as u32 big-endian, `specs/ap/door.md` R2) holding `closing`, every later one `{"exit": 0}`. It
/// keeps each request line, before it answers.
fn fake_door(w: &World, name: &str, closing: &Value) -> (String, Arc<Mutex<Vec<Value>>>) {
    let path = w.s(name);
    let listener = UnixListener::bind(&path).unwrap();
    let lines = Arc::new(Mutex::new(vec![]));
    let kept = lines.clone();
    let first = closing.to_string();
    std::thread::spawn(move || {
        for (n, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else {
                return;
            };
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_err() {
                continue;
            }
            kept.lock()
                .unwrap()
                .push(serde_json::from_str(&line).unwrap_or(Value::Null));
            let body = match n {
                0 => first.clone(),
                _ => r#"{"exit": 0}"#.to_owned(),
            };
            let mut frame = vec![3u8];
            frame.extend((body.len() as u32).to_be_bytes());
            frame.extend(body.as_bytes());
            let _ = stream.write_all(&frame);
        }
    });
    (path, lines)
}
/// `ap check` with `args` as a stage's client of the door at `door`, of no role.
fn door_client(w: &World, door: &str, args: &[&str]) -> Output {
    let mut c = w.command(args);
    c.env("AP_DOOR", door).env_remove("ONT_ROLE");
    c.output().unwrap()
}
/// The worktree's check notes in `<root>/ran` that it ran, and exits 0.
fn noting_check(w: &World) -> PathBuf {
    let ran = w.p("ran");
    write(
        &w.repo.join("check"),
        &format!("#!/bin/sh\necho ran >> {}\nexit 0\n", ran.display()),
        0o755,
    );
    ran
}

// spec: specs/ap/check.md#R20
// spec: specs/ap/check.md#R27
#[test]
fn r27_the_client_runs_each_owed_how_once_under_the_lock_and_reports_it() {
    let w = World::new();
    let d = w.dir();
    let ran = noting_check(&w);
    write(&w.p("build.lock"), "", 0o644);
    let m = w.s("owed");
    let calls = ["a".repeat(32), "b".repeat(32), "c".repeat(32)];
    let closing = serde_json::json!({"exit": 0, "owed": [
        {"ids": ["one", "uno"], "how": format!("echo one >> {m} && echo \"$CHECK_LOCKED\" >> {m}"), "call": calls[0]},
        {"ids": ["two"], "how": format!("echo two >> {m}; exit 5"), "call": calls[1]},
        {"ids": ["three"], "how": format!("echo three >> {m}"), "call": calls[2]},
    ]});
    let (door, lines) = fake_door(&w, "door", &closing);
    let out = door_client(&w, &door, &[&d]);
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "check: on this host (skip_rows_owed)\n".repeat(3)
    );
    assert_eq!(fs::read_to_string(&m).unwrap(), "one\n1\ntwo\nthree\n");
    assert!(!ran.exists());
    let head = sh(&w.repo, "git rev-parse HEAD").trim().to_owned();
    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(lines[0]["verb"], "check");
    for (line, (call, exit)) in lines[1..].iter().zip(calls.iter().zip([0, 5, 0])) {
        assert_eq!(line["verb"], "checked", "{line}");
        assert_eq!(line["call"], call.as_str(), "{line}");
        assert_eq!(line["exit"], exit, "{line}");
        assert_eq!(line["head"], head.as_str(), "{line}");
        assert!(line["lock_wait_seconds"].is_number(), "{line}");
        assert!(line["seconds"].as_f64().is_some_and(|s| s >= 0.0), "{line}");
    }
    assert!(!w.p("checks.jsonl").exists());
}

// spec: specs/ap/check.md#R20
// spec: specs/ap/check.md#R27
#[test]
fn r27_an_owed_how_past_the_deadline_is_124_and_the_rest_do_not_start() {
    let w = World::new();
    let d = w.dir();
    let file = w.p("written");
    let closing = serde_json::json!({"exit": 0, "owed": [
        {"ids": ["slow"], "how": "sleep 5", "call": "a".repeat(32)},
        {"ids": ["late"], "how": format!(": > {}", file.display()), "call": "b".repeat(32)},
    ]});
    let (door, lines) = fake_door(&w, "door", &closing);
    let start = Instant::now();
    let out = door_client(&w, &door, &[&d, "--timeout", "2"]);
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    assert!(start.elapsed() < Duration::from_secs(6));
    assert!(!file.exists());
    let lines = lines.lock().unwrap().clone();
    let exits: Vec<&Value> = lines[1..].iter().map(|l| &l["exit"]).collect();
    assert_eq!(exits, [&Value::from(124), &Value::Null], "{lines:?}");
}

// spec: specs/ap/check.md#R20
// spec: specs/ap/check.md#R47
#[test]
fn r47_under_the_door_only_a_call_without_a_worker_to_ask_runs_here() {
    let w = World::new();
    let d = w.dir();
    let call = "a".repeat(32);
    let here = |reason: &str| serde_json::json!({"here": reason, "call": call});
    let refused =
        serde_json::json!({"refused": {"code": "not_admitted", "field": "role"}, "call": call});
    // The policy names `hosts.pc`. A closing, the reason of its line, and whether the command runs.
    let cases = [
        (here("pc_queue_timeout"), "pc_queue_timeout", false),
        (here("budget_floor pool 5"), "budget_floor pool 5", false),
        (here("not_a_worktree"), "not_a_worktree", false),
        (here("skip_paths_unread"), "skip_paths_unread", false),
        (refused, "door_refused", false),
        (here("no_pc_in_policy"), "no_pc_in_policy", true),
        (here("skip_rows_here"), "skip_rows_here", true),
    ];
    for (i, (closing, reason, runs)) in cases.iter().enumerate() {
        let (door, lines) = fake_door(&w, &format!("door{i}"), closing);
        let out = door_client(&w, &door, &[&d, "--", "echo", "ran"]);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        // The report says that the command did not start, by a null exit.
        let exit = if *runs {
            assert_eq!(err, format!("check: on this host ({reason})\n"));
            assert_eq!(out.stdout, b"ran\n", "{closing}");
            assert_eq!(out.status.code(), Some(0), "{closing}: {out:?}");
            Value::from(0)
        } else {
            let line = format!(
                "check: not run ({reason}); no check host took it: say in your answer that this check did not run\n"
            );
            assert_eq!(err, line);
            assert!(out.stdout.is_empty(), "{closing}: {out:?}");
            assert_eq!(out.status.code(), Some(75), "{closing}: {out:?}");
            Value::Null
        };
        let lines = lines.lock().unwrap().clone();
        assert_eq!(lines.len(), 2, "{closing}: {lines:?}");
        assert_eq!(
            (&lines[1]["verb"], &lines[1]["exit"]),
            (&"checked".into(), &exit)
        );
    }
}

// spec: specs/ap/check.md#R20
// spec: specs/ap/check.md#R27
#[test]
fn r27_an_owed_closing_of_another_form_is_no_door() {
    let w = World::new();
    let d = w.dir();
    let ran = noting_check(&w);
    let m = w.s("owed");
    let how = format!("echo how >> {m}");
    let a = "a".repeat(32);
    let entry = |call: &str| serde_json::json!({"ids": ["x"], "how": how, "call": call});
    let mut more = entry(&a);
    more["more"] = 1.into();
    let cases = [
        serde_json::json!({"exit": 3, "owed": [entry(&a)]}),
        serde_json::json!({"exit": 0, "owed": []}),
        serde_json::json!({"exit": 0, "owed": [more]}),
        serde_json::json!({"exit": 0, "owed": [entry(&"1".repeat(31))]}),
        serde_json::json!({"exit": 0, "owed": [entry(&a), entry(&a)]}),
        serde_json::json!({"exit": 0, "owed": [{"ids": ["x"], "how": "", "call": a}]}),
    ];
    for (i, closing) in cases.iter().enumerate() {
        let (door, lines) = fake_door(&w, &format!("door{i}"), closing);
        let out = door_client(&w, &door, &[&d]);
        assert_eq!(out.status.code(), Some(75), "{closing}: {out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "check: not run (no_door); no check host took it: say in your answer that this check did not run\n",
            "{closing}"
        );
        assert!(!ran.exists(), "{closing}");
        assert!(!Path::new(&m).exists(), "{closing}");
        assert_eq!(lines.lock().unwrap().len(), 1, "{closing}");
    }
}

// spec: specs/ap/check.md#R4
// spec: specs/ap/check.md#R44
// spec: specs/ap/check.md#R9
// spec: specs/ap/check.md#R11
// spec: specs/ap/check.md#R15
// spec: specs/ap/check.md#R16
// spec: specs/ap/check.md#R35
#[test]
fn r4_cloud_fallback_runs_every_call_on_cloud_before_this_host() {
    fn starts(w: &World) -> usize {
        fs::read_to_string(w.p("cloud/gcloud-calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("instances start gce-checks"))
            .count()
    }
    let w = World::new();
    // Replace tailscale with a dual-host fake: `ap-checks` is down while `gce-checks` answers once
    // started by fake `gcloud`.
    let ts = format!(
        r#"#!/bin/sh
pc={pc}
cloud={cloud}
run_host() {{
  h=$1; shift
  env -i HOME="$h/home" PATH="$h/bin:/usr/bin:/bin" sh -c "$cmd"
}}
case $1 in
ping)
  host=$7
  echo "ping $host" >> "$pc/calls"
  if [ "$host" = "ap-checks" ]; then
    [ -e "$pc/down" ] && exit 1
    exit 0
  fi
  if [ "$host" = "gce-checks" ]; then
    [ -e "$cloud/running" ] && exit 0
    exit 1
  fi
  exit 1 ;;
ssh)
  shift; dest=$1; shift; cmd=$*
  echo "ssh $dest" >> "$pc/calls"
  case $dest in
  *@gce-checks) h=$cloud ;;
  *) h=$pc ;;
  esac
  case $cmd in
  *ap-check-probe*)
    cmd=$(printf '%s' "$cmd" | sed "s#/proc/loadavg#$h/loadavg#; s#/proc/meminfo#$h/meminfo#; s#/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe#$h/no-ps#; s#(nproc)#(echo 12)#")
    run_host "$h" < /dev/null; exit ;;
  esac
  cmd=$(printf '%s' "$cmd" | sed "s#/proc/meminfo#$h/meminfo#g")
  cat > "$h/payload.tar"
  [ ! -e "$h/lose" ] || exit 255
  run_host "$h" < "$h/payload.tar"; exit ;;
esac
exit 2
"#,
        pc = w.s("pc"),
        cloud = w.s("cloud"),
    );
    write(&w.p("bin/tailscale"), &ts, 0o755);
    write(
        &w.p("cloud/bin/bwrap"),
        &BWRAP.replace("@PC@", &w.s("cloud")),
        0o755,
    );
    write(&w.p("cloud/loadavg"), "0.25 0.25 0.25 1/100 1\n", 0o644);
    write(
        &w.p("cloud/meminfo"),
        "MemTotal:       32000000 kB\nMemAvailable:   25165824 kB\n",
        0o644,
    );
    fs::create_dir_all(w.p("cloud/home")).unwrap();
    let gcloud = format!(
        r#"#!/bin/sh
cloud={cloud}
echo "$*" >> "$cloud/gcloud-calls"
case $3 in
describe)
  if [ -e "$cloud/running" ]; then echo '{{"status":"RUNNING"}}'; else echo '{{"status":"TERMINATED"}}'; fi
  exit 0 ;;
start)
  [ ! -e "$cloud/start-fails" ] || exit 1
  : > "$cloud/running"
  exit 0 ;;
esac
exit 2
"#,
        cloud = w.s("cloud"),
    );
    write(&w.p("bin/gcloud"), &gcloud, 0o755);
    // A fake local store: the pool `gcp-gdp-monthly` from `cloud/pool.json` when it exists, every
    // other `ont get` `unavailable` (R35: a row that cannot be read leaves the placement as it was).
    let ont = format!(
        r#"#!/bin/sh
body=$(cat)
echo "$1" >> "{cloud}/ont-calls"
case $body in
*'"native_key":"gcp-gdp-monthly"'*)
  if [ -e "{cloud}/pool.json" ]; then cat "{cloud}/pool.json"; exit 0; fi ;;
esac
echo '{{"status":"refused","code":"unavailable"}}'
exit 2
"#,
        cloud = w.s("cloud"),
    );
    write(&w.p("bin/ont"), &ont, 0o755);
    w.policy(&format!(
        r#"{{
  "hosts": {{
    "pc": {{"ssh": "apcheck@ap-checks", "work": "{}", "busy_load": 1.0}},
    "cloud": {{
      "ssh": "apcheck@gce-checks",
      "work": "{}",
      "busy_load": 1.0,
      "min_available_mb": 2048,
      "start": {{"project": "proj-1", "zone": "asia-northeast3-a", "instance": "gce-checks"}},
      "wait_seconds": 30
    }}
  }}
}}"#,
        w.s("pc/work"),
        w.s("cloud/work"),
    ));
    write(&w.p("pc/down"), "", 0o644);
    let d = w.dir();

    // 1. PC down + light command + VM stopped -> starts the VM and runs on cloud, once.
    let out = w.ap(&[&d, "--", "sh", "-c", "echo light-on-cloud"]);
    assert!(out.status.success(), "{out:?}");
    let err = lines(&out.stderr);
    assert_eq!(
        err[0],
        "check: on cloud (12 CPUs, load 0.25, 24576 MB available)"
    );
    assert_eq!(
        err.iter().filter(|l| l.starts_with("check: on ")).count(),
        1,
        "{err:?}"
    );
    let gcalls = fs::read_to_string(w.p("cloud/gcloud-calls")).unwrap();
    assert!(
        gcalls.contains("compute instances describe gce-checks"),
        "{gcalls}"
    );
    assert_eq!(starts(&w), 1, "{gcalls}");
    let recs = w.records();
    assert_eq!(recs.len(), 1, "{recs:?}");
    let cloud_rec = recs.last().unwrap();
    assert_eq!(cloud_rec["host"], "cloud", "{cloud_rec}");
    assert_eq!(cloud_rec["reason"], "pc_unreachable", "{cloud_rec}");
    assert_eq!(cloud_rec["pc_cpus"], 12, "{cloud_rec}");
    assert_eq!(cloud_rec["pc_available_mb"], 24576, "{cloud_rec}");
    assert_eq!(cloud_rec["pc_min_wsl_available_mb"], 24576, "{cloud_rec}");

    // 2. PC down + whole check (`./check`, no command given), VM left running by part 1 -> runs on
    // cloud without another start.
    let out = w.ap(&[&d]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(
        lines(&out.stderr)[0],
        "check: on cloud (12 CPUs, load 0.25, 24576 MB available)"
    );
    assert_eq!(starts(&w), 1);
    let cloud_rec = w.records().last().unwrap().clone();
    assert_eq!(cloud_rec["host"], "cloud", "{cloud_rec}");
    assert_eq!(cloud_rec["reason"], "pc_unreachable", "{cloud_rec}");

    // 3. PC down + light command, VM stopped and its start failing -> not run (R47)
    // (`cloud_start_failed`).
    fs::remove_file(w.p("cloud/running")).unwrap();
    write(&w.p("cloud/start-fails"), "", 0o644);
    let out = w.ap(&[&d, "--", "sh", "-c", "echo start-fails"]);
    fs::remove_file(w.p("cloud/start-fails")).unwrap();
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert_eq!(
        lines(&out.stderr)[0],
        "check: not run (cloud_start_failed); push for hosted CI or pass --here"
    );
    let rec = w.records().last().unwrap().clone();
    assert_eq!(rec["host"], "not_run", "{rec}");
    assert_eq!(rec["reason"], "cloud_start_failed", "{rec}");

    // 4. Cloud lost mid-check: a whole check ends `not_run` (exit 75) without running on this host,
    // and so does a targeted command (R47).
    write(&w.p("cloud/lose"), "", 0o644);
    let out = w.ap(&[&d]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let err = lines(&out.stderr);
    assert!(
        err.iter()
            .any(|l| l == "check: not run (cloud_lost); push for hosted CI or pass --here"),
        "{err:?}"
    );
    let lost_rec = w.records().last().unwrap().clone();
    assert_eq!(lost_rec["host"], "not_run", "{lost_rec}");
    assert_eq!(lost_rec["reason"], "cloud_lost", "{lost_rec}");
    assert_eq!(lost_rec["exit"], 75, "{lost_rec}");
    assert_eq!(lost_rec["pc_reason"], "pc_unreachable", "{lost_rec}");
    assert_eq!(lost_rec["pc_cpus"], 12, "{lost_rec}");
    let out = w.ap(&[&d, "--", "sh", "-c", "echo cloud-lost-targeted"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let err = lines(&out.stderr);
    assert!(
        err.iter()
            .any(|l| l == "check: not run (cloud_lost); push for hosted CI or pass --here"),
        "{err:?}"
    );
    let lost_rec = w.records().last().unwrap().clone();
    assert_eq!(lost_rec["host"], "not_run", "{lost_rec}");
    assert_eq!(lost_rec["reason"], "cloud_lost", "{lost_rec}");
    assert_eq!(lost_rec["pc_cpus"], 12, "{lost_rec}");
    fs::remove_file(w.p("cloud/lose")).unwrap();

    // 5. A floor on a GCP pool that its remaining value (7,500 KRW = 5 USD) does not exceed: the
    // cloud host is not woken nor asked, the call runs here and says which pool and floor (R35).
    let pool = serde_json::json!({"status": "ok", "result": {"objects": [{
        "id": {"object_type": "credit_pool", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": "gcp-gdp-monthly"},
        "head": "r1",
        "observations": [{"revision": "r1", "fields": {
            "remaining_units": {"kind": "value", "value": "KRW-7500 of 300000"},
            "budget_floor_usd_micros": {"kind": "value", "value": 5_000_000}
        }}]
    }]}});
    write(&w.p("cloud/pool.json"), &pool.to_string(), 0o644);
    let gcalls_before = fs::read_to_string(w.p("cloud/gcloud-calls"))
        .unwrap()
        .lines()
        .count();
    let out = w.ap(&[&d, "--", "sh", "-c", "echo held-by-floor"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert_eq!(
        lines(&out.stderr)[0],
        "check: not run (budget_floor gcp-gdp-monthly 5); push for hosted CI or pass --here"
    );
    assert!(out.stdout.is_empty(), "{out:?}");
    let gcalls_after = fs::read_to_string(w.p("cloud/gcloud-calls"))
        .unwrap()
        .lines()
        .count();
    assert_eq!(gcalls_after, gcalls_before);
    let rec = w.records().last().unwrap().clone();
    assert_eq!(rec["host"], "not_run", "{rec}");
    assert_eq!(rec["reason"], "budget_floor gcp-gdp-monthly 5", "{rec}");
    assert!(
        fs::read_to_string(w.p("cloud/ont-calls"))
            .unwrap()
            .lines()
            .all(|l| l == "get" || l == "fn")
    );

    // 6. The PC answers and every slot of it is taken: the call waits its bounded time there, then the
    // cloud host takes it, with the PC's reason in its row (R9).
    fs::remove_file(w.p("cloud/pool.json")).unwrap();
    fs::remove_file(w.p("pc/down")).unwrap();
    let policy = fs::read_to_string(w.p("policy.json")).unwrap();
    w.policy(&policy.replacen(
        "\"busy_load\": 1.0}",
        "\"busy_load\": 1.0, \"max_slots\": 1, \"slot_wait_seconds\": 1}",
        1,
    ));
    fs::create_dir_all(w.p("pc/work/locks")).unwrap();
    let slot = fs::File::create(w.p("pc/work/locks/slot.0")).unwrap();
    rustix::fs::flock(&slot, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let out = w.ap(&[&d, "--", "sh", "-c", "echo overflow"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(lines(&out.stdout), ["overflow"]);
    let err = lines(&out.stderr);
    let said = |text: &str| err.iter().any(|l| l.starts_with(text));
    assert!(
        said("check: pc: waiting up to 1s for a free slot")
            && said("check: on cloud (")
            && !said("check: on this host"),
        "{err:?}"
    );
    let rec = w.records().last().unwrap().clone();
    assert_eq!(rec["host"], "cloud", "{rec}");
    assert_eq!(rec["reason"], "pc_queue_timeout", "{rec}");
    // The cloud host does not take it either: it is not run (R47), and the row keeps the PC's reason.
    fs::remove_file(w.p("cloud/running")).unwrap();
    write(&w.p("cloud/start-fails"), "", 0o644);
    let out = w.ap(&[&d, "--", "sh", "-c", "echo last-resort"]);
    let err = lines(&out.stderr);
    assert!(
        err.iter()
            .any(|l| l == "check: cloud not used (cloud_start_failed)"),
        "{err:?}"
    );
    let rec = w.records().last().unwrap().clone();
    assert_eq!(rec["host"], "not_run", "{rec}");
    assert_eq!(rec["reason"], "pc_queue_timeout", "{rec}");
    drop(slot);
    fs::remove_file(w.p("cloud/start-fails")).unwrap();

    // 7. PC lost mid-check routes to cloud when cloud accepts, and ends `not_run` (exit 75) on a
    // whole check when cloud is unavailable.
    write(&w.p("pc/lose"), "", 0o644);
    let out = w.ap(&[&d]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let err = lines(&out.stderr);
    assert!(
        err.iter().any(|l| l.starts_with("check: on cloud (")),
        "{err:?}"
    );
    let rec = w.records().last().unwrap().clone();
    assert_eq!(rec["host"], "cloud", "{rec}");
    assert_eq!(rec["reason"], "pc_lost", "{rec}");

    fs::remove_file(w.p("cloud/running")).unwrap();
    write(&w.p("cloud/start-fails"), "", 0o644);
    let out = w.ap(&[&d]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let err = lines(&out.stderr);
    assert!(
        err.iter()
            .any(|l| l == "check: cloud not used (cloud_start_failed)")
            && err
                .iter()
                .any(|l| l == "check: not run (pc_lost); push for hosted CI or pass --here"),
        "{err:?}"
    );
    let rec = w.records().last().unwrap().clone();
    assert_eq!(rec["host"], "not_run", "{rec}");
    assert_eq!(rec["reason"], "pc_lost", "{rec}");
    assert_eq!(rec["exit"], 75, "{rec}");
}

// spec: specs/ap/check.md#R4
// spec: specs/ap/check.md#R44
#[test]
fn r4_r44_sql_check_host_holds_route_pc_to_cloud_and_stop_whole_check_on_vps() {
    let w = World::new();
    let d = w.dir();
    let ts = format!(
        r#"#!/bin/sh
pc={pc}
cloud={cloud}
run_host() {{
  h=$1; shift
  env -i HOME="$h/home" PATH="$h/bin:/usr/bin:/bin" sh -c "$cmd"
}}
case $1 in
ping)
  host=$7
  echo "ping $host" >> "$pc/calls"
  if [ "$host" = "ap-checks" ]; then exit 0; fi
  if [ "$host" = "gce-checks" ]; then [ -e "$cloud/running" ] && exit 0; exit 1; fi
  exit 1 ;;
ssh)
  shift; dest=$1; shift; cmd=$*
  echo "ssh $dest" >> "$pc/calls"
  case $dest in *@gce-checks) h=$cloud ;; *) h=$pc ;; esac
  case $cmd in
  *ap-check-probe*)
    cmd=$(printf '%s' "$cmd" | sed "s#/proc/loadavg#$h/loadavg#; s#/proc/meminfo#$h/meminfo#; s#/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe#$h/no-ps#; s#(nproc)#(echo 12)#")
    run_host "$h" < /dev/null; exit ;;
  esac
  cmd=$(printf '%s' "$cmd" | sed "s#/proc/meminfo#$h/meminfo#g")
  cat > "$h/payload.tar"
  run_host "$h" < "$h/payload.tar"; exit ;;
esac
exit 2
"#,
        pc = w.s("pc"),
        cloud = w.s("cloud"),
    );
    write(&w.p("bin/tailscale"), &ts, 0o755);
    write(
        &w.p("cloud/bin/bwrap"),
        &BWRAP.replace("@PC@", &w.s("cloud")),
        0o755,
    );
    write(&w.p("cloud/loadavg"), "0.25 0.25 0.25 1/100 1\n", 0o644);
    write(
        &w.p("cloud/meminfo"),
        "MemTotal:       32000000 kB\nMemAvailable:   25165824 kB\n",
        0o644,
    );
    fs::create_dir_all(w.p("cloud/home")).unwrap();
    let gcloud = format!(
        r#"#!/bin/sh
cloud={cloud}
echo "$*" >> "$cloud/gcloud-calls"
case $3 in
describe)
  if [ -e "$cloud/running" ]; then echo '{{"status":"RUNNING"}}'; else echo '{{"status":"TERMINATED"}}'; fi
  exit 0 ;;
start)
  : > "$cloud/running"
  exit 0 ;;
esac
exit 2
"#,
        cloud = w.s("cloud"),
    );
    write(&w.p("bin/gcloud"), &gcloud, 0o755);
    w.policy(&format!(
        r#"{{
  "hosts": {{
    "pc": {{"ssh": "tester@ap-checks", "work": "{}", "busy_load": 1.0}},
    "cloud": {{
      "ssh": "apcheck@gce-checks",
      "work": "{}",
      "busy_load": 1.0,
      "start": {{"project": "proj-1", "zone": "asia-northeast3-a", "instance": "gce-checks"}},
      "wait_seconds": 30
    }}
  }}
}}"#,
        w.s("pc/work"),
        w.s("cloud/work"),
    ));
    let ont_for = |held_pc: u8, held_cloud: u8| {
        format!(
            "#!/bin/sh\nbody=$(cat)\nif [ \"$1\" = fn ] && [ \"$2\" = sql_check_host ]; then\n  case $body in\n  *'\"host\":\"cloud\"'*) h=cloud; n={held_cloud} ;;\n  *) h=pc; n={held_pc} ;;\n  esac\n  printf '{{\"function\":\"sql_check_host\",\"answer\":{{\"host\":\"%s\",\"declared\":true,\"answers\":true,\"free\":true,\"active_holds\":%s,\"admitted\":true}}}}\\n' \"$h\" \"$n\"\n  exit 0\nfi\nexit 2\n"
        )
    };

    // 1. PC held, cloud free: whole check runs on cloud with reason `pc_held`; PC is never pinged.
    write(&w.p("bin/ont"), &ont_for(1, 0), 0o755);
    let out = w.ap(&[&d]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(
        lines(&out.stderr)[0].starts_with("check: on cloud ("),
        "{out:?}"
    );
    let calls = fs::read_to_string(w.p("pc/calls")).unwrap();
    assert!(
        !calls.contains("ap-checks"),
        "pc was pinged despite hold: {calls}"
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"]),
        (&Value::from("cloud"), &Value::from("pc_held"))
    );
    // The cloud host's queue was free, and `reason` already is the PC's.
    assert_eq!(r["lock_wait_seconds"], Value::from(0.0), "{r}");
    assert!(r.get("pc_reason").is_none(), "{r}");

    // 2. Both PC and cloud held: whole check ends exit 75 `not_run`, without contacting either
    // worker or running `./check` on this host.
    let _ = fs::remove_file(w.p("pc/calls"));
    let _ = fs::remove_file(w.p("cloud/gcloud-calls"));
    write(&w.p("bin/ont"), &ont_for(1, 1), 0o755);
    let out = w.ap(&[&d]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert_eq!(
        lines(&out.stderr),
        [
            "check: cloud not used (cloud_held)",
            "check: not run (pc_held); push for hosted CI or pass --here"
        ]
    );
    assert!(!w.p("pc/calls").exists(), "pc was pinged despite hold");
    assert!(
        !w.p("cloud/gcloud-calls").exists(),
        "cloud VM was described or started despite hold"
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"], &r["exit"]),
        (
            &Value::from("not_run"),
            &Value::from("pc_held"),
            &Value::from(75)
        )
    );
    assert_eq!(r["cloud_reason"], "cloud_held", "{r}");
    assert_eq!(r["lock_wait_seconds"], Value::Null, "{r}");

    // 3. A targeted command when both are held is not run either (`pc_held`, R47).
    let out = w.ap(&[&d, "--", "sh", "-c", "echo \"in $PWD\""]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert_eq!(
        lines(&out.stderr),
        [
            "check: cloud not used (cloud_held)",
            "check: not run (pc_held); push for hosted CI or pass --here"
        ]
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"]),
        (&Value::from("not_run"), &Value::from("pc_held"))
    );

    // 4. `--here` still runs a whole check locally even when both workers are held.
    let out = w.ap(&[&d, "--here"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(lines(&out.stdout), [format!("check ran in {d}")]);
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"]),
        (&Value::from("local"), &Value::from("here_asked"))
    );

    // 5. An unreadable or unknown store function continues cleanly to the PC instead of wedging.
    let err_ont =
        "#!/bin/sh\necho '{\"status\":\"refused\",\"code\":\"unknown_function\"}'\nexit 2\n";
    write(&w.p("bin/ont"), err_ont, 0o755);
    let out = w.ap(&[&d, "--", "sh", "-c", "echo \"in $PWD\""]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        lines(&out.stdout),
        [format!("in {}", w.tree().to_str().unwrap())]
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"]),
        (&Value::from("pc"), &Value::Null)
    );
}

// spec: specs/ap/check.md#R44
// spec: specs/ap/check.md#R14
// spec: specs/ap/check.md#R15
#[test]
fn r44_whole_check_never_runs_on_vps_without_here_and_no_pc_policy_stays() {
    let w = World::new();
    let d = w.dir();
    write(&w.p("pc/down"), "", 0o644);
    // A failing `ci/check-content.py` proves the deleted local fast-fail stage never intercepts `--here`
    // or a host without a PC in its policy.
    write(
        &w.repo.join("ci/check-content.py"),
        "import sys; sys.stderr.write('fast-fail-ran\\n'); sys.exit(9)\n",
        0o755,
    );

    // Every command, a whole check, a part of it or another one, ends 75 `not_run` and does not run (R47).
    for extra in [
        &[][..],
        &["--", "./check", "--jobs", "4"][..],
        &["--", "./check", "all"][..],
        &["--", "./check", "all", "--jobs", "4"][..],
        &["--", "./check", "test"][..],
        &["--", "./check", "content"][..],
        &["--", "./check", "python", "--jobs", "4"][..],
        &["--", "./check", "test", "--shard", "tail"][..],
        &["--", "cargo", "--version"][..],
        &["--", "sh", "-c", "echo ran"][..],
    ] {
        let mut args = vec![d.as_str()];
        args.extend_from_slice(extra);
        let out = w.ap(&args);
        assert_eq!(out.status.code(), Some(75), "{extra:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{extra:?}: {out:?}");
        assert_eq!(
            lines(&out.stderr),
            ["check: not run (pc_unreachable); push for hosted CI or pass --here"]
        );
        let r = w.records().pop().unwrap();
        assert_eq!(
            (
                &r["host"],
                &r["reason"],
                &r["exit"],
                &r["lock_wait_seconds"],
                &r["failed_tests"]
            ),
            (
                &Value::from("not_run"),
                &Value::from("pc_unreachable"),
                &Value::from(75),
                &Value::Null,
                &Value::Null
            )
        );
    }

    // `ap check --help` states the `not_run` / exit 75 behaviour for whole checks.
    let help = w.ap(&["--help"]);
    assert_eq!(help.status.code(), Some(0), "{help:?}");
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_text.contains("not_run") && help_text.contains("75"),
        "help missing not_run / exit 75: {help_text}"
    );

    // `--here` runs `./check` locally directly without running the deleted local fast-fail stage.
    let out = w.ap(&[&d, "--here"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(lines(&out.stdout), [format!("check ran in {d}")]);
    assert!(
        !lines(&out.stderr)
            .iter()
            .any(|l| l.contains("fast-fail-ran")),
        "{out:?}"
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"]),
        (&Value::from("local"), &Value::from("here_asked"))
    );

    // A host whose policy names no PC keeps running whole checks locally without fast-fail.
    w.no_policy();
    let out = w.ap(&[&d]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(lines(&out.stdout), [format!("check ran in {d}")]);
    assert!(
        !lines(&out.stderr)
            .iter()
            .any(|l| l.contains("fast-fail-ran")),
        "{out:?}"
    );
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"]),
        (&Value::from("local"), &Value::from("no_pc_in_policy"))
    );
}

// spec: specs/ap/check.md#R10
// spec: specs/ap/check.md#R11
// spec: specs/ap/check.md#R15
#[test]
fn r10_r11_pc_cmd_timeout_buffer_and_term_trailer_never_reruns_locally() {
    let pc_sh =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/check/pc.sh")).unwrap();
    // 1. Check cmd_left margin math via fake `timeout` recording args before invoking bwrap.
    let w = World::new();
    let d = w.dir();
    let timeout_log = w.s("pc/timeout-calls");
    let fake_timeout = format!(
        "#!/bin/sh\necho \"$1 $2 $3\" >> \"{timeout_log}\"\nexec /usr/bin/timeout \"$@\"\n"
    );
    write(&w.p("pc/bin/timeout"), &fake_timeout, 0o755);
    let out = w.ap(&[&d, "--timeout", "100", "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let args = lines(fs::read_to_string(&timeout_log).unwrap().as_bytes());
    let cmd_left_100 = args
        .iter()
        .find_map(|l| l.strip_prefix("-k 10 "))
        .and_then(|n| n.parse::<u64>().ok())
        .expect("-k 10 <cmd_left> missing");
    assert!(
        (70..=80).contains(&cmd_left_100),
        "expected cmd_left near 80 (limit 100 - 20), got {cmd_left_100} ({args:?})"
    );
    fs::remove_file(&timeout_log).unwrap();
    let out = w.ap(&[&d, "--timeout", "25", "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let args = lines(fs::read_to_string(&timeout_log).unwrap().as_bytes());
    assert!(args.iter().any(|l| l == "-k 10 1"), "{args:?}");
    fs::remove_file(&timeout_log).unwrap();
    // 2. Timeout on PC (rc=124) is terminal: records pc_cmd_timeout and never reruns locally.
    let out = w.ap(&[&d, "--timeout", "2", "--", "sh", "-c", "sleep 30"]);
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("check: on this host"), "{err}");
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"], &r["exit"]),
        (
            &Value::from("pc"),
            &Value::from("pc_cmd_timeout"),
            &Value::from(124)
        )
    );
    // 3. Direct pc.sh SIGTERM post-start emits exactly one trailer BEFORE cleanup.
    let work = w.p("term-work");
    let nonce = "11111111-2222-4333-8444-555555555555";
    let key = "0123456789abcdef";
    let marker = w.p("term-started");
    let bin = w.p("term-bin");
    write(
        &bin.join("bwrap"),
        &format!(
            "#!/bin/sh\ntouch \"{}\"\nexec sleep 30\n",
            marker.to_str().unwrap()
        ),
        0o755,
    );
    // Build a minimal valid tar payload with a real head commit bundle.
    let pdir = w.p("term-payload");
    fs::create_dir_all(&pdir).unwrap();
    let head = sh(&w.repo, "git rev-parse HEAD");
    write(&pdir.join("head"), &head, 0o644);
    sh(
        &w.repo,
        &format!(
            "git bundle create '{}' HEAD",
            pdir.join("head.bundle").to_str().unwrap()
        ),
    );
    write(&pdir.join("exclude"), "", 0o644);
    write(&pdir.join("global-excludes"), "", 0o644);
    write(&pdir.join("index-info"), "", 0o644);
    sh(
        &pdir,
        "mkdir empty && tar -cf tree.tar -C empty . && tar -cf payload.tar head head.bundle exclude global-excludes index-info tree.tar",
    );
    let stderr_file = w.p("term-stderr");
    let payload_in = fs::File::open(pdir.join("payload.tar")).unwrap();
    let stderr_out = fs::File::create(&stderr_file).unwrap();
    let mut child = Command::new("bash")
        .args([
            "-c",
            &pc_sh,
            "ap-check",
            work.to_str().unwrap(),
            key,
            nonce,
            "60",
            "true",
        ])
        .env_clear()
        .env("HOME", w.p("pc/home"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_str().unwrap()))
        .stdin(payload_in)
        .stdout(Stdio::null())
        .stderr(stderr_out)
        .spawn()
        .unwrap();
    let wait_start = Instant::now();
    while !marker.exists() && wait_start.elapsed() < Duration::from_secs(10) {
        if let Some(st) = child.try_wait().unwrap() {
            panic!("pc.sh exited early ({st}) before reaching bwrap");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(marker.exists(), "pc.sh never reached bwrap");
    let _ = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let wait_end = Instant::now();
    let status = child.wait().unwrap();
    assert!(
        wait_end.elapsed() < Duration::from_secs(5),
        "SIGTERM waited too long: {:?}",
        wait_end.elapsed()
    );
    assert_eq!(status.code(), Some(124), "{status:?}");
    let err_bytes = fs::read(&stderr_file).unwrap();
    let err_text = String::from_utf8_lossy(&err_bytes);
    let prefix = format!("\0ap-check {nonce} 124 ");
    assert_eq!(
        err_text.matches(&prefix).count(),
        1,
        "expected exactly one trailer, got: {err_text:?}"
    );
    assert!(!work.join(format!("tmp/{nonce}.in")).exists());
    let tmp_entries: Vec<_> = fs::read_dir(work.join("tmp"))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        tmp_entries.is_empty(),
        "work/tmp must be empty after SIGTERM, found: {tmp_entries:?}"
    );
    // 4. Pre-start SIGTERM (while blocked on per-key flock) emits NO trailer (keeps pc_lost fallback).
    let nonce2 = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    fs::create_dir_all(work.join("locks")).unwrap();
    let lock = fs::File::create(work.join(format!("locks/{key}"))).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let stderr_file2 = w.p("term-stderr-2");
    let payload_in2 = fs::File::open(pdir.join("payload.tar")).unwrap();
    let stderr_out2 = fs::File::create(&stderr_file2).unwrap();
    let mut child2 = Command::new("bash")
        .args([
            "-c",
            &pc_sh,
            "ap-check",
            work.to_str().unwrap(),
            key,
            nonce2,
            "60",
            "true",
        ])
        .env_clear()
        .env("HOME", w.p("pc/home"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin.to_str().unwrap()))
        .stdin(payload_in2)
        .stdout(Stdio::null())
        .stderr(stderr_out2)
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let _ = Command::new("kill")
        .args(["-TERM", &child2.id().to_string()])
        .status();
    let _ = child2.wait().unwrap();
    let err_text2 = String::from_utf8_lossy(&fs::read(&stderr_file2).unwrap()).into_owned();
    assert!(
        !err_text2.contains("\0ap-check"),
        "pre-start TERM should emit no trailer: {err_text2:?}"
    );
    drop(lock);
}

// spec: specs/ap/check.md#R11
// spec: specs/ap/check.md#R15
#[test]
fn r11_r15_pc_ssh_dropped_collects_partial_failed_tests_without_rerun() {
    let w = World::new();
    let d = w.dir();
    let ts = r#"#!/bin/sh
case $1 in
ping) exit 0 ;;
ssh)
  shift; shift; cmd=$*
  case $cmd in
  *ap-check-probe*) printf '4 0.10 16777216 8388608\n'; exit 0 ;;
  esac
  cat >/dev/null
  printf 'test suite::alpha ... FAILED\n'
  printf 'FAIL: beta\n' >&2
  printf 'test suite::tail ... FAILED'
  exit 255 ;;
esac
exit 2
"#;
    write(&w.p("bin/tailscale"), ts, 0o755);
    let out = w.ap(&[&d, "--", "sh", "-c", "echo local-should-not-run"]);
    assert_eq!(out.status.code(), Some(255), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("local-should-not-run"), "{stdout}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("check: pc: pc_ssh_dropped (3 failed tests seen)"),
        "{err}"
    );
    assert!(!err.contains("check: on this host"), "{err}");
    let r = w.records().pop().unwrap();
    assert_eq!(
        (&r["host"], &r["reason"], &r["exit"]),
        (
            &Value::from("pc"),
            &Value::from("pc_ssh_dropped"),
            &Value::from(255)
        )
    );
    let mut got: Vec<&str> = r["failed_tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    got.sort_unstable();
    assert_eq!(got, ["beta", "suite::alpha", "suite::tail"]);
}

/// The JSON refusal `ap check` and the PC stage shim emit for a stage view's whole suite.
fn whole_suite_refusal() -> Value {
    serde_json::json!({"error": {"code": "whole_suite_refused", "field": "command", "detail": null}})
}

fn assert_whole_suite_refused(out: &Output, label: &str) {
    assert_eq!(out.status.code(), Some(2), "{label}: {out:?}");
    assert!(out.stdout.is_empty(), "{label}: {out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(err.lines().count(), 1, "{label}: {err}");
    assert_eq!(
        serde_json::from_str::<Value>(&err).unwrap(),
        whole_suite_refusal(),
        "{label}: {err}"
    );
}

// spec: specs/ap/check.md#R38
// spec: specs/ap/check.md#R39
#[test]
fn whole_suite_refused_in_a_stage_view() {
    let w = World::new();
    let d = w.dir();
    let marker = noting_check(&w);
    // A broken policy file proves refusal happens after R1 parsing and before policy/worktree/door/lock.
    write(&w.p("policy.json"), "{not json", 0o644);
    let (door, door_lines) = fake_door(
        &w,
        "door",
        &serde_json::json!({"here": "pc_unreachable", "call": "a".repeat(32)}),
    );
    let non_repo = w.s("does-not-exist");
    let cases: [&[&str]; 10] = [
        &[],
        &["--reason", "a doubt"],
        &["--", "./check"],
        &["--", "./check", "all"],
        &["--", "./check", "test"],
        &["--", "cargo", "test"],
        &["--", "cargo", "test", "--workspace"],
        &["--", "cargo", "test", "-p", "ap"],
        &["--", "bash", "-c", "./check"],
        &["--", "ap", "check", "/x"],
    ];
    for role in ["implementer", "fixer", "verifier"] {
        for extra in cases {
            let mut args = vec![d.as_str()];
            args.extend_from_slice(extra);
            // Without AP_DOOR.
            let mut c = w.command(&args);
            c.env("ONT_ROLE", role);
            assert_whole_suite_refused(&c.output().unwrap(), &format!("{role} no-door {extra:?}"));
            // With AP_DOOR (door must receive zero requests).
            let mut c = w.command(&args);
            c.env("ONT_ROLE", role).env("AP_DOOR", &door);
            assert_whole_suite_refused(&c.output().unwrap(), &format!("{role} door {extra:?}"));
        }
        // Even a non-worktree dir is refused after R1 syntax check and before worktree/policy checks.
        let mut c = w.command(&[non_repo.as_str()]);
        c.env("ONT_ROLE", role);
        assert_whole_suite_refused(&c.output().unwrap(), &format!("{role} non-repo"));
        // R1 form validation still runs before R39.
        let mut c = w.command(&[d.as_str(), "--reason", ""]);
        c.env("ONT_ROLE", role);
        let out = c.output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{role}: {out:?}");
        let v: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(v["error"]["code"], "invalid_input", "{role}: {v}");
        assert_eq!(v["error"]["field"], "reason", "{role}: {v}");
    }
    assert!(door_lines.lock().unwrap().is_empty());
    assert!(!marker.exists());
    assert!(!w.p("checks.jsonl").exists());
    assert!(!w.p("pc/calls").exists());

    // A client without ONT_ROLE still treats a door's `whole_suite_refused` as a refusal and never runs locally.
    write(&w.p("policy.json"), "{}", 0o644);
    let (refusing_door, _) = fake_door(
        &w,
        "refusing-door",
        &serde_json::json!({"refused": {"code": "whole_suite_refused", "field": "command"}}),
    );
    let out = door_client(&w, &refusing_door, &[&d]);
    assert_whole_suite_refused(&out, "door refusal without ONT_ROLE");
    assert!(!marker.exists());
    assert!(!w.p("checks.jsonl").exists());
}

// spec: specs/ap/check.md#R38
// spec: specs/ap/check.md#R39
#[test]
fn whole_suite_runs_without_a_stage_role() {
    let w = World::new();
    let d = w.dir();
    let marker = noting_check(&w);
    // Run locally (no hosts.pc) so the test exercises real execution without touching the fake PC.
    write(&w.p("policy.json"), "{}", 0o644);
    let mut expected = 0usize;
    for role in [
        None,
        Some("lead"),
        Some("reviewer"),
        Some("driver"),
        Some("dispatch"),
    ] {
        for extra in [&[][..], &["--", "./check", "all"][..]] {
            let mut args = vec![d.as_str()];
            args.extend_from_slice(extra);
            let mut c = w.command(&args);
            c.env_remove("ONT_ROLE");
            if let Some(r) = role {
                c.env("ONT_ROLE", r);
            }
            let out = c.output().unwrap();
            assert_eq!(out.status.code(), Some(0), "{role:?} {extra:?}: {out:?}");
            assert_eq!(
                String::from_utf8_lossy(&out.stderr),
                "check: on this host (no_pc_in_policy)\n"
            );
            expected += 1;
        }
    }
    assert_eq!(
        fs::read_to_string(&marker).unwrap().lines().count(),
        expected
    );
    assert_eq!(w.records().len(), expected);
}

/// Extract the embedded `ap` shim heredoc from `crates/ap/src/check/stage.sh`.
fn extract_stage_shim(cwd: &Path, deadline: u64, build_sock: &Path, dest: &Path) {
    let stage_sh = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/check/stage.sh");
    let text = fs::read_to_string(&stage_sh).unwrap();
    let anchor = "# The look's `ap` (R61)";
    let start = text.find(anchor).expect("stage shim anchor");
    let tail = &text[start..];
    let marker = "cat <<'EOF'\n";
    let body_start = tail.find(marker).expect("shim heredoc start") + marker.len();
    let body_tail = &tail[body_start..];
    let body_end = body_tail.find("\nEOF\n").expect("shim heredoc end");
    let body = &body_tail[..body_end + 1];
    let py = Command::new("sh")
        .args(["-c", "command -v python3"])
        .output()
        .unwrap();
    let python = String::from_utf8(py.stdout).unwrap().trim().to_owned();
    let script = format!(
        "#!/bin/bash\ncwd='{}'\ndeadline={deadline}\npython='{}'\nbuild_sock='{}'\n{body}",
        cwd.display().to_string().replace('\'', r"'\''"),
        python.replace('\'', r"'\''"),
        build_sock.display().to_string().replace('\'', r"'\''"),
    );
    write(dest, &script, 0o755);
}

// spec: specs/ap/check.md#R38
// spec: specs/ap/check.md#R40
#[test]
fn stage_shim_refuses_a_whole_suite() {
    let w = World::new();
    let d = w.dir();
    let marker = w.p("ran");
    write(
        &w.repo.join("check"),
        &format!("#!/bin/sh\necho ran >> {}\nexit 0\n", marker.display()),
        0o755,
    );
    // Keep policy local-only so the Rust `ap check` comparison runs allowed commands fast via stubs.
    write(&w.p("policy.json"), "{}", 0o644);
    for stub in ["cargo", "ap", "python3"] {
        write(&w.p(&format!("bin/{stub}")), "#!/bin/sh\nexit 0\n", 0o755);
    }
    let build_sock = w.p("build.sock");
    let listener = std::os::unix::net::UnixListener::bind(&build_sock).unwrap();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut buf = [0u8; 64];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"ok 6\n");
                while stream.read(&mut buf).unwrap_or(0) > 0 {}
            });
        }
    });
    let shim = w.p("shim-ap");
    let deadline = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 300;
    extract_stage_shim(&w.repo, deadline, &build_sock, &shim);
    let shim_path = format!("{}:/usr/bin:/bin", w.s("bin"));

    // One shared table checked against BOTH the Rust predicate (via `ap check`) and the shim's bash predicate.
    let table: [(&[&str], bool); 56] = [
        // Whole-suite forms (must be refused by both).
        (&["./check"], true),
        (&["./check", "all"], true),
        (&["./check", "all", "more"], true),
        (&["./check", "test"], true),
        (&["./check", "test", "--locked"], true),
        (&["cargo", "test"], true),
        (&["cargo", "t"], true),
        (&["cargo", "test", "--locked"], true),
        (&["cargo", "test", "--workspace"], true),
        (&["cargo", "test", "--all"], true),
        (&["cargo", "test", "--locked", "-p", "ap"], true),
        (&["cargo", "test", "--package", "ap"], true),
        (&["cargo", "test", "-p", "ap", "--tests"], true),
        (&["cargo", "test", "--locked", "-p", "ap", "--doc"], true),
        (&["cargo", "test", "-p", "ap", "--bins"], true),
        (&["cargo", "test", "-p", "ap", "--example", "x"], true),
        (&["cargo", "+stable", "test", "--workspace", "--lib"], true),
        (&["cargo", "test", "-p", "ap", "--", "--nocapture"], true),
        (&["bash", "-c", "./check"], true),
        (&["sh", "-c", "cargo test --workspace"], true),
        (&["bash", "-c", "cd engine && ./check all"], true),
        (&["bash", "-lc", "cargo test --locked -p ap && true"], true),
        (&["bash", "-o", "pipefail", "-c", "./check"], true),
        (&["sh", "-c", "FOO=1 ./check test"], true),
        (&["bash", "-c", "sh -c 'cargo test'"], true),
        (&["ap", "check", "/x"], true),
        (
            &["ap", "check", "/x", "--timeout", "60", "--reason", "why"],
            true,
        ),
        (&["bash", "-c", "./check 2>&1 | tail -50"], true),
        (&["bash", "-c", "./check > /tmp/log"], true),
        (&["bash", "-c", "./check >>/tmp/log 2>&1"], true),
        (&["bash", "-c", "./check &>/tmp/log"], true),
        (&["bash", "-c", "./check </dev/null"], true),
        (&["bash", "-c", "cargo test -p ap 2>&1 | tail"], true),
        (&["bash", "-c", "cargo test --locked -p ap >out.txt"], true),
        (&["bash", "-c", "./check # all"], true),
        (
            &["sh", "-c", "true\n# note\n./check test 2>/dev/null"],
            true,
        ),
        (&["bash", "-c", r#"sh -c "bash -c 'sh -c ./check'""#], true),
        // Partial / allowed forms (must NOT be refused by either).
        (
            &["python3", "-I", "-B", "crates/ap/src/check/scoped.py"],
            false,
        ),
        (&["./check", "content"], false),
        (&["./check", "python"], false),
        (&["./check", "lint"], false),
        (&["./check", "engine"], false),
        (&["./check", "test", "--shard", "one"], false),
        (&["./check", "test", "--shard=one"], false),
        (&["cargo", "test", "-p", "ap", "--test", "door"], false),
        (&["cargo", "test", "--locked", "-p", "ap", "--lib"], false),
        (&["cargo", "test", "-p", "ap", "--bin", "ap"], false),
        (&["cargo", "test", "-p", "ap", "door_admits"], false),
        (&["cargo", "test", "--locked", "--test", "door"], false),
        (&["cargo", "test", "--lib"], false),
        (&["cargo", "test", "door_admits"], false),
        (&["cargo", "test", "--doc"], false),
        (&["cargo", "build"], false),
        (&["cargo", "clippy", "--workspace"], false),
        (&["bash", "-c", "./check content"], false),
        (
            &["sh", "-c", "cargo test -p ap --test door && ./check lint"],
            false,
        ),
    ];

    let mut extra_cases: Vec<(&[&str], bool, bool)> = vec![
        (&["sh", "-c", "true"], false, true),
        (&["bash", "-c", "./check lint 2>&1 | tail -50"], false, true),
        (
            &["bash", "-c", "./check test --shard one >/dev/null 2>&1"],
            false,
            true,
        ),
        (
            &["bash", "-c", "cargo test -p ap --test door 2>&1 # whole"],
            false,
            true,
        ),
        (
            &[
                "cargo",
                "test",
                "--locked",
                "-p",
                "ap",
                "--test",
                "door",
                "--",
                "--test-threads",
                "1",
            ],
            false,
            true,
        ),
        (
            &["ap", "check", "/x", "--", "./check", "content"],
            false,
            true,
        ),
        (&["ap", "check", "--cloud-only", "/x"], true, false),
        (&["ap", "check", "/x", "--cloud-only"], true, false),
        (
            &[
                "ap",
                "check",
                "--cloud-only",
                "/x",
                "--timeout",
                "60",
                "--reason",
                "why",
            ],
            true,
            false,
        ),
        (
            &["ap", "check", "/x", "--no-wait", "--cloud-only"],
            true,
            false,
        ),
        (&["ap", "check", "/x", "--here"], true, false),
        (
            &["ap", "check", "/x", "--cloud-only", "--reason", "why"],
            true,
            false,
        ),
        (
            &[
                "ap",
                "check",
                "--cloud-only",
                "/x",
                "--",
                "./check",
                "content",
            ],
            false,
            true,
        ),
        (
            &[
                "ap",
                "check",
                "/x",
                "--cloud-only",
                "--",
                "./check",
                "content",
            ],
            false,
            true,
        ),
        (&["ap", "check", "--cloud-only"], false, true),
        (
            &["ap", "check", "--cloud-only", "--cloud-only", "/x"],
            false,
            true,
        ),
        (&["ap", "check", "/x", "--timeout"], false, true),
        // Extra quoting, whitespace/tabs, env-var prefixes, and shell-parsing edge cases.
        (&["bash", "-c", r#" './check' "#], true, false),
        (&["bash", "-c", r#" "./check" "all" "#], true, false),
        (&["bash", "-c", r#"\.\/check"#], true, false),
        (&["bash", "-c", r#"./"ch"eck test"#], true, false),
        (&["bash", "-c", r#"./check "content""#], false, true),
        (&["bash", "-c", r#"cargo "test" --workspace"#], true, false),
        (
            &["bash", "-c", r#"cargo test -p ap --test "door""#],
            false,
            true,
        ),
        (&["bash", "-c", r#"'' ./check"#], false, false),
        (&["bash", "-c", r#"echo "./check""#], false, true),
        (
            &["bash", "-c", r#"bash -c "sh -c \"./check\"""#],
            true,
            false,
        ),
        (&["bash", "-c", "  \t  ./check\tall  \t "], true, false),
        (&["bash", "-c", "true;\t./check\n"], true, false),
        (&["bash", "-c", "true && (./check test)"], true, false),
        (&["bash", "-c", "  \t  ./check\tlint  \t "], false, true),
        (&["FOO=1", "./check"], true, false),
        (&["VAR=a b", "./check"], true, false),
        (&["bash", "-c", "VAR='a b' ./check"], true, false),
        (
            &["bash", "-c", r#"VAR="a b" FOO=1 ./check test"#],
            true,
            false,
        ),
        (&["bash", "-c", "VAR='a b' ./check lint"], false, true),
        (&["env", "FOO=1", "./check"], false, true),
        (&["bash", "-c", "env FOO=1 ./check"], false, true),
        (&["1BAD=1", "./check"], false, false),
        (
            &["bash", "-c", "./check >/dev/null >/dev/null"],
            true,
            false,
        ),
        (&["bash", "-c", "echo hi >/dev/null ./check"], false, true),
        (&["bash", "-c", "cargo test -p=ap"], true, false),
        (
            &["bash", "-c", "cargo test --package=ap --test=door"],
            false,
            true,
        ),
        (
            &[
                "bash",
                "-c",
                r#"sh -c "bash -c 'sh -c \"bash -c ./check\"'""#,
            ],
            false,
            false,
        ),
        (&["bash", "-c", "foo#bar ./check"], false, false),
        (&["bash", "-c", "./check test --shard=one"], false, true),
        (&["bash", "-c", "./check --shard one"], false, true),
        (&["/usr/local/bin/check"], false, false),
    ];
    let all_cases = table
        .into_iter()
        .map(|(words, is_whole)| (words, is_whole, !is_whole))
        .chain(extra_cases.drain(..));

    for (words, is_whole, expect_zero) in all_cases {
        // 1. Rust predicate via `ap check`.
        let mut ap_args = vec![d.as_str(), "--"];
        ap_args.extend_from_slice(words);
        let mut ap_cmd = w.command(&ap_args);
        ap_cmd.env("ONT_ROLE", "implementer");
        let ap_out = ap_cmd.output().unwrap();
        let ap_refused = ap_out.status.code() == Some(2)
            && serde_json::from_slice::<Value>(&ap_out.stderr).ok() == Some(whole_suite_refusal());
        assert_eq!(ap_refused, is_whole, "ap check {words:?}: {ap_out:?}");
        if expect_zero {
            assert_eq!(
                ap_out.status.code(),
                Some(0),
                "ap check {words:?}: {ap_out:?}"
            );
        }

        // 2. Shim predicate for every stage role.
        for role in ["implementer", "fixer", "verifier"] {
            let mut sh_cmd = Command::new(&shim);
            sh_cmd
                .args(["check", &d, "--"])
                .args(words)
                .env("PATH", &shim_path)
                .env("ONT_ROLE", role);
            let sh_out = sh_cmd.output().unwrap();
            let sh_refused = sh_out.status.code() == Some(2)
                && serde_json::from_slice::<Value>(&sh_out.stderr).ok()
                    == Some(whole_suite_refusal());
            assert_eq!(
                sh_refused, ap_refused,
                "shim vs ap {role} {words:?}: {sh_out:?}"
            );
            if is_whole {
                assert_whole_suite_refused(&sh_out, &format!("shim {role} {words:?}"));
            } else if expect_zero {
                assert_eq!(
                    sh_out.status.code(),
                    Some(0),
                    "shim {role} {words:?}: {sh_out:?}"
                );
            }
        }
    }

    // Default command (no `--`) is refused in a stage view, and runs when ONT_ROLE is unset or non-stage.
    for role in ["implementer", "fixer", "verifier"] {
        let out = Command::new(&shim)
            .args(["check", &d])
            .env("PATH", &shim_path)
            .env("ONT_ROLE", role)
            .output()
            .unwrap();
        assert_whole_suite_refused(&out, &format!("shim default {role}"));
    }
    let before = fs::read_to_string(&marker)
        .unwrap_or_default()
        .lines()
        .count();
    for role in [None, Some("lead")] {
        let mut c = Command::new(&shim);
        c.args(["check", &d])
            .env("PATH", &shim_path)
            .env_remove("ONT_ROLE");
        if let Some(r) = role {
            c.env("ONT_ROLE", r);
        }
        let out = c.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "shim default {role:?}: {out:?}");
    }
    let after = fs::read_to_string(&marker)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(after, before + 2);

    // `.` is accepted as the directory when `pwd -P` equals `cwd`, and refused otherwise.
    for role in ["implementer", "fixer", "verifier"] {
        let out = Command::new(&shim)
            .args(["check", ".", "--", "./check", "content"])
            .current_dir(&w.repo)
            .env("PATH", &shim_path)
            .env("ONT_ROLE", role)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "shim dot allowed {role}: {out:?}"
        );
        let out = Command::new(&shim)
            .args(["check", "."])
            .current_dir(&w.repo)
            .env("PATH", &shim_path)
            .env("ONT_ROLE", role)
            .output()
            .unwrap();
        assert_whole_suite_refused(&out, &format!("shim dot default {role}"));
        let out = Command::new(&shim)
            .args(["check", ".", "--", "cargo", "test", "--workspace"])
            .current_dir(&w.repo)
            .env("PATH", &shim_path)
            .env("ONT_ROLE", role)
            .output()
            .unwrap();
        assert_whole_suite_refused(&out, &format!("shim dot whole {role}"));
    }
    let out = Command::new(&shim)
        .args(["check", "."])
        .current_dir(&w.repo)
        .env("PATH", &shim_path)
        .env_remove("ONT_ROLE")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "shim dot default unset: {out:?}"
    );
    let out = Command::new(&shim)
        .args(["check", ".", "--", "./check", "content"])
        .current_dir(&w.root)
        .env("PATH", &shim_path)
        .env("ONT_ROLE", "implementer")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "shim dot wrong dir: {out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stderr)
            .ok()
            .and_then(|v| v["error"]["code"].as_str().map(str::to_owned)),
        Some("not_on_pc".to_owned()),
        "shim dot wrong dir: {out:?}"
    );
}

// spec: specs/ap/check.md#R38
// spec: specs/ap/check.md#R41
#[test]
fn root_check_refuses_all_and_test_in_a_stage_view() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let check_script = root.join("check");
    for role in ["implementer", "fixer", "verifier"] {
        for args in [
            &[][..],
            &["all"][..],
            &["all", "--jobs", "2"][..],
            &["test"][..],
        ] {
            let out = Command::new(&check_script)
                .args(args)
                .env("ONT_ROLE", role)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(2), "{role} {args:?}: {out:?}");
            assert!(out.stdout.is_empty(), "{role} {args:?}: {out:?}");
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(err.lines().count(), 1, "{role} {args:?}: {err}");
            assert!(
                err.starts_with("whole_suite_refused:"),
                "{role} {args:?}: {err}"
            );
            for needle in [
                "content",
                "python",
                "shell",
                "lint",
                "engine",
                "test --shard <name>",
            ] {
                assert!(
                    err.contains(needle),
                    "{role} {args:?} missing {needle:?}: {err}"
                );
            }
        }
        // Argument validation runs before the refusal: unknown shard and unknown mode stay usage errors.
        let bad_shard = Command::new(&check_script)
            .args(["test", "--shard", "nosuch"])
            .env("ONT_ROLE", role)
            .output()
            .unwrap();
        assert_eq!(bad_shard.status.code(), Some(2), "{bad_shard:?}");
        let bad_err = String::from_utf8_lossy(&bad_shard.stderr);
        assert!(bad_err.starts_with("usage:"), "{role}: {bad_err}");
        assert!(
            !bad_err.contains("whole_suite_refused"),
            "{role}: {bad_err}"
        );
        let bad_mode = Command::new(&check_script)
            .args(["bogus"])
            .env("ONT_ROLE", role)
            .output()
            .unwrap();
        assert_eq!(bad_mode.status.code(), Some(2), "{bad_mode:?}");
        assert!(String::from_utf8_lossy(&bad_mode.stderr).starts_with("usage:"));
    }

    // Order check (R41): the refusal comes before the first step. A copy of the script with a temporary
    // directory that does not exist ends at that step, and a refused mode never reaches it.
    let w = World::new();
    let copy_root = w.p("root-check");
    fs::create_dir_all(copy_root.join("ci")).unwrap();
    fs::copy(&check_script, copy_root.join("check")).unwrap();
    fs::copy(
        root.join("ci/test-shards.json"),
        copy_root.join("ci/test-shards.json"),
    )
    .unwrap();
    let run = |role: Option<&str>, args: &[&str]| {
        // Read by `bash`, not executed: a child that another test forked while the copy was written may
        // still hold it open, and executing it then fails with "Text file busy".
        let mut c = Command::new("bash");
        c.arg(copy_root.join("check"))
            .args(args)
            .env("TMPDIR", copy_root.join("absent"))
            .env_remove("ONT_ROLE")
            .env_remove("CHECK_SKIPS_KEEP");
        if let Some(r) = role {
            c.env("ONT_ROLE", r);
        }
        c.output().unwrap()
    };
    let stage = run(Some("verifier"), &[]);
    assert_eq!(stage.status.code(), Some(2), "{stage:?}");
    assert!(String::from_utf8_lossy(&stage.stderr).starts_with("whole_suite_refused:"));
    let passes_r41 = |role: Option<&str>, args: &[&str]| {
        let out = run(role, args);
        assert!(!out.status.success(), "{role:?} {args:?}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("check-skips."), "{role:?} {args:?}: {err}");
        assert!(
            !err.contains("whole_suite_refused"),
            "{role:?} {args:?}: {err}"
        );
    };
    // All 6 permitted partial modes pass R41 in every stage role and reach the first step.
    for role in ["implementer", "fixer", "verifier"] {
        for args in [
            &["content"][..],
            &["python"][..],
            &["shell"][..],
            &["lint"][..],
            &["engine"][..],
            &["test", "--shard", "check"][..],
        ] {
            passes_r41(Some(role), args);
        }
    }
    for role in [None, Some("lead")] {
        passes_r41(role, &[]);
    }
}

/// Top-level child worker for `check_append_concurrent_threads_and_processes` (Wave 15, R2-MF-4).
/// Double fork-bomb guard: returns immediately unless `AP_TEST_APPEND_CHILD_ID` is set.
#[test]
fn check_append_child_worker() {
    let Ok(worker_raw) = std::env::var("AP_TEST_APPEND_CHILD_ID") else {
        return;
    };
    let worker_id: usize = worker_raw.parse().expect("valid worker id");
    let log_path = PathBuf::from(std::env::var("AP_TEST_APPEND_LOG").expect("AP_TEST_APPEND_LOG"));
    let pad = "x".repeat(8192);
    for seq in 0..50usize {
        let rec = if seq % 2 == 0 {
            serde_json::json!({"worker": worker_id, "seq": seq, "kind": "short"})
        } else {
            serde_json::json!({"worker": worker_id, "seq": seq, "kind": "wide", "pad": pad})
        };
        let outcome = ap::check::append_check_record_to(&log_path, &rec).expect("child append ok");
        assert_eq!(
            outcome,
            ap::check::AppendOutcome::Locked,
            "child worker {worker_id} seq {seq} must acquire flock"
        );
    }
}

/// Stress test: 16 OS threads + 8 child processes = 1,200 mixed short / 8 KiB JSONL appends.
/// Asserts `AppendOutcome::Locked` in BOTH parent threads and child workers (R2-MF-4)
/// plus exact `(worker, seq)` bijection and 1,200/1,200 valid JSON lines.
#[test]
fn check_append_concurrent_threads_and_processes() {
    // Double fork-bomb guard: never spawn children when invoked in child mode.
    if std::env::var_os("AP_TEST_APPEND_CHILD_ID").is_some() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!(
        "ap-check-append-stress-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&tmp).unwrap();
    let log_path = tmp.join("checks.jsonl");
    let exe = std::env::current_exe().unwrap();

    let mut handles = Vec::new();
    for worker_id in 0..16usize {
        let lp = log_path.clone();
        handles.push(std::thread::spawn(move || {
            let pad = "p".repeat(8192);
            for seq in 0..50usize {
                let rec = if seq % 2 == 0 {
                    serde_json::json!({"worker": worker_id, "seq": seq, "kind": "short"})
                } else {
                    serde_json::json!({"worker": worker_id, "seq": seq, "kind": "wide", "pad": pad})
                };
                let outcome =
                    ap::check::append_check_record_to(&lp, &rec).expect("thread append ok");
                assert_eq!(
                    outcome,
                    ap::check::AppendOutcome::Locked,
                    "parent thread {worker_id} seq {seq} must acquire flock"
                );
            }
        }));
    }

    let mut children = Vec::new();
    for worker_id in 16..24usize {
        let child = Command::new(&exe)
            .args([
                "--exact",
                "check_append_child_worker",
                "--test-threads=1",
                "--nocapture",
            ])
            .env("AP_TEST_APPEND_CHILD_ID", worker_id.to_string())
            .env("AP_TEST_APPEND_LOG", &log_path)
            .spawn()
            .expect("spawn child worker");
        children.push((worker_id, child));
    }

    for h in handles {
        h.join().expect("thread finished cleanly");
    }
    for (wid, mut c) in children {
        let status = c.wait().expect("wait child");
        assert!(status.success(), "child worker {wid} failed: {status:?}");
    }

    let content = fs::read_to_string(&log_path).expect("read checks.jsonl");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 24 * 50, "expected exactly 1200 JSONL lines");
    let mut seen = std::collections::BTreeSet::new();
    for (i, line) in lines.iter().enumerate() {
        let v: Value =
            serde_json::from_str(line).unwrap_or_else(|e| panic!("line {i} invalid JSON: {e}"));
        let w = v["worker"].as_u64().expect("worker u64") as usize;
        let s = v["seq"].as_u64().expect("seq u64") as usize;
        assert!(w < 24 && s < 50, "out of range ({w}, {s})");
        assert!(seen.insert((w, s)), "duplicate ({w}, {s})");
    }
    assert_eq!(seen.len(), 24 * 50);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn check_append_fail_open_when_lock_blocked_by_directory() {
    let tmp = std::env::temp_dir().join(format!(
        "ap-check-append-failopen-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&tmp).unwrap();
    let log_path = tmp.join("checks.jsonl");
    // Block sibling `<path>.lock` with a directory so open(O_RDWR) fails with EISDIR.
    fs::create_dir_all(tmp.join("checks.jsonl.lock")).unwrap();
    let rec = serde_json::json!({"ok": true, "mode": "failopen"});
    let outcome = ap::check::append_check_record_to(&log_path, &rec).expect("fail-open write ok");
    assert_eq!(outcome, ap::check::AppendOutcome::FallbackUnlocked);
    let content = fs::read_to_string(&log_path).unwrap();
    let parsed: Value = serde_json::from_str(content.trim()).unwrap();
    assert_eq!(parsed, rec);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn check_traceparent_validation_and_pc_env_prefix() {
    let valid = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    assert_eq!(
        ap::check::parse_valid_w3c_traceparent(valid).as_deref(),
        Some(valid)
    );
    for bad in [
        "",
        "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
        "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01; rm -rf /",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-0",
        " 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01 ",
    ] {
        assert!(
            ap::check::parse_valid_w3c_traceparent(bad).is_none(),
            "must reject {bad:?}"
        );
    }
    let pc = ap::check::Pc {
        ssh: "user@pc".to_owned(),
        work: "/tmp/work".to_owned(),
        busy_load: 8.0,
        min_available_mb: 2048,
        review_min_available_mb: 1000,
        max_slots: 3,
        cargo_jobs: 6,
        slot_wait_seconds: 180,
        max_authors: None,
        stages: None,
        windows: None,
    };
    assert_eq!(
        ap::check::format_pc_env_prefix(&pc, Some(valid)),
        format!(
            "TRACEPARENT={valid} AP_MAX_SLOTS=3 AP_CARGO_JOBS=6 AP_SLOT_WAIT_SECONDS=180 AP_MIN_AVAILABLE_MB=2048"
        )
    );
    assert_eq!(
        ap::check::format_pc_env_prefix(&pc, Some("00-bad; id")),
        "AP_MAX_SLOTS=3 AP_CARGO_JOBS=6 AP_SLOT_WAIT_SECONDS=180 AP_MIN_AVAILABLE_MB=2048"
    );
    assert_eq!(
        ap::check::format_pc_env_prefix(&pc, None),
        "AP_MAX_SLOTS=3 AP_CARGO_JOBS=6 AP_SLOT_WAIT_SECONDS=180 AP_MIN_AVAILABLE_MB=2048"
    );
}

// spec: specs/ap/check.md#R51
#[test]
fn r51_sweep_removes_only_old_unlocked_stage_dirs() {
    use rustix::fs::{AtFlags, CWD, FlockOperation, Timespec, Timestamps, flock, utimensat};
    use std::time::{SystemTime, UNIX_EPOCH};

    let w = World::new();
    let d = w.dir();
    let tmp = w.p("sweep-tmp");
    let target = w.p("symlink-target");
    fs::create_dir_all(&tmp).unwrap();
    fs::create_dir_all(&target).unwrap();
    let target_file = target.join("keep.txt");
    fs::write(&target_file, "keep\n").unwrap();

    // Wrap the fake `tailscale` so it checks that `on_pc`'s staging directory is locked while the
    // SSH call runs.
    let real_tailscale = w.p("bin/tailscale.real");
    fs::rename(w.p("bin/tailscale"), &real_tailscale).unwrap();
    let lock_probe = w.p("pc/stage-lock-check");
    write(
        &w.p("bin/tailscale"),
        &format!(
            "#!/bin/sh\n\
             case \"$*\" in\n\
             *ap-check-probe*) ;;\n\
             *' ap-check '*)\n\
               nonce=$(printf '%s\\n' \"$*\" | sed -n 's/.* ap-check .* [0-9a-f]\\{{16\\}} \\([0-9a-f]\\{{8\\}}-[0-9a-f]\\{{4\\}}-[0-9a-f]\\{{4\\}}-[0-9a-f]\\{{4\\}}-[0-9a-f]\\{{12\\}}\\) [0-9]\\{{1,\\}}.*/\\1/p')\n\
               stage=\"{tmp}/ap-check.$nonce\"\n\
               if [ -z \"$nonce\" ]; then echo no-nonce >> \"{out}\"\n\
               elif [ ! -d \"$stage\" ]; then echo missing-dir >> \"{out}\"\n\
               elif [ ! -f \"$stage/lock\" ]; then echo missing-lock >> \"{out}\"\n\
               elif flock -n \"$stage/lock\" true; then echo unlocked >> \"{out}\"\n\
               else echo locked >> \"{out}\"\n\
               fi ;;\n\
             esac\n\
             exec \"{real}\" \"$@\"\n",
            tmp = tmp.display(),
            out = lock_probe.display(),
            real = real_tailscale.display(),
        ),
        0o755,
    );

    let old = SystemTime::now() - Duration::from_secs(7 * 3600);
    let set_old = |dir: &Path| {
        fs::File::open(dir).unwrap().set_modified(old).unwrap();
    };

    // (a) Old UUID directory without a lock: removed.
    let old_uuid = tmp.join("ap-check.11111111-2222-3333-4444-555555555555");
    fs::create_dir_all(&old_uuid).unwrap();
    fs::write(old_uuid.join("payload.tar"), "old").unwrap();
    set_old(&old_uuid);

    // (b) Old UUID directory whose lock is held by the test: kept.
    let locked_uuid = tmp.join("ap-check.22222222-2222-3333-4444-555555555555");
    fs::create_dir_all(&locked_uuid).unwrap();
    let held_lock = fs::File::create(locked_uuid.join("lock")).unwrap();
    flock(&held_lock, FlockOperation::NonBlockingLockExclusive).unwrap();
    set_old(&locked_uuid);

    // (c) Young UUID directory without a lock: kept.
    let young_uuid = tmp.join("ap-check.33333333-2222-3333-4444-555555555555");
    fs::create_dir_all(&young_uuid).unwrap();

    // (d) Old directory with another name: kept.
    let other_name = tmp.join("ap-check.notes");
    fs::create_dir_all(&other_name).unwrap();
    set_old(&other_name);

    // (e) Old symlink with a matching name to an old directory with a file: link and file kept.
    set_old(&target);
    let link_uuid = tmp.join("ap-check.44444444-2222-3333-4444-555555555555");
    std::os::unix::fs::symlink(&target, &link_uuid).unwrap();
    let old_dur = old.duration_since(UNIX_EPOCH).unwrap();
    let old_spec = Timespec {
        tv_sec: i64::try_from(old_dur.as_secs()).unwrap(),
        tv_nsec: old_dur.subsec_nanos().into(),
    };
    utimensat(
        CWD,
        &link_uuid,
        &Timestamps {
            last_access: old_spec,
            last_modification: old_spec,
        },
        AtFlags::SYMLINK_NOFOLLOW,
    )
    .unwrap();

    // (f) Old ap-check.123.0 directory without a lock: removed.
    let old_pid = tmp.join("ap-check.123.0");
    fs::create_dir_all(&old_pid).unwrap();
    fs::write(old_pid.join("lock-wait"), "0.1").unwrap();
    set_old(&old_pid);

    let out = w
        .command(&[&d, "--", "true"])
        .env("TMPDIR", &tmp)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stderr = lines(&out.stderr);
    assert!(
        stderr
            .iter()
            .any(|l| l == "check: swept 2 left staging directories"),
        "{stderr:?}"
    );
    assert_eq!(
        lines(&fs::read(&lock_probe).unwrap()),
        ["locked"],
        "on_pc staging directory must be locked while the SSH call runs"
    );
    assert!(!old_uuid.exists(), "(a) old UUID dir should be removed");
    assert!(
        locked_uuid.exists(),
        "(b) locked old UUID dir should be kept"
    );
    assert!(young_uuid.exists(), "(c) young UUID dir should be kept");
    assert!(other_name.exists(), "(d) ap-check.notes should be kept");
    assert!(
        fs::symlink_metadata(&link_uuid)
            .unwrap()
            .file_type()
            .is_symlink(),
        "(e) symlink should be kept"
    );
    assert!(
        target_file.exists(),
        "(e) symlink target file should be kept"
    );
    assert!(
        !old_pid.exists(),
        "(f) old ap-check.123.0 should be removed"
    );

    // Second run with nothing left to sweep prints no swept line.
    let out2 = w
        .command(&[&d, "--", "true"])
        .env("TMPDIR", &tmp)
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(0), "{out2:?}");
    let stderr2 = lines(&out2.stderr);
    assert!(
        !stderr2.iter().any(|l| l.starts_with("check: swept ")),
        "{stderr2:?}"
    );
    assert_eq!(
        lines(&fs::read(&lock_probe).unwrap()),
        ["locked", "locked"],
        "on_pc staging directory must be locked while the second SSH call runs"
    );
    drop(held_lock);
}

/// A synthetic dual-host world (`fake-pc` and `fake-cloud`) for short-timeout cloud tests.
fn dual_cloud_world(wait_seconds: u64, monthly_hours: u64) -> World {
    let w = World::new();
    let ts = format!(
        r#"#!/bin/sh
pc={pc}
cloud={cloud}
run_host() {{
  h=$1; shift
  env -i HOME="$h/home" PATH="$h/bin:/usr/bin:/bin" sh -c "$cmd"
}}
case $1 in
ping)
  host=$7
  echo "ping $host" >> "$pc/calls"
  if [ "$host" = "fake-pc" ]; then [ -e "$pc/down" ] && exit 1; exit 0; fi
  if [ "$host" = "fake-cloud" ]; then [ -e "$cloud/running" ] && exit 0; exit 1; fi
  exit 1 ;;
ssh)
  shift; dest=$1; shift; cmd=$*
  echo "ssh $dest" >> "$pc/calls"
  case $dest in *@fake-cloud) h=$cloud ;; *) h=$pc ;; esac
  case $cmd in
  *ap-check-probe*)
    cmd=$(printf '%s' "$cmd" | sed "s#/proc/loadavg#$h/loadavg#; s#/proc/meminfo#$h/meminfo#; s#/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe#$h/no-ps#; s#(nproc)#(echo 8)#")
    run_host "$h" < /dev/null; exit ;;
  esac
  cmd=$(printf '%s' "$cmd" | sed "s#/proc/meminfo#$h/meminfo#g")
  cat > "$h/payload.tar"
  run_host "$h" < "$h/payload.tar"; exit ;;
esac
exit 2
"#,
        pc = w.s("pc"),
        cloud = w.s("cloud"),
    );
    write(&w.p("bin/tailscale"), &ts, 0o755);
    write(
        &w.p("cloud/bin/bwrap"),
        &BWRAP.replace("@PC@", &w.s("cloud")),
        0o755,
    );
    write(&w.p("cloud/loadavg"), "0.10 0.10 0.10 1/100 1\n", 0o644);
    write(
        &w.p("cloud/meminfo"),
        "MemTotal:       16000000 kB\nMemAvailable:   12582912 kB\n",
        0o644,
    );
    fs::create_dir_all(w.p("cloud/home")).unwrap();
    let gcloud = format!(
        r#"#!/bin/sh
cloud={cloud}
echo "$*" >> "$cloud/gcloud-calls"
case $3 in
describe)
  if [ -e "$cloud/status" ]; then
    printf '{{"status":"%s"}}\n' "$(cat "$cloud/status")"
  elif [ -e "$cloud/running" ]; then
    echo '{{"status":"RUNNING"}}'
  else
    echo '{{"status":"TERMINATED"}}'
  fi
  exit 0 ;;
start|resume)
  : > "$cloud/running"
  echo RUNNING > "$cloud/status"
  exit 0 ;;
esac
exit 2
"#,
        cloud = w.s("cloud"),
    );
    write(&w.p("bin/gcloud"), &gcloud, 0o755);
    let ont = format!(
        r#"#!/bin/sh
body=$(cat)
if [ "$1" = fn ] && [ "$2" = sql_check_host ]; then
  case $body in
  *'"host":"cloud"'*)
    h=cloud; n=0; [ ! -e "{cloud}/held" ] || n=1 ;;
  *)
    h=pc; n=0; [ ! -e "{pc}/held" ] || n=1 ;;
  esac
  printf '{{"function":"sql_check_host","answer":{{"host":"%s","declared":true,"answers":true,"free":true,"active_holds":%s,"admitted":true}}}}\n' "$h" "$n"
  exit 0
fi
if [ "$1" = get ]; then
  case $body in
  *'"native_key":"gcp-gdp-monthly"'*)
    if [ -e "{cloud}/pool.json" ]; then cat "{cloud}/pool.json"; exit 0; fi ;;
  esac
fi
echo '{{"status":"refused","code":"unavailable"}}'
exit 2
"#,
        pc = w.s("pc"),
        cloud = w.s("cloud"),
    );
    write(&w.p("bin/ont"), &ont, 0o755);
    w.policy(&format!(
        r#"{{
  "hosts": {{
    "pc": {{"ssh": "tester@fake-pc", "work": "{}", "busy_load": 1.0, "slot_wait_seconds": 0}},
    "cloud": {{
      "ssh": "apcheck@fake-cloud",
      "work": "{}",
      "busy_load": 1.0,
      "min_available_mb": 2048,
      "start": {{"project": "proj-a", "zone": "zone-a", "instance": "vm-a"}},
      "wait_seconds": {wait_seconds},
      "monthly_hours": {monthly_hours}
    }}
  }}
}}"#,
        w.s("pc/work"),
        w.s("cloud/work"),
    ));
    w
}

// spec: specs/ap/check.md#R4
#[test]
fn r4_short_timeout_uses_running_cloud_host() {
    let w = dual_cloud_world(240, 100);
    write(&w.p("pc/down"), "", 0o644);
    write(&w.p("cloud/running"), "", 0o644);
    write(&w.p("cloud/status"), "RUNNING", 0o644);
    let d = w.dir();
    let out = w.ap(&[&d, "--timeout", "600", "--", "sh", "-c", "echo short-ok"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(lines(&out.stdout), ["short-ok"]);
    let err = lines(&out.stderr);
    assert!(
        err[0].starts_with("check: on cloud (8 CPUs, load 0.10, 12288 MB available)"),
        "{err:?}"
    );
    let gcalls = fs::read_to_string(w.p("cloud/gcloud-calls")).unwrap_or_default();
    assert_eq!(
        gcalls
            .lines()
            .filter(|l| l.contains("instances describe vm-a"))
            .count(),
        1,
        "{gcalls}"
    );
    assert!(
        !gcalls.contains(" start ") && !gcalls.contains(" resume "),
        "{gcalls}"
    );
    let rec = w.records().pop().unwrap();
    assert_eq!(
        (&rec["host"], &rec["reason"]),
        (&Value::from("cloud"), &Value::from("pc_unreachable"))
    );
}

// spec: specs/ap/check.md#R4
#[test]
fn r4_short_timeout_skips_stopped_cloud_host_and_says_so() {
    let w = dual_cloud_world(240, 100);
    let d = w.dir();
    for (pc_flag, pc_reason) in [("pc/down", "pc_unreachable"), ("pc/held", "pc_held")] {
        let _ = fs::remove_file(w.p("pc/down"));
        let _ = fs::remove_file(w.p("pc/held"));
        write(&w.p(pc_flag), "", 0o644);
        for status in ["TERMINATED", "SUSPENDED", "STOPPING", "PROVISIONING"] {
            let _ = fs::remove_file(w.p("cloud/gcloud-calls"));
            let _ = fs::remove_file(w.p("cloud/running"));
            write(&w.p("cloud/status"), status, 0o644);
            let out = w.ap(&[&d, "--timeout", "600", "--", "sh", "-c", "echo never"]);
            assert_eq!(out.status.code(), Some(75), "{pc_flag} {status}: {out:?}");
            assert!(out.stdout.is_empty(), "{pc_flag} {status}: {out:?}");
            let err = lines(&out.stderr);
            assert_eq!(
                err,
                [
                    "check: cloud not used (short_timeout)".to_owned(),
                    format!("check: not run ({pc_reason}); push for hosted CI or pass --here"),
                ],
                "{pc_flag} {status}"
            );
            let gcalls = fs::read_to_string(w.p("cloud/gcloud-calls")).unwrap_or_default();
            assert_eq!(
                gcalls.lines().count(),
                1,
                "{pc_flag} {status}: expected exactly one describe: {gcalls}"
            );
            assert!(
                gcalls.contains("instances describe vm-a"),
                "{pc_flag} {status}: {gcalls}"
            );
            assert!(
                !gcalls.contains(" start ") && !gcalls.contains(" resume "),
                "{pc_flag} {status}: {gcalls}"
            );
            let rec = w.records().pop().unwrap();
            assert_eq!(
                (
                    &rec["host"],
                    &rec["reason"],
                    &rec["cloud_reason"],
                    &rec["exit"]
                ),
                (
                    &Value::from("not_run"),
                    &Value::from(pc_reason),
                    &Value::from("cloud_short_timeout"),
                    &Value::from(75)
                ),
                "{pc_flag} {status}"
            );
        }
    }

    // RUNNING cloud VM whose engine differs on a short timeout keeps the PC's reason and records
    // `cloud_reason: "cloud_engine_differs"`.
    write(&w.repo.join("engine/Cargo.toml"), "[workspace]\n", 0o644);
    w.commit("engine");
    let id = sh(&w.repo, "git rev-parse HEAD:engine").trim().to_owned();
    w.host_ont(&format!("bin/ont-{id}"), &w.root, &id, 0o755);
    let other = "fedcba9876543210fedcba9876543210fedcba98";
    write(
        &w.p("cloud/bin/ont"),
        &format!("#!/bin/sh\necho 'ont 0.1.0 {other}'\n"),
        0o755,
    );
    write(&w.p("cloud/running"), "", 0o644);
    write(&w.p("cloud/status"), "RUNNING", 0o644);
    for (pc_flag, pc_reason) in [("pc/down", "pc_unreachable"), ("pc/held", "pc_held")] {
        let _ = fs::remove_file(w.p("pc/down"));
        let _ = fs::remove_file(w.p("pc/held"));
        write(&w.p(pc_flag), "", 0o644);
        let _ = fs::remove_file(w.p("cloud/gcloud-calls"));
        let out = w.ap(&[&d, "--timeout", "600", "--", "sh", "-c", "echo never"]);
        assert_eq!(
            out.status.code(),
            Some(75),
            "{pc_flag} engine_differs: {out:?}"
        );
        assert!(out.stdout.is_empty(), "{pc_flag} engine_differs: {out:?}");
        assert_eq!(
            lines(&out.stderr),
            [
                "check: cloud not used (short_timeout)".to_owned(),
                format!("check: not run ({pc_reason}); push for hosted CI or pass --here"),
            ],
            "{pc_flag} engine_differs"
        );
        let rec = w.records().pop().unwrap();
        assert_eq!(
            (
                &rec["host"],
                &rec["reason"],
                &rec["cloud_reason"],
                &rec["exit"]
            ),
            (
                &Value::from("not_run"),
                &Value::from(pc_reason),
                &Value::from("cloud_engine_differs"),
                &Value::from(75)
            ),
            "{pc_flag} engine_differs"
        );
    }

    // Failing `gcloud describe` on a short timeout keeps the PC's reason and records
    // `cloud_reason: "cloud_start_failed"`.
    write(&w.p("bin/gcloud"), "#!/bin/sh\nexit 1\n", 0o755);
    for (pc_flag, pc_reason) in [("pc/down", "pc_unreachable"), ("pc/held", "pc_held")] {
        let _ = fs::remove_file(w.p("pc/down"));
        let _ = fs::remove_file(w.p("pc/held"));
        write(&w.p(pc_flag), "", 0o644);
        let out = w.ap(&[&d, "--timeout", "600", "--", "sh", "-c", "echo never"]);
        assert_eq!(
            out.status.code(),
            Some(75),
            "{pc_flag} describe_fail: {out:?}"
        );
        assert!(out.stdout.is_empty(), "{pc_flag} describe_fail: {out:?}");
        assert_eq!(
            lines(&out.stderr),
            [
                "check: cloud not used (short_timeout)".to_owned(),
                format!("check: not run ({pc_reason}); push for hosted CI or pass --here"),
            ],
            "{pc_flag} describe_fail"
        );
        let rec = w.records().pop().unwrap();
        assert_eq!(
            (
                &rec["host"],
                &rec["reason"],
                &rec["cloud_reason"],
                &rec["exit"]
            ),
            (
                &Value::from("not_run"),
                &Value::from(pc_reason),
                &Value::from("cloud_start_failed"),
                &Value::from(75)
            ),
            "{pc_flag} describe_fail"
        );
    }
}

// spec: specs/ap/check.md#R4
#[test]
fn r4_short_timeout_respects_monthly_cap_and_cloud_hold() {
    let w = dual_cloud_world(240, 1);
    let d = w.dir();
    write(&w.p("pc/down"), "", 0o644);
    write(&w.p("cloud/running"), "", 0o644);
    write(&w.p("cloud/status"), "RUNNING", 0o644);

    // 1. Active hold on cloud blocks even describing the RUNNING VM.
    write(&w.p("cloud/held"), "", 0o644);
    let out = w.ap(&[&d, "--timeout", "600", "--", "sh", "-c", "echo never"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(!w.p("cloud/gcloud-calls").exists());
    let rec = w.records().pop().unwrap();
    assert_eq!(
        (&rec["host"], &rec["reason"]),
        (&Value::from("not_run"), &Value::from("cloud_held"))
    );
    assert_eq!(rec["pc_reason"], "pc_unreachable", "{rec}");
    fs::remove_file(w.p("cloud/held")).unwrap();

    // 2. Closed monthly usage at the 1-hour cap blocks even describing the RUNNING VM.
    let ym = String::from_utf8(
        Command::new("date")
            .args(["-u", "+%Y-%m"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let ym = ym.trim();
    let usage = serde_json::json!({
        "spans": {
            format!("{ym}-01T00:00:00Z"): format!("{ym}-01T01:00:00Z")
        }
    });
    write(&w.p("cloud-usage.json"), &usage.to_string(), 0o600);
    let out = w.ap(&[&d, "--timeout", "600", "--", "sh", "-c", "echo never"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert!(!w.p("cloud/gcloud-calls").exists());
    let rec = w.records().pop().unwrap();
    assert_eq!(
        (&rec["host"], &rec["reason"]),
        (&Value::from("not_run"), &Value::from("cloud_budget"))
    );
    fs::remove_file(w.p("cloud-usage.json")).unwrap();

    // 3. Reached credit floor prevents using the RUNNING VM even on a short timeout.
    let pool = serde_json::json!({"status": "ok", "result": {"objects": [{
        "id": {"object_type": "credit_pool", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": "gcp-gdp-monthly"},
        "head": "r1",
        "observations": [{"revision": "r1", "fields": {
            "remaining_units": {"kind": "value", "value": "KRW-7500 of 300000"},
            "budget_floor_usd_micros": {"kind": "value", "value": 5_000_000}
        }}]
    }]}});
    write(&w.p("cloud/pool.json"), &pool.to_string(), 0o644);
    let _ = fs::remove_file(w.p("pc/calls"));
    let out = w.ap(&[&d, "--timeout", "600", "--", "sh", "-c", "echo never"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    let rec = w.records().pop().unwrap();
    assert_eq!(
        (&rec["host"], &rec["reason"]),
        (
            &Value::from("not_run"),
            &Value::from("budget_floor gcp-gdp-monthly 5")
        )
    );
    let calls = fs::read_to_string(w.p("pc/calls")).unwrap_or_default();
    assert!(
        !calls.contains("fake-cloud"),
        "cloud should not be pinged or probed under budget_floor: {calls}"
    );
}

// spec: specs/ap/check.md#R47
#[test]
fn r47_not_run_line_differs_under_door_and_outside() {
    let w = World::new();
    let d = w.dir();
    write(&w.p("pc/down"), "", 0o644);

    // Outside a door: keeps the existing message.
    let out = w.ap(&[&d, "--", "echo", "ran"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "check: not run (pc_unreachable); push for hosted CI or pass --here\n"
    );

    // Under AP_DOOR: names no action the stage cannot take.
    let call = "a".repeat(32);
    let closing = serde_json::json!({"here": "pc_unreachable", "call": call});
    let (door, _lines) = fake_door(&w, "door-msg", &closing);
    let out = door_client(&w, &door, &[&d, "--", "echo", "ran"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "check: not run (pc_unreachable); no check host took it: say in your answer that this check did not run\n"
    );
}

// spec: specs/ap/check.md#R4
// spec: specs/ap/check.md#R15
// spec: specs/ap/check.md#R16
#[test]
fn r4_windows_memory_file_gates_pc_without_mixing_into_wsl() {
    let w = World::new();
    let d = w.dir();
    let win_file = w.p("windows.json");
    let now_secs = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let write_win = |at_secs: u64, free_mb: Value| {
        let body = serde_json::json!({
            "at": ap::watch::utc(at_secs),
            "free_mb": free_mb,
        });
        write(&win_file, &body.to_string(), 0o644);
    };
    let set_policy = |with_windows: bool, with_cloud: bool| {
        let mut pc = serde_json::json!({
            "ssh": "tester@fake-pc",
            "work": w.s("pc/work"),
            "busy_load": 1.0,
            "slot_wait_seconds": 0,
        });
        if with_windows {
            pc["windows"] = serde_json::json!({
                "target": w.s("pc-memory-target.json"),
                "min_free_mb": 2048,
            });
        }
        let mut hosts = serde_json::json!({"pc": pc});
        if with_cloud {
            hosts["cloud"] = serde_json::json!({
                "ssh": "apcheck@fake-cloud",
                "work": w.s("cloud/work"),
                "busy_load": 1.0,
                "start": {"project": "proj", "zone": "zone-a", "instance": "inst"},
            });
        }
        w.policy(&serde_json::json!({"hosts": hosts}).to_string());
    };
    let run = || {
        w.command(&[&d, "--", "sh", "-c", "echo ok"])
            .env("AP_PC_MEMORY_FILE", &win_file)
            .output()
            .unwrap()
    };

    // Linux has 16,384 MB available.
    meminfo(&w, 16_777_216);
    set_policy(true, false);

    // Below min_free_mb -> pc_memory_low, records Windows number while Linux stays 16384.
    write_win(now_secs(), serde_json::json!(2047));
    let out = run();
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(r["host"], "not_run");
    assert_eq!(r["reason"], "pc_memory_low");
    assert_eq!(r["pc_wsl_available_mb"], 16384);
    assert_eq!(r["pc_windows_available_mb"], 2047);
    assert_eq!(r["pc_windows_unknown"], Value::Null);
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("the free memory of Windows is unknown"),
        "{out:?}"
    );
    assert_eq!(r["pc_available_mb"], 16384);

    // At and above min_free_mb -> placed on PC, pc_available_mb stays Linux's 16384.
    for mb in [2048, 4096] {
        write_win(now_secs(), serde_json::json!(mb));
        let out = run();
        assert_eq!(out.status.code(), Some(0), "{mb}: {out:?}");
        let r = w.records().pop().unwrap();
        assert_eq!(r["host"], "pc");
        assert_eq!(r["reason"], Value::Null);
        assert_eq!(r["pc_wsl_available_mb"], 16384);
        assert_eq!(r["pc_windows_available_mb"], mb);
        assert_eq!(r["pc_windows_unknown"], Value::Null);
        assert_eq!(r["pc_available_mb"], 16384);
        assert_eq!(
            lines(&out.stderr)[0],
            "check: on pc (4 CPUs, load 0.10, 16384 MB available)"
        );
        assert!(
            !String::from_utf8_lossy(&out.stderr).contains("the free memory of Windows is unknown"),
            "{mb}: {out:?}"
        );
    }

    // 301s old, >60s future, absent, bad JSON, null, negative -> unknown (pc, null, stderr line).
    for (case, want_unknown) in [
        ("stale", "stale"),
        ("future", "stale"),
        ("absent", "absent"),
        ("badjson", "null"),
        ("null", "null"),
        ("neg", "null"),
    ] {
        let t = now_secs();
        match case {
            "stale" => write_win(t - 301, serde_json::json!(500)),
            "future" => write_win(t + 62, serde_json::json!(500)),
            "absent" => {
                let _ = fs::remove_file(&win_file);
            }
            "badjson" => write(&win_file, "{not json", 0o644),
            "null" => write_win(t, Value::Null),
            "neg" => write_win(t, serde_json::json!(-10)),
            _ => unreachable!(),
        }
        let out = run();
        assert_eq!(out.status.code(), Some(0), "{case}: {out:?}");
        let r = w.records().pop().unwrap();
        assert_eq!(r["host"], "pc", "{case}");
        assert_eq!(r["pc_windows_available_mb"], Value::Null, "{case}");
        assert_eq!(r["pc_windows_unknown"], want_unknown, "{case}");
        assert_eq!(r["pc_available_mb"], 16384, "{case}");
        let want_line = format!(
            "check: the free memory of Windows is unknown ({want_unknown}); its floor was not applied"
        );
        assert!(
            lines(&out.stderr).iter().any(|l| l == &want_line),
            "{case}: missing {want_line:?} in {:?}",
            lines(&out.stderr)
        );
    }

    // Policy member absent: low file is ignored and not recorded.
    write_win(now_secs(), serde_json::json!(500));
    set_policy(false, false);
    let out = run();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(r["host"], "pc");
    assert_eq!(r["pc_windows_available_mb"], Value::Null);
    assert_eq!(r["pc_windows_unknown"], Value::Null);
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("the free memory of Windows is unknown"),
        "{out:?}"
    );

    // PC off with low number -> pc_unreachable, null.
    set_policy(true, false);
    write(&w.p("pc/down"), "", 0o644);
    let out = run();
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(r["host"], "not_run");
    assert_eq!(r["reason"], "pc_unreachable");
    assert_eq!(r["pc_windows_available_mb"], Value::Null);
    assert_eq!(r["pc_windows_unknown"], Value::Null);
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("the free memory of Windows is unknown"),
        "{out:?}"
    );
    fs::remove_file(w.p("pc/down")).unwrap();

    // Low number + cloud host: cloud takes it and is not judged by the Windows number.
    set_policy(true, true);
    fs::create_dir_all(w.p("cloud/bin")).unwrap();
    write(
        &w.p("cloud/bin/bwrap"),
        &BWRAP.replace("@PC@", &w.s("cloud")),
        0o755,
    );
    write(&w.p("cloud/loadavg"), "0.10 0.10 0.10 1/100 1\n", 0o644);
    write(
        &w.p("cloud/meminfo"),
        "MemTotal: 32000000 kB\nMemAvailable: 16777216 kB\n",
        0o644,
    );
    let gcloud = r#"#!/bin/sh
echo '{"status":"RUNNING"}'
"#;
    write(&w.p("bin/gcloud"), gcloud, 0o755);
    let ts_cloud = format!(
        r#"#!/bin/sh
pc={pc}
cloud={cloud}
run_host() {{
  h=$1
  env -i HOME="$h/home" PATH="$h/bin:/usr/bin:/bin" sh -c "$cmd"
}}
case $1 in
ping)
  host=$7
  if [ "$host" = "fake-pc" ]; then [ -e "$pc/down" ] && exit 1; exit 0; fi
  if [ "$host" = "fake-cloud" ]; then exit 0; fi
  exit 1 ;;
ssh)
  shift; dest=$1; shift; cmd=$*
  case $dest in *@fake-cloud) h=$cloud ;; *) h=$pc ;; esac
  case $cmd in
  *ap-check-probe*)
    cmd=$(printf '%s' "$cmd" | sed "s#/proc/loadavg#$h/loadavg#; s#/proc/meminfo#$h/meminfo#; s#(nproc)#(echo 4)#")
    run_host "$h" < /dev/null; exit ;;
  esac
  cmd=$(printf '%s' "$cmd" | sed "s#/proc/meminfo#$h/meminfo#g")
  cat > "$h/payload.tar"
  run_host "$h" < "$h/payload.tar"; exit ;;
esac
exit 2
"#,
        pc = w.s("pc"),
        cloud = w.s("cloud"),
    );
    write(&w.p("bin/tailscale"), &ts_cloud, 0o755);
    write_win(now_secs(), serde_json::json!(500));
    let out = run();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(r["host"], "cloud");
    assert_eq!(r["reason"], "pc_memory_low");
    assert_eq!(r["pc_windows_available_mb"], Value::Null);
    assert_eq!(r["pc_windows_unknown"], Value::Null);
    assert_eq!(r["pc_probe"]["windows_available_mb"], 500);

    // PC answers with null Windows reading and low Linux memory -> cloud takes it, keeping pc_windows_unknown.
    meminfo(&w, 1_048_576);
    write_win(now_secs(), Value::Null);
    let out = run();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let r = w.records().pop().unwrap();
    assert_eq!(r["host"], "cloud");
    assert_eq!(r["reason"], "pc_memory_low");
    assert_eq!(r["pc_windows_available_mb"], Value::Null);
    assert_eq!(r["pc_windows_unknown"], "null");
    assert_eq!(r["pc_probe"]["windows_unknown"], "null");
    assert_eq!(r["pc_probe"]["wsl_available_mb"], 1024);
    assert!(
        lines(&out.stderr).iter().any(|l| {
            l == "check: the free memory of Windows is unknown (null); its floor was not applied"
        }),
        "{:?}",
        lines(&out.stderr)
    );
}

// spec: specs/ap/check.md#R52
#[test]
fn r52_cloud_only_never_probes_pc_and_records_cloud_busy() {
    let w = dual_cloud_world(240, 100);
    let d = w.dir();
    write(&w.p("cloud/running"), "", 0o644);
    write(&w.p("cloud/status"), "RUNNING", 0o644);
    // Busy cloud: load 9.00 on 8 CPUs >= busy_load (1.0) * 8.
    write(&w.p("cloud/loadavg"), "9.00 9.00 9.00 1/100 1\n", 0o644);

    // Via CLI flag `--cloud-only` before `<dir>`.
    let out = w.ap(&["--cloud-only", &d, "--", "sh", "-c", "echo never"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    let calls = fs::read_to_string(w.p("pc/calls")).unwrap_or_default();
    assert!(
        !calls.contains("fake-pc"),
        "PC must never be probed under --cloud-only: {calls}"
    );
    let err = lines(&out.stderr);
    assert_eq!(
        err,
        ["check: not run (cloud_busy); push for hosted CI or pass --here"],
        "{err:?}"
    );
    let rec = w.records().pop().unwrap();
    assert_eq!(rec["host"], "not_run");
    assert_eq!(rec["reason"], "cloud_busy");
    assert!(
        rec.get("cloud_reason").is_none(),
        "cloud_reason must be omitted under --cloud-only: {rec}"
    );
    assert_eq!(rec["exit"], 75);

    // Via env var `AP_CHECK_CLOUD_ONLY=1`.
    let _ = fs::remove_file(w.p("pc/calls"));
    let out = w
        .command(&[&d, "--", "sh", "-c", "echo never"])
        .env("AP_CHECK_CLOUD_ONLY", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    let calls = fs::read_to_string(w.p("pc/calls")).unwrap_or_default();
    assert!(
        !calls.contains("fake-pc"),
        "PC must never be probed under AP_CHECK_CLOUD_ONLY=1: {calls}"
    );
    let rec = w.records().pop().unwrap();
    assert_eq!(rec["host"], "not_run");
    assert_eq!(rec["reason"], "cloud_busy");
    assert!(rec.get("cloud_reason").is_none());

    // When cloud takes the call under --cloud-only, reason is `cloud_only`.
    write(&w.p("cloud/loadavg"), "0.10 0.10 0.10 1/100 1\n", 0o644);
    let out = w.ap(&["--cloud-only", &d, "--", "sh", "-c", "echo cloud-ok"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(lines(&out.stdout), ["cloud-ok"]);
    let rec = w.records().pop().unwrap();
    assert_eq!(rec["host"], "cloud");
    assert_eq!(rec["reason"], "cloud_only");
    assert!(rec.get("cloud_reason").is_none());
}

// spec: specs/ap/check.md#R52
#[test]
fn r52_pc_and_cloud_refused_record_both_reasons() {
    let w = dual_cloud_world(240, 100);
    let d = w.dir();
    // PC answers with low memory; cloud answers busy.
    write(
        &w.p("pc/meminfo"),
        "MemTotal:       16000000 kB\nMemAvailable:   1048576 kB\n",
        0o644,
    );
    write(&w.p("cloud/running"), "", 0o644);
    write(&w.p("cloud/status"), "RUNNING", 0o644);
    write(&w.p("cloud/loadavg"), "9.00 9.00 9.00 1/100 1\n", 0o644);

    let out = w.ap(&[&d, "--", "sh", "-c", "echo never"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    let err = lines(&out.stderr);
    assert_eq!(
        err,
        [
            "check: cloud not used (cloud_busy)",
            "check: not run (pc_memory_low); push for hosted CI or pass --here",
        ],
        "{err:?}"
    );
    let rec = w.records().pop().unwrap();
    assert_eq!(rec["host"], "not_run");
    assert_eq!(rec["reason"], "pc_memory_low");
    assert_eq!(rec["cloud_reason"], "cloud_busy");
    assert_eq!(rec["exit"], 75);
}

// spec: specs/ap/check.md#R52
#[test]
fn r52_cloud_only_flags_and_env_refusals() {
    let w = dual_cloud_world(240, 100);
    let d = w.dir();

    // `--cloud-only` with `--here` is refused before any effect.
    let e = error(&w.ap(&["--cloud-only", &d, "--here", "--", "true"]));
    assert_eq!(
        (e["code"].as_str(), e["field"].as_str()),
        (Some("invalid_input"), Some("cloud_only"))
    );

    // `AP_CHECK_CLOUD_ONLY=1` with `--here` is refused before any effect.
    let out = w
        .command(&[&d, "--here", "--", "true"])
        .env("AP_CHECK_CLOUD_ONLY", "1")
        .output()
        .unwrap();
    let e = error(&out);
    assert_eq!(
        (e["code"].as_str(), e["field"].as_str()),
        (Some("invalid_input"), Some("cloud_only"))
    );

    // `AP_CHECK_CLOUD_ONLY` with `0` or `yes` is refused before any effect.
    for bad in ["0", "yes"] {
        let out = w
            .command(&[&d, "--", "true"])
            .env("AP_CHECK_CLOUD_ONLY", bad)
            .output()
            .unwrap();
        let e = error(&out);
        assert_eq!(
            (e["code"].as_str(), e["field"].as_str()),
            (Some("invalid_input"), Some("cloud_only")),
            "value={bad}"
        );
    }

    // Without a configured `hosts.cloud`, `--cloud-only` and `AP_CHECK_CLOUD_ONLY=1` are refused.
    w.policy(&format!(
        r#"{{"hosts": {{"pc": {{"ssh": "tester@fake-pc", "work": "{}", "busy_load": 1.0}}}}}}"#,
        w.s("pc/work"),
    ));
    let e = error(&w.ap(&["--cloud-only", &d, "--", "true"]));
    assert_eq!(
        (e["code"].as_str(), e["field"].as_str()),
        (Some("invalid_input"), Some("cloud_only"))
    );
    let out = w
        .command(&[&d, "--", "true"])
        .env("AP_CHECK_CLOUD_ONLY", "1")
        .output()
        .unwrap();
    let e = error(&out);
    assert_eq!(
        (e["code"].as_str(), e["field"].as_str()),
        (Some("invalid_input"), Some("cloud_only"))
    );

    // No policy file at all is also refused under `--cloud-only`.
    w.no_policy();
    let e = error(&w.ap(&["--cloud-only", &d, "--", "true"]));
    assert_eq!(
        (e["code"].as_str(), e["field"].as_str()),
        (Some("invalid_input"), Some("cloud_only"))
    );

    assert!(!w.p("checks.jsonl").exists(), "no record on refusals");
    assert!(!w.p("pc/calls").exists(), "no PC call on refusals");
    assert!(
        !w.p("cloud/gcloud-calls").exists(),
        "no gcloud call on refusals"
    );
}

// spec: specs/ap/check.md#R1
#[test]
fn r1_dot_dir_and_timeout_after_reason_run() {
    let w = World::new();
    let d = w.dir();
    w.no_policy();
    let out = w
        .command(&[".", "--here", "--timeout", "5", "--", "true"])
        .current_dir(&w.repo)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let out = w.ap(&[&d, "--reason", "why", "--timeout", "5", "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}

// spec: specs/ap/check.md#R49
#[test]
fn r49_pc_returns_before_background_cache_drop_finishes() {
    let w = World::new();
    let d = w.dir();
    write(
        &w.p("pc/bin/python3"),
        "#!/bin/sh\ncase $* in *posix_fadvise*) sleep 5; exit 0 ;; esac\nexec /usr/bin/python3 \"$@\"\n",
        0o755,
    );
    let started = Instant::now();
    let out = w.ap(&[&d, "--", "sh", "-c", "echo fast; exit 0"]);
    let elapsed = started.elapsed();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(lines(&out.stdout), ["fast"]);
    assert!(
        elapsed < Duration::from_secs(2),
        "pc.sh waited for cache drop: {elapsed:?}"
    );
}

// spec: specs/ap/check.md#R9
#[test]
fn r9_pc_slot_memory_check_ends_queue_timeout() {
    let w = World::new();
    let d = w.dir();
    w.policy(&format!(
        r#"{{"hosts": {{"pc": {{"ssh": "tester@fake-pc", "work": "{}", "busy_load": 0.75, "max_slots": 2, "min_available_mb": 2048, "slot_wait_seconds": 1}}}}}}"#,
        w.s("pc/work")
    ));
    // Probe sees 16,384 MB (passes placement), while pc.sh sees 1,024 MB (< 2,048 MB).
    write(
        &w.p("pc/meminfo-run"),
        "MemTotal:       32000000 kB\nMemFree:          100000 kB\nMemAvailable:   1048576 kB\n",
        0o644,
    );
    let out = w.ap(&[&d, "--timeout", "30", "--", "true"]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    let rec = w.records().pop().unwrap();
    assert_eq!(
        (&rec["host"], &rec["reason"]),
        (
            &serde_json::json!("not_run"),
            &serde_json::json!("pc_queue_timeout")
        ),
        "{rec}"
    );
}
