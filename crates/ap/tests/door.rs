//! The door of a stage with `limits` (`specs/ap/door.md`), with `ap check` under it
//! (`specs/ap/check.md` R20) and `ap run`'s part (`specs/ap/run-limits.md` R13). The door is driven
//! through `ap::run::execute` with a port of this file's own: its `launch` drops `systemd-run … --`
//! and `bwrap … --` and starts a fake CLI, its `environment()` names a `PATH` of fakes (the fake PC's
//! `tailscale` of `tests/check.rs`, an `ont` that notes its arguments, input and environment, a
//! `git` that notes its arguments) and record files under the test's directory. The clients are the
//! built `ap` with `AP_DOOR`, or a socket of the test that speaks the door's bytes. Nothing here
//! reaches the host's store, the real `ont`, the tailnet, the host's policy file or a file under
//! `/var/lib/agent-platform`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
#[path = "fixtures/work/forks.rs"]
mod forks;
use ap::host::{Answer, Failure, Host, Reply, System};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::UnixStream,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    thread::JoinHandle,
    time::{Duration, Instant},
};

static NEXT: AtomicU32 = AtomicU32::new(0);
const BWRAP: &str = "/usr/bin/bwrap";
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

/// The fake CLI of a stage: notes its environment and whether its door is a socket, runs the file
/// `then` when there is one (its output, errors and status kept), waits for `go` while `wait`
/// exists, and answers.
const CLI: &str = r#"#!/bin/bash
here=$(cd "$(dirname "$0")" && pwd)
n=$(( $(cat "$here/count" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$here/count"
tr '\0' '\n' < /proc/$$/environ > "$here/env.$n"
cat > /dev/null
if [ -S "${AP_DOOR:-/nonexistent}" ]; then echo socket > "$here/door.$n"; else echo none > "$here/door.$n"; fi
if [ -f "$here/then" ]; then bash "$here/then" > "$here/then.out" 2> "$here/then.err"; echo $? > "$here/then.rc"; fi
if [ -e "$here/wait" ]; then for _ in $(seq 600); do [ -e "$here/go" ] && break; sleep 0.1; done; fi
sid=; prev=; for a in "$@"; do case "$prev" in --session-id|--resume) sid=$a ;; esac; prev=$a; done
printf '{"type":"system","subtype":"init","session_id":"%s","mcp_servers":[]}\n' "$sid"
printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"true"}}]},"session_id":"%s"}\n' "$sid"
printf '{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"Verdict: accept","session_id":"%s","usage":{"input_tokens":1,"output_tokens":1},"permission_denials":[]}\n' "$sid"
"#;

/// The fake engine: appends its arguments to `ont.args`, keeps its input and its whole environment,
/// and answers by the file `ont.mode`: `refuse` (exit 2), `wait` (notes its start and end around a
/// second), `flood` (3 MiB of output), else one answer line and one line of errors; a function whose name
/// the file `ont.deny` holds is refused `not_granted` with exit 2, as the engine refuses a role whose grant
/// lacks it.
const ONT: &str = r#"#!/bin/sh
d=@D@
printf '%s\n' "$*" >> "$d/ont.args"
cat > "$d/ont.input"
tr '\0' '\n' < /proc/$$/environ > "$d/ont.env"
if [ "$2" = "$(cat "$d/ont.deny" 2>/dev/null)" ]; then echo '{"status":"refused","code":"not_granted"}'; exit 2; fi
case $(cat "$d/ont.mode" 2>/dev/null) in
refuse) echo '{"status":"refused","code":"invalid_parameter"}'; echo 'refused here' >&2; exit 2 ;;
wait) echo "start" >> "$d/ont.times"; sleep 1; echo "end" >> "$d/ont.times"; echo '{"answers":[]}' ;;
flood) head -c 3145728 /dev/zero | tr '\0' 'x' ;;
*) echo '{"answers":[{"path":"specs/ap/door.md"}]}'; echo 'engine note' >&2 ;;
esac
"#;

/// A `git` that notes its arguments and runs the real one.
const GIT: &str = "#!/bin/sh\nprintf '%s\\n' \"$*\" >> @D@/git.args\nexec /usr/bin/git \"$@\"\n";
/// The `tailscale` of a client: it notes that it ran.
const CLIENT_TAILSCALE: &str = "#!/bin/sh\necho \"$*\" >> @D@/client-tailscale\nexit 1\n";

/// The fake PC of `tests/check.rs`, its state in the directory @PC@.
const TAILSCALE: &str = r#"#!/bin/sh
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
    cmd=$(printf '%s' "$cmd" | sed "s#/proc/loadavg#$pc/loadavg#; s#/proc/meminfo#$pc/meminfo#; s#/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe#$pc/powershell.exe#; s#(nproc)#(echo 4)#")
    run < /dev/null; exit ;;
  esac
  cmd=$(printf '%s' "$cmd" | sed "s#/proc/meminfo#$pc/meminfo#g")
  cat > "$pc/payload.tar"
  echo $$ > "$pc/ssh.pid"
  [ ! -e "$pc/lose" ] || exit 255
  run < "$pc/payload.tar"; exit ;;
esac
exit 2
"#;
const POWERSHELL: &str = "#!/bin/sh\nprintf '%s\\r\\n' 8388608\n";
/// The stand-in `bwrap` of `tests/check.rs`.
const PC_BWRAP: &str = r#"#!/bin/sh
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
/// The worktree's check: where it ran, one line of errors, exit 3.
const CHECK: &str = "#!/bin/sh\necho \"check ran in $PWD\"\necho \"check err\" >&2\nexit 3\n";

/// True on the PC, where `ap check` sets `AP_CHECK_HOST=pc` (`specs/ap/check.md` R17) and no systemd
/// is reachable: the tests that start the door return at their start, with one line on standard
/// error. This host and CI run them.
fn on_pc() -> bool {
    let pc = std::env::var("AP_CHECK_HOST").is_ok_and(|v| v == "pc");
    if pc {
        // Through the handle, not `eprintln!`, which the test harness would hold back.
        let _ = writeln!(std::io::stderr(), "door: skipped (pc)");
        skipped(CHECK_SKIPS, "door-pc");
    }
    pc
}

fn write(path: &Path, text: &str, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
fn kill_group(pgid: u32) {
    let _ = forks::forking(|| {
        Command::new("kill")
            .args(["-KILL", "--", &format!("-{pgid}")])
            .stderr(Stdio::null())
            .status()
    });
}
fn alive(pid: &str) -> bool {
    let stat = fs::read_to_string(format!("/proc/{}/stat", pid.trim()));
    stat.is_ok_and(|s| s.split_whitespace().nth(2) != Some("Z"))
}
fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "waited for {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The port of a stage: the fake CLI under `<t>/bin`, the fakes the door finds under `<t>/fakes`,
/// the fake PC under `<t>/pc`, the worktree `<t>/repo`.
struct Fake {
    t: PathBuf,
    env: Vec<(String, String)>,
    policy: Option<PathBuf>,
    /// The directory the port names as the host's Git hooks: none unless a test sets one.
    hooks: Option<PathBuf>,
    launches: Vec<Vec<String>>,
    launch_envs: Vec<Vec<(String, String)>>,
    groups: BTreeMap<String, u32>,
    alive: BTreeSet<String>,
}
impl Fake {
    fn new() -> Self {
        forks::gap();
        let base = std::env::temp_dir().canonicalize().unwrap();
        let t = base.join(format!(
            "ap-stage-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&t);
        for d in ["a1", "home", "work", "tmp", "elsewhere"] {
            fs::create_dir_all(t.join(d)).unwrap();
        }
        let s = |rel: &str| t.join(rel).to_str().unwrap().to_owned();
        write(&t.join("bin/claude"), CLI, 0o755);
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_ap"), t.join("bin/ap")).unwrap();
        write(&t.join("fakes/ont"), &ONT.replace("@D@", &s("")), 0o755);
        write(&t.join("fakes/git"), &GIT.replace("@D@", &s("")), 0o755);
        write(
            &t.join("fakes/tailscale"),
            &TAILSCALE.replace("@PC@", &s("pc")),
            0o755,
        );
        write(
            &t.join("client/tailscale"),
            &CLIENT_TAILSCALE.replace("@D@", &s("")),
            0o755,
        );
        write(
            &t.join("pc/bin/bwrap"),
            &PC_BWRAP.replace("@PC@", &s("pc")),
            0o755,
        );
        write(&t.join("pc/loadavg"), "0.10 0.10 0.10 1/100 1\n", 0o644);
        write(
            &t.join("pc/meminfo"),
            "MemTotal: 32000000 kB\nMemAvailable:   16777216 kB\n",
            0o644,
        );
        write(&t.join("pc/powershell.exe"), POWERSHELL, 0o755);
        fs::create_dir_all(t.join("pc/home")).unwrap();
        write(&t.join("gitconfig"), "", 0o644);
        fs::create_dir_all(t.join("xdg")).unwrap();
        write(&t.join("repo/check"), CHECK, 0o755);
        write(&t.join("repo/a.txt"), "a\n", 0o644);
        let made = forks::forking(|| {
            Command::new("bash")
                .args([
                    "-c",
                    "git init -q -b main . && git remote add origin https://github.com/example/repo.git \
                     && git add -A && git -c user.name=t -c user.email=t@e commit -q -m one",
                ])
                .current_dir(t.join("repo"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", t.join("gitconfig"))
                .output()
                .unwrap()
        });
        assert!(made.status.success(), "{made:?}");
        write(&t.join("prompt.md"), "work\n", 0o644);
        forks::settled();
        let path = format!("{}:{}:/usr/bin:/bin", s("fakes"), s("bin"));
        let env = vec![
            ("PATH".into(), path),
            ("HOME".into(), s("home")),
            ("LANG".into(), "C.UTF-8".into()),
            ("TMPDIR".into(), s("tmp")),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), s("gitconfig")),
            ("XDG_CONFIG_HOME".into(), s("xdg")),
            ("AP_DOOR_LOG".into(), s("door.jsonl")),
            ("AP_CHECKS_LOG".into(), s("checks.jsonl")),
            ("AP_CALLS_LOG".into(), String::new()),
            ("AP_CLOUD_USAGE_FILE".into(), s("cloud-usage.json")),
            ("AP_DELIVER_LOCK".into(), s("ap-deliver.lock")),
            // Neither reaches the engine: the stage's role is its own.
            ("ONT_ROLE".into(), "lead".into()),
            ("X_SECRET".into(), "secret".into()),
        ];
        let f = Fake {
            t,
            env,
            policy: None,
            hooks: None,
            launches: vec![],
            launch_envs: vec![],
            groups: BTreeMap::new(),
            alive: BTreeSet::new(),
        };
        f.policy_with_pc(true);
        f
    }
    fn s(&self, rel: &str) -> String {
        self.t.join(rel).to_str().unwrap().to_owned()
    }
    /// The policy file: the model and account of the stage, and the fake PC when `pc`.
    fn policy_with_pc(&self, pc: bool) {
        let mut p = json!({"models": {"allowed": ["sonnet"], "never": []},
            "accounts": {"claude": [self.s("a1")]}});
        if pc {
            p["hosts"] = json!({"pc": {"ssh": "tester@fake-pc", "work": self.s("pc/work"), "busy_load": 0.75, "slot_wait_seconds": 0}});
        }
        write(&self.t.join("policy.json"), &p.to_string(), 0o644);
    }
    fn with_policy(mut self) -> Self {
        self.policy = Some(self.t.join("policy.json"));
        self
    }
    /// The port names `<t>/hosthooks` as the host's hooks directory; its `pre-commit` is the
    /// script `body`, of mode `mode`.
    fn with_hook(mut self, body: &str, mode: u32) -> Self {
        write(&self.t.join("hosthooks/pre-commit"), body, mode);
        self.hooks = Some(self.t.join("hosthooks"));
        self
    }
    /// One linked worktree `<t>/wt` of `<t>/repo`, whose own config names the identity and
    /// `core.hooksPath` `<scratch>/hooks` (what the host's configuration does in the view).
    fn worktree(&self) {
        let hooks = self.s("scratch/hooks");
        let script = format!(
            "git config extensions.worktreeConfig true && git worktree add -q ../wt -b stage \
             && cd ../wt && git config --worktree user.name t && git config --worktree user.email t@e \
             && git config --worktree core.hooksPath {hooks}"
        );
        let made = forks::forking(|| {
            Command::new("bash")
                .args(["-c", &script])
                .current_dir(self.t.join("repo"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", self.t.join("gitconfig"))
                .output()
                .unwrap()
        });
        assert!(made.status.success(), "{made:?}");
    }
    /// A request of `role` with `limits`.
    fn request(&self, role: &str) -> Value {
        let mut r = json!({"role": role, "account": self.s("a1"), "model": "sonnet",
            "effort": "high", "cwd": self.s("repo"),
            "prompt": self.s("prompt.md"), "out": self.s("x.md"),
            "limits": {"scratch": self.s("scratch")}});
        // An author names its host (R94) and its worktree in `limits.write` (`specs/ap/run-limits.md` R23).
        if matches!(role, "implementer" | "fixer") {
            r["host"] = json!("vps");
            r["limits"]["write"] = json!([self.s("repo")]);
        }
        r
    }
    fn door(&self) -> String {
        self.s("scratch.door")
    }
    fn text(&self, rel: &str) -> String {
        fs::read_to_string(self.t.join(rel)).unwrap_or_default()
    }
    fn lines(&self, rel: &str) -> Vec<Value> {
        self.text(rel)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    /// The stage's script, run with the stage's environment.
    fn then(&self, script: &str) {
        write(&self.t.join("bin/then"), script, 0o644);
    }
    /// The built `ap` as a client of the door at `door` (none: no `AP_DOOR`).
    fn ap(&self, door: Option<&str>, args: &[&str], input: &[u8]) -> Output {
        let mut c = self.client(door, args);
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = forks::forking(|| c.spawn()).unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }
    fn client(&self, door: Option<&str>, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ap"));
        c.args(args)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.s("client")))
            .env("HOME", self.s("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.s("gitconfig"))
            .env("AP_POLICY_FILE", self.s("policy.json"))
            .env("AP_CHECKS_LOG", self.s("client-checks.jsonl"))
            .env("AP_CALLS_LOG", "")
            .env("HOST_CARGO_LOCK", self.s("build.lock"));
        if let Some(d) = door {
            c.env("AP_DOOR", d);
        }
        c
    }
    /// Starts the stage on a thread; with `hold` its CLI waits for `finish`.
    fn start(self, r: Value, hold: bool) -> Running {
        let t = self.t.clone();
        if hold {
            fs::write(t.join("bin/wait"), "").unwrap();
        }
        // With `limits`, `env.AP_BUN_CACHE` names an absent path unless the request names one, so
        // the view holds no Bun cache of R16 (m) whether or not the host's default exists.
        let mut r = r;
        let absent = json!(t.join("absent-bun-cache"));
        if r.get("limits").is_some() {
            match r.get_mut("env") {
                None => r["env"] = json!({"AP_BUN_CACHE": absent}),
                Some(Value::Object(env)) => {
                    env.entry("AP_BUN_CACHE").or_insert(absent);
                }
                Some(_) => {}
            }
        }
        let handle = std::thread::spawn(move || {
            let mut f = self;
            let result = ap::run::execute(&mut f, &r);
            (f, result)
        });
        if hold {
            // A stage that ends before its door opens names its answer instead of a bare timeout.
            wait_for("the stage", || {
                t.join("bin/door.1").exists() || handle.is_finished()
            });
            if !t.join("bin/door.1").exists() {
                let (_, result) = handle.join().unwrap();
                panic!("the stage ended before its door opened: {result:?}");
            }
        }
        Running { t, handle }
    }
    fn run(self, r: Value) -> (Fake, Result<(Value, u8), Failure>) {
        self.start(r, false).finish()
    }
}
/// What a stage's thread returns: its port and the answer of `execute`.
type Done = (Fake, Result<(Value, u8), Failure>);
struct Running {
    t: PathBuf,
    handle: JoinHandle<Done>,
}
impl Running {
    fn finish(self) -> (Fake, Result<(Value, u8), Failure>) {
        let _ = fs::write(self.t.join("bin/go"), "");
        self.handle.join().unwrap()
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.t);
    }
}
impl System for Fake {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        let reply = |success: bool, out: &[u8]| {
            Ok(Reply {
                success,
                exit: None,
                bytes: out.to_vec(),
                stdout: out.to_vec(),
            })
        };
        match program {
            BWRAP => reply(true, b"bubblewrap 0.9.0\n"),
            // The stage runner's own store calls fail: the stage goes on (`specs/ap/run-object.md`).
            "ont" => Err(Failure {
                code: "process_failed",
                field: "ont".into(),
                detail: Value::Null,
            }),
            "systemctl" => {
                let unit = args.last().unwrap();
                match args[0].as_str() {
                    "stop" => {
                        if let Some(pgid) = self.groups.get(unit) {
                            kill_group(*pgid);
                        }
                        self.alive.remove(unit);
                        reply(true, b"")
                    }
                    _ if self.alive.contains(unit) => reply(true, b"active\n"),
                    _ => reply(false, b"inactive\n"),
                }
            }
            _ => forks::forking(|| Host.call(program, args, input, ms)),
        }
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [fs::File; 3],
    ) -> std::io::Result<Child> {
        self.launches.push(argv.to_vec());
        self.launch_envs.push(env.to_vec());
        let unit_at = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(&argv[..2], ["systemd-run", "--scope"]);
        let at = match argv[unit_at + 1] == BWRAP {
            true => unit_at + 1 + argv[unit_at + 1..].iter().position(|a| a == "--").unwrap(),
            false => unit_at,
        };
        let unit = argv[..unit_at]
            .iter()
            .find_map(|a| a.strip_prefix("--unit="))
            .unwrap()
            .to_owned();
        forks::settled();
        let child = forks::forking(|| {
            Command::new(self.t.join("bin").join(&argv[at + 1]))
                .args(&argv[at + 2..])
                .env_clear()
                .envs(env.iter().map(|(k, v)| (k, v)))
                .current_dir(cwd)
                .stdin(files[0].try_clone()?)
                .stdout(files[1].try_clone()?)
                .stderr(files[2].try_clone()?)
                .process_group(0)
                .spawn()
        })?;
        self.groups.insert(unit.clone(), child.id());
        self.alive.insert(unit);
        Ok(child)
    }
    /// The fake is the service manager (its `launch` and its `systemctl`), so the stage's calls
    /// do not depend on whether systemd is the init of the host the test runs on (a stage's view
    /// of this host, or a runner).
    fn units(&self) -> bool {
        true
    }
    fn home(&self) -> Option<PathBuf> {
        Some(self.t.join("home"))
    }
    fn work_root(&self) -> PathBuf {
        self.t.join("work")
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.clone()
    }
    fn git_hooks(&self) -> Option<PathBuf> {
        self.hooks.clone()
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
}

/// A client of the test's own: sends `line` as it is and reads the answer's frames: the two
/// streams and the closing message (None when the answer ends without one).
fn raw(door: &str, line: &[u8]) -> (Vec<u8>, Vec<u8>, Option<Value>) {
    let mut s = UnixStream::connect(door).unwrap();
    s.write_all(line).unwrap();
    frames(&mut s)
}
fn frames(s: &mut UnixStream) -> (Vec<u8>, Vec<u8>, Option<Value>) {
    let (mut out, mut err) = (vec![], vec![]);
    loop {
        let mut head = [0u8; 5];
        if s.read_exact(&mut head).is_err() {
            return (out, err, None);
        }
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let mut bytes = vec![0u8; len];
        s.read_exact(&mut bytes).unwrap();
        match head[0] {
            1 => out.extend(bytes),
            2 => err.extend(bytes),
            3 => return (out, err, Some(serde_json::from_slice(&bytes).unwrap())),
            other => panic!("tag {other}"),
        }
    }
}
fn ask(door: &str, request: &Value) -> (Vec<u8>, Vec<u8>, Option<Value>) {
    raw(door, format!("{request}\n").as_bytes())
}
fn check_request(dir: &str, command: &[&str]) -> Value {
    json!({"door": 1, "verb": "check", "dir": dir, "timeout": 120, "command": command})
}
fn refused(code: &str, field: &str) -> Option<Value> {
    Some(json!({"refused": {"code": code, "field": field}}))
}
fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}
/// A closing without its member `call`, and the call: 32 lower-case hexadecimal digits.
fn split(closing: Option<Value>) -> (Option<Value>, Option<String>) {
    let Some(mut v) = closing else {
        return (None, None);
    };
    let call = v.as_object_mut().unwrap().remove("call").map(|c| {
        let c = c.as_str().unwrap().to_owned();
        assert!(
            c.len() == 32 && c.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "{c}"
        );
        c
    });
    (Some(v), call)
}
/// Each line of the door's record has exactly its eight members, plus `why` on `check`/`checked`
/// and `host` (`pc`, `cloud`, or null) on `check`.
fn eight(line: &Value) {
    let keys: BTreeSet<&str> = line
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut want: BTreeSet<&str> =
        ["at", "run", "role", "verb", "name", "ms", "exit", "reason"].into();
    if line["verb"] == "check" || line["verb"] == "checked" {
        want.insert("why");
        assert!(line["why"].is_null() || line["why"].is_string(), "{line}");
    }
    if line["verb"] == "check" {
        want.insert("host");
        assert!(
            line["host"].is_null() || matches!(line["host"].as_str(), Some("pc" | "cloud")),
            "{line}"
        );
    }
    assert_eq!(keys, want, "{line}");
    let at = line["at"].as_str().unwrap();
    assert!(at.len() == 20 && at.ends_with('Z'), "{at}");
    assert!(line["ms"].is_u64(), "{line}");
}

// spec: specs/ap/door.md#R1
// spec: specs/ap/run-limits.md#R13
#[test]
fn r1_r13_a_stage_with_limits_has_its_door_and_ap_door_alone() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    let mut r = f.request("reviewer");
    r["env"] = json!({"AP_DOOR": "/elsewhere/door", "FOO": "bar"});
    let door = f.door();
    let running = f.start(r, true);
    let meta = fs::symlink_metadata(&door).unwrap();
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let (f, result) = running.finish();
    let (v, status) = result.unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    assert_eq!(f.text("bin/door.1").trim(), "socket");
    assert!(fs::symlink_metadata(&door).is_err(), "the door remains");
    // `AP_DOOR` once, over the request's value.
    let doors: Vec<&(String, String)> = f.launch_envs[0]
        .iter()
        .filter(|(k, _)| k == "AP_DOOR")
        .collect();
    assert_eq!(doors, [&("AP_DOOR".to_owned(), door.clone())]);
    assert!(
        f.text("bin/env.1")
            .lines()
            .any(|l| l == format!("AP_DOOR={door}"))
    );
    // The words after `systemd-run … --` are the base's but for the view (`specs/ap/run-limits.md`
    // R16): its one bind of the door, read-only; no other word names the door.
    let launch = &f.launches[0];
    let at = launch.iter().position(|a| a == "--").unwrap();
    let after = &launch[at + 1..];
    let flags: Vec<&str> = after[..4].iter().map(String::as_str).collect();
    assert_eq!(
        flags,
        [BWRAP, "--unshare-user", "--disable-userns", "--unshare-pid"]
    );
    let dev = after.iter().position(|a| a == "--dev").unwrap();
    let head: Vec<&str> = after[dev..dev + 13].iter().map(String::as_str).collect();
    let (a1, scratch) = (f.s("a1"), f.s("scratch"));
    assert_eq!(
        head,
        [
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--ro-bind",
            "/proc/sys",
            "/proc/sys",
            "--bind",
            &a1,
            &a1,
            "--bind",
            &scratch,
            &scratch,
        ]
    );
    let end = after.iter().position(|a| a == "--cap-drop").unwrap();
    let repo = f.s("repo");
    assert_eq!(after[end - 2..end], ["--remount-ro", "/"]);
    assert_eq!(
        after[end..end + 5],
        ["--cap-drop", "ALL", "--chdir", &repo, "--"]
    );
    let bind = ["--ro-bind", &door, &door].map(str::to_owned);
    let bound = after[..dev].windows(3).position(|w| w == bind);
    assert!(bound.is_some(), "{after:?}");
    let naming: Vec<&String> = launch
        .iter()
        .filter(|a| a.contains(".door") || a.contains("AP_DOOR"))
        .collect();
    assert_eq!(naming, [&door, &door], "{launch:?}");
    // The record's `limits` is the base's, the view's, which names the door, and the proxy's
    // (`specs/ap/run-limits.md` R7).
    let keys: Vec<&String> = v["limits"].as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["bwrap", "egress", "hidden", "scratch", "view", "writable"]
    );
    assert!(
        v["limits"]["view"]
            .as_array()
            .unwrap()
            .contains(&json!(door)),
        "{v}"
    );
    // The first entry is the home of the launch (`specs/ap/run-limits.md` R14).
    assert_eq!(v["limits"]["writable"], json!([v["home"], scratch]));
    // A door that is asked nothing writes nothing.
    assert!(!f.t.join("door.jsonl").exists());
}

// spec: specs/ap/door.md#R1
// spec: specs/ap/door.md#R8
#[test]
fn r1_the_door_of_a_long_path_and_of_a_final_slash_is_reached() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    // A directory that makes the scratch path 200 bytes, a short name and a long one, and a path
    // written with a final `/`.
    let deep = |len: usize| {
        let base = f.s("");
        let mut p = base.clone();
        while p.len() < len {
            p.push_str(&"d".repeat(40.min(len - p.len()).max(1)));
            p.push('/');
        }
        fs::create_dir_all(&p).unwrap();
        p
    };
    let long_dir = deep(200);
    let cases = [
        (format!("{long_dir}s"), format!("{long_dir}s.door")),
        (
            format!("{}{}", deep(60), "n".repeat(110)),
            format!("{}{}.door", deep(60), "n".repeat(110)),
        ),
        (f.s("slash/"), f.s("slash.door")),
    ];
    assert!(cases[0].0.len() >= 200, "{}", cases[0].0.len());
    f.then("ap fn route < /dev/null\n");
    let mut f = f;
    for (i, (scratch, door)) in cases.iter().enumerate() {
        let _ = fs::remove_file(f.t.join("bin/count"));
        let mut r = f.request("implementer");
        r["limits"]["scratch"] = json!(scratch);
        r["out"] = json!(f.s(&format!("x{i}.md")));
        let (back, result) = f.run(r);
        f = back;
        let (v, status) = result.unwrap();
        assert_eq!(status, 0, "{scratch}: {v}");
        assert!(f.text("bin/env.1").contains(&format!("AP_DOOR={door}\n")));
        assert_eq!(f.text("bin/door.1").trim(), "socket", "{door}");
        assert_eq!(
            f.text("bin/then.rc").trim(),
            "0",
            "{}",
            f.text("bin/then.err")
        );
        assert!(f.text("bin/then.out").contains("specs/ap/door.md"));
        assert!(fs::symlink_metadata(door).is_err(), "{door} remains");
        assert!(fs::symlink_metadata(scratch.trim_end_matches('/')).is_err());
    }
    // Nothing else is left beside the doors.
    let left: Vec<String> = fs::read_dir(&f.t)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".ap-door"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

// spec: specs/ap/door.md#R1
// spec: specs/ap/run-limits.md#R13
#[test]
fn r1_a_name_in_the_way_of_the_door_fails_the_call_before_any_launch() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    write(&f.t.join("scratch.door"), "mine", 0o644);
    let r = f.request("reviewer");
    let (f, result) = f.run(r);
    let (v, status) = result.unwrap();
    assert_eq!(status, 3, "{v}");
    assert_eq!(
        (&v["state"], &v["unmet"]),
        (&json!("failed"), &json!("launch"))
    );
    assert!(f.launches.is_empty());
    assert_eq!(f.text("scratch.door"), "mine");
    assert!(!f.t.join("scratch").exists());
}

// spec: specs/ap/door.md#R2
// spec: specs/ap/door.md#R6
#[test]
fn r2_every_other_request_is_refused_invalid_request_without_effect() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    let r = f.request("reviewer");
    let door = f.door();
    let repo = f.s("repo");
    let running = f.start(r, true);
    let line = |v: Value| format!("{v}\n").into_bytes();
    let fn_ok = json!({"door": 1, "verb": "fn", "name": "route", "input": {}});
    let with = |k: &str, v: Value| {
        let mut r = fn_ok.clone();
        r[k] = v;
        line(r)
    };
    let without = |k: &str| {
        let mut r = fn_ok.clone();
        r.as_object_mut().unwrap().remove(k);
        line(r)
    };
    let check = |k: &str, v: Value| {
        let mut r = check_request(&repo, &["./check"]);
        r[k] = v;
        line(r)
    };
    let checked_ok = json!({"door": 1, "verb": "checked", "call": "0".repeat(32), "exit": 0,
        "seconds": 1.5, "lock_wait_seconds": null});
    let checked = |k: &str, v: Value| {
        let mut r = checked_ok.clone();
        r[k] = v;
        line(r)
    };
    let checked_without = |k: &str| {
        let mut r = checked_ok.clone();
        r.as_object_mut().unwrap().remove(k);
        line(r)
    };
    let mut long = b"{\"door\": 1, \"x\": \"".to_vec();
    long.extend(vec![b'a'; 65_536]);
    long.extend(b"\"}\n");
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("not json", b"door please\n".to_vec(), "request"),
        ("an array", b"[1]\n".to_vec(), "request"),
        ("too long", long, "request"),
        ("door 2", with("door", json!(2)), "door"),
        ("door as text", with("door", json!("1")), "door"),
        ("no door", without("door"), "door"),
        ("another verb", with("verb", json!("action")), "verb"),
        ("no verb", without("verb"), "verb"),
        ("another member", with("extra", json!(1)), "request"),
        ("no input", without("input"), "input"),
        ("input not an object", with("input", json!([])), "input"),
        ("name not text", with("name", json!(1)), "name"),
        ("timeout 0", check("timeout", json!(0)), "timeout"),
        (
            "timeout too long",
            check("timeout", json!(14_401)),
            "timeout",
        ),
        ("timeout as text", check("timeout", json!("60")), "timeout"),
        ("no words", check("command", json!([])), "command"),
        (
            "an empty first word",
            check("command", json!([""])),
            "command",
        ),
        ("a word not text", check("command", json!([1])), "command"),
        ("dir not text", check("dir", json!(null)), "dir"),
        ("an empty reason", check("reason", json!("")), "reason"),
        (
            "a reason too long",
            check("reason", json!("a".repeat(501))),
            "reason",
        ),
        (
            "a reason with a line feed",
            check("reason", json!("a\nb")),
            "reason",
        ),
        (
            "a reason with a NUL",
            check("reason", json!("a\u{0}b")),
            "reason",
        ),
        ("a reason not text", check("reason", Value::Null), "reason"),
        ("a call not hex", checked("call", json!("x")), "call"),
        (
            "a call in upper case",
            checked("call", json!("A".repeat(32))),
            "call",
        ),
        ("exit 256", checked("exit", json!(256)), "exit"),
        ("exit -1", checked("exit", json!(-1)), "exit"),
        ("exit as text", checked("exit", json!("0")), "exit"),
        ("seconds -1", checked("seconds", json!(-1)), "seconds"),
        ("seconds null", checked("seconds", Value::Null), "seconds"),
        (
            "a lock wait as text",
            checked("lock_wait_seconds", json!("1")),
            "lock_wait_seconds",
        ),
        ("no exit", checked_without("exit"), "exit"),
        (
            "no lock wait",
            checked_without("lock_wait_seconds"),
            "lock_wait_seconds",
        ),
        ("checked with a dir", checked("dir", json!(repo)), "request"),
    ];
    for (name, bytes, field) in &cases {
        let (out, err, closing) = raw(&door, bytes);
        assert_eq!(closing, refused("invalid_request", field), "{name}");
        assert!(out.is_empty() && err.is_empty(), "{name}");
    }
    // No line within 10 seconds.
    let start = Instant::now();
    let mut s = UnixStream::connect(&door).unwrap();
    s.write_all(b"{\"door\": 1").unwrap();
    let (_, _, closing) = frames(&mut s);
    assert_eq!(closing, refused("invalid_request", "request"));
    assert!(
        start.elapsed() >= Duration::from_secs(9),
        "{:?}",
        start.elapsed()
    );
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    // No refusal had an effect.
    assert!(!f.t.join("ont.args").exists());
    assert!(!f.t.join("pc/calls").exists());
    assert!(!f.t.join("git.args").exists());
    let lines = f.lines("door.jsonl");
    assert_eq!(lines.len(), cases.len() + 1);
    for l in &lines {
        eight(l);
        assert_eq!(
            (&l["exit"], &l["reason"]),
            (&Value::Null, &json!("invalid_request"))
        );
        assert_eq!(l["run"], json!(f.s("x.md.run.json")));
        assert_eq!(l["role"], json!("reviewer"));
    }
    assert_eq!(lines[0]["verb"], Value::Null);
    assert_eq!(
        (&lines[3]["verb"], &lines[3]["name"]),
        (&json!("fn"), &json!("route"))
    );
    assert_eq!(
        (&lines[12]["verb"], &lines[12]["name"]),
        (&json!("check"), &json!("./check"))
    );
}

// spec: specs/ap/door.md#R2
#[test]
fn r2_the_door_serves_four_requests_at_once_and_the_fifth_waits() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    fs::write(f.t.join("ont.mode"), "wait").unwrap();
    let r = f.request("reviewer");
    let door = f.door();
    let clients: Vec<Command> = (0..5)
        .map(|_| {
            let mut c = f.client(Some(&door), &["fn", "route"]);
            c.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            c
        })
        .collect();
    let t = f.t.clone();
    let running = f.start(r, true);
    let mut children: Vec<Child> = clients
        .into_iter()
        .map(|mut c| forks::forking(|| c.spawn()).unwrap())
        .collect();
    for c in &mut children {
        assert_eq!(c.wait().unwrap().code(), Some(0));
    }
    let (_f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let times = fs::read_to_string(t.join("ont.times")).unwrap_or_default();
    let (mut now, mut most) = (0, 0);
    for l in times.lines() {
        now += if l == "start" { 1 } else { -1 };
        most = most.max(now);
    }
    assert_eq!(times.lines().count(), 10, "{times}");
    assert_eq!(most, 4, "{times}");
}

// spec: specs/ap/door.md#R3
#[test]
fn r3_check_is_admitted_for_its_two_roles_and_its_own_cwd_alone() {
    if on_pc() {
        return;
    }
    for role in ["implementer", "fixer", "reviewer"] {
        let f = Fake::new().with_policy();
        fs::write(f.t.join("pc/down"), "").unwrap();
        let other = f.s("elsewhere");
        std::os::unix::fs::symlink(f.t.join("repo"), f.t.join("link")).unwrap();
        let link = f.s("link");
        let (door, repo) = (f.door(), f.s("repo"));
        let r = f.request(role);
        let running = f.start(r, true);
        let mut request = check_request(&repo, &["./check", "content"]);
        request["reason"] = json!("a doubt");
        let (_, _, closing) = ask(&door, &request);
        // Each closing the stage runs here after carries a call (R4).
        let (closing, call) = split(closing);
        assert!(call.is_some(), "{role}");
        let calls = |t: &Path| fs::read_to_string(t.join("pc/calls")).unwrap_or_default();
        if role == "reviewer" {
            assert_eq!(closing, refused("not_admitted", "role"));
        } else {
            assert_eq!(closing, Some(json!({"here": "pc_unreachable"})), "{role}");
            assert_eq!(calls(&running.t), "ping\n", "{role}");
            for dir in [&other, &link] {
                let mut request = check_request(dir, &["./check", "content"]);
                request["reason"] = json!("a doubt");
                let (_, _, closing) = ask(&door, &request);
                let (closing, call) = split(closing);
                assert_eq!(closing, refused("not_admitted", "dir"), "{role} {dir}");
                assert!(call.is_some(), "{role} {dir}");
            }
        }
        let t = running.t.clone();
        let (f, result) = running.finish();
        assert_eq!(result.unwrap().1, 0);
        // A refusal started no `tailscale`.
        let want = if role == "reviewer" { "" } else { "ping\n" };
        assert_eq!(calls(&t), want, "{role}");
        for l in f.lines("door.jsonl") {
            eight(&l);
        }
    }
}

/// The built `ap check` with `AP_DOOR` `door`, as a stage's client: the test's policy, its record
/// files and lock, a `tailscale` that notes it ran.
fn check_client(t: &Path, door: &str, args: &[&str]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ap"));
    c.arg("check")
        .args(args)
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", t.join("client").display()),
        )
        .env("HOME", t.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", t.join("gitconfig"))
        .env("AP_POLICY_FILE", t.join("policy.json"))
        .env("AP_CHECKS_LOG", t.join("client-checks.jsonl"))
        .env("AP_CALLS_LOG", "")
        .env("HOST_CARGO_LOCK", t.join("build.lock"))
        .env("TMPDIR", t.join("tmp"))
        .env("AP_DOOR", door)
        .stdin(Stdio::null());
    forks::forking(|| c.output()).unwrap()
}
// spec: specs/ap/door.md#R3
// spec: specs/ap/door.md#R6
// spec: specs/ap/door.md#R15
// spec: specs/ap/door.md#R16
// spec: specs/ap/door.md#R17
#[test]
fn door_refuses_a_whole_suite_of_every_stage_role() {
    if on_pc() {
        return;
    }
    let whole: [&[&str]; 34] = [
        &["./check"],
        &["./check", "all"],
        &["./check", "all", "more"],
        &["./check", "test"],
        &["./check", "test", "--locked"],
        &["cargo", "test"],
        &["cargo", "test", "--locked"],
        &["cargo", "test", "--workspace"],
        &["cargo", "test", "--all"],
        &["cargo", "test", "--locked", "-p", "ap"],
        &["cargo", "test", "--package", "ap"],
        &["cargo", "test", "-p", "ap", "--tests"],
        &["cargo", "test", "--locked", "-p", "ap", "--doc"],
        &["cargo", "test", "-p", "ap", "--bins"],
        &["cargo", "test", "-p", "ap", "--example", "x"],
        &["cargo", "+stable", "test", "--workspace", "--lib"],
        &["bash", "-c", "./check"],
        &["sh", "-c", "cargo test --workspace"],
        &["bash", "-c", "cd engine && ./check all"],
        &["bash", "-lc", "cargo test --locked -p ap && true"],
        &["sh", "-c", "FOO=1 ./check test"],
        &["bash", "-c", "sh -c 'cargo test'"],
        &["ap", "check", "/x"],
        &["ap", "check", "/x", "--here"],
        &["cargo", "test", "-p", "ap", "--", "--nocapture"],
        &["bash", "-c", "./check 2>&1 | tail -50"],
        &["bash", "-c", "./check > /tmp/log"],
        &["bash", "-c", "./check >>/tmp/log 2>&1"],
        &["bash", "-c", "./check &>/tmp/log"],
        &["bash", "-c", "./check </dev/null"],
        &["bash", "-c", "cargo test -p ap 2>&1 | tail"],
        &["bash", "-c", "cargo test --locked -p ap >out.txt"],
        &["bash", "-c", "./check # all"],
        &["sh", "-c", "true\n# note\n./check test 2>/dev/null"],
    ];
    for role in ["implementer", "fixer", "reviewer"] {
        let f = Fake::new().with_policy();
        fs::write(f.t.join("pc/down"), "").unwrap();
        let (door, repo, other) = (f.door(), f.s("repo"), f.s("elsewhere"));
        let r = f.request(role);
        let running = f.start(r, true);
        // The role is judged first, then a whole-suite command, then the dir: with or without a
        // reason, on the stage's dir or another, nothing is run and no call is given.
        let want = if role == "reviewer" {
            refused("not_admitted", "role")
        } else {
            refused("whole_suite_refused", "command")
        };
        let mut seen = 0;
        for words in whole {
            for dir in [&repo, &other] {
                for reason in [None, Some("the gate ran before a merge")] {
                    let mut request = check_request(dir, words);
                    if let Some(reason) = reason {
                        request["reason"] = json!(reason);
                    }
                    let (out, err, closing) = ask(&door, &request);
                    // The role's refusal carries a call as before (R4); the whole-suite one none.
                    let (closing, call) = split(closing);
                    assert_eq!(call.is_some(), role == "reviewer", "{role} {words:?}");
                    assert_eq!(closing, want, "{role} {words:?} {dir} {reason:?}");
                    assert!(out.is_empty() && err.is_empty(), "{words:?}");
                    seen += 1;
                }
            }
        }
        // A reason of an invalid form is still `invalid_request` first.
        let mut request = check_request(&repo, &["./check"]);
        request["reason"] = json!("");
        let (_, _, closing) = ask(&door, &request);
        let (closing, _) = split(closing);
        assert_eq!(closing, refused("invalid_request", "reason"), "{role}");
        let (f, result) = running.finish();
        assert_eq!(result.unwrap().1, 0);
        let lines = f.lines("door.jsonl");
        for l in &lines {
            eight(l);
        }
        let code = if role == "reviewer" {
            "not_admitted"
        } else {
            "whole_suite_refused"
        };
        let refusals = lines.iter().filter(|l| l["reason"] == code).count();
        assert_eq!(refusals, seen, "{role}");
        assert!(lines.iter().all(|l| l["verb"] == "check"), "{role}");
        // No call reached the PC and no row was written.
        assert!(!f.t.join("pc/calls").exists(), "{role}");
        assert!(f.lines("checks.jsonl").is_empty(), "{role}");
    }
}

// spec: specs/ap/door.md#R3
// spec: specs/ap/door.md#R15
// spec: specs/ap/door.md#R17
#[test]
fn door_admits_a_scoped_command_and_the_partial_modes() {
    if on_pc() {
        return;
    }
    let partial: [&[&str]; 24] = [
        &["python3", "-I", "-B", "crates/ap/src/check/scoped.py"],
        &["./check", "content"],
        &["./check", "python"],
        &["./check", "lint"],
        &["./check", "engine"],
        &["./check", "test", "--shard", "one"],
        &["./check", "test", "--shard=one"],
        &["cargo", "test", "-p", "ap", "--test", "door"],
        &["cargo", "test", "--locked", "-p", "ap", "--lib"],
        &["cargo", "test", "-p", "ap", "--bin", "ap"],
        &["cargo", "test", "-p", "ap", "door_admits"],
        &["cargo", "test", "--locked", "--test", "door"],
        &["cargo", "test", "--lib"],
        &["cargo", "test", "door_admits"],
        &["cargo", "test", "--doc"],
        &["cargo", "build"],
        &["cargo", "clippy", "--workspace"],
        &["bash", "-c", "./check content"],
        &["sh", "-c", "cargo test -p ap --test door && ./check lint"],
        &["sh", "-c", "true"],
        &["bash", "-c", "./check lint 2>&1 | tail -50"],
        &["bash", "-c", "./check test --shard one >/tmp/log 2>&1"],
        &["bash", "-c", "cargo test -p ap --test door 2>&1 # whole"],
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
    ];
    for role in ["implementer", "fixer"] {
        let f = Fake::new().with_policy();
        fs::write(f.t.join("pc/down"), "").unwrap();
        let (door, repo) = (f.door(), f.s("repo"));
        let r = f.request(role);
        let running = f.start(r, true);
        for words in partial {
            for reason in [None, Some("a doubt")] {
                let mut request = check_request(&repo, words);
                if let Some(reason) = reason {
                    request["reason"] = json!(reason);
                }
                let (_, _, closing) = ask(&door, &request);
                let (closing, call) = split(closing);
                assert_eq!(
                    closing,
                    Some(json!({"here": "pc_unreachable"})),
                    "{role} {words:?}"
                );
                assert!(call.is_some(), "{role} {words:?}");
            }
        }
        let (f, result) = running.finish();
        assert_eq!(result.unwrap().1, 0);
        let lines = f.lines("door.jsonl");
        for l in &lines {
            eight(l);
        }
        assert!(lines.iter().all(|l| l["reason"] != "whole_suite_refused"));
    }
}

// spec: specs/ap/door.md#R4
// spec: specs/ap/door.md#R6
#[test]
fn r4_the_pc_runs_the_check_and_its_streams_status_and_row_come_back() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    let (door, repo) = (f.door(), f.s("repo"));
    let pc = f.s("pc/work/trees");
    let r = f.request("implementer");
    let running = f.start(r, true);
    let (out, err, closing) = ask(&door, &check_request(&repo, PLACED));
    assert_eq!(closing, Some(json!({"exit": 3})));
    assert!(
        text(&out).starts_with(&format!("check ran in {pc}/")),
        "{}",
        text(&out)
    );
    let err = text(&err);
    assert!(
        err.starts_with("check: on pc (4 CPUs, load 0.10, 16384 MB available)\n"),
        "{err}"
    );
    assert!(err.ends_with("check err\n"), "{err}");
    for n in [0, 255] {
        let script = format!("echo out {n}; echo err {n} >&2; exit {n}");
        let (out, err, closing) = ask(&door, &check_request(&repo, &["sh", "-c", &script]));
        assert_eq!(closing, Some(json!({ "exit": n })));
        assert_eq!(text(&out), format!("out {n}\n"));
        assert!(
            text(&err).ends_with(&format!("err {n}\n")),
            "{}",
            text(&err)
        );
    }
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let rows = f.lines("checks.jsonl");
    assert_eq!(rows.len(), 3);
    for (row, exit) in rows.iter().zip([3, 0, 255]) {
        assert_eq!((&row["host"], &row["reason"]), (&json!("pc"), &Value::Null));
        assert_eq!((&row["dir"], &row["exit"]), (&json!(repo), &json!(exit)));
        assert_eq!(row["repository"], json!("example/repo"));
    }
    assert_eq!(rows[0]["command"], json!(PLACED));
    // Every `git` of the door has the two settings before its command word.
    // (`ap run`'s own Git calls, which name `-C` first, carry them too.)
    let git = f.text("git.args");
    let door_calls = git.lines().filter(|l| l.starts_with("-c ")).count();
    assert!(door_calls >= 15, "{git}");
    for l in git.lines() {
        let words: Vec<&str> = l.split(' ').collect();
        let at = words.iter().position(|w| *w == "-c").unwrap_or(usize::MAX);
        assert_eq!(
            words.get(at..at + 4),
            Some(
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "core.fsmonitor=false"
                ][..]
            ),
            "{l}"
        );
        let flags = &words[..at + 4];
        assert!(
            flags
                .iter()
                .all(|w| w.starts_with('-') || w.starts_with('/') || w.starts_with("core.")),
            "{l}"
        );
    }
    let lines = f.lines("door.jsonl");
    assert_eq!(lines.len(), 3);
    for (l, exit) in lines.iter().zip([3, 0, 255]) {
        eight(l);
        assert_eq!(
            (&l["verb"], &l["exit"], &l["reason"]),
            (&json!("check"), &json!(exit), &Value::Null)
        );
        assert_eq!(l["role"], json!("implementer"));
    }
    assert_eq!(lines[0]["name"], json!("./check"));
    assert_eq!(lines[1]["name"], json!("sh"));
}

// spec: specs/ap/door.md#R2
// spec: specs/ap/door.md#R4
// spec: specs/ap/check.md#R15
#[test]
fn r4_a_row_the_pc_ran_carries_the_stage_run_and_the_head_reported() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    let (door, repo) = (f.door(), f.s("repo"));
    let r = f.request("implementer");
    let running = f.start(r, true);
    let sent = "0123456789abcdef0123456789abcdef01234567";
    let mut with_head = check_request(&repo, &["sh", "-c", "exit 5"]);
    with_head["head"] = json!(sent);
    assert_eq!(ask(&door, &with_head).2, Some(json!({"exit": 5})));
    let without = check_request(&repo, &["sh", "-c", "exit 6"]);
    assert_eq!(ask(&door, &without).2, Some(json!({"exit": 6})));
    // A head of another form is refused before anything runs, in `check` and in `checked`.
    let long = "a".repeat(64);
    let malformed = [
        json!("0123456789ABCDEF0123456789ABCDEF01234567"),
        json!("0123456789abcdef0123456789abcdef0123456"),
        json!(format!("{long}0")),
        json!("g123456789abcdef0123456789abcdef01234567"),
        json!(""),
        json!(7),
        Value::Null,
    ];
    for head in &malformed {
        let mut request = check_request(&repo, &["sh", "-c", "exit 7"]);
        request["head"] = head.clone();
        assert_eq!(
            ask(&door, &request).2,
            refused("invalid_request", "head"),
            "{head}"
        );
        let report = json!({"door": 1, "verb": "checked",
            "call": "0123456789abcdef0123456789abcdef", "exit": 0, "seconds": 1.0,
            "lock_wait_seconds": null, "head": head});
        assert_eq!(
            ask(&door, &report).2,
            refused("invalid_request", "head"),
            "{head}"
        );
    }
    // A head of 64 digits is taken.
    let mut sha256 = check_request(&repo, &["sh", "-c", "exit 8"]);
    sha256["head"] = json!(long);
    assert_eq!(ask(&door, &sha256).2, Some(json!({"exit": 8})));
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let rows = f.lines("checks.jsonl");
    assert_eq!(rows.len(), 3, "{rows:?}");
    let run = json!(f.s("x.md.run.json"));
    for (row, (exit, head)) in
        rows.iter()
            .zip([(5, json!(sent)), (6, Value::Null), (8, json!(long))])
    {
        assert_eq!((&row["host"], &row["exit"]), (&json!("pc"), &json!(exit)));
        assert_eq!((&row["run"], &row["head_reported"]), (&run, &head), "{row}");
        assert!(row.get("reported_by").is_none(), "{row}");
        assert!(row["head"].is_string(), "{row}");
    }
    let lines = f.lines("door.jsonl");
    for l in &lines {
        eight(l);
    }
    assert!(f.text("pc/calls").lines().filter(|l| *l == "ping").count() >= 3);
}

// spec: specs/ap/door.md#R4
// spec: specs/ap/door.md#R6
#[test]
fn r4_a_pc_down_busy_or_lost_closes_here_without_a_row_or_a_command() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    let (door, repo) = (f.door(), f.s("repo"));
    let marker = f.s("ran");
    let t = f.t.clone();
    let r = f.request("fixer");
    let running = f.start(r, true);
    let command = ["sh", "-c", &format!(": > {marker}")];
    let cases = [
        ("down", "pc_unreachable"),
        ("low", "pc_memory_low"),
        ("lose", "pc_lost"),
    ];
    for (how, reason) in cases {
        match how {
            "low" => fs::write(
                t.join("pc/meminfo"),
                "MemTotal: 32000000 kB\nMemAvailable:   1048576 kB\n",
            )
            .unwrap(),
            other => fs::write(t.join("pc").join(other), "").unwrap(),
        }
        let (out, err, closing) = ask(&door, &check_request(&repo, &command));
        assert_eq!(split(closing).0, Some(json!({ "here": reason })), "{how}");
        assert!(out.is_empty(), "{how}");
        if how == "lose" {
            assert!(text(&err).starts_with("check: on pc ("), "{}", text(&err));
        }
        let _ = fs::remove_file(t.join("pc/down"));
        fs::write(
            t.join("pc/meminfo"),
            "MemTotal: 32000000 kB\nMemAvailable:   16777216 kB\n",
        )
        .unwrap();
    }
    // A worktree the door's own reading refuses: `here` with the refusal's code.
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    assert!(!f.t.join("ran").exists());
    assert!(!f.t.join("checks.jsonl").exists());
    let lines = f.lines("door.jsonl");
    let reasons: Vec<&Value> = lines.iter().map(|l| &l["reason"]).collect();
    assert_eq!(
        reasons,
        [
            &json!("pc_unreachable"),
            &json!("pc_memory_low"),
            &json!("pc_lost")
        ]
    );
    for l in &lines {
        eight(l);
        assert_eq!(l["exit"], Value::Null);
    }
}

// spec: specs/ap/door.md#R4
#[test]
fn r4_a_policy_or_worktree_the_door_refuses_closes_here_with_its_code() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    let reasoned = check_request(&repo, &["./check", "content"]);
    fs::write(t.join("policy.json"), "{\"hosts\": []}").unwrap();
    let (_, _, closing) = ask(&door, &reasoned);
    assert_eq!(split(closing).0, Some(json!({"here": "policy_invalid"})));
    fs::write(t.join("policy.json"), "{}").unwrap();
    let (_, _, closing) = ask(&door, &reasoned);
    assert_eq!(split(closing).0, Some(json!({"here": "no_pc_in_policy"})));
    let made = forks::forking(|| {
        Command::new("git")
            .args(["-C", &repo, "remote", "set-url", "origin", "/srv/repo.git"])
            .output()
            .unwrap()
    });
    assert!(made.status.success());
    let (_, _, closing) = ask(&door, &reasoned);
    assert_eq!(split(closing).0, Some(json!({"here": "origin_not_github"})));
    let (f, _) = running.finish();
    assert!(!f.t.join("pc/calls").exists());
}

// spec: specs/ap/door.md#R4
// spec: specs/ap/door.md#R6
#[test]
fn r4_a_client_gone_mid_call_ends_it_and_leaves_no_process() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    let (door, repo) = (f.door(), f.s("repo"));
    let pid_file = f.s("cmd.pid");
    let script = format!("echo $$ > {pid_file}; exec sleep 600");
    let args = ["check", &repo, "--timeout", "30", "--", "sh", "-c", &script];
    let mut client = f.client(Some(&door), &args);
    client
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    let mut child = forks::forking(|| client.spawn()).unwrap();
    wait_for("the command on the PC", || {
        fs::read_to_string(t.join("cmd.pid")).is_ok_and(|p| p.ends_with('\n'))
    });
    let pid = fs::read_to_string(t.join("cmd.pid")).unwrap();
    // The door's program of the call: the `tailscale` that carries it to the PC.
    let carrier = fs::read_to_string(t.join("pc/ssh.pid")).unwrap();
    assert!(alive(&pid) && alive(&carrier));
    child.kill().unwrap();
    child.wait().unwrap();
    wait_for("the call's end", || !alive(&carrier));
    wait_for("the line", || {
        fs::read_to_string(t.join("door.jsonl")).is_ok_and(|s| s.ends_with('\n'))
    });
    // What the fake PC still runs ends at its own bound (`specs/ap/check.md` R10); here, now.
    let _ = Command::new("kill").args(["-KILL", pid.trim()]).status();
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let lines = f.lines("door.jsonl");
    assert_eq!(lines.len(), 1);
    eight(&lines[0]);
    assert_eq!(
        (&lines[0]["exit"], &lines[0]["reason"]),
        (&Value::Null, &json!("client_gone"))
    );
    assert!(!f.t.join("checks.jsonl").exists());
}

// spec: specs/ap/door.md#R5
// spec: specs/ap/door.md#R6
#[test]
fn r5_fn_asks_the_engine_as_the_stage_for_a_function_of_the_list() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    let door = f.door();
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    let input = json!({"parameters": {"words": "the door", "limit": 2}});
    let (out, err, closing) = ask(
        &door,
        &json!({"door": 1, "verb": "fn", "name": "route", "input": input}),
    );
    assert_eq!(closing, Some(json!({"exit": 0})));
    assert_eq!(
        text(&out),
        "{\"answers\":[{\"path\":\"specs/ap/door.md\"}]}\n"
    );
    assert_eq!(text(&err), "engine note\n");
    assert_eq!(
        fs::read_to_string(t.join("ont.args")).unwrap(),
        "fn route\n"
    );
    assert_eq!(
        fs::read_to_string(t.join("ont.input")).unwrap(),
        format!("{input}\n")
    );
    let env: BTreeSet<String> = fs::read_to_string(t.join("ont.env"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let want: BTreeSet<String> = [
        format!(
            "PATH={}:{}:/usr/bin:/bin",
            t.join("fakes").display(),
            t.join("bin").display()
        ),
        format!("HOME={}", t.join("home").display()),
        "LANG=C.UTF-8".into(),
        "ONT_ROLE=implementer".into(),
        "ONT_AGENT=claude:sonnet".into(),
    ]
    .into();
    assert_eq!(env, want);
    // The engine's refusal: its streams and its exit.
    fs::write(t.join("ont.mode"), "refuse").unwrap();
    let (out, err, closing) = ask(
        &door,
        &json!({"door": 1, "verb": "fn", "name": "route", "input": {}}),
    );
    assert_eq!(closing, Some(json!({"exit": 2})));
    assert!(text(&out).contains("invalid_parameter"));
    assert_eq!(text(&err), "refused here\n");
    // A function the stage role's grant lacks: the engine refuses it `not_granted` (door.md R5).
    fs::write(t.join("ont.deny"), "other").unwrap();
    let (out, _, closing) = ask(
        &door,
        &json!({"door": 1, "verb": "fn", "name": "other", "input": {}}),
    );
    assert_eq!(closing, Some(json!({"exit": 2})));
    assert!(text(&out).contains("not_granted"));
    assert_eq!(
        fs::read_to_string(t.join("ont.args"))
            .unwrap()
            .lines()
            .count(),
        3
    );
    // The door's bound: 2 MiB of a stream.
    fs::write(t.join("ont.mode"), "flood").unwrap();
    let (out, _, closing) = ask(
        &door,
        &json!({"door": 1, "verb": "fn", "name": "route", "input": {}}),
    );
    assert_eq!(closing, Some(json!({"ended": "bound"})));
    assert_eq!(out.len(), 2 * 1024 * 1024);
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let lines = f.lines("door.jsonl");
    for l in &lines {
        eight(l);
        assert_eq!(l["verb"], json!("fn"));
    }
    let ends: Vec<(&Value, &Value, &Value)> = lines
        .iter()
        .map(|l| (&l["name"], &l["exit"], &l["reason"]))
        .collect();
    assert_eq!(
        ends,
        [
            (&json!("route"), &json!(0), &Value::Null),
            (&json!("route"), &json!(2), &Value::Null),
            (&json!("other"), &json!(2), &Value::Null),
            (&json!("route"), &Value::Null, &json!("bound")),
        ]
    );
}

// spec: specs/ap/door.md#R5
#[test]
fn r10_clause_is_served_as_route_is_and_a_name_off_the_list_is_still_refused() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    let door = f.door();
    let t = f.t.clone();
    let r = f.request("reviewer");
    let running = f.start(r, true);
    let input = json!({"parameters": {"key": "o/r:specs/ap/review.md#R13"}});
    let (out, _, closing) = ask(
        &door,
        &json!({"door": 1, "verb": "fn", "name": "clause", "input": input}),
    );
    assert_eq!(closing, Some(json!({"exit": 0})));
    assert!(!out.is_empty());
    // An ungranted function is refused by the engine; the door has no list of its own.
    fs::write(t.join("ont.deny"), "ungranted_fn").unwrap();
    let (_, _, closing) = ask(
        &door,
        &json!({"door": 1, "verb": "fn", "name": "ungranted_fn", "input": {}}),
    );
    assert_eq!(closing, Some(json!({"exit": 2})));
    assert_eq!(
        fs::read_to_string(t.join("ont.args")).unwrap(),
        "fn clause\nfn ungranted_fn\n"
    );
    assert_eq!(fs::read_to_string(t.join("ont.input")).unwrap(), "{}\n");
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let lines = f.lines("door.jsonl");
    let names: Vec<Value> = lines.iter().map(|l| l["name"].clone()).collect();
    assert_eq!(names, [json!("clause"), json!("ungranted_fn")]);
    let ends: Vec<(&Value, &Value)> = lines.iter().map(|l| (&l["exit"], &l["reason"])).collect();
    assert_eq!(ends, [(&json!(0), &Value::Null), (&json!(2), &Value::Null)]);
}

// spec: specs/ap/door.md#R5
#[test]
fn r5_the_store_of_the_request_is_named_and_an_engine_that_cannot_start_is_127() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    let mut r = f.request("implementer");
    r["intent"] = json!("i1");
    r["store"] = json!(f.s("store"));
    let door = f.door();
    let t = f.t.clone();
    let running = f.start(r, true);
    let (_, _, closing) = ask(
        &door,
        &json!({"door": 1, "verb": "fn", "name": "route", "input": {}}),
    );
    assert_eq!(closing, Some(json!({"exit": 0})));
    assert_eq!(
        fs::read_to_string(t.join("ont.args")).unwrap(),
        format!("fn route --store {}\n", t.join("store").display())
    );
    fs::remove_file(t.join("fakes/ont")).unwrap();
    let (_, _, closing) = ask(
        &door,
        &json!({"door": 1, "verb": "fn", "name": "route", "input": {}}),
    );
    assert_eq!(closing, Some(json!({"exit": 127})));
    let (f, _) = running.finish();
    assert_eq!(f.lines("door.jsonl")[1]["exit"], json!(127));
}

/// The scenario of the record's mode under the umask the test binary was started with.
fn record_under_umask() {
    let f = Fake::new();
    f.then("ap fn route < /dev/null\n");
    let r = f.request("reviewer");
    let (f, result) = f.run(r);
    assert_eq!(result.unwrap().1, 0);
    let mode = fs::metadata(f.t.join("door.jsonl"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}
#[test]
fn r6_child_the_record_under_a_umask() {
    if std::env::var_os("AP_DOOR_TEST_UMASK").is_some() {
        record_under_umask();
    }
}

// spec: specs/ap/door.md#R6
#[test]
fn r6_the_record_is_made_0600_under_any_umask_and_a_file_that_exists_keeps_its_mode() {
    if on_pc() {
        return;
    }
    for umask in ["022", "077"] {
        let exe = std::env::current_exe().unwrap();
        let out = forks::forking(|| {
            Command::new("sh")
                .args([
                    "-c",
                    &format!("umask {umask}; exec \"$0\" \"$@\""),
                    exe.to_str().unwrap(),
                    "--exact",
                    "r6_child_the_record_under_a_umask",
                    "--test-threads=1",
                ])
                .env("AP_DOOR_TEST_UMASK", "1")
                .output()
                .unwrap()
        });
        assert!(out.status.success(), "umask {umask}: {out:?}");
        assert!(
            text(&out.stdout).contains("1 passed"),
            "{}",
            text(&out.stdout)
        );
    }
    let f = Fake::new();
    write(&f.t.join("door.jsonl"), "", 0o644);
    f.then("ap fn route < /dev/null\n");
    let r = f.request("reviewer");
    let (f, result) = f.run(r);
    assert_eq!(result.unwrap().1, 0);
    let meta = fs::metadata(f.t.join("door.jsonl")).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o644);
    let lines = f.lines("door.jsonl");
    assert_eq!(lines.len(), 1);
    eight(&lines[0]);
    assert_eq!(
        (&lines[0]["role"], &lines[0]["name"], &lines[0]["exit"]),
        (&json!("reviewer"), &json!("route"), &json!(0))
    );
}

// spec: specs/ap/door.md#R6
#[test]
fn r6_the_line_is_appended_before_the_closing_is_sent() {
    if on_pc() {
        return;
    }
    // The record is a FIFO: the door's open of it waits for this test's reader, so a closing sent
    // before the line would reach the client while the line is still unwritten.
    let f = Fake::new();
    let log = f.t.join("door.jsonl");
    let made = forks::forking(|| Command::new("mkfifo").arg(&log).status());
    assert!(made.unwrap().success());
    let door = f.door();
    let r = f.request("implementer");
    let running = f.start(r, true);
    let mut s = UnixStream::connect(&door).unwrap();
    s.write_all(b"door please\n").unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let early = frames(&mut s);
    // Whatever the order, the FIFO is read to its end, so neither side stays blocked.
    let mut record = String::new();
    fs::File::open(&log)
        .unwrap()
        .read_to_string(&mut record)
        .unwrap();
    let closing = if early.2.is_none() {
        s.set_read_timeout(None).unwrap();
        frames(&mut s).2
    } else {
        early.2.clone()
    };
    let (_f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    assert_eq!(early.2, None, "the closing came before the line");
    let lines: Vec<&str> = record.lines().collect();
    assert_eq!(lines.len(), 1, "{record}");
    let line: Value = serde_json::from_str(lines[0]).unwrap();
    eight(&line);
    assert_eq!(
        (&line["exit"], &line["reason"]),
        (&Value::Null, &json!("invalid_request"))
    );
    assert_eq!(closing, refused("invalid_request", "request"));
}

// spec: specs/ap/door.md#R7
#[test]
fn r7_the_closing_ends_a_call_the_pc_holds_and_nothing_of_it_lives() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    let (door, repo) = (f.door(), f.s("repo"));
    let pid_file = f.s("cmd.pid");
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    let mut s = UnixStream::connect(&door).unwrap();
    let script = format!("echo $$ > {pid_file}; exec sleep 600");
    let mut request = check_request(&repo, &["sh", "-c", &script]);
    request["timeout"] = json!(30);
    s.write_all(format!("{request}\n").as_bytes()).unwrap();
    wait_for("the command on the PC", || {
        fs::read_to_string(t.join("cmd.pid")).is_ok_and(|p| p.ends_with('\n'))
    });
    let pid = fs::read_to_string(t.join("cmd.pid")).unwrap();
    let carrier = fs::read_to_string(t.join("pc/ssh.pid")).unwrap();
    let start = Instant::now();
    let (f, result) = running.finish();
    assert!(
        start.elapsed() < Duration::from_secs(20),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(result.unwrap().1, 0);
    assert!(!alive(&carrier), "the door's program of the call lives");
    let _ = Command::new("kill").args(["-KILL", pid.trim()]).status();
    let (_, _, closing) = frames(&mut s);
    assert!(
        closing.is_none() || closing == Some(json!({"ended": "closed"})),
        "{closing:?}"
    );
    assert!(fs::symlink_metadata(&door).is_err());
    let lines = f.lines("door.jsonl");
    assert_eq!(lines.len(), 1);
    eight(&lines[0]);
    assert_eq!(
        (&lines[0]["exit"], &lines[0]["reason"]),
        (&Value::Null, &json!("closed"))
    );
    assert!(!f.t.join("checks.jsonl").exists());
}

// spec: specs/ap/door.md#R8
#[test]
fn r8_ap_fn_refuses_before_any_connection_and_says_no_door() {
    let f = Fake::new();
    let refusal = |out: &Output, code: &str, field: &str, status: i32| {
        assert_eq!(out.status.code(), Some(status), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        let v: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(v["error"]["code"], json!(code), "{out:?}");
        assert_eq!(v["error"]["field"], json!(field), "{out:?}");
    };
    let door = Some("/nonexistent/door");
    let long = "r".repeat(65);
    for args in [
        vec!["fn"],
        vec!["fn", "route", "more"],
        vec!["fn", ""],
        vec!["fn", "Route"],
        vec!["fn", "1route"],
        vec!["fn", "ro-ute"],
        vec!["fn", long.as_str()],
    ] {
        refusal(&f.ap(door, &args, b""), "usage", "args", 2);
    }
    let help = f.ap(None, &["fn", "--help"], b"");
    assert_eq!(help.status.code(), Some(0));
    assert!(text(&help.stdout).starts_with("Usage: ap fn <name> < request.json\n"));
    for input in [
        b"[]".to_vec(),
        b"{".to_vec(),
        b"\"x\"".to_vec(),
        vec![b' '; 60_001],
    ] {
        refusal(
            &f.ap(door, &["fn", "route"], &input),
            "invalid_input",
            "stdin",
            2,
        );
    }
    refusal(
        &f.ap(None, &["fn", "route"], b"{}"),
        "no_door",
        "AP_DOOR",
        2,
    );
    refusal(
        &f.ap(Some(""), &["fn", "route"], b"{}"),
        "no_door",
        "AP_DOOR",
        2,
    );
    refusal(
        &f.ap(door, &["fn", "route"], b"{}"),
        "no_door",
        "AP_DOOR",
        3,
    );
    // A socket that closes without a closing message: the door is gone.
    let quiet = f.s("quiet.sock");
    let listener = std::os::unix::net::UnixListener::bind(&quiet).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut b = [0u8; 64];
        let _ = s.read(&mut b);
    });
    refusal(
        &f.ap(Some(&quiet), &["fn", "route"], b"{}"),
        "no_door",
        "AP_DOOR",
        3,
    );
    server.join().unwrap();
}

// spec: specs/ap/door.md#R8
#[test]
fn r8_ap_fn_answers_the_engine_or_the_door_refusal() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    let door = f.door();
    let t = f.t.clone();
    let r = f.request("reviewer");
    let running = f.start(r, true);
    let client = Fake::client_of(&t);
    let out = client(
        &door,
        &["fn", "route"],
        b"{\"parameters\": {\"words\": \"x\"}}",
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        "{\"answers\":[{\"path\":\"specs/ap/door.md\"}]}\n"
    );
    assert_eq!(text(&out.stderr), "engine note\n");
    // Empty or blank input is `{}`.
    let out = client(&door, &["fn", "route"], b" \n\t");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(t.join("ont.input")).unwrap(), "{}\n");
    fs::write(t.join("ont.mode"), "refuse").unwrap();
    let out = client(&door, &["fn", "route"], b"");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(text(&out.stderr), "refused here\n");
    // A name off the door's old list reaches the engine, whose refusal is `ap fn`'s: exit 2 (door.md R5, R8).
    let out = client(&door, &["fn", "other"], b"");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(text(&out.stderr), "refused here\n");
    let _ = running.finish();
}

// spec: specs/ap/door.md#R5
// spec: specs/ap/roles.md#R6
#[test]
fn door_asks_the_engine_in_the_stage_role() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    let door = f.door();
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    let client = Fake::client_of(&t);
    // The fake engine's grant: `route` and `clause` answer, `cost` is refused `not_granted`.
    fs::write(t.join("ont.deny"), "cost").unwrap();
    let out = client(&door, &["fn", "cost"], b"{\"parameters\": {}}");
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        "{\"status\":\"refused\",\"code\":\"not_granted\"}\n"
    );
    assert_eq!(fs::read_to_string(t.join("ont.args")).unwrap(), "fn cost\n");
    // The engine was asked as the stage: its own `ONT_ROLE` and no other role.
    let env = fs::read_to_string(t.join("ont.env")).unwrap();
    let roles: Vec<&str> = env.lines().filter(|l| l.starts_with("ONT_ROLE=")).collect();
    assert_eq!(roles, ["ONT_ROLE=implementer"]);
    // A name of another form is the door's own refusal, with no call of the engine.
    let (_, _, closing) = ask(
        &door,
        &json!({"door": 1, "verb": "fn", "name": "Cost", "input": {}}),
    );
    assert_eq!(closing, refused("invalid_request", "name"));
    assert_eq!(fs::read_to_string(t.join("ont.args")).unwrap(), "fn cost\n");
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let lines = f.lines("door.jsonl");
    assert_eq!(lines[0]["exit"], json!(2));
    assert_eq!(lines[0]["reason"], Value::Null);
}
impl Fake {
    /// The built `ap fn` with `AP_DOOR`, from a directory alone.
    fn client_of(t: &Path) -> impl Fn(&str, &[&str], &[u8]) -> Output {
        let t = t.to_owned();
        move |door: &str, args: &[&str], input: &[u8]| {
            let mut c = Command::new(env!("CARGO_BIN_EXE_ap"));
            c.args(args)
                .env_clear()
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", t.join("client").display()),
                )
                .env("AP_DOOR", door)
                .env("AP_CALLS_LOG", "")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = forks::forking(|| c.spawn()).unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            child.wait_with_output().unwrap()
        }
    }
}

// spec: specs/ap/check.md#R20
#[test]
fn r20_ap_check_under_the_door_for_each_of_its_outcomes() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let show = "echo door=${AP_DOOR:-unset} in $PWD";
    let r = f.request("implementer");
    let running = f.start(r, true);
    let check = |door: Option<&str>, words: &[&str]| {
        let mut args = vec!["check", repo.as_str(), "--timeout", "120", "--"];
        args.extend(words);
        let mut c = Command::new(env!("CARGO_BIN_EXE_ap"));
        c.args(&args)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", t.join("client").display()),
            )
            .env("HOME", t.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", t.join("gitconfig"))
            .env("AP_POLICY_FILE", t.join("policy.json"))
            .env("AP_CHECKS_LOG", t.join("client-checks.jsonl"))
            .env("AP_CALLS_LOG", "")
            .env("HOST_CARGO_LOCK", t.join("build.lock"))
            .stdin(Stdio::null());
        if let Some(d) = door {
            c.env("AP_DOOR", d);
        }
        forks::forking(|| c.output()).unwrap()
    };
    // The door ran it on the PC: its streams and its status are `ap check`'s.
    let out = check(Some(&door), PLACED);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(text(&out.stdout).starts_with(&format!(
        "check ran in {}/",
        t.join("pc/work/trees").display()
    )));
    let err = text(&out.stderr);
    assert!(
        err.starts_with("check: on pc (") && err.ends_with("check err\n"),
        "{err}"
    );
    // The door closed with `here` because the PC did not take it: the line, and no command (check.md R47).
    fs::write(t.join("pc/down"), "").unwrap();
    let out = check(Some(&door), &["sh", "-c", show]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert_eq!(
        text(&out.stderr),
        "check: not run (pc_unreachable); no check host took it: say in your answer that this check did not run\n"
    );
    assert!(out.stdout.is_empty(), "{out:?}");
    // No door at the path: `no_door`, which runs nothing here either (check.md R47).
    let out = check(Some("/nonexistent/door"), &["sh", "-c", show]);
    assert_eq!(out.status.code(), Some(75), "{out:?}");
    assert_eq!(text(&out.stderr), not_run("no_door"));
    assert!(out.stdout.is_empty(), "{out:?}");
    // A policy without `hosts.pc`: the door is asked and closes here (two lines: `check`, `checked`).
    fs::remove_file(t.join("pc/down")).unwrap();
    let lines_before = fs::read_to_string(t.join("door.jsonl"))
        .unwrap()
        .lines()
        .count();
    let policy = fs::read_to_string(t.join("policy.json")).unwrap();
    write(&t.join("policy.json"), "{}", 0o644);
    let out = check(Some(&door), &["sh", "-c", show]);
    assert_eq!(text(&out.stderr), "check: on this host (no_pc_in_policy)\n");
    assert_eq!(text(&out.stdout), format!("door=unset in {repo}\n"));
    let lines_after = fs::read_to_string(t.join("door.jsonl"))
        .unwrap()
        .lines()
        .count();
    assert_eq!(lines_before + 2, lines_after);
    // Under that policy no worker exists, so a call without a door runs here.
    let out = check(Some("/nonexistent/door"), &["sh", "-c", show]);
    assert_eq!(text(&out.stderr), "check: on this host (no_door)\n");
    assert_eq!(text(&out.stdout), format!("door=unset in {repo}\n"));
    // Without `AP_DOOR` a command here has none either, and `ap check` appends its own row.
    let out = check(None, &["sh", "-c", show]);
    assert_eq!(text(&out.stdout), format!("door=unset in {repo}\n"));
    write(&t.join("policy.json"), &policy, 0o644);
    let (f, _) = running.finish();
    // The door refused (a reviewer's check): `door_refused`, and nothing runs here (check.md R47).
    let (f, door_refused) = {
        let mut r = f.request("reviewer");
        r["out"] = json!(f.s("y.md"));
        let _ = fs::remove_file(f.t.join("bin/go"));
        let _ = fs::remove_file(f.t.join("bin/count"));
        let _ = fs::remove_file(f.t.join("bin/door.1"));
        let running = f.start(r, true);
        let out = check(Some(&door), &["sh", "-c", show]);
        let (f, _) = running.finish();
        (f, out)
    };
    assert_eq!(door_refused.status.code(), Some(75), "{door_refused:?}");
    assert_eq!(text(&door_refused.stderr), not_run("door_refused"));
    assert!(door_refused.stdout.is_empty(), "{door_refused:?}");
    // The client started no `tailscale` and appended no row: every row is the door's, the PC's one
    // and one of each call that `here` or a refusal left to the stage (not after `no_door`).
    assert!(!f.t.join("client-tailscale").exists());
    assert_eq!(f.lines("client-checks.jsonl").len(), 1);
    let rows = f.lines("checks.jsonl");
    let placed: Vec<(&Value, &Value)> = rows.iter().map(|r| (&r["host"], &r["reason"])).collect();
    assert_eq!(
        placed,
        [
            (&json!("pc"), &Value::Null),
            (&json!("not_run"), &json!("pc_unreachable")),
            (&json!("local"), &json!("no_pc_in_policy")),
            (&json!("not_run"), &json!("door_refused"))
        ]
    );
}

// spec: specs/ap/check.md#R20
// spec: specs/ap/door.md#R4
#[test]
fn r20_without_hosts_pc_the_door_is_asked_and_answers_here() {
    if on_pc() {
        return;
    }
    let role = "implementer";
    let f = Fake::new().with_policy();
    f.policy_with_pc(false);
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let r = f.request(role);
    let running = f.start(r, true);
    let show = "echo door=${AP_DOOR:-unset} in $PWD";
    let out = check_client(&t, &door, &[&repo, "--", "sh", "-c", show]);
    let placed = check_client(
        &t,
        &door,
        &[&repo, "--", "./check", "test", "--shard", "one"],
    );
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(text(&out.stderr), "check: on this host (no_pc_in_policy)\n");
    assert_eq!(text(&out.stdout), format!("door=unset in {repo}\n"));
    let lines = f.lines("door.jsonl");
    for l in &lines {
        eight(l);
    }
    let seen: Vec<(&Value, &Value)> = lines.iter().map(|l| (&l["verb"], &l["reason"])).collect();
    assert_eq!(placed.status.code(), Some(3), "{placed:?}");
    assert_eq!(seen.len(), 4, "{role}");
    // The rows are the door's; no `tailscale` ran on either side.
    let rows = f.lines("checks.jsonl");
    assert!(!rows.is_empty());
    for row in &rows {
        assert_eq!(
            (&row["host"], &row["reason"], &row["reported_by"]),
            (&json!("local"), &json!("no_pc_in_policy"), &json!("stage"))
        );
    }
    assert!(!f.t.join("client-checks.jsonl").exists());
    assert!(!f.t.join("client-tailscale").exists());
    assert!(!f.t.join("pc/calls").exists());
}

/// The keys of a row the door appends from a stage's report (`specs/ap/check.md` R15).
const REPORTED_KEYS: [&str; 23] = [
    "command",
    "dir",
    "end",
    "exit",
    "failed_tests",
    "head",
    "head_reported",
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
    "reported_by",
    "repository",
    "run",
    "seconds",
    "start",
];
fn epoch_of(stamp: &Value) -> i64 {
    let out = Command::new("date")
        .args(["-u", "-d", stamp.as_str().unwrap(), "+%s"])
        .output()
        .unwrap();
    text(&out.stdout).trim().parse().unwrap()
}

// spec: specs/ap/check.md#R15
// spec: specs/ap/check.md#R20
// spec: specs/ap/door.md#R4
// spec: specs/ap/door.md#R6
// spec: specs/ap/door.md#R3
#[test]
fn r20_a_check_run_here_under_the_door_leaves_one_row_through_the_door() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    // Without `hosts.pc` a call runs here; one that the PC did not take does not (check.md R47).
    f.policy_with_pc(false);
    write(&f.t.join("build.lock"), "", 0o644);
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    // A second worktree on GitHub, which is not the stage's: the door refuses it by its `dir`.
    let other = f.s("other");
    let made = forks::forking(|| {
        Command::new("bash")
            .args([
                "-c",
                &format!(
                    "mkdir -p {other} && cd {other} && git init -q -b main . \
                     && git remote add origin https://github.com/example/other.git \
                     && git -c user.name=t -c user.email=t@e commit -q --allow-empty -m one"
                ),
            ])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", t.join("gitconfig"))
            .output()
            .unwrap()
    });
    assert!(made.status.success(), "{made:?}");
    let head = text(
        &Command::new("git")
            .args(["-C", &repo, "rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_owned();
    let r = f.request("implementer");
    let running = f.start(r, true);
    // The command's status is `ap check`'s; its row comes from the door.
    let four = check_client(&t, &door, &[&repo, "--", "sh", "-c", "echo out; exit 4"]);
    assert_eq!(four.status.code(), Some(4), "{four:?}");
    assert_eq!(text(&four.stdout), "out\n");
    assert_eq!(
        text(&four.stderr),
        "check: on this host (no_pc_in_policy)\n"
    );
    // A command that does not start: 127, and its row's exit is null.
    let none = check_client(&t, &door, &[&repo, "--", "/nonexistent/program"]);
    assert_eq!(none.status.code(), Some(127), "{none:?}");
    // Refused by its dir: the command runs in the other worktree, as `door_refused`.
    let refused_dir = check_client(&t, &door, &[&other, "--", "true"]);
    assert_eq!(refused_dir.status.code(), Some(0), "{refused_dir:?}");
    assert_eq!(
        text(&refused_dir.stderr),
        "check: on this host (door_refused)\n"
    );
    // A report of the test's own: the door takes the call it gave once, and no other.
    let (_, _, closing) = ask(&door, &check_request(&repo, &["sh", "-c", "exit 9"]));
    let (_, call) = split(closing);
    let call = call.unwrap();
    let report = json!({"door": 1, "verb": "checked", "call": call, "exit": 9,
        "seconds": 2.5, "lock_wait_seconds": 0.125});
    assert_eq!(ask(&door, &report).2, Some(json!({"exit": 0})));
    assert_eq!(
        ask(&door, &report).2,
        refused("not_admitted", "call"),
        "a call is reported once"
    );
    let mut unknown = report.clone();
    unknown["call"] = json!("0123456789abcdef0123456789abcdef");
    assert_eq!(ask(&door, &unknown).2, refused("not_admitted", "call"));
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let rows = f.lines("checks.jsonl");
    assert_eq!(rows.len(), 4, "{rows:?}");
    let run = json!(f.s("x.md.run.json"));
    for row in &rows {
        let keys: Vec<&str> = row
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let mut keys = keys;
        keys.sort_unstable();
        assert_eq!(keys, REPORTED_KEYS, "{row}");
        assert_eq!(row["failed_tests"], Value::Null, "{row}");
        // A command that did not start ran on no host.
        let host = if row["exit"].is_null() {
            "not_run"
        } else {
            "local"
        };
        assert_eq!(
            (&row["host"], &row["reported_by"], &row["run"]),
            (&json!(host), &json!("stage"), &run)
        );
        for k in REPORTED_KEYS.iter().filter(|k| k.starts_with("pc_")) {
            assert_eq!(row[*k], Value::Null, "{k}");
        }
        let seconds = row["seconds"].as_f64().unwrap();
        assert!(seconds >= 0.0, "{row}");
        let (start, end) = (epoch_of(&row["start"]), epoch_of(&row["end"]));
        assert!(
            start <= end && end - start <= seconds.ceil() as i64 + 1,
            "{row}"
        );
    }
    let own = |row: &Value| {
        (
            row["dir"].clone(),
            row["head"].clone(),
            row["repository"].clone(),
        )
    };
    let mine = (json!(repo), json!(head), json!("example/repo"));
    assert_eq!(own(&rows[0]), mine);
    assert_eq!(
        (&rows[0]["reason"], &rows[0]["exit"], &rows[0]["command"]),
        (
            &json!("no_pc_in_policy"),
            &json!(4),
            &json!(["sh", "-c", "echo out; exit 4"])
        )
    );
    // The lock file exists: a wrapped command's wait for it is measured in `ap check`.
    let wait = rows[0]["lock_wait_seconds"].as_f64().unwrap();
    assert!((0.0..30.0).contains(&wait), "{wait}");
    assert_eq!(
        (&rows[1]["exit"], &rows[1]["command"]),
        (&Value::Null, &json!(["/nonexistent/program"]))
    );
    // A call refused by its dir: the request's dir as text, never opened, and no head or repository.
    assert_eq!(own(&rows[2]), (json!(other), Value::Null, Value::Null));
    assert_eq!(
        (&rows[2]["reason"], &rows[2]["exit"]),
        (&json!("door_refused"), &json!(0))
    );
    // The client sent the head it read; the test's own report sent none.
    assert_eq!(rows[0]["head_reported"], json!(head));
    // A call refused by its dir: the head of the other worktree, which the door never read.
    assert_ne!(rows[2]["head_reported"], json!(head));
    assert!(rows[2]["head_reported"].is_string(), "{}", rows[2]);
    assert_eq!(rows[3]["head_reported"], Value::Null);
    // The test's own report: its numbers, the door's record of the call, the head the door read.
    assert_eq!(own(&rows[3]), mine);
    assert_eq!(
        (
            &rows[3]["exit"],
            &rows[3]["seconds"],
            &rows[3]["lock_wait_seconds"],
            &rows[3]["command"]
        ),
        (
            &json!(9),
            &json!(2.5),
            &json!(0.125),
            &json!(["sh", "-c", "exit 9"])
        )
    );
    // Every line of the record: `check`, then `checked` for each call run here.
    let lines = f.lines("door.jsonl");
    for l in &lines {
        eight(l);
    }
    let seen: Vec<(&Value, &Value, &Value, &Value)> = lines
        .iter()
        .map(|l| (&l["verb"], &l["name"], &l["exit"], &l["reason"]))
        .collect();
    let (check, checked) = (json!("check"), json!("checked"));
    let (sh, prog, tru) = (json!("sh"), json!("/nonexistent/program"), json!("true"));
    let (null, zero) = (Value::Null, json!(0));
    let (here, gone) = (json!("no_pc_in_policy"), json!("not_admitted"));
    assert_eq!(
        seen,
        [
            (&check, &sh, &null, &here),
            (&checked, &sh, &zero, &null),
            (&check, &prog, &null, &here),
            (&checked, &prog, &zero, &null),
            (&check, &tru, &null, &gone),
            (&checked, &tru, &zero, &null),
            (&check, &sh, &null, &here),
            (&checked, &sh, &zero, &null),
            (&checked, &null, &null, &gone),
            (&checked, &null, &null, &gone),
        ]
    );
    assert!(!f.t.join("client-checks.jsonl").exists());
}

/// The PC's readings of a row, in the order of R15: CPUs, load, the Linux, Windows and available
/// memory, and the lowest Linux memory of R11.
fn readings(row: &Value) -> [&Value; 6] {
    [
        &row["pc_cpus"],
        &row["pc_load"],
        &row["pc_wsl_available_mb"],
        &row["pc_windows_available_mb"],
        &row["pc_available_mb"],
        &row["pc_min_wsl_available_mb"],
    ]
}
/// What the fake PC's probe reads: 4 CPUs, load 0.10, 16,384 MB of Linux and no Windows reading.
fn fake_readings() -> [Value; 6] {
    [
        json!(4),
        json!(0.1),
        json!(16384),
        Value::Null,
        json!(16384),
        Value::Null,
    ]
}

/// The line of a call under `AP_DOOR` that neither the PC nor this host ran (`specs/ap/check.md` R47).
fn not_run(reason: &str) -> String {
    format!(
        "check: not run ({reason}); no check host took it: say in your answer that this check did not run\n"
    )
}

// spec: specs/ap/check.md#R47
// spec: specs/ap/check.md#R15
// spec: specs/ap/door.md#R3
// spec: specs/ap/door.md#R4
#[test]
fn r15_a_stage_report_of_a_call_the_pc_did_not_take_keeps_the_probe_readings() {
    if on_pc() {
        return;
    }
    // busy_load 0.75 and no min_available_mb: the floor is 2,048 MB.
    let f = Fake::new().with_policy();
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let meminfo = "MemTotal: 32000000 kB\nMemAvailable:   16777216 kB\n";
    let r = f.request("implementer");
    let running = f.start(r, true);
    // High instantaneous load still routes to the PC slot queue when memory is sufficient.
    fs::write(t.join("pc/loadavg"), "9.00 9.00 9.00 1/100 1\n").unwrap();
    let busy = check_client(&t, &door, &[&repo, "--", "true"]);
    assert_eq!(busy.status.code(), Some(0), "{busy:?}");
    assert!(
        text(&busy.stderr).starts_with("check: on pc ("),
        "{}",
        text(&busy.stderr)
    );
    fs::write(t.join("pc/loadavg"), "0.10 0.10 0.10 1/100 1\n").unwrap();
    // Low memory: 1,024 MB of Linux, under the floor.
    fs::write(
        t.join("pc/meminfo"),
        "MemTotal: 32000000 kB\nMemAvailable:   1048576 kB\n",
    )
    .unwrap();
    let low = check_client(&t, &door, &[&repo, "--", "true"]);
    assert_eq!(low.status.code(), Some(75), "{low:?}");
    assert_eq!(text(&low.stderr), not_run("pc_memory_low"));
    fs::write(t.join("pc/meminfo"), meminfo).unwrap();
    // Lost: the probe answered and the PC took the call, whose status never came back.
    write(&t.join("pc/lose"), "", 0o644);
    let lost = check_client(&t, &door, &[&repo, "--", "true"]);
    assert_eq!(lost.status.code(), Some(75), "{lost:?}");
    let err = text(&lost.stderr);
    assert!(err.starts_with("check: on pc ("), "{err}");
    assert!(err.ends_with(&not_run("pc_lost")), "{err}");
    fs::remove_file(t.join("pc/lose")).unwrap();
    // Down: no probe answered.
    write(&t.join("pc/down"), "", 0o644);
    let down = check_client(&t, &door, &[&repo, "--", "true"]);
    assert_eq!(down.status.code(), Some(75), "{down:?}");
    assert_eq!(text(&down.stderr), not_run("pc_unreachable"));
    fs::remove_file(t.join("pc/down")).unwrap();
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let all_rows = f.lines("checks.jsonl");
    assert_eq!(all_rows.len(), 4, "{all_rows:?}");
    assert_eq!(
        (
            &all_rows[0]["host"],
            &all_rows[0]["reason"],
            &all_rows[0]["pc_load"]
        ),
        (&json!("pc"), &Value::Null, &json!(9.0)),
        "{}",
        all_rows[0]
    );
    let rows = &all_rows[1..];
    assert_eq!(rows.len(), 3, "{rows:?}");
    for row in rows {
        let mut keys: Vec<&str> = row
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, REPORTED_KEYS, "{row}");
        assert_eq!(
            (
                &row["host"],
                &row["reported_by"],
                &row["command"],
                &row["exit"]
            ),
            (
                &json!("not_run"),
                &json!("stage"),
                &json!(["true"]),
                &Value::Null
            ),
            "{row}"
        );
        // The command did not start: no exit above, and no wait is measured.
        assert_eq!(row["lock_wait_seconds"], Value::Null, "{row}");
    }
    let reasons: Vec<&Value> = rows.iter().map(|r| &r["reason"]).collect();
    assert_eq!(
        reasons,
        [
            &json!("pc_memory_low"),
            &json!("pc_lost"),
            &json!("pc_unreachable")
        ]
    );
    // Low and lost keep what the probe read; unreachable, whose probe never answered, none.
    let expected: [[Value; 6]; 3] = [
        [
            json!(4),
            json!(0.1),
            json!(1024),
            Value::Null,
            json!(1024),
            Value::Null,
        ],
        fake_readings(),
        std::array::from_fn(|_| Value::Null),
    ];
    for (row, want) in rows.iter().zip(&expected) {
        assert_eq!(readings(row), want.each_ref(), "{row}");
    }
    assert!(!f.t.join("client-checks.jsonl").exists());
}

/// The stage's script of the head test: a commit in its worktree after the launch, then `ap check`
/// of it through the door; its notes go to `@D@`, its worktree is `@R@`.
const COMMIT_THEN_CHECK: &str = r#"export AP_POLICY_FILE=@D@/policy.json HOST_CARGO_LOCK=@D@/build.lock
cd @R@ || exit 1
git -c user.name=t -c user.email=t@e commit -q --allow-empty -m two || exit 1
git rev-parse HEAD > @D@/new-head
ap check @R@ -- sh -c true
echo $? > @D@/check.rc
"#;

// spec: specs/ap/door.md#R3
// spec: specs/ap/check.md#R15
// spec: specs/ap/check.md#R20
#[test]
fn r3_r15_a_row_names_the_head_the_stage_reported_after_a_commit_in_the_stage() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    f.policy_with_pc(false);
    let repo = f.s("repo");
    let before = text(
        &Command::new("git")
            .args(["-C", &repo, "rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_owned();
    f.then(
        &COMMIT_THEN_CHECK
            .replace("@D@", f.t.to_str().unwrap())
            .replace("@R@", &repo),
    );
    let r = f.request("implementer");
    let (f, result) = f.run(r);
    let (v, status) = result.unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    assert_eq!(f.text("check.rc").trim(), "0", "{}", f.text("bin/then.err"));
    let made = f.text("new-head").trim().to_owned();
    assert_eq!(made.len(), 40, "{made}");
    assert_ne!(made, before);
    let rows = f.lines("checks.jsonl");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(
        (&row["host"], &row["reported_by"], &row["run"]),
        (
            &json!("local"),
            &json!("stage"),
            &json!(f.s("x.md.run.json"))
        )
    );
    assert_eq!(row["head_reported"], json!(made), "{row}");
    assert_eq!(row["command"], json!(["sh", "-c", "true"]));
    assert!(!f.t.join("client-checks.jsonl").exists());
}

/// The host's hook of the tests: it notes its working directory and its environment, and refuses
/// a staged word, its first line of errors for the stage and a second one that must not reach it.
const HOST_HOOK: &str = r#"#!/bin/sh
d=@D@
n=$(( $(cat "$d/hook.count" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$d/hook.count"
pwd > "$d/hook.pwd.$n"
env | sort > "$d/hook.env.$n"
if git diff --cached | grep -q PLANTED; then
  echo 'fake_refused: a planted word is staged' >&2
  echo 'PLANTED second' >&2
  exit 1
fi
exit 0
"#;
/// The stage's commits of the first hook test; its notes go to `@D@`, its scratch directory is `@S@`.
const COMMITS: &str = r#"S=@S@
cp "$S/hooks/pre-commit" @D@/hookscript
stat -c %a "$S/hooks/pre-commit" > @D@/mode.file
stat -c %a "$S/hooks" > @D@/mode.dir
echo PLANTED > new1.txt; git add new1.txt; git commit -q -m plant-new; echo $? > @D@/rc.1
git reset -q
echo clean > clean.txt; git add clean.txt; git commit -q -m clean-file; echo $? > @D@/rc.2
echo PLANTED >> a.txt; git commit -q -a -m plant-all; echo $? > @D@/rc.3
git reset -q --hard
echo PLANTED >> a.txt; git commit -q -m plant-path a.txt; echo $? > @D@/rc.4
git log --format=%s > @D@/log
exit 0
"#;
fn hook_request(dir: &str, index: &str) -> Value {
    json!({"door": 1, "verb": "hook", "dir": dir, "index": index})
}
/// The hook's line of the record of `lines`: its members and the reasons.
fn hook_lines(lines: &[Value]) -> Vec<(Value, Value)> {
    lines
        .iter()
        .map(|l| {
            eight(l);
            assert_eq!(l["verb"], json!("hook"), "{l}");
            assert_eq!(l["name"], json!("pre-commit"), "{l}");
            (l["exit"].clone(), l["reason"].clone())
        })
        .collect()
}

// spec: specs/ap/door.md#R9
// spec: specs/ap/door.md#R10
// spec: specs/ap/run-limits.md#R4
// spec: specs/ap/run-limits.md#R16
#[test]
fn r9_a_commit_in_the_stage_asks_the_door_and_the_host_hook_refuses_a_planted_word() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    let body = HOST_HOOK.replace("@D@", f.t.to_str().unwrap());
    let mut f = f.with_hook(&body, 0o755);
    f.env.push(("GIT_DIR".into(), f.s("no-such-git-dir")));
    f.worktree();
    let scratch = f.s("scratch");
    f.then(
        &COMMITS
            .replace("@D@", f.t.to_str().unwrap())
            .replace("@S@", &scratch),
    );
    let mut r = f.request("implementer");
    in_cwd(&mut r, &f.s("wt"));
    let (f, result) = f.run(r);
    let (v, status) = result.unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    let note = |rel: &str| f.text(rel).trim().to_owned();
    // (2) is committed and (1), (3), (4) are not.
    assert_eq!(
        [note("rc.1"), note("rc.2"), note("rc.3"), note("rc.4")],
        ["1", "0", "1", "1"].map(str::to_owned)
    );
    let log = f.text("log");
    assert!(log.lines().any(|l| l == "clean-file"), "{log}");
    for refused in ["plant-new", "plant-all", "plant-path"] {
        assert!(!log.lines().any(|l| l == refused), "{log}");
    }
    // The stage hears the hook's first line and nothing of the rest.
    let err = f.text("bin/then.err");
    assert_eq!(
        err.matches("fake_refused: a planted word is staged")
            .count(),
        3,
        "{err}"
    );
    assert!(!err.contains("PLANTED") && !err.contains("second"), "{err}");
    assert!(!f.text("bin/then.out").contains("PLANTED"));
    // The hook ran in the resolved worktree, on the index Git was committing, with the door's
    // environment of R9.
    let a = f.s("repo/.git/worktrees/wt");
    let wt = f.s("wt");
    for n in 1..=4 {
        assert_eq!(note(&format!("hook.pwd.{n}")), wt, "{n}");
        let env = f.text(&format!("hook.env.{n}"));
        let index = env
            .lines()
            .find_map(|l| l.strip_prefix("GIT_INDEX_FILE="))
            .unwrap();
        match n {
            1 | 2 => assert_eq!(index, format!("{a}/index")),
            3 => assert_eq!(index, format!("{a}/index.lock")),
            _ => {
                let name = index.strip_prefix(&format!("{a}/next-index-")).unwrap();
                let digits = name.strip_suffix(".lock").unwrap();
                assert!(!digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()));
            }
        }
        let git: BTreeSet<&str> = env.lines().filter(|l| l.starts_with("GIT_")).collect();
        let want: BTreeSet<String> = [
            format!("GIT_INDEX_FILE={index}"),
            "GIT_CONFIG_COUNT=2".into(),
            "GIT_CONFIG_KEY_0=core.hooksPath".into(),
            "GIT_CONFIG_VALUE_0=/dev/null".into(),
            "GIT_CONFIG_KEY_1=core.fsmonitor".into(),
            "GIT_CONFIG_VALUE_1=false".into(),
        ]
        .into();
        let want: BTreeSet<&str> = want.iter().map(String::as_str).collect();
        assert_eq!(git, want, "{n}");
        assert!(!env.lines().any(|l| l.starts_with("AP_DOOR=")), "{n}");
    }
    // R4's script, with its modes.
    assert_eq!(f.text("hookscript"), "#!/bin/sh\nexec ap hook pre-commit\n");
    assert_eq!(note("mode.file"), "755");
    assert_eq!(note("mode.dir"), "700");
    // R16 (k): one bind, after `/usr`'s, and the record's last entry of the view.
    let launch = &f.launches[0];
    let hook = format!("{scratch}/hooks/pre-commit");
    let host = f.s("hosthooks/pre-commit");
    let bind = ["--ro-bind", &hook, &host].map(str::to_owned);
    let places: Vec<usize> = launch
        .windows(3)
        .enumerate()
        .filter(|(_, w)| *w == bind)
        .map(|(i, _)| i)
        .collect();
    let usr = ["--ro-bind", "/usr", "/usr"].map(str::to_owned);
    let usr = launch.windows(3).position(|w| w == usr).unwrap();
    assert_eq!(places.len(), 1, "{launch:?}");
    assert!(usr < places[0], "{launch:?}");
    assert_eq!(
        v["limits"]["view"].as_array().unwrap().last(),
        Some(&json!(hook))
    );
    // One line of the record per commit, without a word of the hook's.
    let lines = f.lines("door.jsonl");
    assert_eq!(lines.len(), 4);
    assert_eq!(
        hook_lines(&lines),
        [json!(1), json!(0), json!(1), json!(1)].map(|e| (e, Value::Null))
    );
    assert!(lines.iter().all(|l| l["role"] == json!("implementer")));
    let record = f.text("door.jsonl");
    assert!(!record.contains("PLANTED") && !record.contains("fake_refused"));
}

/// The request moved to `cwd`; an author writes it (`specs/ap/run-limits.md` R23), so `limits.write`
/// is that directory alone.
fn in_cwd(r: &mut Value, cwd: &str) {
    r["cwd"] = json!(cwd);
    if matches!(r["role"].as_str(), Some("implementer" | "fixer")) {
        r["limits"]["write"] = json!([cwd]);
    }
}

/// Runs a stage of `role` in `cwd`, held, asks its door each of `requests` and returns the port
/// and the closing message of each; the stage's own end is 0.
fn hook_asks(f: Fake, role: &str, cwd: &str, requests: &[Value]) -> (Fake, Vec<Option<Value>>) {
    let mut r = f.request(role);
    in_cwd(&mut r, cwd);
    let door = f.door();
    let running = f.start(r, true);
    let closings = requests.iter().map(|q| ask(&door, q).2).collect();
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    (f, closings)
}

// spec: specs/ap/run-limits.md#R4
// spec: specs/ap/run-limits.md#R16
#[test]
fn r4_r16_no_hook_script_and_no_bind_without_the_host_hook_or_for_another_role() {
    if on_pc() {
        return;
    }
    // (port without a hooks directory, one whose directory holds no pre-commit, one whose
    // pre-commit is a directory, a role that is neither implementer nor fixer), and a fixer, which
    // gets the script as an implementer does.
    let cases: [(&str, &str); 5] = [
        ("none", "implementer"),
        ("empty", "implementer"),
        ("directory", "implementer"),
        ("hook", "reviewer"),
        ("hook", "fixer"),
    ];
    for (hooks, role) in cases {
        let mut f = Fake::new();
        match hooks {
            "empty" => {
                fs::create_dir_all(f.t.join("hosthooks")).unwrap();
                f.hooks = Some(f.t.join("hosthooks"));
            }
            "directory" => {
                fs::create_dir_all(f.t.join("hosthooks/pre-commit")).unwrap();
                f.hooks = Some(f.t.join("hosthooks"));
            }
            "hook" => f = f.with_hook("#!/bin/sh\nexit 0\n", 0o755),
            _ => {}
        }
        let t = f.t.to_str().unwrap().to_owned();
        f.then(&format!(
            "ls -A {s} > {t}/scratch.ls; ls -A {s}/hooks > {t}/hooks.ls 2>/dev/null; exit 0\n",
            s = f.s("scratch")
        ));
        let r = f.request(role);
        let (f, result) = f.run(r);
        let (v, status) = result.unwrap();
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{hooks} {role}");
        let launch = &f.launches[0];
        let view = v["limits"]["view"].as_array().unwrap();
        let scripted = role == "fixer";
        let scratch = f.text("scratch.ls");
        let what = format!("{hooks} {role}: {launch:?}");
        if scripted {
            assert_eq!(scratch, "fixtures\nhooks\ntarget\ntmp\n", "{what}");
            assert_eq!(f.text("hooks.ls"), "pre-commit\n", "{what}");
            assert!(
                launch.iter().any(|a| a.ends_with("/hooks/pre-commit")),
                "{what}"
            );
            assert!(
                view.iter()
                    .any(|e| e.as_str().is_some_and(|e| e.ends_with("/hooks/pre-commit")))
            );
        } else {
            assert_eq!(scratch, "fixtures\ntarget\ntmp\n", "{what}");
            assert!(!launch.iter().any(|a| a.contains("hooks")), "{what}");
            assert!(
                !view.iter().any(|e| e.as_str().unwrap().contains("hooks")),
                "{what}"
            );
        }
    }
}
// spec: specs/ap/door.md#R2
// spec: specs/ap/door.md#R6
// spec: specs/ap/door.md#R9
#[test]
fn r9_hook_is_admitted_in_its_order_and_each_refusal_starts_nothing() {
    if on_pc() {
        return;
    }
    let fresh = || {
        let f = Fake::new();
        let body = HOST_HOOK.replace("@D@", f.t.to_str().unwrap());
        let f = f.with_hook(&body, 0o755);
        f.worktree();
        f
    };
    // The forms, then the stage's own directory.
    let f = fresh();
    let (wt, repo) = (f.s("wt"), f.s("repo"));
    let digits = "1".repeat(21);
    let mut asks: Vec<(Value, &str, &str)> = vec![];
    let mut index = |v: Value| {
        asks.push((
            json!({"door": 1, "verb": "hook", "dir": wt, "index": v}),
            "invalid_request",
            "index",
        ));
    };
    for bad in [
        json!(7),
        json!("../index"),
        json!("/x/index"),
        json!("index.lock.x"),
        json!("next-index-.lock"),
        json!("next-index-1x.lock"),
        json!(format!("next-index-{digits}.lock")),
        json!(""),
        json!("Index"),
    ] {
        index(bad);
    }
    asks.push((
        json!({"door": 1, "verb": "hook", "dir": wt}),
        "invalid_request",
        "index",
    ));
    asks.push((
        json!({"door": 1, "verb": "hook", "index": "index"}),
        "invalid_request",
        "dir",
    ));
    asks.push((
        json!({"door": 1, "verb": "hook", "dir": 3, "index": "index"}),
        "invalid_request",
        "dir",
    ));
    asks.push((
        json!({"door": 1, "verb": "hook", "dir": "a\u{0}b", "index": "index"}),
        "invalid_request",
        "dir",
    ));
    asks.push((
        json!({"door": 1, "verb": "hook", "dir": wt, "index": "index", "more": 1}),
        "invalid_request",
        "request",
    ));
    asks.push((hook_request(&repo, "index"), "not_admitted", "dir"));
    asks.push((
        hook_request(&format!("{wt}/"), "index"),
        "not_admitted",
        "dir",
    ));
    let requests: Vec<Value> = asks.iter().map(|(q, _, _)| q.clone()).collect();
    let (f, closings) = hook_asks(f, "implementer", &wt, &requests);
    for ((q, code, field), closing) in asks.iter().zip(&closings) {
        assert_eq!(closing, &refused(code, field), "{q}");
    }
    let lines = f.lines("door.jsonl");
    assert_eq!(lines.len(), asks.len());
    let reasons: Vec<(Value, Value)> = asks
        .iter()
        .map(|(_, c, _)| (Value::Null, json!(c)))
        .collect();
    assert_eq!(hook_lines(&lines), reasons);
    assert!(!f.t.join("hook.count").exists(), "the hook ran");
    // A role the door does not admit, with the hook present.
    let role = "reviewer";
    let f = fresh();
    let wt = f.s("wt");
    let (f, closings) = hook_asks(f, role, &wt, &[hook_request(&wt, "index")]);
    assert_eq!(closings, [refused("not_admitted", "role")], "{role}");
    assert!(!f.t.join("hook.count").exists(), "{role}");
    assert_eq!(
        hook_lines(&f.lines("door.jsonl")),
        [(Value::Null, json!("not_admitted"))]
    );
    // No hooks directory, none holding a pre-commit.
    for hooks in ["none", "empty"] {
        let f = Fake::new();
        let mut f = f;
        f.worktree();
        if hooks == "empty" {
            fs::create_dir_all(f.t.join("hosthooks")).unwrap();
            f.hooks = Some(f.t.join("hosthooks"));
        }
        let wt = f.s("wt");
        let (f, closings) = hook_asks(f, "implementer", &wt, &[hook_request(&wt, "index")]);
        assert_eq!(closings, [refused("not_admitted", "hook")], "{hooks}");
        assert_eq!(
            hook_lines(&f.lines("door.jsonl")),
            [(Value::Null, json!("not_admitted"))]
        );
    }
    // A cwd that is no Git worktree.
    let f = fresh();
    let plain = f.s("elsewhere");
    let (f, closings) = hook_asks(f, "implementer", &plain, &[hook_request(&plain, "index")]);
    assert_eq!(closings, [refused("not_admitted", "dir")]);
    assert!(!f.t.join("hook.count").exists());
    assert_eq!(
        hook_lines(&f.lines("door.jsonl")),
        [(Value::Null, json!("not_admitted"))]
    );
}

// spec: specs/ap/door.md#R9
#[test]
fn r9_only_the_first_line_and_the_status_come_back() {
    if on_pc() {
        return;
    }
    let flood = "#!/bin/sh\nhead -c 3145728 /dev/zero | tr '\\0' x >&2\nhead -c 1048576 /dev/zero | tr '\\0' y\nexit 3\n";
    let cases: [(&str, u32, usize, i64); 4] = [
        (flood, 0o755, 1025, 3),
        ("#!/bin/sh\nexit 0\n", 0o644, 0, 127),
        ("#!/bin/sh\nkill -TERM $$\nsleep 5\n", 0o755, 0, 143),
        (
            "#!/bin/sh\nprintf 'one\\ntwo\\n' >&2\nexit 0\n",
            0o755,
            4,
            0,
        ),
    ];
    for (body, mode, err, exit) in cases {
        let f = Fake::new().with_hook(body, mode);
        f.worktree();
        let wt = f.s("wt");
        let mut r = f.request("implementer");
        in_cwd(&mut r, &wt);
        let door = f.door();
        let running = f.start(r, true);
        let (out, errs, closing) = ask(&door, &hook_request(&wt, "index"));
        running.finish().1.unwrap();
        assert!(out.is_empty(), "{exit}");
        assert_eq!(errs.len(), err, "{exit}");
        if err == 1025 {
            assert_eq!(errs, [vec![b'x'; 1024], b"\n".to_vec()].concat());
        }
        if err == 4 {
            assert_eq!(text(&errs), "one\n");
        }
        assert_eq!(closing, Some(json!({"exit": exit})));
    }
}

// spec: specs/ap/door.md#R10
#[test]
fn r10_ap_hook_refuses_before_any_connection_and_says_no_door() {
    let f = Fake::new();
    let refusal = |out: &Output, code: &str, field: &str, status: i32| {
        assert_eq!(out.status.code(), Some(status), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        let v: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(v["error"]["code"], json!(code), "{out:?}");
        assert_eq!(v["error"]["field"], json!(field), "{out:?}");
    };
    let door = Some("/nonexistent/door");
    for args in [
        vec!["hook"],
        vec!["hook", "x"],
        vec!["hook", "pre-commit", "x"],
        vec!["hook", "pre-push"],
    ] {
        refusal(&f.ap(door, &args, b""), "usage", "args", 2);
    }
    let help = f.ap(None, &["hook", "--help"], b"");
    assert_eq!(help.status.code(), Some(0));
    assert!(text(&help.stdout).starts_with("Usage: ap hook pre-commit\n"));
    refusal(
        &f.ap(None, &["hook", "pre-commit"], b""),
        "no_door",
        "AP_DOOR",
        2,
    );
    refusal(
        &f.ap(Some(""), &["hook", "pre-commit"], b""),
        "no_door",
        "AP_DOOR",
        2,
    );
    refusal(
        &f.ap(door, &["hook", "pre-commit"], b""),
        "no_door",
        "AP_DOOR",
        3,
    );
    // A socket that closes without a closing message: the door is gone.
    let quiet = f.s("quiet.sock");
    let listener = std::os::unix::net::UnixListener::bind(&quiet).unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut b = [0u8; 256];
        let _ = s.read(&mut b);
    });
    refusal(
        &f.ap(Some(&quiet), &["hook", "pre-commit"], b""),
        "no_door",
        "AP_DOOR",
        3,
    );
    server.join().unwrap();
}

/// The host hook of the unit's objects: it reads the staged file `staged.txt` from the index Git
/// is committing, a blob only the unit's objects directory holds, and refuses when it cannot.
const OBJECTS_HOOK: &str = r#"#!/bin/sh
d=@D@
n=$(( $(cat "$d/hook.count" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$d/hook.count"
env | sort > "$d/hook.env.$n"
git cat-file -p :staged.txt > "$d/hook.read.$n" 2>/dev/null || { echo 'fake_unread: the staged blob' >&2; exit 1; }
exit 0
"#;
/// The stage's commit as an author's view makes it (`specs/ap/door.md` R9): its objects in
/// the unit's own directory `@U@`, the clone's objects `@O@` its alternate.
const UNIT_COMMIT: &str = r#"export GIT_OBJECT_DIRECTORY=@U@ GIT_ALTERNATE_OBJECT_DIRECTORIES=@O@
echo unit-only > staged.txt; git add staged.txt; git commit -q -m staged; echo $? > @D@/rc.1
exit 0
"#;
impl Fake {
    /// The unit's objects directory `<t>/uobj` with the run's alternates naming `<t>/base`, and an
    /// implementer's request in the worktree whose `limits` name them.
    fn unit_objects(&self) -> Value {
        fs::create_dir_all(self.t.join("uobj/info")).unwrap();
        fs::create_dir_all(self.t.join("base")).unwrap();
        write(
            &self.t.join("uobj/info/alternates"),
            &format!("{}\n", self.s("base")),
            0o600,
        );
        let g = self.s("repo/.git/objects");
        let mut r = self.request("implementer");
        in_cwd(&mut r, &self.s("wt"));
        r["limits"]["over"] = json!([[self.s("uobj"), g]]);
        r["limits"]["read_only"] = json!([
            [g, self.s("base")],
            [self.s("uobj/info"), format!("{g}/info")]
        ]);
        r
    }
}

// spec: specs/ap/door.md#R9
#[test]
fn hook_reads_unit_objects() {
    if on_pc() {
        return;
    }
    let f = Fake::new();
    let body = OBJECTS_HOOK.replace("@D@", f.t.to_str().unwrap());
    let f = f.with_hook(&body, 0o755);
    f.worktree();
    f.then(
        &UNIT_COMMIT
            .replace("@D@", f.t.to_str().unwrap())
            .replace("@U@", &f.s("uobj"))
            .replace("@O@", &f.s("repo/.git/objects")),
    );
    let r = f.unit_objects();
    let (f, result) = f.run(r);
    let (v, status) = result.unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    // The hook read the blob the stage staged in its own objects, through the variable the door
    // gave it; the commit passed.
    assert_eq!(f.text("rc.1").trim(), "0", "{}", f.text("bin/then.err"));
    assert_eq!(f.text("hook.read.1"), "unit-only\n");
    let env = f.text("hook.env.1");
    let alternate = format!("GIT_ALTERNATE_OBJECT_DIRECTORIES={}", f.s("uobj"));
    assert!(env.lines().any(|l| l == alternate), "{env}");
    assert!(
        !env.lines().any(|l| l.starts_with("GIT_OBJECT_DIRECTORY=")),
        "{env}"
    );
    // The record keeps the pairs as the request gave them.
    let g = f.s("repo/.git/objects");
    assert_eq!(
        v["limits"]["read_only"],
        json!([[g, f.s("base")], [f.s("uobj/info"), format!("{g}/info")]])
    );
    assert_eq!(
        hook_lines(&f.lines("door.jsonl")),
        [(json!(0), Value::Null)]
    );
    // While the unit's objects directory holds alternates of other bytes, `info/http-alternates`,
    // a link or an entry of another kind, the door refuses the hook and runs nothing.
    /// A name and what it does to the unit's objects directory.
    type Tamper = (&'static str, fn(&Path));
    let tampers: [Tamper; 4] = [
        ("alternates", |u| {
            write(&u.join("info/alternates"), "/elsewhere\n", 0o600)
        }),
        ("http-alternates", |u| {
            write(
                &u.join("info/http-alternates"),
                "https://example.invalid/\n",
                0o600,
            )
        }),
        ("link", |u| {
            std::os::unix::fs::symlink("/etc", u.join("ab")).unwrap()
        }),
        ("fifo", |u| {
            let made = forks::forking(|| Command::new("mkfifo").arg(u.join("fifo")).status());
            assert!(made.unwrap().success());
        }),
    ];
    for (name, tamper) in tampers {
        let f = Fake::new();
        let body = OBJECTS_HOOK.replace("@D@", f.t.to_str().unwrap());
        let f = f.with_hook(&body, 0o755);
        f.worktree();
        let mut r = f.unit_objects();
        in_cwd(&mut r, &f.s("wt"));
        let (door, wt, u) = (f.door(), f.s("wt"), f.t.join("uobj"));
        let running = f.start(r, true);
        tamper(&u);
        let refused_now = ask(&door, &hook_request(&wt, "index")).2;
        let (f, result) = running.finish();
        assert_eq!(result.unwrap().1, 0, "{name}");
        assert_eq!(refused_now, refused("not_admitted", "objects"), "{name}");
        assert!(!f.t.join("hook.count").exists(), "{name}");
        assert_eq!(
            hook_lines(&f.lines("door.jsonl")),
            [(Value::Null, json!("not_admitted"))],
            "{name}"
        );
    }
}

/// The files under `dir`, every level, sorted.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = vec![];
    let mut todo = vec![dir.to_path_buf()];
    while let Some(at) = todo.pop() {
        for entry in fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            match path.symlink_metadata().unwrap().is_dir() {
                true => todo.push(path),
                false => found.push(path),
            }
        }
    }
    found.sort();
    found
}

// spec: specs/ap/door.md#R4
#[test]
fn r4_an_author_stage_check_reads_its_own_head_and_objects() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    f.worktree();
    let mut r = f.unit_objects();
    fs::create_dir_all(f.t.join("heads")).unwrap();
    let heads = json!([f.s("heads"), f.s("repo/.git/refs/heads")]);
    r["limits"]["over"].as_array_mut().unwrap().push(heads);
    let (door, wt, t) = (f.door(), f.s("wt"), f.t.clone());
    // Clean when it starts: `worktree_dirty` does not refuse it.
    let running = f.start(r, true);
    // The stage's commit as an author's view makes it: its objects only in the unit's own
    // directory, its id only in the stage's ref file; the clone's `refs/heads/stage` stays the base.
    in_repo(
        &t,
        &format!(
            "cd ../wt && export GIT_OBJECT_DIRECTORY={u} GIT_ALTERNATE_OBJECT_DIRECTORIES={o} \
             && mkdir engine && echo x > engine/x && git add engine/x && tree=$(git write-tree) \
             && id=$(git commit-tree -p \"$(git rev-parse HEAD)\" -m stage \"$tree\") \
             && printf '%s\\n' \"$id\" > {heads}/stage",
            u = f_s(&t, "uobj"),
            o = f_s(&t, "repo/.git/objects"),
            heads = f_s(&t, "heads"),
        ),
    );
    let id = fs::read_to_string(t.join("heads/stage")).unwrap();
    let id = id.trim().to_owned();
    let base = fs::read_to_string(t.join("repo/.git/refs/heads/stage")).unwrap();
    assert_ne!(base.trim(), id);
    let objects = files_under(&t.join("repo/.git/objects"));
    let asked = |command: &[&str]| {
        let mut q = check_request(&wt, command);
        q["head"] = json!(id);
        ask(&door, &q).2
    };
    // The stage's HEAD names its branch, whose ref file is the stage's own.
    assert_eq!(asked(&["sh", "-c", "exit 0"]), Some(json!({"exit": 0})));
    // A raw id in `<A>/HEAD`, a commit only the unit's objects hold, is no `not_a_worktree`.
    fs::write(t.join("repo/.git/worktrees/wt/HEAD"), format!("{id}\n")).unwrap();
    assert_eq!(asked(&["sh", "-c", "exit 4"]), Some(json!({"exit": 4})));
    // A PC lost: no row, and the door's own Git directory is removed on this path too.
    fs::write(t.join("pc/lose"), "").unwrap();
    let lost = split(asked(&["sh", "-c", "exit 0"])).0;
    assert_eq!(lost, Some(json!({"here": "pc_lost"})));
    fs::remove_file(t.join("pc/lose")).unwrap();
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let rows = f.lines("checks.jsonl");
    assert_eq!(rows.len(), 2, "{rows:?}");
    for row in &rows {
        assert_eq!(row["host"], json!("pc"), "{row}");
        assert_eq!(row["head"], json!(id), "{row}");
        assert_eq!(row["head_reported"], json!(id), "{row}");
    }
    for log in ["checks.jsonl", "door.jsonl"] {
        assert!(!f.text(log).contains("not_a_worktree"), "{}", f.text(log));
    }
    // The PC's tree is at the stage's commit: the payload's head is its id.
    let payload = forks::forking(|| {
        Command::new("tar")
            .args(["-xOf", &f.s("pc/payload.tar"), "head"])
            .output()
            .unwrap()
    });
    assert_eq!(text(&payload.stdout).trim(), id);
    // The clone's shared object store took no object: it still lacks the stage's commit.
    let found = forks::forking(|| {
        Command::new("git")
            .args(["-C", &f.s("repo"), "cat-file", "-e", &id])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", f.t.join("gitconfig"))
            .stderr(Stdio::null())
            .status()
            .unwrap()
    });
    assert!(!found.success());
    assert_eq!(files_under(&f.t.join("repo/.git/objects")), objects);
    let left: Vec<String> = fs::read_dir(f.t.join("tmp"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("ap-door-git."))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}
/// `<t>/<rel>` as text.
fn f_s(t: &Path, rel: &str) -> String {
    t.join(rel).to_str().unwrap().to_owned()
}

/// A script of `git` in the stage's worktree `<t>/repo`, with the test's Git configuration.
fn in_repo(t: &Path, script: &str) {
    let done = forks::forking(|| {
        Command::new("bash")
            .args(["-c", &format!("set -e; {script}")])
            .current_dir(t.join("repo"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", t.join("gitconfig"))
            .output()
            .unwrap()
    });
    assert!(done.status.success(), "{script}: {done:?}");
}
/// `ci/skips.json` with a `vps` row covering `crates/ap/src/door.rs`, a `vps-root` row covering
/// `crates/ap/src/run.rs` and a `ci` row covering `crates/ap/src/status.rs`, committed, and
/// `refs/remotes/origin/main` at that commit (`specs/ap/check.md` R27).
fn skip_rows_at_base(f: &Fake) {
    let row = |id: &str, covers: &str, runs_on: &str| json!({"id": id, "file": DOOR_RS, "covers": [covers], "runs_on": runs_on, "how": "true"});
    let table = json!({"rows": [
        row("here", "crates/ap/src/door.rs", "vps"),
        row("root", "crates/ap/src/run.rs", "vps-root"),
        row("runner", "crates/ap/src/status.rs", "ci"),
    ]});
    write(&f.t.join("repo/ci/skips.json"), &table.to_string(), 0o644);
    in_repo(
        &f.t,
        "git add -A && git -c user.name=t -c user.email=t@e commit -q -m skips \
         && git update-ref refs/remotes/origin/main HEAD",
    );
}
/// A commit in the stage's worktree that changes `paths`.
fn commit_changes(f: &Fake, paths: &[&str]) {
    for p in paths {
        write(&f.t.join("repo").join(p), "changed\n", 0o644);
    }
    in_repo(
        &f.t,
        "git add -A && git -c user.name=t -c user.email=t@e commit -q -m change",
    );
}
fn pings(t: &Path) -> usize {
    fs::read_to_string(t.join("pc/calls"))
        .unwrap_or_default()
        .lines()
        .filter(|l| *l == "ping")
        .count()
}

/// A command the door admits to a stage that the placement still reads as a whole check
/// (`check::whole`: `./check test`) and that `specs/ap/door.md` R15 does not (`--shard`): the
/// stand-in of a whole check in the tests of the placement, which no whole-suite command reaches.
const PLACED: &[&str] = &["./check", "test", "--shard", "one"];
/// The worktree's check that the PC runs green: where it ran, exit 0.
const GREEN: &str = "#!/bin/sh\necho \"check ran in $PWD\"\nexit 0\n";
const DOOR_RS: &str = "crates/ap/src/door.rs";
/// The text of `ci/skips.json` with one row per `(id, covers, runs_on, how)`.
fn skips_text(rows: &[(&str, &str, &str, &str)]) -> String {
    let rows: Vec<Value> = (rows.iter())
        .map(|(id, covers, runs_on, how)| json!({"id": id, "file": DOOR_RS, "covers": [covers], "runs_on": runs_on, "how": how}))
        .collect();
    json!({ "rows": rows }).to_string()
}
/// `rows` as the worktree's `ci/skips.json`, committed with the rest of the worktree, and
/// `refs/remotes/origin/main` at that commit (`specs/ap/check.md` R27).
fn base_with(t: &Path, rows: &[(&str, &str, &str, &str)]) {
    write(&t.join("repo/ci/skips.json"), &skips_text(rows), 0o644);
    in_repo(
        t,
        "git add -A && git -c user.name=t -c user.email=t@e commit -q -m skips \
         && git update-ref refs/remotes/origin/main HEAD",
    );
}
/// The entries of an owed closing without their calls, after checking its form: exactly `exit` 0
/// and `owed`, each call 32 lower-case hexadecimal digits and distinct.
fn owed_entries(closing: &Value) -> Vec<Value> {
    let o = closing.as_object().unwrap();
    assert_eq!(o.len(), 2, "{closing}");
    assert_eq!(o["exit"], json!(0), "{closing}");
    let mut calls = BTreeSet::new();
    (o["owed"].as_array().unwrap().iter())
        .map(|e| {
            let mut e = e.clone();
            let call = e.as_object_mut().unwrap().remove("call").unwrap();
            let call = call.as_str().unwrap().to_owned();
            assert!(
                call.len() == 32 && call.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "{call}"
            );
            assert!(calls.insert(call), "{closing}");
            e
        })
        .collect()
}
fn rows_of(t: &Path) -> Vec<Value> {
    fs::read_to_string(t.join("checks.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

// spec: specs/ap/check.md#R27
// spec: specs/ap/door.md#R2
// spec: specs/ap/door.md#R4
#[test]
fn r27_a_green_pc_check_that_meets_a_vps_row_closes_with_its_owed_hows() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    write(&f.t.join("repo/check"), GREEN, 0o755);
    let mut rows = vec![
        ("a", DOOR_RS, "vps", "echo ab"),
        ("b", DOOR_RS, "vps", "echo ab"),
        ("c", DOOR_RS, "vps", "echo c"),
        ("root", DOOR_RS, "vps-root", "echo root"),
        ("runner", DOOR_RS, "ci", "echo runner"),
        ("far", "crates/ap/src/far.rs", "vps", "echo far"),
    ];
    base_with(&f.t, &rows);
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    let owed = |words: &[&str]| {
        let before = rows_of(&t).len();
        let (_, err, closing) = ask(&door, &check_request(&repo, words));
        assert!(text(&err).starts_with("check: on pc ("), "{}", text(&err));
        let entries = owed_entries(&closing.unwrap());
        let rows = rows_of(&t);
        assert_eq!(rows.len(), before + 1, "{rows:?}");
        let last = rows.last().unwrap();
        assert_eq!(
            (&last["host"], &last["reason"]),
            (&json!("pc"), &Value::Null)
        );
        entries
    };
    let want = vec![
        json!({"ids": ["a", "b"], "how": "echo ab"}),
        json!({"ids": ["c"], "how": "echo c"}),
    ];
    // The change only untracked, then committed.
    write(&t.join("repo").join(DOOR_RS), "new\n", 0o644);
    assert_eq!(owed(PLACED), want);
    in_repo(
        &t,
        "git add -A && git -c user.name=t -c user.email=t@e commit -q -m door",
    );
    assert_eq!(owed(&["./check", "test", "--shard", "two"]), want);
    // The base gains `d`; the worktree's table alone gives `c` a third how and drops `d`.
    rows.push(("d", DOOR_RS, "vps", "echo d"));
    base_with(&t, &rows);
    write(&t.join("repo").join(DOOR_RS), "newer\n", 0o644);
    rows.pop();
    rows[2].3 = "echo c again";
    write(&t.join("repo/ci/skips.json"), &skips_text(&rows), 0o644);
    assert_eq!(
        owed(PLACED),
        vec![
            json!({"ids": ["a", "b"], "how": "echo ab"}),
            json!({"ids": ["c"], "how": "echo c again"}),
            json!({"ids": ["d"], "how": "echo d"}),
        ]
    );
    let (_, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
}

// spec: specs/ap/check.md#R27
// spec: specs/ap/check.md#R15
// spec: specs/ap/check.md#R20
// spec: specs/ap/door.md#R3
#[test]
fn r27_owed_hows_run_here_once_each_and_leave_their_rows() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    write(&f.t.join("build.lock"), "", 0o644);
    write(&f.t.join("repo/check"), GREEN, 0o755);
    let m = f.s("owed");
    let hows = [
        format!("echo one >> {m} && echo \"$CHECK_LOCKED\" >> {m}"),
        format!("echo two >> {m}; exit 5"),
        format!("echo three >> {m}"),
    ];
    base_with(
        &f.t,
        &[
            ("one", DOOR_RS, "vps", hows[0].as_str()),
            ("two", DOOR_RS, "vps", hows[1].as_str()),
            ("three", DOOR_RS, "vps", hows[2].as_str()),
        ],
    );
    commit_changes(&f, &[DOOR_RS]);
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    let ran = check_client(
        &t,
        &door,
        &[&repo, "--", "./check", "test", "--shard", "one"],
    );
    assert_eq!(ran.status.code(), Some(5), "{ran:?}");
    let err = text(&ran.stderr);
    assert!(err.starts_with("check: on pc ("), "{err}");
    let owed_lines = err
        .lines()
        .filter(|l| *l == "check: on this host (skip_rows_owed)")
        .count();
    assert_eq!(owed_lines, 3, "{err}");
    assert_eq!(fs::read_to_string(&m).unwrap(), "one\n1\ntwo\nthree\n");
    let stdout = text(&ran.stdout);
    let here_line = format!("check ran in {repo}");
    assert!(!stdout.lines().any(|l| l == here_line), "{stdout}");
    let rows = rows_of(&t);
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_eq!(
        (&rows[0]["host"], &rows[0]["reason"], &rows[0]["command"]),
        (&json!("pc"), &Value::Null, &json!(PLACED))
    );
    for (row, (how, exit)) in rows[1..].iter().zip(hows.iter().zip([0, 5, 0])) {
        assert_eq!(
            (&row["host"], &row["reason"], &row["reported_by"]),
            (&json!("local"), &json!("skip_rows_owed"), &json!("stage")),
            "{row}"
        );
        assert_eq!(row["command"], json!(["bash", "-c", how]), "{row}");
        assert_eq!(row["exit"], json!(exit), "{row}");
        assert!(row["lock_wait_seconds"].is_number(), "{row}");
        // The owed call keeps what the door's probe read for the whole check (R15).
        assert_eq!(readings(row), fake_readings().each_ref(), "{row}");
    }
    assert!(rows.iter().all(|r| r["reason"] != json!("skip_rows_here")));
    assert!(!t.join("client-checks.jsonl").exists());
    // A call of an owed row is reported once.
    let (_, _, closing) = ask(&door, &check_request(&repo, PLACED));
    let call = closing.unwrap()["owed"][0]["call"].clone();
    let checked = json!({"door": 1, "verb": "checked", "call": call, "exit": 0,
        "seconds": 0.5, "lock_wait_seconds": null});
    assert_eq!(ask(&door, &checked).2, Some(json!({"exit": 0})));
    assert_eq!(ask(&door, &checked).2, refused("not_admitted", "call"));
    let (_, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
}

// spec: specs/ap/door.md#R4
// spec: specs/ap/check.md#R4
// spec: specs/ap/check.md#R15
#[test]
fn r4_door_places_heavy_check_on_cloud_when_pc_unreachable_and_falls_back_on_start_failure() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    let t = f.t.clone();
    // Dual-host fake tailscale + fake gcloud on the door's PATH (`bin/`).
    let ts = format!(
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
  if [ "$host" = "ap-checks" ]; then exit 1; fi
  if [ "$host" = "gce-checks" ] && [ -e "$cloud/running" ]; then exit 0; fi
  exit 1 ;;
ssh)
  shift; dest=$1; shift; cmd=$*
  h=$cloud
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
        pc = f.s("pc"),
        cloud = f.s("cloud"),
    );
    write(&t.join("fakes/tailscale"), &ts, 0o755);
    write(
        &t.join("cloud/bin/bwrap"),
        &PC_BWRAP.replace("@PC@", &f.s("cloud")),
        0o755,
    );
    write(&t.join("cloud/loadavg"), "0.20 0.20 0.20 1/100 1\n", 0o644);
    write(
        &t.join("cloud/meminfo"),
        "MemTotal:       32000000 kB\nMemAvailable:   25165824 kB\n",
        0o644,
    );
    fs::create_dir_all(t.join("cloud/home")).unwrap();
    let gcloud = format!(
        r#"#!/bin/sh
cloud={cloud}
case $3 in
describe)
  [ ! -e "$cloud/start-fails" ] || exit 1
  if [ -e "$cloud/running" ]; then echo '{{"status":"RUNNING"}}'; else echo '{{"status":"TERMINATED"}}'; fi
  exit 0 ;;
start)
  [ ! -e "$cloud/start-fails" ] || exit 1
  : > "$cloud/running"
  exit 0 ;;
esac
exit 2
"#,
        cloud = f.s("cloud"),
    );
    write(&t.join("fakes/gcloud"), &gcloud, 0o755);
    let policy = json!({
        "models": {"allowed": ["sonnet"], "never": []},
        "accounts": {"claude": [f.s("a1")]},
        "hosts": {
            "pc": {"ssh": "apcheck@ap-checks", "work": f.s("pc/work"), "busy_load": 1.0},
            "cloud": {
                "ssh": "apcheck@gce-checks",
                "work": f.s("cloud/work"),
                "busy_load": 1.0,
                "min_available_mb": 2048,
                "start": {"project": "proj-1", "zone": "asia-northeast3-a", "instance": "gce-checks"},
                "wait_seconds": 30
            }
        }
    });
    write(&t.join("policy.json"), &policy.to_string(), 0o644);
    write(&t.join("repo/check"), GREEN, 0o755);
    // Committed, as the other door tests do: an implementer's stage refuses a dirty worktree.
    base_with(&t, &[]);
    let (door, repo) = (f.door(), f.s("repo"));
    let r = f.request("implementer");
    let running = f.start(r, true);

    // 1. Whole check via door with timeout >= wait_seconds + 750 while PC is down and cloud VM is
    //    stopped -> starts VM and runs on cloud, recording `host: "cloud"` in door.jsonl and
    //    keeping `reason: "pc_unreachable"` in checks.jsonl.
    let mut cloud_req = check_request(&repo, PLACED);
    cloud_req["timeout"] = json!(900);
    let (_, err, closing) = ask(&door, &cloud_req);
    let err = text(&err);
    assert_eq!(closing, Some(json!({"exit": 0})));
    assert!(
        err.starts_with("check: on cloud (12 CPUs, load 0.20, 24576 MB available)\n"),
        "{err}"
    );
    let rows = rows_of(&t);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["host"], "cloud", "{}", rows[0]);
    assert_eq!(rows[0]["reason"], "pc_unreachable", "{}", rows[0]);
    assert_eq!(rows[0]["pc_cpus"], 12, "{}", rows[0]);
    let door_lines: Vec<Value> = fs::read_to_string(t.join("door.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(door_lines[0]["verb"], "check", "{}", door_lines[0]);
    assert_eq!(door_lines[0]["host"], "cloud", "{}", door_lines[0]);
    assert_eq!(door_lines[0]["exit"], 0, "{}", door_lines[0]);

    // 2. Cloud start failure -> closes `here` with `cloud_start_failed` and a call id.
    fs::remove_file(t.join("cloud/running")).unwrap();
    write(&t.join("cloud/start-fails"), "", 0o644);
    let (_, _, closing) = ask(&door, &cloud_req);
    let c = closing.unwrap();
    assert_eq!(c["here"], "cloud_start_failed", "{c}");
    assert!(c["call"].as_str().is_some_and(|s| s.len() == 32), "{c}");

    // 3. Short timeout (< wait_seconds + 750) -> does not wake cloud, returns `here` `pc_unreachable`.
    let (_, _, closing) = ask(&door, &check_request(&repo, PLACED));
    let c = closing.unwrap();
    assert_eq!(c["here"], "pc_unreachable", "{c}");

    let (_, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
}

// spec: specs/ap/check.md#R52
// spec: specs/ap/door.md#R1
// spec: specs/ap/door.md#R4
#[test]
fn r52_door_cloud_only_and_cloud_reason() {
    if on_pc() {
        return;
    }
    let setup_dual = |f: &Fake| {
        let t = f.t.clone();
        let ts = format!(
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
  if [ "$host" = "fake-pc" ]; then
    echo ping >> "$pc/calls"
    [ ! -e "$pc/down" ] && exit 0
    exit 1
  fi
  if [ "$host" = "gce-checks" ]; then
    echo ping >> "$cloud/calls"
    [ -e "$cloud/running" ] && exit 0
    exit 1
  fi
  exit 1 ;;
ssh)
  shift; dest=$1; shift; cmd=$*
  case $dest in
  *fake-pc) h=$pc; echo "ssh $dest" >> "$pc/calls" ;;
  *) h=$cloud; echo "ssh $dest" >> "$cloud/calls" ;;
  esac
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
            pc = f.s("pc"),
            cloud = f.s("cloud"),
        );
        write(&t.join("fakes/tailscale"), &ts, 0o755);
        write(
            &t.join("cloud/bin/bwrap"),
            &PC_BWRAP.replace("@PC@", &f.s("cloud")),
            0o755,
        );
        write(&t.join("cloud/running"), "", 0o644);
        write(&t.join("cloud/loadavg"), "0.20 0.20 0.20 1/100 1\n", 0o644);
        write(
            &t.join("cloud/meminfo"),
            "MemTotal:       32000000 kB\nMemAvailable:   25165824 kB\n",
            0o644,
        );
        fs::create_dir_all(t.join("cloud/home")).unwrap();
        let gcloud = format!(
            r#"#!/bin/sh
cloud={cloud}
case $3 in
describe)
  if [ -e "$cloud/running" ]; then echo '{{"status":"RUNNING"}}'; else echo '{{"status":"TERMINATED"}}'; fi
  exit 0 ;;
esac
exit 2
"#,
            cloud = f.s("cloud"),
        );
        write(&t.join("fakes/gcloud"), &gcloud, 0o755);
        let policy = json!({
            "models": {"allowed": ["sonnet"], "never": []},
            "accounts": {"claude": [f.s("a1")]},
            "hosts": {
                "pc": {"ssh": "tester@fake-pc", "work": f.s("pc/work"), "busy_load": 1.0, "slot_wait_seconds": 0},
                "cloud": {
                    "ssh": "apcheck@gce-checks",
                    "work": f.s("cloud/work"),
                    "busy_load": 1.0,
                    "min_available_mb": 2048,
                    "start": {"project": "proj-1", "zone": "asia-northeast3-a", "instance": "gce-checks"},
                    "wait_seconds": 30
                }
            }
        });
        write(&t.join("policy.json"), &policy.to_string(), 0o644);
        write(&t.join("repo/check"), GREEN, 0o755);
        base_with(&t, &[]);
    };

    // 1. Door opened with AP_CHECK_CLOUD_ONLY=1 never probes the PC, even when the stage request's
    //    env clears it.
    {
        let mut f = Fake::new().with_policy();
        setup_dual(&f);
        f.env.push(("AP_CHECK_CLOUD_ONLY".into(), "1".into()));
        let (door, repo, t) = (f.door(), f.s("repo"), f.t.clone());
        let mut r = f.request("implementer");
        r["env"] = json!({"AP_CHECK_CLOUD_ONLY": ""});
        let running = f.start(r, true);

        let mut req = check_request(&repo, &["sh", "-c", "echo cloud-only-ok"]);
        req["timeout"] = json!(900);
        let (out, err, closing) = ask(&door, &req);
        assert_eq!(text(&out), "cloud-only-ok\n");
        assert!(
            text(&err).starts_with("check: on cloud ("),
            "{}",
            text(&err)
        );
        assert_eq!(closing, Some(json!({"exit": 0})));
        assert!(!t.join("pc/calls").exists(), "PC must never be probed");

        let rows = rows_of(&t);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["host"], "cloud", "{}", rows[0]);
        assert_eq!(rows[0]["reason"], "cloud_only", "{}", rows[0]);
        assert!(rows[0].get("cloud_reason").is_none(), "{}", rows[0]);

        // Cloud busy under a cloud-only door: never probes PC, reason is cloud_busy, no cloud_reason.
        write(
            &t.join("cloud/loadavg"),
            "13.00 13.00 13.00 1/100 1\n",
            0o644,
        );
        let out = check_client(&t, &door, &[&repo, "--", "sh", "-c", "echo never"]);
        assert_eq!(out.status.code(), Some(75), "{out:?}");
        assert_eq!(
            text(&out.stderr),
            "check: not run (cloud_busy); no check host took it: say in your answer that this check did not run\n"
        );
        assert!(!t.join("pc/calls").exists(), "PC must never be probed");
        let rows = rows_of(&t);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[1]["host"], "not_run", "{}", rows[1]);
        assert_eq!(rows[1]["reason"], "cloud_busy", "{}", rows[1]);
        assert!(rows[1].get("cloud_reason").is_none(), "{}", rows[1]);

        let (_, result) = running.finish();
        assert_eq!(result.unwrap().1, 0);
    }

    // 2. Door opened without AP_CHECK_CLOUD_ONLY and with the variable only in the request's env
    //    behaves as before (probes and runs on the PC; cloud is untouched).
    {
        let f = Fake::new().with_policy();
        setup_dual(&f);
        let (door, repo, t) = (f.door(), f.s("repo"), f.t.clone());
        let mut r = f.request("implementer");
        r["env"] = json!({"AP_CHECK_CLOUD_ONLY": "1"});
        f.then(&format!(
            "AP_POLICY_FILE={policy} ap check --cloud-only {repo} -- sh -c 'echo via-stage' > {out} 2> {err}\n",
            policy = f.s("policy.json"),
            out = f.s("stage.out"),
            err = f.s("stage.err"),
        ));
        let running = f.start(r, true);
        wait_for("stage check", || t.join("bin/then.rc").exists());

        let (_, err, closing) = ask(&door, &check_request(&repo, &["sh", "-c", "echo via-raw"]));
        assert_eq!(closing, Some(json!({"exit": 0})));
        assert!(text(&err).starts_with("check: on pc ("), "{}", text(&err));
        let (f, result) = running.finish();
        assert_eq!(result.unwrap().1, 0);
        let stage_out = fs::read_to_string(t.join("stage.out")).unwrap();
        let stage_err = fs::read_to_string(t.join("stage.err")).unwrap_or_default();
        assert_eq!(
            stage_out,
            "via-stage\n",
            "then.rc={} stage.err={stage_err:?} then.err={:?}",
            f.text("bin/then.rc"),
            f.text("bin/then.err"),
        );
        let stage_err_lines: Vec<&str> = stage_err.lines().collect();
        assert_eq!(
            stage_err_lines.first().copied(),
            Some("check: --cloud-only is decided by the run, not by a stage"),
            "{stage_err}"
        );
        assert!(
            stage_err_lines
                .get(1)
                .is_some_and(|l| l.starts_with("check: on pc (")),
            "{stage_err}"
        );
        assert!(t.join("pc/calls").exists(), "PC must be probed");
        assert!(!t.join("cloud/calls").exists(), "cloud must not be probed");
        let rows = rows_of(&t);
        assert_eq!(rows.len(), 2, "{rows:?}");
        for row in &rows {
            assert_eq!(row["host"], "pc", "{row}");
            assert!(row.get("cloud_reason").is_none(), "{row}");
        }
    }

    // 2b. AP_CHECK_CLOUD_ONLY=0 in the request's env does not stop the door opening, and is
    //     refused by the stage's own ap check.
    {
        let f = Fake::new().with_policy();
        setup_dual(&f);
        let (door, repo, t) = (f.door(), f.s("repo"), f.t.clone());
        let mut r = f.request("implementer");
        r["env"] = json!({"AP_CHECK_CLOUD_ONLY": "0"});
        f.then(&format!(
            "AP_POLICY_FILE={policy} ap check {repo} -- sh -c 'echo never' > {out} 2> {err}; echo $? > {rc}\n",
            policy = f.s("policy.json"),
            out = f.s("stage.out"),
            err = f.s("stage.err"),
            rc = f.s("stage.rc"),
        ));
        let running = f.start(r, true);
        wait_for("stage check", || t.join("bin/then.rc").exists());
        let (_, err, closing) = ask(&door, &check_request(&repo, &["sh", "-c", "echo raw-ok"]));
        assert_eq!(closing, Some(json!({"exit": 0})));
        assert!(text(&err).starts_with("check: on pc ("), "{}", text(&err));
        let (f, result) = running.finish();
        assert_eq!(result.unwrap().1, 0);
        assert_eq!(fs::read_to_string(t.join("stage.rc")).unwrap().trim(), "2");
        let stage_err = fs::read_to_string(t.join("stage.err")).unwrap();
        let e: Value = serde_json::from_str(stage_err.trim()).unwrap();
        assert_eq!(
            (e["error"]["code"].as_str(), e["error"]["field"].as_str()),
            (Some("invalid_input"), Some("cloud_only")),
            "{stage_err}"
        );
        drop(f);
    }

    // 3. AP_CHECK_CLOUD_ONLY=0 in the ap run process environment ends the opening of the door.
    {
        let mut f = Fake::new().with_policy();
        setup_dual(&f);
        f.env.push(("AP_CHECK_CLOUD_ONLY".into(), "0".into()));
        let door = f.door();
        let r = f.request("implementer");
        let (f, result) = f.run(r);
        let (v, status) = result.unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["state"], "failed", "{v}");
        assert_eq!(v["unmet"], "launch", "{v}");
        assert_eq!(
            v["cause"],
            json!({"code": "door_failed", "at": "launch"}),
            "{v}"
        );
        assert!(f.launches.is_empty(), "{:?}", f.launches);
        assert!(fs::symlink_metadata(&door).is_err(), "no door socket");
    }

    // 3b. AP_CHECK_CLOUD_ONLY=1 in the ap run process environment without hosts.cloud (no policy
    //     file, policy without hosts, policy with hosts.pc and no hosts.cloud) refuses to open
    //     the door with cause door_failed and launches nothing.
    for case in ["no_policy", "no_hosts", "pc_only"] {
        let mut f = Fake::new();
        if case != "no_policy" {
            f = f.with_policy();
        }
        setup_dual(&f);
        match case {
            "no_policy" => {
                let _ = fs::remove_file(f.t.join("policy.json"));
            }
            "no_hosts" => {
                write(
                    &f.t.join("policy.json"),
                    &json!({"models": {"allowed": ["sonnet"], "never": []}, "accounts": {"claude": [f.s("a1")]}}).to_string(),
                    0o644,
                );
            }
            "pc_only" => {
                write(
                    &f.t.join("policy.json"),
                    &json!({
                        "models": {"allowed": ["sonnet"], "never": []},
                        "accounts": {"claude": [f.s("a1")]},
                        "hosts": {"pc": {"ssh": "tester@fake-pc", "work": f.s("pc/work"), "busy_load": 1.0}}
                    })
                    .to_string(),
                    0o644,
                );
            }
            _ => unreachable!(),
        }
        f.env.push(("AP_CHECK_CLOUD_ONLY".into(), "1".into()));
        let door = f.door();
        let r = f.request("implementer");
        let (f, result) = f.run(r);
        let (v, status) = result.unwrap();
        assert_eq!(status, 3, "{case}: {v}");
        assert_eq!(v["state"], "failed", "{case}: {v}");
        assert_eq!(v["unmet"], "launch", "{case}: {v}");
        assert_eq!(
            v["cause"],
            json!({"code": "door_failed", "at": "launch"}),
            "{case}: {v}"
        );
        assert!(f.launches.is_empty(), "{case}: {:?}", f.launches);
        assert!(
            fs::symlink_metadata(&door).is_err(),
            "{case}: no door socket"
        );
    }

    // 4. Cloud busy through the door when the PC is asked first: answers and records cloud_reason.
    {
        let f = Fake::new().with_policy();
        setup_dual(&f);
        let (door, repo, t) = (f.door(), f.s("repo"), f.t.clone());
        let r = f.request("implementer");
        let running = f.start(r, true);

        // PC answers with low memory, cloud answers busy.
        write(
            &t.join("pc/meminfo"),
            "MemTotal:       16000000 kB\nMemAvailable:   1048576 kB\n",
            0o644,
        );
        write(
            &t.join("cloud/loadavg"),
            "13.00 13.00 13.00 1/100 1\n",
            0o644,
        );
        let out = check_client(&t, &door, &[&repo, "--", "sh", "-c", "echo never"]);
        assert_eq!(out.status.code(), Some(75), "{out:?}");
        assert_eq!(
            text(&out.stderr),
            "check: cloud not used (cloud_busy)\ncheck: not run (pc_memory_low); no check host took it: say in your answer that this check did not run\n"
        );
        let rows = rows_of(&t);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["host"], "not_run", "{}", rows[0]);
        assert_eq!(rows[0]["reason"], "pc_memory_low", "{}", rows[0]);
        assert_eq!(rows[0]["cloud_reason"], "cloud_busy", "{}", rows[0]);
        assert_eq!(rows[0]["reported_by"], "stage", "{}", rows[0]);

        // PC unreachable, cloud answers busy.
        write(&t.join("pc/down"), "", 0o644);
        let out = check_client(&t, &door, &[&repo, "--", "sh", "-c", "echo never"]);
        assert_eq!(out.status.code(), Some(75), "{out:?}");
        assert_eq!(
            text(&out.stderr),
            "check: not run (cloud_busy); no check host took it: say in your answer that this check did not run\n"
        );
        let rows = rows_of(&t);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[1]["host"], "not_run", "{}", rows[1]);
        assert_eq!(rows[1]["reason"], "cloud_busy", "{}", rows[1]);
        assert_eq!(rows[1]["cloud_reason"], "cloud_busy", "{}", rows[1]);
        assert_eq!(rows[1]["reported_by"], "stage", "{}", rows[1]);

        let (_, result) = running.finish();
        assert_eq!(result.unwrap().1, 0);
    }
}

// spec: specs/ap/check.md#R27
// spec: specs/ap/door.md#R4
#[test]
fn r27_a_red_lost_or_busy_pc_check_owes_nothing() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    let m = f.s("owed");
    let how = format!("echo how >> {m}");
    base_with(&f.t, &[("here", DOOR_RS, "vps", how.as_str())]);
    commit_changes(&f, &[DOOR_RS]);
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    // Red on the PC: its exit alone.
    let (_, err, closing) = ask(&door, &check_request(&repo, PLACED));
    assert_eq!(closing, Some(json!({"exit": 3})), "{}", text(&err));
    // Lost: the door says `here`, and the client runs nothing (R47).
    write(&t.join("pc/lose"), "", 0o644);
    let (_, _, closing) = ask(&door, &check_request(&repo, PLACED));
    let (closing, call) = split(closing);
    assert_eq!(closing, Some(json!({"here": "pc_lost"})));
    assert!(call.is_some());
    let ran = check_client(
        &t,
        &door,
        &[&repo, "--", "./check", "test", "--shard", "one"],
    );
    assert_eq!(ran.status.code(), Some(75), "{ran:?}");
    assert!(ran.stdout.is_empty(), "{ran:?}");
    let err = text(&ran.stderr);
    assert!(err.ends_with(&not_run("pc_lost")), "{err}");
    assert!(!err.contains("skip_rows_owed"), "{err}");
    let last = rows_of(&t).pop().unwrap();
    assert_eq!(
        (&last["host"], &last["reason"], &last["command"]),
        (&json!("not_run"), &json!("pc_lost"), &json!(PLACED))
    );
    assert_eq!(readings(&last), fake_readings().each_ref(), "{last}");
    fs::remove_file(t.join("pc/lose")).unwrap();
    // Low memory: here.
    fs::write(
        t.join("pc/meminfo"),
        "MemTotal: 32000000 kB\nMemAvailable:   1048576 kB\n",
    )
    .unwrap();
    let (_, _, closing) = ask(&door, &check_request(&repo, PLACED));
    assert_eq!(split(closing).0, Some(json!({"here": "pc_memory_low"})));
    fs::write(
        t.join("pc/meminfo"),
        "MemTotal: 32000000 kB\nMemAvailable:   16777216 kB\n",
    )
    .unwrap();
    // A worktree table not of its form: here before the ping.
    write(&t.join("repo/ci/skips.json"), "{}", 0o644);
    let before = pings(&t);
    let (_, _, closing) = ask(&door, &check_request(&repo, PLACED));
    assert_eq!(split(closing).0, Some(json!({"here": "skip_rows_here"})));
    assert_eq!(pings(&t), before);
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    assert!(!f.t.join("owed").exists());
}

// spec: specs/ap/check.md#R50
// spec: specs/ap/door.md#R4
#[test]
fn r50_paths_git_cannot_list_are_not_run_and_ask_no_worker() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    skip_rows_at_base(&f);
    commit_changes(&f, &["crates/ap/src/door.rs"]);
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    // The base's tree is gone: its commit is still read, and no diff against it.
    in_repo(
        &t,
        "o=$(git rev-parse 'refs/remotes/origin/main^{tree}') && rm -f \".git/objects/${o%\"${o#??}\"}/${o#??}\" && ! git cat-file -e \"$o\"",
    );
    let before = pings(&t);
    let (_, _, closing) = ask(&door, &check_request(&repo, PLACED));
    let (closing, call) = split(closing);
    assert_eq!(closing, Some(json!({"here": "skip_paths_unread"})));
    assert!(call.is_some());
    let ran = check_client(
        &t,
        &door,
        &[&repo, "--", "./check", "test", "--shard", "one"],
    );
    assert_eq!(ran.status.code(), Some(75), "{ran:?}");
    assert!(ran.stdout.is_empty(), "{ran:?}");
    let err = text(&ran.stderr);
    assert!(err.ends_with(&not_run("skip_paths_unread")), "{err}");
    assert_eq!(pings(&t), before);
    let last = rows_of(&t).pop().unwrap();
    assert_eq!(
        (&last["host"], &last["reason"], &last["command"]),
        (
            &json!("not_run"),
            &json!("skip_paths_unread"),
            &json!(PLACED)
        )
    );
    let (_, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
}

// spec: specs/ap/check.md#R27
#[test]
fn r27_a_check_outside_every_vps_skip_row_or_not_whole_goes_to_the_pc() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    skip_rows_at_base(&f);
    // Paths that only a `ci` row and a `vps-root` row cover.
    commit_changes(&f, &["crates/ap/src/status.rs", "crates/ap/src/run.rs"]);
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    let on_pc_ = |words: &[&str], exit: i32| {
        let before = pings(&t);
        let (_, err, closing) = ask(&door, &check_request(&repo, words));
        assert_eq!(closing, Some(json!({ "exit": exit })), "{words:?}");
        assert!(text(&err).starts_with("check: on pc ("), "{}", text(&err));
        assert!(pings(&t) > before, "{words:?}");
    };
    on_pc_(PLACED, 3);
    // A command that is not a whole check, with a change a `vps` row covers.
    write(&t.join("repo/crates/ap/src/door.rs"), "changed\n", 0o644);
    in_repo(
        &t,
        "git add -A && git -c user.name=t -c user.email=t@e commit -q -m door",
    );
    on_pc_(&["sh", "-c", "true"], 0);
    // No base to read: placed as before.
    in_repo(&t, "git update-ref -d refs/remotes/origin/main");
    on_pc_(PLACED, 3);
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let rows = f.lines("checks.jsonl");
    assert_eq!(rows.len(), 3, "{rows:?}");
    for row in &rows {
        assert_eq!((&row["host"], &row["reason"]), (&json!("pc"), &Value::Null));
    }
}

// spec: specs/ap/check.md#R27
#[test]
fn r27_a_fifo_at_ci_skips_json_closes_here_in_bounded_time() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    skip_rows_at_base(&f);
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    // No writer ever opens it: a reading that blocks on it never closes.
    in_repo(&t, "rm ci/skips.json && mkfifo ci/skips.json");
    let start = Instant::now();
    let mut s = UnixStream::connect(&door).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let line = format!("{}\n", check_request(&repo, PLACED));
    s.write_all(line.as_bytes()).unwrap();
    let (_, err, closing) = frames(&mut s);
    let (closing, call) = split(closing);
    assert_eq!(
        closing,
        Some(json!({"here": "skip_rows_here"})),
        "{}",
        text(&err)
    );
    assert!(call.is_some());
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(
        pings(&t),
        0,
        "{}",
        fs::read_to_string(t.join("pc/calls")).unwrap_or_default()
    );
    let (f, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    let lines = f.lines("door.jsonl");
    let last = lines.last().unwrap();
    assert_eq!(
        (&last["verb"], &last["reason"]),
        (&json!("check"), &json!("skip_rows_here")),
        "{last}"
    );
    assert!(last["ms"].as_u64().is_some_and(|ms| ms < 5000), "{last}");
}

// spec: specs/ap/check.md#R27
#[test]
fn r27_a_file_named_as_the_base_still_leaves_the_covered_how_owed() {
    if on_pc() {
        return;
    }
    let f = Fake::new().with_policy();
    write(&f.t.join("repo/check"), GREEN, 0o755);
    skip_rows_at_base(&f);
    commit_changes(&f, &["crates/ap/src/door.rs"]);
    let (door, repo) = (f.door(), f.s("repo"));
    let t = f.t.clone();
    let r = f.request("implementer");
    let running = f.start(r, true);
    // An untracked file whose name is the base's commit id: without `--`, `git diff <base>` is
    // ambiguous and fails.
    in_repo(&t, "touch \"$(git rev-parse refs/remotes/origin/main)\"");
    let (_, err, closing) = ask(&door, &check_request(&repo, PLACED));
    assert!(text(&err).starts_with("check: on pc ("), "{}", text(&err));
    assert_eq!(
        owed_entries(&closing.unwrap()),
        vec![json!({"ids": ["here"], "how": "true"})]
    );
    let (_, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
}

/// The path the rows of `skipped_rows` cover; no row's file.
const COVER: &str = "crates/ap/src/cover.rs";
/// A fake PC check that runs green and then runs `lines` (shell), before its last line.
fn printing(lines: &str) -> String {
    format!("#!/bin/sh\necho \"check ran in $PWD\"\n{lines}\necho 'check: ok'\nexit 0\n")
}
/// Rows `a` to `d` of `vps`, covering `COVER`, `b` and `c` with one `how`.
fn skipped_rows() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    vec![
        ("a", COVER, "vps", "echo a"),
        ("b", COVER, "vps", "echo bc"),
        ("c", COVER, "vps", "echo bc"),
        ("d", COVER, "vps", "echo d"),
    ]
}
/// A stage whose PC check is `check` and whose base holds `rows`, the check committed with that
/// base so that the diff does not touch it; the worktree then changes `COVER` and `extra`.
fn staged(check: &str, rows: &[(&str, &str, &str, &str)], extra: &[&str], after: &str) -> Fake {
    let f = Fake::new().with_policy();
    write(&f.t.join("repo/check"), check, 0o755);
    base_with(&f.t, rows);
    let mut changed = vec![COVER];
    changed.extend_from_slice(extra);
    commit_changes(&f, &changed);
    if !after.is_empty() {
        in_repo(
            &f.t,
            &format!(
                "{after} && git add -A && git -c user.name=t -c user.email=t@e commit -q -m more"
            ),
        );
    }
    f
}
/// One request of `words` to the door of `f`: the output, the error stream, the closing and the
/// rows of `checks.jsonl`.
fn asked(f: Fake, words: &[&str]) -> (String, String, Option<Value>, Vec<Value>) {
    let (door, repo, t) = (f.door(), f.s("repo"), f.t.clone());
    let r = f.request("implementer");
    let running = f.start(r, true);
    let (out, err, closing) = ask(&door, &check_request(&repo, words));
    // Before the end of the stage: its directory goes with `f`.
    let rows = rows_of(&t);
    let (_, result) = running.finish();
    assert_eq!(result.unwrap().1, 0);
    (text(&out), text(&err), closing, rows)
}
fn entries(closing: Option<Value>) -> Vec<Value> {
    owed_entries(&closing.expect("a closing"))
}
fn every_met_row() -> Vec<Value> {
    vec![
        json!({"ids": ["a"], "how": "echo a"}),
        json!({"ids": ["b", "c"], "how": "echo bc"}),
        json!({"ids": ["d"], "how": "echo d"}),
    ]
}

// spec: specs/ap/check.md#R27
#[test]
fn r27_a_check_test_or_a_shard_owes_every_met_row() {
    if on_pc() {
        return;
    }
    // The PC's check names one skip; modes that skip steps holding sites leave every met id owed.
    for words in [
        &["./check", "test", "--shard", "one"][..],
        &["./check", "test", "--shard", "two"][..],
    ] {
        let f = staged(
            &printing("echo 'check: skipped c'"),
            &skipped_rows(),
            &[],
            "",
        );
        let (_, _, closing, _) = asked(f, words);
        assert_eq!(entries(closing), every_met_row(), "{words:?}");
    }
}

// spec: specs/ap/run.md#R92
// spec: specs/ap/door.md#R9
// spec: specs/ap/door.md#R4
#[test]
fn front_end_unit_objects_and_git_dirs_pass() {
    if on_pc() {
        return;
    }
    let write_fe_policy = |f: &Fake| {
        let p = json!({
            "models": {"allowed": ["opus", "sonnet"], "never": []},
            "accounts": {"claude": [f.s("a1")]},
            "front_end": {"writers": ["opus"], "paths": ["**/*.css"]}
        });
        write(&f.t.join("policy.json"), &p.to_string(), 0o644);
    };
    // 1. The `unit_objects` request (with `repo/.git/objects` and `repo/.git/refs/heads` in
    // `limits.over`) under a policy with `front_end` and non-writer `sonnet` ends as before.
    {
        let f = Fake::new().with_policy();
        write_fe_policy(&f);
        let body = OBJECTS_HOOK.replace("@D@", f.t.to_str().unwrap());
        let f = f.with_hook(&body, 0o755);
        f.worktree();
        f.then(
            &UNIT_COMMIT
                .replace("@D@", f.t.to_str().unwrap())
                .replace("@U@", &f.s("uobj"))
                .replace("@O@", &f.s("repo/.git/objects")),
        );
        let mut r = f.unit_objects();
        fs::create_dir_all(f.t.join("heads")).unwrap();
        r["limits"]["over"]
            .as_array_mut()
            .unwrap()
            .push(json!([f.s("heads"), f.s("repo/.git/refs/heads")]));
        let (f, result) = f.run(r);
        let (v, status) = result.unwrap();
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
        assert_eq!(f.text("rc.1").trim(), "0", "{}", f.text("bin/then.err"));
        assert_eq!(f.text("hook.read.1"), "unit-only\n");
    }
    // 2. A Git directory (`repo/.git/objects`) in `limits.write` is passed over, not refused.
    {
        let f = Fake::new().with_policy();
        write_fe_policy(&f);
        f.worktree();
        let mut r = f.request("implementer");
        in_cwd(&mut r, &f.s("wt"));
        r["limits"]["write"] = json!([f.s("wt"), f.s("repo/.git/objects")]);
        let (_f, result) = f.run(r);
        let (v, status) = result.unwrap();
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    }
}
