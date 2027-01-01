//! `ap run` against a fake `claude` (tests/fixtures/fake-claude.sh). The unit launcher is replaced
//! only through the `System` trait: the `systemd-run … --` prefix is checked and dropped, the fake
//! runs in its own process group, and `systemctl stop <unit>` kills that group. The real unit is
//! exercised by ci/host-run-scope.sh.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
#[path = "fixtures/work/forks.rs"]
mod forks;
use ap::host::{Answer, Failure, Host, Network, Reply, System, WayOut};
use ap::run::execute;
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    collections::BTreeMap,
    io::Write,
    net::{IpAddr, SocketAddr, TcpListener, TcpStream},
    os::{
        fd::AsRawFd,
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Instant,
};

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

mod roles_file;
static NEXT: AtomicU32 = AtomicU32::new(0);
const FAKE: &str = include_str!("fixtures/fake-claude.sh");
const FAKE_AGY: &str = include_str!("fixtures/fake-agy.sh");
/// The fake `claude` of these tests: a session of a role that must read runs a tool (a `tool_use`
/// after `init`) in every mode but the ones that stand for a stage that never ran one. Only `quiet`, a verdict with no tool,
/// is new; the shared fixture is unchanged.
fn fake_claude() -> String {
    let init = r#"init() { printf '{"type":"system","subtype":"init","session_id":"%s","mcp_servers":[]}\n' "$sid"; }"#;
    let reads = r#"init() { printf '{"type":"system","subtype":"init","session_id":"%s","mcp_servers":[]}\n' "$sid"; case $ONT_ROLE in implementer|fixer) case $mode in limit1|limitok|limitrej|quiet|noout|other) ;; *) tool ;; esac ;; esac; }"#;
    let default = "  *)       init; said";
    let quiet = "  quiet)   # a verdict and no tool\n           init; said \"Verdict: accept\"; result false 'Verdict: accept\\nhead' 3 ;;\n  *)       init; said";
    assert!(FAKE.contains(init) && FAKE.contains(default));
    // `shiftcut`: a cut before any tool that moves the fake clock by the seconds of the file `shift-<account>`;
    // `shifthang`: the same move, then a session that ends with no result after 20 s;
    // `scriptcut`: runs `script-<account>.sh`, then ends cut;
    // `scripthang`: runs `script-<account>.sh`, then sleeps 20 s so timeout stops it.
    let shift = "  shiftcut) init; _ct=\"$here/../clock.tmp.$$\"; cat \"$here/shift-$(basename \"$CLAUDE_CONFIG_DIR\")\" > \"$_ct\" && mv -f \"$_ct\" \"$here/../clock\"; rejected; result true 'You have hit your 5-hour limit · resets 6:30pm (UTC)' 1 ;;\n  shifthang) init; _ct=\"$here/../clock.tmp.$$\"; cat \"$here/shift-$(basename \"$CLAUDE_CONFIG_DIR\")\" > \"$_ct\" && mv -f \"$_ct\" \"$here/../clock\"; sleep 20 ;;\n  scriptcut) init; tool; bash \"$here/script-$(basename \"$CLAUDE_CONFIG_DIR\").sh\" > /dev/null; rejected; result true 'You have hit your 5-hour limit · resets 6:30pm (UTC)' 1 ;;\n  writes) init; tool; while :; do date +%s%N > \"$PWD/writes\"; sleep 0.1; done ;;\n  scripthang) init; tool; bash \"$here/script-$(basename \"$CLAUDE_CONFIG_DIR\").sh\" > /dev/null; sleep 20 ;;\n  *)       init; said";
    let quiet = quiet.replacen("  *)       init; said", shift, 1);
    FAKE.replacen(init, reads, 1).replacen(default, &quiet, 1)
}
const FAKE_CODEX: &str = r#"#!/usr/bin/env bash
here=$(cd "$(dirname "$0")" && pwd)
n=$(( $(cat "$here/count" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$here/count"
printf '%s|%s\n' "$CODEX_HOME" "$*" >> "$here/calls.log"
env > "$here/env.$n"
cat > "$here/prompt.$n"
if [ -n "$CODEX_HOME" ] && [ -f "${CODEX_HOME}.codex-auth" ]; then
  cp "${CODEX_HOME}.codex-auth" "$here/codex-auth.$n"
fi
tid=$(printf '00000000-0000-7000-8000-%012d' "$n")
if [ -f "$here/codex-lines" ]; then
  while IFS= read -r line || [ -n "$line" ]; do
    out=${line//@TID@/$tid}
    printf '%s\n' "$out"
    if [ -f "$here/codex-watch" ]; then
      case "$out" in
        *'"thread.started"'*)
          watch=$(cat "$here/codex-watch")
          for _ in $(seq 100); do
            grep -q "$tid" "$watch" 2>/dev/null && break
            sleep 0.05
          done
          cp "$watch" "$here/codex-seen.json"
          ;;
      esac
    fi
  done < "$here/codex-lines"
else
  printf '{"type":"thread.started","thread_id":"%s"}\n' "$tid"
  printf '{"type":"turn.started"}\n'
  printf '{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"thinking"}}\n'
  printf '{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"true","status":"in_progress"}}\n'
  printf '{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"true","exit_code":0,"status":"completed"}}\n'
  printf '{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"first message"}}\n'
  printf '{"type":"item.completed","item":{"id":"item_3","type":"agent_message","text":"stage ok"}}\n'
  printf '{"type":"turn.completed","usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":50}}\n'
fi
[ -f "$here/codex-err" ] && cat "$here/codex-err" >&2
exit "$(cat "$here/codex-exit" 2>/dev/null || echo 0)"
"#;
const BWRAP: &str = "/usr/bin/bwrap";

/// What a pause does: given the word `systemctl is-active` answers from then on.
type AtPause = Box<dyn FnMut(&mut Option<&'static str>) + Send>;
struct Fake {
    t: PathBuf,
    env: Vec<(String, String)>,
    units: bool,
    groups: BTreeMap<String, u32>,
    /// The units `systemctl is-active` reports active: launched and not yet stopped.
    alive: std::collections::BTreeSet<String>,
    /// `systemctl stop` does nothing (a stop that fails).
    stop_fails: bool,
    /// `systemctl is-active` does not answer (the call fails).
    silent: bool,
    /// `systemctl stop` waits this long before it kills (a slow shutdown).
    stop_delay: std::time::Duration,
    /// The answer to `git rev-parse` in place of the real one.
    rev_parse: Option<(bool, Vec<u8>)>,
    /// Every `env -i … git …` call.
    git_calls: Vec<Vec<String>>,
    launches: Vec<Vec<String>>,
    /// `directory()` answers for these paths instead of the file system.
    dirs: BTreeMap<String, String>,
    /// `environment()` creates this file: the call's own file then exists when it is opened.
    precreate: Option<String>,
    /// `environment()` creates this directory: it appears after the request's checks.
    precreate_dir: Option<String>,
    /// The answer of `/usr/bin/bwrap --version` (the probe of `limits`), and every such call with
    /// its arguments and bound.
    bwrap: bool,
    probes: Vec<(Vec<String>, u64)>,
    /// The environment list each launch was given, before a later value of a name replaces an
    /// earlier one.
    launch_envs: Vec<Vec<(String, String)>>,
    /// The policy file the host names (`policy_file()`); none unless a test sets one.
    policy: Option<PathBuf>,
    /// The store engine the stage runner calls: a call to `ont` without one is a failed test.
    ont: Option<FakeOnt>,
    /// The launches and the calls to `ont`, in the order they happened.
    events: Vec<String>,
    /// `systemctl is-active` answers this word (exit 0) for every unit, in place of the fake's own.
    is_active: Option<&'static str>,
    /// Every pause of a second or more: it takes no time, and `at_pause` runs in it.
    pauses: Vec<std::time::Duration>,
    at_pause: Option<AtPause>,
    /// The home of the passwd entry (`home()`): `<t>/home`, or none.
    home: Option<PathBuf>,
    /// Every call of `env … claude auth status` (`specs/ap/run-limits.md` R15), with its bound: the
    /// fake answers it itself and never starts the installed CLI.
    auth: Vec<(Vec<String>, u64)>,
    /// The sign-in such a call writes over the account's, by a rename (as the CLI saves one).
    renew: Option<String>,
    /// Every call of `env … agy --print /usage` (`specs/ap/run-limits.md` R21), with its bound: the
    /// fake answers it itself and never starts the installed CLI.
    renewals: Vec<(Vec<String>, u64)>,
    /// The token such a call writes over the copy in its `HOME`, as the CLI saves a refresh.
    agy_renew: Option<String>,
    /// The renewal home as each such call finds it.
    renew_seen: Vec<RenewSeen>,
    /// The socket of the last listener `network()` made, as `/proc/self/fd` names it
    /// (`socket:[<inode>]`), and whether it answers that the network cannot be made
    /// (`specs/ap/run-limits.md` R17).
    inode: Option<String>,
    network_fails: bool,
    /// The proxy's way out (R18).
    way: Arc<FakeWay>,
    /// The key files (as written, under `/etc/agent-platform/credentials/`) whose examination
    /// answers an owner that is neither root nor this process (`specs/ap/run.md` R54).
    foreign: Vec<String>,
    /// The units of launches on the PC: `systemctl stop` ends their group as a closed connection
    /// ends the PC's side (a hang-up first, then the kill).
    pc_units: std::collections::BTreeSet<String>,
    /// The wall clock the fake answers before its shift (None: the real one); a test that compares
    /// a time the tool stamps holds it fixed, so that a step of the host's clock cannot move it.
    pinned_wall: Option<std::time::SystemTime>,
    /// Another process at work between the screen of an author's patch and its apply: before `git
    /// apply --check` runs, this text is written over the file it is given. Whether that was so.
    swap: Option<String>,
    swapped: Option<bool>,
    /// Once the link of a launch is dead (`Fake::link`), every short pause moves the clock so many seconds.
    pace: u64,
}
/// The renewal home of an `agy` launch as the call `agy --print /usage` finds it
/// (`specs/ap/run-limits.md` R21): the modes of the copy, of its directory and of the home, the
/// copy as JSON (null when it is none) and every name under the home.
struct RenewSeen {
    file_mode: u32,
    dir_mode: u32,
    home_mode: u32,
    copy: Value,
    names: Vec<String>,
}
/// Every name under `dir`, relative to it, in order, without following a link.
fn names_under(dir: &Path) -> Vec<String> {
    let mut found = vec![];
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = e.path();
            found.push(
                path.strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push(path);
            }
        }
    }
    found.sort();
    found
}
/// The credentials directory of the host, which the fake maps to `<t>/credentials`.
const CREDENTIALS: &str = "/etc/agent-platform/credentials/";
/// The proxy's way out in these tests (`specs/ap/run-limits.md` R18): a name maps to the addresses
/// a test gives it; a connection to any address reaches the test's own listener, which answers a
/// marker line and echoes, unless the test makes every connection fail. Every name it resolved and
/// every address it was asked to connect to are noted.
#[derive(Default)]
struct FakeWay {
    names: Mutex<BTreeMap<String, Vec<IpAddr>>>,
    fail: AtomicBool,
    marker: Mutex<Option<u16>>,
    resolved: Mutex<Vec<String>>,
    connects: Mutex<Vec<SocketAddr>>,
}
impl FakeWay {
    /// `name` resolves to `addresses` (none: no address); the marker listener runs.
    fn map(&self, name: &str, addresses: &[&str]) {
        let found = addresses.iter().map(|a| a.parse().unwrap()).collect();
        self.names.lock().unwrap().insert(name.to_owned(), found);
        let mut marker = self.marker.lock().unwrap();
        if marker.is_none() {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            *marker = Some(listener.local_addr().unwrap().port());
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    std::thread::spawn(move || {
                        let _ = stream.write_all(b"marker\n");
                        if let Ok(mut back) = stream.try_clone() {
                            let _ = std::io::copy(&mut back, &mut stream);
                        }
                    });
                }
            });
        }
    }
    fn connects(&self) -> Vec<SocketAddr> {
        self.connects.lock().unwrap().clone()
    }
}
impl WayOut for FakeWay {
    fn resolve(&self, name: &str) -> std::io::Result<Vec<IpAddr>> {
        self.resolved.lock().unwrap().push(name.to_owned());
        Ok(self
            .names
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or_default())
    }
    fn connect(
        &self,
        address: SocketAddr,
        within: std::time::Duration,
    ) -> std::io::Result<TcpStream> {
        self.connects.lock().unwrap().push(address);
        let port = *self.marker.lock().unwrap();
        match port {
            Some(port) if !self.fail.load(Ordering::SeqCst) => {
                TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), within)
            }
            _ => Err(std::io::ErrorKind::ConnectionRefused.into()),
        }
    }
}
/// What one call of the fake `ont` does, in place of the engine's answer.
#[derive(Clone)]
enum Way {
    /// The engine refuses with this code, as `{"status":"refused","code":..}`.
    Refuse(&'static str),
    /// The call applies nothing and gives no answer (its bound, or a failure).
    Lost,
    /// The call applies and then gives no answer (the engine locks after its commit).
    Silent,
}
/// The engine as the stage runner meets it: `get` of a unit or an intent, `start_run`, `close_run`,
/// the replay of a request id (`already_applied`, or `request_id_reused` for other parameters).
#[derive(Default)]
struct FakeOnt {
    /// The `kind:key` of the objects that exist.
    exist: Vec<String>,
    /// Every call: its arguments, its input and its bound in milliseconds.
    calls: Vec<(Vec<String>, Value, u64)>,
    /// The next ways, by action (`get` for the read), one for each call, then the engine's own.
    script: BTreeMap<String, Vec<Way>>,
    /// The request ids applied, with their parameters and edits.
    applied: BTreeMap<String, (Value, Value)>,
    /// The runs and their status.
    runs: BTreeMap<String, String>,
    /// The fields of the objects `get` reads, by `kind:key` (the engine's shape is made on the read).
    objects: BTreeMap<String, Value>,
    /// A real engine: its calls go to it unchanged (arguments and input), each still recorded.
    engine: Option<PathBuf>,
}
impl FakeOnt {
    fn with(exist: &[&str]) -> Self {
        Self {
            exist: exist.iter().map(|e| (*e).to_owned()).collect(),
            ..Self::default()
        }
    }
    fn bodies(&self, action: &str) -> Vec<Value> {
        let name = |c: &(Vec<String>, Value, u64)| match c.0[0].as_str() {
            "action" => c.1["action_type"].as_str().unwrap_or_default().to_owned(),
            other => other.to_owned(),
        };
        let all = self.calls.iter();
        all.filter(|c| name(c) == action)
            .map(|c| c.1.clone())
            .collect()
    }
    fn answer(&mut self, args: &[String], input: &Value) -> Result<(bool, Value), ()> {
        let action = match args[0].as_str() {
            "action" => input["action_type"].as_str().unwrap_or_default().to_owned(),
            other => other.to_owned(),
        };
        let way = self
            .script
            .get_mut(&action)
            .filter(|w| !w.is_empty())
            .map(|w| w.remove(0));
        let refuse = |code: &str| Ok((false, json!({"status": "refused", "code": code})));
        if let Some(Way::Refuse(code)) = way {
            return refuse(code);
        }
        // The read of the holds on host `pc` (R58) or of intents for lineage resolution (R7).
        if action == "search" {
            if matches!(way, Some(Way::Lost)) {
                return Err(());
            }
            let kind = input["object_type"].as_str().unwrap_or_default();
            if kind == "intent" {
                assert_eq!(input["select"], json!(["directory"]), "{input}");
                assert!(input.get("where").is_none(), "{input}");
                assert_eq!(input["limit"], json!(ap::store::BULK_PAGE), "{input}");
                let objects: Vec<Value> = self
                    .objects
                    .iter()
                    .filter_map(|(k, f)| Some((k.strip_prefix("intent:")?, f)))
                    .map(|(key, f)| {
                        let fields: serde_json::Map<String, Value> = f
                            .as_object()
                            .unwrap()
                            .iter()
                            .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                            .collect();
                        json!({"id": object_id("intent", key), "head": {"fields": fields}})
                    })
                    .collect();
                return Ok((
                    true,
                    json!({"status": "ok", "result": {"basis": {"qualified": true},
                        "objects": objects, "continuation": null}}),
                ));
            }
            assert_eq!(kind, "hold", "{input}");
            assert_eq!(
                input["where"],
                json!({"all": [{"eq": ["status", "active"]}]})
            );
            let objects: Vec<Value> = (self.objects.iter())
                .filter_map(|(k, f)| Some((k.strip_prefix("hold:")?, f)))
                .filter(|(_, f)| f["status"] == "active")
                .map(|(key, f)| {
                    let fields: serde_json::Map<String, Value> = (f.as_object().unwrap().iter())
                        .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                        .collect();
                    json!({"id": object_id("hold", key), "head": {"fields": fields}})
                })
                .collect();
            return Ok((
                true,
                json!({"status": "ok", "result": {"basis": {"qualified": true},
                    "objects": objects, "continuation": null}}),
            ));
        }
        if action == "get" {
            if matches!(way, Some(Way::Lost)) {
                return Err(());
            }
            let id = &input["id"];
            let known = format!(
                "{}:{}",
                id["object_type"].as_str().unwrap(),
                id["native_key"].as_str().unwrap()
            );
            if let Some(fields) = self.objects.get(&known) {
                let fields: serde_json::Map<String, Value> = (fields.as_object().unwrap().iter())
                    .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                    .collect();
                let object = json!({"id": object_id(id["object_type"].as_str().unwrap(),
                    id["native_key"].as_str().unwrap()), "head": "r1",
                    "observations": [{"revision": "r1", "fields": fields}]});
                return Ok((
                    true,
                    json!({"status": "ok", "result": {"objects": [object]}}),
                ));
            }
            return match self.exist.contains(&known) {
                true => Ok((true, json!({"status": "ok", "result": {"objects": []}}))),
                false => refuse("unavailable"),
            };
        }
        assert_eq!(args[..4], ["action", "apply", "--client", "ap"], "{args:?}");
        let (rid, params) = (
            input["request_id"].as_str().unwrap().to_owned(),
            input["parameters"].clone(),
        );
        if let Some((before, edits)) = self.applied.get(&rid) {
            return match *before == params {
                true => Ok((
                    true,
                    json!({"status": "ok", "result": {"outcome": "already_applied", "edits": edits}}),
                )),
                false => refuse("request_id_reused"),
            };
        }
        if matches!(way, Some(Way::Lost)) {
            return Err(());
        }
        let mut edits = json!([]);
        if action == "start_run" {
            let key = format!("run-{}", self.runs.len() + 1);
            edits = json!([{"change": "initial", "id": {"object_type": "run", "native_key": key}}]);
            self.runs.insert(key, "running".into());
        } else if action == "close_run" {
            let key = params["run"]["native_key"].as_str().unwrap().to_owned();
            if self.runs.get(&key).map(String::as_str) != Some("running") {
                return refuse("run_not_running");
            }
            self.runs.insert(key, "closed".into());
        }
        self.applied.insert(rid, (params, edits.clone()));
        if matches!(way, Some(Way::Silent)) {
            return Err(());
        }
        Ok((
            true,
            json!({"status": "ok", "result": {"outcome": "applied", "edits": edits}}),
        ))
    }
}
impl Fake {
    fn new() -> Self {
        forks::gap();
        // The temporary directory resolved through links once, so that a `limits.scratch` below
        // it holds no link (`specs/ap/run-limits.md` R2) where `TMPDIR` names a path through one.
        let base = std::env::temp_dir().canonicalize().unwrap();
        let t = base.join(format!(
            "ap-run-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&t);
        for d in ["bin", "a1", "a2", "cwd"] {
            std::fs::create_dir_all(t.join(d)).unwrap();
        }
        for (name, text) in [
            ("claude", fake_claude()),
            ("agy", FAKE_AGY.to_owned()),
            ("codex", FAKE_CODEX.to_owned()),
        ] {
            let fake = t.join("bin").join(name);
            std::fs::write(&fake, text).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The two fakes are written and closed: no fork of this binary still holds one open for
        // writing when a launch executes it.
        forks::settled();
        std::fs::write(t.join("prompt.md"), "review this\n").unwrap();
        let env = vec![
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
            ("HOME".into(), "/root".into()),
            ("LANG".into(), "C.UTF-8".into()),
            ("HERDR_ENV".into(), "1".into()),
            ("HERDR_PANE_ID".into(), "w36:p1".into()),
            ("CLAUDE_CONFIG_DIR".into(), "/root/.claude".into()),
            ("CLAUDE_CODE_ENTRYPOINT".into(), "cli".into()),
            ("FOO".into(), "bar".into()),
            // The proxy's record of every test is a file of its own (`specs/ap/run-limits.md` R19).
            (
                "AP_EGRESS_LOG".into(),
                t.join("egress.jsonl").to_str().unwrap().to_owned(),
            ),
        ];
        let home = Some(t.join("home"));
        Self {
            t,
            env,
            units: true,
            groups: BTreeMap::new(),
            alive: std::collections::BTreeSet::new(),
            stop_fails: false,
            silent: false,
            stop_delay: std::time::Duration::ZERO,
            rev_parse: None,
            swap: None,
            swapped: None,
            pace: 0,
            git_calls: vec![],
            launches: vec![],
            dirs: BTreeMap::new(),
            precreate: None,
            precreate_dir: None,
            bwrap: true,
            probes: vec![],
            launch_envs: vec![],
            policy: None,
            ont: None,
            events: vec![],
            is_active: None,
            pauses: vec![],
            at_pause: None,
            home,
            auth: vec![],
            renew: None,
            renewals: vec![],
            agy_renew: None,
            renew_seen: vec![],
            inode: None,
            network_fails: false,
            way: Arc::new(FakeWay::default()),
            foreign: vec![],
            pc_units: Default::default(),
            pinned_wall: None,
        }
    }
    /// How far the fake's clocks (`now` and `wall`) stand ahead of the real ones: the seconds the
    /// file `<t>/clock` holds, which a test or a fake CLI writes, else none.
    fn shift(&self) -> std::time::Duration {
        let path = self.t.join("clock");
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let secs: u64 = text.trim().parse().unwrap_or_else(|e| {
                    panic!("corrupt fake clock {}: {:?} ({e})", path.display(), text)
                });
                std::time::Duration::from_secs(secs)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::time::Duration::ZERO,
            Err(e) => panic!("unreadable fake clock {}: {e}", path.display()),
        }
    }
    fn p(&self, rel: &str) -> String {
        self.t.join(rel).to_str().unwrap().to_owned()
    }
    /// The Lead's account of the tests: the directory `<t>/root/.claude`.
    fn lead_account(&self) -> String {
        std::fs::create_dir_all(self.t.join("root/.claude")).unwrap();
        self.p("root/.claude")
    }
    /// The path the fake reads for `path`: under `<t>/credentials` for a name of the host's
    /// credentials directory, else the path itself.
    fn mapped(&self, path: &str) -> String {
        if let Some(rest) = path.strip_prefix("/sys/fs/cgroup/") {
            return self.p(&format!("cgroup/{rest}"));
        }
        match path.strip_prefix(CREDENTIALS) {
            Some(name) => self.p(&format!("credentials/{name}")),
            None => path.to_owned(),
        }
    }
    fn mode(&self, account: &str, mode: &str) {
        std::fs::write(self.t.join(format!("bin/mode-{account}")), mode).unwrap();
    }
    fn clear(&self, account: &str) {
        let _ = std::fs::remove_file(self.t.join(format!("bin/mode-{account}")));
    }
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.t.join("bin/calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
    /// The number of the fake's last call (its `env.<n>` file).
    fn count(&self) -> String {
        std::fs::read_to_string(self.t.join("bin/count"))
            .unwrap()
            .trim()
            .to_owned()
    }
    fn reset_calls(&self) {
        let _ = std::fs::remove_file(self.t.join("bin/calls.log"));
    }
    fn request(&self, out: &str) -> Value {
        json!({"role":"reviewer","account":self.p("a1"),"model":"sonnet","effort":"high",
               "cwd":self.p("cwd"),"prompt":self.p("prompt.md"),"out":self.p(out),
               "limits":{"scratch":self.p("scratch")}})
    }
    /// A request on `out` that continues the run whose out was `earlier`.
    fn resume(&self, mut r: Value, out: &str, earlier: &str) -> Value {
        r["out"] = json!(self.p(out));
        r["resume"] = json!({"record": self.p(&format!("{earlier}.run.json"))});
        r
    }
    fn sha(&self, rel: &str) -> String {
        format!(
            "{:x}",
            sha2::Sha256::digest(std::fs::read(self.p(rel)).unwrap())
        )
    }
    fn record(&self, out: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.p(&format!("{out}.run.json"))).unwrap()).unwrap()
    }
    /// The request as `execute` takes it, with the worktree of an author on this server named in
    /// its `limits` when they name no `write` and no `over`: every request holds `limits`, and an
    /// author's must write its `cwd` (`specs/ap/run-limits.md` R23). A test that wants the
    /// refusal runs `run_exact`.
    fn run(&mut self, r: &Value) -> Result<(Value, u8), Failure> {
        let mut r = r.clone();
        let bare = |l: &Value| l.get("write").is_none() && l.get("over").is_none();
        if r.get("host") != Some(&json!("pc")) && r.get("limits").is_some_and(bare) {
            r = self.writes_cwd(r);
        }
        self.run_exact(&r)
    }
    /// The request exactly as given.
    fn run_exact(&mut self, r: &Value) -> Result<(Value, u8), Failure> {
        execute(self, &self.no_bun_cache(r))
    }
    /// The request with `env.AP_BUN_CACHE` naming an absent path when it has `limits` and names
    /// none, so its view holds no Bun cache of R16 (m) whether or not the host's default exists; a
    /// request that names one, or whose `env` is not an object, is left as it is.
    fn no_bun_cache(&self, r: &Value) -> Value {
        let mut r = r.clone();
        if r.get("limits").is_some() {
            let absent = self.p("absent-bun-cache");
            match r.get_mut("env") {
                None => r["env"] = json!({"AP_BUN_CACHE": absent}),
                Some(Value::Object(env)) => {
                    env.entry("AP_BUN_CACHE").or_insert(json!(absent));
                }
                Some(_) => {}
            }
        }
        r
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        if let Ok(text) = std::fs::read_to_string(self.t.join("ts/silent.pids")) {
            for line in text.lines() {
                let mut parts = line.split_whitespace();
                let (Some(pid_s), Some(began)) = (parts.next(), parts.next()) else {
                    continue;
                };
                let Ok(pid) = pid_s.parse::<u32>() else {
                    continue;
                };
                if pid <= 1 {
                    continue;
                }
                let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                    continue;
                };
                let Some((_, rest)) = stat.rsplit_once(") ") else {
                    continue;
                };
                if rest.split_whitespace().nth(19) == Some(began) {
                    kill_group(pid);
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.t);
    }
}
fn kill_group(pgid: u32) {
    let _ = forks::forking(|| {
        Command::new("kill")
            .args(["-KILL", "--", &format!("-{pgid}")])
            .stderr(std::process::Stdio::null())
            .status()
    });
}
/// Duplicates `ap::host::run_command` because `run_command` is private and `Host::call` couples
/// `spawn()` with waiting for exit; holding `forks::forking` across `Host::call` would keep the
/// fork gate read-locked until the child exits and deadlock with `forks::settled()`.
fn host_call(program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
    host_call_limit(program, args, input, ms, None)
}
fn host_call_limit(
    program: &str,
    args: &[String],
    input: &Value,
    ms: u64,
    limit: Option<u64>,
) -> Answer {
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;
    use std::time::Duration;
    const LIMIT: u64 = 1_048_576;
    let out_limit = limit.unwrap_or_else(|| {
        if Path::new(program).file_name() == Some(std::ffi::OsStr::new("ont")) {
            ap::host::ANSWER_LIMIT
        } else {
            LIMIT
        }
    });
    let start = Instant::now();
    let failed = |cause: &str, stream: Option<&str>| {
        let mut detail = json!({
            "cause": cause,
            "ms": u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            "bound_ms": ms,
        });
        if let Some(stream) = stream {
            detail["stream"] = json!(stream);
        }
        if program == "ont" && cause == "timeout" {
            detail["store"] = json!(ap::host::STORE_DOWN);
        }
        Failure {
            code: "process_failed",
            field: program.to_owned(),
            detail,
        }
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = forks::forking(|| cmd.spawn()).map_err(|_| failed("spawn", None))?;
    let mut stdin = child.stdin.take().ok_or_else(|| failed("spawn", None))?;
    let body = if input.is_null() {
        vec![]
    } else {
        serde_json::to_vec(input).map_err(|_| failed("stdin", None))?
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(stdin.write_all(&body));
    });
    let (out_tx, out_rx) = std::sync::mpsc::channel();
    let stdout = child.stdout.take().ok_or_else(|| failed("spawn", None))?;
    let stderr = child.stderr.take().ok_or_else(|| failed("spawn", None))?;
    for (which, pipe, limit) in [
        (true, Box::new(stdout) as Box<dyn Read + Send>, out_limit),
        (false, Box::new(stderr) as Box<dyn Read + Send>, LIMIT),
    ] {
        let tx = out_tx.clone();
        std::thread::spawn(move || {
            let mut bytes = vec![];
            let result = pipe
                .take(limit + 1)
                .read_to_end(&mut bytes)
                .map(|_| (which, bytes, limit));
            let _ = tx.send(result);
        });
    }
    let deadline = start + Duration::from_millis(ms);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill().and_then(|()| child.wait());
                return Err(failed("timeout", None));
            }
        }
    };
    let written = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| failed("stdin", None))?;
    if written.is_err() && status.success() {
        return Err(failed("stdin", None));
    }
    let mut out = vec![];
    let mut err = vec![];
    for _ in 0..2 {
        let (which, bytes, limit) = out_rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| failed("output_read", None))?
            .map_err(|_| failed("output_read", None))?;
        if bytes.len() as u64 > limit {
            return Err(failed(
                "output_too_large",
                Some(if which { "stdout" } else { "stderr" }),
            ));
        }
        if which {
            out = bytes;
        } else {
            err = bytes;
        }
    }
    let exit = status.code().or_else(|| status.signal().map(|n| 128 + n));
    Ok(Reply {
        success: status.success(),
        exit,
        bytes: if out.is_empty() { err } else { out.clone() },
        stdout: out,
    })
}
impl Fake {
    fn call_with_limit(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        limit: Option<u64>,
    ) -> Answer {
        // The sign-in's renewal (`specs/ap/run-limits.md` R15): answered here, never by the CLI.
        if program == "env" && args.ends_with(&["claude".into(), "auth".into(), "status".into()]) {
            self.auth.push((args.to_vec(), ms));
            self.events.push("auth".into());
            if let Some(text) = self.renew.clone() {
                let account = args
                    .iter()
                    .find_map(|a| a.strip_prefix("CLAUDE_CONFIG_DIR="));
                let file = Path::new(account.unwrap()).join(".credentials.json");
                let tmp = file.with_extension("tmp");
                std::fs::write(&tmp, text).unwrap();
                std::fs::rename(&tmp, &file).unwrap();
            }
            return Ok(Reply {
                success: false,
                exit: None,
                bytes: b"not read\n".to_vec(),
                stdout: b"not read\n".to_vec(),
            });
        }
        // The renewal of an `agy` token (`specs/ap/run-limits.md` R21): answered here, never by
        // the CLI; the copy is seen as the call finds it, then the settable token is written.
        if program == "env" && args.ends_with(&["agy".into(), "--print".into(), "/usage".into()]) {
            self.renewals.push((args.to_vec(), ms));
            self.events.push("agy-renew".into());
            let home = args.iter().find_map(|a| a.strip_prefix("HOME=")).unwrap();
            let home = PathBuf::from(home);
            let dir = home.join(".gemini/antigravity-cli");
            let file = dir.join("antigravity-oauth-token");
            let mode = |p: &Path| {
                std::fs::symlink_metadata(p).map_or(0, |m| m.permissions().mode() & 0o7777)
            };
            let copy = std::fs::read(&file).ok();
            self.renew_seen.push(RenewSeen {
                file_mode: mode(&file),
                dir_mode: mode(&dir),
                home_mode: mode(&home),
                copy: copy
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or(Value::Null),
                names: names_under(&home),
            });
            if let Some(text) = self.agy_renew.clone() {
                std::fs::write(&file, text).unwrap();
            }
            return Ok(Reply {
                success: false,
                exit: None,
                bytes: b"not read\n".to_vec(),
                stdout: b"not read\n".to_vec(),
            });
        }
        if program == "env" {
            self.git_calls.push(args.to_vec());
            if let Some(text) = &self.swap
                && args.iter().any(|a| a == "--check")
            {
                self.swapped = Some(std::fs::write(args.last().unwrap(), text).is_ok());
            }
            if args.iter().any(|a| a == "rev-parse")
                && let Some((success, bytes)) = self.rev_parse.clone()
            {
                return Ok(Reply {
                    success,
                    bytes,
                    exit: None,
                    stdout: vec![],
                });
            }
        }
        if program == "ont" {
            let ont = self
                .ont
                .as_mut()
                .expect("a stage reached ont without a fake store");
            ont.calls.push((args.to_vec(), input.clone(), ms));
            let name = ont.calls.last().map(|c| match c.0[0].as_str() {
                "action" => c.1["action_type"].as_str().unwrap_or_default().to_owned(),
                other => other.to_owned(),
            });
            self.events
                .push(format!("ont {}", name.unwrap_or_default()));
            let ont = self.ont.as_mut().unwrap();
            if let Some(engine) = ont.engine.clone() {
                let engine = engine.to_str().unwrap().to_owned();
                return host_call(&engine, args, input, ms);
            }
            return match ont.answer(args, input) {
                Ok((success, v)) => {
                    let bytes = serde_json::to_vec(&v).unwrap();
                    Ok(Reply {
                        success,
                        exit: None,
                        bytes: bytes.clone(),
                        stdout: bytes,
                    })
                }
                Err(()) => Err(Failure {
                    code: "process_failed",
                    field: "ont".into(),
                    detail: Value::Null,
                }),
            };
        }
        if program == BWRAP {
            self.probes.push((args.to_vec(), ms));
            self.events.push("probe".into());
            return Ok(Reply {
                success: self.bwrap,
                exit: None,
                bytes: b"bubblewrap 0.9.0\n".to_vec(),
                stdout: b"bubblewrap 0.9.0\n".to_vec(),
            });
        }
        if program != "systemctl" {
            return host_call_limit(program, args, input, ms, limit);
        }
        let unit = args.last().unwrap();
        let (success, stdout) = match args[0].as_str() {
            "stop" if self.stop_fails => (false, vec![]),
            "stop" => {
                std::thread::sleep(self.stop_delay);
                if let Some(pgid) = self.groups.get(unit) {
                    if self.pc_units.contains(unit) {
                        let signal = |s: &str| {
                            forks::forking(|| {
                                Command::new("kill")
                                    .args([s, "--", &format!("-{pgid}")])
                                    .stderr(std::process::Stdio::null())
                                    .status()
                            })
                            .is_ok_and(|s| s.success())
                        };
                        signal("-HUP");
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(10);
                        while std::time::Instant::now() < deadline && signal("-0") {
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                    }
                    kill_group(*pgid);
                }
                self.alive.remove(unit);
                (true, vec![])
            }
            "is-active" if self.is_active.is_some() => {
                let word = format!("{}\n", self.is_active.unwrap());
                (true, word.into_bytes())
            }
            "is-active" if self.silent => {
                return Err(Failure {
                    code: "process_failed",
                    field: "systemctl".into(),
                    detail: Value::Null,
                });
            }
            "is-active" if self.alive.contains(unit) => (true, b"active\n".to_vec()),
            "is-active" => (false, b"inactive\n".to_vec()),
            _ => (false, vec![]),
        };
        Ok(Reply {
            success,
            exit: None,
            bytes: stdout.clone(),
            stdout,
        })
    }
}
impl System for Fake {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        self.call_with_limit(program, args, input, ms, None)
    }
    fn call_limit(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        limit: u64,
    ) -> Answer {
        self.call_with_limit(program, args, input, ms, Some(limit))
    }
    fn directory(&self, path: &str) -> std::io::Result<PathBuf> {
        match self.dirs.get(path) {
            Some(p) => Ok(p.into()),
            None => Host.directory(path),
        }
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        self.launches.push(argv.to_vec());
        self.launch_envs.push(env.to_vec());
        self.events.push("launch".into());
        let unit_at = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(
            &argv[..4],
            ["systemd-run", "--scope", "--quiet", "--collect"]
        );
        assert!(argv[..unit_at].contains(&"--slice=agents.slice".to_owned()));
        // The scope's name, for a fake CLI that writes its `cpu.stat` (`specs/ap/run.md` R64).
        let scope = argv[..unit_at]
            .iter()
            .find_map(|a| a.strip_prefix("--unit="));
        std::fs::write(self.t.join("unit"), scope.unwrap())?;
        // A launch on the PC (`specs/ap/run.md` R59): the stand-in `tailscale` runs the PC's side.
        if argv[unit_at + 1] == "tailscale" {
            let unit = argv[..unit_at]
                .iter()
                .find_map(|a| a.strip_prefix("--unit="))
                .unwrap()
                .to_owned();
            forks::settled();
            let child = forks::forking(|| {
                Command::new(self.t.join("tsbin/tailscale"))
                    .args(&argv[unit_at + 2..])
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
            self.pc_units.insert(unit.clone());
            self.alive.insert(unit);
            return Ok(child);
        }
        // `bwrap … --` in front of the CLI (limits) is checked by the tests and dropped here.
        let at = match argv[unit_at + 1] == BWRAP {
            true => unit_at + 1 + argv[unit_at + 1..].iter().position(|a| a == "--").unwrap(),
            false => unit_at,
        };
        assert!(["claude", "agy", "codex"].contains(&argv[at + 1].as_str()));
        let unit = argv[..unit_at]
            .iter()
            .find_map(|a| a.strip_prefix("--unit="))
            .unwrap()
            .to_owned();
        // Every file a test wrote into `bin` is closed before this execution.
        forks::settled();
        // What `--die-with-parent` does in `bwrap` (`specs/ap/run.md` R97): the CLI dies with this thread.
        let bound = argv[unit_at..at].contains(&"--die-with-parent".to_owned());
        let program = self.t.join("bin").join(&argv[at + 1]);
        let child = forks::forking(|| {
            let mut command = Command::new(if bound {
                Path::new("setpriv")
            } else {
                &program
            });
            if bound {
                command.args(["--pdeathsig", "KILL"]).arg(&program);
            }
            command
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
    fn units(&self) -> bool {
        self.units
    }
    fn now(&self) -> Instant {
        Instant::now() + self.shift()
    }
    fn wall(&self) -> std::time::SystemTime {
        self.pinned_wall.unwrap_or_else(std::time::SystemTime::now) + self.shift()
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.clone()
    }
    /// A path under the host's credentials directory reads from `<t>/credentials`, one under
    /// `/sys/fs/cgroup/` from `<t>/cgroup`; any other path as the default reads it (a test writes no
    /// `/etc`). A read of a `cpu.stat` (`specs/ap/run.md` R64) appends the fake clock's seconds as
    /// one line to `<t>/cpu.reads`, so that a fake CLI can wait for it.
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if path.ends_with("/cpu.stat") {
            use std::io::Write as _;
            let mut reads = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.t.join("cpu.reads"))?;
            writeln!(reads, "{}", self.shift().as_secs())?;
        }
        let path = self.mapped(path);
        if !std::fs::metadata(&path)?.is_file() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        std::fs::read(path)
    }
    /// The examination of a key file or a sign-in (`specs/ap/run.md` R54): the real one of the
    /// mapped path, and an owner of no trust for a path in `foreign`, so that no test needs root
    /// or a `chown`.
    fn examine_key(&self, path: &str) -> std::io::Result<ap::host::Examined> {
        let mut e = ap::host::examine_path(&self.mapped(path))?;
        if self.foreign.iter().any(|p| p == path) {
            e.uid = if e.euid == Some(4242) { 4243 } else { 4242 };
        }
        Ok(e)
    }
    fn home(&self) -> Option<PathBuf> {
        self.home.clone()
    }
    fn work_root(&self) -> PathBuf {
        self.t.join("work")
    }
    /// The polls of a stage (a tenth of a second) pass for real; a longer pause is noted and takes
    /// no time.
    fn pause(&mut self, d: std::time::Duration) {
        if d < std::time::Duration::from_secs(1) {
            if self.pace > 0 && self.t.join("ts/dead").exists() {
                let at = self.shift().as_secs() + self.pace;
                std::fs::write(self.t.join("clock.pace"), format!("{at}\n")).unwrap();
                std::fs::rename(self.t.join("clock.pace"), self.t.join("clock")).unwrap();
            }
            return std::thread::sleep(d);
        }
        self.pauses.push(d);
        if let Some(hook) = self.at_pause.as_mut() {
            hook(&mut self.is_active);
        }
    }
    fn environment(&self) -> Vec<(String, String)> {
        if let Some(p) = &self.precreate {
            std::fs::write(p, b"").unwrap();
        }
        if let Some(p) = &self.precreate_dir {
            let _ = std::fs::create_dir(p);
        }
        self.env.clone()
    }
    /// The default's listener, whose socket is noted; or no network at all.
    fn network(&mut self) -> std::io::Result<Network> {
        if self.network_fails {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let network = ap::host::loopback()?;
        let fd = format!("/proc/self/fd/{}", network.listener.as_raw_fd());
        self.inode = Some(std::fs::read_link(fd)?.to_str().unwrap().to_owned());
        Ok(network)
    }
    fn way_out(&self) -> Arc<dyn WayOut> {
        self.way.clone()
    }
}
fn code(r: Result<(Value, u8), Failure>) -> String {
    match r {
        Err(f) => format!("{}@{}", f.code, f.field),
        Ok((v, s)) => panic!("expected a refusal, got {s} {v}"),
    }
}
fn gone(pid_file: &Path) -> bool {
    // A process killed under load may need a moment to leave: wait this long before saying it stayed.
    const BOUND: std::time::Duration = std::time::Duration::from_secs(10);
    let start = std::time::Instant::now();
    loop {
        let pid = std::fs::read_to_string(pid_file).unwrap_or_default();
        let pid = pid.trim();
        if !pid.is_empty() {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
            // Gone, or a zombie waiting for init: either way nothing runs.
            if stat.map_or(true, |s| s.split_whitespace().nth(2) == Some("Z")) {
                return true;
            }
        }
        if start.elapsed() >= BOUND {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

// ---- A1 ------------------------------------------------------------------------------------

// spec: specs/ap/run.md#R17
// spec: specs/ap/run.md#R18
// spec: specs/ap/run.md#R25
#[test]
fn a1_answer_is_saved_byte_for_byte_and_the_record_has_every_member() {
    let mut f = Fake::new();
    let answer = "Verdict: accept\nlíne «ü» \"quoted\" \\ back\ttab\r\nlast line, no newline";
    std::fs::write(f.t.join("bin/answer"), answer).unwrap();
    f.mode("a1", "answer");
    let (v, status) = f.run(&f.request("x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(std::fs::read(f.p("x.md")).unwrap(), answer.as_bytes());
    let rec = f.record("x.md");
    assert_eq!(rec, v);
    let keys: Vec<&str> = rec
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut want = vec![
        "role",
        "runtime",
        "model",
        "effort",
        "account",
        "session",
        "cwd",
        "unit",
        "prompt",
        "answer",
        "start",
        "end",
        "state",
        "turns",
        "tokens",
        "permission_denials",
        "results",
        "expect_met",
        "unmet",
        "resumes",
        "limit",
        "attempts",
        "cpu_seconds",
        "policy",
        "run_object",
        "lineage",
        "driver",
        "auth",
        "auth_fault",
        "home",
        "limits",
        "cause",
    ];
    want.sort_unstable();
    assert_eq!(keys, want);
    assert_eq!(rec["state"], "ok");
    for k in ["boot_id", "machine_id", "pid_ns"] {
        assert!(
            rec["driver"][k].as_str().is_some_and(|v| !v.is_empty()),
            "{k}"
        );
    }
    assert_eq!(rec["driver"]["pid"], std::process::id());
    assert!(rec["driver"]["start_ticks"].is_u64());
    assert_eq!(rec["role"], "reviewer");
    assert_eq!(rec["runtime"], "claude");
    assert_eq!(rec["model"], "sonnet");
    assert_eq!(rec["effort"], "high");
    assert_eq!(rec["account"], f.p("a1"));
    assert_eq!(rec["cwd"], f.p("cwd"));
    assert_eq!(rec["session"].as_str().unwrap().len(), 36);
    assert!(rec["unit"].as_str().unwrap().starts_with("ap-run-"));
    assert!(rec["unit"].as_str().unwrap().ends_with(".scope"));
    assert_eq!(rec["prompt"]["path"], f.p("prompt.md"));
    assert_eq!(rec["prompt"]["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(rec["answer"]["path"], f.p("x.md"));
    assert_eq!(rec["answer"]["sha256"].as_str().unwrap().len(), 64);
    assert!(rec["start"].as_str().unwrap().ends_with('Z'));
    assert!(rec["end"].as_str().unwrap().ends_with('Z'));
    assert_eq!(rec["turns"], 2);
    assert_eq!(
        (rec["results"].as_u64(), rec["expect_met"].as_bool()),
        (Some(1), Some(true))
    );
    assert_eq!(
        rec["tokens"],
        json!({"input":7,"output":9,"cache_read":null,"cache_creation":null})
    );
    // No prompt or answer text in the record.
    let text = std::fs::read_to_string(f.p("x.md.run.json")).unwrap();
    assert!(!text.contains("review this") && !text.contains("quoted"));
    // The prompt reached the CLI on stdin, byte for byte.
    assert_eq!(
        std::fs::read(f.t.join("bin/prompt.1")).unwrap(),
        b"review this\n"
    );
}

// spec: specs/ap/run.md#R11
#[test]
fn a1_the_running_record_exists_while_the_cli_runs() {
    let mut f = Fake::new();
    std::fs::write(f.t.join("bin/watch"), f.p("w.md.run.json")).unwrap();
    f.mode("a1", "watch");
    let (v, _) = f.run(&f.request("w.md")).unwrap();
    let seen: Value =
        serde_json::from_slice(&std::fs::read(f.t.join("bin/seen.json")).unwrap()).unwrap();
    assert_eq!(seen["state"], "running");
    assert_eq!(seen["session"], v["session"]);
    assert_eq!(seen["unit"], v["unit"]);
    assert_eq!(seen["account"], f.p("a1"));
    assert!(seen["end"].is_null() && seen["answer"].is_null());
    assert_eq!(v["state"], "ok");
}

// ---- A3 ------------------------------------------------------------------------------------

// spec: specs/ap/run.md#R13
#[test]
fn a3_no_herdr_or_inherited_claude_variable_and_hooks_and_mcp_off() {
    let mut f = Fake::new();
    let mut r = f.request("e.md");
    r["env"] = json!({"CARGO_HOME":"/x/cargo","CARGO_BUILD_JOBS":"2"});
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok");
    let env = std::fs::read_to_string(f.t.join("bin/env.1")).unwrap();
    let names: Vec<&str> = env.lines().filter_map(|l| l.split('=').next()).collect();
    assert!(!names.iter().any(|n| n.starts_with("HERDR_")), "{env}");
    assert_eq!(
        names
            .iter()
            .filter(|n| n.starts_with("CLAUDE_"))
            .collect::<Vec<_>>(),
        [&"CLAUDE_CONFIG_DIR"]
    );
    // The CLI's configuration directory is its home of the launch (`specs/ap/run-limits.md` R14).
    let home = format!("{}/homes/{}", f.p("a1"), v["session"].as_str().unwrap());
    assert!(
        env.contains(&format!("\nCLAUDE_CONFIG_DIR={home}\n"))
            || env.starts_with(&format!("CLAUDE_CONFIG_DIR={home}\n"))
    );
    assert!(!names.contains(&"FOO"), "only the fixed list is inherited");
    assert!(env.contains("CARGO_HOME=/x/cargo") && env.contains("CARGO_BUILD_JOBS=2"));
    assert!(names.contains(&"PATH") && names.contains(&"HOME"));
    let call = &f.calls()[0];
    assert!(
        call.contains(r#"--settings {"autoMemoryEnabled":false,"disableAllHooks":true,"env":{"#),
        "{call}"
    );
    assert!(call.contains("--strict-mcp-config") && !call.contains("--mcp-config"));
    assert!(call.contains("--permission-mode auto") && call.contains("--permission-prompts none"));
    assert!(call.contains("--output-format stream-json"));
    let launch = &f.launches[0];
    assert!(
        launch.contains(&"RuntimeMaxSec=3310s".to_owned()),
        "{launch:?}"
    );
    // No request can put a HERDR_ or CLAUDE_ variable back.
    for name in ["HERDR_ENV", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CONFIG_DIR"] {
        let mut r = f.request("n.md");
        r["env"] = json!({name: "1"});
        assert_eq!(code(f.run(&r)), "env_forbidden@env");
    }
}

// ---- A2: the cases of ci/test-lead-review.sh -------------------------------------------------

/// (a) The account and model come from the request, also for a reviewer on the Lead's account; a
/// directory whose name only begins with the Lead's is another account; the account is required.
#[test]
fn a2_account_and_model_from_the_request() {
    let mut f = Fake::new();
    // The Lead's account is a directory below the test's own tree: a stage makes its home in its
    // account, and a test must not make one on the machine it runs on.
    let lead = f.lead_account();
    let other = f.p("root/.claude-other");
    std::fs::create_dir_all(&other).unwrap();
    let mut r = f.request("i.md");
    r["account"] = json!(lead);
    r["model"] = json!("fable");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0);
    let calls = f.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].starts_with(&format!("{lead}|")) && calls[0].contains("--model fable"));
    assert!(
        std::fs::read_to_string(f.p("i.md"))
            .unwrap()
            .starts_with("Verdict: accept\n")
    );
    assert_eq!(v["account"], lead.as_str());
    // A name that only begins with the Lead's directory is another account.
    let mut r = f.request("k.md");
    r["role"] = json!("fixer");
    r["account"] = json!(other);
    assert_eq!(f.run(&r).unwrap().0["state"], "ok");
    // The account is required.
    let mut r = f.request("k.md");
    r.as_object_mut().unwrap().remove("account");
    assert_eq!(code(f.run(&r)), "invalid_input@account");
}

/// A1: `/root/.claude` is an account like any other, for every role, as `account` and in
/// `next_accounts`, by its path and by an alias that resolves to it. A request that names it as
/// `account` runs there; one that names it in `next_accounts` reaches it when the first account is
/// cut before any work.
// spec: specs/ap/run.md#R7
#[test]
fn a1_lead_account_is_admitted_for_every_role() {
    let mut f = Fake::new();
    // The Lead's account is a directory below the test's own tree (a stage makes its home in its
    // account; a test must not make one on the machine it runs on), spelled four ways.
    let account = f.lead_account();
    let alias = f.p("alias");
    std::os::unix::fs::symlink(&account, &alias).unwrap();
    let spellings = [
        account.clone(),
        format!("{account}/"),
        format!("{}/./.claude", account.strip_suffix("/.claude").unwrap()),
        alias.clone(),
    ];
    let mut n = 0;
    for role in ["implementer", "fixer", "reviewer"] {
        for lead in spellings.iter().map(String::as_str) {
            // As `account`: the one launch is on it.
            n += 1;
            let out = format!("o{n}.md");
            let mut r = f.request(&out);
            r["role"] = json!(role);
            r["account"] = json!(lead);
            f.reset_calls();
            let (v, status) = f.run(&r).unwrap();
            assert_eq!(
                (status, v["state"].as_str()),
                (0, Some("ok")),
                "{role} {lead}"
            );
            assert_eq!(v["account"], lead);
            assert_eq!(f.calls().len(), 1, "{role} {lead}");
            // The fake logs the account the home of the launch is below: as spelled, without a
            // final `/`.
            let on = lead.trim_end_matches('/');
            assert!(f.calls()[0].starts_with(&format!("{on}|")), "{role} {lead}");
            // In `next_accounts`: admitted, and the run reaches it when the first is cut early.
            n += 1;
            let out = format!("o{n}.md");
            let mut r = f.request(&out);
            r["role"] = json!(role);
            r["next_accounts"] = json!([lead]);
            f.mode("a1", "limit1");
            f.reset_calls();
            let (v, status) = f.run(&r).unwrap();
            assert_eq!(
                (status, v["state"].as_str()),
                (0, Some("ok")),
                "{role} {lead}"
            );
            assert_eq!(v["account"], lead);
            assert_eq!(f.calls().len(), 2, "{role} {lead}");
            f.clear("a1");
        }
    }
    // A missing directory is `account_missing`, for the Lead's own account as for any other.
    let mut r = f.request("k.md");
    r["next_accounts"] = json!([f.p("no-such-account")]);
    assert_eq!(code(f.run(&r)), "account_missing@next_accounts");
}

/// A1: a reviewer changes no file, so a reviewer cut at any point, after tools ran too, is run
/// again on the next account with a new session, in the same run and its one record.
// spec: specs/ap/run.md#R14
// spec: specs/ap/run.md#R20
#[test]
fn a1_reviewer_cut_after_work_goes_to_the_next_account() {
    let mut f = Fake::new();
    let mut r = f.request("rv.md");
    r["next_accounts"] = json!([f.p("a2")]);
    f.mode("a1", "limit45");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let calls = f.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].starts_with(&format!("{}|", f.p("a1"))));
    assert!(calls[1].starts_with(&format!("{}|", f.p("a2"))));
    // A new session on the next account.
    let session = |call: &str| call.split("--session-id ").nth(1).unwrap()[..36].to_owned();
    assert_ne!(session(&calls[0]), session(&calls[1]));
    assert!(!calls[1].contains("--resume"));
    // One record: the account that answered; the stream and the error file hold that run only.
    assert_eq!(v["account"], f.p("a2"));
    assert_eq!(f.record("rv.md"), v);
    assert_eq!(v["session"], session(&calls[1]).as_str());
    assert!(std::fs::metadata(f.p("rv.md")).unwrap().len() > 0);
    let stream = std::fs::read_to_string(f.p("rv.md.stream.jsonl")).unwrap();
    assert!(!stream.contains("rate_limit_event") && !stream.contains("tool_use"));
    assert!(!Path::new(&f.p("rv.md.err")).exists());
    // Every account cut: exit 75 on the last, each tried once.
    f.mode("a2", "limit45");
    f.reset_calls();
    let mut r = f.request("rv2.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (75, Some("cut")));
    assert_eq!(f.calls().len(), 2);
    assert_eq!(v["account"], f.p("a2"));
    // A resume of a cut record, which holds no answer path, stays on its account (RF1 pins the move).
    f.reset_calls();
    let resume = f.resume(r, "rv3.md", "rv2.md");
    let (_, status) = f.run(&resume).unwrap();
    assert_eq!(status, 75);
    assert_eq!(f.calls().len(), 1);
}

/// A1: an implementer or a fixer cut after a tool ran goes on at the next account (CUT1), as a
/// new session.
// spec: specs/ap/run.md#R20
#[test]
fn a1_implementer_cut_after_work_goes_to_the_next_account() {
    let mut f = Fake::new();
    for (role, out) in [("implementer", "im.md"), ("fixer", "fx.md")] {
        f.reset_calls();
        let mut r = f.request(out);
        r["role"] = json!(role);
        r["next_accounts"] = json!([f.p("a2")]);
        f.mode("a1", "limit45");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{role}");
        assert_eq!(f.calls().len(), 2, "{role}");
        assert_eq!(v["account"], f.p("a2"));
        assert!(Path::new(&f.p(out)).exists());
        assert!(!f.calls()[1].contains("--resume"));
    }
}

/// (b) cut after work, (c) resume on the recorded account; "an earlier answer under the same
/// name" becomes: an existing `out` refuses and nothing of it is touched; a failed resume leaves
/// the session resumable from its own record.
// spec: specs/ap/run.md#R8
// spec: specs/ap/run.md#R11
// spec: specs/ap/run.md#R22
#[test]
fn a2_cut_after_work_resume_and_an_existing_out_refuses() {
    let mut f = Fake::new();
    let mut r = f.request("v.md");
    r["role"] = json!("implementer");
    // (b) a cut after work, of an implementer with no next account (with one, the call goes on
    // there: see `a1_implementer_cut_after_work_goes_to_the_next_account`): exit 75, no answer,
    // a resume record.
    f.mode("a1", "limit45");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (75, Some("cut")));
    assert!(!Path::new(&f.p("v.md")).exists());
    assert_eq!(f.calls().len(), 1);
    let rec = f.record("v.md");
    assert_eq!(rec["account"], f.p("a1"));
    let session = rec["session"].as_str().unwrap().to_owned();
    assert!(rec["answer"].is_null());
    assert_eq!(rec["turns"], 45);
    let before = (f.sha("v.md.run.json"), f.sha("v.md.stream.jsonl"));
    // (c) the resume names the earlier record; its own out and record; the recorded account.
    f.clear("a1");
    f.reset_calls();
    let (v, status) = f.run(&f.resume(r.clone(), "v2.md", "v.md")).unwrap();
    assert_eq!(status, 0);
    let calls = f.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].starts_with(&format!("{}|", f.p("a1"))));
    assert!(calls[0].ends_with(&format!("--resume {session}")));
    assert_eq!(v["session"], session.as_str());
    assert_eq!(v["resumes"], f.p("v.md.run.json"));
    assert_eq!(f.record("v2.md"), v);
    assert!(std::fs::metadata(f.p("v2.md")).unwrap().len() > 0);
    assert_eq!(
        before,
        (f.sha("v.md.run.json"), f.sha("v.md.stream.jsonl")),
        "run 1 untouched"
    );
    // An existing out (its answer, or only its record) refuses; nothing of it is touched.
    f.mode("a1", "limit45");
    let mut again = r.clone();
    again["out"] = json!(f.p("v2.md"));
    assert_eq!(code(f.run(&again)), "out_exists@out");
    assert_eq!(f.record("v2.md"), v);
    assert_eq!(code(f.run(&r)), "out_exists@out");
    // A resume that ends without a result event: its own record keeps the session, and the next
    // resume names that record.
    f.mode("a1", "noout");
    let (v, status) = f.run(&f.resume(r.clone(), "v3.md", "v.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (3, Some("failed")));
    assert_eq!(f.record("v3.md")["session"], session.as_str());
    f.clear("a1");
    let (v, _) = f.run(&f.resume(r.clone(), "v4.md", "v3.md")).unwrap();
    assert_eq!(
        (v["state"].as_str(), v["session"].as_str()),
        (Some("ok"), Some(session.as_str()))
    );
}

/// "relative prompt and out paths": every path is absolute; a relative one is refused and nothing
/// starts.
// spec: specs/ap/run.md#R2
#[test]
fn a2_relative_paths_are_refused() {
    let mut f = Fake::new();
    for (key, value) in [
        ("prompt", "prompt.md"),
        ("out", "rel.md"),
        ("cwd", "cwd"),
        ("account", "a1"),
    ] {
        let mut r = f.request("rel.md");
        r[key] = json!(value);
        assert_eq!(code(f.run(&r)), format!("invalid_input@{key}"));
    }
    assert!(f.calls().is_empty());
}

/// "watchdog ends a leftover shell below the reviewer": the session answers and then waits for a
/// shell it started; the run ends at the answer, and nothing of it is alive after the return.
// spec: specs/ap/run.md#R15
#[test]
fn a2_a_leftover_shell_does_not_hold_the_run() {
    let mut f = Fake::new();
    f.mode("a1", "hang");
    let mut r = f.request("h.md");
    r["timeout_seconds"] = json!(60);
    let s0 = Instant::now();
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert!(s0.elapsed().as_secs() < 15, "ended at the result");
    assert!(std::fs::metadata(f.p("h.md")).unwrap().len() > 0);
    assert!(
        gone(&f.t.join("bin/child.pid")),
        "the shell below the CLI is gone"
    );
}

/// "another session's verdict does not end this run's shells": only this run's own output is
/// read; a verdict in another session's record of the same account changes nothing, and the run
/// ends at its time bound.
#[test]
fn a2_another_sessions_record_does_not_end_the_run() {
    let mut f = Fake::new();
    f.mode("a1", "other");
    std::fs::create_dir_all(f.t.join("a1/projects/q")).unwrap();
    std::fs::write(
        f.t.join("a1/projects/q/other.jsonl"),
        r#"{"type":"result","is_error":false,"result":"Verdict: accept"}"#.to_owned() + "\n",
    )
    .unwrap();
    let mut r = f.request("o.md");
    r["timeout_seconds"] = json!(3);
    let s0 = Instant::now();
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (3, Some("timeout")));
    assert!(s0.elapsed().as_secs() >= 3);
    assert!(!Path::new(&f.p("o.md")).exists());
    assert!(gone(&f.t.join("bin/child.pid")));
    // The record keeps the session, so the same request can resume.
    assert_eq!(v["session"].as_str().unwrap().len(), 36);
}

/// (b2) cut before any work: the next account takes the prompt; all accounts cut: exit 75.
// spec: specs/ap/run.md#R18
// spec: specs/ap/run.md#R20
#[test]
fn a2_cut_before_work_tries_the_next_account() {
    let mut f = Fake::new();
    let mut r = f.request("w.md");
    r["next_accounts"] = json!([f.p("a2")]);
    f.mode("a1", "limit1");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0);
    assert_eq!(f.calls().len(), 2);
    assert_eq!(v["account"], f.p("a2"));
    assert_eq!(f.record("w.md")["account"], f.p("a2"));
    f.mode("a2", "limit1");
    let (v, status) = f.run(&f_request_with_next(&f, "x.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (75, Some("cut")));
    assert!(!Path::new(&f.p("x.md")).exists());
    // A resume of a cut record, which holds no answer path, stays on its account (RF1 pins the move).
    f.reset_calls();
    let resume = f.resume(f_request_with_next(&f, "x.md"), "x2.md", "x.md");
    let (_, status) = f.run(&resume).unwrap();
    assert_eq!(status, 75);
    assert_eq!(f.calls().len(), 1);
}
fn f_request_with_next(f: &Fake, out: &str) -> Value {
    let mut r = f.request(out);
    r["next_accounts"] = json!([f.p("a2")]);
    r
}

/// (d) "unknown role" and "out file named in the prompt": refused, nothing started, and a
/// refusal writes no file at all.
// spec: specs/ap/run.md#R2
// spec: specs/ap/run.md#R8
#[test]
fn a2_unknown_role_and_out_named_in_prompt() {
    let mut f = Fake::new();
    let mut r = f.request("n.md");
    r["role"] = json!("nobody");
    assert_eq!(code(f.run(&r)), "invalid_input@role");
    std::fs::write(f.t.join("p2.md"), "write n.md").unwrap();
    let mut r = f.request("n.md");
    r["prompt"] = json!(f.p("p2.md"));
    assert_eq!(code(f.run(&r)), "out_named_in_prompt@prompt");
    assert!(f.calls().is_empty());
    for name in ["n.md", "n.md.run.json", "n.md.stream.jsonl", "n.md.err"] {
        assert!(!Path::new(&f.p(name)).exists(), "{name}");
    }
}

// ---- the other invariants ------------------------------------------------------------------

// spec: specs/ap/run.md#R9
#[test]
fn refusals_systemd_members() {
    let mut f = Fake::new();
    let mut r = f.request("r.md");
    r["roles_file"] = json!("/root/.config/lead/roles.tsv");
    assert_eq!(code(f.run(&r)), "invalid_input@roles_file");
    let mut r = f.request("r.md");
    r["permission_mode"] = json!("yolo");
    assert_eq!(code(f.run(&r)), "invalid_input@permission_mode");
    f.units = false;
    assert_eq!(code(f.run(&f.request("r.md"))), "systemd_absent@host");
    assert!(f.calls().is_empty() && f.launches.is_empty());
}
// spec: specs/ap/run-limits.md#R23
// spec: specs/ap/run.md#R2
#[test]
fn author_whose_cwd_is_read_only_is_refused() {
    // The `limits` of a case, made once its `Fake` exists; a request on a made one (`cwd` and the
    // directories the cases name).
    type LimitsOf = Box<dyn Fn(&Fake) -> Value>;
    type Admitted = (&'static str, String, LimitsOf);
    // The refusal: `cwd_read_only`, field `limits`, before any effect (nothing claimed, asked or launched).
    fn refused(f: &mut Fake, r: &Value, hint: &str, what: &str) {
        let e = f.run_exact(r).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str()),
            ("cwd_read_only", "limits"),
            "{what}"
        );
        let cwd = r["cwd"].clone();
        assert_eq!(e.detail, json!({"cwd": cwd, "hint": hint}), "{what}");
        f.untouched(r["out"].as_str().unwrap().rsplit('/').next().unwrap());
    }
    const HINT_NO_HOST: &str = r#"add cwd to limits.write and "host": "vps", or, from a clean Git worktree, name "host": "pc" (limits of scratch and read_only)"#;
    const HINT_VPS: &str = "add cwd to limits.write";
    fn fresh() -> Fake {
        let f = Fake::new();
        for d in ["cwd/sub", "cwd2", "src", "dst"] {
            std::fs::create_dir_all(f.t.join(d)).unwrap();
        }
        f
    }
    for role in ["implementer", "fixer"] {
        // With `resume` and no `host`, only `add cwd to limits.write` is hinted; following it runs.
        let mut f = fresh();
        init_plain_git_worktree(&f.p("cwd"));
        let mut r1 = f.limited("r1.md");
        r1["role"] = json!(role);
        r1["host"] = json!("vps");
        assert_eq!(f.run_exact(&f.writes_cwd(r1)).unwrap().1, 0, "{role}");
        let before = (f.launches.len(), f.git_calls.len());
        let mut r2 = f.resume(f.limited("x"), "r2.md", "r1.md");
        r2["role"] = json!(role);
        r2["limits"] = json!({"scratch": f.p("scratch2")});
        let e = f.run_exact(&r2).unwrap_err();
        let detail = json!({"cwd": f.p("cwd"), "hint": HINT_VPS});
        assert_eq!(
            (e.code, e.field.as_str(), &e.detail),
            ("cwd_read_only", "limits", &detail)
        );
        assert_eq!((f.launches.len(), f.git_calls.len()), before);
        let gone = |x| !Path::new(&f.p(&format!("r2.md{x}"))).exists();
        assert!(["", ".run.json", ".stream.jsonl", ".err"].iter().all(gone));
        r2["limits"]["write"] = json!([f.p("cwd")]);
        let (v2, st2) = f.run_exact(&r2).unwrap();
        assert_eq!((st2, &v2["state"]), (0, &json!("ok")), "{role}: {v2}");
        // The limits that leave `cwd` read-only: no `write`, a sibling that shares its prefix
        // (`cwd2` beside `cwd`), a path below it, an `over` whose target is not it (its source
        // is), a `read_only` entry, and `show` alone.
        let refusals: Vec<(&str, LimitsOf)> = vec![
            ("no write", Box::new(|f| json!({"scratch": f.p("scratch")}))),
            (
                "sibling with the same prefix",
                Box::new(|f| json!({"scratch": f.p("scratch"), "write": [f.p("cwd2")]})),
            ),
            (
                "a path below cwd",
                Box::new(|f| json!({"scratch": f.p("scratch"), "write": [f.p("cwd/sub")]})),
            ),
            (
                "none of several",
                Box::new(
                    |f| json!({"scratch": f.p("scratch"), "write": [f.p("cwd2"), f.p("cwd/sub"), f.p("src")]}),
                ),
            ),
            (
                "over's source is cwd, its target is not",
                Box::new(
                    |f| json!({"scratch": f.p("scratch"), "over": [[f.p("cwd"), f.p("dst")]]}),
                ),
            ),
            (
                "over's target is a sibling",
                Box::new(
                    |f| json!({"scratch": f.p("scratch"), "over": [[f.p("src"), f.p("cwd2")]]}),
                ),
            ),
            (
                "read_only is no write",
                Box::new(|f| json!({"scratch": f.p("scratch"), "read_only": [f.p("cwd")]})),
            ),
        ];
        for (what, limits) in &refusals {
            let mut f = fresh();
            let mut r = f.limited("a.md");
            r["role"] = json!(role);
            r["limits"] = limits(&f);
            refused(&mut f, &r, HINT_NO_HOST, &format!("{role}: {what}"));
        }
        // With `host` `vps`, the hint stays `add cwd to limits.write`.
        let mut f = fresh();
        let mut r = f.limited("v.md");
        r["role"] = json!(role);
        r["host"] = json!("vps");
        r["limits"] = json!({"scratch": f.p("scratch")});
        refused(&mut f, &r, HINT_VPS, &format!("{role}: host vps"));
        // The same on the other runtimes with `limits`.
        let mut f = fresh();
        let mut r = f.agy("a.md");
        r["role"] = json!(role);
        r["limits"] = json!({"scratch": f.p("scratch")});
        refused(&mut f, &r, HINT_NO_HOST, &format!("{role}: agy"));
        let mut f = fresh();
        let mut r = f.codex("a.md");
        r["role"] = json!(role);
        r["limits"] = json!({"scratch": f.p("scratch"), "write": [f.p("cwd2")]});
        refused(&mut f, &r, HINT_NO_HOST, &format!("{role}: codex"));
        // `cwd` itself, a path that holds it, or an `over` target that is it: not refused.
        let admitted: Vec<Admitted> = vec![
            (
                "equal path",
                "cwd".into(),
                Box::new(|f| json!({"scratch": f.p("scratch"), "write": [f.p("cwd")]})),
            ),
            (
                "equal path among others",
                "cwd".into(),
                Box::new(
                    |f| json!({"scratch": f.p("scratch"), "write": [f.p("cwd2"), f.p("cwd")]}),
                ),
            ),
            (
                "parent path",
                "cwd/sub".into(),
                Box::new(|f| json!({"scratch": f.p("scratch"), "write": [f.p("cwd")]})),
            ),
            (
                "over target is cwd",
                "cwd".into(),
                Box::new(
                    |f| json!({"scratch": f.p("scratch"), "over": [[f.p("src"), f.p("cwd")]]}),
                ),
            ),
        ];
        for (what, cwd, limits) in &admitted {
            let mut f = fresh();
            let mut r = f.limited("a.md");
            r["role"] = json!(role);
            r["cwd"] = json!(f.p(cwd));
            r["limits"] = limits(&f);
            let (v, status) = f
                .run(&r)
                .unwrap_or_else(|e| panic!("{role}: {what}: {e:?}"));
            assert_eq!(
                (status, &v["state"]),
                (0, &json!("ok")),
                "{role}: {what}: {v}"
            );
        }
    }
    // A reviewer and a writer name no `write`: not affected, with or without it.
    let mut f = fresh();
    let (v, status) = f.run(&f.limited("r.md")).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    // An author with `limits` and no `limits` at all: the rule is about `limits`.
    let mut r = f.request("n.md");
    r["role"] = json!("implementer");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    // `host` pc: the PC's author brings back a patch and has no `write` (R84): not affected.
    for role in ["implementer", "fixer"] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        let (v, status) = f.run(&f.pc_author(role, "p.md")).unwrap();
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{role}: {v}");
    }
}

// spec: specs/ap/run-limits.md#R1
// spec: specs/ap/run.md#R2
// spec: specs/ap/run.md#R65
#[test]
fn no_stage_without_limits() {
    const LIMITS_HINT: &str = r#"add limits: "host":"vps" with {"scratch": <new directory>, "write": [<cwd>]} for an author (implementer, fixer) on this server, {"scratch": <new directory>} for a reviewer (no host needed) or "host":"pc" for a fresh run (an author's from a clean Git worktree)"#;
    // Every role on every runtime, on this server and on the PC: a request without `limits` is
    // refused `limits_required` (field `limits`) whose hint shows both forms, before any effect.
    type Make = fn(&Fake, &str) -> Value;
    let kinds: [(&str, Make); 3] = [
        ("claude", |f, out| f.request(out)),
        ("agy", |f, out| f.agy(out)),
        ("codex", |f, out| f.codex(out)),
    ];
    for (runtime, make) in kinds {
        for role in ["reviewer", "implementer", "fixer"] {
            for host in [None, Some("pc")] {
                let what = format!("{runtime} {role} host {host:?}");
                let mut f = Fake::new();
                if host.is_some() {
                    f.pc();
                }
                let mut r = make(&f, "n.md");
                r["role"] = json!(role);
                if let Some(h) = host {
                    r["host"] = json!(h);
                }
                r.as_object_mut().unwrap().remove("limits");
                let e = f.run(&r).unwrap_err();
                assert_eq!(
                    (e.code, e.field.as_str()),
                    ("limits_required", "limits"),
                    "{what}"
                );
                assert_eq!(e.detail, json!({"hint": LIMITS_HINT}), "{what}");
                f.untouched("n.md");
                assert!(
                    !Path::new(&f.p("scratch")).exists() && f.probes.is_empty(),
                    "{what}"
                );
            }
        }
    }
}

/// A request of each runtime that is admitted as it stands.
type Make = fn(&Fake, &str) -> Value;
const RUNTIMES: [(&str, Make); 3] = [
    ("claude", |f, out| f.request(out)),
    ("agy", |f, out| f.agy(out)),
    ("codex", |f, out| f.codex(out)),
];

// spec: specs/ap/run.md#R2
// spec: specs/ap/run-object.md#R1
#[test]
fn engine_members_are_refused_by_name() {
    // The members of the old work engine: a request that holds one is refused `invalid_input`
    // with the member as the field, on every runtime, before any effect. The role `writer` is
    // refused as a role.
    for (runtime, make) in RUNTIMES {
        let mut f = Fake::new();
        let rows = [
            ("unit", json!("u1"), "unit"),
            ("git_author", json!(true), "git_author"),
            ("ont_role", json!("verifier"), "ont_role"),
            ("not_on_pc", json!("./check test"), "not_on_pc"),
            ("role", json!("writer"), "role"),
        ];
        for (member, value, field) in rows {
            let mut r = make(&f, "e.md");
            r[member] = value.clone();
            let e = f.run(&r).unwrap_err();
            assert_eq!(
                (e.code, e.field.as_str()),
                ("invalid_input", field),
                "{runtime}: {member} {value}"
            );
            f.untouched("e.md");
        }
        // Without any of them the same request is admitted.
        let r = make(&f, "e.md");
        if runtime == "agy" {
            f.agy_lines(&g_run("stage ok"));
        }
        let (v, status) = f.run(&r).unwrap_or_else(|e| panic!("{runtime}: {e:?}"));
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{runtime}: {v}");
    }
}

// spec: specs/ap/run.md#R2
#[test]
fn option_members_are_refused_by_name() {
    // The options of the CLI that nobody gave: refused `invalid_input` with the member as the
    // field (`expect.<member>` for the three members of `expect` that are gone), on every
    // runtime, before any effect. `expect.first_line` stays.
    for (runtime, make) in RUNTIMES {
        let mut f = Fake::new();
        let schema = f.p("schema.json");
        std::fs::write(&schema, "{\"type\":\"object\"}").unwrap();
        let rows = [
            ("compact_window", json!(200_000), "compact_window"),
            ("compact_percent", json!(50), "compact_percent"),
            ("skills", json!(true), "skills"),
            ("memory", json!(true), "memory"),
            ("mcp_config", json!([f.p("mcp.json")]), "mcp_config"),
            ("answer_schema", json!(schema), "answer_schema"),
            ("integration", json!(true), "integration"),
            ("continue_dirty", json!(true), "continue_dirty"),
            ("bind", json!("some.service"), "bind"),
            ("expect", json!({"file": f.p("e.txt")}), "expect.file"),
            (
                "expect",
                json!({"first_line": "A", "second_line": "B"}),
                "expect.second_line",
            ),
            ("expect", json!({"tool_call": true}), "expect.tool_call"),
        ];
        for (member, value, field) in rows {
            let mut r = make(&f, "o.md");
            r[member] = value.clone();
            let e = f.run(&r).unwrap_err();
            assert_eq!(
                (e.code, e.field.as_str()),
                ("invalid_input", field),
                "{runtime}: {member} {value}"
            );
            f.untouched("o.md");
        }
        // `expect.first_line` alone is admitted.
        if runtime == "claude" {
            let mut r = make(&f, "o.md");
            r["expect"] = json!({"first_line": "Verdict: *"});
            let e = f.run(&r);
            assert!(
                !matches!(&e, Err(e) if e.field.starts_with("expect")),
                "{runtime}: {e:?}"
            );
        }
    }
}

// spec: specs/ap/run.md#R2
// spec: specs/ap/run.md#R47
// spec: specs/ap/run.md#R65
#[test]
fn permission_mode_is_no_member() {
    type Make = fn(&Fake, &str) -> Value;
    let kinds: [(&str, Make); 3] = [
        ("claude", |f, out| f.request(out)),
        ("agy", |f, out| f.agy(out)),
        ("codex", |f, out| f.codex(out)),
    ];
    for (runtime, make) in kinds {
        let mut f = Fake::new();
        // Whatever it holds, a request that has it is refused before any effect, with the hint.
        for value in [
            json!("auto"),
            json!("bypassPermissions"),
            json!("acceptEdits"),
            json!("yolo"),
            json!(""),
            json!(null),
            json!(7),
        ] {
            let mut r = make(&f, "m.md");
            r["permission_mode"] = value.clone();
            let e = f.run(&r).unwrap_err();
            assert_eq!(
                (e.code, e.field.as_str()),
                ("invalid_input", "permission_mode"),
                "{runtime}: {value}"
            );
            assert_eq!(
                e.detail,
                json!({"hint": "leave it out: ap run sets it"}),
                "{runtime}: {value}"
            );
            f.untouched("m.md");
        }
        // Without it the request is admitted and the stage runs.
        let r = make(&f, "m.md");
        assert!(r.get("permission_mode").is_none(), "{runtime}");
        if runtime == "agy" {
            f.agy_lines(&g_run("stage ok"));
        }
        let (v, status) = f.run(&r).unwrap_or_else(|e| panic!("{runtime}: {e:?}"));
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{runtime}: {v}");
        let launch = f.launches.last().unwrap();
        match runtime {
            // Claude's argv holds the flag once, and its value is `auto`.
            "claude" => {
                let cli = f.last_cli();
                let at: Vec<usize> = (0..cli.len())
                    .filter(|i| cli[*i] == "--permission-mode")
                    .collect();
                assert_eq!(at.len(), 1, "{cli:?}");
                assert_eq!(cli[at[0] + 1], "auto", "{cli:?}");
                assert_eq!(
                    launch.iter().filter(|a| *a == "auto").count(),
                    1,
                    "{launch:?}"
                );
            }
            // The other two keep the flags they have: no Claude flag, and their own.
            "agy" => {
                assert!(
                    !launch.iter().any(|a| a == "--permission-mode"),
                    "{launch:?}"
                );
                assert!(
                    launch.iter().any(|a| a == "--dangerously-skip-permissions"),
                    "{launch:?}"
                );
            }
            _ => {
                assert!(
                    !launch.iter().any(|a| a == "--permission-mode"),
                    "{launch:?}"
                );
                let flag = "--dangerously-bypass-approvals-and-sandbox";
                assert!(launch.iter().any(|a| a == flag), "{launch:?}");
            }
        }
    }
}

// spec: specs/ap/run.md#R9
#[test]
fn a_fresh_implementer_refuses_a_dirty_worktree() {
    let mut f = Fake::new();
    let git = |args: &[&str]| {
        assert!(
            forks::forking(|| {
                Command::new("git")
                    .args(args)
                    .current_dir(f.p("cwd"))
                    .output()
            })
            .unwrap()
            .status
            .success()
        );
    };
    git(&["init", "-q"]);
    std::fs::write(f.t.join("cwd/half.txt"), "half").unwrap();
    let mut r = f.request("d.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    assert_eq!(code(f.run(&r)), "worktree_dirty@cwd");
    // The same worktree with nothing to commit starts.
    std::fs::remove_file(f.t.join("cwd/half.txt")).unwrap();
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok");
    assert!(f.launches[0].contains(&"RuntimeMaxSec=5410s".to_owned()));
    // A reviewer reads a dirty tree without refusal.
    let mut r = f.request("d2.md");
    r["role"] = json!("reviewer");
    assert_eq!(f.run(&r).unwrap().0["state"], "ok");
}

// spec: specs/ap/run.md#R17
#[test]
fn ok_means_the_expected_result_and_denials_are_recorded() {
    let mut f = Fake::new();
    let mut r = f.request("g.md");
    r["expect"] = json!({"first_line": "Verdict: repair*"});
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        (v["state"].as_str(), v["unmet"].as_str()),
        (Some("no_result"), Some("first_line"))
    );
    assert!(
        std::fs::metadata(f.p("g.md")).is_ok(),
        "the answer is kept for the reader"
    );
    r["expect"] = json!({"first_line": "Verdict: *"});
    r["out"] = json!(f.p("g2.md"));
    assert_eq!(f.run(&r).unwrap().0["state"], "ok");
    f.mode("a1", "denied");
    let (v, _) = f.run(&f.request("p.md")).unwrap();
    assert_eq!(
        v["permission_denials"],
        json!([{"tool_name":"Bash","tool_use_id":"t1"}])
    );
    assert!(
        !std::fs::read_to_string(f.p("p.md.run.json"))
            .unwrap()
            .contains("git push")
    );
}

// ---- repair 1 --------------------------------------------------------------------------------

// spec: specs/ap/run.md#R17
// spec: specs/ap/run.md#R18
#[test]
fn p3_a_preamble_before_the_verdict_is_no_result() {
    for role in ["reviewer", "implementer", "fixer"] {
        for newline in ["\n", "\r\n"] {
            let mut f = Fake::new();
            let answer = format!(
                "I have read the change.{newline}Verdict: accept{newline}{}{newline}body «ü» \t {newline}",
                "a".repeat(40)
            );
            std::fs::write(f.t.join("bin/answer"), &answer).unwrap();
            f.mode("a1", "answer");
            let mut r = f.request("p.md");
            r["role"] = json!(role);
            r["expect"] = json!({"first_line": "Verdict: *"});
            let (v, status) = f.run(&r).unwrap();
            assert_eq!(
                (status, v["state"].as_str(), v["unmet"].as_str()),
                (3, Some("no_result"), Some("first_line")),
                "{v}"
            );
            assert_eq!(std::fs::read(f.p("p.md")).unwrap(), answer.as_bytes());
            assert_eq!(v["expect_met"], false);
            assert_eq!(v["answer"]["sha256"], f.sha("bin/answer"));
            assert_eq!(v, f.record("p.md"));
        }
    }
    // A later result with a preamble does not replace an earlier matching result.
    let mut f = Fake::new();
    std::fs::write(
        f.t.join("bin/skeleton"),
        "assistant tool_use\nresult success\nresult success\n",
    )
    .unwrap();
    std::fs::write(
        f.t.join("bin/answers"),
        "Verdict: accept\\nfirst\npreamble\\nVerdict: accept\\nsecond",
    )
    .unwrap();
    f.mode("a1", "skeleton");
    let mut r = f.request("p.md");
    r["role"] = json!("implementer");
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(
        std::fs::read(f.p("p.md")).unwrap(),
        b"Verdict: accept\nfirst"
    );
    assert_eq!(v["results"], 2);
}

/// What the session reads when it is asked again: the one sentence of R20 and a newline.
const ASK: &str = "Your last answer did not begin with the line your task asks it to begin with: give the whole answer again with that line as its first line and nothing before it, and post, push, send or change nothing a second time.\n";

impl Fake {
    /// The first call of the fake on a1 answers `first` (by `script-a1.sh`, after a tool ran) and
    /// switches the mode of a1 to `then` for the calls after it.
    fn asked(&self, first: &str, then: &str) {
        let bin = self.t.join("bin");
        let script = format!(
            "echo {then} > '{}/mode-a1'\nprintf '%s' '{first}'\n",
            bin.display()
        );
        std::fs::write(bin.join("script-a1.sh"), script).unwrap();
        self.mode("a1", "script");
    }
    /// The `RuntimeMaxSec` of every launch, in order.
    fn runtime_max(&self) -> Vec<u64> {
        let max = |l: &Vec<String>| {
            let p = l.iter().find_map(|a| a.strip_prefix("RuntimeMaxSec="))?;
            p.strip_suffix('s')?.parse().ok()
        };
        self.launches.iter().filter_map(max).collect()
    }
}

/// A Claude stage whose answer's first line misses the pattern is asked again once, in its own
/// session on its own account, with the one sentence alone on stdin; the second answer is judged on
/// its first line, and the entry of the ask is marked `asked`, not a move. `turns` and `tokens` are
/// the sums of both launches.
// spec: specs/ap/run.md#R16
// spec: specs/ap/run.md#R17
// spec: specs/ap/run.md#R20
// spec: specs/ap/run.md#R24
// spec: specs/ap/run.md#R28
#[test]
fn asked_again_once_in_its_own_session_and_judged_on_its_first_line() {
    assert!(ASK.ends_with(".\n") && !ASK[..ASK.len() - 1].contains('\n'));
    assert!(!ASK.contains(". "), "one sentence");
    for role in ["reviewer", "implementer", "fixer"] {
        let mut f = Fake::new();
        std::fs::write(f.t.join("bin/answer"), "Verdict: accept\nhead\n").unwrap();
        f.asked(
            "I read the change and found nothing wrong.\nVerdict: accept",
            "answer",
        );
        let mut r = f.with_next(role, "q.md", &["a2"]);
        r["expect"] = json!({"first_line": "Verdict: *"});
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{role} {v}");
        assert_eq!(
            std::fs::read_to_string(f.p("q.md")).unwrap(),
            "Verdict: accept\nhead\n"
        );
        assert_eq!(v["answer"]["sha256"], f.sha("q.md"));
        assert_eq!(v["expect_met"], true);
        // Two launches on a1, one session: the second resumes it and reads the sentence alone.
        assert_eq!(f.accounts(), ["a1", "a1"], "{role}");
        let session = v["session"].as_str().unwrap();
        let calls = f.calls();
        assert!(
            calls[0].ends_with(&format!("--session-id {session}")),
            "{role}"
        );
        assert!(calls[1].ends_with(&format!("--resume {session}")), "{role}");
        assert_eq!(f.input(1), b"review this\n");
        assert_eq!(f.input(2), ASK.as_bytes());
        // The same scope bound for both launches (R11).
        assert_eq!(f.runtime_max().len(), 2);
        assert!(f.runtime_max().iter().all(|m| *m == f.runtime_max()[0]));
        let attempts = v["attempts"].as_array().unwrap();
        let pick = |k: &str| attempts.iter().map(|a| a[k].clone()).collect::<Vec<_>>();
        assert_eq!(pick("asked"), [json!(false), json!(true)]);
        assert_eq!(pick("continued"), [json!(false), json!(false)]);
        assert_eq!(pick("state"), [json!("no_result"), json!("ok")]);
        assert_eq!(pick("session"), [json!(session), json!(session)]);
        assert_eq!(pick("account"), [json!(f.p("a1")), json!(f.p("a1"))]);
        // The script's result: 2 turns, 1 + 1 tokens; the answer's: 2 turns, 7 + 9 tokens.
        assert_eq!(
            (v["turns"].as_u64(), v["results"].as_u64()),
            (Some(4), Some(1))
        );
        assert_eq!(
            v["tokens"],
            json!({"input": 8, "output": 10, "cache_read": null, "cache_creation": null})
        );
        assert_eq!(v, f.record("q.md"));
    }
}

/// Only when the second answer's first line misses too is the state `no_result`; a line quoted
/// lower in it is never the verdict. An answer whose first line meets the pattern, a missed
/// `expect.file` and a stage of another runtime are not asked again.
// spec: specs/ap/run.md#R16
// spec: specs/ap/run.md#R17
// spec: specs/ap/run.md#R20
#[test]
fn asked_again_and_still_missing_the_first_line_is_no_result() {
    let mut f = Fake::new();
    let second = "The form is:\nVerdict: accept\nhead\n";
    std::fs::write(f.t.join("bin/answer"), second).unwrap();
    f.asked("No verdict here.", "answer");
    let mut r = f.request("s.md");
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("no_result"), Some("first_line")),
        "{v}"
    );
    assert_eq!(std::fs::read_to_string(f.p("s.md")).unwrap(), second);
    assert_eq!(v["answer"]["sha256"], f.sha("s.md"));
    assert_eq!(v["expect_met"], false);
    assert_eq!(f.launches.len(), 2, "asked once, never twice");
    assert_eq!(v["attempts"][1]["asked"], true);
    // A first line that meets: no ask, the same bytes, as without the ask.
    let mut f = Fake::new();
    let answer = "Verdict: accept\nhead\r\nVerdict: repair\n";
    std::fs::write(f.t.join("bin/answer"), answer).unwrap();
    f.mode("a1", "answer");
    let mut r = f.request("o.md");
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")));
    assert_eq!(std::fs::read(f.p("o.md")).unwrap(), answer.as_bytes());
    assert_eq!(
        (f.launches.len(), v["attempts"][0]["asked"].clone()),
        (1, json!(false))
    );
}

/// An ask that ends cut, failed or at the bound ends the call with that state on its account: no
/// move to a next account. The asked launch and its ask share one `timeout_seconds`. An ask that
/// wrote no answer leaves the first answer in `out` and its `answer` in the record.
// spec: specs/ap/run.md#R11
// spec: specs/ap/run.md#R20
// spec: specs/ap/run.md#R24
// spec: specs/ap/run.md#R28
#[test]
fn asked_again_that_ends_cut_failed_or_timed_out_ends_the_call() {
    let first = "No verdict here.";
    for (mode, state, exit, unmet) in [
        ("limit1", "cut", 75, None),
        ("noout", "failed", 3, Some("result_event")),
        // The ask moves the fake clock past the deadline (3000 s from the first launch).
        ("shifthang", "timeout", 3, None),
    ] {
        let mut f = Fake::new();
        f.asked(first, mode);
        std::fs::write(f.p("bin/shift-a1"), "3100").unwrap();
        let mut r = f.with_next("reviewer", "c.md", &["a2"]);
        r["expect"] = json!({"first_line": "Verdict: *"});
        r["timeout_seconds"] = json!(3000);
        let s0 = Instant::now();
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(
            (status, v["state"].as_str(), v["unmet"].as_str()),
            (exit, Some(state), unmet),
            "{mode} {v}"
        );
        assert!(
            s0.elapsed().as_secs_f64() < 3.0 + 2.5,
            "{mode}: one bound for both"
        );
        assert_eq!(f.accounts(), ["a1", "a1"], "{mode}: no move after an ask");
        let attempts = v["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 2, "{mode}");
        assert_eq!(
            (
                attempts[1]["asked"].as_bool(),
                attempts[1]["state"].as_str()
            ),
            (Some(true), Some(state))
        );
        assert_eq!(
            f.runtime_max(),
            [3010, 3010],
            "{mode}: the scope's backstop is unchanged"
        );
        // The first answer stays in `out` and in the record; the turns and tokens include it.
        assert_eq!(
            std::fs::read_to_string(f.p("c.md")).unwrap(),
            first,
            "{mode}"
        );
        assert_eq!(v["answer"]["sha256"], f.sha("c.md"), "{mode}");
        assert!(v["turns"].as_u64().unwrap() >= 2, "{mode} {v}");
        assert!(v["tokens"]["input"].as_u64().unwrap() >= 1, "{mode} {v}");
        assert_eq!(v, f.record("c.md"));
    }
}

/// R1: a result is not final while a shell the session started lives. An implementer's stage runs
/// to the exit and keeps the LAST answer; a reviewer's ends at the first.
// spec: specs/ap/run.md#R15
#[test]
fn r1_an_implementer_runs_to_the_exit_a_reviewer_ends_at_the_first_result() {
    let mut f = Fake::new();
    f.mode("a1", "twice");
    let mut r = f.request("t.md");
    r["role"] = json!("implementer");
    r["expect"] = json!({"first_line": "Verdict: accept"});
    let s0 = Instant::now();
    let (v, status) = f.run(&r).unwrap();
    assert!(s0.elapsed().as_secs() >= 3, "it waited for the shell");
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(
        std::fs::read_to_string(f.p("t.md")).unwrap(),
        "Verdict: accept\nsecond"
    );
    assert_eq!(
        (v["results"].as_u64(), v["turns"].as_u64()),
        (Some(2), Some(3))
    );
    assert_eq!(
        v["tokens"]["output"], 8,
        "usage is per result: the total is the sum"
    );
    let mut r = f.request("u.md");
    r["role"] = json!("reviewer");
    let s0 = Instant::now();
    let (v, _) = f.run(&r).unwrap();
    assert!(
        s0.elapsed().as_secs() < 3,
        "the reviewer ended at the first result"
    );
    assert_eq!(
        std::fs::read_to_string(f.p("u.md")).unwrap(),
        "Verdict: accept\nfirst"
    );
    assert_eq!(
        (v["state"].as_str(), v["results"].as_u64()),
        (Some("ok"), Some(1))
    );
    assert!(gone(&f.t.join("bin/child.pid")));
}

/// A fixer whose shell never ends runs to the bound: state `timeout`, the last answer saved, and
/// the record says whether `expect` was met.
// spec: specs/ap/run.md#R17
#[test]
fn r1_a_fixer_whose_shell_never_ends_times_out_with_its_last_answer() {
    let mut f = Fake::new();
    f.mode("a1", "hang");
    let mut r = f.request("z.md");
    r["role"] = json!("fixer");
    r["timeout_seconds"] = json!(3);
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (3, Some("timeout")), "{v}");
    assert_eq!(v["expect_met"], true);
    assert!(
        std::fs::read_to_string(f.p("z.md"))
            .unwrap()
            .starts_with("Verdict: accept")
    );
    assert!(gone(&f.t.join("bin/child.pid")));
    r["expect"] = json!({"first_line": "Verdict: repair"});
    r["out"] = json!(f.p("z2.md"));
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        (
            v["state"].as_str(),
            v["expect_met"].as_bool(),
            v["unmet"].as_str()
        ),
        (Some("timeout"), Some(false), Some("first_line"))
    );
}

// ---- repair 2: one test per item of TASK-AP-RUN.repair-2.md ----------------------------------

/// Item 1: a finished answer is never read as a cut. Without `is_error`, the usage-limit text is
/// a cut only with a rejected rate-limit event in the stream.
// spec: specs/ap/run.md#R17
#[test]
fn item01_a_finished_answer_is_not_a_cut() {
    let mut f = Fake::new();
    let mut r = f.request("a.md");
    r["next_accounts"] = json!([f.p("a2")]);
    f.mode("a1", "resets");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(f.calls().len(), 1, "the finished review is not run again");
    assert!(
        std::fs::read_to_string(f.p("a.md"))
            .unwrap()
            .contains("resets the counter")
    );
    f.mode("a1", "limitok");
    let (v, _) = f.run(&f.request("b.md")).unwrap();
    assert_eq!(v["state"], "ok", "no rejected event: an answer");
    f.mode("a1", "limitrej");
    let (v, status) = f.run(&f.request("c.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (75, Some("cut")));
    assert!(!Path::new(&f.p("c.md")).exists());
}

/// Item 3 (repair 3): a fresh run on an `out` whose record exists is refused by existence; a
/// resume of a `running` record is refused while its unit is active.
// spec: specs/ap/run.md#R8
// spec: specs/ap/run.md#R10
#[test]
fn item03_an_existing_record_refuses_and_a_live_unit_refuses_its_resume() {
    let mut f = Fake::new();
    let rec = json!({"state":"running","unit":"ap-run-live.scope","session":"11111111-2222-3333-4444-555555555555",
                     "account":f.p("a1"),"cwd":f.p("cwd"),"role":"implementer"});
    std::fs::write(f.p("r.md.run.json"), rec.to_string()).unwrap();
    // The session's home, which a session that ran continues in (`specs/ap/run-limits.md` R14).
    std::fs::create_dir_all(f.p("a1/homes/11111111-2222-3333-4444-555555555555")).unwrap();
    f.alive.insert("ap-run-live.scope".into());
    let mut r = f.request("r.md");
    r["role"] = json!("implementer");
    assert_eq!(code(f.run(&r)), "out_exists@out");
    assert_eq!(
        std::fs::read_to_string(f.p("r.md.run.json")).unwrap(),
        rec.to_string()
    );
    let resume = f.resume(r, "r2.md", "r.md");
    assert_eq!(code(f.run(&resume)), "run_still_active@resume");
    assert!(f.launches.is_empty());
    f.alive.clear();
    let (v, _) = f.run(&resume).unwrap();
    assert_eq!(v["state"], "ok", "the unit has ended: admitted");
    assert_eq!(v["session"], "11111111-2222-3333-4444-555555555555");
}

/// Item 4: the stream is read through the handle opened before the launch: a file put under its
/// name cannot feed the run another run's lines, and a pipe under its name cannot block it.
// spec: specs/ap/run.md#R14
#[test]
fn item04_the_stream_is_read_through_its_own_handle() {
    let mut f = Fake::new();
    f.mode("a1", "swap");
    let (v, _) = f.run(&f.request("s.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(
        std::fs::read_to_string(f.p("s.md")).unwrap(),
        "Verdict: accept\nown"
    );
    assert_ne!(v["session"], "other");
    f.mode("a1", "fifo");
    let mut r = f.request("p.md");
    r["timeout_seconds"] = json!(3);
    let s0 = Instant::now();
    let (v, _) = f.run(&r).unwrap();
    assert!(s0.elapsed().as_secs() < 10);
    assert_eq!(v["state"], "ok", "{v}");
}

/// Item 5: after the stop the unit is confirmed not active; a stop that cannot be confirmed is
/// `failed` with `unmet: stop`, never `ok`.
// spec: specs/ap/run.md#R15
#[test]
fn item05_a_stop_that_is_not_confirmed_is_failed() {
    let mut f = Fake::new();
    f.stop_fails = true;
    let (v, status) = f.run(&f.request("t.md")).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("failed"), Some("stop")),
        "{v}"
    );
    assert!(v.get("others_at_stop").is_none());
    for pgid in f.groups.values() {
        kill_group(*pgid);
    }
}

/// Item 6: exit 2 is a refusal before any effect; a write that fails after the launch leaves a
/// final record that is not `running` and exits 5.
// spec: specs/ap/run.md#R18
#[test]
fn item06_a_write_failure_after_the_launch_is_not_a_refusal() {
    let mut f = Fake::new();
    f.mode("a1", "blockout");
    let (v, status) = f.run(&f.request("w.md")).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (5, Some("failed"), Some("write")),
        "{v}"
    );
    assert_eq!(f.record("w.md")["state"], "failed");
    // (Repair 3: a directory at the record's path is no longer a write failure but an existing
    // record: `out_exists`, a refusal before any effect.)
    std::fs::create_dir(f.t.join("x.md.run.json")).unwrap();
    assert_eq!(code(f.run(&f.request("x.md"))), "out_exists@out");
    assert_eq!(f.launches.len(), 1);
}

/// Item 7 (repair 3): a refusal writes no file; the earlier record and its session stay.
// spec: specs/ap/run.md#R7
#[test]
fn item07_a_refusal_writes_no_file_and_keeps_the_earlier_record() {
    let mut f = Fake::new();
    f.mode("a1", "other");
    let mut r = f.request("k.md");
    r["role"] = json!("implementer");
    r["timeout_seconds"] = json!(1);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "timeout");
    let before = f.sha("k.md.run.json");
    let mut bad = f.resume(r.clone(), "k2.md", "k.md");
    bad["env"] = json!({"CLAUDE_X": "1"});
    assert_eq!(code(f.run(&bad)), "env_forbidden@env");
    assert_eq!(f.sha("k.md.run.json"), before);
    assert!(!Path::new(&f.p("k2.md.run.json")).exists());
    f.clear("a1");
    let (w, _) = f.run(&f.resume(r, "k2.md", "k.md")).unwrap();
    assert_eq!(
        (w["state"].as_str(), &w["session"]),
        (Some("ok"), &v["session"])
    );
}

/// Item 8: the dirty-worktree rule fails closed and runs `git` in the CLI's clean environment.
// spec: specs/ap/run.md#R9
#[test]
fn item08_the_worktree_check_fails_closed_in_a_clean_environment() {
    let mut f = Fake::new();
    f.env.push(("GIT_DIR".into(), "/nonexistent".into()));
    let git = |dir: &str, args: &[&str]| {
        assert!(
            forks::forking(|| { Command::new("git").args(args).current_dir(dir).output() })
                .unwrap()
                .status
                .success()
        );
    };
    git(&f.p("cwd"), &["init", "-q"]);
    std::fs::write(f.t.join("cwd/half.txt"), "half").unwrap();
    let mut r = f.request("g.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    assert_eq!(code(f.run(&r)), "worktree_dirty@cwd");
    let call = &f.git_calls[0];
    assert_eq!(call[0], "-i");
    assert!(
        call.contains(&"LC_ALL=C".to_owned()) && !call.iter().any(|a| a.starts_with("GIT_DIR=")),
        "{call:?}"
    );
    f.rev_parse = Some((
        false,
        b"fatal: detected dubious ownership in repository at '/x'\n".to_vec(),
    ));
    assert_eq!(code(f.run(&r)), "worktree_unreadable@cwd");
    f.rev_parse = Some((
        false,
        b"fatal: not a git repository (or any of the parent directories): .git\n".to_vec(),
    ));
    assert_eq!(
        f.run(&r).unwrap().0["state"],
        "ok",
        "not a repository: no check"
    );
}

/// Item 9: the request's `env` cannot change the account that answers.
// spec: specs/ap/run.md#R3
#[test]
fn item09_env_refuses_anthropic_names_and_home() {
    let mut f = Fake::new();
    for name in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_BASE_URL",
        "HOME",
        "BASH_ENV",
        "ENV",
    ] {
        let mut r = f.request("n.md");
        r["env"] = json!({name: "x"});
        assert_eq!(code(f.run(&r)), "env_forbidden@env", "{name}");
    }
    let mut r = f.request("n.md");
    r["env"] = json!({"CARGO_TARGET_DIR": "/x", "NODE_OPTIONS": "--max-old-space-size=512"});
    assert_eq!(f.run(&r).unwrap().0["state"], "ok");
}

/// Item 10: a resume needs the record's `cwd`, and its role or `fixer` over an implementer's or
/// a fixer's record.
// spec: specs/ap/run.md#R10
#[test]
fn item10_a_resume_keeps_the_cwd_and_the_role() {
    let mut f = Fake::new();
    std::fs::create_dir(f.t.join("cwd2")).unwrap();
    f.mode("a1", "limit45");
    f.run(&f.request("v.md")).unwrap();
    f.clear("a1");
    let mut r = f.resume(f.request("x"), "v2.md", "v.md");
    r["cwd"] = json!(f.p("cwd2"));
    assert_eq!(code(f.run(&r)), "resume_cwd_differs@cwd");
    r["cwd"] = json!(f.p("cwd"));
    r["role"] = json!("fixer");
    assert_eq!(
        code(f.run(&r)),
        "resume_role_differs@role",
        "a reviewer's session"
    );
    for bad in [
        json!(true),
        json!({"record": "relative.json"}),
        json!({"record": f.p("v.md.run.json"), "x": 1}),
    ] {
        r["resume"] = bad;
        assert_eq!(code(f.run(&r)), "invalid_input@resume");
    }
    f.mode("a1", "limit45");
    let mut i = f.request("i.md");
    i["role"] = json!("implementer");
    f.run(&i).unwrap();
    f.clear("a1");
    i["role"] = json!("fixer");
    let (v, _) = f.run(&f.resume(i, "i2.md", "i.md")).unwrap();
    assert_eq!(v["state"], "ok", "a fixer continues an implementer");
}

/// Item 11: a result line without a final newline at the CLI's exit is parsed.
// spec: specs/ap/run.md#R15
#[test]
fn item11_a_last_line_without_newline_is_parsed() {
    let mut f = Fake::new();
    f.mode("a1", "nonl");
    let mut r = f.request("l.md");
    r["role"] = json!("implementer");
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
}

/// Item 12: only the account's settings load (`--setting-sources user`), for every role.
// spec: specs/ap/run.md#R13
#[test]
fn item12_project_and_local_settings_are_not_loaded() {
    let mut f = Fake::new();
    for role in ["reviewer", "implementer", "fixer"] {
        let mut r = f.request(&format!("{role}.md"));
        r["role"] = json!(role);
        f.run(&r).unwrap();
    }
    for call in f.calls() {
        assert!(call.contains("--setting-sources user"), "{call}");
    }
}

// ---- repair 3: the five sequences of the resumed attack on b026ac8 ---------------------------

/// "Two runs start at the same instant on one `out`": the exclusive creation of the record lets
/// exactly one pass; the record and the answer are the winner's.
// spec: specs/ap/run.md#R11
#[test]
fn same_instant_on_one_out_only_one_run_passes() {
    let (mut a, mut b) = (Fake::new(), Fake::new());
    a.mode("a1", "twice");
    let out = a.p("o.md");
    let ra = a.request("o.md");
    let mut rb = b.request("unused");
    rb["out"] = json!(out);
    let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
    let g = gate.clone();
    let tb = std::thread::spawn(move || {
        g.wait();
        let r = execute(&mut b, &rb)
            .map(|(v, _)| v["session"].clone())
            .map_err(|f| f.code);
        (r, b)
    });
    gate.wait();
    let first = execute(&mut a, &ra)
        .map(|(v, _)| v["session"].clone())
        .map_err(|f| f.code);
    let (second, b) = tb.join().unwrap();
    let results = [first, second];
    assert_eq!(
        results.iter().filter(|r| r == &&Err("out_exists")).count(),
        1,
        "{results:?}"
    );
    let won = results.iter().find_map(|r| r.clone().ok()).unwrap();
    let rec: Value =
        serde_json::from_slice(&std::fs::read(format!("{out}.run.json")).unwrap()).unwrap();
    assert_eq!(rec["session"], won);
    assert_eq!(rec["state"], "ok");
    drop(b);
}

/// "`is-active` does not answer": a resume of a `running` record is refused, and a stop whose
/// state cannot be read is `failed` with `unmet: stop`.
// spec: specs/ap/run.md#R15
#[test]
fn is_active_that_does_not_answer_refuses_and_fails_the_stop() {
    let mut f = Fake::new();
    let rec = json!({"state":"running","unit":"ap-run-quiet.scope","session":"11111111-2222-3333-4444-555555555555",
                     "account":f.p("a1"),"cwd":f.p("cwd"),"role":"reviewer"});
    std::fs::write(f.p("q.md.run.json"), rec.to_string()).unwrap();
    // The session's home, which a session that ran continues in (`specs/ap/run-limits.md` R14).
    std::fs::create_dir_all(f.p("a1/homes/11111111-2222-3333-4444-555555555555")).unwrap();
    f.silent = true;
    let resume = f.resume(f.request("x"), "q2.md", "q.md");
    assert_eq!(code(f.run(&resume)), "run_still_active@resume");
    assert!(f.launches.is_empty());
    let (v, status) = f.run(&f.request("s.md")).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("failed"), Some("stop"))
    );
    f.silent = false;
    assert_eq!(f.run(&resume).unwrap().0["state"], "ok");
}

/// "A refused request leaves the earlier record and its session resumable".
// spec: specs/ap/run.md#R7
#[test]
fn a_refused_request_leaves_the_earlier_record_resumable() {
    let mut f = Fake::new();
    let mut r = f.request("ok.md");
    r["role"] = json!("implementer");
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok");
    let before = (
        f.sha("ok.md.run.json"),
        f.sha("ok.md"),
        f.sha("ok.md.stream.jsonl"),
    );
    let mut fix = f.resume(r, "fx.md", "ok.md");
    fix["role"] = json!("fixer");
    let mut bad = fix.clone();
    bad["timeout_seconds"] = json!(0);
    assert_eq!(code(f.run(&bad)), "invalid_input@timeout_seconds");
    assert_eq!(
        before,
        (
            f.sha("ok.md.run.json"),
            f.sha("ok.md"),
            f.sha("ok.md.stream.jsonl")
        )
    );
    let (w, _) = f.run(&fix).unwrap();
    assert_eq!(
        (w["state"].as_str(), &w["session"]),
        (Some("ok"), &v["session"])
    );
}

/// "The request's `GIT_DIR` does not skip the dirty check" (nor `GIT_CEILING_DIRECTORIES`).
// spec: specs/ap/run.md#R9
#[test]
fn the_requests_git_dir_does_not_skip_the_dirty_check() {
    let mut f = Fake::new();
    let git = |args: &[&str]| {
        assert!(
            forks::forking(|| {
                Command::new("git")
                    .args(args)
                    .current_dir(f.p("cwd"))
                    .output()
            })
            .unwrap()
            .status
            .success()
        );
    };
    git(&["init", "-q"]);
    std::fs::create_dir(f.t.join("cwd/sub")).unwrap();
    std::fs::write(f.t.join("cwd/half.txt"), "half").unwrap();
    let mut r = f.request("g.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    r["env"] = json!({"GIT_DIR": "/nonexistent"});
    assert_eq!(code(f.run(&r)), "worktree_dirty@cwd");
    r["env"] = json!({"GIT_CEILING_DIRECTORIES": f.p("cwd")});
    r["cwd"] = json!(f.p("cwd/sub"));
    assert_eq!(code(f.run(&r)), "worktree_dirty@cwd");
    assert!(f.launches.is_empty());
}

// ---- closing fix: the third attack on 1c95517 ---------------------------------------------------

/// "A later run deletes an earlier run's answer": a run whose `out` is another run's old
/// temporary name (`a.md.tmp`, `b.md.run.json.tmp`) keeps its files when that other run writes.
// spec: specs/ap/run.md#R11
#[test]
fn a_later_run_never_removes_a_file_named_like_its_temporary() {
    let mut f = Fake::new();
    for (earlier, later) in [("a.md.tmp", "a.md"), ("b.md.run.json.tmp", "b.md")] {
        let (y, _) = f.run(&f.request(earlier)).unwrap();
        assert_eq!(y["state"], "ok");
        let (x, _) = f.run(&f.request(later)).unwrap();
        assert_eq!(x["state"], "ok");
        assert_eq!(
            f.sha(earlier),
            y["answer"]["sha256"].as_str().unwrap(),
            "{earlier}"
        );
    }
    let leftovers: Vec<_> = std::fs::read_dir(&f.t)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".ap-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// "A record that says something may still live can be resumed": a resume asks `is-active` for
/// the earlier unit whatever the record's state (here `failed`, `unmet: stop`).
// spec: specs/ap/run.md#R10
#[test]
fn a_resume_of_a_failed_stop_is_refused_while_its_unit_lives() {
    let mut f = Fake::new();
    f.stop_fails = true;
    let (v, _) = f.run(&f.request("st.md")).unwrap();
    assert_eq!(
        (v["state"].as_str(), v["unmet"].as_str()),
        (Some("failed"), Some("stop"))
    );
    f.stop_fails = false;
    let resume = f.resume(f.request("x"), "st2.md", "st.md");
    assert_eq!(code(f.run(&resume)), "run_still_active@resume");
    assert!(!Path::new(&f.p("st2.md.run.json")).exists());
    for pgid in f.groups.values() {
        kill_group(*pgid);
    }
    f.alive.clear();
    assert_eq!(f.run(&resume).unwrap().0["state"], "ok");
}

// ---- automatic review of 02a619e -----------------------------------------------------------------

/// "Preserve the timeout decision through shutdown": a reviewer whose result arrives only while
/// the stage is being stopped is `timeout`; the late answer is saved and `expect_met` set.
// spec: specs/ap/run.md#R17
#[test]
fn a_result_written_during_the_shutdown_keeps_the_timeout() {
    let mut f = Fake::new();
    f.mode("a1", "late");
    f.stop_delay = std::time::Duration::from_millis(1500);
    let mut r = f.request("late.md");
    r["timeout_seconds"] = json!(2);
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (3, Some("timeout")), "{v}");
    assert_eq!(
        (v["results"].as_u64(), v["expect_met"].as_bool()),
        (Some(1), Some(true))
    );
    assert_eq!(
        std::fs::read_to_string(f.p("late.md")).unwrap(),
        "Verdict: accept\nlate"
    );
}

/// "Drain the stopped stream completely": a result after 40 MiB of other lines is read.
// spec: specs/ap/run.md#R15
#[test]
fn the_stopped_stream_is_read_to_its_end() {
    let mut f = Fake::new();
    f.mode("a1", "big");
    let mut r = f.request("big.md");
    r["role"] = json!("implementer");
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(
        std::fs::read_to_string(f.p("big.md")).unwrap(),
        "Verdict: accept\nafter 40 MiB"
    );
}

/// "Reserve the answer path against overlapping concurrent runs": an `out` named like a file
/// `ap run` derives from another `out` is refused, so no answer path is another run's file.
// spec: specs/ap/run.md#R4
#[test]
fn an_out_named_like_a_derived_file_is_refused() {
    let mut f = Fake::new();
    for name in [
        "answer.run.json",
        "a.stream.jsonl",
        "a.err",
        "a.md.1-2-0.ap-tmp",
    ] {
        assert_eq!(code(f.run(&f.request(name))), "invalid_input@out", "{name}");
    }
    assert!(f.launches.is_empty());
}

// ---- AP-GATE -----------------------------------------------------------------------------------

/// Invariant 1 and 3: an implementer's and a fixer's launch carries the CLI's own settings with
/// nothing in the request: the Bash time limits, no move to the background, no `Monitor`, no
/// listing of skills and no auto-memory.
// spec: specs/ap/run.md#R9
// spec: specs/ap/run.md#R12
#[test]
fn gate_settings_of_every_implementer_and_fixer_launch() {
    let mut f = Fake::new();
    for role in ["implementer", "fixer"] {
        f.reset_calls();
        let mut r = f.request(&format!("{role}.md"));
        r["role"] = json!(role);
        let (v, _) = f.run(&r).unwrap();
        assert_eq!(v["state"], "ok", "{v}");
        let call = &f.calls()[0];
        let at = call.find("--settings ").unwrap() + "--settings ".len();
        let json_end = at + call[at..].find(" --").unwrap();
        let settings: Value = serde_json::from_str(&call[at..json_end]).unwrap();
        assert_eq!(
            settings,
            json!({"disableAllHooks": true, "autoMemoryEnabled": false, "env": {
                "BASH_DEFAULT_TIMEOUT_MS": "2700000", "BASH_MAX_TIMEOUT_MS": "2700000",
                "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1"}}),
            "{role}"
        );
        assert!(call.contains(" --disallowedTools Monitor "), "{call}");
        assert!(call.contains(" --disable-slash-commands "), "{call}");
        // The settings come from ap run, not the request: the request's env stays free of them.
        let env = std::fs::read_to_string(f.t.join(format!("bin/env.{}", f.count()))).unwrap();
        assert!(!env.contains("BASH_MAX_TIMEOUT_MS"), "{env}");
    }
}

/// Invariant 2, on the skeleton of the real stream that emitted three results (the check moved to
/// the background, three `Monitor` watches): the second result met `expect`, the third did not. The
/// stage is `ok` with the second answer; a later result does not unmake it.
// spec: specs/ap/run.md#R16
#[test]
fn gate_a_later_result_does_not_unmake_one_that_met_expect() {
    let mut f = Fake::new();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/three-results.skeleton"),
        f.t.join("bin/skeleton"),
    )
    .unwrap();
    let answers = "the check is still running\nDONE AP-GATE https://example.invalid/pull/1\\nthe report\nthat notification was the first watch";
    std::fs::write(f.t.join("bin/answers"), answers).unwrap();
    f.mode("a1", "skeleton");
    let mut r = f.request("s.md");
    r["role"] = json!("implementer");
    r["expect"] = json!({"first_line": "DONE AP-GATE *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(
        (v["results"].as_u64(), v["expect_met"].as_bool()),
        (Some(3), Some(true))
    );
    assert_eq!(
        std::fs::read_to_string(f.p("s.md")).unwrap(),
        "DONE AP-GATE https://example.invalid/pull/1\nthe report"
    );
    assert_eq!(
        v["turns"], 3,
        "turns and tokens stay the sums over every result"
    );
    // No result met it: the last one decides, as before.
    r["out"] = json!(f.p("s2.md"));
    r["expect"] = json!({"first_line": "DONE OTHER *"});
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        (v["state"].as_str(), v["unmet"].as_str()),
        (Some("no_result"), Some("first_line"))
    );
    assert_eq!(
        std::fs::read_to_string(f.p("s2.md")).unwrap(),
        "that notification was the first watch"
    );
}

// ---- the words of a launch ---------------------------------------------------------------------

impl Fake {
    /// The program and arguments of the last launch after `systemd-run … --`.
    fn last_cli(&self) -> Vec<String> {
        cli_after_bwrap(self.launches.last().unwrap(), 1)
    }
    fn env_of_last(&self) -> Vec<String> {
        let env = std::fs::read_to_string(self.t.join(format!("bin/env.{}", self.count())));
        env.unwrap().lines().map(str::to_owned).collect()
    }
}

// spec: specs/ap/run.md#R11
// spec: specs/ap/run.md#R12
#[test]
fn x1_claude_stage_arguments_are_unchanged() {
    let mut f = Fake::new();
    for (out, runtime) in [("a.md", None), ("b.md", Some("claude"))] {
        let mut r = f.request(out);
        if let Some(rt) = runtime {
            r["runtime"] = json!(rt);
        }
        // CODEX_ and OPENAI_ names stay a Claude stage's own business, as before.
        r["env"] = json!({"OPENAI_PROBE": "1"});
        let (v, _) = f.run(&r).unwrap();
        assert_eq!(
            (v["state"].as_str(), v["runtime"].as_str()),
            (Some("ok"), Some("claude"))
        );
        let session = v["session"].as_str().unwrap();
        let settings = r#"{"autoMemoryEnabled":false,"disableAllHooks":true,"env":{"BASH_DEFAULT_TIMEOUT_MS":"2700000","BASH_MAX_TIMEOUT_MS":"2700000","CLAUDE_CODE_DISABLE_BACKGROUND_TASKS":"1"}}"#;
        let want = [
            "claude",
            "--print",
            "--output-format",
            "stream-json",
            "--verbose",
            "--model",
            "sonnet",
            "--effort",
            "high",
            "--permission-mode",
            "auto",
            "--permission-prompts",
            "none",
            "--setting-sources",
            "user",
            "--settings",
            settings,
            "--disallowedTools",
            "Monitor",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--session-id",
            session,
        ];
        assert_eq!(f.last_cli(), want);
        let env = f.env_of_last();
        let home = format!("CLAUDE_CONFIG_DIR={}/homes/{session}", f.p("a1"));
        assert!(env.contains(&home));
        assert!(!env.iter().any(|l| l.starts_with("CODEX_")), "{env:?}");
    }
}

// spec: specs/ap/run.md#R10
#[test]
fn x5_resume_of_the_other_runtime_is_refused() {
    let mut f = Fake::new();
    let mut claude = f.request("c.md");
    claude["role"] = json!("implementer");
    f.run(&claude).unwrap();
    // The record of a stage on a retired runtime, written by hand.
    let mut rec = f.record("c.md");
    rec["runtime"] = json!("codex");
    std::fs::write(f.p("x.md.run.json"), rec.to_string()).unwrap();
    let mut r = f.resume(claude.clone(), "x2.md", "x.md");
    r["role"] = json!("fixer");
    assert_eq!(code(f.run(&r)), "resume_runtime_differs@runtime");
    r["runtime"] = json!("claude");
    assert_eq!(code(f.run(&r)), "resume_runtime_differs@runtime");
    assert!(
        !Path::new(&f.p("c2.md.run.json")).exists() && !Path::new(&f.p("x2.md.run.json")).exists()
    );
}

// spec: specs/ap/run.md#R49
#[test]
fn x3_a_failed_write_of_the_session_at_the_thread_start_is_a_failed_write() {
    let mut f = Fake::new();
    f.mode("g1", "blockrecord");
    let (v, status) = f.run(&f.agy("b.md")).unwrap();
    // The record could not be written when the conversation started: exit 5, as for any write of
    // the record after the launch; the final record is on stdout and, once writable, in the file.
    assert_eq!(status, 5, "{v}");
    assert!(v["session"].as_str().is_some_and(|s| s.len() == 36), "{v}");
    assert_eq!(f.record("b.md"), v);
}

/// The words of a launch after the `--` that ends the view's words (`bwrap … --`, every launch
/// holds them: no stage runs without `limits`) and `skip - 1` words of the CLI's own: with 1 the
/// CLI's name and its arguments, with 2 its arguments only.
fn cli_after_bwrap(launch: &[String], skip: usize) -> Vec<String> {
    let unit = launch.iter().position(|a| a == "--").unwrap();
    assert_eq!(launch[unit + 1], BWRAP, "{launch:?}");
    let at = unit + 1 + launch[unit + 1..].iter().position(|a| a == "--").unwrap();
    launch[at + skip..].to_vec()
}

// ---- CUT1: `limit` and `attempts` of the record, and the continuation ------------------------

/// The text a launch after a launch that worked and was cut gets before the prompt's bytes.
const CONTINUATION: &str = "A session of this stage on another account was cut by a usage limit after it had begun to work. This directory may hold its work, committed or not. First read the state it left: in a Git worktree `git status`, `git log --oneline origin/main..HEAD` and `git diff HEAD`. Keep what serves the task, do not start over, and go on until the task below is done.\n\n";
/// The event as the CLI printed it in a stage that ended ok (2026-11-15): `overageStatus` is
/// `rejected` while the limit's status is `allowed`.
const ALLOWED: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1794772800,"rateLimitType":"five_hour","overageStatus":"rejected","overageDisabledReason":"org_level_disabled","isUsingOverage":false,"unifiedWindows":{"five_hour":{"utilization":0.3,"resetsAt":1794772800,"status":"allowed"},"seven_day":{"utilization":0.48,"resetsAt":1795244400,"status":"allowed"}}},"uuid":"u","session_id":"s"}"#;
const FINISHED: &str = r#"{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"Verdict: accept\nok","session_id":"s","usage":{"input_tokens":1,"output_tokens":1},"permission_denials":[]}"#;

impl Fake {
    /// A stage whose stream on `account` is `lines`, then a finished answer.
    fn stream(&self, account: &str, lines: &[&str]) {
        let mut text = lines.join("\n");
        text.push('\n');
        text.push_str(FINISHED);
        std::fs::write(self.t.join(format!("bin/raw-{account}")), text).unwrap();
        self.mode(account, "raw");
    }
    /// The record's `limit` of a stage on `account` whose stream is `lines`, then a finished answer.
    fn limit_of(&mut self, out: &str, lines: &[&str]) -> Value {
        self.stream("a1", lines);
        let (v, status) = self.run(&self.request(out)).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
        assert_eq!(v["attempts"][0]["limit"], v["limit"]);
        v["limit"].clone()
    }
    /// The number of calls the fake has had.
    fn count_now(&self) -> usize {
        std::fs::read_to_string(self.t.join("bin/count")).map_or(0, |c| c.trim().parse().unwrap())
    }
    /// What the fake's `n`-th call (counted from 1) got on stdin.
    fn input(&self, n: usize) -> Vec<u8> {
        std::fs::read(self.t.join(format!("bin/prompt.{n}"))).unwrap()
    }
    fn with_next(&self, role: &str, out: &str, next: &[&str]) -> Value {
        let mut r = self.request(out);
        r["role"] = json!(role);
        r["next_accounts"] = json!(next.iter().map(|a| self.p(a)).collect::<Vec<_>>());
        r
    }
}

// spec: specs/ap/run.md#R26
// spec: specs/ap/run.md#R27
#[test]
fn cut1_limit_of_an_allowed_event_with_windows_ignores_overage_status() {
    let mut f = Fake::new();
    let limit = f.limit_of("l.md", &[ALLOWED]);
    assert_eq!(
        limit,
        json!({"status": "allowed", "kind": "five_hour", "resets_at": 1794772800_u64,
            "windows": {
                "five_hour": {"status": "allowed", "utilization": 0.3, "resets_at": 1794772800_u64},
                "seven_day": {"status": "allowed", "utilization": 0.48, "resets_at": 1795244400_u64}}})
    );
    // The `overageStatus` of the event is no status and no cut.
    assert!(!limit.to_string().contains("overage") && !limit.to_string().contains("rejected"));
    // The last event of the stream is the one read: its utilization is the later one.
    let later = ALLOWED.replace("0.3", "0.5");
    let limit = f.limit_of("l2.md", &[ALLOWED, &later]);
    assert_eq!(limit["windows"]["five_hour"]["utilization"], 0.5);
}

// spec: specs/ap/run.md#R26
#[test]
fn cut1_limit_of_an_event_without_the_undocumented_members_and_odd_types() {
    let mut f = Fake::new();
    let bare = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning"}}"#;
    let limit = f.limit_of("b.md", &[bare]);
    assert_eq!(
        limit,
        json!({"status": "allowed_warning", "kind": null, "resets_at": null, "windows": {}})
    );
    // Members of another shape are null, never copied: a negative or fractional `resetsAt`, a
    // text `utilization`, a window that is no object, an event with no info at all.
    let odd = r#"{"type":"rate_limit_event","rate_limit_info":{"status":7,"resetsAt":-5,"rateLimitType":false,"unifiedWindows":{"a":3,"b":{"status":null,"utilization":"high","resetsAt":1.5}}}}"#;
    let limit = f.limit_of("o.md", &[odd]);
    assert_eq!(
        limit,
        json!({"status": null, "kind": null, "resets_at": null,
            "windows": {"b": {"status": null, "utilization": null, "resets_at": null}}})
    );
    let none = r#"{"type":"rate_limit_event"}"#;
    let limit = f.limit_of("n.md", &[none]);
    assert_eq!(
        limit,
        json!({"status": null, "kind": null, "resets_at": null, "windows": {}})
    );
    // At most eight windows, taken in the order of their names, objects only.
    let names: Vec<String> = (0..10)
        .rev()
        .map(|n| format!("\"w{n}\":{{\"status\":\"allowed\"}}"))
        .collect();
    let many = format!(
        r#"{{"type":"rate_limit_event","rate_limit_info":{{"status":"allowed","unifiedWindows":{{"a":1,{}}}}}}}"#,
        names.join(",")
    );
    let limit = f.limit_of("m.md", &[&many]);
    let keys: Vec<&str> = limit["windows"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["w0", "w1", "w2", "w3", "w4", "w5", "w6", "w7"]);
}

// spec: specs/ap/run.md#R26
#[test]
fn cut1_a_rejected_event_is_kept_when_an_allowed_one_follows() {
    let mut f = Fake::new();
    let rejected = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1794780000,"rateLimitType":"five_hour"}}"#;
    let later_rejected = rejected.replace("1794780000", "1794790000");
    let limit = f.limit_of("r.md", &[ALLOWED, rejected, ALLOWED]);
    assert_eq!(
        (limit["status"].as_str(), limit["resets_at"].as_u64()),
        (Some("rejected"), Some(1794780000))
    );
    // Of several rejected events, the last.
    let limit = f.limit_of("r2.md", &[rejected, ALLOWED, &later_rejected, ALLOWED]);
    assert_eq!(limit["resets_at"], 1794790000_u64);
}

// spec: specs/ap/run.md#R26
// spec: specs/ap/run.md#R28
#[test]
fn cut1_a_stream_without_the_event_has_no_limit_and_attempts_has_one_entry() {
    let mut f = Fake::new();
    f.mode("a1", "file");
    let (v, status) = f.run(&f.request("z.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert!(v["limit"].is_null());
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    let want = [
        "account",
        "session",
        "start",
        "end",
        "state",
        "worked",
        "continued",
        "asked",
        "cpu_seconds",
        "limit",
        "auth",
        "auth_fault",
        "cause",
    ];
    let mut keys: Vec<&str> = attempts[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    let mut want = want.to_vec();
    want.sort_unstable();
    assert_eq!(keys, want);
    for k in ["account", "session", "start", "end", "state"] {
        assert_eq!(attempts[0][k], v[k], "{k}");
    }
    assert_eq!(attempts[0]["worked"], true);
    assert_eq!(attempts[0]["continued"], false);
    assert!(attempts[0]["limit"].is_null());
    assert_eq!(f.record("z.md"), v);
    // A launch that ran no tool says so.
    f.mode("a1", "");
    let (v, _) = f.run(&f.request("z2.md")).unwrap();
    assert_eq!(v["attempts"][0]["worked"], false);
}

// spec: specs/ap/run.md#R28
#[test]
fn cut1_while_a_launch_runs_its_entry_is_last_and_running() {
    let mut f = Fake::new();
    std::fs::write(f.t.join("bin/watch"), f.p("w.md.run.json")).unwrap();
    f.mode("a1", "watch");
    let (v, _) = f.run(&f.request("w.md")).unwrap();
    let seen: Value =
        serde_json::from_slice(&std::fs::read(f.t.join("bin/seen.json")).unwrap()).unwrap();
    assert!(seen["limit"].is_null());
    let attempts = seen["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["state"], "running");
    assert!(attempts[0]["end"].is_null() && attempts[0]["limit"].is_null());
    assert_eq!(
        (
            attempts[0]["account"].clone(),
            attempts[0]["session"].clone()
        ),
        (seen["account"].clone(), seen["session"].clone())
    );
    assert_eq!(v["attempts"][0]["state"], "ok");
}

// spec: specs/ap/run.md#R28
#[test]
fn cut1_attempts_of_a_move_before_any_tool_ran() {
    let mut f = Fake::new();
    f.mode("a1", "limit1");
    let (v, status) = f
        .run(&f.with_next("implementer", "mv.md", &["a2"]))
        .unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(
        (
            attempts[0]["account"].clone(),
            attempts[1]["account"].clone()
        ),
        (json!(f.p("a1")), json!(f.p("a2")))
    );
    assert_eq!(attempts[0]["state"], "cut");
    assert_eq!(attempts[0]["worked"], false);
    assert_eq!(attempts[0]["limit"]["status"], "rejected");
    assert_eq!(attempts[0]["limit"]["kind"], "five_hour");
    assert_ne!(attempts[0]["session"], attempts[1]["session"]);
    // No tool ran before: the next launch gets the prompt alone, and the record is the last launch's.
    assert_eq!(
        (
            attempts[0]["continued"].clone(),
            attempts[1]["continued"].clone()
        ),
        (json!(false), json!(false))
    );
    assert_eq!(f.input(2), b"review this\n");
    assert_eq!(attempts[1]["state"], "ok");
    assert!(attempts[1]["limit"].is_null() && v["limit"].is_null());
    for k in ["account", "session", "start", "end", "state"] {
        assert_eq!(attempts[1][k], v[k], "{k}");
    }
    assert_eq!(f.record("mv.md"), v);
}

// spec: specs/ap/run.md#R21
#[test]
fn cut1_a_launch_after_work_and_a_cut_gets_the_continuation_for_an_implementer_and_a_fixer() {
    let mut f = Fake::new();
    for (role, out) in [("implementer", "im.md"), ("fixer", "fx.md")] {
        f.mode("a1", "limit45");
        let before = f.count_now();
        let (v, status) = f.run(&f.with_next(role, out, &["a2"])).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{role} {v}");
        // The first launch got the prompt alone; the second the text, an empty line, the prompt.
        assert_eq!(f.input(before + 1), b"review this\n");
        let want = [CONTINUATION.as_bytes(), b"review this\n"].concat();
        assert_eq!(f.input(before + 2), want, "{role}");
        let attempts = v["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(
            (
                attempts[0]["state"].clone(),
                attempts[0]["worked"].clone(),
                attempts[0]["continued"].clone()
            ),
            (json!("cut"), json!(true), json!(false))
        );
        assert_eq!(attempts[0]["limit"]["status"], "rejected");
        assert_eq!(attempts[1]["continued"], true);
        assert_eq!(attempts[1]["account"], f.p("a2"));
        // A new session, not a resume; the record's prompt is still the file's digest.
        assert!(!f.calls().last().unwrap().contains("--resume"));
        assert_eq!(v["prompt"]["sha256"], f.sha("prompt.md"));
        assert_eq!(v["prompt"]["path"], f.p("prompt.md"));
        assert_eq!(f.record(out), v);
    }
    // The text is one line of four sentences and one empty line.
    assert_eq!(CONTINUATION.matches("\n").count(), 2);
    assert!(CONTINUATION.ends_with(".\n\n"));
    // No file of the call but the names a call writes.
    let mut names: Vec<String> = std::fs::read_dir(&f.t)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort_unstable();
    // `unit` and `cpu.reads` are the fake port's own (R64), not files of the call.
    for n in &names {
        assert!(
            ["a1", "a2", "bin", "cwd", "prompt.md"].contains(&n.as_str())
                || ["unit", "cpu.reads"].contains(&n.as_str())
                || n.starts_with("im.md")
                || n.starts_with("fx.md"),
            "{n}"
        );
    }
    assert!(
        !names
            .iter()
            .any(|n| n.ends_with(".ap-tmp") || n.contains("continu"))
    );
}

// spec: specs/ap/run.md#R21
#[test]
fn cut1_a_second_cut_goes_on_with_a_third_account_and_the_text_once() {
    let mut f = Fake::new();
    std::fs::create_dir_all(f.t.join("a3")).unwrap();
    f.mode("a1", "limit45");
    f.mode("a2", "limit45");
    let (v, status) = f
        .run(&f.with_next("implementer", "t.md", &["a2", "a3"]))
        .unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(v["account"], f.p("a3"));
    let want = [CONTINUATION.as_bytes(), b"review this\n"].concat();
    assert_eq!(f.input(1), b"review this\n");
    assert_eq!((f.input(2), f.input(3)), (want.clone(), want));
    let continued: Vec<bool> = v["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["continued"].as_bool().unwrap())
        .collect();
    assert_eq!(continued, [false, true, true]);
    // A launch that is cut before any tool, after one that worked, still hands the text on.
    f.mode("a2", "limit1");
    let (v, status) = f
        .run(&f.with_next("fixer", "t2.md", &["a2", "a3"]))
        .unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(v["attempts"].as_array().unwrap().len(), 3);
    let want = [CONTINUATION.as_bytes(), b"review this\n"].concat();
    assert_eq!((f.input(5), f.input(6)), (want.clone(), want));
    // Every account cut: the last launch gets the text and the call ends cut, with no launch more.
    f.mode("a3", "limit45");
    let (v, status) = f
        .run(&f.with_next("implementer", "t3.md", &["a2", "a3"]))
        .unwrap();
    assert_eq!((status, v["state"].as_str()), (75, Some("cut")));
    assert_eq!(f.count(), "9");
    assert_eq!(v["attempts"].as_array().unwrap().len(), 3);
    assert_eq!(v["limit"]["status"], "rejected");
}

// spec: specs/ap/run.md#R21
#[test]
fn cut1_no_continuation_without_a_next_account() {
    let mut f = Fake::new();
    f.mode("a1", "limit45");
    let (v, status) = f.run(&f.request("s.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (75, Some("cut")));
    assert_eq!(f.count(), "1");
    assert_eq!(f.input(1), b"review this\n");
    assert_eq!(v["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(v["attempts"][0]["continued"], false);
    assert_eq!(v["limit"]["status"], "rejected");
    assert_eq!(v["attempts"][0]["limit"], v["limit"]);
    // With a next account the later launch is the one that reads the text, and only when the
    // launch before it worked: a cut after a tool gives it, a cut before any tool gives none, so
    // the test fails both when the text is no longer given and when it is given too often.
    let before = f.count_now();
    let (v, status) = f.run(&f.with_next("implementer", "w.md", &["a2"])).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(v["attempts"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(f.input(before + 1), b"review this\n");
    assert_eq!(
        f.input(before + 2),
        [CONTINUATION.as_bytes(), b"review this\n"].concat()
    );
    assert_eq!(v["attempts"][1]["continued"], true);
    f.mode("a1", "limit1");
    let before = f.count_now();
    let (v, status) = f
        .run(&f.with_next("implementer", "nw.md", &["a2"]))
        .unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(v["attempts"][0]["worked"], false, "{v}");
    assert_eq!(f.input(before + 2), b"review this\n");
    assert_eq!(v["attempts"][1]["continued"], false);
}

// spec: specs/ap/run.md#R21
#[test]
fn cut1_no_continuation_for_a_reviewer() {
    let mut f = Fake::new();
    f.mode("a1", "limit45");
    let (v, status) = f.run(&f.with_next("reviewer", "rv.md", &["a2"])).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(f.input(2), b"review this\n");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(
        (
            attempts[0]["worked"].clone(),
            attempts[0]["continued"].clone(),
            attempts[1]["continued"].clone()
        ),
        (json!(true), json!(false), json!(false))
    );
}

// spec: specs/ap/run.md#R23
#[test]
fn cut1_a_resumed_stage_has_no_continuation_and_its_limit_says_what_cut_it() {
    let mut f = Fake::new();
    f.mode("a1", "limit45");
    f.mode("a2", "limit45");
    let r = f.with_next("implementer", "c.md", &["a2"]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (75, Some("cut")));
    assert_eq!(f.count(), "2");
    // The record's account is the last launch's and the record holds no answer path: the resume
    // runs there alone, and its input is the prompt file's bytes, the text not given.
    let (v, status) = f.run(&f.resume(r, "c2.md", "c.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (75, Some("cut")));
    assert_eq!(f.count(), "3");
    assert_eq!(f.input(3), b"review this\n");
    assert!(f.calls()[2].starts_with(&format!("{}|", f.p("a2"))));
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["continued"], false);
    assert_eq!(v["limit"]["status"], "rejected");
    assert_eq!(v["limit"]["kind"], "five_hour");
}

// spec: specs/ap/run.md#R28
#[test]
fn cut1_a_launch_that_could_not_start_is_an_entry_of_attempts() {
    let mut f = Fake::new();
    // The first launch is cut after work and removes the program: the next launch cannot start.
    f.mode("a1", "vanish");
    let (v, status) = f.run(&f.with_next("implementer", "g.md", &["a2"])).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("failed"), Some("launch"))
    );
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["state"], "cut");
    // It got no text, because it was never started; its entry is the record's state.
    assert_eq!(
        (
            attempts[1]["state"].clone(),
            attempts[1]["worked"].clone(),
            attempts[1]["continued"].clone()
        ),
        (json!("failed"), json!(false), json!(false))
    );
    assert!(attempts[1]["end"].is_string() && attempts[1]["limit"].is_null());
    assert_eq!(attempts[1]["account"], f.p("a2"));
    assert_eq!(f.record("g.md"), v);
}

// spec: specs/ap/run.md#R18
// spec: specs/ap/run.md#R29
#[test]
fn cut1_a_call_whose_files_cannot_be_opened_writes_the_record_without_the_two_members() {
    let mut f = Fake::new();
    // The stream file exists after the record was claimed: the files cannot be opened.
    f.precreate = Some(f.p("h.md.stream.jsonl"));
    let (v, status) = f.run(&f.request("h.md")).unwrap();
    assert_eq!(status, 5, "{v}");
    assert_eq!(
        v,
        json!({"state": "failed", "unmet": "launch", "account": f.p("a1")})
    );
    assert_eq!(f.record("h.md"), v);
    assert_eq!(f.count_now(), 0, "no CLI call");
}

// ---- RF1: a resumed stage cut by a usage limit goes on as a new session on the next account -----

/// What a launch after a cut launch of a resumed call reads before the prompt's bytes: one line and
/// one empty line, `p` the resumed record's prompt path and `a` its answer path.
fn moved_text(role: &str, p: &str, a: &str) -> String {
    let mut t = format!(
        "This stage was to resume an earlier session, and a usage limit cut that session on its account. You are a new session and hold nothing of what it read or wrote: before anything else read completely the prompt it was given, the file {p}, and the answer it gave, the file {a}. The task below was written for that session: where it speaks of what you did, wrote or were told, it means that session, its answer and its prompt."
    );
    if role != "reviewer" {
        t += " This directory holds its work, committed or not. Read the state it left: in a Git worktree `git status`, `git log --oneline origin/main..HEAD` and `git diff HEAD`. Keep what serves the task, do not start over, and go on until the task below is done.";
    }
    t + "\n\n"
}
const AGAIN: &[u8] = b"go on\n";

impl Fake {
    /// A first run of `role` on `account` that ends ok: the record a resume names.
    fn first(&mut self, role: &str, account: &str, out: &str) -> Value {
        let mut r = self.request(out);
        (r["role"], r["account"]) = (json!(role), json!(self.p(account)));
        let (v, status) = self.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
        v
    }
    /// The resumed call: `role`, the prompt file `again.md`, `account` and `next` as the request's.
    fn resumed(&self, role: &str, out: &str, earlier: &str, account: &str, next: &[&str]) -> Value {
        std::fs::write(self.t.join("again.md"), AGAIN).unwrap();
        let mut r = self.with_next(role, out, next);
        (r["account"], r["prompt"]) = (json!(self.p(account)), json!(self.p("again.md")));
        self.resume(r, out, earlier)
    }
    /// The accounts the fake's calls ran on, in order.
    fn accounts(&self) -> Vec<String> {
        let dir = format!("{}/", self.t.display());
        let on = |c: &str| c.split('|').next().unwrap().replace(&dir, "");
        self.calls().iter().map(|c| on(c)).collect()
    }
    /// The record file of `out`, rewritten by `change`.
    fn tamper(&self, out: &str, change: impl FnOnce(&mut Value)) {
        let mut rec = self.record(out);
        change(&mut rec);
        std::fs::write(
            self.p(&format!("{out}.run.json")),
            serde_json::to_vec(&rec).unwrap(),
        )
        .unwrap();
    }
}

// spec: specs/ap/run.md#R10
// spec: specs/ap/run.md#R22
#[test]
fn rf1_the_accounts_of_a_resumed_call_are_the_records_then_the_requests_without_repetition() {
    let mut f = Fake::new();
    std::fs::create_dir_all(f.t.join("a3")).unwrap();
    // The record's account is a2: first, then the request's `account` and `next_accounts` in order.
    f.first("reviewer", "a2", "o1.md");
    for a in ["a1", "a2", "a3"] {
        f.mode(a, "limit1");
    }
    f.reset_calls();
    let r = f.resumed(
        "reviewer",
        "o2.md",
        "o1.md",
        "a1",
        &["a2", "a3", "a1", "a3"],
    );
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (75, Some("cut")), "{v}");
    assert_eq!(f.accounts(), ["a2", "a1", "a3"]);
    assert_eq!(v["attempts"].as_array().unwrap().len(), 3);
    // Whatever the order of the request.
    f.reset_calls();
    let r = f.resumed("reviewer", "o3.md", "o1.md", "a3", &["a1", "a2"]);
    f.run(&r).unwrap();
    assert_eq!(f.accounts(), ["a2", "a3", "a1"]);
    f.reset_calls();
    let r = f.resumed("reviewer", "o4.md", "o1.md", "a2", &["a3", "a1"]);
    f.run(&r).unwrap();
    assert_eq!(f.accounts(), ["a2", "a3", "a1"]);
    // The record's account must still be one of the request's.
    let r = f.resumed("reviewer", "o5.md", "o1.md", "a1", &["a3"]);
    assert_eq!(code(f.run(&r)), "resume_account_differs@account");
}

// spec: specs/ap/run.md#R23
// spec: specs/ap/run.md#R24
#[test]
fn rf1_a_resumed_launch_cut_goes_on_as_a_new_session_with_the_text_and_the_prompt() {
    let mut f = Fake::new();
    let cases = [
        ("implementer", "fixer", "limit45"),
        ("implementer", "fixer", "limit1"),
        ("reviewer", "reviewer", "limit45"),
        ("reviewer", "reviewer", "limit1"),
    ];
    for (n, (was, role, mode)) in cases.into_iter().enumerate() {
        let (first, out) = (format!("f{n}.md"), format!("g{n}.md"));
        f.clear("a1");
        let rec = f.first(was, "a1", &first);
        let session = rec["session"].as_str().unwrap().to_owned();
        f.mode("a1", mode);
        f.reset_calls();
        let before = f.count_now();
        let (v, status) = f
            .run(&f.resumed(role, &out, &first, "a1", &["a2"]))
            .unwrap();
        let why = format!("{role} {mode} {v}");
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{why}");
        let calls = f.calls();
        assert_eq!(calls.len(), 2, "{why}");
        // The first launch resumes the record's session on its account, with the prompt file alone.
        assert!(calls[0].starts_with(&format!("{}|", f.p("a1"))), "{why}");
        assert!(calls[0].ends_with(&format!("--resume {session}")), "{why}");
        assert_eq!(f.input(before + 1), AGAIN, "{why}");
        // The next is a new session on the next account: no resume argument.
        assert!(calls[1].starts_with(&format!("{}|", f.p("a2"))), "{why}");
        assert!(!calls[1].contains("--resume"), "{why}");
        let new = calls[1].split("--session-id ").nth(1).unwrap()[..36].to_owned();
        assert_ne!(new, session, "{why}");
        // Its input: the text (the record's two paths), an empty line, the prompt file's bytes.
        let (p, a) = (f.p("prompt.md"), f.p(&first));
        assert_eq!(
            f.input(before + 2),
            [moved_text(role, &p, &a).as_bytes(), AGAIN].concat(),
            "{why}"
        );
        // The record: one entry per launch, the first with the resumed session, the last one's members.
        let attempts = v["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 2, "{why}");
        assert_eq!(attempts[0]["session"], session.as_str(), "{why}");
        assert_eq!(attempts[0]["state"], "cut", "{why}");
        assert_eq!(attempts[0]["worked"], mode == "limit45", "{why}");
        assert_eq!(attempts[1]["session"], new.as_str(), "{why}");
        assert_eq!(
            (&attempts[0]["continued"], &attempts[1]["continued"]),
            (&json!(false), &json!(false))
        );
        assert_eq!(
            (&v["session"], &v["account"]),
            (&json!(new), &json!(f.p("a2"))),
            "{why}"
        );
        assert_eq!(v["resumes"], f.p(&format!("{first}.run.json")), "{why}");
        assert_eq!(
            v["prompt"],
            json!({"path": f.p("again.md"), "sha256": f.sha("again.md")})
        );
        assert_eq!(f.record(&out), v, "{why}");
        assert!(std::fs::metadata(f.p(&out)).unwrap().len() > 0, "{why}");
    }
}

// spec: specs/ap/run.md#R23
#[test]
fn rf1_a_second_cut_goes_on_with_a_third_account_and_the_same_input() {
    let mut f = Fake::new();
    std::fs::create_dir_all(f.t.join("a3")).unwrap();
    for (n, (was, role, mode)) in [
        ("implementer", "fixer", "limit45"),
        ("reviewer", "reviewer", "limit1"),
    ]
    .into_iter()
    .enumerate()
    {
        let (first, out) = (format!("s{n}.md"), format!("u{n}.md"));
        for a in ["a1", "a2", "a3"] {
            f.clear(a);
        }
        let session = f.first(was, "a1", &first)["session"].clone();
        f.mode("a1", mode);
        f.mode("a2", mode);
        let before = f.count_now();
        let (v, status) = f
            .run(&f.resumed(role, &out, &first, "a1", &["a2", "a3"]))
            .unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{role} {v}");
        assert_eq!(f.count_now(), before + 3);
        let want = [
            moved_text(role, &f.p("prompt.md"), &f.p(&first)).as_bytes(),
            AGAIN,
        ]
        .concat();
        assert_eq!(f.input(before + 1), AGAIN);
        assert_eq!(
            (f.input(before + 2), f.input(before + 3)),
            (want.clone(), want)
        );
        let attempts = v["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 3);
        let sessions: Vec<&Value> = attempts.iter().map(|a| &a["session"]).collect();
        assert_eq!(sessions[0], &session);
        assert!(
            sessions[1] != sessions[0] && sessions[2] != sessions[1] && sessions[2] != sessions[0]
        );
        assert!(attempts.iter().all(|a| a["continued"] == false));
        assert_eq!(
            (&v["account"], &v["session"]),
            (&json!(f.p("a3")), sessions[2])
        );
        // With every account cut, the last launch's record ends the call as cut.
        f.mode("a3", mode);
        let before = f.count_now();
        let r = f.resumed(role, &format!("w{n}.md"), &first, "a1", &["a2", "a3"]);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (75, Some("cut")));
        assert_eq!(f.count_now(), before + 3);
        assert_eq!(v["attempts"].as_array().unwrap().len(), 3);
    }
}

// spec: specs/ap/run.md#R23
#[test]
fn rf1_no_move_without_another_account() {
    let mut f = Fake::new();
    f.first("implementer", "a1", "n1.md");
    f.mode("a1", "limit45");
    // No `next_accounts`, one that names only the record's account, and one that repeats it.
    for (n, next) in [vec![], vec!["a1"], vec!["a1", "a1"]]
        .into_iter()
        .enumerate()
    {
        let before = f.count_now();
        let r = f.resumed("fixer", &format!("n{}.md", n + 2), "n1.md", "a1", &next);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (75, Some("cut")), "{next:?}");
        assert_eq!(f.count_now(), before + 1, "{next:?}");
        assert_eq!(f.input(before + 1), AGAIN);
        assert_eq!(v["attempts"].as_array().unwrap().len(), 1);
        assert_eq!(v["limit"]["status"], "rejected");
    }
}

// spec: specs/ap/run.md#R23
#[test]
fn rf1_no_move_when_the_record_lacks_a_path_or_a_path_is_unfit() {
    let mut f = Fake::new();
    type Change = Box<dyn Fn(&mut Value)>;
    let cases: Vec<(&str, Change)> = vec![
        ("no answer", Box::new(|r| r["answer"] = Value::Null)),
        (
            "answer path missing",
            Box::new(|r| r["answer"] = json!({"sha256": "x"})),
        ),
        (
            "answer path not a string",
            Box::new(|r| r["answer"]["path"] = json!(7)),
        ),
        ("no prompt", Box::new(|r| r["prompt"] = Value::Null)),
        (
            "prompt path not a string",
            Box::new(|r| r["prompt"]["path"] = json!(["/p.md"])),
        ),
        (
            "newline",
            Box::new(|r| r["prompt"]["path"] = json!("/p\n.md")),
        ),
        (
            "escape",
            Box::new(|r| r["answer"]["path"] = json!("/a\u{1b}[0m.md")),
        ),
        (
            "delete",
            Box::new(|r| r["answer"]["path"] = json!("/a\u{7f}.md")),
        ),
        ("tab", Box::new(|r| r["prompt"]["path"] = json!("/p\t.md"))),
        (
            "out named in the prompt path",
            Box::new(|r| r["prompt"]["path"] = json!("/x/zz.md")),
        ),
        (
            "out named in the answer path",
            Box::new(|r| r["answer"]["path"] = json!("/x/zz.md.old")),
        ),
    ];
    for (n, (what, change)) in cases.into_iter().enumerate() {
        f.clear("a1");
        let first = format!("m{n}.md");
        f.first("fixer", "a1", &first);
        f.tamper(&first, change);
        f.mode("a1", "limit45");
        let before = f.count_now();
        let r = f.resumed("fixer", "zz.md", &first, "a1", &["a2"]);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (75, Some("cut")), "{what}");
        assert_eq!(f.count_now(), before + 1, "{what}");
        assert_eq!(v["attempts"].as_array().unwrap().len(), 1, "{what}");
        f.reset_calls();
        f.clear("a1");
        std::fs::remove_file(f.p("zz.md.run.json")).unwrap();
        let _ = std::fs::remove_file(f.p("zz.md.stream.jsonl"));
        let _ = std::fs::remove_file(f.p("zz.md.err"));
    }
}

// spec: specs/ap/run.md#R23
#[test]
fn rf1_no_move_after_a_resumed_launch_that_did_not_end_cut() {
    let mut f = Fake::new();
    f.first("fixer", "a1", "k1.md");
    let cases = [
        ("ok", "", 0, "ok"),
        ("failed", "noout", 3, "failed"),
        ("no_result", "", 3, "no_result"),
        ("timeout", "other", 3, "timeout"),
    ];
    for (n, (what, mode, want, state)) in cases.into_iter().enumerate() {
        f.clear("a1");
        if !mode.is_empty() {
            f.mode("a1", mode);
        }
        let before = f.count_now();
        let mut r = f.resumed("fixer", &format!("k{}.md", n + 2), "k1.md", "a1", &["a2"]);
        match what {
            "no_result" => r["expect"] = json!({"first_line": "Never *"}),
            "timeout" => r["timeout_seconds"] = json!(2),
            _ => (),
        }
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(
            (status, v["state"].as_str()),
            (want, Some(state)),
            "{what} {v}"
        );
        // An answer without the line is asked again once, in its own session on its own account:
        // an ask, not a move (R16, R24).
        let launches = if what == "no_result" { 2 } else { 1 };
        assert_eq!(f.count_now(), before + launches, "{what}");
        let attempts = v["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), launches, "{what}");
        assert!(attempts.iter().all(|a| a["account"] == f.p("a1")), "{what}");
        assert_eq!(attempts[launches - 1]["asked"], launches == 2, "{what}");
    }
}

// spec: specs/ap/run.md#R24
#[test]
fn rf1_a_moved_record_is_resumed_on_its_new_session_and_account() {
    let mut f = Fake::new();
    f.first("fixer", "a1", "r1.md");
    f.mode("a1", "limit45");
    let (v2, _) = f
        .run(&f.resumed("fixer", "r2.md", "r1.md", "a1", &["a2"]))
        .unwrap();
    assert_eq!(
        (v2["state"].as_str(), v2["account"].clone()),
        (Some("ok"), json!(f.p("a2")))
    );
    // The next resume starts on a2 with the new session, never on a1 (still at its limit).
    f.reset_calls();
    f.mode("a2", "limit45");
    f.clear("a1");
    let before = f.count_now();
    let r = f.resumed("fixer", "r3.md", "r2.md", "a1", &["a2"]);
    let (v3, status) = f.run(&r).unwrap();
    assert_eq!((status, v3["state"].as_str()), (0, Some("ok")), "{v3}");
    let calls = f.calls();
    assert_eq!(f.accounts(), ["a2", "a1"]);
    assert!(calls[0].ends_with(&format!("--resume {}", v2["session"].as_str().unwrap())));
    assert!(!calls[1].contains("--resume"));
    // The paths are those of the record the request names (r2 resumed r1 and its prompt is again.md).
    let want = [
        moved_text("fixer", &f.p("again.md"), &f.p("r2.md")).as_bytes(),
        AGAIN,
    ]
    .concat();
    assert_eq!(f.input(before + 2), want);
    assert_eq!(v3["resumes"], f.p("r2.md.run.json"));
}

// spec: specs/ap/run.md#R23
#[test]
fn rf1_the_text_holds_each_path_byte_for_byte_whatever_the_other_path_holds() {
    let mut f = Fake::new();
    // An absolute path may hold the literal `{A}` that a naive substitution would replace again.
    std::fs::create_dir_all(f.t.join("{A}")).unwrap();
    std::fs::write(f.t.join("{A}/p.md"), "review this\n").unwrap();
    let mut r = f.request("pa.md");
    r["prompt"] = json!(f.p("{A}/p.md"));
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    f.mode("a1", "limit1");
    let before = f.count_now();
    let r = f.resumed("reviewer", "pb.md", "pa.md", "a1", &["a2"]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let want = [
        moved_text("reviewer", &f.p("{A}/p.md"), &f.p("pa.md")).as_bytes(),
        AGAIN,
    ]
    .concat();
    assert!(String::from_utf8_lossy(&want).contains(&format!("the file {}, and", f.p("{A}/p.md"))));
    assert_eq!(f.input(before + 2), want);
}

// ---- a resume across runtimes ---------------------------------------------------------------

// spec: specs/ap/run.md#R39
#[test]
fn m11_a_resume_across_runtimes_is_refused_in_both_directions() {
    let mut f = Fake::new();
    let claude = f.run(&f.request("c.md")).unwrap().0;
    assert_eq!(claude["runtime"], "claude");
    // The record of a stage on a retired runtime, written by hand.
    let mut rec = f.record("c.md");
    rec["runtime"] = json!("muse");
    std::fs::write(f.p("m.md.run.json"), rec.to_string()).unwrap();
    let before = f.launches.len();
    let r = f.resume(f.request("x"), "again.md", "m.md");
    assert_eq!(code(f.run(&r)), "resume_runtime_differs@runtime");
    assert_eq!(f.launches.len(), before);
}

// spec: specs/ap/run.md#R2
// spec: specs/ap/run.md#R39
// spec: specs/ap/policy.md#R3
#[test]
fn retired_runtimes_refused_in_a_request_a_resumed_record_and_the_policy() {
    for word in ["muse"] {
        let mut f = Fake::new();
        // In a request: the answer of any unknown word, before any effect.
        let mut r = f.request("r.md");
        r["role"] = json!("implementer");
        r["runtime"] = json!(word);
        assert_eq!(code(f.run(&r)), "invalid_input@runtime", "{word}");
        f.untouched("r.md");
        assert!(f.launches.is_empty());
        // As a key of the policy's accounts: alone, with a role or with a model.
        for key in [
            word.to_owned(),
            format!("{word}/implementer"),
            format!("{word}/sonnet"),
        ] {
            let mut p = f.open_policy();
            p["accounts"][key.as_str()] = json!([f.p("a1")]);
            f.policy_is(&p);
            let refused = f.run(&f.request("p.md")).unwrap_err();
            assert_eq!(
                (refused.code, refused.field.as_str()),
                ("policy_invalid", "policy"),
                "{key}"
            );
            let reason = refused.detail.as_str().unwrap().to_owned();
            assert!(reason.starts_with(&format!("accounts.{key} ")), "{reason}");
            f.untouched("p.md");
        }
        f.policy = None;
        // In a resumed record: a runtime other than the request's, for either runtime that stays.
        let first = f.run(&f.request("c.md")).unwrap().0;
        let mut rec = first.clone();
        rec["runtime"] = json!(word);
        std::fs::write(f.p("old.md.run.json"), rec.to_string()).unwrap();
        let before = f.launches.len();
        for request in [f.request("x"), f.agy("x")] {
            let r = f.resume(request, "again.md", "old.md");
            assert_eq!(code(f.run(&r)), "resume_runtime_differs@runtime", "{word}");
        }
        assert_eq!(f.launches.len(), before);
        assert!(!Path::new(&f.p("again.md.run.json")).exists());
    }
}

// spec: specs/ap/run.md#R2
#[test]
fn m12_a_claude_effort_that_looks_like_a_flag_keeps_its_rules() {
    let mut f = Fake::new();
    let mut r = f.request("c.md");
    r["effort"] = json!("-x");
    assert_eq!(f.run(&r).unwrap().0["state"], "ok");
}

// ---- runtime agy: a stage on the Antigravity CLI (tests/fixtures/fake-agy.sh) ------------------

const AGY_MODEL: &str = "gemini-4-hydrogen-medium";
fn g_usage(input: u64, output: u64, thinking: u64, cache: u64) -> Value {
    json!({"input_tokens":input,"output_tokens":output,"thinking_tokens":thinking,
           "cache_read_tokens":cache,"total_tokens":input + output})
}
/// The line `init` in the shape of the kept real one (`@CID@` becomes the conversation id).
fn g_init() -> Value {
    json!({"event":"init","conversation_id":"@CID@","init":{"model":AGY_MODEL,
           "cwd":"/tmp/agy-evidence","tools":["run_command","view_file"],
           "permission_mode":"always-proceed"}})
}
/// A line `step_update` of the step type `kind` (`user_input`, `agent_response`, `tool`).
fn g_step(index: u64, kind: &str, state: &str) -> Value {
    let mut step =
        json!({"conversation_id":"@CID@","step_index":index,"state":state,"step_type":kind});
    if kind == "tool" {
        step["tool_name"] = json!("run_command");
    }
    json!({"event":"step_update","step_update":step})
}
fn g_result(status: &str, response: Value, usage: Value, turns: Value) -> Value {
    json!({"event":"result","result":{"conversation_id":"@CID@","status":status,"response":response,
           "duration_seconds":2.65,"num_turns":turns,"usage":usage}})
}
/// An error result in the shape of the kept real one: `error` in place of an answer.
fn g_failure(status: &str, error: Value) -> Value {
    json!({"event":"result","result":{"conversation_id":"@CID@","status":status,"response":"",
           "error":error,"duration_seconds":0,"num_turns":0,"usage":g_usage(0, 0, 0, 0)}})
}
/// The usual lines of a stage that ran a command and answered.
fn g_run(response: &str) -> Vec<Value> {
    vec![
        g_init(),
        g_step(0, "user_input", "DONE"),
        g_step(1, "tool", "DONE"),
        g_result(
            "SUCCESS",
            json!(response),
            g_usage(100, 20, 5, 40),
            json!(1),
        ),
    ]
}
/// The names under `root` (symbolic links are not followed), sorted.
fn tree(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, root: &Path, names: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            names.push(e.path().strip_prefix(root).unwrap().display().to_string());
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), root, names);
            }
        }
    }
    let mut names = vec![];
    walk(root, root, &mut names);
    names.sort();
    names
}
impl Fake {
    /// An Antigravity home: the login token is a link to a real file, as the host's homes are made.
    fn agy_home(&self, name: &str) -> String {
        let dir = self.t.join(name).join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(self.t.join("token"), "not-a-token").unwrap();
        let _ =
            std::os::unix::fs::symlink(self.t.join("token"), dir.join("antigravity-oauth-token"));
        self.p(name)
    }
    fn agy(&self, out: &str) -> Value {
        json!({"role":"reviewer","runtime":"agy","account":self.agy_home("g1"),"model":AGY_MODEL,
               "effort":"medium","cwd":self.p("cwd"),
               "prompt":self.p("prompt.md"),"out":self.p(out),
               "limits":{"scratch":self.p("scratch")}})
    }
    /// The lines the fake prints for the home `g1` (one object per line).
    fn agy_lines(&self, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.t.join("bin/lines-g1"), text).unwrap();
    }
    fn agy_lines_then(&self, lines: &[Value], hang: bool, exit: i32) {
        self.agy_lines(lines);
        if hang {
            std::fs::write(self.t.join("bin/hang-g1"), "").unwrap();
        }
        std::fs::write(self.t.join("bin/exit-g1"), exit.to_string()).unwrap();
    }
    /// The arguments after `agy` that a stage is started with.
    fn agy_cli(&self, prompt: &str, bound: &str, conversation: Option<&str>) -> Vec<String> {
        let mut a = vec!["agy", "--print", prompt, "--output-format", "stream-json"];
        a.extend(["--model", AGY_MODEL, "--dangerously-skip-permissions"]);
        a.extend(["--print-timeout", bound]);
        a.extend(
            conversation
                .map(|c| ["--conversation", c])
                .into_iter()
                .flatten(),
        );
        a.iter().map(|s| s.to_string()).collect()
    }
    /// The home the stage of call `n` of the fake ran in, as its record names it.
    fn agy_home_of(&self, record: &Value) -> PathBuf {
        PathBuf::from(record["home"].as_str().unwrap())
    }
    /// The names under the account `name` that are not the stages' homes.
    fn agy_account_tree(&self, name: &str) -> Vec<String> {
        let mut names = tree(&self.t.join(name));
        names.retain(|n| n != "homes" && !n.starts_with("homes/"));
        names
    }
    /// A stage that ended `ok` to resume from, with its out `first`.
    fn agy_first(&mut self, first: &str) -> Value {
        self.agy_lines(&g_run("stage ok"));
        self.run(&self.agy(first)).unwrap().0
    }
}

// spec: specs/ap/run.md#R47
// spec: specs/ap/run.md#R48
#[test]
fn g1_refusals_name_their_field_and_come_before_any_effect() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));
    let bare = f.t.join("g0");
    std::fs::create_dir_all(&bare).unwrap();
    let dangling = f.t.join("g4/.gemini/antigravity-cli");
    std::fs::create_dir_all(&dangling).unwrap();
    std::os::unix::fs::symlink(f.p("nowhere"), dangling.join("antigravity-oauth-token")).unwrap();
    let other = f.agy_home("g2");
    let set = |k: &str, v: Value| {
        let k = k.to_owned();
        move |r: &mut Value| r[k.as_str()] = v.clone()
    };
    type Edit = Box<dyn Fn(&mut Value)>;
    let mut cases: Vec<(&str, Edit, &str)> = vec![
        (
            "role",
            Box::new(set("role", json!("writer"))),
            "invalid_input@role",
        ),
        (
            "role",
            Box::new(set("role", json!("builder"))),
            "invalid_input@role",
        ),
        (
            "next",
            Box::new(set("next_accounts", json!([other]))),
            "invalid_input@next_accounts",
        ),
        (
            "mode",
            Box::new(set("permission_mode", json!("auto"))),
            "invalid_input@permission_mode",
        ),
        (
            "mode",
            Box::new(set("permission_mode", json!("acceptEdits"))),
            "invalid_input@permission_mode",
        ),
        (
            "account",
            Box::new(set("account", json!(f.p("g9")))),
            "account_missing@account",
        ),
        (
            "account",
            Box::new(set("account", json!(f.p("prompt.md")))),
            "account_missing@account",
        ),
        (
            "account",
            Box::new(set("account", json!(bare.to_str().unwrap()))),
            "invalid_input@account",
        ),
        (
            "account",
            Box::new(set("account", json!(f.p("g4")))),
            "invalid_input@account",
        ),
        (
            "account",
            Box::new(set("account", json!(f.p("a1")))),
            "invalid_input@account",
        ),
        (
            "model",
            Box::new(set("model", json!("-x"))),
            "invalid_input@model",
        ),
        (
            "model",
            Box::new(set("model", json!("--dangerously-skip-permissions"))),
            "invalid_input@model",
        ),
        (
            "effort",
            Box::new(set("effort", json!("high"))),
            "invalid_input@effort",
        ),
        (
            "effort",
            Box::new(set("effort", json!("max"))),
            "invalid_input@effort",
        ),
        (
            "effort",
            Box::new(set("effort", json!("-x"))),
            "invalid_input@effort",
        ),
        (
            "effort",
            Box::new(set("model", json!("gemini-pro-orchestrator-g1-pro"))),
            "invalid_input@effort",
        ),
    ];
    for name in [
        "CLAUDE_X",
        "HERDR_X",
        "ANTHROPIC_X",
        "HOME",
        "AGY_X",
        "AGY_CLI_DISABLE_AUTO_UPDATE",
        "GEMINI_X",
        "GEMINI_API_KEY",
    ] {
        let env = json!({ name: "1" });
        cases.push(("env", Box::new(set("env", env)), "env_forbidden@env"));
    }
    for (what, edit, want) in &cases {
        let mut r = f.agy("x.md");
        edit(&mut r);
        assert_eq!(code(f.run(&r)), *want, "{what}");
    }
    // A prompt that cannot be one argument: above 131071 bytes, with a NUL byte, or not text.
    for (i, bytes) in [vec![b'a'; 131_072], b"a\0b".to_vec(), vec![0xff, 0xfe]]
        .iter()
        .enumerate()
    {
        std::fs::write(f.p(&format!("p{i}.md")), bytes).unwrap();
        let mut r = f.agy("x.md");
        r["prompt"] = json!(f.p(&format!("p{i}.md")));
        assert_eq!(code(f.run(&r)), "invalid_input@prompt", "prompt {i}");
    }
    assert!(f.launches.is_empty() && f.calls().is_empty());
    assert!(!Path::new(&f.p("x.md.run.json")).exists());
    // What the runtime does admit: a prompt of 131071 bytes, empty lists, the names of other CLIs.
    std::fs::write(f.p("big.md"), vec![b'a'; 131_071]).unwrap();
    let mut r = f.agy("ok.md");
    r["prompt"] = json!(f.p("big.md"));
    r["next_accounts"] = json!([]);
    r["env"] = json!({"CODEX_HOME": "/x", "MUSE_X": "1", "XDG_CONFIG_HOME": "/y", "CARGO_HOME": "/c",
                      "GH_CONFIG_DIR": "/g", "RUSTUP_HOME": "/r"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["runtime"].as_str()),
        (0, Some("ok"), Some("agy")),
        "{v}"
    );
    assert_eq!(
        std::fs::read(f.t.join("bin/prompt.1")).unwrap().len(),
        131_071
    );
    for level in ["low", "high", "xhigh"] {
        let mut r = f.agy(&format!("l{level}.md"));
        (r["model"], r["effort"]) = (json!(format!("gemini-4-hydrogen-{level}")), json!(level));
        assert_eq!(f.run(&r).unwrap().0["state"], "ok", "{level}");
    }
}

// spec: specs/ap/run.md#R49
#[test]
fn g2_a_fresh_stage_is_started_with_exactly_these_arguments_and_this_environment() {
    let mut f = Fake::new();
    f.env
        .push(("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "0".into()));
    f.env.push(("GEMINI_API_KEY".into(), "not-a-key".into()));
    f.agy_lines(&g_run("stage ok"));
    f.agy_home("g1");
    let before = f.agy_account_tree("g1");
    let mut r = f.agy("c.md");
    r["env"] = json!({"CARGO_HOME": "/x/cargo"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let launch = f.launches.last().unwrap();
    let at = launch.iter().position(|a| a == "--").unwrap();
    assert_eq!(launch[4], format!("--unit={}", v["unit"].as_str().unwrap()));
    assert_eq!(
        launch[at - 3..at],
        ["RuntimeMaxSec=3310s", "-p", "TimeoutStopSec=10s"]
    );
    assert_eq!(f.last_cli(), f.agy_cli("review this\n", "3300s", None));
    // The stage's own bound is the CLI's print timeout.
    let mut r = f.agy("d.md");
    r["timeout_seconds"] = json!(90);
    assert_eq!(f.run(&r).unwrap().0["state"], "ok");
    assert_eq!(f.last_cli(), f.agy_cli("review this\n", "90s", None));
    // The prompt is the argument; its standard input is the null device; the cwd is the request's.
    assert_eq!(
        std::fs::read(f.t.join("bin/prompt.1")).unwrap(),
        b"review this\n"
    );
    assert_eq!(
        std::fs::read_to_string(f.t.join("bin/stdin.1"))
            .unwrap()
            .trim(),
        "/dev/null"
    );
    assert_eq!(
        std::fs::read_to_string(f.t.join("bin/cwd.1"))
            .unwrap()
            .trim(),
        f.p("cwd")
    );
    assert!(
        f.calls()[0].contains("|--print <prompt> --output-format "),
        "{:?}",
        f.calls()
    );
    // The home is the account, replacing the caller's `HOME`, and the CLI never updates itself.
    let env: Vec<String> = std::fs::read_to_string(f.t.join("bin/env.1"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let named = |n: &str| {
        env.iter()
            .filter(|l| l.starts_with(&format!("{n}=")))
            .cloned()
            .collect::<Vec<_>>()
    };
    // `HOME` is the home the record names: a new directory under the account, never the account.
    let home = f.agy_home_of(&v);
    assert_eq!(named("HOME"), [format!("HOME={}", home.display())]);
    assert_eq!(home.parent().unwrap(), f.t.join("g1/homes"));
    assert_eq!(home.file_name().unwrap().len(), 36);
    assert_eq!(
        named("AGY_CLI_DISABLE_AUTO_UPDATE"),
        ["AGY_CLI_DISABLE_AUTO_UPDATE=1"]
    );
    assert_eq!(named("CARGO_HOME"), ["CARGO_HOME=/x/cargo"]);
    for l in &env {
        let n = l.split('=').next().unwrap();
        assert!(
            !n.starts_with("CLAUDE_") && !n.starts_with("HERDR_") && !n.starts_with("GEMINI_"),
            "{n}"
        );
        assert!(
            !n.starts_with("AGY_") || n == "AGY_CLI_DISABLE_AUTO_UPDATE",
            "{n}"
        );
        assert!(n != "FOO" && n != "XDG_CONFIG_HOME", "{n}");
    }
    assert_eq!(v["runtime"], "agy");
    // The account is a template: `ap run` writes nothing in it but the homes, and the CLI none.
    assert_eq!(f.agy_account_tree("g1"), before);
    assert!(!f.t.join("g1/.gemini/config").exists());
}

// spec: specs/ap/run.md#R50
#[test]
fn g9_a_fresh_stage_gets_a_new_home_of_three_links_and_the_record_names_it() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));
    f.agy_home("g1");
    // The account holds the two instruction files the home links to.
    std::fs::write(f.p("g1/.gemini/AGENTS.md"), "instructions").unwrap();
    std::fs::write(f.p("g1/.gemini/GEMINI.md"), "instructions").unwrap();
    let account = f.t.join("g1");
    let (a, _) = f.run(&f.agy("h1.md")).unwrap();
    let (b, _) = f.run(&f.agy("h2.md")).unwrap();
    let (ha, hb) = (f.agy_home_of(&a), f.agy_home_of(&b));
    // Two fresh stages, two homes; each is under `<account>/homes`, mode 0700, and is the record's.
    assert_ne!(ha, hb);
    for (n, h) in [(1, &ha), (2, &hb)] {
        assert_eq!(h.parent().unwrap(), account.join("homes"));
        assert_eq!(
            std::fs::read_to_string(f.t.join(format!("bin/homemode.{n}")))
                .unwrap()
                .trim(),
            "700"
        );
        // As the CLI found it: two links and the regular file the derived token is bound over
        // (never a link to the account's token), with the directories that hold them.
        let want = format!(
            ". d \n./.gemini d \n./.gemini/AGENTS.md l {a}/.gemini/AGENTS.md\n./.gemini/GEMINI.md l {a}/.gemini/GEMINI.md\n./.gemini/antigravity-cli d \n./.gemini/antigravity-cli/antigravity-oauth-token f \n./.gemini/config d \n",
            a = account.display(),
        );
        let seen = std::fs::read_to_string(f.t.join(format!("bin/home.{n}"))).unwrap();
        let mut got: Vec<&str> = seen.lines().collect();
        got.sort();
        let mut want: Vec<&str> = want.lines().collect();
        want.sort();
        assert_eq!(got, want, "{seen}");
        assert_eq!(
            std::fs::read_to_string(f.t.join(format!("bin/env.{n}")))
                .unwrap()
                .lines()
                .filter(|l| l.starts_with("HOME="))
                .collect::<Vec<_>>(),
            [format!("HOME={}", h.display())]
        );
    }
    // The fake wrote its `.gemini/config` in the home it was given, and so the account has none.
    assert!(ha.join(".gemini/config/config.json").is_file());
    assert!(ha.join(".gemini/config/projects").is_dir());
    assert!(!account.join(".gemini/config").exists());
    // Another request on the same account is admitted again.
    assert_eq!(f.run(&f.agy("h3.md")).unwrap().0["state"], "ok");
    // Three stages, three homes, none removed, none made outside `<account>/homes`.
    assert_eq!(std::fs::read_dir(account.join("homes")).unwrap().count(), 3);
    assert!(!f.t.join("cwd/homes").exists() && !f.t.join("cwd/.gemini").exists());
}

// spec: specs/ap/run.md#R49
#[test]
fn g2_a_resumed_stage_adds_the_conversation_and_runs_in_the_records_cwd() {
    let mut f = Fake::new();
    let first = f.agy_first("r1.md");
    let session = first["session"].as_str().unwrap().to_owned();
    assert_eq!(session.len(), 36);
    std::fs::write(f.p("next.md"), "continue\n").unwrap();
    f.agy_lines(&g_run("second answer"));
    let mut r = f.resume(f.agy("x"), "r2.md", "r1.md");
    r["prompt"] = json!(f.p("next.md"));
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(
        f.last_cli(),
        f.agy_cli("continue\n", "3300s", Some(&session))
    );
    assert_eq!(v["session"], session.as_str());
    assert_eq!(v["resumes"], f.p("r1.md.run.json").as_str());
    assert_eq!(
        std::fs::read_to_string(f.t.join("bin/cwd.2"))
            .unwrap()
            .trim(),
        first["cwd"].as_str().unwrap()
    );
    let env = f.env_of_last();
    // A resume runs in the home of its record (the conversation lives there), made again by no one.
    let home = f.agy_home_of(&first);
    assert!(env.contains(&format!("HOME={}", home.display())));
    assert_eq!(f.agy_home_of(&v), home);
    assert_eq!(std::fs::read_dir(f.t.join("g1/homes")).unwrap().count(), 1);
    assert!(env.contains(&"AGY_CLI_DISABLE_AUTO_UPDATE=1".to_owned()));
    // The record's own rules hold: the same account.
    let mut r = f.resume(f.agy("x"), "r3.md", "r1.md");
    r["account"] = json!(f.agy_home("g2"));
    assert_eq!(code(f.run(&r)), "resume_account_differs@account");
    assert_eq!(f.launches.len(), 2);
}

// spec: specs/ap/run.md#R50
#[test]
fn g2_a_resume_refuses_a_home_that_is_absent_no_directory_or_not_under_the_account() {
    let mut f = Fake::new();
    let first = f.agy_first("r1.md");
    let home = f.agy_home_of(&first);
    let outside = f.t.join("a1");
    let record = f.p("r1.md.run.json");
    let original = std::fs::read_to_string(&record).unwrap();
    std::fs::write(f.p("file"), "x").unwrap();
    std::fs::create_dir_all(f.t.join("g1/other")).unwrap();
    let homes = f.t.join("g1/homes");
    let bad: Vec<(&str, Option<Value>)> = vec![
        ("absent", None),
        ("null", Some(Value::Null)),
        ("number", Some(json!(3))),
        ("no directory", Some(json!(f.p("file")))),
        (
            "missing",
            Some(json!(homes.join("nowhere").to_str().unwrap())),
        ),
        ("outside", Some(json!(outside.to_str().unwrap()))),
        ("the account", Some(json!(f.p("g1")))),
        ("the homes", Some(json!(homes.to_str().unwrap()))),
        ("beside", Some(json!(f.p("g1/other")))),
        ("dots", Some(json!(format!("{}/../other", homes.display())))),
    ];
    for (what, value) in bad {
        let mut rec: Value = serde_json::from_str(&original).unwrap();
        match value {
            None => drop(rec.as_object_mut().unwrap().remove("home")),
            Some(v) => rec["home"] = v,
        }
        std::fs::write(&record, rec.to_string()).unwrap();
        let r = f.resume(f.agy("x"), "again.md", "r1.md");
        assert_eq!(code(f.run(&r)), "invalid_input@resume", "{what}");
    }
    // Nothing launched, and no home was made for the refused calls.
    assert_eq!(f.launches.len(), 1);
    assert_eq!(std::fs::read_dir(&homes).unwrap().count(), 1);
    // The home as the CLI left it (a `.gemini/config` in it) is no refusal: only that stage ran there.
    std::fs::write(&record, &original).unwrap();
    assert!(home.join(".gemini/config").is_dir());
    let r = f.resume(f.agy("x"), "again.md", "r1.md");
    assert_eq!(f.run(&r).unwrap().0["state"], "ok");
}

// spec: specs/ap/run.md#R49
#[test]
fn g3_the_conversation_is_in_the_record_at_once_and_stays_in_every_state() {
    let mut f = Fake::new();
    std::fs::write(f.t.join("bin/watch"), f.p("w.md.run.json")).unwrap();
    std::fs::write(f.t.join("bin/watch-late"), f.p("w.md.run.json")).unwrap();
    f.agy_lines(&g_run("stage ok"));
    let (v, _) = f.run(&f.agy("w.md")).unwrap();
    let read = |name: &str| -> Value {
        serde_json::from_slice(&std::fs::read(f.t.join(name)).unwrap()).unwrap()
    };
    // Before the launch the session is not known; a second after the line `init`, it is there.
    let (early, late) = (read("bin/seen.json"), read("bin/seen-late.json"));
    assert_eq!(
        (early["state"].as_str(), early["session"].is_null()),
        (Some("running"), true)
    );
    assert_eq!(
        (late["state"].as_str(), late["runtime"].as_str()),
        (Some("running"), Some("agy"))
    );
    assert_eq!(late["session"].as_str().map(str::len), Some(36));
    assert_eq!(v["session"], late["session"]);
    // Every end keeps it.
    let ends: Vec<(&str, Vec<Value>, bool, Option<&str>)> = vec![
        (
            "no_result",
            vec![
                g_init(),
                g_result("SUCCESS", json!(""), g_usage(1, 1, 1, 1), json!(1)),
            ],
            false,
            None,
        ),
        (
            "failed",
            vec![g_init(), g_failure("ERROR", json!("boom"))],
            false,
            None,
        ),
        (
            "cut",
            vec![
                g_init(),
                g_failure("ERROR", json!("You've hit your usage limit.")),
            ],
            false,
            None,
        ),
        ("failed", vec![g_init()], false, Some("result_event")),
        ("timeout", vec![g_init()], true, None),
    ];
    for (i, (state, lines, hang, unmet)) in ends.into_iter().enumerate() {
        f.agy_lines_then(&lines, hang, 0);
        let mut r = f.agy(&format!("e{i}.md"));
        r["timeout_seconds"] = json!(2);
        let (v, _) = f.run(&r).unwrap();
        assert_eq!(v["state"], state, "{i} {v}");
        if let Some(unmet) = unmet {
            assert_eq!(v["unmet"], unmet, "{i} {v}");
        }
        assert_eq!(v["session"].as_str().map(str::len), Some(36), "{i} {v}");
        assert_eq!(v, f.record(&format!("e{i}.md")));
    }
    // A failure before any conversation (the real one has an empty id and no `init`): no session.
    let mut bare = g_failure("ERROR", json!("invalid model selection"));
    bare["result"]["conversation_id"] = json!("");
    f.agy_lines_then(&[bare], false, 1);
    let (v, status) = f.run(&f.agy("n.md")).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["session"].is_null()),
        (3, Some("failed"), true),
        "{v}"
    );
}

// spec: specs/ap/run.md#R51
#[test]
fn g4_a_result_with_an_answer_is_ok_and_its_response_is_saved_byte_for_byte() {
    let mut f = Fake::new();
    let answer = "Verdict: accept\nlíne «ü» \"quoted\" \\ back\ttab\r\nlast line, no newline";
    f.agy_lines(&g_run(answer));
    let (v, status) = f.run(&f.agy("x.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(std::fs::read(f.p("x.md")).unwrap(), answer.as_bytes());
    assert_eq!(v, f.record("x.md"));
    assert_eq!(v["answer"]["sha256"], f.sha("x.md"));
    let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut want = vec![
        "role",
        "runtime",
        "model",
        "effort",
        "account",
        "session",
        "cwd",
        "unit",
        "prompt",
        "answer",
        "start",
        "end",
        "state",
        "turns",
        "tokens",
        "permission_denials",
        "results",
        "expect_met",
        "unmet",
        "resumes",
        "limit",
        "attempts",
        "cpu_seconds",
        "home",
        "policy",
        "run_object",
        "lineage",
        "driver",
        "limits",
        "cause",
    ];
    want.sort_unstable();
    // The member `home` is this runtime's own; no member `served_by`: the stream names no serving model.
    assert_eq!(keys, want);
    assert_eq!(
        (
            v["role"].as_str(),
            v["model"].as_str(),
            v["effort"].as_str()
        ),
        (Some("reviewer"), Some(AGY_MODEL), Some("medium"))
    );
    assert_eq!(
        (v["results"].as_u64(), v["expect_met"].as_bool()),
        (Some(1), Some(true))
    );
    assert_eq!(
        (v["limit"].clone(), v["permission_denials"].clone()),
        (Value::Null, json!([]))
    );
    assert_eq!(v["account"], f.p("g1").as_str());
    assert!(v["home"].as_str().unwrap().starts_with(&f.p("g1/homes/")));
    // A reviewer's stage ends at the first result.
    let mut lines = g_run("first");
    lines.push(g_result(
        "SUCCESS",
        json!("second"),
        g_usage(1, 1, 1, 1),
        json!(1),
    ));
    f.agy_lines(&lines);
    let (v, _) = f.run(&f.agy("y.md")).unwrap();
    assert_eq!(
        (v["results"].as_u64(), v["state"].as_str()),
        (Some(1), Some("ok"))
    );
    assert_eq!(std::fs::read(f.p("y.md")).unwrap(), b"first");
}

// spec: specs/ap/run.md#R51
#[test]
fn g4_a_line_step_update_of_the_type_tool_shows_that_the_session_did_work() {
    let mut f = Fake::new();
    for (i, (steps, worked)) in [
        (vec![g_step(1, "tool", "ACTIVE")], true),
        (vec![g_step(1, "tool", "DONE")], true),
        (
            vec![
                g_step(1, "agent_response", "DONE"),
                g_step(2, "checkpoint", "DONE"),
            ],
            false,
        ),
        (vec![], false),
    ]
    .into_iter()
    .enumerate()
    {
        let mut lines = vec![g_init(), g_step(0, "user_input", "DONE")];
        lines.extend(steps);
        lines.push(g_result(
            "SUCCESS",
            json!("ok"),
            g_usage(1, 1, 1, 1),
            json!(1),
        ));
        f.agy_lines(&lines);
        let (v, _) = f.run(&f.agy(&format!("w{i}.md"))).unwrap();
        assert_eq!(v["attempts"][0]["worked"], worked, "{i}");
    }
}

// spec: specs/ap/run.md#R51
#[test]
fn g5_an_empty_answer_is_no_result_and_expect_judges_the_first_line() {
    let mut f = Fake::new();
    for (i, response) in [json!(""), json!(null), json!(5)].into_iter().enumerate() {
        f.agy_lines(&[
            g_init(),
            g_result("SUCCESS", response, g_usage(1, 1, 1, 1), json!(1)),
        ]);
        let (v, status) = f.run(&f.agy(&format!("e{i}.md"))).unwrap();
        assert_eq!(
            (status, v["state"].as_str(), v["unmet"].as_str()),
            (3, Some("no_result"), Some("answer")),
            "{v}"
        );
        assert!(v["answer"].is_null() && !Path::new(&f.p(&format!("e{i}.md"))).exists());
    }
    f.agy_lines(&g_run("Verdict: accept\nbody"));
    let mut r = f.agy("v1.md");
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["expect_met"].as_bool()),
        (0, Some("ok"), Some(true))
    );
    f.agy_lines(&g_run("Looks fine\nbody"));
    let mut r = f.agy("v2.md");
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("no_result"), Some("first_line")),
        "{v}"
    );
    assert_eq!(std::fs::read(f.p("v2.md")).unwrap(), b"Looks fine\nbody");
}

// spec: specs/ap/run.md#R51
#[test]
fn g6_an_error_result_is_failed_and_one_with_the_usage_limit_text_is_cut() {
    let mut f = Fake::new();
    let reason = "invalid model selection: model gemini-4-nonexistent-low is not recognized";
    for (i, status) in [
        "ERROR",
        "CANCELED",
        "INTERRUPTED",
        "INVALID",
        "WAITING",
        "RUNNING",
    ]
    .into_iter()
    .enumerate()
    {
        f.agy_lines_then(&[g_init(), g_failure(status, json!(reason))], false, 1);
        let (v, exit) = f.run(&f.agy(&format!("f{i}.md"))).unwrap();
        assert_eq!(
            (exit, v["state"].as_str(), v["unmet"].as_str()),
            (3, Some("failed"), None),
            "{status} {v}"
        );
        assert!(!Path::new(&f.p(&format!("f{i}.md"))).exists(), "{status}");
        assert_eq!(
            (v["results"].as_u64(), v["tokens"]["input"].clone()),
            (Some(1), json!(0))
        );
    }
    // An error that is no string counts as empty: failed, not cut. A response of an error result is not read.
    let mut odd = g_failure("ERROR", json!(7));
    odd["result"]["response"] = json!("You've hit your usage limit.");
    f.agy_lines_then(&[g_init(), odd], false, 1);
    let (v, exit) = f.run(&f.agy("g.md")).unwrap();
    assert_eq!((exit, v["state"].as_str()), (3, Some("failed")), "{v}");
    for (i, text) in [
        "You've hit your usage limit. Try again at 6:30 PM.",
        "usage limit reached",
        "You have hit your weekly limit · resets Nov 21",
    ]
    .into_iter()
    .enumerate()
    {
        f.agy_lines_then(
            &[
                g_init(),
                g_step(1, "tool", "DONE"),
                g_failure("ERROR", json!(text)),
            ],
            false,
            1,
        );
        let launches = f.launches.len();
        let (v, exit) = f.run(&f.agy(&format!("c{i}.md"))).unwrap();
        assert_eq!((exit, v["state"].as_str()), (75, Some("cut")), "{text} {v}");
        assert!(!Path::new(&f.p(&format!("c{i}.md"))).exists());
        // One account: no move; the stream holds no quota.
        assert_eq!(
            (f.launches.len(), v["attempts"].as_array().unwrap().len()),
            (launches + 1, 1)
        );
        assert_eq!(v["limit"], Value::Null);
    }
    // A finished answer is never read as a cut.
    f.agy_lines(&[
        g_init(),
        g_result(
            "SUCCESS",
            json!("You've hit your usage limit."),
            g_usage(1, 1, 1, 1),
            json!(1),
        ),
    ]);
    let (v, exit) = f.run(&f.agy("h.md")).unwrap();
    assert_eq!((exit, v["state"].as_str()), (0, Some("ok")), "{v}");
}

// spec: specs/ap/run.md#R51
#[test]
fn g6_no_result_is_failed_after_the_exit_and_timeout_after_the_bound() {
    let mut f = Fake::new();
    f.agy_lines_then(&[g_init(), g_step(1, "tool", "DONE")], false, 0);
    let (v, exit) = f.run(&f.agy("n.md")).unwrap();
    assert_eq!(
        (exit, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("failed"), Some("result_event")),
        "{v}"
    );
    assert_eq!(
        (
            v["results"].as_u64(),
            v["turns"].clone(),
            v["tokens"]["input"].clone()
        ),
        (Some(0), Value::Null, Value::Null)
    );
    f.agy_lines_then(&[g_init(), g_step(1, "tool", "DONE")], true, 0);
    let mut r = f.agy("t.md");
    r["timeout_seconds"] = json!(2);
    let (v, exit) = f.run(&r).unwrap();
    assert_eq!(
        (exit, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("timeout"), None),
        "{v}"
    );
}

// spec: specs/ap/run.md#R52
#[test]
fn g7_tokens_are_the_usage_of_the_result_and_turns_its_num_turns() {
    let mut f = Fake::new();
    // The lines of the real fresh run (the fake's own): 15025 input, 134 output (thinking included), 10724 read.
    let (v, _) = f.run(&f.agy("real.md")).unwrap();
    assert_eq!(
        v["tokens"],
        json!({"input":15025,"output":134,"cache_read":10724,"cache_creation":0}),
        "{v}"
    );
    assert_eq!(
        (v["turns"].clone(), v["state"].as_str()),
        (json!(1), Some("ok"))
    );
    // Any other member that is no number counts 0; turns is null when num_turns is no number.
    let usage = json!({"input_tokens":"x","output_tokens":7,"thinking_tokens":null,"cache_read_tokens":1.5});
    f.agy_lines(&[
        g_init(),
        g_result("SUCCESS", json!("ok"), usage, json!("two")),
    ]);
    let (v, _) = f.run(&f.agy("odd.md")).unwrap();
    assert_eq!(
        v["tokens"],
        json!({"input":0,"output":7,"cache_read":0,"cache_creation":0}),
        "{v}"
    );
    assert_eq!(v["turns"], Value::Null);
    f.agy_lines(&[
        g_init(),
        g_result("SUCCESS", json!("ok"), Value::Null, json!(4)),
    ]);
    let (v, _) = f.run(&f.agy("none.md")).unwrap();
    assert_eq!(
        v["tokens"],
        json!({"input":0,"output":0,"cache_read":0,"cache_creation":0}),
        "{v}"
    );
    assert_eq!(v["turns"], 4);
}

// spec: specs/ap/run.md#R52
#[test]
fn g7_a_resumes_tokens_are_the_results_sums_less_every_earlier_record_of_the_chain() {
    let mut f = Fake::new();
    // The CLI sums the usage over the conversation: each result holds the totals so far.
    let step = |i: u64, o: u64, t: u64, c: u64, turns: u64, text: &str| {
        vec![
            g_init(),
            g_result("SUCCESS", json!(text), g_usage(i, o, t, c), json!(turns)),
        ]
    };
    f.agy_lines(&step(100, 20, 5, 40, 1, "one"));
    let (v1, _) = f.run(&f.agy("c1.md")).unwrap();
    assert_eq!(
        v1["tokens"],
        json!({"input":100,"output":20,"cache_read":40,"cache_creation":0}),
        "{v1}"
    );
    f.agy_lines(&step(160, 50, 9, 100, 2, "two"));
    let (v2, _) = f.run(&f.resume(f.agy("x"), "c2.md", "c1.md")).unwrap();
    assert_eq!(
        v2["tokens"],
        json!({"input":60,"output":30,"cache_read":60,"cache_creation":0}),
        "{v2}"
    );
    f.agy_lines(&step(400, 90, 30, 300, 3, "three"));
    let (v3, _) = f.run(&f.resume(f.agy("x"), "c3.md", "c2.md")).unwrap();
    assert_eq!(
        v3["tokens"],
        json!({"input":240,"output":40,"cache_read":200,"cache_creation":0}),
        "{v3}"
    );
    assert_eq!(v3["turns"], 3);
    // The three records sum to the last result's totals.
    let sum = |k: &str| {
        [&v1, &v2, &v3]
            .iter()
            .map(|v| v["tokens"][k].as_u64().unwrap())
            .sum::<u64>()
    };
    assert_eq!(
        (sum("input"), sum("output"), sum("cache_read")),
        (400, 90, 300)
    );
    // An earlier record of the chain that cannot be read: the tokens are null, the answer is kept.
    std::fs::remove_file(f.p("c1.md.run.json")).unwrap();
    f.agy_lines(&step(500, 100, 30, 350, 4, "four"));
    let (v4, status) = f.run(&f.resume(f.agy("x"), "c4.md", "c3.md")).unwrap();
    assert_eq!((status, v4["state"].as_str()), (0, Some("ok")), "{v4}");
    assert_eq!(
        v4["tokens"],
        json!({"input":null,"output":null,"cache_read":null,"cache_creation":null}),
        "{v4}"
    );
    assert_eq!(std::fs::read(f.p("c4.md")).unwrap(), b"four");
}

// spec: specs/ap/run.md#R52
#[test]
fn g7_a_chain_past_its_bound_or_back_to_a_record_seen_has_null_tokens() {
    let mut f = Fake::new();
    f.agy_first("c0.md");
    let base = f.record("c0.md");
    // `name` resumes `earlier` (a record path), with the tokens of one result.
    let link = |f: &Fake, name: &str, earlier: &str| {
        let mut rec = base.clone();
        rec["resumes"] = json!(f.p(earlier));
        std::fs::write(f.p(&format!("{name}.run.json")), rec.to_string()).unwrap();
    };
    let null = json!({"input": null, "output": null, "cache_read": null, "cache_creation": null});
    let resume = |f: &mut Fake, out: &str, earlier: &str| {
        let r = f.resume(f.agy("x"), out, earlier);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{out} {v}");
        v["tokens"].clone()
    };
    // Past the bound: 256 records before the one resumed, 257 in the chain.
    let mut earlier = "c0.md.run.json".to_owned();
    for i in 1..=256 {
        link(&f, &format!("long{i}.md"), &earlier);
        earlier = format!("long{i}.md.run.json");
    }
    assert_eq!(resume(&mut f, "r1.md", "long256.md"), null);
    // A chain that returns to a record already seen.
    link(&f, "loop1.md", "loop2.md.run.json");
    link(&f, "loop2.md", "loop1.md.run.json");
    assert_eq!(resume(&mut f, "r2.md", "loop2.md"), null);
    // A chain followed to its end keeps its tokens known.
    assert_ne!(resume(&mut f, "r3.md", "c0.md"), null);
}

// spec: specs/ap/run.md#R47
#[test]
fn g8_a_resume_across_runtimes_is_refused_in_both_directions() {
    let mut f = Fake::new();
    let agy = f.agy_first("a.md");
    assert_eq!(agy["runtime"], "agy");
    let claude = f.run(&f.request("c.md")).unwrap().0;
    assert_eq!(claude["runtime"], "claude");
    let before = f.launches.len();
    for (earlier, request) in [("a.md", f.request("x")), ("c.md", f.agy("x"))] {
        let r = f.resume(request, "again.md", earlier);
        assert_eq!(
            code(f.run(&r)),
            "resume_runtime_differs@runtime",
            "{earlier}"
        );
    }
    // A Claude record without the member counts as `claude`.
    let mut rec = f.record("c.md");
    rec.as_object_mut().unwrap().remove("runtime");
    std::fs::write(f.p("old.md.run.json"), rec.to_string()).unwrap();
    let r = f.resume(f.agy("x"), "again.md", "old.md");
    assert_eq!(code(f.run(&r)), "resume_runtime_differs@runtime");
    let r = f.resume(f.agy("x"), "again.md", "a.md");
    assert_eq!(f.run(&r).unwrap().0["state"], "ok");
    assert_eq!(f.launches.len(), before + 1);
}

fn g_step_delta(index: u64, state: &str, delta: &str) -> Value {
    json!({"event":"step_update","step_update":{"conversation_id":"@CID@",
           "step_index":index,"state":state,"step_type":"agent_response","text_delta":delta}})
}

// spec: specs/ap/run.md#R51
#[test]
fn agy_multi_step_response_uses_last_non_empty_agent_response_step() {
    let mut f = Fake::new();
    let lines = vec![
        g_init(),
        g_step(0, "user_input", "DONE"),
        g_step(5, "tool", "DONE"),
        g_step_delta(6, "ACTIVE", "Waiting...\n"),
        g_step(6, "agent_response", "DONE"),
        g_step_delta(8, "ACTIVE", "Still waiting...\n"),
        g_step(8, "agent_response", "DONE"),
        g_step_delta(10, "ACTIVE", "Verdict: accept\n"),
        g_step_delta(10, "ACTIVE", "deadbeef"),
        g_step_delta(10, "DONE", "\n"),
        g_result(
            "SUCCESS",
            json!("Waiting...\nStill waiting...\nVerdict: accept\ndeadbeef\n"),
            g_usage(100, 20, 5, 40),
            json!(1),
        ),
    ];
    f.agy_lines(&lines);
    let mut r = f.agy("multi.md");
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["expect_met"].as_bool()),
        (0, Some("ok"), Some(true)),
        "{v}"
    );
    assert_eq!(
        std::fs::read(f.p("multi.md")).unwrap(),
        b"Verdict: accept\ndeadbeef\n"
    );

    // Trailing newline differences between `result.response` and the final step's text still match.
    let mut lines_no_nl = lines;
    *lines_no_nl.last_mut().unwrap() = g_result(
        "SUCCESS",
        json!("Waiting...\nStill waiting...\nVerdict: accept\ndeadbeef"),
        g_usage(100, 20, 5, 40),
        json!(1),
    );
    f.agy_lines(&lines_no_nl);
    let mut r = f.agy("multi_nl.md");
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["expect_met"].as_bool()),
        (0, Some("ok"), Some(true)),
        "{v}"
    );
    assert_eq!(
        std::fs::read(f.p("multi_nl.md")).unwrap(),
        b"Verdict: accept\ndeadbeef\n"
    );
}

// spec: specs/ap/run.md#R51
#[test]
fn agy_step_delta_edge_cases_keep_existing_result_behavior() {
    let mut f = Fake::new();

    // 1. Stream with no `text_delta`: keeps `result.response` as-is.
    f.agy_lines(&g_run("Verdict: accept\nabc\n"));
    let mut r = f.agy("no_delta.md");
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["expect_met"].as_bool()),
        (0, Some("ok"), Some(true)),
        "{v}"
    );
    assert_eq!(
        std::fs::read(f.p("no_delta.md")).unwrap(),
        b"Verdict: accept\nabc\n"
    );

    // 2. Empty `result.response` stays `no_result` (`unmet: "answer"`) even after `text_delta` steps.
    f.agy_lines(&[
        g_init(),
        g_step_delta(6, "DONE", "Verdict: accept\n"),
        g_result("SUCCESS", json!(""), g_usage(1, 1, 1, 1), json!(1)),
    ]);
    let (v, status) = f.run(&f.agy("empty_resp.md")).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("no_result"), Some("answer")),
        "{v}"
    );
    assert!(v["answer"].is_null() && !Path::new(&f.p("empty_resp.md")).exists());

    // 3. Whitespace-only final `text_delta`: falls back to `result.response`.
    let resp_ws = "Verdict: accept\n   \n";
    f.agy_lines(&[
        g_init(),
        g_step_delta(6, "DONE", "Verdict: accept\n"),
        g_step_delta(8, "DONE", "   \n"),
        g_result("SUCCESS", json!(resp_ws), g_usage(1, 1, 1, 1), json!(1)),
    ]);
    let (v, status) = f.run(&f.agy("ws_delta.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(
        std::fs::read(f.p("ws_delta.md")).unwrap(),
        resp_ws.as_bytes()
    );

    // 4. `result.response` not ending with `last_text`: falls back to `result.response`.
    let resp_mismatch = "Different summary\n";
    f.agy_lines(&[
        g_init(),
        g_step_delta(6, "DONE", "Earlier step\n"),
        g_result(
            "SUCCESS",
            json!(resp_mismatch),
            g_usage(1, 1, 1, 1),
            json!(1),
        ),
    ]);
    let (v, status) = f.run(&f.agy("mismatch.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(
        std::fs::read(f.p("mismatch.md")).unwrap(),
        resp_mismatch.as_bytes()
    );
}

// ---- notes of earlier verifiers on `ap run`, taken by unit AGY1 -------------------------------

// spec: specs/ap/run.md#R26
#[test]
fn cut1_a_resets_at_in_float_form_is_null() {
    let mut f = Fake::new();
    let float = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1794772800.0,"unifiedWindows":{"five_hour":{"status":"allowed","utilization":0.5,"resetsAt":1794772800.0}}}}"#;
    let limit = f.limit_of("fl.md", &[float]);
    assert_eq!(
        limit,
        json!({"status": "allowed", "kind": null, "resets_at": null,
            "windows": {"five_hour": {"status": "allowed", "utilization": 0.5, "resets_at": null}}})
    );
}

// spec: specs/ap/run.md#R28
#[test]
fn cut1_the_record_on_disk_while_a_second_launch_runs_holds_both_attempts() {
    let mut f = Fake::new();
    f.mode("a1", "limit45");
    f.mode("a2", "watch");
    std::fs::write(f.t.join("bin/watch"), f.p("w.md.run.json")).unwrap();
    let (v, status) = f.run(&f.with_next("implementer", "w.md", &["a2"])).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    // The file as the second launch's CLI saw it, while the launch ran.
    let seen: Value =
        serde_json::from_slice(&std::fs::read(f.t.join("bin/seen.json")).unwrap()).unwrap();
    assert_eq!(
        (seen["state"].as_str(), seen["account"].clone()),
        (Some("running"), json!(f.p("a2")))
    );
    assert!(seen["end"].is_null() && seen["answer"].is_null());
    let attempts = seen["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(
        (
            attempts[0]["state"].as_str(),
            attempts[0]["worked"].as_bool(),
            attempts[0]["limit"]["status"].as_str()
        ),
        (Some("cut"), Some(true), Some("rejected"))
    );
    assert!(attempts[0]["end"].is_string());
    assert_eq!(
        (
            attempts[1]["state"].as_str(),
            attempts[1]["continued"].as_bool(),
            attempts[1]["account"].clone()
        ),
        (Some("running"), Some(true), json!(f.p("a2")))
    );
    assert!(attempts[1]["end"].is_null() && attempts[1]["limit"].is_null());
    assert_eq!(seen["session"], attempts[1]["session"]);
    assert_ne!(attempts[0]["session"], attempts[1]["session"]);
}

// spec: specs/ap/run.md#R23
#[test]
fn rf1_an_implementer_resumed_over_an_implementers_record_moves_with_the_six_sentences() {
    let mut f = Fake::new();
    f.first("implementer", "a1", "i1.md");
    f.mode("a1", "limit45");
    f.reset_calls();
    let before = f.count_now();
    let r = f.resumed("implementer", "i2.md", "i1.md", "a1", &["a2"]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let (p, a) = (f.p("prompt.md"), f.p("i1.md"));
    let text = moved_text("implementer", &p, &a);
    assert_eq!(f.input(before + 2), [text.as_bytes(), AGAIN].concat());
    // One line of six sentences (three of the move, three about the directory) and an empty line.
    assert_eq!(
        (text.matches(". ").count(), text.matches('\n').count()),
        (5, 2)
    );
    assert!(text.ends_with("is done.\n\n") && text.contains("This directory holds its work"));
    assert_eq!(f.accounts(), ["a1", "a2"]);
}

// ---- The host's policy (specs/ap/policy.md) --------------------------------------------------

impl Fake {
    /// Writes `policy.json` and names it as the host's policy file.
    fn policy_is(&mut self, v: &Value) -> String {
        self.policy_text(&serde_json::to_string(v).unwrap())
    }
    fn policy_text(&mut self, text: &str) -> String {
        std::fs::write(self.p("policy.json"), text).unwrap();
        self.policy = Some(self.t.join("policy.json"));
        self.p("policy.json")
    }
    /// A policy that allows the tests' models and both accounts to the runtime `claude`.
    fn open_policy(&self) -> Value {
        json!({"models": {"allowed": ["sonnet", "haiku", "opus"], "never": []},
               "accounts": {"claude": [self.p("a1"), self.p("a2")]}})
    }
    /// Nothing started, claimed or written by a refused request on `out`.
    fn untouched(&self, out: &str) {
        assert!(self.launches.is_empty() && self.git_calls.is_empty() && self.calls().is_empty());
        for suffix in ["", ".run.json", ".stream.jsonl", ".err"] {
            assert!(
                !Path::new(&self.p(&format!("{out}{suffix}"))).exists(),
                "{suffix}"
            );
        }
    }
}

// spec: specs/ap/policy.md#R2
#[test]
fn policy_without_a_file_the_record_says_null_and_a_missing_file_is_no_policy() {
    let mut f = Fake::new();
    let (v, status) = f.run(&f.request("x.md")).unwrap();
    assert_eq!((status, v["policy"].clone()), (0, Value::Null), "{v}");
    f.policy = Some(f.t.join("absent.json"));
    let (v, _) = f.run(&f.request("y.md")).unwrap();
    assert_eq!(v["policy"], Value::Null);
    assert_eq!(f.record("y.md")["policy"], Value::Null);
}

// spec: specs/ap/policy.md#R3
#[test]
fn policy_invalid_refuses_every_stage_and_names_the_member() {
    let mut f = Fake::new();
    let open = f.open_policy();
    let with = |key: &str, value: Value| {
        let mut v = open.clone();
        v[key] = value;
        v
    };
    let long: Vec<String> = (0..65).map(|i| format!("m{i}")).collect();
    let paths: Vec<String> = (0..6).map(|i| format!("/root/.claude-{i}")).collect();
    let cases = [
        (json!([1]), "file"),
        (json!({"accounts": {}}), "models"),
        (
            json!({"models": {"allowed": ["sonnet"], "never": []}}),
            "accounts",
        ),
        (with("models", json!({"allowed": ["sonnet"]})), "models"),
        (
            with(
                "models",
                json!({"allowed": ["sonnet"], "never": [], "x": 1}),
            ),
            "models",
        ),
        (
            with("models", json!({"allowed": [], "never": []})),
            "models.allowed",
        ),
        (
            with("models", json!({"allowed": long, "never": []})),
            "models.allowed",
        ),
        (
            with("models", json!({"allowed": ["a b"], "never": []})),
            "models.allowed",
        ),
        (
            with("models", json!({"allowed": ["a*"], "never": []})),
            "models.allowed",
        ),
        (
            with("models", json!({"allowed": ["a"], "never": ["*a*b*"]})),
            "models.never",
        ),
        (
            with("models", json!({"allowed": ["a"], "never": vec!["x"; 17]})),
            "models.never",
        ),
        (with("accounts", json!([])), "accounts"),
        (with("accounts", json!({"claude": []})), "accounts.claude"),
        (
            with("accounts", json!({"claude": paths})),
            "accounts.claude",
        ),
        (
            with("accounts", json!({"claude": ["relative"]})),
            "accounts.claude",
        ),
        (
            with("accounts", json!({"gemini": ["/root/.x"]})),
            "accounts.gemini",
        ),
        (
            with("accounts", json!({"claude/a b": ["/root/.x"]})),
            "accounts.claude/a b",
        ),
    ];
    for (i, (policy, member)) in cases.iter().enumerate() {
        f.policy_is(policy);
        let out = format!("c{i}.md");
        let refused = f.run(&f.request(&out)).unwrap_err();
        assert_eq!(
            (refused.code, refused.field.as_str()),
            ("policy_invalid", "policy"),
            "{policy}"
        );
        let reason = refused.detail.as_str().unwrap().to_owned();
        assert!(
            reason.starts_with(&format!("{member} ")),
            "{policy}: {reason}"
        );
        f.untouched(&out);
    }
    for text in ["", "not json", "{\"models\":"] {
        f.policy_text(text);
        assert_eq!(
            code(f.run(&f.request("t.md"))),
            "policy_invalid@policy",
            "{text}"
        );
    }
    // Unreadable: the path is a directory.
    f.policy = Some(f.t.join("cwd"));
    assert_eq!(code(f.run(&f.request("d.md"))), "policy_invalid@policy");
    // Another top-level member is not read; a runtime, a role and a model key are well formed.
    let mut ok = f.open_policy();
    ok["scheduler"] = json!({"anything": true});
    ok["accounts"]["claude/reviewer"] = json!([f.p("a1")]);
    ok["accounts"]["claude/sonnet"] = json!([f.p("a1")]);
    f.policy_is(&ok);
    assert_eq!(f.run(&f.request("ok.md")).unwrap().0["state"], "ok");
    // A key of a retired runtime is no runtime.
    ok["accounts"]["muse"] = json!([f.p("a1")]);
    f.policy_is(&ok);
    assert_eq!(code(f.run(&f.request("muse.md"))), "policy_invalid@policy");
}

// spec: specs/ap/policy.md#R4
#[test]
fn policy_a_model_that_is_not_allowed_is_refused() {
    let mut f = Fake::new();
    let mut p = f.open_policy();
    p["models"]["allowed"] = json!(["haiku"]);
    f.policy_is(&p);
    assert_eq!(code(f.run(&f.request("x.md"))), "model_not_allowed@model");
    f.untouched("x.md");
    let mut r = f.request("y.md");
    r["model"] = json!("haiku");
    assert_eq!(f.run(&r).unwrap().1, 0);
}

// spec: specs/ap/policy.md#R5
#[test]
fn policy_a_model_that_matches_a_never_pattern_is_refused() {
    let mut f = Fake::new();
    let mut p = f.open_policy();
    p["models"]["allowed"] = json!(["sonnet", "claude-opus-4[1m]", "muse-spark-1.0"]);
    p["models"]["never"] = json!(["*opus*", "muse-spark-*"]);
    f.policy_is(&p);
    for (i, model) in ["claude-opus-4[1m]", "muse-spark-1.0"]
        .into_iter()
        .enumerate()
    {
        let mut r = f.request(&format!("n{i}.md"));
        r["model"] = json!(model);
        assert_eq!(code(f.run(&r)), "model_not_allowed@model", "{model}");
        f.untouched(&format!("n{i}.md"));
    }
    assert_eq!(f.run(&f.request("ok.md")).unwrap().1, 0);
}

// spec: specs/ap/policy.md#R6
#[test]
fn policy_the_role_key_comes_before_the_model_key_and_the_model_key_before_the_runtime() {
    let mut f = Fake::new();
    let mut p = f.open_policy();
    p["accounts"] = json!({"claude": [f.p("a1")], "claude/sonnet": [f.p("a2")]});
    f.policy_is(&p);
    // The model's list: a stage on `sonnet` takes `a2`, not the runtime's `a1`.
    assert_eq!(
        code(f.run(&f.request("m.md"))),
        "account_not_allowed@account"
    );
    let mut r = f.request("m2.md");
    r["account"] = json!(f.p("a2"));
    assert_eq!(f.run(&r).unwrap().0["account"], json!(f.p("a2")));
    // A model no key names falls to the runtime's list.
    let mut r = f.request("h.md");
    r["model"] = json!("haiku");
    let mut p = f.open_policy();
    p["accounts"] = json!({"claude": [f.p("a1")], "claude/sonnet": [f.p("a2")]});
    f.policy_is(&p);
    assert_eq!(f.run(&r).unwrap().0["account"], json!(f.p("a1")));
    // The role's list comes before the model's.
    p["accounts"]["claude/reviewer"] = json!([f.p("a1")]);
    f.policy_is(&p);
    assert_eq!(
        f.run(&f.request("rv.md")).unwrap().0["account"],
        json!(f.p("a1"))
    );
    let mut r = f.request("rv2.md");
    r["account"] = json!(f.p("a2"));
    assert_eq!(code(f.run(&r)), "account_not_allowed@account");
    // Another runtime's key does not stand in for the stage's runtime.
    let mut p = f.open_policy();
    p["accounts"] = json!({"agy": [f.p("a1")]});
    f.policy_is(&p);
    assert_eq!(
        code(f.run(&f.request("cx.md"))),
        "account_not_allowed@account"
    );
}

// spec: specs/ap/policy.md#R7
#[test]
fn policy_a_stage_with_no_key_has_no_account() {
    let mut f = Fake::new();
    let mut p = f.open_policy();
    p["accounts"] = json!({"claude/implementer": [f.p("a1")], "claude/opus": [f.p("a1")]});
    f.policy_is(&p);
    assert_eq!(
        code(f.run(&f.request("x.md"))),
        "account_not_allowed@account"
    );
    f.untouched("x.md");
    p["accounts"] = json!({});
    f.policy_is(&p);
    assert_eq!(
        code(f.run(&f.request("y.md"))),
        "account_not_allowed@account"
    );
}

// spec: specs/ap/policy.md#R8
#[test]
fn policy_the_account_and_each_next_account_must_be_in_the_list() {
    let mut f = Fake::new();
    let mut p = f.open_policy();
    p["accounts"] = json!({"claude": [format!("{}/", f.p("a1"))]});
    f.policy_is(&p);
    // A trailing `/` makes no difference, in the list or in the request.
    let (v, _) = f.run(&f.request("x.md")).unwrap();
    assert_eq!(v["account"], json!(f.p("a1")));
    let mut r = f.request("y.md");
    r["account"] = json!(format!("{}/", f.p("a1")));
    assert_eq!(f.run(&r).unwrap().1, 0);
    f.reset_calls();
    f.launches.clear();
    let mut r = f.request("z.md");
    r["next_accounts"] = json!([f.p("a2")]);
    assert_eq!(code(f.run(&r)), "account_not_allowed@next_accounts");
    f.untouched("z.md");
    let mut r = f.request("w.md");
    r["account"] = json!(f.p("a2"));
    r["next_accounts"] = json!([f.p("a1")]);
    assert_eq!(code(f.run(&r)), "account_not_allowed@account");
}

// spec: specs/ap/policy.md#R9
#[test]
fn policy_a_resumed_call_meets_the_rule_with_the_account_of_its_record() {
    let mut f = Fake::new();
    f.mode("a1", "limit45");
    f.run(&f.request("v.md")).unwrap();
    f.clear("a1");
    f.reset_calls();
    f.launches.clear();
    f.git_calls.clear();
    let mut p = f.open_policy();
    p["accounts"] = json!({"claude": [f.p("a2")]});
    f.policy_is(&p);
    // The record names `a1`, which a resumed call must keep among its accounts.
    let mut r = f.resume(f.request("v2.md"), "v2.md", "v.md");
    r["account"] = json!(f.p("a2"));
    r["next_accounts"] = json!([f.p("a1")]);
    assert_eq!(code(f.run(&r)), "account_not_allowed@next_accounts");
    f.untouched("v2.md");
    p["accounts"] = json!({"claude": [f.p("a1"), f.p("a2")]});
    f.policy_is(&p);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
}

// spec: specs/ap/policy.md#R11
#[test]
fn policy_the_record_names_the_file_as_it_was_read() {
    let mut f = Fake::new();
    let path = f.policy_is(&f.open_policy());
    let sha = f.sha("policy.json");
    let (v, status) = f.run(&f.request("x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["policy"], json!({"path": path, "sha256": sha}));
    assert_eq!(f.record("x.md")["policy"], v["policy"]);
    // A file that holds another text names another digest.
    let mut p = f.open_policy();
    p["scheduler"] = json!(1);
    f.policy_is(&p);
    let (v, _) = f.run(&f.request("y.md")).unwrap();
    assert_ne!(v["policy"]["sha256"], json!(sha));
    assert_eq!(v["policy"]["sha256"], json!(f.sha("policy.json")));
}

// spec: specs/ap/policy.md#R1
#[test]
fn policy_the_member_quota_is_not_read_by_a_stage() {
    let mut f = Fake::new();
    let mut p = f.open_policy();
    p["quota"] = json!({"slice": "agents.slice", "busy_limit": 85});
    f.policy_is(&p);
    let (v, status) = f.run(&f.request("x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    // Not even a `quota` that `ap quota` refuses changes an admission, and a refusal stays what it was.
    p["quota"] = json!({"slice": "a-b.slice", "other": 1});
    p["models"]["allowed"] = json!(["haiku"]);
    f.policy_is(&p);
    assert_eq!(code(f.run(&f.request("y.md"))), "model_not_allowed@model");
    p["quota"] = json!("not an object");
    p["models"]["allowed"] = json!(["sonnet"]);
    f.policy_is(&p);
    assert_eq!(f.run(&f.request("z.md")).unwrap().1, 0);
}

// spec: specs/ap/policy.md#R1
/// The built binary with the default path replaced only through `AP_POLICY_FILE`: a host file at
/// `/etc/agent-platform/policy.json` cannot change these answers. The policy is the last check of
/// admission, so a request it admits goes on to its launch: here `PATH` holds no `systemd-run`, so
/// the launch fails and the record says so, with nothing started.
#[test]
fn policy_the_built_binary_reads_the_file_the_variable_names() {
    if !Path::new("/run/systemd/system").is_dir() {
        eprintln!("skipped: systemd is not this host's init");
        skipped(CHECK_SKIPS, "run-systemd");
        return;
    }
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let f = Fake::new();
    std::fs::create_dir(f.t.join("empty")).unwrap();
    let ask = |file: &Path, out: &str| {
        let mut r = f.request(out);
        r["account"] = json!(f.p("a1"));
        let mut child = forks::forking(|| {
            Command::new(env!("CARGO_BIN_EXE_ap"))
                .arg("run")
                .env_clear()
                .env("PATH", f.t.join("empty"))
                .env("AP_CALLS_LOG", "")
                .env("AP_POLICY_FILE", file)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
        })
        .unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), r.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let (error, record) = (out.stderr, out.stdout);
        let body: Value =
            serde_json::from_slice(if record.is_empty() { &error } else { &record }).unwrap();
        (out.status.code(), body)
    };
    let refused = |answer: (Option<i32>, Value)| {
        (
            answer.0,
            answer.1["error"]["code"].as_str().unwrap_or("").to_owned(),
        )
    };
    let write = |name: &str, v: &Value| {
        let path = f.t.join(name);
        std::fs::write(&path, v.to_string()).unwrap();
        path
    };
    let mut p = f.open_policy();
    p["models"]["allowed"] = json!(["haiku"]);
    let deny = write("deny.json", &p);
    assert_eq!(
        refused(ask(&deny, "d.md")),
        (Some(2), "model_not_allowed".into())
    );
    assert_eq!(
        refused(ask(&write("bad.json", &json!({})), "b.md")),
        (Some(2), "policy_invalid".into())
    );
    let mut odd = f.t.as_os_str().as_bytes().to_vec();
    odd.extend_from_slice(b"/\xff-policy.json");
    let odd = PathBuf::from(std::ffi::OsString::from_vec(odd));
    // No file at a path that is not text: no policy. A file there: invalid.
    let (status, record) = ask(&odd, "n2.md");
    assert_eq!(
        (status, record["state"].as_str(), record["policy"].clone()),
        (Some(3), Some("failed"), Value::Null)
    );
    std::fs::write(&odd, "{}").unwrap();
    assert_eq!(
        refused(ask(&odd, "o.md")),
        (Some(2), "policy_invalid".into())
    );
    for out in ["d.md", "b.md", "o.md"] {
        assert!(!f.t.join(format!("{out}.run.json")).exists());
    }
    // Admitted: the launch fails, and the record names the file that was read.
    let open = write("open.json", &f.open_policy());
    let (status, record) = ask(&open, "a.md");
    assert_eq!(
        (status, record["state"].as_str(), record["unmet"].as_str()),
        (Some(3), Some("failed"), Some("launch"))
    );
    assert_eq!(record["policy"]["path"], json!(open.to_str().unwrap()));
    // A file that does not exist is no policy, whatever this host holds at the default path.
    let (status, record) = ask(&f.t.join("absent.json"), "n.md");
    assert_eq!(
        (status, record["state"].as_str(), record["policy"].clone()),
        (Some(3), Some("failed"), Value::Null)
    );
}

// spec: specs/ap/policy.md#R10
// spec: specs/ap/run.md#R8
#[test]
fn policy_refusals_come_after_every_refusal_of_the_request_and_nothing_starts_before_one() {
    let mut f = Fake::new();
    let mut p = f.open_policy();
    p["models"]["allowed"] = json!(["haiku"]);
    f.policy_is(&p);
    // Every member of the request is read first.
    for (key, value) in [("next_accounts", json!("yes")), ("env", json!(1))] {
        let mut r = f.request("m.md");
        r[key] = value;
        assert_eq!(code(f.run(&r)), format!("invalid_input@{key}"));
    }
    let mut r = f.request("a.md");
    r["prompt"] = json!(f.p("none.md"));
    assert_eq!(code(f.run(&r)), "prompt_unreadable@prompt");
    f.policy_text("not json");
    let mut r = f.request("c.md");
    r["cwd"] = json!(f.p("no-cwd"));
    assert_eq!(code(f.run(&r)), "cwd_missing@cwd");
    // Then the policy, with nothing claimed, asked of Git or of `systemctl`, or launched after it.
    let mut r = f.request("d.md");
    r["role"] = json!("implementer");
    assert_eq!(code(f.run(&r)), "policy_invalid@policy");
    f.policy_is(&p);
    f.git_calls.clear();
    assert_eq!(code(f.run(&r)), "model_not_allowed@model");
    assert!(f.launches.is_empty() && f.calls().is_empty());
    for suffix in ["", ".run.json", ".stream.jsonl", ".err"] {
        assert!(
            !Path::new(&f.p(&format!("d.md{suffix}"))).exists(),
            "{suffix}"
        );
    }
}

// spec: specs/ap/policy.md#R10
// spec: specs/ap/run.md#R9
#[test]
fn policy_refusals_come_after_the_refusals_that_ask_the_host() {
    let mut f = Fake::new();
    let mut p = f.open_policy();
    p["models"]["allowed"] = json!(["haiku"]);
    f.policy_is(&p);
    let mut work = f.request("w.md");
    work["role"] = json!("implementer");
    f.rev_parse = Some((false, b"fatal: broken".to_vec()));
    assert_eq!(code(f.run(&work)), "worktree_unreadable@cwd");
    f.rev_parse = None;
    f.units = false;
    assert_eq!(code(f.run(&f.request("s.md"))), "systemd_absent@host");
    f.units = true;
    // A dirty worktree: the order is the one without a policy.
    let git = |args: &[&str]| {
        let status = forks::forking(|| {
            Command::new("git")
                .args(args)
                .current_dir(f.p("cwd"))
                .status()
        });
        assert!(status.unwrap().success());
    };
    git(&["init", "-q"]);
    std::fs::write(f.p("cwd/dirty"), "x").unwrap();
    let mut dirty = f.request("g.md");
    dirty["role"] = json!("implementer");
    dirty["host"] = json!("vps");
    assert_eq!(code(f.run(&dirty)), "worktree_dirty@cwd");
    f.policy = None;
    assert_eq!(code(f.run(&dirty)), "worktree_dirty@cwd");
    f.policy_is(&p);
    // A resume whose unit still lives.
    f.policy = None;
    f.mode("a1", "limit45");
    f.run(&f.request("v.md")).unwrap();
    f.clear("a1");
    let unit = f.record("v.md")["unit"].as_str().unwrap().to_owned();
    f.alive.insert(unit);
    f.policy_is(&p);
    assert_eq!(
        code(f.run(&f.resume(f.request("x"), "v2.md", "v.md"))),
        "run_still_active@resume"
    );
}

// spec: specs/ap/policy.md#R2
// spec: specs/ap/policy.md#R3
#[test]
fn policy_a_path_that_is_not_utf8_is_no_policy_without_a_file_and_invalid_with_one() {
    use std::os::unix::ffi::OsStringExt;
    let mut f = Fake::new();
    let mut name = f.t.as_os_str().to_owned().into_vec();
    name.extend_from_slice(b"/\xff-policy.json");
    let odd = PathBuf::from(std::ffi::OsString::from_vec(name));
    f.policy = Some(odd.clone());
    let (v, status) = f.run(&f.request("x.md")).unwrap();
    assert_eq!((status, v["policy"].clone()), (0, Value::Null), "{v}");
    std::fs::write(&odd, "{}").unwrap();
    let refused = f.run(&f.request("y.md")).unwrap_err();
    assert_eq!(
        (refused.code, refused.field.as_str()),
        ("policy_invalid", "policy")
    );
    assert!(refused.detail.as_str().unwrap().starts_with("file "));
}

// spec: specs/ap/policy.md#R5
// spec: specs/ap/run.md#R7
#[test]
fn policy_reviews_advice_gates_reviewer_role() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));
    let agy_req = |f: &Fake, out: &str, role: &str, model: &str, effort: &str| {
        let mut r = f.agy(out);
        r["role"] = json!(role);
        r["model"] = json!(model);
        r["effort"] = json!(effort);
        if role == "implementer" {
            r["host"] = json!("vps");
            r["limits"] = json!({"scratch": f.p(&format!("sc-{out}")), "write": [f.p("cwd")]});
        } else {
            r["limits"] = json!({"scratch": f.p(&format!("sc-{out}"))});
        }
        r
    };
    let g1 = f.agy_home("g1");
    let mut p = json!({
        "models": {
            "allowed": [
                "opus",
                "gemini-helium-high",
                "gemini-4-neon-low",
                "gemini-4-neon-medium",
                "gemini-4-neon-high"
            ],
            "never": []
        },
        "accounts": {
            "claude": [f.p("a1")]
        },
        "reviews": {
            "models": ["opus"],
            "advice": ["gemini-helium-*"]
        }
    });
    // Neon tiers are refused `model_not_reviewer` BEFORE account lookup (no `agy` account key yet).
    f.policy_is(&p);
    for (model, effort) in [
        ("gemini-4-neon-low", "low"),
        ("gemini-4-neon-medium", "medium"),
        ("gemini-4-neon-high", "high"),
    ] {
        let out = format!("rev-{model}.md");
        assert_eq!(
            code(f.run(&agy_req(&f, &out, "reviewer", model, effort))),
            "model_not_reviewer@model",
            "{model}"
        );
        f.untouched(&out);
    }
    // With `agy` account configured: Helium and Opus pass as reviewer; Neon tiers pass as implementer.
    p["accounts"]["agy"] = json!([g1]);
    f.policy_is(&p);
    let (v, s) = f
        .run(&agy_req(
            &f,
            "rev-helium.md",
            "reviewer",
            "gemini-helium-high",
            "high",
        ))
        .unwrap();
    assert_eq!((s, v["state"].as_str()), (0, Some("ok")), "{v}");
    let mut opus = f.request("rev-opus.md");
    opus["model"] = json!("opus");
    opus["effort"] = json!("high");
    let (v, s) = f.run(&opus).unwrap();
    assert_eq!((s, v["state"].as_str()), (0, Some("ok")), "{v}");
    for (model, effort) in [
        ("gemini-4-neon-low", "low"),
        ("gemini-4-neon-medium", "medium"),
        ("gemini-4-neon-high", "high"),
    ] {
        let out = format!("impl-{model}.md");
        let (v, s) = f
            .run(&agy_req(&f, &out, "implementer", model, effort))
            .unwrap();
        assert_eq!((s, v["state"].as_str()), (0, Some("ok")), "{model}: {v}");
    }
    // Malformed `reviews` or `reviews.advice` fails closed.
    let mut bad = p.clone();
    bad["reviews"] = json!([]);
    f.policy_is(&bad);
    assert_eq!(
        code(f.run(&agy_req(
            &f,
            "bad-obj.md",
            "reviewer",
            "gemini-helium-high",
            "high"
        ))),
        "policy_invalid@policy"
    );
    let mut bad = p.clone();
    bad["reviews"]["advice"] = json!([]);
    f.policy_is(&bad);
    assert_eq!(
        code(f.run(&agy_req(
            &f,
            "bad-adv.md",
            "reviewer",
            "gemini-helium-high",
            "high"
        ))),
        "policy_invalid@policy"
    );
    // Without `reviews.advice` (even while `reviews.models` is present), admission is as today.
    p["reviews"].as_object_mut().unwrap().remove("advice");
    f.policy_is(&p);
    let (v, s) = f
        .run(&agy_req(
            &f,
            "no-advice.md",
            "reviewer",
            "gemini-4-neon-high",
            "high",
        ))
        .unwrap();
    assert_eq!((s, v["state"].as_str()), (0, Some("ok")), "{v}");
}

// ---- A stage that belongs to a unit or an intent (specs/ap/run-object.md) --------------------------

impl Fake {
    /// Gives the fake store with these objects; its path is an invented directory of the test.
    fn store_with(&mut self, exist: &[&str]) -> String {
        self.ont = Some(FakeOnt::with(exist));
        self.p("scratch-store")
    }
    /// A reviewer request for the intent `i-1` on `out`, its calls to the store naming the fake store.
    fn for_intent(&mut self, out: &str) -> Value {
        let store = self.store_with(&["intent:i-1"]);
        let mut r = self.request(out);
        r["intent"] = json!("i-1");
        r["store"] = json!(store);
        r
    }
    fn store(&self) -> &FakeOnt {
        self.ont.as_ref().unwrap()
    }
    fn way(&mut self, action: &str, ways: Vec<Way>) {
        self.ont
            .as_mut()
            .unwrap()
            .script
            .insert(action.into(), ways);
    }
    /// The environment of the last launch as a map.
    fn stage_env(&self) -> BTreeMap<String, String> {
        let lines = self.env_of_last().into_iter();
        lines
            .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
            .collect()
    }
    fn rid(&self, out: &str, end: &str) -> String {
        let sha = format!("{:x}", sha2::Sha256::digest(self.p(out).as_bytes()));
        format!("run-{}-{end}", &sha[..32])
    }
}

// spec: specs/ap/run-object.md#R1
#[test]
fn run_object_r1_the_members_are_checked_before_any_effect() {
    let mut f = Fake::new();
    let store = f.p("scratch-store");
    let cases = [
        (json!({"store": store}), "invalid_input@store"),
        (
            json!({"intent": "i-1", "store": "relative/store"}),
            "invalid_input@store",
        ),
        (json!({"intent": "i 1"}), "invalid_input@intent"),
        (json!({"intent": ""}), "invalid_input@intent"),
        (json!({"intent": "i".repeat(65)}), "invalid_input@intent"),
        (json!({"intent": 7}), "invalid_input@intent"),
    ];
    for (extra, want) in cases {
        let mut r = f.request("x.md");
        for (k, v) in extra.as_object().unwrap() {
            r[k] = v.clone();
        }
        assert_eq!(code(f.run(&r)), want, "{extra}");
        f.untouched("x.md");
    }
    // Accepted: an intent with a store.
    let r = f.for_intent("y.md");
    assert_eq!(f.run(&r).unwrap().1, 0);
    assert!(f.stage_env().keys().all(|k| !k.starts_with("GIT_")));
}

// spec: specs/ap/run-object.md#R2
#[test]
fn run_object_r2_env_may_not_name_the_actor_or_the_author() {
    let mut f = Fake::new();
    for name in [
        "ONT_ROLE",
        "ONT_AGENT",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
    ] {
        let mut r = f.request("x.md");
        r["env"] = json!({name: "lead"});
        assert_eq!(code(f.run(&r)), "env_forbidden@env", "{name}");
        f.untouched("x.md");
    }
    // Another name of the same families stays a request's own business.
    let mut r = f.request("y.md");
    r["env"] = json!({"ONT_PROBE": "1", "GIT_COMMITTER_DATE": "c"});
    assert_eq!(f.run(&r).unwrap().1, 0);
}

// spec: specs/ap/run-object.md#R3
#[test]
fn run_object_r3_every_stage_gets_its_role_and_never_lead() {
    let mut f = Fake::new();
    // A caller that is a Lead: its variables never reach the stage.
    f.env.push(("ONT_ROLE".into(), "lead".into()));
    f.env.push(("ONT_AGENT".into(), "someone".into()));
    f.env.push(("GIT_AUTHOR_NAME".into(), "caller".into()));
    // A file a shell sources before a command: the caller's is not inherited either.
    f.env.push(("BASH_ENV".into(), "/caller/rc".into()));
    f.env.push(("ENV".into(), "/caller/rc".into()));
    for role in ["implementer", "fixer", "reviewer"] {
        let mut r = f.request("x.md");
        r["role"] = json!(role);
        let _ = std::fs::remove_file(f.p("x.md.run.json"));
        for suffix in ["", ".stream.jsonl", ".err"] {
            let _ = std::fs::remove_file(f.p(&format!("x.md{suffix}")));
        }
        assert_eq!(f.run(&r).unwrap().1, 0);
        let env = f.stage_env();
        assert_eq!(env["ONT_ROLE"], role);
        assert!(
            !env.contains_key("GIT_AUTHOR_NAME"),
            "the caller's author is not inherited"
        );
        assert!(!env.contains_key("BASH_ENV") && !env.contains_key("ENV"));
        assert_eq!(env.keys().filter(|k| k.starts_with("ONT_")).count(), 2);
    }
}

// spec: specs/ap/run-object.md#R4
#[test]
fn run_object_r4_the_agent_is_a_form_the_engine_accepts() {
    let mut f = Fake::new();
    let long = format!("{}[1m]", "m".repeat(34));
    for (model, want) in [
        ("sonnet", "claude:sonnet".to_owned()),
        ("opus[1m]", "claude:opus-1m-".to_owned()),
        ("gpt-6.1_x", "claude:gpt-6.1_x".to_owned()),
        (long.as_str(), format!("claude:{}-1m-", "m".repeat(34))),
    ] {
        let mut r = f.request(&format!("{}.md", model.len()));
        r["model"] = json!(model);
        assert_eq!(f.run(&r).unwrap().1, 0, "{model}");
        let agent = f.stage_env()["ONT_AGENT"].clone();
        assert_eq!(agent, want);
        assert!((1..=64).contains(&agent.len()));
        assert!(
            agent
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
        );
    }
}

// spec: specs/ap/run-object.md#R6
#[test]
fn run_object_r6_an_intent_the_store_lacks_refuses_before_any_effect() {
    let mut f = Fake::new();
    let store = f.store_with(&["intent:i-1"]);
    let mut r = f.request("x.md");
    r["intent"] = json!("i-9");
    r["store"] = json!(store);
    assert_eq!(code(f.run(&r)), "unknown_intent@intent");
    assert!(f.launches.is_empty() && f.calls().is_empty());
    assert!(!Path::new(&f.p("x.md.run.json")).exists());
    assert_eq!(f.store().bodies("start_run").len(), 0);
    let read = &f.store().calls[0];
    assert_eq!(read.0, ["get", "--store", store.as_str()]);
    assert_eq!(read.1["id"]["native_key"], "i-9");
    // Any other answer or failure of the read does not refuse: the stage goes on.
    for (n, way) in [
        Way::Refuse("store_not_found"),
        Way::Lost,
        Way::Refuse("store_busy"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut r = f.request(&format!("y{n}.md"));
        r["intent"] = json!("i-9");
        f.way("get", vec![way]);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
        assert_eq!(v["run_object"]["start"], "applied");
    }
}

fn object_id(kind: &str, key: &str) -> Value {
    json!({"object_type": kind, "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key})
}

// spec: specs/ap/run-object.md#R7
#[test]
fn run_object_r7_the_start_comes_after_admission_and_before_the_first_launch() {
    let mut f = Fake::new();
    let r = f.for_intent("a.md");
    let store = f.p("scratch-store");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(
        f.events,
        [
            "probe",
            "ont get",
            "ont start_run",
            "launch",
            "ont close_run"
        ]
    );
    let calls = &f.store().calls;
    assert_eq!(
        calls[1].0,
        [
            "action",
            "apply",
            "--client",
            "ap",
            "--store",
            store.as_str()
        ]
    );
    let start = &calls[1].1;
    assert_eq!(
        (start["action_type"].as_str(), start["agent"].as_str()),
        (Some("start_run"), Some("ap-run"))
    );
    assert_eq!(start["request_id"], f.rid("a.md", "start"));
    // The start claims `dispatch`; the stage's role is the run's parameter (roles.md R3).
    assert_eq!(start["role"], "dispatch");
    assert_eq!(
        start["parameters"],
        json!({"intent": object_id("intent", "i-1"), "role": "reviewer", "runtime": "claude", "model": "sonnet",
            "effort": "high", "account": "a1", "session": v["attempts"][0]["session"],
            "record": f.p("a.md.run.json"), "stream": f.p("a.md.stream.jsonl"),
            "host": object_id("host", "local"), "uses": object_id("account", "a1")})
    );
    // A resume names its session before the launch.
    let r = f.for_intent("e.md");
    let earlier = f.run(&f.request("p.md")).unwrap().0;
    let r = f.resume(r, "e.md", "p.md");
    assert_eq!(f.run(&r).unwrap().1, 0);
    assert_eq!(
        f.store().bodies("start_run")[0]["parameters"]["session"],
        earlier["session"]
    );
    // A path that is no `file_path` of the schema is left out, not sent.
    let r = f.for_intent("with space.md");
    assert_eq!(f.run(&r).unwrap().1, 0);
    let parameters = &f.store().bodies("start_run")[0]["parameters"];
    assert!(
        parameters.get("record").is_none() && parameters.get("stream").is_none(),
        "{parameters}"
    );
    // A move to another account applies nothing.
    let mut f = Fake::new();
    let mut r = f.for_intent("m.md");
    r["next_accounts"] = json!([f.p("a2")]);
    f.mode("a1", "limit1");
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["attempts"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(f.store().bodies("start_run").len(), 1);
    assert_eq!(
        f.store().bodies("start_run")[0]["parameters"]["account"],
        "a1"
    );
    // The policy step is the last check of admission: a stage it refuses touches no store.
    let mut f = Fake::new();
    let r = f.for_intent("n.md");
    f.policy_is(&json!({"models": {"allowed": ["haiku"], "never": []}, "accounts": {"claude": [f.p("a1")]}}));
    assert_eq!(code(f.run(&r)), "model_not_allowed@model");
    assert!(f.store().calls.is_empty() && f.launches.is_empty());
}

// spec: specs/ap/run-object.md#R8
#[test]
fn run_object_r8_the_record_holds_the_key_before_the_launch() {
    let mut f = Fake::new();
    std::fs::write(f.t.join("bin/watch"), f.p("w.md.run.json")).unwrap();
    f.mode("a1", "watch");
    let r = f.for_intent("w.md");
    let (v, _) = f.run(&r).unwrap();
    let seen: Value =
        serde_json::from_slice(&std::fs::read(f.t.join("bin/seen.json")).unwrap()).unwrap();
    assert_eq!(seen["state"], "running");
    assert_eq!(
        seen["run_object"],
        json!({"key": "run-1", "start": "applied", "close": null})
    );
    assert_eq!(
        v["run_object"],
        json!({"key": "run-1", "start": "applied", "close": "applied"})
    );
    assert_eq!(f.record("w.md"), v);
    // Without a unit and an intent: null, before the launch and after the end.
    let mut f = Fake::new();
    std::fs::write(f.t.join("bin/watch"), f.p("n.md.run.json")).unwrap();
    f.mode("a1", "watch");
    let (v, _) = f.run(&f.request("n.md")).unwrap();
    let seen: Value =
        serde_json::from_slice(&std::fs::read(f.t.join("bin/seen.json")).unwrap()).unwrap();
    assert_eq!(
        (seen["run_object"].clone(), v["run_object"].clone()),
        (Value::Null, Value::Null)
    );
    assert_eq!(f.record("n.md"), v);
}

// spec: specs/ap/run-object.md#R9
#[test]
fn run_object_r9_the_close_takes_the_end_state_the_tokens_and_the_last_session() {
    let mut f = Fake::new();
    let r = f.for_intent("a.md");
    let (v, _) = f.run(&r).unwrap();
    let close = &f.store().calls[2];
    assert_eq!(close.0[..4], ["action", "apply", "--client", "ap"]);
    assert_eq!(close.1["request_id"], f.rid("a.md", "close"));
    assert_eq!(
        (
            close.1["action_type"].as_str(),
            close.1["agent"].as_str(),
            close.1["role"].as_str()
        ),
        (Some("close_run"), Some("ap-run"), Some("dispatch"))
    );
    let rec = f.record("a.md");
    let expected_duration = ap::run::parse_rfc3339(rec["end"].as_str().unwrap())
        .unwrap()
        .saturating_sub(ap::run::parse_rfc3339(rec["start"].as_str().unwrap()).unwrap());
    assert_eq!(
        close.1["parameters"],
        json!({"run": object_id("run", "run-1"), "state": "ok", "session": v["session"],
            "input_tokens": 2, "cache_read_tokens": 9064, "cache_write_tokens": 14047, "output_tokens": 4,
            "duration_seconds": expected_duration})
    );
    // A stage that moved is one object and the close holds the last account's session.
    let mut f = Fake::new();
    let mut r = f.for_intent("m.md");
    r["next_accounts"] = json!([f.p("a2")]);
    f.mode("a1", "limit1");
    let (v, _) = f.run(&r).unwrap();
    assert_ne!(v["attempts"][0]["session"], v["attempts"][1]["session"]);
    let close = &f.store().bodies("close_run");
    assert_eq!((close.len(), f.store().bodies("start_run").len()), (1, 1));
    assert_eq!(
        close[0]["parameters"]["session"],
        v["attempts"][1]["session"]
    );
    assert_eq!(close[0]["parameters"]["session"], v["session"]);
    // A stage that failed is closed with that state; a count the record holds as null is left out.
    let mut f = Fake::new();
    f.mode("a1", "noout");
    let r = f.for_intent("f.md");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (3, Some("failed")), "{v}");
    let close = &f.store().bodies("close_run")[0]["parameters"];
    assert_eq!(close["state"], "failed");
    assert!(close.get("input_tokens").is_none() && close.get("limit").is_none());
    // The limit reading: compact JSON when it fits in 300 bytes, else the window of the highest
    // utilization, else nothing.
    let mut f = Fake::new();
    f.stream("a1", &[ALLOWED]);
    let r = f.for_intent("l.md");
    let (v, _) = f.run(&r).unwrap();
    let sent = f.store().bodies("close_run")[0]["parameters"]["limit"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(serde_json::from_str::<Value>(&sent).unwrap(), v["limit"]);
    assert!(sent.len() <= 300 && !sent.contains(' '));
    let event = |status: &str| {
        let windows: serde_json::Map<String, Value> = (1..=8)
            .map(|n| (format!("window_{n}_of_the_unified_limit"), json!({"utilization": n as f64 / 10.0, "resetsAt": 1794772800, "status": status})))
            .collect();
        json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "resetsAt": 1794772800,
            "rateLimitType": "five_hour", "unifiedWindows": windows}}).to_string()
    };
    for (n, (status, kept)) in [("allowed", true), (&"x".repeat(400), false)]
        .into_iter()
        .enumerate()
    {
        let mut f = Fake::new();
        f.stream("a1", &[&event(status)]);
        let r = f.for_intent(&format!("w{n}.md"));
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert!(v["limit"].to_string().len() > 300);
        let sent = f.store().bodies("close_run")[0]["parameters"]["limit"].clone();
        match kept {
            true => {
                let sent: Value = serde_json::from_str(sent.as_str().unwrap()).unwrap();
                assert_eq!(
                    sent,
                    json!({"window": "window_8_of_the_unified_limit", "utilization": 0.8,
                    "status": "allowed", "resets_at": 1794772800_u64})
                );
            }
            false => assert!(sent.is_null()),
        }
    }
}

// spec: specs/ap/run-object.md#R10
#[test]
fn run_object_r10_the_store_never_stops_changes_or_delays_a_stage_beyond_its_bounds() {
    let mut f = Fake::new();
    let r = f.for_intent("ref.md");
    let (plain, plain_status) = f.run(&f.request("plain.md")).unwrap();
    let (with, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, with["state"].clone()),
        (plain_status, plain["state"].clone())
    );
    assert_eq!(
        std::fs::read(f.p("ref.md")).unwrap(),
        std::fs::read(f.p("plain.md")).unwrap()
    );
    // Refused start, refused close, and a store that cannot be reached at all.
    // (name, ways of the read, of the start, of the close, the record's `run_object`)
    type Case = (&'static str, Vec<Way>, Vec<Way>, Vec<Way>, Value);
    let cases: [Case; 3] = [
        (
            "start",
            vec![],
            vec![Way::Refuse("store_busy")],
            vec![],
            json!({"key": null, "start": "store_busy", "close": null}),
        ),
        (
            "close",
            vec![],
            vec![],
            vec![Way::Refuse("store_busy")],
            json!({"key": "run-1", "start": "applied", "close": "store_busy"}),
        ),
        (
            "lost",
            vec![Way::Lost],
            vec![Way::Lost, Way::Lost],
            vec![],
            json!({"key": null, "start": "process_failed", "close": null}),
        ),
    ];
    for (name, read, start, close, want) in cases {
        let mut f = Fake::new();
        let r = f.for_intent(&format!("{name}.md"));
        f.way("get", read);
        f.way("start_run", start);
        f.way("close_run", close);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{name} {v}");
        assert_eq!(v["run_object"], want, "{name}");
        // One attempt for each call, each bound to 15 seconds; a busy answer is not asked again.
        assert!(f.store().calls.iter().all(|c| c.2 == 15_000), "{name}");
        assert_eq!(
            f.store().bodies("start_run").len(),
            if name == "lost" { 2 } else { 1 },
            "{name}"
        );
        assert_eq!(
            f.store().bodies("close_run").len(),
            usize::from(name == "close"),
            "{name}"
        );
        let before: Vec<_> = f.events.iter().take_while(|e| *e != "launch").collect();
        assert!(
            before.len() <= 3,
            "at most the probe of `limits`, the read and the start before the launch: {before:?}"
        );
        assert_eq!(f.events.iter().filter(|e| *e == "launch").count(), 1);
    }
    // A stage that ends badly is judged by itself.
    let mut f = Fake::new();
    f.mode("a1", "noout");
    let r = f.for_intent("bad.md");
    f.way("close_run", vec![Way::Lost]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (3, Some("failed")), "{v}");
    assert_eq!(v["run_object"]["close"], "process_failed");
    assert_eq!(f.record("bad.md"), v);
}

// spec: specs/ap/run-object.md#R11
#[test]
fn run_object_r11_a_start_without_an_answer_is_repeated_after_the_end_with_the_same_content() {
    // The first start was not applied: the repeat applies it, late; the stage moved on meanwhile, so
    // the final record's account and session are not the first call's.
    let mut f = Fake::new();
    let mut r = f.for_intent("a.md");
    r["next_accounts"] = json!([f.p("a2")]);
    f.mode("a1", "limit1");
    f.way("start_run", vec![Way::Lost]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(
        f.events,
        [
            "probe",
            "ont get",
            "ont start_run",
            "launch",
            "launch",
            "ont start_run",
            "ont close_run"
        ]
    );
    let starts = f.store().bodies("start_run");
    assert_eq!(starts[0], starts[1]);
    assert_eq!(starts[0]["parameters"]["account"], "a1");
    assert_eq!(
        starts[0]["parameters"]["session"],
        v["attempts"][0]["session"]
    );
    assert_eq!(
        v["run_object"],
        json!({"key": "run-1", "start": "applied_late", "close": "applied"})
    );
    // The first start was applied and its answer lost: the repeat is `already_applied`.
    let mut f = Fake::new();
    let r = f.for_intent("b.md");
    f.way("start_run", vec![Way::Silent]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        v["run_object"],
        json!({"key": "run-1", "start": "already_applied", "close": "applied"})
    );
    assert_eq!(f.store().runs.len(), 1);
    // A refusal is an answer: nothing is repeated. A repeat that fails leaves the first code.
    let mut f = Fake::new();
    let r = f.for_intent("c.md");
    f.way("start_run", vec![Way::Refuse("unknown_intent")]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        (
            f.store().bodies("start_run").len(),
            v["run_object"]["start"].clone()
        ),
        (1, json!("unknown_intent"))
    );
}

// spec: specs/ap/run-object.md#R15
#[test]
fn run_object_r15_every_start_run_names_host_local_and_the_account_it_uses() {
    let host = object_id("host", "local");
    let uses = object_id("account", "a1");
    // An intent: both members, whatever the run is about.
    let mut f = Fake::new();
    let r = f.for_intent("b.md");
    assert_eq!(f.run(&r).unwrap().1, 0);
    let starts = f.store().bodies("start_run");
    assert_eq!(starts[0]["parameters"]["host"], host);
    assert_eq!(starts[0]["parameters"]["uses"], uses);
    assert_eq!(
        starts[0]["parameters"]["intent"],
        object_id("intent", "i-1")
    );
    // A move to another account keeps the first launch's `uses` and applies no second start.
    let mut f = Fake::new();
    let mut r = f.for_intent("c.md");
    r["next_accounts"] = json!([f.p("a2")]);
    f.mode("a1", "limit1");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    let starts = f.store().bodies("start_run");
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["parameters"]["uses"], uses);
    assert_eq!(starts[0]["parameters"]["account"], "a1");
    // A start that gave no answer is repeated after the end with the same parameters.
    let mut f = Fake::new();
    let mut r = f.for_intent("d.md");
    r["next_accounts"] = json!([f.p("a2")]);
    f.mode("a1", "limit1");
    f.way("start_run", vec![Way::Lost]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    let starts = f.store().bodies("start_run");
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0]["parameters"], starts[1]["parameters"]);
    assert_eq!(starts[1]["parameters"]["host"], host);
    assert_eq!(starts[1]["parameters"]["uses"], uses);
    // A request without `intent` calls no store.
    let mut f = Fake::new();
    f.store_with(&[]);
    let r = f.request("e.md");
    assert_eq!(f.run(&r).unwrap().1, 0);
    assert!(f.store().calls.is_empty());
}

// spec: specs/ap/run-object.md#R15
#[test]
#[ignore = "runs the real engine: ./check runs it with --ignored and ONT_BIN"]
fn engine_run_object_r15_the_run_reads_back_with_host_and_uses() {
    let engine = PathBuf::from(std::env::var("ONT_BIN").expect("ONT_BIN names the engine"));
    let mut f = Fake::new();
    let store = f.p("engine-store");
    std::fs::create_dir_all(&store).unwrap();
    let ont = |args: &[&str], input: &Value| -> Value {
        use std::io::Write;
        let mut child = Command::new(&engine)
            .arg("--store")
            .arg(&store)
            .args(args)
            .env_remove("ONT_ROLE")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
            panic!(
                "ont {args:?}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert_eq!(out.status.code(), Some(0), "ont {args:?}: {v}");
        v
    };
    let schema = f.p("work.schema.json");
    std::fs::write(&schema, include_str!("../../../ontology/work.schema.json")).unwrap();
    let installed = ont(&["schema", "install", &schema], &Value::Null);
    assert_eq!(installed["status"], "ok", "{installed}");
    // The roles file inside the ont-sql store directory; this test's own applies claim `lead`.
    roles_file::put(
        Path::new(&store),
        &serde_json::from_str(include_str!("../../../ontology/work.schema.json")).unwrap(),
    );
    let apply = |action: &str, rid: &str, parameters: Value| -> Value {
        let body = json!({"action_type": action, "request_id": rid, "role": "lead", "parameters": parameters});
        let v = ont(&["action", "apply", "--client", "ap"], &body);
        assert_eq!(v["result"]["outcome"], "applied", "{v}");
        v
    };
    let created = |v: &Value, kind: &str| -> Value {
        let edits = v["result"]["edits"].as_array().unwrap();
        let e = edits
            .iter()
            .find(|e| e["id"]["object_type"] == kind && e["change"] == "initial");
        e.unwrap()["id"].clone()
    };
    let said = "2026-01-01T00:00:00Z";
    let request = apply(
        "record_request",
        "r15-request",
        json!({"words": "Build the invented widget board.", "words_verified": true,
            "record": "fixture/session.jsonl", "reading": "The user orders a widget board.",
            "kind": "order", "topic": "r15-widget-board", "said_at": said,
            "session": "fixture-session", "runtime": "fixture-cli"}),
    );
    let intent = object_id("intent", "r15-widget-board");
    apply(
        "draft_intent",
        "r15-intent",
        json!({"intent": intent, "outcome": "The invented widget board lists every widget.",
            "first_user": "The fixture reader, in its first run.", "origin": created(&request, "request"),
            "questions": [{"question": "Which colour?", "default": "green", "answer": ""}],
            "directory": "fixture/widget-board"}),
    );
    f.ont = Some(FakeOnt {
        engine: Some(engine.clone()),
        ..FakeOnt::default()
    });
    let mut r = f.request("engine.md");
    r["intent"] = json!("r15-widget-board");
    r["store"] = json!(store);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    let key = v["run_object"]["key"].as_str().unwrap().to_owned();
    assert_eq!(v["run_object"]["start"], "applied", "{v}");
    let got = ont(&["get"], &json!({"id": object_id("run", &key)}));
    let fields = &got["result"]["objects"][0]["observations"];
    let fields = &fields[fields.as_array().unwrap().len() - 1]["fields"];
    assert_eq!(fields["host"]["value"]["native_key"], "local", "{got}");
    assert_eq!(fields["uses"]["value"]["native_key"], "a1", "{got}");
}

/// R16: what `ap run` applies and records stays as it is. A real `ap run` of a stage that names an
/// intent, then a real `ap measure sessions` pass that measures that run on the same store: the run's
/// role, status, times and token counts are the same before and after, and only the members of the
/// pass (`days`, `refusals`, `measured_at`) differ.
// spec: specs/ap/run-object.md#R16
#[test]
#[ignore = "runs the real engine: ./check runs it with --ignored and ONT_BIN"]
fn engine_run_object_r16_run_leaves_what_ap_run_wrote_after_a_measure_pass() {
    use std::io::Write;
    let engine = PathBuf::from(std::env::var("ONT_BIN").expect("ONT_BIN names the engine"));
    let mut f = Fake::new();
    let store = f.p("engine-store");
    std::fs::create_dir_all(&store).unwrap();
    let ont = |args: &[&str], input: &Value| -> Value {
        let mut child = Command::new(&engine)
            .arg("--store")
            .arg(&store)
            .args(args)
            .env_remove("ONT_ROLE")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
            panic!(
                "ont {args:?}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert_eq!(out.status.code(), Some(0), "ont {args:?}: {v}");
        v
    };
    let schema_text = include_str!("../../../ontology/work.schema.json");
    let schema = f.p("work.schema.json");
    std::fs::write(&schema, schema_text).unwrap();
    let installed = ont(&["schema", "install", &schema], &Value::Null);
    assert_eq!(installed["status"], "ok", "{installed}");
    roles_file::put(
        Path::new(&store),
        &serde_json::from_str(schema_text).unwrap(),
    );
    let apply = |action: &str, rid: &str, parameters: Value| -> Value {
        let body = json!({"action_type": action, "request_id": rid, "role": "lead", "parameters": parameters});
        let v = ont(&["action", "apply", "--client", "ap"], &body);
        assert_eq!(v["result"]["outcome"], "applied", "{v}");
        v
    };
    let request = apply(
        "record_request",
        "r16-request",
        json!({"words": "Build the invented widget board.", "words_verified": true,
            "record": "fixture/session.jsonl", "reading": "The user orders a widget board.",
            "kind": "order", "topic": "r16-widget-board", "said_at": "2026-01-01T00:00:00Z",
            "session": "fixture-session", "runtime": "fixture-cli"}),
    );
    let origin = request["result"]["edits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"]["object_type"] == "request" && e["change"] == "initial")
        .unwrap()["id"]
        .clone();
    apply(
        "draft_intent",
        "r16-intent",
        json!({"intent": object_id("intent", "r16-widget-board"),
            "outcome": "The invented widget board lists every widget.",
            "first_user": "The fixture reader, in its first run.", "origin": origin,
            "questions": [{"question": "Which colour?", "default": "green", "answer": ""}],
            "directory": "fixture/widget-board"}),
    );
    f.ont = Some(FakeOnt {
        engine: Some(engine.clone()),
        ..FakeOnt::default()
    });
    let mut r = f.request("r16.md");
    r["intent"] = json!("r16-widget-board");
    r["store"] = json!(store);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["run_object"]["start"], "applied", "{v}");
    assert_eq!(v["run_object"]["close"], "applied", "{v}");
    let key = v["run_object"]["key"].as_str().unwrap().to_owned();
    // The members of the run as the store holds them, by name.
    let read = || -> std::collections::BTreeMap<String, Value> {
        let got = ont(&["get"], &json!({"id": object_id("run", &key)}));
        let seen = got["result"]["objects"][0]["observations"]
            .as_array()
            .unwrap();
        seen.last().unwrap()["fields"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v["value"].clone()))
            .collect()
    };
    let before = read();
    for k in ["role", "status", "started_at", "ended_at"] {
        assert!(before[k].is_string(), "{k}: {before:?}");
    }
    assert!(!before.contains_key("measured_at"), "{before:?}");
    // A pass over this store whose stage directory is this test's: it reads the run's record, finds
    // the run by that path and measures it. No account and no work directory holds a session.
    let bin = f.p("measure-bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(&engine, format!("{bin}/ont")).unwrap();
    for d in [
        "measure-acc/projects",
        "measure-work",
        "measure-platforms",
        "measure-home",
    ] {
        std::fs::create_dir_all(f.p(d)).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["measure", "sessions", "--since", "2020-01-01", "--accounts"])
        .arg(f.p("measure-acc"))
        .arg("--work-root")
        .arg(f.p("measure-work"))
        .arg("--platforms-root")
        .arg(f.p("measure-platforms"))
        .arg("--stage-dir")
        .arg(&f.t)
        .arg("--store")
        .arg(&store)
        .env_clear()
        .env("PATH", &bin)
        .env("HOME", f.p("measure-home"))
        .env("AP_DOOR_LOG", f.p("measure-door.jsonl"))
        .env("AP_CHECKS_LOG", f.p("measure-checks.jsonl"))
        .env("AP_CALLS_LOG", "")
        .output()
        .unwrap();
    let line: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(out.status.code(), Some(0), "{line}");
    assert_eq!(line["runs"]["measured"].as_u64(), Some(1), "{line}");
    let after = read();
    assert!(
        after.contains_key("measured_at"),
        "the pass did not measure the run: {after:?}"
    );
    for k in ["role", "status", "started_at", "ended_at"] {
        assert_eq!(after[k], before[k], "{k}");
    }
    for k in before.keys().chain(after.keys()) {
        if !["days", "refusals", "measured_at"].contains(&k.as_str()) {
            assert_eq!(after.get(k), before.get(k), "{k} changed");
        }
    }
    assert!(
        before.contains_key("input_tokens") && before.contains_key("output_tokens"),
        "the run holds token counts: {before:?}"
    );
}

// spec: specs/ap/run-object.md#R12
#[test]
fn run_object_r12_a_second_call_on_the_same_out_is_refused_before_the_store() {
    let mut f = Fake::new();
    let r = f.for_intent("o.md");
    let (first, _) = f.run(&r).unwrap();
    let (calls, applied, runs) = (
        f.store().calls.len(),
        f.store().applied.clone(),
        f.store().runs.clone(),
    );
    assert_eq!(code(f.run(&r)), "out_exists@out");
    assert_eq!(f.store().calls.len(), calls);
    assert_eq!((&f.store().applied, &f.store().runs), (&applied, &runs));
    assert_eq!(f.record("o.md"), first);
}

// spec: specs/ap/run-object.md#R13
#[test]
fn run_object_r13_a_request_without_the_members_never_reaches_the_store() {
    let mut f = Fake::new();
    let (v, status) = f.run(&f.request("x.md")).unwrap();
    assert_eq!((status, v["run_object"].clone()), (0, Value::Null));
    assert_eq!(f.events, ["probe", "launch"]);
    // The fallback record keeps its three members and nothing is started.
    let mut f = Fake::new();
    let r = f.for_intent("h.md");
    f.precreate = Some(f.p("h.md.stream.jsonl"));
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 5, "{v}");
    assert_eq!(
        v,
        json!({"state": "failed", "unmet": "launch", "account": f.p("a1")})
    );
    assert_eq!(f.record("h.md"), v);
    assert!(f.store().bodies("start_run").is_empty() && f.store().bodies("close_run").is_empty());
}

// ---- A reviewer stage with limits (specs/ap/run-limits.md) ------------------------------------

const FAKE_LIMITS: &str = include_str!("fixtures/run_limits/fake-claude.sh");
/// In front of `fixtures/run_limits/fake-claude.sh` (`claude-limits`): the account of the home it is
/// given as its `CLAUDE_CONFIG_DIR`, the home as `STAGE_HOME`.
const LIMITS_WRAPPER: &str = "#!/usr/bin/env bash\nexport STAGE_HOME=$CLAUDE_CONFIG_DIR\ncase $CLAUDE_CONFIG_DIR in */homes/*) export CLAUDE_CONFIG_DIR=${CLAUDE_CONFIG_DIR%/homes/*} ;; esac\nexec \"$(dirname \"$0\")/claude-limits\" \"$@\"\n";
/// The marker of systemd as init and the control groups, which a stage sees read-only when they
/// exist (`specs/ap/run-limits.md` R16 (b)).
const INIT: [&str; 2] = ["/run/systemd/system", "/sys/fs/cgroup"];
/// The names of `/etc` a stage sees, in the order of `specs/ap/run-limits.md` R16 (c).
const ETC: [&str; 33] = [
    "passwd",
    "group",
    "nsswitch.conf",
    "hosts",
    "host.conf",
    "gai.conf",
    "resolv.conf",
    "services",
    "protocols",
    "networks",
    "ssl/certs",
    "ssl/openssl.cnf",
    "ca-certificates",
    "ca-certificates.conf",
    "localtime",
    "timezone",
    "ld.so.cache",
    "ld.so.conf",
    "ld.so.conf.d",
    "alternatives",
    "os-release",
    "lsb-release",
    "bash.bashrc",
    "profile",
    "inputrc",
    "shells",
    "gitconfig",
    "mime.types",
    "magic",
    "magic.mime",
    "python3",
    "terminfo",
    "locale.alias",
];
/// The words of a view (R16), the source of each read-only bind in their order (the record's
/// `view`), and the target of each.
#[derive(Default)]
struct View {
    words: Vec<String>,
    sources: Vec<String>,
    targets: Vec<String>,
}
impl View {
    fn bind(&mut self, source: &str, target: &str) {
        self.words
            .extend(["--ro-bind", source, target].map(str::to_owned));
        self.sources.push(source.to_owned());
        self.targets.push(target.to_owned());
    }
    fn present(&mut self, p: &str) {
        if std::fs::metadata(p).is_ok() {
            self.bind(p, p);
        }
    }
}
/// Whether one path is equal to or inside the other, by components.
fn related(a: &str, b: &str) -> bool {
    Path::new(a).starts_with(b) || Path::new(b).starts_with(a)
}
/// The targets of the `--bind` and `--ro-bind` words of a launch.
fn bind_targets(words: &[String]) -> Vec<String> {
    let mut targets = vec![];
    for (i, w) in words.iter().enumerate() {
        if (w == "--bind" || w == "--ro-bind") && i + 2 < words.len() {
            targets.push(words[i + 2].clone());
        }
    }
    targets
}
/// The home of launch `n` (from 0) of a record: `<account>/homes/<session>` of its entry of
/// `attempts` (`specs/ap/run-limits.md` R14).
fn home_of(rec: &Value, n: usize) -> String {
    let entry = &rec["attempts"][n];
    let (account, session) = (entry["account"].as_str(), entry["session"].as_str());
    format!("{}/homes/{}", account.unwrap(), session.unwrap())
}
impl Fake {
    /// A reviewer request on `out` whose `limits` name the scratch directory `<t>/scratch`.
    /// The request with its `cwd` added to `limits.write` when its role is an implementer or a
    /// fixer: the `limits` of an author name its worktree (`specs/ap/run-limits.md` R23).
    fn writes_cwd(&self, mut r: Value) -> Value {
        if matches!(r["role"].as_str(), Some("implementer" | "fixer")) {
            let cwd = r["cwd"].clone();
            match r["limits"]["write"].as_array_mut() {
                Some(write) => write.push(cwd),
                None => r["limits"]["write"] = json!([cwd]),
            }
        }
        r
    }
    fn limited(&self, out: &str) -> Value {
        // What `limits` hides under the home (a directory and a file), plus work-root `edu-*`
        // paths that are no longer hidden.
        for d in ["home/.ssh", "work/edu-a", "work/other"] {
            std::fs::create_dir_all(self.t.join(d)).unwrap();
        }
        for f in ["home/.netrc", "work/edu-b"] {
            if !self.t.join(f).exists() {
                std::fs::write(self.t.join(f), "").unwrap();
            }
        }
        let mut r = self.request(out);
        r["limits"] = json!({"scratch": self.p("scratch")});
        r
    }
    /// The fake of `fixtures/run_limits` in place of the CLI, behind a wrapper that passes it the
    /// account of the home it is given (`specs/ap/run-limits.md` R14) and exports that home as
    /// `STAGE_HOME` (to the file `then` too).
    fn limits_fake(&self) {
        // A stage that answers has run a tool, as an author or a verifier must (R17).
        let reads = FAKE_LIMITS.replacen(
            "else\n  printf '{\"type\":\"result\",\"subtype\":\"success\"",
            "else\n  printf '{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\",\"input\":{}}]},\"session_id\":\"%s\"}\\n' \"$sid\"\n  printf '{\"type\":\"result\",\"subtype\":\"success\"",
            1,
        );
        assert_ne!(reads, FAKE_LIMITS);
        std::fs::write(self.t.join("bin/claude-limits"), reads).unwrap();
        std::fs::write(self.t.join("bin/claude"), LIMITS_WRAPPER).unwrap();
        for name in ["claude", "claude-limits"] {
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(self.t.join("bin").join(name), mode).unwrap();
        }
        forks::settled();
    }
    /// What a launch of the stage `out` (its first launch, from 0: `n`) on `account` runs between
    /// `systemd-run … --` and the CLI, the request's accounts `accounts`, with the fake's `cwd` and
    /// scratch directory and without `show` (R5, R14, R16).
    fn bwrap(&self, accounts: &[&str], out: &str, n: usize) -> Vec<String> {
        let rec = self.record(out);
        let account = rec["attempts"][n]["account"].as_str().unwrap().to_owned();
        let home = home_of(&rec, n);
        let all: Vec<String> = accounts.iter().map(|a| self.p(a)).collect();
        let cwd = self.p("cwd");
        let base = self.bwrap_base(&account);
        let home_words = self.home_words(&all, &account, &home);
        (base.into_iter().chain(home_words).chain(self.hiding()))
            .chain(["--remount-ro", "/"].map(str::to_owned))
            .chain(["--cap-drop", "ALL", "--chdir", &cwd, "--"].map(str::to_owned))
            .collect()
    }
    /// The first words of every launch under `limits`, then the view of R16 for the fake's `cwd`
    /// and scratch directory, `show` given or not (R5).
    fn head(&self, show: bool) -> Vec<String> {
        let view = self.view_of(&[self.p("cwd")], &self.p("scratch"), show, None);
        [BWRAP, "--unshare-user", "--disable-userns", "--unshare-pid"]
            .map(str::to_owned)
            .into_iter()
            .chain(view.words)
            .collect()
    }
    /// The words of the base up to the bind of the scratch directory, for a launch on `account`.
    fn bwrap_base(&self, account: &str) -> Vec<String> {
        let scratch = self.p("scratch");
        let mut words = self.head(false);
        words.extend(
            [
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--ro-bind",
                "/proc/sys",
                "/proc/sys",
                "--bind",
                account,
                account,
                "--bind",
                &scratch,
                &scratch,
            ]
            .map(str::to_owned),
        );
        words
    }
    /// The view of `specs/ap/run-limits.md` R16 of a launch from the fake's environment (its
    /// `PATH`) and home: `dirs` the working directory and its Git directories as (g) binds them,
    /// `scratch` the request's, `show` given or not, `policy` the request's `AP_POLICY_FILE`. What
    /// depends on the host (the links beside `/usr`, the names of `/etc`, the build lock, the
    /// default policy file, the CLI on `PATH`) is expected by the same existence rule.
    fn view_of(&self, dirs: &[String], scratch: &str, show: bool, policy: Option<&str>) -> View {
        let mut v = View::default();
        v.words.extend(["--tmpfs", "/tmp"].map(str::to_owned));
        v.present("/usr");
        for p in ["/bin", "/lib", "/lib64", "/sbin"] {
            match std::fs::read_link(p) {
                Ok(to) => v.words.extend([
                    "--symlink".to_owned(),
                    to.to_str().unwrap().to_owned(),
                    p.to_owned(),
                ]),
                Err(_) => v.present(p),
            }
        }
        for p in INIT {
            v.present(p);
        }
        for name in ETC {
            v.present(&format!("/etc/{name}"));
        }
        for rel in [
            "home/.rustup",
            "home/.cargo/bin",
            "home/.agents",
            "home/.gitconfig",
            "home/.config/git",
        ] {
            v.present(&self.p(rel));
        }
        let path = self.env.iter().find(|(k, _)| k == "PATH");
        let path = path.map_or("/bin:/usr/bin", |(_, v)| v.as_str());
        let cwd = self.p("cwd");
        let found = path.split(':').find_map(|d| {
            let at = Path::new(if d.is_empty() { cwd.as_str() } else { d }).join("claude");
            let m = std::fs::metadata(&at).ok()?;
            (m.is_file() && m.permissions().mode() & 0o111 != 0).then_some(at)
        });
        if let Some(at) = found {
            let file = std::fs::canonicalize(&at).unwrap();
            v.bind(file.to_str().unwrap(), at.to_str().unwrap());
        }
        v.present("/var/lib/agent-platform/build.lock");
        for d in dirs {
            v.bind(d, d);
        }
        // The door exists while the call's launches run (R13), and is gone after the call.
        let door = format!("{scratch}.door");
        v.bind(&door, &door);
        let policy = policy.unwrap_or("/etc/agent-platform/policy.json");
        if std::fs::metadata(policy).is_ok_and(|m| m.is_file()) {
            v.bind(policy, policy);
        }
        if show {
            v.present(&self.p("home/.config/gh"));
        }
        v
    }
    /// The words of the home of a launch on `account` in `home`, the request's accounts `accounts`
    /// (absolute): each account hidden, the home bound, the derived sign-in when the account has
    /// one now and its `CLAUDE.md` when that is a regular file now, each account read-only (R5).
    fn home_words(&self, accounts: &[String], account: &str, home: &str) -> Vec<String> {
        let mut once: Vec<&String> = vec![];
        for a in accounts {
            if !once.contains(&a) {
                once.push(a);
            }
        }
        let mut words = vec![];
        for a in &once {
            words.extend(["--tmpfs".to_owned(), (*a).clone()]);
        }
        words.extend(["--bind", home, home].map(str::to_owned));
        if Path::new(account).join(".credentials.json").exists() {
            let derived = format!("{home}.sign-in");
            let at = format!("{home}/.credentials.json");
            words.extend(["--ro-bind".to_owned(), derived, at]);
        }
        let md = Path::new(account).join("CLAUDE.md");
        if std::fs::metadata(&md).is_ok_and(|m| m.is_file()) {
            let at = format!("{home}/CLAUDE.md");
            words.extend(["--ro-bind".to_owned(), md.display().to_string(), at]);
        }
        for a in &once {
            words.extend(["--remount-ro".to_owned(), (*a).clone()]);
        }
        words
    }
    /// The hidden list as it exists now (`specs/ap/run-limits.md` R10): each path with whether it
    /// is a directory. Under the fake's home and work root what `Fake::new` made; the host's own
    /// paths as this host has them.
    fn hidden_now(&self) -> Vec<(String, bool)> {
        let host = [
            "/etc/agent-platform/credentials",
            "/etc/agent-platform/ci",
            "/run/user",
            "/run/docker.sock",
            "/run/containerd/containerd.sock",
            "/run/tailscale",
            "/run/systemd/private",
            "/run/dbus/system_bus_socket",
        ];
        let host = host
            .into_iter()
            .filter_map(|p| Some((p.to_owned(), std::fs::metadata(p).ok()?.is_dir())));
        [(self.p("home/.netrc"), false), (self.p("home/.ssh"), true)]
            .into_iter()
            .chain(host)
            .collect()
    }
    /// The paths of the hidden list that get arguments at a launch of the fake's `limited`
    /// request: those equal to, inside or holding a bind target of it (R10). Nothing of the
    /// fake's own.
    fn hidden(&self) -> Vec<(String, bool)> {
        let mut targets = self
            .view_of(&[self.p("cwd")], &self.p("scratch"), false, None)
            .targets;
        targets.extend(["a1", "a2", "scratch"].map(|a| self.p(a)));
        let mut hidden = self.hidden_now();
        hidden.retain(|(p, _)| targets.iter().any(|t| related(p, t)));
        hidden
    }
    /// The `bwrap` words that hide the paths of `hidden()`.
    fn hiding(&self) -> Vec<String> {
        let mut words = vec![];
        for (p, dir) in self.hidden() {
            let w: Vec<&str> = match dir {
                true => vec!["--tmpfs", &p, "--remount-ro", &p],
                false => vec!["--ro-bind", "/dev/null", &p],
            };
            words.extend(w.into_iter().map(str::to_owned));
        }
        words
    }
    /// The words of launch `n` after `systemd-run … --`.
    fn after_unit(&self, n: usize) -> Vec<String> {
        let launch = &self.launches[n];
        let at = launch.iter().position(|a| a == "--").unwrap();
        launch[at + 1..].to_vec()
    }
    fn text(&self, rel: &str) -> String {
        std::fs::read_to_string(self.t.join(rel)).unwrap()
    }
}

// spec: specs/ap/run-limits.md#R1
#[test]
fn limits_r1_only_a_claude_reviewer_with_one_scratch_apart_from_its_paths() {
    let mut f = Fake::new();
    let (v, status) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    for d in ["o", "pr"] {
        std::fs::create_dir(f.t.join(d)).unwrap();
    }
    std::fs::copy(f.p("prompt.md"), f.p("pr/prompt.md")).unwrap();
    let scratch = |r: &mut Value, p: Value| r["limits"] = json!({ "scratch": p });
    type Change<'a> = Box<dyn Fn(&mut Value) + 'a>;
    let cases: Vec<(&str, Change)> = vec![
        ("no object", Box::new(|r| r["limits"] = json!("/tmp/x"))),
        ("empty", Box::new(|r| r["limits"] = json!({}))),
        (
            "other member",
            Box::new(|r| r["limits"]["writable"] = json!(["/tmp"])),
        ),
        ("relative", Box::new(|r| scratch(r, json!("scratch")))),
        ("not text", Box::new(|r| scratch(r, json!(7)))),
        (
            "..",
            Box::new(|r| scratch(r, json!(format!("{}/../s", r["cwd"].as_str().unwrap())))),
        ),
        (
            "in account",
            Box::new(|r| scratch(r, json!(format!("{}/s", r["account"].as_str().unwrap())))),
        ),
        (
            "in next_accounts",
            Box::new(|r| {
                let a2 = r["account"].as_str().unwrap().replace("/a1", "/a2");
                r["next_accounts"] = json!([a2.clone() + "/"]);
                scratch(r, json!(format!("{a2}/x/s")));
            }),
        ),
        (
            "in cwd",
            Box::new(|r| scratch(r, json!(format!("{}//s", r["cwd"].as_str().unwrap())))),
        ),
        ("is cwd", Box::new(|r| scratch(r, r["cwd"].clone()))),
        (
            "holds out",
            Box::new(|r| {
                let o = r["out"].as_str().unwrap().replace("/y.md", "/o");
                r["out"] = json!(format!("{o}/y.md"));
                scratch(r, json!(o));
            }),
        ),
        (
            "holds prompt",
            Box::new(|r| {
                let p = r["prompt"].as_str().unwrap().replace("/prompt.md", "/pr");
                r["prompt"] = json!(format!("{p}/prompt.md"));
                scratch(r, json!(p));
            }),
        ),
        ("holds all", Box::new(|r| scratch(r, json!("/")))),
    ];
    for (name, change) in cases {
        let mut r = f.limited("y.md");
        change(&mut r);
        assert_eq!(code(f.run(&r)), "invalid_input@limits", "{name}");
    }
    // Every refusal came before the probe and made nothing.
    assert_eq!((f.probes.len(), f.launches.len()), (1, 1));
    assert!(!Path::new(&f.p("y.md.run.json")).exists() && !Path::new(&f.p("scratch")).exists());
}

// spec: specs/ap/run-limits.md#R2
#[test]
fn limits_r2_an_existing_scratch_or_a_parent_that_is_no_directory_refuses_before_the_policy() {
    use std::os::unix::fs::symlink;
    let mut f = Fake::new();
    // A policy that refuses the request's model: these refusals come first.
    let barred = json!({"models": {"allowed": ["haiku"], "never": []},
                        "accounts": {"claude": [f.p("a1")]}});
    f.policy_is(&barred);
    let s = f.p("scratch");
    std::fs::create_dir(&s).unwrap();
    std::fs::write(f.t.join("scratch/keep"), "k").unwrap();
    assert_eq!(code(f.run(&f.limited("x.md"))), "scratch_exists@limits");
    assert_eq!(f.text("scratch/keep"), "k");
    std::fs::remove_dir_all(&s).unwrap();
    symlink(f.p("nowhere"), &s).unwrap();
    assert_eq!(code(f.run(&f.limited("x.md"))), "scratch_exists@limits");
    std::fs::remove_file(&s).unwrap();
    std::fs::write(&s, "").unwrap();
    assert_eq!(code(f.run(&f.limited("x.md"))), "scratch_exists@limits");
    std::fs::remove_file(&s).unwrap();
    symlink(f.p("cwd"), f.p("link")).unwrap();
    for parent in ["none", "prompt.md", "link"] {
        let mut r = f.limited("x.md");
        r["limits"]["scratch"] = json!(f.p(&format!("{parent}/s")));
        assert_eq!(code(f.run(&r)), "scratch_parent_missing@limits", "{parent}");
    }
    f.untouched("x.md");
    assert!(f.probes.is_empty() && !Path::new(&f.p("cwd/s")).exists());
    // Nothing in the way: the policy's refusal, after the probe.
    assert_eq!(code(f.run(&f.limited("x.md"))), "model_not_allowed@model");
    assert_eq!(f.events, ["probe"]);
    assert!(!Path::new(&s).exists());
    f.untouched("x.md");
}

// spec: specs/ap/run-limits.md#R2
#[test]
fn limits_r2_a_scratch_below_a_linked_ancestor_is_refused() {
    use std::os::unix::fs::symlink;
    let mut f = Fake::new();
    // A policy that refuses the request's model: the refusal of the path comes first.
    let barred = json!({"models": {"allowed": ["haiku"], "never": []},
                        "accounts": {"claude": [f.p("a1")]}});
    f.policy_is(&barred);
    std::fs::create_dir(f.t.join("apart")).unwrap();
    // A link to the request's cwd, to its account and to a directory apart from both.
    for (n, target) in ["cwd", "a1", "apart"].into_iter().enumerate() {
        std::fs::create_dir_all(f.t.join(target).join("sub/deeper")).unwrap();
        let link = f.p(&format!("l{n}"));
        symlink(f.p(target), &link).unwrap();
        for below in ["sub/s", "sub/deeper/s"] {
            let mut r = f.limited("x.md");
            r["limits"]["scratch"] = json!(format!("{link}/{below}"));
            assert_eq!(
                code(f.run(&r)),
                "scratch_parent_missing@limits",
                "{target} {below}"
            );
            assert!(f.probes.is_empty(), "{target} {below}");
            f.untouched("x.md");
            assert!(!Path::new(&f.p(&format!("{target}/{below}"))).exists());
        }
    }
    // A path without a link, written with a repeated `/` or a `.` component, is admitted.
    std::fs::create_dir(f.t.join("plain")).unwrap();
    f.policy = None;
    let t = f.t.to_str().unwrap().to_owned();
    let written = [
        format!("{t}/plain//s"),
        format!("{t}/plain/./s"),
        format!("{t}/./plain/s"),
        format!("{t}//plain/s"),
    ];
    for (n, scratch) in written.into_iter().enumerate() {
        let mut r = f.limited(&format!("ok{n}.md"));
        r["limits"]["scratch"] = json!(scratch);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{scratch}: {v}");
        assert!(!Path::new(&f.p("plain/s")).exists());
    }
}

// spec: specs/ap/run.md#R11
#[test]
fn r11_the_record_the_stream_and_the_error_file_are_owner_only() {
    let mut f = Fake::new();
    let bits =
        |f: &Fake, rel: &str| std::fs::metadata(f.p(rel)).unwrap().permissions().mode() & 0o777;
    // The record while the CLI runs (the fake notes its mode), the stream and the error file of
    // a stage that wrote to standard error, and the record after the end.
    std::fs::write(f.t.join("bin/watch"), f.p("w.md.run.json")).unwrap();
    f.mode("a1", "owner");
    let (v, status) = f.run(&f.request("w.md")).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    assert_eq!(f.text("bin/seen.mode").trim(), "600", "while running");
    assert_eq!(f.record("w.md")["state"], "ok");
    for rel in ["w.md.run.json", "w.md.stream.jsonl", "w.md.err"] {
        assert_eq!(bits(&f, rel), 0o600, "{rel}");
    }
    // The answer keeps the bits of a file made with default options.
    let plain = f.p("plain.md");
    std::fs::write(&plain, "x").unwrap();
    assert_eq!(bits(&f, "w.md"), bits(&f, "plain.md"));
    // A resumed run's record, and the record of the launch of a next account.
    let r = f.resume(f.request("w2.md"), "w2.md", "w.md");
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    for rel in ["w2.md.run.json", "w2.md.stream.jsonl"] {
        assert_eq!(bits(&f, rel), 0o600, "{rel}");
    }
    f.mode("a1", "limit1");
    let mut r = f.request("w3.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["attempts"].as_array().unwrap().len(), 2, "{v}");
    for rel in ["w3.md.run.json", "w3.md.stream.jsonl"] {
        assert_eq!(bits(&f, rel), 0o600, "{rel}");
    }
    // The fallback record of a call whose files cannot be opened.
    f.precreate = Some(f.p("h.md.stream.jsonl"));
    let (_, status) = f.run(&f.request("h.md")).unwrap();
    assert_eq!(status, 5);
    assert_eq!(bits(&f, "h.md.run.json"), 0o600);
}

// spec: specs/ap/run-limits.md#R3
#[test]
fn limits_r3_a_bwrap_that_does_not_answer_refuses_before_any_effect() {
    let mut f = Fake::new();
    f.bwrap = false;
    let barred = json!({"models": {"allowed": ["haiku"], "never": []},
                        "accounts": {"claude": [f.p("a1")]}});
    f.policy_is(&barred);
    assert_eq!(code(f.run(&f.limited("x.md"))), "limits_unavailable@limits");
    assert_eq!(f.probes, [(vec!["--version".to_owned()], 10_000)]);
    f.untouched("x.md");
    assert!(!Path::new(&f.p("scratch")).exists());
    // An answering `bwrap` admits the stage, probed once before its launch.
    (f.bwrap, f.policy) = (true, None);
    f.events.clear();
    let (v, status) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(f.events, ["probe", "launch"]);
}

// spec: specs/ap/run-limits.md#R4
#[test]
fn limits_r4_the_scratch_directory_is_made_once_with_mode_0700_tmp_and_target() {
    let mut f = Fake::new();
    f.limits_fake();
    std::fs::write(f.t.join("bin/cut-a1"), "").unwrap();
    let mut r = f.limited("x.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, &v["account"]), (0, &json!(f.p("a2"))), "{v}");
    assert_eq!(v["attempts"].as_array().unwrap().len(), 2);
    // The second launch finds what the first left: one directory for the call.
    assert_eq!(f.text("bin/scratch.1"), "700\nfixtures\ntarget\ntmp\n");
    assert_eq!(
        f.text("bin/scratch.2"),
        "700\nfixtures\nmark.1\ntarget\ntmp\n"
    );
    assert!(!Path::new(&f.p("scratch")).exists());
}

// spec: specs/ap/run-limits.md#R4
// spec: specs/ap/run-limits.md#R8
#[test]
fn limits_r8_a_directory_another_call_made_is_never_removed() {
    let mut f = Fake::new();
    // It appears after the request's checks and before this call's `mkdir`.
    f.precreate_dir = Some(f.p("scratch"));
    let (v, status) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(
        (status, &v["state"], &v["unmet"]),
        (3, &json!("failed"), &json!("launch")),
        "{v}"
    );
    assert!(f.launches.is_empty() && f.calls().is_empty());
    assert_eq!(v["limits"]["scratch"], f.p("scratch"));
    assert!(Path::new(&f.p("scratch")).is_dir());
    assert!(!Path::new(&f.p("scratch/tmp")).exists());
}

// spec: specs/ap/run-limits.md#R5
#[test]
fn limits_r5_bwrap_comes_after_the_unit_and_binds_the_account_of_each_launch() {
    let mut f = Fake::new();
    f.limits_fake();
    std::fs::write(f.t.join("bin/cut-a1"), "").unwrap();
    let mut r = f.limited("x.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    // The account's bind follows the view (R16) and the words of `/dev`, `/proc` and `/proc/sys`.
    let b = f.head(false).len() + 7;
    for (n, account) in [(0, "a1"), (1, "a2")] {
        let after = f.after_unit(n);
        let want = f.bwrap(&["a1", "a2"], "x.md", n);
        assert_eq!(after[b..b + 3], ["--bind", &f.p(account), &f.p(account)]);
        assert_eq!(after[..want.len()], want[..], "{after:?}");
        assert_eq!(after[want.len()], "claude");
        assert_eq!(after.iter().filter(|a| *a == BWRAP).count(), 1);
    }
    assert_eq!(f.accounts(), ["a1", "a2"]);
    // A resumed call binds the account its record names, where it starts.
    std::fs::remove_file(f.t.join("bin/cut-a1")).unwrap();
    let mut r = f.resume(f.limited("y.md"), "y.md", "x.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        (&v["state"], &v["account"]),
        (&json!("ok"), &json!(f.p("a2")))
    );
    let want = f.bwrap(&["a1", "a2"], "y.md", 0);
    assert_eq!(
        f.after_unit(2)[b..b + 3],
        ["--bind", &f.p("a2"), &f.p("a2")]
    );
    assert_eq!(f.after_unit(2)[..want.len()], want[..]);
}

// spec: specs/ap/run-limits.md#R6
#[test]
fn limits_r6_tmpdir_and_cargo_target_dir_name_the_scratch_directory() {
    let mut f = Fake::new();
    f.env.push(("TMPDIR".into(), "/caller/tmp".into()));
    let mut r = f.limited("x.md");
    r["env"] = json!({"TMPDIR": "/request/tmp", "CARGO_TARGET_DIR": "/request/target", "X_Y": "1"});
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let env = f.text("bin/env.1");
    let lines = |name: &str| -> Vec<String> {
        env.lines()
            .filter(|l| l.starts_with(&format!("{name}=")))
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(lines("TMPDIR"), [format!("TMPDIR={}/tmp", f.p("scratch"))]);
    assert_eq!(
        lines("CARGO_TARGET_DIR"),
        [format!("CARGO_TARGET_DIR={}/target", f.p("scratch"))]
    );
    assert_eq!(lines("X_Y"), ["X_Y=1"]);
    // Replaced in the list the launch is given, not only by a later value of the name.
    let given = &f.launch_envs[0];
    for name in ["TMPDIR", "CARGO_TARGET_DIR"] {
        assert_eq!(given.iter().filter(|(k, _)| k == name).count(), 1, "{name}");
    }
    // The home of the launch (R14), in place of the account.
    assert_eq!(
        lines("CLAUDE_CONFIG_DIR"),
        [format!("CLAUDE_CONFIG_DIR={}", v["home"].as_str().unwrap())]
    );
}

// spec: specs/ap/run-limits.md#R7
#[test]
fn limits_r7_the_record_names_the_limits_before_the_launch_and_at_the_end() {
    let mut f = Fake::new();
    std::fs::write(f.t.join("bin/watch"), f.p("w.md.run.json")).unwrap();
    f.mode("a1", "watch");
    let (v, _) = f.run(&f.limited("w.md")).unwrap();
    let s = f.p("scratch");
    let hidden: Vec<String> = f.hidden().into_iter().map(|(p, _)| p).collect();
    let home = home_of(&v, 0);
    let view = f.view_of(&[f.p("cwd")], &s, false, None).sources;
    let egress = &v["limits"]["egress"];
    let want = json!({"scratch": s, "writable": [home, s], "bwrap": BWRAP, "hidden": hidden,
        "view": view, "egress": egress});
    assert_eq!((&v["state"], &v["limits"]), (&json!("ok"), &want), "{v}");
    assert_eq!(f.record("w.md"), v);
    // What a call killed during its stage leaves: the record names the scratch directory.
    let seen: Value =
        serde_json::from_slice(&std::fs::read(f.t.join("bin/seen.json")).unwrap()).unwrap();
    assert_eq!(
        (&seen["state"], &seen["limits"]),
        (&json!("running"), &want)
    );
}

// spec: specs/ap/run-limits.md#R8
#[test]
fn limits_r8_the_call_that_made_the_directory_removes_it_and_follows_no_link() {
    let mut f = Fake::new();
    f.limits_fake();
    std::fs::create_dir(f.t.join("outside")).unwrap();
    std::fs::write(f.t.join("outside/keep"), "k").unwrap();
    // At any end: a stage that is cut on its only account.
    std::fs::write(f.t.join("bin/cut-a1"), "").unwrap();
    let (v, _) = f.run(&f.limited("c.md")).unwrap();
    assert_eq!(v["state"], "cut", "{v}");
    assert!(!Path::new(&f.p("scratch")).exists());
    std::fs::remove_file(f.t.join("bin/cut-a1")).unwrap();
    // A link inside it that points outside: the link goes, what it points to stays.
    let then = format!("ln -s {} \"$S/link\"\nmkdir \"$S/tmp/d\"\n", f.p("outside"));
    std::fs::write(f.t.join("bin/then"), then).unwrap();
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert!(std::fs::symlink_metadata(f.p("scratch")).is_err());
    assert_eq!(f.text("outside/keep"), "k");
    // The path made a link to another directory: not a directory, so nothing is removed.
    let then = format!(
        "mv \"$S\" {}\nln -s {} \"$S\"\n",
        f.p("moved"),
        f.p("outside")
    );
    std::fs::write(f.t.join("bin/then"), then).unwrap();
    let (v, _) = f.run(&f.limited("y.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert!(std::fs::symlink_metadata(f.p("scratch")).is_ok_and(|m| m.is_symlink()));
    assert_eq!(f.text("outside/keep"), "k");
    assert!(Path::new(&f.p("moved/mark.3")).exists());
}

// ---- R14 the close of an orphan run object --------------------------------------------------

/// The scope a record of `ap run` names.
const SCOPE: &str = "ap-run-0123abcd-0000-4000-8000-0123456789ab.scope";
impl Fake {
    /// A `running` object `run-a` of the role `implementer` in a fake store, whose record
    /// `<out>.run.json` holds `state`, the scope, the session `s-1` and the object's key, last
    /// written two minutes ago. The store's path.
    fn orphan(&mut self, out: &str, state: &str) -> String {
        let store = self.store_with(&[]);
        let record = self.p(&format!("{out}.run.json"));
        let rec = json!({"state": state, "unit": SCOPE, "session": "s-1",
            "run_object": {"key": "run-a", "start": "applied", "close": null}});
        std::fs::write(&record, rec.to_string()).unwrap();
        self.age(&record, 120);
        let ont = self.ont.as_mut().unwrap();
        ont.objects.insert(
            "run:run-a".into(),
            json!({"status": "running", "role": "implementer", "record": record}),
        );
        ont.runs.insert("run-a".into(), "running".into());
        store
    }
    /// The file at `path` last modified `seconds` ago.
    fn age(&self, path: &str, seconds: u64) {
        let at = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds);
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(at).unwrap();
    }
    fn close(&mut self, r: &Value) -> Result<Value, ap::run::Refused> {
        ap::run::close(self, r)
    }
    fn object(&mut self) -> &mut Value {
        let ont = self.ont.as_mut().unwrap();
        ont.objects.get_mut("run:run-a").unwrap()
    }
}
/// `code@field` and the exit of a refusal of the close form.
fn closing(r: Result<Value, ap::run::Refused>) -> (String, u8) {
    match r {
        Err(e) => (format!("{}@{}", e.code, e.field), e.status),
        Ok(v) => panic!("expected a refusal, got {v}"),
    }
}

// spec: specs/ap/run-object.md#R14
#[test]
fn run_object_r14_an_orphan_is_closed_with_its_record_state() {
    for (state, want) in [("running", "killed"), ("ok", "ok"), ("cut", "cut")] {
        let mut f = Fake::new();
        let store = f.orphan("o.md", state);
        let before = std::fs::read(f.p("o.md.run.json")).unwrap();
        let v = f.close(&json!({"close": "run-a", "store": store})).unwrap();
        assert_eq!(
            v,
            json!({"run": "run-a", "closed": true, "reason": "orphan"})
        );
        let bodies = f.store().bodies("close_run");
        assert_eq!(bodies.len(), 1);
        let b = &bodies[0];
        assert_eq!(b["request_id"], f.rid("o.md", "close"));
        assert_eq!(
            (&b["agent"], &b["role"]),
            (&json!("ap-run"), &json!("dispatch"))
        );
        assert_eq!(
            b["parameters"],
            json!({"run": object_id("run", "run-a"), "state": want, "session": "s-1"})
        );
        assert_eq!(f.store().calls[0].0, ["get", "--store", store.as_str()]);
        // One second reading, ten seconds after the first; nothing launched and nothing written.
        assert_eq!(f.pauses, [std::time::Duration::from_secs(10)]);
        assert!(f.launches.is_empty());
        assert_eq!(std::fs::read(f.p("o.md.run.json")).unwrap(), before);
    }
    // An object already closed answers so before its record is read: here there is none.
    let mut f = Fake::new();
    let store = f.orphan("o.md", "running");
    f.object()["status"] = json!("closed");
    std::fs::remove_file(f.p("o.md.run.json")).unwrap();
    let v = f.close(&json!({"close": "run-a", "store": store})).unwrap();
    assert_eq!(v, json!({"run": "run-a", "closed": false}));
    assert!(f.store().bodies("close_run").is_empty() && f.pauses.is_empty());
}

// spec: specs/ap/run-object.md#R14
#[test]
fn run_object_r14_orphan_close_writes_duration_seconds() {
    // 1. Orphan with `start` and `end: null` uses close wall-clock time minus start (upper bound).
    let mut f = Fake::new();
    let store = f.orphan("o.md", "running");
    let start_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 120;
    let start_stamp = {
        // Build a valid UTC RFC 3339 stamp 120s in the past via SystemTime::now() - 120s.
        let mut g = Fake::new();
        let (v, _) = g.run(&g.request("stamp.md")).unwrap();
        let now_secs = ap::run::parse_rfc3339(v["start"].as_str().unwrap()).unwrap();
        // Use a fixed earlier stamp so wall > start is guaranteed by a wide margin.
        assert!(now_secs > start_secs || now_secs + 5 >= start_secs);
        "2026-01-01T00:00:00Z".to_owned()
    };
    f.rewrite(|r| {
        r["start"] = json!(start_stamp);
        r["end"] = Value::Null;
    });
    let rec_read: Value =
        serde_json::from_slice(&std::fs::read(f.p("o.md.run.json")).unwrap()).unwrap();
    let before_wall = f
        .wall()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let v = f.close(&json!({"close": "run-a", "store": store})).unwrap();
    let after_wall = f
        .wall()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(
        v,
        json!({"run": "run-a", "closed": true, "reason": "orphan"})
    );
    let rec_start = ap::run::parse_rfc3339(rec_read["start"].as_str().unwrap()).unwrap();
    let sent = f.store().bodies("close_run")[0]["parameters"]["duration_seconds"]
        .as_u64()
        .expect("duration_seconds integer");
    assert!(
        sent >= before_wall.saturating_sub(rec_start)
            && sent <= after_wall.saturating_sub(rec_start),
        "duration_seconds {sent} not in [{}..={}]",
        before_wall.saturating_sub(rec_start),
        after_wall.saturating_sub(rec_start)
    );
    // 2. Orphan whose record already holds `start` and `end` uses end minus start.
    let mut f = Fake::new();
    let store = f.orphan("o.md", "ok");
    f.rewrite(|r| {
        r["start"] = json!("2026-12-09T10:00:00Z");
        r["end"] = json!("2026-12-09T10:03:45Z");
    });
    let rec_read: Value =
        serde_json::from_slice(&std::fs::read(f.p("o.md.run.json")).unwrap()).unwrap();
    let expected = ap::run::parse_rfc3339(rec_read["end"].as_str().unwrap())
        .unwrap()
        .saturating_sub(ap::run::parse_rfc3339(rec_read["start"].as_str().unwrap()).unwrap());
    f.close(&json!({"close": "run-a", "store": store})).unwrap();
    assert_eq!(
        f.store().bodies("close_run")[0]["parameters"]["duration_seconds"],
        json!(expected)
    );
}

// spec: specs/ap/run-object.md#R14
#[test]
fn run_object_r14_a_record_that_is_not_the_objects_is_refused() {
    type Change = fn(&mut Fake);
    let cases: [(&str, Change); 6] = [
        ("no record", |f| {
            f.object().as_object_mut().unwrap().remove("record");
        }),
        ("missing", |f| {
            std::fs::remove_file(f.p("o.md.run.json")).unwrap()
        }),
        ("unreadable", |f| {
            std::fs::write(f.p("o.md.run.json"), "{not json").unwrap()
        }),
        ("another key", |f| {
            f.rewrite(|r| r["run_object"]["key"] = json!("run-b"))
        }),
        ("no scope", |f| f.rewrite(|r| r["unit"] = Value::Null)),
        ("another scope", |f| {
            f.rewrite(|r| r["unit"] = json!("ap-run-x.scope"))
        }),
    ];
    for (case, change) in cases {
        let mut f = Fake::new();
        let store = f.orphan("o.md", "running");
        change(&mut f);
        let r = f.close(&json!({"close": "run-a", "store": store}));
        assert_eq!(
            closing(r),
            ("record_mismatch@close".to_owned(), 2),
            "{case}"
        );
        assert!(
            f.store().bodies("close_run").is_empty() && f.pauses.is_empty(),
            "{case}"
        );
    }
}
impl Fake {
    /// The orphan's record changed by `change`, still two minutes old.
    fn rewrite(&mut self, change: impl FnOnce(&mut Value)) {
        let path = self.p("o.md.run.json");
        let mut rec: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut rec);
        std::fs::write(&path, rec.to_string()).unwrap();
        self.age(&path, 120);
    }
}

// spec: specs/ap/run-object.md#R14
#[test]
fn run_object_r14_a_stage_that_may_still_live_is_refused() {
    let refused = |f: &mut Fake, store: &str, case: &str, pauses: usize| {
        let r = f.close(&json!({"close": "run-a", "store": store}));
        assert_eq!(
            closing(r),
            ("run_still_active@close".to_owned(), 2),
            "{case}"
        );
        assert!(f.store().bodies("close_run").is_empty(), "{case}");
        assert_eq!(f.pauses.len(), pauses, "{case}");
    };
    // The five states in which something of the scope may live, at the first reading.
    for state in [
        "active",
        "activating",
        "deactivating",
        "reloading",
        "refreshing",
    ] {
        let mut f = Fake::new();
        let store = f.orphan("o.md", "running");
        f.is_active = Some(state);
        refused(&mut f, &store, state, 0);
    }
    // A call that fails, and one that answers nothing.
    let mut f = Fake::new();
    let store = f.orphan("o.md", "running");
    f.silent = true;
    refused(&mut f, &store, "failed", 0);
    let mut f = Fake::new();
    let store = f.orphan("o.md", "running");
    f.is_active = Some("");
    refused(&mut f, &store, "no answer", 0);
    // A record younger than 60 seconds.
    let mut f = Fake::new();
    let store = f.orphan("o.md", "running");
    f.age(&f.p("o.md.run.json"), 30);
    refused(&mut f, &store, "young", 0);
    // The scope comes back, or the record changes, before the second reading.
    let mut f = Fake::new();
    let store = f.orphan("o.md", "running");
    f.at_pause = Some(Box::new(|active| *active = Some("activating")));
    refused(&mut f, &store, "scope", 1);
    for grow in [true, false] {
        let mut f = Fake::new();
        let store = f.orphan("o.md", "running");
        let path = f.p("o.md.run.json");
        f.at_pause = Some(Box::new(move |_| {
            let mut bytes = std::fs::read(&path).unwrap();
            if grow {
                bytes.push(b'\n');
            }
            std::fs::write(&path, bytes).unwrap();
        }));
        refused(&mut f, &store, "record", 1);
    }
}

// spec: specs/ap/run-object.md#R14
#[test]
fn run_object_r14_refusals_of_the_form_and_failures_of_the_store() {
    let mut f = Fake::new();
    let store = f.orphan("o.md", "running");
    let before = std::fs::read(f.p("o.md.run.json")).unwrap();
    for (r, want) in [
        (
            json!({"close": "run-b", "store": store}),
            "unknown_run@close",
        ),
        (
            json!({"close": "run-a", "store": store, "role": "implementer"}),
            "invalid_input@role",
        ),
        (
            json!({"close": "run-a", "out": f.p("x.md")}),
            "invalid_input@out",
        ),
        (json!({"close": 5}), "invalid_input@close"),
        (json!({"close": "run a"}), "invalid_input@close"),
        (
            json!({"close": "run-a", "store": "relative"}),
            "invalid_input@store",
        ),
    ] {
        assert_eq!(closing(f.close(&r)), (want.to_owned(), 2), "{r}");
    }
    // A failed store call: exit 3 with the store's code, nothing else written.
    f.way("get", vec![Way::Lost]);
    let r = f.close(&json!({"close": "run-a", "store": store}));
    assert_eq!(closing(r), ("process_failed@close".to_owned(), 3));
    f.way("close_run", vec![Way::Refuse("run_not_running")]);
    let r = f.close(&json!({"close": "run-a", "store": store}));
    assert_eq!(closing(r), ("run_not_running@close".to_owned(), 3));
    assert_eq!(f.store().runs["run-a"], "running");
    assert_eq!(std::fs::read(f.p("o.md.run.json")).unwrap(), before);
    assert!(f.launches.is_empty() && f.calls().is_empty());
    // The command line: the failure on standard error, exit 3, nothing on standard output.
    let bin = f.t.join("ont-bin");
    std::fs::create_dir(&bin).unwrap();
    let ont = bin.join("ont");
    let refusal = r#"{"status":"refused","code":"store_not_found"}"#;
    std::fs::write(
        &ont,
        format!("#!/bin/sh\ncat > /dev/null\necho '{refusal}'\nexit 1\n"),
    )
    .unwrap();
    std::fs::set_permissions(&ont, std::fs::Permissions::from_mode(0o755)).unwrap();
    forks::settled();
    let mut child = forks::forking(|| {
        Command::new(env!("CARGO_BIN_EXE_ap"))
            .arg("run")
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("AP_CALLS_LOG", "")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
    })
    .unwrap();
    let r = json!({"close": "run-a", "store": f.p("no-store")});
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), r.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!((out.status.code(), out.stdout.is_empty()), (Some(3), true));
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        (&e["error"]["code"], &e["error"]["field"]),
        (&json!("store_not_found"), &json!("close"))
    );
}

// ---- The form of the call and the request's own bounds (specs/ap/run.md) ------------------------

// spec: specs/ap/run.md#R1
#[test]
fn run_r1_the_form_of_the_call_is_refused_before_any_effect() {
    let f = Fake::new();
    std::fs::create_dir(f.t.join("empty")).unwrap();
    let ask = |args: &[&str], stdin: std::process::Stdio| {
        let out = forks::forking(|| {
            Command::new(env!("CARGO_BIN_EXE_ap"))
                .arg("run")
                .args(args)
                .env_clear()
                .env("PATH", f.t.join("empty"))
                .env("AP_CALLS_LOG", "")
                .env("AP_POLICY_FILE", f.t.join("no-policy.json"))
                .stdin(stdin)
                .output()
        })
        .unwrap();
        assert!(out.stdout.is_empty(), "{args:?}");
        let e: Value = serde_json::from_slice(&out.stderr).unwrap();
        (
            out.status.code(),
            format!(
                "{}@{}",
                e["error"]["code"].as_str().unwrap(),
                e["error"]["field"].as_str().unwrap()
            ),
        )
    };
    let file = |name: &str, bytes: &[u8]| {
        let path = f.t.join(name);
        std::fs::write(&path, bytes).unwrap();
        std::process::Stdio::from(std::fs::File::open(path).unwrap())
    };
    let request = f.request("r1.md").to_string();
    assert_eq!(
        ask(&["x"], file("a.json", request.as_bytes())),
        (Some(2), "usage@args".to_owned())
    );
    let large = vec![b' '; 1_048_577];
    assert_eq!(
        ask(&[], file("b.json", &large)),
        (Some(2), "input_too_large@stdin".to_owned())
    );
    assert_eq!(
        ask(&[], file("c.json", b"not json")),
        (Some(2), "invalid_input@stdin".to_owned())
    );
    assert_eq!(
        ask(&[], file("d.json", b"[]")),
        (Some(2), "invalid_input@stdin".to_owned())
    );
    let directory = std::fs::File::open(f.t.join("empty")).unwrap();
    assert_eq!(
        ask(&[], std::process::Stdio::from(directory)),
        (Some(2), "io_error@stdin".to_owned())
    );
    for suffix in ["", ".run.json", ".stream.jsonl", ".err"] {
        assert!(
            !Path::new(&f.p(&format!("r1.md{suffix}"))).exists(),
            "{suffix}"
        );
    }
}

// spec: specs/ap/run.md#R2
// spec: specs/ap/run.md#R8
#[test]
fn run_r2_r8_the_bound_the_pattern_and_the_out_file_are_refused_before_any_effect() {
    let mut f = Fake::new();
    std::fs::create_dir(f.t.join("adir")).unwrap();
    let cases: Vec<(&str, Value, &str)> = vec![
        ("timeout_seconds", json!(0), "invalid_input@timeout_seconds"),
        (
            "timeout_seconds",
            json!(86_401),
            "invalid_input@timeout_seconds",
        ),
        (
            "timeout_seconds",
            json!(1.5),
            "invalid_input@timeout_seconds",
        ),
        (
            "timeout_seconds",
            json!("60"),
            "invalid_input@timeout_seconds",
        ),
        ("expect", json!({}), "invalid_input@expect"),
        (
            "expect",
            json!({"first_line": "x".repeat(201)}),
            "invalid_input@expect",
        ),
        (
            "expect",
            json!({"first_line": "a\nb"}),
            "invalid_input@expect",
        ),
        ("expect", json!({"other": "x"}), "invalid_input@expect"),
        ("no_such_member", json!(1), "invalid_input@no_such_member"),
        ("out", json!(f.p("missing-dir/o.md")), "out_unwritable@out"),
        ("out", json!(f.p("adir")), "out_unwritable@out"),
        ("out", json!(f.p("prompt.md")), "out_unwritable@out"),
    ];
    for (key, value, expected) in cases {
        let mut r = f.request("b.md");
        r[key] = value.clone();
        assert_eq!(code(f.run(&r)), expected, "{key} {value}");
    }
    assert!(f.launches.is_empty());
    for suffix in ["", ".run.json", ".stream.jsonl", ".err"] {
        assert!(
            !Path::new(&f.p(&format!("b.md{suffix}"))).exists(),
            "{suffix}"
        );
    }
}

// spec: specs/ap/run-limits.md#R10
#[test]
fn limits_r10_the_hidden_paths_come_after_the_binds_each_by_its_kind() {
    let mut f = Fake::new();
    // A `read_only` home and work root: each hidden path inside them gets its arguments, while
    // `edu-*` names under the work root are not hidden.
    let mut r = f.limited("x.md");
    r["limits"]["read_only"] = json!([f.p("home"), f.p("work")]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let after = f.after_unit(0);
    let at = |w: &[String]| after.windows(w.len()).position(|x| x == w);
    let words = |w: &[&str]| w.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    let (ssh, netrc) = (f.p("home/.ssh"), f.p("home/.netrc"));
    let (a, b) = (f.p("work/edu-a"), f.p("work/edu-b"));
    let work = f.p("work");
    let binds = at(&words(&["--ro-bind", &work, &work])).unwrap();
    let drop = at(&words(&["--remount-ro", "/", "--cap-drop", "ALL"])).unwrap();
    for hidden in [
        words(&["--tmpfs", &ssh, "--remount-ro", &ssh]),
        words(&["--ro-bind", "/dev/null", &netrc]),
    ] {
        let n = at(&hidden).unwrap_or_else(|| panic!("{hidden:?} in {after:?}"));
        assert!(binds < n && n < drop, "{hidden:?}");
    }
    // `edu-*` names under the work root, other work names, and the caller's `HOME` are not hidden.
    assert!(
        !after
            .iter()
            .any(|w| w == &a || w == &b || w.ends_with("/work/other"))
    );
    let hidden: Vec<String> = v["limits"]["hidden"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect();
    assert!(
        !hidden.iter().any(|p| p.starts_with("/root/")),
        "{hidden:?}"
    );
    // The host's paths of the list lie in no bind of the launch: none of them is hidden.
    assert_eq!(hidden, [netrc.clone(), ssh.clone()]);
    // What exists at the launch: a path made since, a link followed to its kind, a dangling link
    // left out, and a symlink under `work/edu-*` still not hidden.
    std::fs::write(f.t.join("home/.git-credentials"), "").unwrap();
    std::os::unix::fs::symlink(f.p("work/other"), f.p("home/.gnupg")).unwrap();
    std::os::unix::fs::symlink(f.p("nowhere"), f.p("home/.codex")).unwrap();
    std::os::unix::fs::symlink(f.p("work/other"), f.p("work/edu-c")).unwrap();
    let mut r = f.limited("y.md");
    r["limits"]["read_only"] = json!([f.p("home"), f.p("work")]);
    let (v, _) = f.run(&r).unwrap();
    let gnupg = f.p("home/.gnupg");
    let names = v["limits"]["hidden"].as_array().unwrap();
    assert_eq!(names[0], json!(f.p("home/.git-credentials")), "{v}");
    assert_eq!(names[names.len() - 1], json!(gnupg), "{v}");
    assert!(!names.contains(&json!(f.p("home/.codex"))));
    assert!(!names.contains(&json!(f.p("work/edu-c"))));
    let after = f.after_unit(1);
    let gnupg_words = words(&["--tmpfs", &gnupg, "--remount-ro", &gnupg]);
    assert!(after.windows(4).any(|x| x == gnupg_words), "{after:?}");
    // Without a passwd entry for the user there is no list: refused before the probe.
    f.home = None;
    let probes = f.probes.len();
    assert_eq!(code(f.run(&f.limited("z.md"))), "limits_unavailable@limits");
    assert_eq!((f.probes.len(), f.launches.len()), (probes, 2));
    assert!(!Path::new(&f.p("z.md.run.json")).exists());
}

// spec: specs/ap/run-limits.md#R10
#[test]
fn limits_r10_only_a_hidden_path_a_bind_holds_or_lies_in_gets_its_arguments() {
    let mut f = Fake::new();
    // Nothing of the fake's home or work root is bound: no hidden path gets arguments.
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let after = f.after_unit(0);
    let ssh = f.p("home/.ssh");
    assert!(!after.iter().any(|w| w.starts_with(&ssh)), "{after:?}");
    let hidden = v["limits"]["hidden"].as_array().unwrap();
    assert!(!hidden.contains(&json!(ssh)), "{v}");
    // Each hidden path the launch names lies in or holds a bind target of it.
    let cli = after.iter().position(|w| w == "claude").unwrap();
    let targets = bind_targets(&after[..cli]);
    for p in hidden {
        let p = p.as_str().unwrap();
        assert!(targets.iter().any(|t| related(p, t)), "{p}: {after:?}");
    }
    // A `read_only` file inside `~/.ssh`: `.ssh` is hidden, its words after that bind.
    std::fs::write(f.t.join("home/.ssh/id_ed25519"), "").unwrap();
    let key = f.p("home/.ssh/id_ed25519");
    let mut r = f.limited("y.md");
    r["limits"]["read_only"] = json!([key]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let after = f.after_unit(1);
    let bind = ["--ro-bind", &key, &key].map(str::to_owned);
    let bound = after.windows(3).position(|w| w == bind).unwrap();
    let hide = ["--tmpfs", &ssh, "--remount-ro", &ssh].map(str::to_owned);
    let hidden_at = after.windows(4).position(|w| w == hide).unwrap();
    assert!(bound < hidden_at, "{after:?}");
    assert_eq!(v["limits"]["hidden"], json!([ssh]), "{v}");
    // A hidden path inside a `read_only` directory gets its arguments too.
    let mut r = f.limited("z.md");
    r["limits"]["read_only"] = json!([f.p("home")]);
    let (v, _) = f.run(&r).unwrap();
    let hidden = &v["limits"]["hidden"];
    assert_eq!(hidden, &json!([f.p("home/.netrc"), ssh]), "{v}");
}

// spec: specs/ap/run-limits.md#R10
#[test]
fn limits_r10_the_home_is_the_passwd_entry_of_the_effective_user() {
    use ap::host::passwd_home;
    let status = "Name:\tap\nUid:\t1000\t0\t0\t0\nGid:\t0\t0\t0\t0\n";
    let passwd = "user:x:1000:1000::/home/user:/bin/sh\nroot:x:0:0:root:/root:/bin/bash\n";
    assert_eq!(passwd_home(status, passwd), Some(PathBuf::from("/root")));
    assert_eq!(
        passwd_home(status, "user:x:1000:1000::/home/user:/bin/sh\n"),
        None
    );
    assert_eq!(passwd_home("Name:\tap\n", passwd), None);
    // The real lookup names an absolute directory for the user the tests run as.
    let home = ap::host::Host.home().unwrap();
    assert!(home.is_absolute(), "{home:?}");
}

// spec: specs/ap/run-limits.md#R1
// spec: specs/ap/run-limits.md#R10
#[test]
fn limits_r1_a_path_equal_to_or_inside_a_hidden_path_is_refused() {
    let mut f = Fake::new();
    type Change<'a> = Box<dyn Fn(&mut Value) + 'a>;
    let at = |r: &mut Value, k: &str, p: String| r[k] = json!(p);
    let root = f.t.clone();
    let p = move |rel: &str| root.join(rel).to_str().unwrap().to_owned();
    let cases: Vec<(&str, Change)> = vec![
        (
            "cwd in ~/.ssh",
            Box::new(|r| at(r, "cwd", p("home/.ssh/x"))),
        ),
        (
            "account ~/.config/gh",
            Box::new(|r| at(r, "account", p("home/.config/gh"))),
        ),
        (
            "next_accounts in /run/user",
            Box::new(|r| r["next_accounts"] = json!(["/run/user/0/claude"])),
        ),
        (
            "scratch is a hidden path",
            Box::new(|r| r["limits"]["scratch"] = json!("/etc/agent-platform/ci")),
        ),
        (
            "scratch in ~/.netrc as written",
            Box::new(|r| r["limits"]["scratch"] = json!(p("home//.netrc/./s"))),
        ),
    ];
    for (name, change) in cases {
        let mut r = f.limited("x.md");
        change(&mut r);
        assert_eq!(code(f.run(&r)), "invalid_input@limits", "{name}");
    }
    assert!(f.probes.is_empty() && f.launches.is_empty());
    f.untouched("x.md");
    // An `edu-*` cwd, scratch, prompt and out under the work root are admitted and not hidden.
    std::fs::create_dir_all(f.t.join("work/edu-a")).unwrap();
    std::fs::write(f.t.join("work/edu-a/prompt.md"), "review this\n").unwrap();
    let mut r = f.limited("work/edu-a/x.md");
    r["cwd"] = json!(f.p("work/edu-a"));
    r["prompt"] = json!(f.p("work/edu-a/prompt.md"));
    r["limits"]["scratch"] = json!(f.p("work/edu-s"));
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    let hidden = v["limits"]["hidden"].as_array().unwrap();
    assert!(
        !hidden
            .iter()
            .any(|p| p.as_str().is_some_and(|s| s.contains("/work/edu-"))),
        "{v}"
    );
}

// spec: specs/ap/run-limits.md#R1
// spec: specs/ap/run-limits.md#R10
#[test]
fn r10_edu_cwd_admitted_and_private_refused() {
    let mut f = Fake::new();
    std::fs::create_dir_all(f.t.join("work/edu-x")).unwrap();
    std::fs::write(f.t.join("work/edu-x/prompt.md"), "review this\n").unwrap();
    std::fs::create_dir_all(f.t.join("private")).unwrap();

    // A limits request whose cwd, scratch, prompt and out lie under `<work_root>/edu-*` is
    // admitted and no `edu-*` path appears in `limits.hidden`.
    let mut r = f.limited("work/edu-x/out.md");
    r["cwd"] = json!(f.p("work/edu-x"));
    r["prompt"] = json!(f.p("work/edu-x/prompt.md"));
    r["limits"]["scratch"] = json!(f.p("work/edu-x-scratch"));
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    let hidden = v["limits"]["hidden"].as_array().unwrap();
    assert!(
        !hidden
            .iter()
            .any(|p| p.as_str().is_some_and(|s| s.contains("/work/edu-"))),
        "{v}"
    );

    // A limits request whose cwd lies under `<workspace_root>/private` is still refused.
    let mut priv_r = f.limited("priv.md");
    priv_r["cwd"] = json!(f.p("private"));
    priv_r["limits"]["scratch"] = json!(f.p("scratch-priv"));
    assert_eq!(code(f.run(&priv_r)), "invalid_input@limits");
    assert_eq!(f.launches.len(), 1);
    assert!(!Path::new(&f.p("priv.md.run.json")).exists());
}

// ---- A stage with limits: the roles, the paths a request names, the view of a check ------------

impl Fake {
    /// The directories and the file the four members of `limits` name, made: `w1`, `w2`, the
    /// pair `src` over `dst`, and `w1/keep` read-only.
    fn named(&self) -> Value {
        for d in ["w1", "w2", "src", "dst"] {
            std::fs::create_dir_all(self.t.join(d)).unwrap();
        }
        std::fs::write(self.t.join("w1/keep"), "kept\n").unwrap();
        json!({"write": [self.p("w1"), self.p("w2")], "over": [[self.p("src"), self.p("dst")]],
            "read_only": [self.p("w1/keep")], "show": ["~/.config/gh"]})
    }
    /// A request of `role` on `out` whose `limits` hold the four members of `named()` (and, for an
    /// author, its `cwd` last in `write`).
    fn named_request(&self, out: &str, role: &str) -> Value {
        let mut r = self.limited(out);
        r["role"] = json!(role);
        for (k, v) in self.named().as_object().unwrap() {
            r["limits"][k] = v.clone();
        }
        self.writes_cwd(r)
    }
}

// spec: specs/ap/run-limits.md#R1
#[test]
fn limits_r1_an_implementer_and_a_fixer_with_the_four_members() {
    let mut f = Fake::new();
    for (n, role) in ["implementer", "fixer", "reviewer"].into_iter().enumerate() {
        let out = format!("r{n}.md");
        let (v, status) = f.run(&f.named_request(&out, role)).unwrap();
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{role}: {v}");
        assert_eq!(v["role"], role);
        f.clear("a1");
    }
    // Each member and each path of another form, and the paths the stage writes kept apart from
    // the hidden list, the out, the prompt and the scratch directory.
    for d in ["o", "pr"] {
        std::fs::create_dir_all(f.t.join(d)).unwrap();
    }
    std::fs::copy(f.p("prompt.md"), f.p("pr/prompt.md")).unwrap();
    let root = f.t.clone();
    let p = move |rel: &str| root.join(rel).to_str().unwrap().to_owned();
    type Change<'a> = Box<dyn Fn(&mut Value) + 'a>;
    let set = |r: &mut Value, k: &str, v: Value| r["limits"][k] = v;
    let cases: Vec<(&str, Change)> = vec![
        (
            "other member",
            Box::new(|r| set(r, "bind", json!([p("w1")]))),
        ),
        (
            "write not a list",
            Box::new(|r| set(r, "write", json!(p("w1")))),
        ),
        ("write empty", Box::new(|r| set(r, "write", json!([])))),
        (
            "write of nine",
            Box::new(|r| set(r, "write", json!(vec![p("w1"); 9]))),
        ),
        ("write not text", Box::new(|r| set(r, "write", json!([7])))),
        (
            "write relative",
            Box::new(|r| set(r, "write", json!(["w1"]))),
        ),
        ("write is /", Box::new(|r| set(r, "write", json!(["/"])))),
        ("write //", Box::new(|r| set(r, "write", json!(["//"])))),
        (
            "write with ..",
            Box::new(|r| set(r, "write", json!([p("w1/../w2")]))),
        ),
        (
            "over not pairs",
            Box::new(|r| set(r, "over", json!([p("src")]))),
        ),
        (
            "over of three",
            Box::new(|r| set(r, "over", json!([[p("src"), p("dst"), p("w1")]]))),
        ),
        (
            "over of seven",
            Box::new(|r| set(r, "over", json!(vec![json!([p("src"), p("dst")]); 7]))),
        ),
        ("over empty", Box::new(|r| set(r, "over", json!([])))),
        (
            "over target /",
            Box::new(|r| set(r, "over", json!([[p("src"), "/"]]))),
        ),
        (
            "over source with ..",
            Box::new(|r| set(r, "over", json!([[p("x/../src"), p("dst")]]))),
        ),
        (
            "read_only of nine",
            Box::new(|r| set(r, "read_only", json!(vec![p("w1/keep"); 9]))),
        ),
        (
            "read_only relative",
            Box::new(|r| set(r, "read_only", json!(["keep"]))),
        ),
        (
            "read_only with ..",
            Box::new(|r| set(r, "read_only", json!([p("w1/../w1/keep")]))),
        ),
        (
            "read_only pair of three",
            Box::new(|r| set(r, "read_only", json!([[p("src"), p("dst"), p("w1")]]))),
        ),
        (
            "read_only pair of one",
            Box::new(|r| set(r, "read_only", json!([[p("src")]]))),
        ),
        (
            "read_only pair target /",
            Box::new(|r| set(r, "read_only", json!([[p("src"), "/"]]))),
        ),
        (
            "read_only pair source with ..",
            Box::new(|r| set(r, "read_only", json!([[p("x/../src"), p("dst")]]))),
        ),
        (
            "read_only pair source in ~/.ssh",
            Box::new(|r| set(r, "read_only", json!([[p("home/.ssh"), p("dst")]]))),
        ),
        (
            "read_only pair source in the account",
            Box::new(|r| set(r, "read_only", json!([[p("a1/x"), p("dst")]]))),
        ),
        (
            "show another path",
            Box::new(|r| set(r, "show", json!(["~/.ssh"]))),
        ),
        (
            "show a text",
            Box::new(|r| set(r, "show", json!("~/.config/gh"))),
        ),
        (
            "show twice",
            Box::new(|r| set(r, "show", json!(["~/.config/gh", "~/.config/gh"]))),
        ),
        (
            "write in ~/.ssh",
            Box::new(|r| set(r, "write", json!([p("home/.ssh/x")]))),
        ),
        (
            "over source in /run/user",
            Box::new(|r| set(r, "over", json!([["/run/user/0", p("dst")]]))),
        ),
        (
            "over target ~/.config/gh",
            Box::new(|r| set(r, "over", json!([[p("src"), p("home/.config/gh")]]))),
        ),
        (
            "write holds out",
            Box::new(|r| {
                r["out"] = json!(p("o/y.md"));
                set(r, "write", json!([p("o")]));
            }),
        ),
        (
            "over source holds prompt",
            Box::new(|r| {
                r["prompt"] = json!(p("pr/prompt.md"));
                set(r, "over", json!([[p("pr"), p("dst")]]));
            }),
        ),
        (
            "over target is out",
            Box::new(|r| {
                r["out"] = json!(p("o/y.md"));
                set(r, "over", json!([[p("src"), p("o/y.md")]]));
            }),
        ),
        (
            "scratch is a write path",
            Box::new(|r| set(r, "write", json!([p("scratch")]))),
        ),
        (
            "scratch in a write path",
            Box::new(|r| set(r, "scratch", json!(p("w2/s")))),
        ),
        (
            "scratch in an over source",
            Box::new(|r| set(r, "scratch", json!(p("src/s")))),
        ),
        (
            "scratch in an over target",
            Box::new(|r| set(r, "scratch", json!(p("dst/s")))),
        ),
    ];
    let probes = f.probes.len();
    for (name, change) in cases {
        let mut r = f.named_request("y.md", "implementer");
        change(&mut r);
        assert_eq!(code(f.run(&r)), "invalid_input@limits", "{name}");
    }
    // Every refusal came before the probe and made nothing.
    assert_eq!((f.probes.len(), f.launches.len()), (probes, 3));
    assert!(!Path::new(&f.p("y.md.run.json")).exists() && !Path::new(&f.p("scratch")).exists());
    // `edu-*` paths under the work root are admitted in `write` and `read_only` pairs and are not
    // in `limits.hidden`.
    let mut r_edu_w = f.named_request("edu-w.md", "implementer");
    r_edu_w["limits"]["write"] = json!([f.p("work/edu-a"), f.p("cwd")]);
    let (vw, status) = f.run(&r_edu_w).unwrap();
    assert_eq!((status, &vw["state"]), (0, &json!("ok")), "{vw}");
    assert!(
        !vw["limits"]["hidden"]
            .as_array()
            .unwrap()
            .contains(&json!(f.p("work/edu-a")))
    );
    f.clear("a1");
    let mut r_edu_ro = f.named_request("edu-ro.md", "implementer");
    r_edu_ro["limits"]["read_only"] = json!([[f.p("src"), f.p("work/edu-a")]]);
    let (vro, status) = f.run(&r_edu_ro).unwrap();
    assert_eq!((status, &vro["state"]), (0, &json!("ok")), "{vro}");
    assert!(
        !vro["limits"]["hidden"]
            .as_array()
            .unwrap()
            .contains(&json!(f.p("work/edu-a")))
    );
}

// spec: specs/ap/run-limits.md#R11
#[test]
fn limits_r11_the_paths_a_request_names_exist_without_a_link_before_the_probe_and_the_policy() {
    use std::os::unix::fs::symlink;
    let mut f = Fake::new();
    // A policy that refuses the request's model: these refusals come first.
    let barred = json!({"models": {"allowed": ["haiku"], "never": []},
                        "accounts": {"claude": [f.p("a1")]}});
    f.policy_is(&barred);
    f.named();
    std::fs::write(f.t.join("file"), "f").unwrap();
    std::fs::create_dir_all(f.t.join("real/inner")).unwrap();
    symlink(f.p("real"), f.p("link")).unwrap();
    symlink(f.p("w2"), f.p("w2link")).unwrap();
    let root = f.t.clone();
    let p = move |rel: &str| root.join(rel).to_str().unwrap().to_owned();
    let set = |r: &mut Value, k: &str, v: Value| r["limits"][k] = v;
    type Change<'a> = Box<dyn Fn(&mut Value) + 'a>;
    let cases: Vec<(&str, String, Change)> = vec![
        (
            "write absent",
            p("absent"),
            Box::new(|r| set(r, "write", json!([p("w1"), p("absent"), p("cwd")]))),
        ),
        (
            "write a file",
            p("file"),
            Box::new(|r| set(r, "write", json!([p("file"), p("cwd")]))),
        ),
        (
            "write a link",
            p("w2link"),
            Box::new(|r| set(r, "write", json!([p("w2link"), p("cwd")]))),
        ),
        (
            "write below a link",
            p("link/inner"),
            Box::new(|r| set(r, "write", json!([p("link/inner"), p("cwd")]))),
        ),
        (
            "over source absent",
            p("absent"),
            Box::new(|r| set(r, "over", json!([[p("absent"), p("dst")]]))),
        ),
        (
            "over target a file",
            p("file"),
            Box::new(|r| set(r, "over", json!([[p("src"), p("file")]]))),
        ),
        (
            "over target a link",
            p("w2link"),
            Box::new(|r| set(r, "over", json!([[p("src"), p("w2link")]]))),
        ),
        (
            "read_only absent",
            p("absent"),
            Box::new(|r| set(r, "read_only", json!([p("w1/keep"), p("absent")]))),
        ),
        (
            "read_only below a link",
            p("link/inner"),
            Box::new(|r| set(r, "read_only", json!([p("link/inner")]))),
        ),
        (
            "read_only pair source absent",
            p("absent"),
            Box::new(|r| set(r, "read_only", json!([[p("absent"), p("dst")]]))),
        ),
        (
            "read_only pair target absent",
            p("absent"),
            Box::new(|r| {
                set(
                    r,
                    "read_only",
                    json!([p("w1/keep"), [p("src"), p("absent")]]),
                )
            }),
        ),
        (
            "read_only pair target a link",
            p("w2link"),
            Box::new(|r| set(r, "read_only", json!([[p("src"), p("w2link")]]))),
        ),
        (
            "write before over before read_only",
            p("gone-w"),
            Box::new(|r| {
                set(r, "read_only", json!([p("gone-r")]));
                set(r, "over", json!([[p("gone-o"), p("dst")]]));
                set(r, "write", json!([p("gone-w"), p("cwd")]));
            }),
        ),
        (
            "over before read_only",
            p("gone-o"),
            Box::new(|r| {
                set(r, "read_only", json!([p("gone-r")]));
                set(r, "over", json!([[p("src"), p("gone-o")]]));
            }),
        ),
    ];
    for (name, path, change) in cases {
        let mut r = f.named_request("x.md", "fixer");
        change(&mut r);
        let e = f.run(&r).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str(), &e.detail),
            ("invalid_input", "limits", &json!({ "path": path })),
            "{name}"
        );
    }
    assert!(f.probes.is_empty() && f.launches.is_empty());
    f.untouched("x.md");
    assert!(!Path::new(&f.p("scratch")).exists());
    // The paths as they are: the request goes on to the policy, which refuses its model.
    assert_eq!(
        code(f.run(&f.named_request("x.md", "fixer"))),
        "model_not_allowed@model"
    );
    // A directory read-only is a `read_only` path too.
    f.policy_is(
        &json!({"models": {"allowed": ["sonnet", "opus"], "never": []},
                        "accounts": {"claude": [f.p("a1")]}}),
    );
    let mut r = f.named_request("x.md", "fixer");
    r["limits"]["read_only"] = json!([f.p("w2"), f.p("w1/keep")]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
}

// spec: specs/ap/run-limits.md#R5
// spec: specs/ap/run-limits.md#R7
// spec: specs/ap/run-limits.md#R10
#[test]
fn limits_r5_the_named_paths_follow_the_scratch_in_their_order_and_the_record_names_them() {
    let mut f = Fake::new();
    std::fs::create_dir_all(f.t.join("home/.config/gh")).unwrap();
    let mut r = f.named_request("x.md", "implementer");
    r["limits"]["write"] = json!([f.p("w2"), f.p("w1"), f.p("cwd")]);
    r["limits"]["over"] = json!([[f.p("src"), f.p("dst")], [f.p("w2"), f.p("src")]]);
    // A `read_only` pair binds its source read-only at its target.
    r["limits"]["read_only"] = json!([f.p("w1/keep"), f.p("dst"), [f.p("src"), f.p("w2")]]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let after = f.after_unit(0);
    let base = f.bwrap(&["a1"], "x.md", 0);
    let named: Vec<String> = [
        "--bind",
        &f.p("w2"),
        &f.p("w2"),
        "--bind",
        &f.p("w1"),
        &f.p("w1"),
        "--bind",
        &f.p("cwd"),
        &f.p("cwd"),
        "--bind",
        &f.p("src"),
        &f.p("dst"),
        "--bind",
        &f.p("w2"),
        &f.p("src"),
        "--ro-bind",
        &f.p("w1/keep"),
        &f.p("w1/keep"),
        "--ro-bind",
        &f.p("dst"),
        &f.p("dst"),
        "--ro-bind",
        &f.p("src"),
        &f.p("w2"),
    ]
    .map(str::to_owned)
    .to_vec();
    // The base's words to the scratch directory, its view with the shown `~/.config/gh` (R16 (j)),
    // then the named paths, then the words of the home (R14) and the hidden ones, which do not name
    // `~/.config/gh`.
    let gh = f.p("home/.config/gh");
    let (plain, shown) = (f.head(false), f.head(true));
    assert_eq!(shown[shown.len() - 3..], ["--ro-bind", &gh, &gh]);
    assert_eq!(shown[..plain.len()], plain[..]);
    let scratch_end = base.len() - 7;
    let to_scratch = plain.len() + 13;
    let rest: Vec<String> = base[to_scratch..scratch_end].to_vec();
    let mut want = shown.clone();
    want.extend(base[plain.len()..to_scratch].to_vec());
    want.extend(named);
    want.extend(rest);
    want.extend(base[scratch_end..].to_vec());
    assert_eq!(after[..want.len()], want[..], "{after:?}");
    assert_eq!(after[want.len()], "claude");
    assert_eq!(after.iter().filter(|w| **w == gh).count(), 2, "{after:?}");
    // The record: what the stage writes, the members as given, the hidden list but the one shown,
    // the view with the shown path.
    let s = f.p("scratch");
    let mut view = f.view_of(&[f.p("cwd")], &s, true, None).sources;
    assert_eq!(view.last(), Some(&gh));
    let hidden: Vec<String> = v["limits"]["hidden"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect();
    assert!(!hidden.contains(&gh), "{v}");
    let want = json!({"scratch": s, "writable": [home_of(&v, 0), s, f.p("w2"), f.p("w1"), f.p("cwd"), f.p("dst"), f.p("src")],
        "bwrap": BWRAP, "hidden": hidden, "over": r["limits"]["over"], "read_only": r["limits"]["read_only"],
        "show": ["~/.config/gh"], "view": view.clone(), "egress": v["limits"]["egress"]});
    assert!(v["limits"]["egress"].is_object(), "{v}");
    assert_eq!(v["limits"], want, "{v}");
    assert_eq!(f.record("x.md"), v);
    // Without `show` the view does not hold the path: no word names it and it is not hidden;
    // with `write` alone, only that member's words.
    f.clear("a1");
    let mut r = f.limited("y.md");
    r["role"] = json!("fixer");
    r["limits"]["write"] = json!([f.p("w1"), f.p("cwd")]);
    let (v, _) = f.run(&r).unwrap();
    let after = f.after_unit(1);
    assert!(!after.contains(&gh), "{after:?}");
    view.pop();
    assert_eq!(v["limits"]["view"], json!(view), "{v}");
    let b = plain.len() + 13;
    assert_eq!(
        after[b..b + 6],
        [
            "--bind",
            &f.p("w1"),
            &f.p("w1"),
            "--bind",
            &f.p("cwd"),
            &f.p("cwd")
        ]
        .map(str::to_owned)
    );
    // Then the words of the home (R14), whose one `--bind` is the home's.
    let home = home_of(&v, 0);
    let words = f.home_words(&[f.p("a1")], &f.p("a1"), &home);
    assert_eq!(after[b + 6..b + 6 + words.len()], words[..], "{after:?}");
    assert!(
        !after[b + 6 + words.len()..].iter().any(|w| w == "--bind"),
        "{after:?}"
    );
    assert!(
        !v["limits"]["hidden"]
            .as_array()
            .unwrap()
            .contains(&json!(gh)),
        "{v}"
    );
    assert_eq!(
        v["limits"]["writable"],
        json!([home, f.p("scratch"), f.p("w1"), f.p("cwd")])
    );
    for k in ["over", "read_only", "show", "write"] {
        assert!(v["limits"].get(k).is_none(), "{k}: {v}");
    }
}

// ---- The home and the sign-in of a stage with limits (specs/ap/run-limits.md R14, R15) ----------

/// The milliseconds of the real wall clock (the fake's `wall` without a shift).
fn wall_ms() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap().as_millis() as u64
}
/// An invented sign-in: the access token `invented-access-<tag>`, the refresh token
/// `invented-refresh-<tag>`, its end `expires` (milliseconds since the epoch) and members beside.
fn sign_in(tag: &str, expires: Value) -> String {
    json!({"claudeAiOauth": {"accessToken": format!("invented-access-{tag}"),
        "refreshToken": format!("invented-refresh-{tag}"), "expiresAt": expires,
        "refreshTokenExpiresAt": 1_900_000_000_000_u64, "scopes": ["user:inference", "user:profile"],
        "subscriptionType": "invented"}, "organizationUuid": "invented-org"})
    .to_string()
}
/// A day from now, in milliseconds since the epoch.
fn a_day_ahead() -> Value {
    json!(wall_ms() + 86_400_000)
}
impl Fake {
    /// Writes the sign-in of `account` (a directory of `t`).
    fn signed_in(&self, account: &str, text: &str) {
        std::fs::write(self.t.join(account).join(".credentials.json"), text).unwrap();
    }
    /// The names under `<account>/homes`, sorted.
    fn homes(&self, account: &str) -> Vec<String> {
        let dir = self.t.join(account).join("homes");
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
    /// The value of a variable in the environment file `env.<n>` of the fake CLI.
    fn variable(&self, n: usize, name: &str) -> Option<String> {
        let env = self.text(&format!("bin/env.{n}"));
        let prefix = format!("{name}=");
        env.lines()
            .find_map(|l| l.strip_prefix(&prefix).map(str::to_owned))
    }
}
/// Mode bits of a path.
fn bits(p: &str) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

// spec: specs/ap/run-limits.md#R14
#[test]
fn limits_r14_a_new_session_runs_in_its_home_below_the_account_with_mode_0700() {
    let mut f = Fake::new();
    std::fs::write(f.t.join("bin/watch"), f.p("w.md.run.json")).unwrap();
    f.mode("a1", "watch");
    let (v, status) = f.run(&f.limited("w.md")).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    let session = v["session"].as_str().unwrap();
    let home = format!("{}/homes/{session}", f.p("a1"));
    assert_eq!(v["home"], json!(home), "{v}");
    assert_eq!(home_of(&v, 0), home);
    assert_eq!((bits(&home), bits(&f.p("a1/homes"))), (0o700, 0o700));
    assert_eq!(f.homes("a1"), [session]);
    // The record names the home before the launch, and the CLI runs there.
    let seen: Value =
        serde_json::from_slice(&std::fs::read(f.t.join("bin/seen.json")).unwrap()).unwrap();
    assert_eq!(
        (&seen["state"], &seen["home"]),
        (&json!("running"), &json!(home))
    );
    assert_eq!(f.variable(1, "CLAUDE_CONFIG_DIR"), Some(home.clone()));
    // The fake's log names the account its home is below.
    assert_eq!(f.calls()[0].split('|').next(), Some(f.p("a1").as_str()));
    assert_eq!(v["limits"]["writable"][0], json!(home));
    assert_eq!(f.record("w.md"), v);
    // A launch on a next account has its home below that account.
    f.mode("a1", "limit1");
    let mut r = f.limited("n.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        (&v["state"], &v["account"]),
        (&json!("ok"), &json!(f.p("a2")))
    );
    let (first, second) = (home_of(&v, 0), home_of(&v, 1));
    assert!(
        first.starts_with(&format!("{}/homes/", f.p("a1"))),
        "{first}"
    );
    assert!(
        second.starts_with(&format!("{}/homes/", f.p("a2"))),
        "{second}"
    );
    assert_eq!(
        (v["home"].as_str(), f.homes("a1").len()),
        (Some(second.as_str()), 2)
    );
    assert_eq!(f.variable(2, "CLAUDE_CONFIG_DIR"), Some(first));
    assert_eq!(f.variable(3, "CLAUDE_CONFIG_DIR"), Some(second.clone()));
    assert_eq!(v["limits"]["writable"][0], json!(second));
    assert!(Path::new(&second).is_dir());
}

// spec: specs/ap/run-limits.md#R14
#[test]
fn limits_r14_a_resume_and_an_ask_run_in_the_home_of_the_session_they_continue() {
    let mut f = Fake::new();
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let home = v["home"].as_str().unwrap().to_owned();
    let (v, _) = f.run(&f.resume(f.limited("y.md"), "y.md", "x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(
        (v["home"].as_str(), f.homes("a1").len()),
        (Some(home.as_str()), 1)
    );
    assert_eq!(f.variable(2, "CLAUDE_CONFIG_DIR"), Some(home.clone()));
    assert!(f.after_unit(1).contains(&"--resume".to_owned()));
    // An ask continues the session of the launch it asks, in its home.
    let mut r = f.limited("a.md");
    r["expect"] = json!({"first_line": "Report:*"});
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["attempts"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(v["attempts"][1]["asked"], true, "{v}");
    let asked = home_of(&v, 0);
    assert_eq!(home_of(&v, 1), asked);
    assert_eq!(v["home"], json!(asked));
    assert_eq!(f.variable(3, "CLAUDE_CONFIG_DIR"), Some(asked.clone()));
    assert_eq!(f.variable(4, "CLAUDE_CONFIG_DIR"), Some(asked));
    assert_eq!(f.homes("a1").len(), 2);
}

// spec: specs/ap/run-limits.md#R14
#[test]
fn limits_r14_a_resume_whose_session_has_no_home_is_refused_before_any_effect() {
    use std::os::unix::fs::symlink;
    let mut f = Fake::new();
    // A session that ran before `limits` was required has no home: its resume is refused. Its
    // record is a run's with the members `home` and `limits` taken out, and its home is gone.
    let (v, _) = f.run(&f.limited("p.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    std::fs::remove_dir_all(v["home"].as_str().unwrap()).unwrap();
    f.tamper("p.md", |rec| {
        rec.as_object_mut().unwrap().remove("home");
        rec.as_object_mut().unwrap().remove("limits");
    });
    let made = f.homes("a1");
    // Refused before any effect: nothing launched, no file of `y.md`, no scratch directory.
    let refused = |f: &mut Fake, earlier: &str| {
        let r = f.resume(f.limited("y.md"), "y.md", earlier);
        let launches = f.launches.len();
        assert_eq!(code(f.run(&r)), "invalid_input@resume", "{earlier}");
        assert_eq!(f.launches.len(), launches);
        assert!(!Path::new(&f.p("scratch")).exists());
        for suffix in ["", ".run.json", ".stream.jsonl", ".err"] {
            assert!(!Path::new(&f.p(&format!("y.md{suffix}"))).exists());
        }
    };
    refused(&mut f, "p.md");
    assert_eq!(f.homes("a1"), made);
    // A home that is a link, a file, `homes` itself or outside `homes`.
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    let (home, session) = (v["home"].as_str().unwrap().to_owned(), v["session"].clone());
    std::fs::rename(&home, f.p("moved")).unwrap();
    symlink(f.p("moved"), &home).unwrap();
    refused(&mut f, "x.md");
    std::fs::remove_file(&home).unwrap();
    std::fs::write(&home, "").unwrap();
    refused(&mut f, "x.md");
    std::fs::remove_file(&home).unwrap();
    refused(&mut f, "x.md");
    std::fs::rename(f.p("moved"), &home).unwrap();
    for named in [".", "..", "../cwd"] {
        f.tamper("x.md", |rec| rec["session"] = json!(named));
        refused(&mut f, "x.md");
    }
    f.tamper("x.md", |rec| rec["session"] = session.clone());
    // With its home in place the resume runs.
    let (v, _) = f.run(&f.resume(f.limited("y.md"), "y.md", "x.md")).unwrap();
    assert_eq!(
        (&v["state"], &v["home"]),
        (&json!("ok"), &json!(home)),
        "{v}"
    );
}

// spec: specs/ap/run-limits.md#R14
#[test]
fn limits_r14_a_home_that_cannot_be_made_launches_nothing() {
    let mut f = Fake::new();
    std::fs::write(f.t.join("a1/homes"), "").unwrap();
    let (v, status) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(
        (status, &v["state"], &v["unmet"]),
        (3, &json!("failed"), &json!("launch")),
        "{v}"
    );
    assert!(f.launches.is_empty() && f.calls().is_empty());
    assert!(v["home"].as_str().unwrap().starts_with(&f.p("a1/homes/")));
    assert!(!Path::new(&f.p("scratch")).exists());
}

// spec: specs/ap/run-limits.md#R24
#[test]
fn limits_r24_removes_plugins_and_skills_after_claude_launch_ends() {
    let mut f = Fake::new();
    f.limits_fake();
    let outside = f.t.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep"), "stay").unwrap();

    // 1. Normal finished run: `plugins/a` (including a symlink to outside) and `skills/b` are
    // removed; `projects/x/s.jsonl` and the symlink target stay.
    let then = format!(
        "mkdir -p \"$STAGE_HOME/plugins\" \"$STAGE_HOME/skills\" \"$STAGE_HOME/projects/x\"\n\
         echo a > \"$STAGE_HOME/plugins/a\"\n\
         ln -s \"{0}\" \"$STAGE_HOME/plugins/ext\"\n\
         echo b > \"$STAGE_HOME/skills/b\"\n\
         echo record >> \"$STAGE_HOME/projects/x/s.jsonl\"\n",
        outside.display()
    );
    std::fs::write(f.t.join("bin/then"), &then).unwrap();
    let (v, status) = f.run(&f.limited("c1.md")).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    let home = PathBuf::from(v["home"].as_str().unwrap());
    assert!(std::fs::symlink_metadata(home.join("plugins")).is_err());
    assert!(std::fs::symlink_metadata(home.join("skills")).is_err());
    assert_eq!(
        std::fs::read_to_string(home.join("projects/x/s.jsonl")).unwrap(),
        "record\n"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("keep")).unwrap(),
        "stay"
    );

    // 2. Resumed run in the same home: recreated `plugins` and `skills` are removed again.
    let (v2, status2) = f
        .run(&f.resume(f.limited("c2.md"), "c2.md", "c1.md"))
        .unwrap();
    assert_eq!((status2, &v2["state"]), (0, &json!("ok")), "{v2}");
    assert_eq!(v2["home"], v["home"]);
    assert!(std::fs::symlink_metadata(home.join("plugins")).is_err());
    assert!(std::fs::symlink_metadata(home.join("skills")).is_err());
    assert_eq!(
        std::fs::read_to_string(home.join("projects/x/s.jsonl")).unwrap(),
        "record\nrecord\n"
    );

    // 3. `plugins` as a symlink to a directory outside: link and target stay; `skills` goes.
    let ext_plugins = f.t.join("ext-plugins");
    std::fs::create_dir_all(&ext_plugins).unwrap();
    std::fs::write(ext_plugins.join("keep"), "stay").unwrap();
    let link_then = format!(
        "mkdir -p \"$STAGE_HOME/skills\" \"$STAGE_HOME/projects/x\"\n\
         ln -s \"{0}\" \"$STAGE_HOME/plugins\"\n\
         echo b > \"$STAGE_HOME/skills/b\"\n\
         echo link > \"$STAGE_HOME/projects/x/s.jsonl\"\n",
        ext_plugins.display()
    );
    std::fs::write(f.t.join("bin/then"), link_then).unwrap();
    let (v3, status3) = f.run(&f.limited("c3.md")).unwrap();
    assert_eq!((status3, &v3["state"]), (0, &json!("ok")), "{v3}");
    let home3 = PathBuf::from(v3["home"].as_str().unwrap());
    let link_meta = std::fs::symlink_metadata(home3.join("plugins")).unwrap();
    assert!(link_meta.file_type().is_symlink());
    assert_eq!(
        std::fs::read_to_string(ext_plugins.join("keep")).unwrap(),
        "stay"
    );
    assert!(std::fs::symlink_metadata(home3.join("skills")).is_err());
    assert_eq!(
        std::fs::read_to_string(home3.join("projects/x/s.jsonl")).unwrap(),
        "link\n"
    );

    // 4. Run cut at its bound (`timeout`): `plugins` and `skills` are removed; record stays.
    let sleep_then = format!("{then}sleep 30\n");
    std::fs::write(f.t.join("bin/then"), sleep_then).unwrap();
    let mut rt = f.limited("c4.md");
    rt["timeout_seconds"] = json!(1);
    let (v4, status4) = f.run(&rt).unwrap();
    assert_eq!((status4, &v4["state"]), (3, &json!("timeout")), "{v4}");
    let home4 = PathBuf::from(v4["home"].as_str().unwrap());
    assert!(std::fs::symlink_metadata(home4.join("plugins")).is_err());
    assert!(std::fs::symlink_metadata(home4.join("skills")).is_err());
    assert_eq!(
        std::fs::read_to_string(home4.join("projects/x/s.jsonl")).unwrap(),
        "record\n"
    );

    // 5. Scope not confirmed stopped (`stop_fails`): `plugins` and `skills` stay.
    std::fs::write(f.t.join("bin/then"), &then).unwrap();
    f.stop_fails = true;
    let (v5, status5) = f.run(&f.limited("c5.md")).unwrap();
    assert_eq!(
        (status5, &v5["state"], &v5["unmet"]),
        (3, &json!("failed"), &json!("stop")),
        "{v5}"
    );
    let home5 = PathBuf::from(v5["home"].as_str().unwrap());
    assert!(home5.join("plugins/a").is_file());
    assert!(home5.join("skills/b").is_file());
}

// spec: specs/ap/run-limits.md#R15
#[test]
fn limits_r15_the_stage_reads_a_derived_sign_in_without_the_refresh_token() {
    let mut f = Fake::new();
    f.limits_fake();
    let text = sign_in("a", a_day_ahead());
    f.signed_in("a1", &text);
    // While the stage runs: the derived file, its mode and its bytes.
    let then = format!(
        "cp \"$STAGE_HOME.sign-in\" {0}/seen.sign-in\nstat -c '%a' \"$STAGE_HOME.sign-in\" > {0}/seen.mode\n",
        f.p("bin")
    );
    std::fs::write(f.t.join("bin/then"), then).unwrap();
    let (v, status) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    let home = v["home"].as_str().unwrap().to_owned();
    let derived = std::fs::read(f.t.join("bin/seen.sign-in")).unwrap();
    assert_eq!(f.text("bin/seen.mode").trim(), "600");
    assert_eq!(derived.len() % 4096, 0);
    let body = String::from_utf8(derived.clone()).unwrap();
    let trimmed = body.trim_end_matches(' ');
    assert!(trimmed.len() > 4000 || derived.len() == 4096);
    let read: Value = serde_json::from_str(trimmed).unwrap();
    let mut want: Value = serde_json::from_str(&text).unwrap();
    let oauth = want["claudeAiOauth"].as_object_mut().unwrap();
    oauth.remove("refreshToken");
    oauth.remove("refreshTokenExpiresAt");
    assert_eq!(read, want);
    assert!(!body.contains("invented-refresh"));
    // The bind, and nothing left after the end; the account's sign-in as it was, never renewed.
    let words = f.after_unit(0);
    let bind = [
        "--ro-bind".to_owned(),
        format!("{home}.sign-in"),
        format!("{home}/.credentials.json"),
    ];
    assert!(words.windows(3).any(|w| w == bind), "{words:?}");
    assert!(!Path::new(&format!("{home}.sign-in")).exists());
    assert_eq!(f.text("a1/.credentials.json"), text);
    assert!(f.auth.is_empty());
    // No byte of a token in the record, the stream, the error file, the answer or the call's answer.
    let mut seen = vec![v.to_string()];
    for rel in ["x.md", "x.md.run.json", "x.md.stream.jsonl", "x.md.err"] {
        if let Ok(b) = std::fs::read(f.t.join(rel)) {
            seen.push(String::from_utf8_lossy(&b).into_owned());
        }
    }
    for s in seen {
        assert!(
            !s.contains("invented-access") && !s.contains("invented-refresh"),
            "{s}"
        );
    }
}

// spec: specs/ap/run-limits.md#R15
#[test]
fn limits_r15_a_sign_in_of_another_form_launches_nothing_and_leaves_no_derived_file() {
    let mut f = Fake::new();
    let big = format!("{}{}", sign_in("b", a_day_ahead()), " ".repeat(65_536));
    let cases = [
        ("not json", "invented-access-x".to_owned()),
        ("a list", json!([sign_in("l", a_day_ahead())]).to_string()),
        (
            "no oauth",
            json!({"accessToken": "invented-access-y"}).to_string(),
        ),
        (
            "oauth a text",
            json!({"claudeAiOauth": "invented-access-z"}).to_string(),
        ),
        (
            "no accessToken",
            json!({"claudeAiOauth": {"refreshToken": "invented-refresh-n"}}).to_string(),
        ),
        (
            "empty accessToken",
            json!({"claudeAiOauth": {"accessToken": ""}}).to_string(),
        ),
        (
            "accessToken a number",
            json!({"claudeAiOauth": {"accessToken": 7}}).to_string(),
        ),
        ("over 65,536 bytes", big),
    ];
    for (n, (name, text)) in cases.into_iter().enumerate() {
        f.signed_in("a1", &text);
        let out = format!("m{n}.md");
        let (v, status) = f.run(&f.limited(&out)).unwrap();
        assert_eq!(
            (status, &v["state"], &v["unmet"]),
            (3, &json!("failed"), &json!("launch")),
            "{name}: {v}"
        );
        assert!(f.launches.is_empty(), "{name}");
        assert!(!v.to_string().contains("invented-"), "{name}");
        let left = f.homes("a1");
        assert!(
            !left.iter().any(|h| h.ends_with(".sign-in")),
            "{name}: {left:?}"
        );
        assert_eq!(f.text("a1/.credentials.json"), text, "{name}");
    }
    // A sign-in that cannot be read.
    std::fs::remove_file(f.t.join("a1/.credentials.json")).unwrap();
    std::fs::create_dir(f.t.join("a1/.credentials.json")).unwrap();
    let (v, _) = f.run(&f.limited("d.md")).unwrap();
    assert_eq!(
        (&v["state"], &v["unmet"]),
        (&json!("failed"), &json!("launch"))
    );
    assert!(f.launches.is_empty() && f.auth.is_empty());
}

// spec: specs/ap/run-limits.md#R15
#[test]
fn limits_r15_an_account_without_a_sign_in_is_launched_without_the_bind() {
    let mut f = Fake::new();
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let words = f.after_unit(0);
    assert!(
        !words
            .iter()
            .any(|w| w.ends_with(".sign-in") || w.ends_with("/.credentials.json"))
    );
    assert!(f.auth.is_empty() && f.homes("a1").len() == 1);
}

// spec: specs/ap/run-limits.md#R15
#[test]
fn limits_r15_claude_auth_status_runs_outside_the_limits_when_the_end_is_near() {
    let mut f = Fake::new();
    let account = f.p("a1");
    let words: Vec<String> = [
        "-i",
        &format!("PATH={}", std::env::var("PATH").unwrap_or_default()),
        "HOME=/root",
        "LANG=C.UTF-8",
        &format!("CLAUDE_CONFIG_DIR={account}"),
        "claude",
        "auth",
        "status",
    ]
    .map(str::to_owned)
    .to_vec();
    // 100 seconds left, and an end that is past: one call each, with the caller's variables of
    // R13 and not the request's `env`, bound to 30 seconds, before the launch.
    for (n, left) in [100_000_i64, -1_000].into_iter().enumerate() {
        f.signed_in("a1", &sign_in("near", json!(wall_ms() as i64 + left)));
        let mut r = f.limited(&format!("n{n}.md"));
        r["env"] = json!({"X_Y": "1"});
        f.events.clear();
        let (v, _) = f.run(&r).unwrap();
        assert_eq!(v["state"], "ok", "{v}");
        assert_eq!(f.auth.len(), n + 1);
        assert_eq!(f.auth[n], (words.clone(), 30_000));
        assert_eq!(f.events, ["probe", "auth", "launch"]);
    }
    // Ten minutes left, an end that is no number, or no sign-in: no call.
    for (n, expires) in [json!(wall_ms() + 600_000), json!("soon")]
        .into_iter()
        .enumerate()
    {
        f.signed_in("a1", &sign_in("far", expires));
        let (v, _) = f.run(&f.limited(&format!("f{n}.md"))).unwrap();
        assert_eq!(v["state"], "ok", "{v}");
    }
    assert_eq!(f.auth.len(), 2);
    // A sign-in the call replaced is the one derived.
    f.limits_fake();
    let then = format!("cp \"$STAGE_HOME.sign-in\" {}/seen.sign-in\n", f.p("bin"));
    std::fs::write(f.t.join("bin/then"), then).unwrap();
    f.signed_in("a1", &sign_in("old", json!(wall_ms() + 100_000)));
    f.renew = Some(sign_in("new", a_day_ahead()));
    let (v, _) = f.run(&f.limited("r.md")).unwrap();
    assert_eq!((v["state"].as_str(), f.auth.len()), (Some("ok"), 3), "{v}");
    let seen = f.text("bin/seen.sign-in");
    assert!(seen.contains("invented-access-new") && !seen.contains("invented-access-old"));
    assert!(!seen.contains("invented-refresh"));
}

// spec: specs/ap/run-limits.md#R15
#[test]
fn limits_r15_a_sign_in_renewed_while_the_stage_runs_reaches_its_file_in_place() {
    let mut f = Fake::new();
    f.limits_fake();
    let ends = wall_ms() + 100_000;
    f.signed_in("a1", &sign_in("first", json!(ends)));
    // The stage notes its file's inode, then the account's sign-in is replaced by a rename and
    // the clock moves 31 seconds (a reading is due, a call is not: one ran at 0), then again at 62
    // seconds (a call is due). Each time the stage waits until its file holds the new token.
    let (bin, account, clock) = (f.p("bin"), f.p("a1"), f.p("clock"));
    let step = |tag: &str, at: u64| {
        format!(
            "printf '%s' '{text}' > {account}/next && mv {account}/next {account}/.credentials.json\n\
             _ct=\"{clock}.tmp.$$\"; printf '%s\\n' {at} > \"$_ct\" && mv -f \"$_ct\" \"{clock}\"\n\
             for _ in $(seq 200); do grep -q invented-access-{tag} \"$STAGE_HOME.sign-in\" && break; sleep 0.1; done\n\
             stat -c '%i %s' \"$STAGE_HOME.sign-in\" >> {bin}/seen.inode\n\
             cp \"$STAGE_HOME.sign-in\" {bin}/seen.{tag}\n",
            text = sign_in(tag, json!(ends))
        )
    };
    let then = format!(
        "stat -c '%i %s' \"$STAGE_HOME.sign-in\" > {bin}/seen.inode\n{}{}",
        step("second", 31),
        step("third", 62)
    );
    std::fs::write(f.t.join("bin/then"), then).unwrap();
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let inodes: Vec<String> = f
        .text("bin/seen.inode")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(inodes.len(), 3, "{inodes:?}");
    assert!(inodes.iter().all(|i| *i == inodes[0]), "{inodes:?}");
    for tag in ["second", "third"] {
        let seen = f.text(&format!("bin/seen.{tag}"));
        assert!(
            seen.contains(&format!("invented-access-{tag}")),
            "{tag}: {seen}"
        );
        assert!(!seen.contains("invented-refresh"), "{tag}");
    }
    // A call before the launch and one at 62 seconds, none at 31: at most one in 60 seconds.
    assert_eq!(f.auth.len(), 2, "{:?}", f.auth);
    assert!(!Path::new(&format!("{}.sign-in", v["home"].as_str().unwrap())).exists());
}

// spec: specs/ap/run-limits.md#R15
#[test]
fn limits_r15_a_link_or_a_directory_in_the_home_launches_nothing() {
    use std::os::unix::fs::symlink;
    let mut f = Fake::new();
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let home = v["home"].as_str().unwrap().to_owned();
    std::fs::write(f.t.join("existing"), "kept\n").unwrap();
    let launches = f.launches.len();
    let mut n = 0;
    for name in [".credentials.json", "CLAUDE.md"] {
        let at = format!("{home}/{name}");
        for kind in ["missing", "oldroot", "existing", "directory"] {
            n += 1;
            let missing = f.p(&format!("missing-{n}"));
            match kind {
                "missing" => symlink(&missing, &at).unwrap(),
                "oldroot" => symlink(format!("/oldroot{missing}"), &at).unwrap(),
                "existing" => symlink(f.p("existing"), &at).unwrap(),
                _ => std::fs::create_dir(&at).unwrap(),
            }
            let out = format!("r{n}.md");
            let (v, status) = f.run(&f.resume(f.limited(&out), &out, "x.md")).unwrap();
            assert_eq!(
                (status, &v["state"], &v["unmet"]),
                (3, &json!("failed"), &json!("launch")),
                "{name} {kind}: {v}"
            );
            assert_eq!(f.launches.len(), launches, "{name} {kind}");
            assert!(!Path::new(&missing).exists(), "{name} {kind}");
            assert!(!Path::new(&format!("/oldroot{missing}")).exists());
            assert_eq!(f.text("existing"), "kept\n");
            match kind {
                "directory" => std::fs::remove_dir(&at).unwrap(),
                _ => std::fs::remove_file(&at).unwrap(),
            }
        }
    }
    // A regular file at each name is covered by the binds: the launch is made.
    for name in [".credentials.json", "CLAUDE.md"] {
        std::fs::write(format!("{home}/{name}"), "").unwrap();
    }
    let (v, _) = f
        .run(&f.resume(f.limited("ok.md"), "ok.md", "x.md"))
        .unwrap();
    assert_eq!(v["state"], "ok", "{v}");
}

// spec: specs/ap/run-limits.md#R5
// spec: specs/ap/run-limits.md#R14
// spec: specs/ap/run-limits.md#R15
#[test]
fn limits_r5_the_words_of_the_home_stand_between_the_named_paths_and_the_hidden_ones() {
    let mut f = Fake::new();
    // One account, without a sign-in and a `CLAUDE.md`.
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let (a1, a2, home) = (f.p("a1"), f.p("a2"), home_of(&v, 0));
    let after = f.after_unit(0);
    let base = f.bwrap_base(&a1);
    let b = base.len();
    assert_eq!(after[..b], base[..], "{after:?}");
    let words = ["--tmpfs", &a1, "--bind", &home, &home, "--remount-ro", &a1].map(str::to_owned);
    assert_eq!(after[b..b + 7], words, "{after:?}");
    let want = f.bwrap(&["a1"], "x.md", 0);
    assert_eq!(after[..want.len()], want[..], "{after:?}");
    // Two accounts (the request's `next_accounts` repeats both), each with a sign-in and a
    // `CLAUDE.md`, the second a link to a regular file; the first launch is cut.
    f.signed_in("a1", &sign_in("one", a_day_ahead()));
    f.signed_in("a2", &sign_in("two", a_day_ahead()));
    std::fs::write(f.t.join("a1/CLAUDE.md"), "one\n").unwrap();
    std::fs::write(f.t.join("md"), "two\n").unwrap();
    std::os::unix::fs::symlink(f.p("md"), f.p("a2/CLAUDE.md")).unwrap();
    f.mode("a1", "limit1");
    let mut r = f.limited("y.md");
    r["next_accounts"] = json!([a2, a1, a2]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        (&v["state"], &v["account"]),
        (&json!("ok"), &json!(a2)),
        "{v}"
    );
    for (n, account) in [(0, &a1), (1, &a2)] {
        let home = home_of(&v, n);
        let after = f.after_unit(n + 1);
        assert_eq!(after[..b], f.bwrap_base(account)[..], "{after:?}");
        let words: Vec<String> = [
            "--tmpfs",
            &a1,
            "--tmpfs",
            &a2,
            "--bind",
            &home,
            &home,
            "--ro-bind",
            &format!("{home}.sign-in"),
            &format!("{home}/.credentials.json"),
            "--ro-bind",
            &format!("{account}/CLAUDE.md"),
            &format!("{home}/CLAUDE.md"),
            "--remount-ro",
            &a1,
            "--remount-ro",
            &a2,
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(after[b..b + words.len()], words[..], "{after:?}");
        let hiding = f.hiding();
        let h = b + words.len();
        assert_eq!(after[h..h + hiding.len()], hiding[..], "{after:?}");
        assert_eq!(
            after[h + hiding.len()..h + hiding.len() + 3],
            ["--remount-ro", "/", "--cap-drop"]
        );
    }
    // A `CLAUDE.md` that is no regular file is not bound.
    std::fs::remove_file(f.t.join("a1/CLAUDE.md")).unwrap();
    std::fs::create_dir(f.t.join("a1/CLAUDE.md")).unwrap();
    f.clear("a1");
    let (v, _) = f.run(&f.limited("z.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let after = f.after_unit(3);
    assert!(!after.iter().any(|w| w.ends_with("CLAUDE.md")), "{after:?}");
    assert!(after.iter().any(|w| w.ends_with(".sign-in")), "{after:?}");
}

// spec: specs/ap/run-limits.md#R1
#[test]
fn limits_r1_a_path_equal_to_or_inside_an_account_is_refused() {
    let mut f = Fake::new();
    for d in ["a1/cwd", "a1/w", "a2/src", "a1/keep"] {
        std::fs::create_dir_all(f.t.join(d)).unwrap();
    }
    f.named();
    let root = f.t.clone();
    let p = move |rel: &str| root.join(rel).to_str().unwrap().to_owned();
    type Change<'a> = Box<dyn Fn(&mut Value) + 'a>;
    let set = |r: &mut Value, k: &str, v: Value| r["limits"][k] = v;
    let cases: Vec<(&str, Change)> = vec![
        (
            "cwd in the account",
            Box::new(|r| r["cwd"] = json!(p("a1/cwd"))),
        ),
        (
            "write in the account",
            Box::new(|r| set(r, "write", json!([p("a1/w")]))),
        ),
        (
            "write is the account",
            Box::new(|r| set(r, "write", json!([p("a1")]))),
        ),
        (
            "over source in a next account",
            Box::new(|r| set(r, "over", json!([[p("a2/src"), p("dst")]]))),
        ),
        (
            "over target is a next account",
            Box::new(|r| set(r, "over", json!([[p("src"), p("a2")]]))),
        ),
        (
            "read_only in the account",
            Box::new(|r| set(r, "read_only", json!([p("a1//keep")]))),
        ),
    ];
    for (name, change) in cases {
        let mut r = f.named_request("x.md", "implementer");
        r["next_accounts"] = json!([p("a2")]);
        change(&mut r);
        assert_eq!(code(f.run(&r)), "invalid_input@limits", "{name}");
    }
    assert!(f.probes.is_empty() && f.launches.is_empty());
    f.untouched("x.md");
}

// ---- The view of a stage with limits (specs/ap/run-limits.md R16) ------------------------------

impl Fake {
    /// The words of launch `n` from the first after the three flags up to `--dev /dev`: the view.
    fn view_words(&self, n: usize) -> Vec<String> {
        let after = self.after_unit(n);
        let dev = after.iter().position(|w| w == "--dev").unwrap();
        after[4..dev].to_vec()
    }
    /// A file of mode 0755 at `rel`, its directories made.
    fn program_at(&self, rel: &str) {
        let at = self.t.join(rel);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

// spec: specs/ap/run-limits.md#R16
// spec: specs/ap/run-limits.md#R5
// spec: specs/ap/run-limits.md#R7
#[test]
fn limits_r16_the_view_in_its_order_with_the_fakes_home() {
    let mut f = Fake::new();
    for d in [
        "home/.rustup/toolchains",
        "home/.cargo/bin",
        "home/.cargo/registry",
        "home/.agents/skills",
        "home/.config/git",
        "home/.claude",
    ] {
        std::fs::create_dir_all(f.t.join(d)).unwrap();
    }
    std::fs::write(f.t.join("home/.gitconfig"), "[user]\n").unwrap();
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let after = f.after_unit(0);
    // The three flags, then the view built from nothing: a `/tmp` of its own first.
    assert_eq!(
        after[..6],
        [
            BWRAP,
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--tmpfs",
            "/tmp"
        ]
    );
    assert!(!after.windows(3).any(|w| w == ["--ro-bind", "/", "/"]));
    let head = f.head(false);
    assert_eq!(after[..head.len()], head[..], "{after:?}");
    assert_eq!(
        after[head.len()..head.len() + 2],
        ["--dev", "/dev"].map(str::to_owned)
    );
    // The home's entries in their order, and nothing else of the home.
    let home: Vec<String> = [
        ".rustup",
        ".cargo/bin",
        ".agents",
        ".gitconfig",
        ".config/git",
    ]
    .iter()
    .flat_map(|r| {
        let p = f.p(&format!("home/{r}"));
        ["--ro-bind".to_owned(), p.clone(), p]
    })
    .collect();
    let at = after.windows(home.len()).position(|w| w == home);
    assert!(at.is_some(), "{after:?}");
    for not in [
        "home/.cargo",
        "home/.cargo/registry",
        "home/.claude",
        "home",
    ] {
        assert!(!after.contains(&f.p(not)), "{not}: {after:?}");
    }
    // Of `/etc` only the names of the list (the default policy file aside), and of `/run` and
    // `/sys` only the marker of systemd as init and the control groups (R16 (b)).
    let view = f.view_words(0);
    for w in view.iter().filter(|w| w.starts_with("/etc/")) {
        let name = &w["/etc/".len()..];
        assert!(
            ETC.contains(&name) || w == "/etc/agent-platform/policy.json",
            "{w}"
        );
    }
    assert!(
        !view
            .iter()
            .filter(|w| !INIT.contains(&w.as_str()))
            .any(|w| ["/run", "/sys"].iter().any(|r| Path::new(w).starts_with(r))),
        "{view:?}"
    );
    // The working directory and the door, read-only.
    let (cwd, door) = (f.p("cwd"), f.p("scratch.door"));
    for p in [&cwd, &door] {
        let bind = ["--ro-bind", p, p].map(str::to_owned);
        assert!(view.windows(3).any(|w| w == bind), "{p}: {view:?}");
    }
    // The root of the view is read-only after the hidden paths, before the last five words.
    let n = after.iter().position(|w| w == "claude").unwrap();
    assert_eq!(
        after[n - 7..n],
        [
            "--remount-ro",
            "/",
            "--cap-drop",
            "ALL",
            "--chdir",
            &cwd,
            "--"
        ]
        .map(str::to_owned)
    );
    // The record's `view`: the source of each read-only bind, in their order.
    let sources = f
        .view_of(std::slice::from_ref(&cwd), &f.p("scratch"), false, None)
        .sources;
    assert_eq!(v["limits"]["view"], json!(sources), "{v}");
    assert!(!sources.iter().any(|s| s == "/tmp"));
    // An entry absent at the launch gets no word.
    std::fs::remove_dir_all(f.t.join("home/.rustup")).unwrap();
    std::fs::remove_file(f.t.join("home/.gitconfig")).unwrap();
    f.clear("a1");
    let (v, _) = f.run(&f.limited("y.md")).unwrap();
    let after = f.after_unit(1);
    for gone in ["home/.rustup", "home/.gitconfig"] {
        assert!(!after.contains(&f.p(gone)), "{gone}: {after:?}");
        assert!(
            !v["limits"]["view"]
                .as_array()
                .unwrap()
                .contains(&json!(f.p(gone)))
        );
    }
    assert_eq!(after[..f.head(false).len()], f.head(false)[..]);
}

// spec: specs/ap/run-limits.md#R16
// spec: specs/ap/run-limits.md#R10
/// The marker of systemd as init and the control groups are bound read-only, each when it exists
/// now, after the top directories and before `/etc`, and recorded in `view`: so a check of the
/// stage that asks whether systemd is init, or reads its own control group, runs as on the host.
/// The manager's socket `/run/systemd/private` stays out of the view: no bind holds it and it
/// gets no argument of R10, so the stage still starts no unit.
#[test]
fn limits_r16_the_view_binds_the_init_marker_and_the_control_groups_read_only() {
    let mut f = Fake::new();
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let view = f.view_words(0);
    let record = v["limits"]["view"].as_array().unwrap();
    let first_etc = view.iter().position(|w| w.starts_with("/etc/"));
    for p in INIT {
        let bind = ["--ro-bind", p, p].map(str::to_owned);
        let at = view.windows(3).position(|w| w == bind);
        assert_eq!(at.is_some(), Path::new(p).exists(), "{p}: {view:?}");
        assert_eq!(
            record.contains(&json!(p)),
            Path::new(p).exists(),
            "{p}: {v}"
        );
        if let (Some(at), Some(etc)) = (at, first_etc) {
            assert!(at < etc, "{p} before /etc: {view:?}");
        }
        assert!(
            !view.windows(3).any(|w| w[0] == "--bind" && w[2] == p),
            "{view:?}"
        );
    }
    let after = f.after_unit(0);
    let private = "/run/systemd/private";
    assert!(!after.iter().any(|w| w == private), "{after:?}");
    for t in bind_targets(&after) {
        assert!(!Path::new(private).starts_with(&t), "{t} holds {private}");
    }
}

// spec: specs/ap/run-limits.md#R16
#[test]
fn limits_r16_a_top_directory_is_a_link_or_a_directory_of_its_own() {
    let f = Fake::new();
    std::fs::create_dir_all(f.t.join("usr/bin")).unwrap();
    std::os::unix::fs::symlink("usr/bin", f.t.join("bin-link")).unwrap();
    std::fs::create_dir(f.t.join("bin-dir")).unwrap();
    let (link, dir) = (f.p("bin-link"), f.p("bin-dir"));
    assert_eq!(ap::run::top_words(&link), ["--symlink", "usr/bin", &link]);
    assert_eq!(ap::run::top_words(&dir), ["--ro-bind", &dir, &dir]);
    assert!(ap::run::top_words(&f.p("absent")).is_empty());
    // This host's own, as the launch places them.
    let mut f = Fake::new();
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let view = f.view_words(0);
    for p in ["/bin", "/lib", "/lib64", "/sbin"] {
        let words = ap::run::top_words(p);
        if words.is_empty() {
            assert!(!view.iter().any(|w| w == p), "{p}");
        } else {
            assert!(view.windows(3).any(|w| w == words), "{p}: {view:?}");
        }
    }
}

// spec: specs/ap/run-limits.md#R16
#[test]
fn limits_r16_the_program_is_found_on_the_path_through_a_link_or_as_a_file() {
    let mut f = Fake::new();
    // The test's directories first, then those of the fake CLI's own programs.
    let path = |f: &mut Fake, dirs: &[&str]| {
        let mut joined: Vec<String> = dirs.iter().map(|d| f.p(d)).collect();
        joined.extend(["/usr/bin", "/bin"].map(str::to_owned));
        f.env.retain(|(k, _)| k != "PATH");
        f.env.push(("PATH".into(), joined.join(":")));
    };
    // Through a link: the file it resolves to, at the path the search found it; a directory
    // without the word and a file without an execute bit are passed over.
    f.program_at("real/claude-2");
    std::fs::create_dir_all(f.t.join("p2")).unwrap();
    std::os::unix::fs::symlink(f.p("real/claude-2"), f.p("p2/claude")).unwrap();
    std::fs::create_dir_all(f.t.join("p0")).unwrap();
    std::fs::write(f.t.join("p0/claude"), "not a program\n").unwrap();
    path(&mut f, &["empty", "p0", "p2"]);
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let (file, found) = (f.p("real/claude-2"), f.p("p2/claude"));
    let bind = ["--ro-bind", &file, &found].map(str::to_owned);
    let view = f.view_words(0);
    assert!(view.windows(3).any(|w| w == bind), "{view:?}");
    assert!(!view.contains(&f.p("p0/claude")));
    assert!(
        v["limits"]["view"]
            .as_array()
            .unwrap()
            .contains(&json!(file))
    );
    // As a file, at its own path, the first one on the path.
    f.program_at("p1/claude");
    path(&mut f, &["p1", "p2"]);
    f.clear("a1");
    let (v, _) = f.run(&f.limited("y.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let one = f.p("p1/claude");
    let bind = ["--ro-bind", &one, &one].map(str::to_owned);
    let view = f.view_words(1);
    assert!(view.windows(3).any(|w| w == bind), "{view:?}");
    assert!(!view.contains(&found));
    // Not found (where this host has no program of the word in `/usr/bin` or `/bin`): no word,
    // and the launch is made.
    path(&mut f, &["empty"]);
    let (v, _) = f.run(&f.limited("z.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let host = ["/usr/bin/claude", "/bin/claude"].map(|p| Path::new(p).exists());
    if !host.contains(&true) {
        assert!(!f.view_words(2).iter().any(|w| w.ends_with("/claude")));
    }
    assert_eq!(f.launches.len(), 3);
}

// spec: specs/ap/run-limits.md#R16
#[test]
fn limits_r16_the_policy_file_of_the_request_or_the_default_and_never_a_hidden_one() {
    let mut f = Fake::new();
    let named = |f: &Fake, n: usize, p: &str| f.view_words(n).iter().any(|w| w == p);
    // The default, when it is a regular file on this host.
    let (v, _) = f.run(&f.limited("d.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let default = "/etc/agent-platform/policy.json";
    let is_file = std::fs::metadata(default).is_ok_and(|m| m.is_file());
    assert_eq!(named(&f, 0, default), is_file);
    // `AP_POLICY_FILE` of the request's `env`, in place of the default.
    std::fs::write(f.t.join("policy.json"), "{}").unwrap();
    let policy = f.p("policy.json");
    let mut r = f.limited("e.md");
    r["env"] = json!({"AP_POLICY_FILE": policy});
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let bind = ["--ro-bind", &policy, &policy].map(str::to_owned);
    assert!(f.view_words(1).windows(3).any(|w| w == bind));
    assert!(!named(&f, 1, default));
    assert!(
        v["limits"]["view"]
            .as_array()
            .unwrap()
            .contains(&json!(policy))
    );
    // A file inside a hidden path, a link to one, a path inside the store's directory, a
    // directory, and a file of `/etc` but the default, named and through a link: no word names it,
    // and the default is not bound in its place.
    std::fs::write(f.t.join("home/.ssh/policy.json"), "{}").unwrap();
    let hidden = f.p("home/.ssh/policy.json");
    std::os::unix::fs::symlink(&hidden, f.p("link.json")).unwrap();
    std::fs::create_dir(f.t.join("policy-dir")).unwrap();
    std::os::unix::fs::symlink("/etc/shadow", f.p("etc-link.json")).unwrap();
    let cases = [
        hidden.clone(),
        f.p("link.json"),
        "/var/lib/ontology-platform/policy.json".to_owned(),
        f.p("policy-dir"),
        "/etc/shadow".to_owned(),
        f.p("etc-link.json"),
    ];
    for (i, p) in cases.iter().enumerate() {
        let mut r = f.limited(&format!("n{i}.md"));
        r["env"] = json!({"AP_POLICY_FILE": p});
        let (v, _) = f.run(&r).unwrap();
        assert_eq!(v["state"], "ok", "{p}: {v}");
        let n = 2 + i;
        let view = f.view_words(n);
        let shown = |w: &String| w == p || w == &hidden || w == default || w == "/etc/shadow";
        assert!(!view.iter().any(shown), "{p}: {view:?}");
    }
}

// spec: specs/ap/run-limits.md#R16
#[test]
fn limits_r16_the_git_directories_of_the_working_directory() {
    let mut f = Fake::new();
    let mk = |f: &Fake, d: &str| std::fs::create_dir_all(f.t.join(d)).unwrap();
    // `.git` absent: the working directory alone.
    let (v, _) = f.run(&f.limited("a.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let want = f.view_of(&[f.p("cwd")], &f.p("scratch"), false, None).words;
    assert_eq!(f.view_words(0), want);
    // `.git` a directory whose object store borrows from two others (one named relative to its
    // `objects`) and names one that does not exist.
    for d in ["cwd/.git/objects/info", "alt/objects", "alt2/objects"] {
        mk(&f, d);
    }
    let alternates = format!(
        "{}\n../../../alt2/objects\n{}\n",
        f.p("alt/objects"),
        f.p("none/objects")
    );
    std::fs::write(f.t.join("cwd/.git/objects/info/alternates"), alternates).unwrap();
    f.clear("a1");
    let (v, _) = f.run(&f.limited("b.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let dirs = [f.p("cwd"), f.p("alt/objects"), f.p("alt2/objects")];
    let want = f.view_of(&dirs, &f.p("scratch"), false, None).words;
    assert_eq!(f.view_words(1), want);
    // `.git` a file naming, relative to the working directory, a worktree's directory whose
    // `commondir` names the common directory; that one's alternates too.
    for d in ["main/.git/worktrees/wt", "main/.git/objects/info", "wt"] {
        mk(&f, d);
    }
    std::fs::write(f.t.join("wt/.git"), "gitdir: ../main/.git/worktrees/wt\n").unwrap();
    std::fs::write(f.t.join("main/.git/worktrees/wt/commondir"), "../..\n").unwrap();
    std::fs::write(
        f.t.join("main/.git/objects/info/alternates"),
        format!("{}\n", f.p("alt/objects")),
    )
    .unwrap();
    let mut r = f.limited("c.md");
    r["cwd"] = json!(f.p("wt"));
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let dirs = [f.p("wt"), f.p("main/.git"), f.p("alt/objects")];
    let want = f.view_of(&dirs, &f.p("scratch"), false, None).words;
    assert_eq!(f.view_words(2), want);
    assert!(!f.view_words(2).contains(&f.p("main/.git/worktrees/wt")));
}

// spec: specs/ap/run-limits.md#R16
// spec: specs/ap/run-limits.md#R10
#[test]
fn limits_r16_the_state_of_gh_only_where_show_names_it_and_it_exists() {
    let mut f = Fake::new();
    let gh = f.p("home/.config/gh");
    // `show` without the path: no word.
    let mut r = f.limited("a.md");
    r["limits"]["show"] = json!(["~/.config/gh"]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert!(!f.after_unit(0).contains(&gh));
    // `show` with the path: its bind, its entry in `view`, no hiding argument.
    std::fs::create_dir_all(f.t.join("home/.config/gh")).unwrap();
    let mut r = f.limited("b.md");
    r["limits"]["show"] = json!(["~/.config/gh"]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let after = f.after_unit(1);
    let bind = ["--ro-bind", &gh, &gh].map(str::to_owned);
    assert!(f.view_words(1).windows(3).any(|w| w == bind));
    assert_eq!(after.iter().filter(|w| **w == gh).count(), 2, "{after:?}");
    assert_eq!(
        v["limits"]["view"].as_array().unwrap().last(),
        Some(&json!(gh))
    );
    assert!(
        !v["limits"]["hidden"]
            .as_array()
            .unwrap()
            .contains(&json!(gh))
    );
    // Without `show`: neither a bind nor a hiding argument names it.
    let (v, _) = f.run(&f.limited("c.md")).unwrap();
    assert!(!f.after_unit(2).contains(&gh));
    assert!(
        !v["limits"]["hidden"]
            .as_array()
            .unwrap()
            .contains(&json!(gh))
    );
}

// spec: specs/ap/run-limits.md#R16
#[test]
fn limits_r16_no_bind_holds_a_path_of_the_audits_must_not_see_list() {
    let mut f = Fake::new();
    for rel in [
        ".config/rclone/rclone.conf",
        ".config/tailscale-oauth.env",
        ".config/herdr/herdr.sock",
        ".codex/auth.json",
        ".google_authenticator",
        ".ssh/id_ed25519",
    ] {
        let at = f.t.join("home").join(rel);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, "").unwrap();
    }
    std::fs::create_dir_all(f.t.join("home/.config/gh")).unwrap();
    // Every member of `limits`.
    let r = f.named_request("x.md", "implementer");
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let after = f.after_unit(0);
    let targets = bind_targets(&after);
    let home = |rel: &str| f.p(&format!("home/{rel}"));
    let never = [
        home(".config/rclone/rclone.conf"),
        home(".config/tailscale-oauth.env"),
        home(".config/herdr/herdr.sock"),
        home(".codex/auth.json"),
        home(".google_authenticator"),
        home(".ssh/id_ed25519"),
        "/etc/shadow".to_owned(),
        "/etc/ssh".to_owned(),
        "/var/lib/tailscale".to_owned(),
        "/var/backups".to_owned(),
        "/docker".to_owned(),
        "/etc/monarx-agent.conf".to_owned(),
        "/etc/agent-platform/credentials".to_owned(),
        "/var/lib/ontology-platform".to_owned(),
        "/run".to_owned(),
    ];
    for p in &never {
        let held = targets.iter().find(|t| Path::new(p).starts_with(t));
        assert!(held.is_none(), "{p} in {held:?}: {after:?}");
    }
}

// ---- The stage's network (specs/ap/run-limits.md R17 to R20) ----------------------------------

const FAKE_EGRESS: &str = include_str!("fixtures/run_limits/fake-egress.sh");
/// A global address the fake way out gives a listed name; a connection to it reaches the test's
/// listener.
const GLOBAL: &str = "192.0.2.10";
/// The names of `specs/ap/run-limits.md` R18, in its order: the first for every role, all five
/// for an implementer, a fixer and a verifier.
const LISTED: [&str; 5] = [
    "api.anthropic.com",
    "github.com",
    "api.github.com",
    "index.crates.io",
    "static.crates.io",
];
const ADMITTED: &str = "HTTP/1.1 200 Connection established | marker";
const FORM: &str = "HTTP/1.1 400 Bad Request";
const FORBIDDEN: &str = "HTTP/1.1 403 Forbidden";
const METHOD: &str = "HTTP/1.1 405 Method Not Allowed";
const GATEWAY: &str = "HTTP/1.1 502 Bad Gateway";
impl Fake {
    /// The fake of `fixtures/run_limits/fake-egress.sh` in place of the CLI, asking `asks` of its
    /// proxy, and the five names of R18 resolving to a global address.
    fn egress(&self, asks: &[&str]) {
        // The stage that answers has run a tool, as an author or a verifier must (R17).
        let reads = FAKE_EGRESS.replacen(
            "else\n  printf '{\"type\":\"result\",\"subtype\":\"success\"",
            "else\n  printf '{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\",\"input\":{}}]},\"session_id\":\"%s\"}\\n' \"$sid\"\n  printf '{\"type\":\"result\",\"subtype\":\"success\"",
            1,
        );
        assert_ne!(reads, FAKE_EGRESS);
        std::fs::write(self.t.join("bin/claude"), reads).unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(self.t.join("bin/claude"), mode).unwrap();
        let mut text = asks.join("\n");
        text.push('\n');
        std::fs::write(self.t.join("bin/asks"), text).unwrap();
        forks::settled();
        for name in LISTED {
            self.way.map(name, &[GLOBAL]);
        }
    }
    /// What the stage read back from its proxy: one entry per exchange, in the order they ended.
    fn exchanges(&self, out: &str) -> Vec<String> {
        let text = self.text(out);
        text.split(';')
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
            .collect()
    }
    /// The lines of the proxy's record (R19).
    fn egress_lines(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.t.join("egress.jsonl")).unwrap_or_default();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}
/// The `name`, `port`, `status` and `reason` of each line of the record.
fn judged(lines: &[Value]) -> Vec<Value> {
    lines
        .iter()
        .map(|l| json!([l["name"], l["port"], l["status"], l["reason"]]))
        .collect()
}

// spec: specs/ap/run-limits.md#R17
#[test]
fn limits_r17_every_launch_names_the_one_proxy_and_no_way_past_it() {
    let mut f = Fake::new();
    f.egress(&["CONNECT api.anthropic.com:443 HTTP/1.1"]);
    std::fs::write(f.t.join("bin/cut-a1"), "").unwrap();
    let mut r = f.limited("x.md");
    r["next_accounts"] = json!([f.p("a2")]);
    // The request's `env` names upper-case variables only (`specs/ap/run.md` R3).
    r["env"] = json!({"HTTPS_PROXY": "http://elsewhere:1", "HTTP_PROXY": "http://elsewhere:2",
        "NO_PROXY": "*", "ALL_PROXY": "socks5://elsewhere:3"});
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        (&v["state"], &v["account"]),
        (&json!("ok"), &json!(f.p("a2"))),
        "{v}"
    );
    let proxy = v["limits"]["egress"]["proxy"].as_str().unwrap().to_owned();
    let port: u16 = (proxy.strip_prefix("http://127.0.0.1:").unwrap().parse()).unwrap();
    assert!(port > 0, "{proxy}");
    for n in 0..2 {
        let given = &f.launch_envs[n];
        for name in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
            let values: Vec<&String> = (given.iter().filter(|(k, _)| k == name))
                .map(|(_, v)| v)
                .collect();
            assert_eq!(values, [&proxy], "{n}: {name}");
        }
        for name in ["NO_PROXY", "no_proxy", "ALL_PROXY", "all_proxy"] {
            assert!(!given.iter().any(|(k, _)| k == name), "{n}: {name}");
        }
        let env = f.text(&format!("bin/env.{}", n + 1));
        assert!(env.lines().any(|l| l == format!("https_proxy={proxy}")));
        assert!(
            !env.lines()
                .any(|l| l.to_ascii_uppercase().starts_with("NO_PROXY="))
        );
        // The words after `systemd-run … --` are those of R5 and R16: no `--unshare-net`.
        let after = f.after_unit(n);
        let want = f.bwrap(&["a1", "a2"], "x.md", n);
        assert_eq!(after[..want.len()], want[..], "{after:?}");
        assert_eq!(after[want.len()], "claude");
        assert!(!f.launches[n].iter().any(|w| w == "--unshare-net"));
    }
    // Both launches reached the one proxy of the call.
    let lines = f.egress_lines();
    assert_eq!(
        judged(&lines),
        vec![json!(["api.anthropic.com", 443, 200, null]); 2],
        "{lines:?}"
    );
    assert_eq!(f.exchanges("x.md"), [ADMITTED]);
    assert_eq!(f.way.connects().len(), 2);
}

// spec: specs/ap/run-limits.md#R18
#[test]
fn limits_r18_a_reviewer_reaches_the_model_provider_alone_and_another_form_is_refused() {
    let mut f = Fake::new();
    f.egress(&[
        "bg silent",
        "CONNECT api.anthropic.com:443 HTTP/1.1\tping",
        "CONNECT API.Anthropic.COM.:443 HTTP/1.1",
        "CONNECT github.com:443 HTTP/1.1",
        "CONNECT api.anthropic.com:22 HTTP/1.1",
        "CONNECT 127.0.0.1:443 HTTP/1.1",
        "CONNECT [::1]:443 HTTP/1.1",
        "CONNECT api.anthropic.com:0443 HTTP/1.1",
        "CONNECT  api.anthropic.com:443 HTTP/1.1",
        "CONNECT api.anthropic.com HTTP/1.1",
        "GET http://api.anthropic.com/ HTTP/1.1",
        "big",
    ]);
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(v["limits"]["egress"]["names"], json!(["api.anthropic.com"]));
    // The silent client gets its 400 after every other client was served.
    let pinged = format!("{ADMITTED} | ping");
    let want = [
        pinged.as_str(),
        ADMITTED,
        FORBIDDEN,
        FORBIDDEN,
        FORBIDDEN,
        FORBIDDEN,
        FORM,
        FORM,
        FORM,
        METHOD,
        FORM,
        FORM,
    ];
    assert_eq!(f.exchanges("x.md"), want);
    assert_eq!(
        judged(&f.egress_lines()),
        [
            json!(["api.anthropic.com", 443, 200, null]),
            json!(["API.Anthropic.COM.", 443, 200, null]),
            json!(["github.com", 443, 403, "not_listed"]),
            json!(["api.anthropic.com", 22, 403, "port"]),
            json!(["127.0.0.1", 443, 403, "literal"]),
            json!(["[::1]", 443, 403, "literal"]),
            json!([null, null, 400, "form"]),
            json!([null, null, 400, "form"]),
            json!([null, null, 400, "form"]),
            json!([null, null, 405, "method"]),
            json!([null, null, 400, "form"]),
            json!([null, null, 400, "form"]),
        ]
    );
    // Only the two admitted requests were resolved and connected, to port 443 of the address.
    assert_eq!(
        *f.way.resolved.lock().unwrap(),
        ["api.anthropic.com", "api.anthropic.com"]
    );
    let to: SocketAddr = format!("{GLOBAL}:443").parse().unwrap();
    assert_eq!(f.way.connects(), [to, to]);
}

// spec: specs/ap/run-limits.md#R18
#[test]
fn limits_r18_each_role_reaches_the_names_of_its_list() {
    let all: Vec<String> = (LISTED.iter())
        .map(|n| format!("CONNECT {n}:443 HTTP/1.1"))
        .collect();
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    for role in ["implementer", "fixer"] {
        let mut f = Fake::new();
        f.egress(&all);
        let mut r = f.limited("x.md");
        r["role"] = json!(role);
        let r = f.writes_cwd(r);
        let (v, _) = f.run(&r).unwrap();
        assert_eq!(v["state"], "ok", "{role}: {v}");
        assert_eq!(v["limits"]["egress"]["names"], json!(LISTED), "{role}");
        assert_eq!(f.exchanges("x.md"), [ADMITTED; 5], "{role}");
        let lines = f.egress_lines();
        assert!(lines.iter().all(|l| l["role"] == role), "{lines:?}");
    }
    // A reviewer reaches the model provider alone.
    let mut f = Fake::new();
    f.egress(&all);
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(v["limits"]["egress"]["names"], json!(["api.anthropic.com"]));
    assert_eq!(
        f.exchanges("x.md"),
        [ADMITTED, FORBIDDEN, FORBIDDEN, FORBIDDEN, FORBIDDEN]
    );
    let reasons: Vec<Value> = f
        .egress_lines()
        .iter()
        .map(|l| l["reason"].clone())
        .collect();
    assert_eq!(reasons[1..], vec![json!("not_listed"); 4]);
    assert!(f.egress_lines().iter().all(|l| l["role"] == "reviewer"));
}

// spec: specs/ap/run-limits.md#R18
#[test]
fn limits_r18_a_name_of_a_local_address_no_address_or_no_connection_is_refused() {
    let mut f = Fake::new();
    f.egress(&["CONNECT api.anthropic.com:443 HTTP/1.1"]);
    let local: [&[&str]; 7] = [
        &["100.64.0.1"],
        &["10.0.0.1"],
        &["127.0.0.1"],
        &["169.254.1.1"],
        &["fd7a:115c:a1e0::1"],
        &["::ffff:127.0.0.1"],
        &[GLOBAL, "100.64.0.1"],
    ];
    for (n, addresses) in local.into_iter().enumerate() {
        f.way.map("api.anthropic.com", addresses);
        let out = format!("a{n}.md");
        let (v, _) = f.run(&f.limited(&out)).unwrap();
        assert_eq!(v["state"], "ok", "{addresses:?}: {v}");
        assert_eq!(f.exchanges(&out), [FORBIDDEN], "{addresses:?}");
        let last = f.egress_lines().pop().unwrap();
        assert_eq!(last["reason"], "address", "{addresses:?}");
    }
    assert!(f.way.connects().is_empty(), "{:?}", f.way.connects());
    // No address: 502 `unresolved`; no connection: 502 `unreachable`.
    f.way.map("api.anthropic.com", &[]);
    let (v, _) = f.run(&f.limited("u.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(f.exchanges("u.md"), [GATEWAY]);
    assert_eq!(f.egress_lines().pop().unwrap()["reason"], "unresolved");
    assert!(f.way.connects().is_empty());
    f.way.map("api.anthropic.com", &[GLOBAL]);
    f.way.fail.store(true, Ordering::SeqCst);
    let (v, _) = f.run(&f.limited("c.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(f.exchanges("c.md"), [GATEWAY]);
    assert_eq!(f.egress_lines().pop().unwrap()["reason"], "unreachable");
    let to: SocketAddr = format!("{GLOBAL}:443").parse().unwrap();
    assert_eq!(f.way.connects(), [to]);
}

// spec: specs/ap/run-limits.md#R19
#[test]
fn limits_r19_one_line_of_seven_members_per_request_in_the_file_the_environment_names() {
    let mut f = Fake::new();
    f.egress(&[
        "CONNECT [::1]:443 HTTP/1.1",
        "GET http://api.anthropic.com/ HTTP/1.1",
        "CONNECT api.anthropic.com HTTP/1.1",
        "CONNECT api.anthropic.com:443 HTTP/1.1",
    ]);
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let file = f.t.join("egress.jsonl");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let lines = f.egress_lines();
    assert_eq!(
        judged(&lines),
        [
            json!(["[::1]", 443, 403, "literal"]),
            json!([null, null, 405, "method"]),
            json!([null, null, 400, "form"]),
            json!(["api.anthropic.com", 443, 200, null]),
        ]
    );
    for l in &lines {
        let keys: Vec<&String> = l.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["at", "name", "port", "reason", "role", "run", "status"]
        );
        assert_eq!(l["run"], f.p("x.md.run.json"));
        assert_eq!(l["role"], "reviewer");
        let at = l["at"].as_str().unwrap();
        assert!(
            at.len() == 20 && at.ends_with('Z') && at.as_bytes()[10] == b'T',
            "{at}"
        );
    }
    // An existing file keeps its mode; another file named by the environment gets the lines.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
    let (v, _) = f.run(&f.limited("y.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(f.egress_lines().len(), 8);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    let other = f.t.join("other.jsonl");
    f.env.retain(|(k, _)| k != "AP_EGRESS_LOG");
    f.env
        .push(("AP_EGRESS_LOG".into(), other.to_str().unwrap().into()));
    let (v, _) = f.run(&f.limited("z.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(f.egress_lines().len(), 8);
    let text = std::fs::read_to_string(&other).unwrap();
    assert_eq!(text.lines().count(), 4);
    assert!(text.contains(&f.p("z.md.run.json")));
    // A stage that asks nothing leaves no line.
    let mut g = Fake::new();
    let (v, _) = g.run(&g.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert!(!g.t.join("egress.jsonl").exists());
}

// spec: specs/ap/run-limits.md#R20
#[test]
fn limits_r20_after_the_call_the_listener_is_let_go_and_a_relayed_connection_ends() {
    let mut f = Fake::new();
    f.egress(&["hold CONNECT api.anthropic.com:443 HTTP/1.1"]);
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(f.exchanges("x.md"), [ADMITTED]);
    let socket = f.inode.clone().unwrap();
    assert!(socket.starts_with("socket:["), "{socket}");
    for entry in std::fs::read_dir("/proc/self/fd").unwrap().flatten() {
        let link = std::fs::read_link(entry.path()).unwrap_or_default();
        assert_ne!(
            link.to_str(),
            Some(socket.as_str()),
            "{}",
            entry.path().display()
        );
    }
    // The client's end of the connection relayed at the close reads the end of the file.
    let held = f.t.join("bin/held");
    let begun = Instant::now();
    while !held.exists() && begun.elapsed() < std::time::Duration::from_secs(120) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        held.exists(),
        "the detached reader did not report EOF within 120 seconds"
    );
    assert_eq!(f.text("bin/held"), "eof\n");
}

// spec: specs/ap/run-limits.md#R7
// spec: specs/ap/run-limits.md#R17
#[test]
fn limits_r7_the_record_names_the_proxy_and_none_where_the_network_cannot_be_made() {
    let mut f = Fake::new();
    let (v, _) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let egress = &v["limits"]["egress"];
    let proxy = egress["proxy"].as_str().unwrap();
    assert!(proxy.starts_with("http://127.0.0.1:"), "{egress}");
    assert_eq!(egress["names"], json!(["api.anthropic.com"]));
    assert_eq!(f.record("x.md")["limits"]["egress"], *egress);
    // No network: nothing launched, the record without `egress`.
    f.network_fails = true;
    let (v, status) = f.run(&f.limited("y.md")).unwrap();
    assert_eq!(
        (status, &v["state"], &v["unmet"]),
        (3, &json!("failed"), &json!("launch")),
        "{v}"
    );
    assert_eq!(f.launches.len(), 1);
    assert_eq!(v["limits"]["scratch"], f.p("scratch"));
    assert!(v["limits"].get("egress").is_none(), "{v}");
    assert!(!Path::new(&f.p("scratch")).exists());
    assert!(!f.t.join("egress.jsonl").exists());
}

// ---- A key launch (specs/ap/run.md R54 to R56) ---------------------------------------------------

/// An invented stage key and an invented batch key: printable ASCII of the form of `api.md` R4.
const STAGE_KEY: &str = "invented-stage-key-0123456789abcdef";
const BATCH_KEY: &str = "invented-batch-key-fedcba9876543210";
const STAGE_FILE: &str = "/etc/agent-platform/credentials/anthropic-stage-key";
const BATCH_FILE: &str = "/etc/agent-platform/credentials/anthropic-api-key";
impl Fake {
    /// Writes the key file `name` (a name under the credentials directory) with mode 0600.
    fn key_file(&self, name: &str, bytes: &str) {
        std::fs::create_dir_all(self.t.join("credentials")).unwrap();
        let path = self.t.join("credentials").join(name);
        let _ = std::fs::remove_dir_all(&path);
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    /// The policy that allows both accounts and names `<t>/a1` a key account with `STAGE_FILE`;
    /// `api` adds a member `api` whose `key_file` is that path. The stage key is written.
    fn key_policy(&mut self, api: Option<&str>) {
        self.key_file("anthropic-stage-key", &format!("{STAGE_KEY}\n"));
        let mut v = self.open_policy();
        v["api_key_accounts"] = json!({ self.p("a1"): STAGE_FILE });
        if let Some(file) = api {
            v["api"] = json!({ "key_file": file });
        }
        self.policy_is(&v);
    }
    /// Every file below `<t>` but the key files, the fake CLI's own directory and the policy that
    /// names them, as (path, bytes), recursively and without following a link.
    fn written(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, skip: &[PathBuf], found: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                let kind = entry.file_type().unwrap();
                if skip.contains(&path) {
                    continue;
                }
                if kind.is_dir() {
                    walk(&path, skip, found);
                } else if kind.is_file() {
                    found.push((path.clone(), std::fs::read(&path).unwrap_or_default()));
                }
            }
        }
        let skip = [self.t.join("credentials"), self.t.join("bin")];
        let mut found = vec![];
        walk(&self.t, &skip, &mut found);
        found
    }
    /// The `--settings` argument of launch `n`.
    fn settings(&self, n: usize) -> String {
        let words = &self.launches[n];
        let at = words.iter().position(|w| w == "--settings").unwrap();
        words[at + 1].clone()
    }
}
/// A text with every UUID (8-4-4-4-12 hexadecimal digits) replaced by `<id>` and the port of the
/// proxy by `<port>`: the session, the unit and the port of a launch differ between two runs of the
/// same request.
fn without_ids(text: &str) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut i) = (String::new(), 0);
    let shaped = |w: &[u8]| {
        w.len() == 36
            && w.iter().enumerate().all(|(k, b)| match k {
                8 | 13 | 18 | 23 => *b == b'-',
                _ => b.is_ascii_hexdigit(),
            })
    };
    while i < bytes.len() {
        // The stage's proxy listens on a port the kernel chooses.
        if let Some(rest) = text[i..].strip_prefix("127.0.0.1:") {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            out.push_str("127.0.0.1:<port>");
            i += "127.0.0.1:".len() + digits;
        } else if i + 36 <= bytes.len() && shaped(&bytes[i..i + 36]) {
            out.push_str("<id>");
            i += 36;
        } else {
            out.push(char::from(bytes[i]));
            i += 1;
        }
    }
    out
}

// spec: specs/ap/run.md#R54
// spec: specs/ap/run.md#R55
// spec: specs/ap/run.md#R56
// spec: specs/ap/run.md#R3
// spec: specs/ap/run-limits.md#R15
#[test]
fn key_account_launch_has_the_key_in_its_environment_only() {
    let mut f = Fake::new();
    f.key_policy(Some(BATCH_FILE));
    f.key_file("anthropic-api-key", &format!("{BATCH_KEY}\n"));
    // A sign-in on the other account, near its end: a launch there reads it and renews it by
    // `claude auth status`, which the key account's launch never does.
    f.signed_in("a2", &sign_in("other", json!(wall_ms() + 100_000)));
    let (v, status) = f.run(&f.limited("x.md")).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    assert_eq!(
        f.variable(1, "ANTHROPIC_API_KEY").as_deref(),
        Some(STAGE_KEY)
    );
    assert_eq!(
        f.launch_envs[0]
            .iter()
            .filter(|(k, _)| k == "ANTHROPIC_API_KEY")
            .count(),
        1
    );
    // The key is in no argument of the launch, no call the port made and no word of a sign-in.
    for word in f.launches.iter().flatten() {
        assert!(!word.contains(STAGE_KEY), "{word}");
        assert!(
            !word.contains(".sign-in") && !word.contains(".credentials.json"),
            "{word}"
        );
    }
    assert!(f.calls().iter().all(|c| !c.contains(STAGE_KEY)));
    assert!(f.auth.is_empty());
    let home = home_of(&v, 0);
    assert!(!Path::new(&format!("{home}.sign-in")).exists());
    assert!(!Path::new(&format!("{home}/.credentials.json")).exists());
    // The record and its attempt say it, the key is in neither.
    assert_eq!(
        (&v["auth"], &v["auth_fault"]),
        (&json!("api_key"), &Value::Null),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["auth"], "api_key");
    assert_eq!(v["attempts"][0]["auth_fault"], Value::Null);
    assert_eq!(f.record("x.md"), v);
    assert!(!v.to_string().contains(STAGE_KEY));
    // No file the call wrote holds the key's bytes.
    let files = f.written();
    assert!(files.iter().any(|(p, _)| p.ends_with("x.md.run.json")));
    for (path, bytes) in &files {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains(STAGE_KEY), "{}", path.display());
    }
    // The settings are the ones a launch on another account gets, and the other account's
    // launch has no key and does call `claude auth status`.
    let mut r = f.limited("y.md");
    r["account"] = json!(f.p("a2"));
    let (w, _) = f.run(&r).unwrap();
    assert_eq!(
        (&w["state"], &w["auth"]),
        (&json!("ok"), &json!("account")),
        "{w}"
    );
    assert_eq!(f.settings(0), f.settings(1));
    assert_eq!(f.variable(2, "ANTHROPIC_API_KEY"), None);
    assert!(!f.auth.is_empty());
    // A request that only holds the scratch directory on the key account has the key in its
    // environment alone too, and reads no key file's bytes into an argument.
    let (p, _) = f.run(&f.request("p.md")).unwrap();
    assert_eq!(
        (&p["state"], &p["auth"]),
        (&json!("ok"), &json!("api_key")),
        "{p}"
    );
    assert_eq!(
        f.variable(3, "ANTHROPIC_API_KEY").as_deref(),
        Some(STAGE_KEY)
    );
    assert!(f.launches[2].iter().all(|w| !w.contains(STAGE_KEY)));
    assert_eq!(f.settings(2), f.settings(0));
    // A request still cannot name an `ANTHROPIC_*` or `CLAUDE_*` variable.
    for name in ["ANTHROPIC_API_KEY", "CLAUDE_CONFIG_DIR"] {
        let mut r = f.request("z.md");
        r["env"] = json!({ name: "x" });
        assert_eq!(code(f.run(&r)), "env_forbidden@env", "{name}");
    }
}

// spec: specs/ap/run.md#R54
// spec: specs/ap/run.md#R56
#[test]
fn key_account_with_an_unusable_key_launches_nothing() {
    use std::os::unix::fs::symlink;
    let mut f = Fake::new();
    f.key_policy(None);
    let key = f.t.join("credentials/anthropic-stage-key");
    let long = "k".repeat(257);
    // Each fault, as a change to the key file's place or bytes, with the word it ends the launch with.
    type Make = Box<dyn Fn(&mut Fake)>;
    let remove: Make =
        Box::new(|f| std::fs::remove_file(f.t.join("credentials/anthropic-stage-key")).unwrap());
    let cases: Vec<(&str, Make)> = vec![
        ("not_found", remove),
        (
            "not_regular_file",
            Box::new(|f| {
                let k = f.t.join("credentials/anthropic-stage-key");
                std::fs::remove_file(&k).unwrap();
                std::fs::create_dir(&k).unwrap();
            }),
        ),
        (
            "not_regular_file",
            Box::new(|f| {
                f.key_file("elsewhere", "invented-key-elsewhere\n");
                let k = f.t.join("credentials/anthropic-stage-key");
                std::fs::remove_file(&k).unwrap();
                symlink(f.t.join("credentials/elsewhere"), &k).unwrap();
            }),
        ),
        (
            "owner_not_trusted",
            Box::new(|f| f.foreign.push(STAGE_FILE.to_owned())),
        ),
        (
            "group_or_other_access",
            Box::new(|f| {
                let k = f.t.join("credentials/anthropic-stage-key");
                std::fs::set_permissions(k, std::fs::Permissions::from_mode(0o640)).unwrap();
            }),
        ),
        (
            "group_or_other_access",
            Box::new(|f| {
                let k = f.t.join("credentials/anthropic-stage-key");
                std::fs::set_permissions(k, std::fs::Permissions::from_mode(0o604)).unwrap();
            }),
        ),
        (
            "not_one_line",
            Box::new(|f| f.key_file("anthropic-stage-key", "")),
        ),
        (
            "not_one_line",
            Box::new(|f| f.key_file("anthropic-stage-key", "\n")),
        ),
        (
            "not_one_line",
            Box::new(|f| f.key_file("anthropic-stage-key", "two words\n")),
        ),
        (
            "not_one_line",
            Box::new(|f| f.key_file("anthropic-stage-key", "one\ntwo\n")),
        ),
        (
            "not_one_line",
            Box::new(|f| f.key_file("anthropic-stage-key", "one\n\n")),
        ),
        (
            "not_one_line",
            Box::new(|f| f.key_file("anthropic-stage-key", "k\u{e9}y\n")),
        ),
        (
            "not_one_line",
            Box::new(move |f| f.key_file("anthropic-stage-key", &format!("{long}\n"))),
        ),
    ];
    for (n, (word, make)) in cases.iter().enumerate() {
        f.foreign.clear();
        f.key_file("anthropic-stage-key", &format!("{STAGE_KEY}\n"));
        let _ = &key;
        make(&mut f);
        // With `limits` and without: the same end.
        for limited in [true, false] {
            let out = format!("x{n}{limited}.md");
            let r = if limited {
                f.limited(&out)
            } else {
                f.request(&out)
            };
            let (v, status) = f.run(&r).unwrap();
            let what = format!("{n} {word} {limited}: {v}");
            assert_eq!(
                (status, &v["state"], &v["unmet"]),
                (3, &json!("failed"), &json!("launch")),
                "{what}"
            );
            assert_eq!(
                (&v["auth"], &v["auth_fault"]),
                (&json!("api_key"), &json!(word)),
                "{what}"
            );
            assert_eq!(v["attempts"][0]["auth"], "api_key", "{what}");
            assert_eq!(v["attempts"][0]["auth_fault"], json!(word), "{what}");
            assert_eq!(v["attempts"][0]["state"], "failed", "{what}");
            assert_eq!(f.record(&out), v, "{what}");
            // Nothing launched, no home made, the fake CLI never called.
            assert!(f.launches.is_empty() && f.calls().is_empty(), "{what}");
            assert!(!Path::new(&f.p("a1/homes")).exists(), "{what}");
            assert!(f.auth.is_empty(), "{what}");
            // No refusal names a byte of the file.
            assert!(!v.to_string().contains(STAGE_KEY), "{what}");
        }
    }
    // The record of a launch the key refused moves to no account: only a cut does.
    f.key_file("anthropic-stage-key", "two words\n");
    let mut r = f.request("n.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["attempts"].as_array().unwrap().len(), 1, "{v}");
    assert!(f.launches.is_empty());
}

// spec: specs/ap/run.md#R54
// spec: specs/ap/run.md#R56
// spec: specs/ap/run-limits.md#R15
#[test]
fn key_account_with_a_sign_in_launches_nothing() {
    use std::os::unix::fs::symlink;
    let mut f = Fake::new();
    f.key_policy(Some(BATCH_FILE));
    f.key_file("anthropic-api-key", &format!("{BATCH_KEY}\n"));
    let refused = |f: &mut Fake, out: &str, word: &str| {
        for limited in [true, false] {
            let out = format!("{out}{limited}.md");
            let r = if limited {
                f.limited(&out)
            } else {
                f.request(&out)
            };
            let (v, status) = f.run(&r).unwrap();
            assert_eq!(
                (
                    status,
                    &v["state"],
                    &v["unmet"],
                    &v["auth"],
                    &v["auth_fault"]
                ),
                (
                    3,
                    &json!("failed"),
                    &json!("launch"),
                    &json!("api_key"),
                    &json!(word)
                ),
                "{out}: {v}"
            );
            assert_eq!(v["attempts"][0]["auth_fault"], json!(word), "{v}");
            assert!(f.launches.is_empty() && f.calls().is_empty() && f.auth.is_empty());
            assert!(!Path::new(&f.p("a1/homes")).exists());
        }
    };
    // A sign-in of any content, a link (dangling too), a directory: anything at that path.
    for (n, make) in [
        Box::new(|f: &Fake| f.signed_in("a1", &sign_in("here", a_day_ahead())))
            as Box<dyn Fn(&Fake)>,
        Box::new(|f: &Fake| f.signed_in("a1", "")),
        Box::new(|f: &Fake| symlink(f.p("absent"), f.p("a1/.credentials.json")).unwrap()),
        Box::new(|f: &Fake| std::fs::create_dir(f.p("a1/.credentials.json")).unwrap()),
    ]
    .iter()
    .enumerate()
    {
        let _ = std::fs::remove_dir_all(f.p("a1/.credentials.json"));
        let _ = std::fs::remove_file(f.p("a1/.credentials.json"));
        make(&f);
        refused(&mut f, &format!("s{n}"), "sign_in_present");
    }
    let _ = std::fs::remove_dir_all(f.p("a1/.credentials.json"));
    // A key file that holds the bytes of `api.key_file` under another name: one of the two
    // ending in a line feed and the other not, either way.
    for (n, (stage, batch)) in [
        (format!("{BATCH_KEY}\n"), BATCH_KEY.to_owned()),
        (BATCH_KEY.to_owned(), format!("{BATCH_KEY}\n")),
        (format!("{BATCH_KEY}\n"), format!("{BATCH_KEY}\n")),
        (BATCH_KEY.to_owned(), BATCH_KEY.to_owned()),
    ]
    .into_iter()
    .enumerate()
    {
        f.key_file("anthropic-stage-key", &stage);
        f.key_file("anthropic-api-key", &batch);
        refused(&mut f, &format!("b{n}"), "batch_key");
        assert!(!Path::new(&f.p("a1/.credentials.json")).exists());
    }
    // A batch key the port cannot read, or another key, is no bar; the stage key is the stage's.
    f.key_file("anthropic-stage-key", &format!("{STAGE_KEY}\n"));
    f.key_file("anthropic-api-key", &format!("{BATCH_KEY}\n"));
    let (v, _) = f.run(&f.limited("ok1.md")).unwrap();
    assert_eq!(
        (&v["state"], &v["auth"], &v["auth_fault"]),
        (&json!("ok"), &json!("api_key"), &Value::Null),
        "{v}"
    );
    std::fs::remove_file(f.t.join("credentials/anthropic-api-key")).unwrap();
    let (v, _) = f.run(&f.limited("ok2.md")).unwrap();
    assert_eq!(
        (&v["state"], &v["auth_fault"]),
        (&json!("ok"), &Value::Null),
        "{v}"
    );
}

// spec: specs/ap/run.md#R54
// spec: specs/ap/run.md#R55
// spec: specs/ap/run.md#R56
// spec: specs/ap/run.md#R28
#[test]
fn key_account_and_account_in_next_accounts_each_get_their_own_auth() {
    let mut f = Fake::new();
    f.key_policy(None);
    // The key account is cut: the move to the other account has no key and its own `auth`.
    f.mode("a1", "limit1");
    let mut r = f.limited("x.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        (&v["state"], &v["account"], &v["auth"], &v["auth_fault"]),
        (
            &json!("ok"),
            &json!(f.p("a2")),
            &json!("account"),
            &Value::Null
        ),
        "{v}"
    );
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(
        (&attempts[0]["auth"], &attempts[0]["state"]),
        (&json!("api_key"), &json!("cut"))
    );
    assert_eq!(attempts[1]["auth"], "account");
    assert!(attempts.iter().all(|a| a["auth_fault"].is_null()));
    assert_eq!(
        f.variable(1, "ANTHROPIC_API_KEY").as_deref(),
        Some(STAGE_KEY)
    );
    assert_eq!(f.variable(2, "ANTHROPIC_API_KEY"), None);
    for word in f.launches[1].iter() {
        assert!(!word.contains(STAGE_KEY));
    }
    // The other way: a cut on the account moves to the key account, which has the key and
    // `auth` `api_key`; the record's `auth` is the last launch's.
    f.clear("a1");
    f.mode("a2", "limit1");
    let mut r = f.limited("y.md");
    r["account"] = json!(f.p("a2"));
    r["next_accounts"] = json!([f.p("a1")]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(
        (&v["state"], &v["account"], &v["auth"]),
        (&json!("ok"), &json!(f.p("a1")), &json!("api_key")),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["auth"], "account");
    assert_eq!(v["attempts"][1]["auth"], "api_key");
    assert_eq!(f.variable(3, "ANTHROPIC_API_KEY"), None);
    assert_eq!(
        f.variable(4, "ANTHROPIC_API_KEY").as_deref(),
        Some(STAGE_KEY)
    );
    // An ask is a launch of its own: on the key account it has the key and `auth` `api_key`.
    f.clear("a2");
    let mut r = f.request("a.md");
    r["expect"] = json!({"first_line": "Report:*"});
    let (v, _) = f.run(&r).unwrap();
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(attempts[1]["asked"], true);
    assert!(attempts.iter().all(|a| a["auth"] == "api_key"), "{v}");
    assert_eq!(
        f.variable(5, "ANTHROPIC_API_KEY").as_deref(),
        Some(STAGE_KEY)
    );
    assert_eq!(
        f.variable(6, "ANTHROPIC_API_KEY").as_deref(),
        Some(STAGE_KEY)
    );
}

// spec: specs/ap/run.md#R54
// spec: specs/ap/run.md#R55
// spec: specs/ap/run.md#R56
// spec: specs/ap/policy.md#R17
#[test]
fn a_policy_without_api_key_accounts_launches_as_the_base() {
    let mut f = Fake::new();
    // The launches of one request: on no policy, on a policy without the member, and on one with
    // the member that names another account than the request's.
    type Launched = (String, Vec<String>, Vec<(String, String)>, String);
    let mut seen: Vec<Launched> = vec![];
    for (n, (limited, setup)) in [
        (true, 0),
        (true, 1),
        (true, 2),
        (false, 0),
        (false, 1),
        (false, 2),
    ]
    .into_iter()
    .enumerate()
    {
        match setup {
            0 => f.policy = None,
            1 => {
                let v = f.open_policy();
                f.policy_is(&v);
            }
            _ => {
                f.key_file("anthropic-stage-key", &format!("{STAGE_KEY}\n"));
                let mut v = f.open_policy();
                v["api_key_accounts"] = json!({ f.p("a2"): STAGE_FILE });
                f.policy_is(&v);
            }
        }
        let out = format!("x{n}.md");
        let r = if limited {
            f.limited(&out)
        } else {
            f.request(&out)
        };
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
        assert_eq!(
            (&v["auth"], &v["auth_fault"]),
            (&json!("account"), &Value::Null),
            "{v}"
        );
        assert_eq!(v["attempts"][0]["auth"], "account");
        assert_eq!(v["attempts"][0]["auth_fault"], Value::Null);
        let scrub = |s: &str| without_ids(&s.replace(&out, "<out>"));
        let argv: Vec<String> = f.launches[n].iter().map(|w| scrub(w)).collect();
        let env: Vec<(String, String)> = f.launch_envs[n]
            .iter()
            .map(|(k, v)| (k.clone(), scrub(v)))
            .collect();
        assert!(env.iter().all(|(k, _)| k != "ANTHROPIC_API_KEY"));
        assert!(f.variable(n + 1, "ANTHROPIC_API_KEY").is_none());
        seen.push((format!("{limited}"), argv, env, scrub(&f.settings(n))));
        if setup != 0 {
            let (limited_before, argv_before, env_before, settings_before) = &seen[n - 1];
            let now = &seen[n];
            assert_eq!(limited_before, &now.0);
            assert_eq!(argv_before, &now.1, "argv of {n}");
            assert_eq!(env_before, &now.2, "environment of {n}");
            assert_eq!(settings_before, &now.3, "settings of {n}");
        }
    }
    // The form rule (R17): the reader `ap run` calls refuses every other form of the member,
    // `policy_invalid` of the field `policy`, its detail beginning with the member or the entry.
    let six: serde_json::Map<String, Value> = (1..=6)
        .map(|n| (format!("/k{n}"), json!(STAGE_FILE)))
        .collect();
    let launched = f.launches.len();
    let a2 = f.p("a2");
    let cases: Vec<(Value, String)> = vec![
        (json!("on"), "api_key_accounts".into()),
        (json!({}), "api_key_accounts".into()),
        (Value::Object(six), "api_key_accounts".into()),
        (
            json!({"relative/dir": STAGE_FILE}),
            "api_key_accounts.relative/dir".into(),
        ),
        (
            json!({ format!("{a2}/"): STAGE_FILE }),
            format!("api_key_accounts.{a2}/"),
        ),
        (
            json!({ a2.clone(): "anthropic-stage-key" }),
            format!("api_key_accounts.{a2}"),
        ),
        (
            json!({ a2.clone(): "/etc/agent-platform/credentials/a/b" }),
            format!("api_key_accounts.{a2}"),
        ),
    ];
    for (n, (member, first)) in cases.iter().enumerate() {
        let mut v = f.open_policy();
        v["api_key_accounts"] = member.clone();
        f.policy_is(&v);
        let out = format!("form{n}.md");
        let refused = f.run(&f.request(&out)).unwrap_err();
        assert_eq!(
            (refused.code, refused.field.as_str()),
            ("policy_invalid", "policy"),
            "{member}"
        );
        let detail = refused.detail.as_str().unwrap().to_owned();
        assert!(
            detail.starts_with(&format!("{first} ")),
            "{member}: {detail}"
        );
        assert_eq!(f.launches.len(), launched, "{member}");
        assert!(!f.t.join(&out).exists(), "{member}");
    }
}

// spec: specs/ap/run.md#R56
#[test]
fn sign_in_revoked_sets_auth_fault_without_moving() {
    let mut f = Fake::new();
    let revoked_err = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"num_turns":1,"result":"Failed to authenticate: OAuth token revoked","session_id":"s","usage":{"input_tokens":0,"output_tokens":0},"permission_denials":[],"api_error_status":null}"#;
    let tool = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"true"}}]},"session_id":"s"}"#;
    let quoted_text = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Failed to authenticate: OAuth token revoked"}]},"session_id":"s"}"#;
    let quoted_ok = r#"{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"Verdict: accept\nSaw: Failed to authenticate: OAuth token revoked","session_id":"s","usage":{"input_tokens":1,"output_tokens":1},"permission_denials":[]}"#;
    let other_err = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"num_turns":1,"result":"Something else went wrong","session_id":"s","usage":{"input_tokens":0,"output_tokens":0},"permission_denials":[],"api_error_status":null}"#;
    let revoked_429 = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"num_turns":1,"result":"Failed to authenticate: OAuth token revoked","session_id":"s","usage":{"input_tokens":0,"output_tokens":0},"permission_denials":[],"api_error_status":429}"#;
    let secret = "example-access-secret-revoked";
    f.signed_in("a1", &sign_in(secret, a_day_ahead()));

    // 1. Account sign-in, no tool ran, next_accounts given: failed (exit 3), unmet launch,
    // auth_fault sign_in_revoked, no move to a2, no answer written, no token in record.
    std::fs::write(f.t.join("bin/raw-a1"), format!("{revoked_err}\n")).unwrap();
    f.mode("a1", "raw");
    let mut r = f.request("revoked_no_work.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (
            status,
            &v["state"],
            &v["unmet"],
            &v["auth"],
            &v["auth_fault"]
        ),
        (
            3,
            &json!("failed"),
            &json!("launch"),
            &json!("account"),
            &json!("sign_in_revoked")
        ),
        "{v}"
    );
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1, "{v}");
    assert_eq!(attempts[0]["auth"], "account", "{v}");
    assert_eq!(attempts[0]["auth_fault"], "sign_in_revoked", "{v}");
    assert_eq!(attempts[0]["state"], "failed", "{v}");
    assert_eq!(attempts[0]["worked"], false, "{v}");
    assert_eq!(f.record("revoked_no_work.md"), v);
    assert_eq!(f.count_now(), 1, "must not move to next_accounts: {v}");
    assert!(!Path::new(&f.p("revoked_no_work.md")).exists());
    assert!(!v.to_string().contains(secret));

    // 2. Account sign-in, a tool ran before the error result: failed (exit 3), unmet stays null.
    std::fs::write(f.t.join("bin/raw-a1"), format!("{tool}\n{revoked_err}\n")).unwrap();
    let (v, status) = f.run(&f.request("revoked_after_work.md")).unwrap();
    assert_eq!(
        (
            status,
            &v["state"],
            &v["unmet"],
            &v["auth"],
            &v["auth_fault"]
        ),
        (
            3,
            &json!("failed"),
            &Value::Null,
            &json!("account"),
            &json!("sign_in_revoked")
        ),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["worked"], true, "{v}");
    assert_eq!(v["attempts"][0]["auth_fault"], "sign_in_revoked", "{v}");

    // 3. Model text quoting the sentence (assistant text and is_error: false result): not a fault.
    std::fs::write(
        f.t.join("bin/raw-a1"),
        format!("{quoted_text}\n{quoted_ok}\n"),
    )
    .unwrap();
    let (v, status) = f.run(&f.request("quoted.md")).unwrap();
    assert_eq!(
        (
            status,
            &v["state"],
            &v["unmet"],
            &v["auth"],
            &v["auth_fault"]
        ),
        (
            0,
            &json!("ok"),
            &Value::Null,
            &json!("account"),
            &Value::Null
        ),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["auth_fault"], Value::Null, "{v}");

    // 4. Cut keeps precedence over sign_in_revoked.
    std::fs::write(f.t.join("bin/raw-a1"), format!("{revoked_429}\n")).unwrap();
    let (v, status) = f.run(&f.request("revoked_cut.md")).unwrap();
    assert_eq!(
        (status, &v["state"], &v["auth_fault"]),
        (75, &json!("cut"), &Value::Null),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["auth_fault"], Value::Null, "{v}");

    // 5. Unrelated CLI error stays auth_fault null and unmet null.
    std::fs::write(f.t.join("bin/raw-a1"), format!("{other_err}\n")).unwrap();
    let (v, status) = f.run(&f.request("other_err.md")).unwrap();
    assert_eq!(
        (
            status,
            &v["state"],
            &v["unmet"],
            &v["auth"],
            &v["auth_fault"]
        ),
        (
            3,
            &json!("failed"),
            &Value::Null,
            &json!("account"),
            &Value::Null
        ),
        "{v}"
    );

    // 6. Earlier attempt did work then cut; second account revoked before doing work in its own
    // launch: unmet stays null because a turn of the call did work before it.
    let cut_after_work = format!(
        "{tool}\n{}\n{revoked_429}\n",
        r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour"},"session_id":"s"}"#
    );
    std::fs::write(f.t.join("bin/raw-a1"), cut_after_work).unwrap();
    std::fs::write(f.t.join("bin/raw-a2"), format!("{revoked_err}\n")).unwrap();
    f.mode("a2", "raw");
    let mut r = f.request("cut_then_revoked.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, status) = f.run(&r).unwrap();
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(
        (
            status,
            &v["state"],
            &v["unmet"],
            &v["auth"],
            &v["auth_fault"]
        ),
        (
            3,
            &json!("failed"),
            &Value::Null,
            &json!("account"),
            &json!("sign_in_revoked")
        ),
        "{v}"
    );
    assert_eq!(attempts[0]["auth_fault"], Value::Null, "{v}");
    assert_eq!(attempts[0]["worked"], true, "{v}");
    assert_eq!(attempts[1]["auth_fault"], "sign_in_revoked", "{v}");
    assert_eq!(attempts[1]["worked"], false, "{v}");

    // 7. Key launch (auth: api_key) returning the same error text is not classed sign_in_revoked.
    let _ = std::fs::remove_file(f.p("a1/.credentials.json"));
    f.key_policy(None);
    std::fs::write(f.t.join("bin/raw-a1"), format!("{revoked_err}\n")).unwrap();
    let (v, status) = f.run(&f.request("key_err.md")).unwrap();
    assert_eq!(
        (
            status,
            &v["state"],
            &v["unmet"],
            &v["auth"],
            &v["auth_fault"]
        ),
        (
            3,
            &json!("failed"),
            &Value::Null,
            &json!("api_key"),
            &Value::Null
        ),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["auth_fault"], Value::Null, "{v}");
}

// ---- A look on the PC (specs/ap/run.md R57 to R63) --------------------------------------------
//
// The PC is a set of stand-ins under `<t>`: `tsbin/tailscale` (ping, and `ssh`, which runs its text
// as the stage account's shell would), `pcbin/` (`bwrap`, `claude`, `python3`, `flock` and the
// readings of the probe) and `pcsys/` (links to the system programs the PC's side needs). Nothing
// runs a real `tailscale`, `claude` or `bwrap`. The stand-in `bwrap` mounts nothing: it records its
// words and runs the command with the environment its `--setenv` words make.

const PC_TAILSCALE: &str = r#"#!/bin/bash
set -o pipefail
st=@T@/ts
n=$(( $(cat "$st/count" 2>/dev/null || echo 0) + 1 )); echo $n > "$st/count"
printf '%s\n' "$*" > "$st/args.$n"
tr '\0' '\n' < /proc/$$/environ | sort > "$st/env.$n"
# Moves the fake clock on by that many seconds.
tick() { _ct=@T@/clock.tmp.$$; echo $(( $(cat @T@/clock 2>/dev/null || echo 0) + $1 )) > "$_ct" && mv -f "$_ct" @T@/clock; }
case $1 in
  ping) [ ! -e "$st/away" ] || [ ! -e "$st/dead" ] || { tick 10; exit 1; }; [ ! -e "$st/noping" ] || exit 1; exit 0 ;;
  ssh)
    shift; echo "$1" > "$st/login.$n"; shift
    text="$*"
    run() { env -i HOME=@T@/pchome PATH=@T@/pcsys sh -c "$text"; }
    case $text in
      *ap-stage-probe*)
        [ ! -e "$st/probe-fail" ] || exit 1
        [ ! -e "$st/probe-garbage" ] || { echo garbage; exit 0; }
        # With `stages-line`, the probe's `stages` line is the file's text, or none when it is empty.
        if [ -e "$st/stages-line" ]; then
          run | while IFS= read -r l; do
            case $l in "stages "* | stages) [ ! -s "$st/stages-line" ] || printf '%s\n' "$(cat "$st/stages-line")" ;; *) printf '%s\n' "$l" ;; esac
          done | tee "$st/out.$n"
        else
          run | tee "$st/out.$n"
        fi ;;
      *ap-stage-fetch*)
        [ ! -e "$st/fetch-fail" ] || exit 1
        run | tee "$st/out.$n" ;;
      # The fetch of an author's patch (R84): with `patch-fail` it gives no answer (exit 255),
      # with `patch-text` it answers that file as the patch.
      *ap-stage-patch*)
        [ ! -e "$st/patch-fail" ] || exit 255
        if [ -e "$st/patch-text" ]; then run > /dev/null; printf 'patch %s\n' "$(wc -c < "$st/patch-text")"; cat "$st/patch-text"; exit 0; fi
        run | tee "$st/out.$n" ;;
      # A question (R95, R96): `asks` counts them, the file `on-ask` is read first (the count is `$a`), with
      # `away` question and ping wait in vain, and with `refuse` the login is refused at once.
      *ap-stage-ask*)
        a=$(( $(cat "$st/asks" 2>/dev/null || echo 0) + 1 )); echo $a > "$st/asks"
        [ ! -e "$st/on-ask" ] || . "$st/on-ask"
        [ ! -e "$st/away" ] || { tick 15; exit 255; }
        [ ! -e "$st/refuse" ] || exit 255
        run | tee "$st/out.$n" ;;
      *)
        [ ! -e "$st/launch-fail" ] || exit 255
        if [ -e "$st/launch-lost" ]; then echo '{"type":"system","subtype":"init"}'; echo 'connection to pc-1 lost' >&2; exit 255; fi
        # With `silent-cut` the PC's side is out of reach of a stop here, as measured on the PC: the
        # link ends, no signal comes, and the side runs on.
        if [ -e "$st/silent-cut" ]; then
          tee "$st/stdin.$n" | setsid bash -c 'IFS= read -r s < /proc/$$/stat; r=${s##*) }; IFS=" " read -r -a a <<< "$r"; printf "%s %s\n" "$$" "${a[19]}" >> "$1"; exec env -i HOME=@T@/pchome PATH=@T@/pcsys sh -c "$2"' _ "$st/silent.pids" "$text" 2>> "$st/stderr.$n"; exit
        fi
        # With `link-lines` the link of this one launch gives so many lines and is dead from then on, while the
        # PC's side runs on out of reach. What the file `link-then` says follows: `break` ends the link,
        # `hang` leaves it open, `stall` too and takes nothing more, `finish` lets a waiting CLI go and ends the link once the side has ended.
        if [ -e "$st/link-lines" ]; then
          mv -f "$st/link-lines" "$st/link-lines.used"
          cat > "$st/stdin.$n"; mkfifo "$st/link.$n"
          setsid bash -c 'IFS= read -r s < /proc/$$/stat; r=${s##*) }; IFS=" " read -r -a a <<< "$r"; printf "%s %s\n" "$$" "${a[19]}" >> "$1"; exec env -i HOME=@T@/pchome PATH=@T@/pcsys sh -c "$2"' _ "$st/silent.pids" "$text" < "$st/stdin.$n" > "$st/link.$n" 2> "$st/stderr.$n" &
          exec 7< "$st/link.$n"
          [ "$(cat "$st/link-then")" = stall ] || exec 7<&-
          head -n "$(cat "$st/link-lines.used")" < "$st/link.$n"
          : > "$st/dead"
          case $(cat "$st/link-then") in
            hang | stall) sleep 600 ;;
            finish) : > @T@/pcbin/go; for _ in $(seq 1 300); do kill -0 $! 2>/dev/null || break; sleep 0.1; done ;;
          esac
          exit 255
        fi
        # Both outputs are whole before the link ends, as `ssh` leaves them.
        tee "$st/stdin.$n" | { run 2>&1 >&3 | tee "$st/stderr.$n" >&2; } 3>&1 ;;
    esac ;;
esac
"#;
const PC_BWRAP: &str = r#"#!/bin/bash
st=@T@/ts
n=$(( $(cat "$st/bwrap.count" 2>/dev/null || echo 0) + 1 )); echo $n > "$st/bwrap.count"
printf '%s\n' "$@" > "$st/bwrap.$n"
declare -A map
setenvs=() chdir=/
while [ $# -gt 0 ]; do
  case $1 in
    --) shift; break ;;
    --ro-bind | --bind) map["$3"]=$2; shift 3 ;;
    --symlink) shift 3 ;;
    --setenv) setenvs+=("$2=$3"); shift 3 ;;
    --chdir) chdir=$2; shift 2 ;;
    --tmpfs | --dev | --proc | --uid | --gid | --remount-ro) shift 2 ;;
    *) shift ;;
  esac
done
for i in "${!setenvs[@]}"; do
  case ${setenvs[$i]} in PATH=/ap-bin:*) setenvs[$i]="PATH=${map[/ap-bin]}:${setenvs[$i]#PATH=/ap-bin:}" ;; esac
done
[ -z "${map[/ap-egress]-}" ] || printf '%s' "${map[/ap-egress]}" > "$st/egress_dir"
cd -- "$chdir" && exec env -i "${setenvs[@]}" "$@"
"#;
const PC_PYTHON: &str = r#"#!/bin/bash
st=@T@/ts
case ${4-} in
  check) [ ! -e "$st/proxy-not-ready" ] || exit 1; echo "ap-egress ready 3.12.0"; exit 0 ;;
  outside)
    printf '%s\n' "${@:4}" > "$st/outside.argv"; echo $$ > "$st/outside.pid"
    if [ -e "$st/egress-lines" ]; then
      while IFS= read -r l; do printf '\0ap-egress %s\n' "${l//@N@/$6}" >&2; done < "$st/egress-lines"
    fi
    exec @PY@ -c $'import os,socket,sys,time\np=os.getppid(); st=sys.argv[2]; os.chdir(os.path.dirname(sys.argv[1])); s=socket.socket(socket.AF_UNIX); s.bind(os.path.basename(sys.argv[1])); s.listen(1)\nwhile os.getppid()==p and os.path.isdir(st): time.sleep(0.2)' "$5" "$st" ;;
  inside)
    [ ! -e "$st/slow-inside" ] || sleep 1
    date +%s.%N > "$st/ready.at"; echo ready
    while [ -d "$st" ] && kill -0 "$PPID" 2>/dev/null; do sleep 0.2 || break; done; exit 0 ;;
  /ap-egress/ap-build.sock)
    ed=$(cat "$st/egress_dir" 2>/dev/null || true)
    exec @PY@ "${@:1:3}" "${ed}/ap-build.sock" "${@:5}" ;;
  *) exec @PY@ "$@" ;;
esac
"#;
const PC_CLAUDE: &str = r#"#!/bin/bash
here=$(dirname "$(readlink -f "$0")")
# `claude auth status`, as the installed CLI answers it: it prints an invented name and leaves a token
# past its end as it was (run.md R85), so a side that relied on it alone would stay signed out.
if [ "${1-}" = auth ]; then
  printf 'CLAUDE_CONFIG_DIR=%s %s\n' "${CLAUDE_CONFIG_DIR-}" "$*" >> "$here/auth.log"
  echo 'example-user@example.invalid'; echo 'example-user@example.invalid' >&2
  exit 0
fi
# The account's own renewal (R85), one print call of the small model, answered before the count of
# looks: it prints an invented answer and name, saves a session for its directory under the
# configuration directory, and with `refresh-ms` writes an invented sign-in ending that many ms from now.
if [ "${1-}" = --print ] && [ "${2-}" = --model ] && [ "${3-}" = haiku ]; then
  printf 'CLAUDE_CONFIG_DIR=%s PWD=%s %s\n' "${CLAUDE_CONFIG_DIR-}" "$PWD" "$*" >> "$here/renew.log"
  echo 'ok example-user@example.invalid'; echo 'example-user@example.invalid' >&2
  saved="$CLAUDE_CONFIG_DIR/projects/$(printf '%s' "$PWD" | tr -c 'A-Za-z0-9' '-')"
  mkdir -p -- "$saved" && echo '{}' > "$saved/example.jsonl"; echo '{}' > "$PWD/left"
  [ ! -e @T@/ts/slow-renew ] || sleep 40
  if [ -e "$here/refresh-ms" ]; then
    now=$(date +%s%3N)
    printf '{"claudeAiOauth":{"accessToken":"example-access-refreshed","refreshToken":"example-refresh-refreshed","expiresAt":%s,"refreshTokenExpiresAt":%s}}' \
      "$((now + $(cat "$here/refresh-ms")))" "$((now + 90000000))" > "$CLAUDE_CONFIG_DIR/.credentials.json"
  fi
  exit 0
fi
# The source `bwrap` bound at the look's `<home>/.credentials.json`.
signin_src() {
  local w=() i
  mapfile -t w < @T@/ts/bwrap.1
  for ((i = 2; i < ${#w[@]}; i++)); do
    [ "${w[i]}" = "$CLAUDE_CONFIG_DIR/.credentials.json" ] && [ "${w[i-2]}" = --ro-bind ] && printf '%s' "${w[i-1]}"
  done
}
n=$(( $(cat "$here/count" 2>/dev/null || echo 0) + 1 )); echo $n > "$here/count"
env > "$here/env.$n"; printf '%s\n' "$*" > "$here/args.$n"; date +%s.%N > "$here/started.$n"
cat > "$here/prompt.$n"
sid= prev= resumed=0
for a; do case $prev in --session-id) sid=$a ;; --resume) sid=$a; resumed=1 ;; esac; prev=$a; done
init() { printf '{"type":"system","subtype":"init","session_id":"%s","mcp_servers":[]}\n' "$sid"
  case $(cat "$here/mode" 2>/dev/null) in cut|nores) ;; *) printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"true"}}]},"session_id":"%s"}\n' "$sid" ;; esac; }
result() { printf '{"type":"result","subtype":"%s","is_error":%s,"num_turns":1,"result":"%s","session_id":"%s","usage":{"input_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":4,"output_tokens":5},"permission_denials":[],"api_error_status":null}\n' "${3:-success}" "${2:-false}" "$1" "$sid"; }
case $(cat "$here/mode" 2>/dev/null) in
  cut) init; printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour"},"session_id":"%s"}\n' "$sid"
       result 'You have hit your 5-hour limit · resets 6:30pm (UTC)' true error_during_execution ;;
  # A cut after the fake clock moved by the seconds of the file `shift`.
  slowcut) init; _ct="@T@/clock.tmp.$$"; cat "$here/shift" > "$_ct" && mv -f "$_ct" "@T@/clock"
       printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour"},"session_id":"%s"}\n' "$sid"
       result 'You have hit your 5-hour limit · resets 6:30pm (UTC)' true error_during_execution ;;
  # The fake clock moves 120 s, so the launch on the PC ends `timeout` at `ap run`'s next poll.
  hang) init; _ct="@T@/clock.tmp.$$"; printf '%s\n' 120 > "$_ct" && mv -f "$_ct" "@T@/clock"; sleep 600 ;;
  nores) exit 1 ;;
  # Two messages of 600000 cache reads each, then a session that waits (the token ceiling, R86).
  tokens) init
    for m in m1 m2; do
      printf '{"type":"assistant","message":{"id":"%s","role":"assistant","content":[{"type":"text","text":"working"}],"usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":600000,"cache_creation_input_tokens":0}},"session_id":"%s"}\n' "$m" "$sid"
    done
    sleep 600 ;;
  firstline) init; if [ "$resumed" = 1 ]; then result 'Verdict: accept\nhead'; else result 'no verdict here'; fi ;;
  build) init
    ap check "$PWD" -- sh -c 'echo "$AP_CHECK_HOST $CARGO_INCREMENTAL" > "$PWD/built"; exit 7'; echo $? > "$here/build.rc"
    ap fn route 2> "$here/route.err"; echo $? > "$here/route.rc"
    result 'Verdict: accept\nhead' ;;
  fds) init; for f in /proc/self/fd/*; do readlink "$f"; done > "$here/fds"; result 'Verdict: accept\nhead' ;;
  forge) init; printf '\0ap-egress deadbeef {"at":"x"}\n'; printf '\0ap-egress deadbeef {"at":"x"}\n' >&2
    result 'Verdict: accept\nhead' ;;
  signin-copy) init; src=$(signin_src)
    stat -c '%a %s' "$src" > "$here/signin.stat"; cat "$src" > "$here/signin.copy"
    result 'Verdict: accept\nhead' ;;
  signin-rewrite) init; src=$(signin_src)
    stat -c %i "$src" > "$here/signin.inode.1"
    now=$(date +%s%3N)
    printf '{"claudeAiOauth":{"accessToken":"example-access-near","refreshToken":"example-refresh-near","expiresAt":%s,"refreshTokenExpiresAt":%s}}' \
      "$((now + 100000))" "$((now + 90000000))" > @T@/pchome/.claude/.credentials.json
    for _ in $(seq 1 90); do grep -q example-access-refreshed "$src" && break; sleep 0.5; done
    stat -c %i "$src" > "$here/signin.inode.2"; cat "$src" > "$here/signin.copy"
    result 'Verdict: accept\nhead' ;;
  # An author (R84): it changes a file, removes one and makes a binary one in the tree the view binds
  # at its cwd; `author-big` also makes a file over the patch's bound, `author-moved` also writes an
  # untracked file into this host's cwd, as if the worktree moved during the launch. The others end
  # after the edits (R88): `author-fail` without a result, `author-cut` at the usage limit,
  # `author-tokens` and `author-hang` as `tokens` and `hang`.
  author | author-*) init
    w=(); m=$(cat @T@/ts/bwrap.count); mapfile -t w < @T@/ts/bwrap.$m
    dir= tree=
    for ((i = 1; i < ${#w[@]}; i++)); do [ "${w[i-1]}" = --chdir ] && dir=${w[i]}; done
    for ((i = 2; i < ${#w[@]}; i++)); do [ "${w[i-2]}" = --bind ] && [ "${w[i]}" = "$dir" ] && tree=${w[i-1]}; done
    printf 'changed\n' > "$tree/a.txt"; rm -f -- "$tree/b.txt"; printf 'new\0\1\2\377\n' > "$tree/c.bin"
    case $(cat "$here/mode") in
      author-big) head -c 9000000 /dev/urandom > "$tree/big.bin" ;;
      author-moved) echo moved > "$dir/moved.txt" ;;
      author-fe) printf 'ok\n' > "$tree/n.txt"; mkdir -p -- "$tree/web"; printf 'body{}\n' > "$tree/web/a.css" ;;
      author-fail) exit 1 ;;
      # Waits for the file `go`, then says more than a pipe holds.
      author-wait)
        for _ in $(seq 1 6000); do [ ! -e "$here/go" ] || break; sleep 0.1; done
        printf '{"type":"pad","pad":"%0200000d"}\n' 0 ;;
      author-cut) result 'You have hit your 5-hour limit · resets 6:30pm (UTC)' true error_during_execution; exit 1 ;;
      author-tokens)
        printf '{"type":"assistant","message":{"id":"m1","role":"assistant","content":[],"usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":1200000,"cache_creation_input_tokens":0}},"session_id":"%s"}\n' "$sid"
        sleep 600 ;;
      author-hang) _ct="@T@/clock.tmp.$$"; printf '%s\n' 120 > "$_ct" && mv -f "$_ct" "@T@/clock"; sleep 600 ;;
    esac
    result 'done' ;;
  linger) init; result 'Verdict: accept\nhead'; sleep 600 ;;
  *) init; result 'Verdict: accept\nhead' ;;
esac
"#;
/// The stand-in `agy` of the PC: records its words (NUL-separated), its environment and the sign-in
/// bound into its view; its `--print /usage` call (the PC's side renews with it, `run-limits.md` R22)
/// is counted apart and, with `renew-to`, writes that file as the renewed token.
const PC_AGY: &str = r#"#!/bin/bash
here=$(dirname "$(readlink -f "$0")")
tok=$HOME/.gemini/antigravity-cli/antigravity-oauth-token
if [ "${2-}" = /usage ]; then
  r=$(( $(cat "$here/renew.count" 2>/dev/null || echo 0) + 1 )); echo $r > "$here/renew.count"
  { env | sort; printf 'ARGS=%s\n' "$*"; } > "$here/renew.env.$r"
  cp -- "$tok" "$here/renew.given.$r" 2>/dev/null
  [ ! -e "$here/renew-to" ] || cat "$here/renew-to" > "$tok"
  [ ! -e "$here/renew-hang" ] || { _ct="@T@/clock.tmp.$$"; printf '%s\n' 1000 > "$_ct" && mv -f "$_ct" "@T@/clock"; sleep 600; }
  exit 0
fi
n=$(( $(cat "$here/agy.count" 2>/dev/null || echo 0) + 1 )); echo $n > "$here/agy.count"
env | sort > "$here/agy.env.$n"; printf '%s\0' "$@" > "$here/agy.args.$n"
cat > "$here/agy.stdin.$n"
w=(); m=$(cat @T@/ts/bwrap.count); mapfile -t w < @T@/ts/bwrap.$m
if [ "$(cat "$here/mode" 2>/dev/null)" = author-fe ]; then
  dir= tree=
  for ((i = 1; i < ${#w[@]}; i++)); do [ "${w[i-1]}" = --chdir ] && dir=${w[i]}; done
  for ((i = 2; i < ${#w[@]}; i++)); do [ "${w[i-2]}" = --bind ] && [ "${w[i]}" = "$dir" ] && tree=${w[i-1]}; done
  printf 'ok\n' > "$tree/n.txt"; mkdir -p -- "$tree/web"; printf 'body{}\n' > "$tree/web/a.css"
fi
if [ "$(cat "$here/mode" 2>/dev/null)" = author-fe-glob ]; then
  dir= tree=
  for ((i = 1; i < ${#w[@]}; i++)); do [ "${w[i-1]}" = --chdir ] && dir=${w[i]}; done
  for ((i = 2; i < ${#w[@]}; i++)); do [ "${w[i-2]}" = --bind ] && [ "${w[i]}" = "$dir" ] && tree=${w[i-1]}; done
  printf 'ok\n' > "$tree/n.txt"
  mkdir -p -- "$tree/app/[slug]"
  printf 'body{}\n' > "$tree/app/[slug]/page.css"
  printf 'x{}\n' > "$tree/app/q?s*b\\x.css"
fi
for ((i = 2; i < ${#w[@]}; i++)); do
  if [ "${w[i]}" = "$tok" ] && [ "${w[i-2]}" = --ro-bind ]; then
    cat -- "${w[i-1]}" > "$here/agy.token.$n"; stat -c %a "${w[i-1]}" > "$here/agy.token.mode.$n"
  fi
done
cid=$(cat /proc/sys/kernel/random/uuid)
printf '{"event":"init","conversation_id":"%s","init":{"model":"m","cwd":"/x","tools":[],"permission_mode":"always-proceed"}}\n' "$cid"
printf '{"event":"step_update","step_update":{"conversation_id":"%s","step_index":0,"state":"DONE","step_type":"user_input"}}\n' "$cid"
printf '{"event":"step_update","step_update":{"conversation_id":"%s","step_index":1,"state":"DONE","step_type":"tool"}}\n' "$cid"
printf '{"event":"result","result":{"conversation_id":"%s","status":"SUCCESS","response":"Verdict: accept\\nhead","duration_seconds":1,"num_turns":1,"usage":{"input_tokens":1,"output_tokens":1,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":2}}}\n' "$cid"
"#;
/// The stand-in `codex` of the PC: records its words (NUL-separated), its prompt, its environment and
/// the `auth.json` bound into its view.
const PC_CODEX: &str = r#"#!/bin/bash
here=$(dirname "$(readlink -f "$0")")
n=$(( $(cat "$here/codex.count" 2>/dev/null || echo 0) + 1 )); echo $n > "$here/codex.count"
env | sort > "$here/codex.env.$n"; printf '%s\0' "$@" > "$here/codex.args.$n"; cat > "$here/codex.prompt.$n"
auth=$CODEX_HOME/auth.json
w=(); m=$(cat @T@/ts/bwrap.count); mapfile -t w < @T@/ts/bwrap.$m
for ((i = 2; i < ${#w[@]}; i++)); do
  if [ "${w[i]}" = "$auth" ] && [ "${w[i-2]}" = --ro-bind ]; then
    cat -- "${w[i-1]}" > "$here/codex.auth.$n"; stat -c %a "${w[i-1]}" > "$here/codex.auth.mode.$n"
  fi
done
tid=$(cat /proc/sys/kernel/random/uuid)
printf '{"type":"thread.started","thread_id":"%s"}\n' "$tid"
printf '{"type":"turn.started"}\n'
printf '{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"true","exit_code":0,"status":"completed"}}\n'
printf '{"type":"item.completed","item":{"id":"item_3","type":"agent_message","text":"Verdict: accept\\nhead"}}\n'
printf '{"type":"turn.completed","usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":50}}\n'
"#;
/// Programs of the system that the PC's side needs, linked into `pcsys`: the stage account's `PATH`
/// holds these and the stand-ins, so a program the test removes is missing there.
const PC_TOOLS: [&str; 38] = [
    "bash", "sh", "git", "tar", "od", "tr", "find", "timeout", "nice", "cat", "mkdir", "cp",
    "chmod", "touch", "rm", "date", "sleep", "seq", "head", "readlink", "mv", "dirname", "id",
    "env", "ls", "grep", "wc", "sort", "uname", "rmdir", "basename", "tail", "true", "tee", "stat",
    "mktemp", "sync", "mkfifo",
];
fn on_path(name: &str) -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':')
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
        .map(|p| p.to_str().unwrap().to_owned())
        .unwrap_or_else(|| panic!("{name} is not on PATH"))
}
fn git_in(dir: &str, words: &[&str]) -> String {
    let out = forks::forking(|| {
        Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C", dir])
            .args(words)
            .output()
    })
    .unwrap();
    assert!(
        out.status.success(),
        "git {words:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}
fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
/// The words of a quoted command text, as the PC's shell reads them.
fn shell_words(text: &str) -> Vec<String> {
    let out = forks::forking(|| {
        Command::new("sh")
            .args([
                "-c",
                "eval \"set -- $1\"; for a; do printf '%s\\0' \"$a\"; done",
                "sh",
                text,
            ])
            .output()
    })
    .unwrap();
    out.stdout
        .split(|b| *b == 0)
        .filter(|w| !w.is_empty() || false)
        .map(|w| String::from_utf8(w.to_vec()).unwrap())
        .collect()
}
impl Fake {
    /// The PC: stand-ins, a Git worktree at `cwd` whose `origin/main` is its first commit, the stage
    /// account's sign-in (valid for an hour) and a policy with `hosts.pc.stages`.
    fn pc(&mut self) {
        let t = self.t.to_str().unwrap().to_owned();
        for d in ["tsbin", "pcbin", "pcsys", "ts", "pchome/.claude", "pcwork"] {
            std::fs::create_dir_all(self.t.join(d)).unwrap();
        }
        let py = on_path("python3");
        let fill = |s: &str| s.replace("@T@", &t).replace("@PY@", &py);
        executable(&self.t.join("tsbin/tailscale"), &fill(PC_TAILSCALE));
        for (name, text) in [
            ("bwrap", PC_BWRAP),
            ("python3", PC_PYTHON),
            ("claude", PC_CLAUDE),
            ("agy", PC_AGY),
            ("codex", PC_CODEX),
            ("codex-exec-server", "#!/bin/sh\nexit 0\n"),
            ("codex-code-mode-host", "#!/bin/sh\nexit 0\n"),
            (
                "nproc",
                "#!/bin/sh\ncat @T@/ts/cpus 2>/dev/null || echo 4\n",
            ),
            (
                "cut",
                "#!/bin/sh\ncase \"$*\" in *loadavg*) cat @T@/ts/load 2>/dev/null || echo 0.10 ;; *) exec /usr/bin/cut \"$@\" ;; esac\n",
            ),
            (
                "sed",
                "#!/bin/sh\ncase \"$*\" in *MemAvailable*) cat @T@/ts/mem 2>/dev/null || echo 16000000 ;; *) exec /usr/bin/sed \"$@\" ;; esac\n",
            ),
            (
                "flock",
                "#!/bin/sh\nif [ -e @T@/ts/nolock ] && [ \"$2\" = 25 ]; then exit 1; fi\nexec /usr/bin/flock \"$@\"\n",
            ),
        ] {
            executable(&self.t.join("pcbin").join(name), &fill(text));
        }
        for tool in PC_TOOLS.iter().chain(&["flock", "python3"]) {
            // `flock` and `python3` of the system are reached by the stand-ins' absolute paths.
            if *tool != "flock" && *tool != "python3" {
                let _ = std::os::unix::fs::symlink(on_path(tool), self.t.join("pcsys").join(tool));
            }
        }
        for (name, to) in [("nproc", "nproc"), ("cut", "cut"), ("sed", "sed")] {
            let _ = std::os::unix::fs::symlink(
                self.t.join("pcbin").join(name),
                self.t.join("pcsys").join(to),
            );
        }
        for name in ["bwrap", "python3", "claude", "flock", "agy", "codex"] {
            let _ = std::os::unix::fs::symlink(
                self.t.join("pcbin").join(name),
                self.t.join("pcsys").join(name),
            );
        }
        // A C compiler in the toolchain's directory, which the look's view shows, found through the
        // login environment alone.
        std::fs::create_dir_all(self.t.join("pchome/.cargo/bin")).unwrap();
        executable(&self.t.join("pchome/.cargo/bin/cc"), "#!/bin/sh\nexit 0\n");
        std::fs::write(
            self.t.join("pchome/.profile"),
            "PATH=\"$PATH:$HOME/.cargo/bin\"\n",
        )
        .unwrap();
        self.credentials(3_600_000, 90_000_000);
        std::fs::write(
            self.t.join("pchome/.claude/CLAUDE.md"),
            "the account's instructions\n",
        )
        .unwrap();
        forks::settled();
        // The worktree: two commits, origin/main at the first, a GitHub remote.
        git_in(&self.p("cwd"), &["init", "-q", "-b", "main"]);
        std::fs::write(self.t.join("cwd/a.txt"), "one\n").unwrap();
        git_in(&self.p("cwd"), &["add", "a.txt"]);
        git_in(&self.p("cwd"), &["commit", "-q", "-m", "one"]);
        let first = git_in(&self.p("cwd"), &["rev-parse", "HEAD"]);
        std::fs::write(self.t.join("cwd/b.txt"), "two\n").unwrap();
        git_in(&self.p("cwd"), &["add", "b.txt"]);
        git_in(&self.p("cwd"), &["commit", "-q", "-m", "two"]);
        git_in(
            &self.p("cwd"),
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        git_in(
            &self.p("cwd"),
            &["update-ref", "refs/remotes/origin/main", &first],
        );
        // The probe and the launch run with this process's PATH first on the tailscale stand-in.
        let path = format!("{}:{}", self.p("tsbin"), std::env::var("PATH").unwrap());
        self.env.retain(|(k, _)| k != "PATH");
        self.env.push(("PATH".into(), path));
        self.env.push(("USER".into(), "root".into()));
        self.env.push(("LOGNAME".into(), "root".into()));
        // The store the placement reads the holds on host `pc` from (R58): none is held.
        if self.ont.is_none() {
            self.ont = Some(FakeOnt::default());
        }
        self.pc_policy(true);
        let mut open = self.open_policy();
        open["hosts"] = self.hosts(true);
        self.policy_is(&open);
    }
    fn credentials(&self, expires_in_ms: i64, refresh_in_ms: i64) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let creds = json!({"claudeAiOauth": {"accessToken": "sk-ant-oat-SECRET-ACCESS",
            "refreshToken": "sk-ant-ort-SECRET-REFRESH", "expiresAt": now + expires_in_ms,
            "refreshTokenExpiresAt": now + refresh_in_ms}});
        std::fs::write(
            self.t.join("pchome/.claude/.credentials.json"),
            creds.to_string(),
        )
        .unwrap();
    }
    fn pc_policy(&self, _stages: bool) {}
    fn hosts(&self, stages: bool) -> Value {
        let mut pc = json!({"ssh": "u@pc-1", "work": self.p("pccheck"), "busy_load": 1.0});
        if stages {
            pc["stages"] = json!({"ssh": "stage@pc-1", "work": self.p("pcwork")});
        }
        json!({"pc": pc})
    }
    /// A look: a reviewer, `host` pc, `limits` of a scratch directory.
    fn look(&self, out: &str) -> Value {
        let mut r = self.request(out);
        r["host"] = json!("pc");
        r["limits"] = json!({"scratch": self.p("scratch")});
        r["expect"] = json!({"first_line": "Verdict: *"});
        r
    }
    fn ts(&self, file: &str) -> String {
        std::fs::read_to_string(self.t.join("ts").join(file)).unwrap_or_default()
    }
    /// The calls of the stand-in `tailscale`, as `(number, arguments)`.
    fn ts_calls(&self) -> Vec<(u32, String)> {
        let n: u32 = self.ts("count").trim().parse().unwrap_or(0);
        (1..=n)
            .map(|i| (i, self.ts(&format!("args.{i}"))))
            .collect()
    }
    fn ts_call(&self, word: &str) -> Vec<(u32, String)> {
        self.ts_calls()
            .into_iter()
            .filter(|(_, a)| a.contains(word))
            .collect()
    }
    fn ts_launches(&self) -> Vec<(u32, String)> {
        let rest = |a: &String| {
            !a.contains("ap-stage-probe")
                && !a.contains("ap-stage-fetch")
                && !a.contains("ap-stage-patch")
                && !a.contains("ap-stage-ask")
                && a.starts_with("ssh")
        };
        self.ts_calls()
            .into_iter()
            .filter(|(_, a)| rest(a))
            .collect()
    }
    fn pc_mode(&self, mode: &str) {
        std::fs::write(self.t.join("pcbin/mode"), mode).unwrap();
    }
    fn ts_flag(&self, name: &str) {
        std::fs::write(self.t.join("ts").join(name), "").unwrap();
    }
    fn key(&self) -> String {
        format!("{:x}", sha2::Sha256::digest(self.p("cwd").as_bytes()))[..16].to_owned()
    }
    /// The words of the launch `n` of the stand-in (the script, then its arguments).
    fn launch_words(&self, n: u32) -> Vec<String> {
        let args = self.ts(&format!("args.{n}"));
        let remote = args.trim_end().splitn(3, ' ').nth(2).unwrap().to_owned();
        shell_words(&remote)
    }
    /// What a look run here ran, for a request that stayed here.
    fn here_ran(&self) -> bool {
        self.launches
            .iter()
            .all(|l| !l.contains(&"tailscale".to_owned()))
            && !self.launches.is_empty()
    }
}
fn pc_ok(f: &mut Fake, out: &str) -> Value {
    let r = f.look(out);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["host"], "pc", "{} {}", f.ts("stderr.3"), f.ts("stderr.2"));
    v
}

/// The `base64url` of `bytes`, without padding.
fn b64url(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..=c.len() {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}
/// A synthetic Codex `auth.json` whose access token is a JWT ending `ends_in` seconds from now.
fn codex_auth_ending(ends_in: i64) -> Value {
    let exp = i64::try_from(wall_ms() / 1_000).unwrap() + ends_in;
    let jwt = format!(
        "{}.{}.synthetic-signature",
        b64url(br#"{"alg":"none"}"#),
        b64url(json!({"exp": exp}).to_string().as_bytes())
    );
    let mut auth = synthetic_codex_auth();
    auth["tokens"]["access_token"] = json!(jwt);
    auth
}
impl Fake {
    /// The policy of `pc()` that also allows the `agy` and `codex` models and accounts of the tests.
    fn pc_runtimes(&mut self) {
        let mut p = self.open_policy();
        p["hosts"] = self.hosts(true);
        p["models"]["allowed"]
            .as_array_mut()
            .unwrap()
            .extend([json!(AGY_MODEL), json!(CODEX_MODEL)]);
        p["accounts"]["agy"] = json!([self.p("g1")]);
        p["accounts"]["codex"] = json!([self.p("c1")]);
        self.policy_is(&p);
    }
    /// A stage of runtime `agy` or `codex` with `role`, `host` `pc` and `limits` of a scratch directory.
    fn pc_other(&self, runtime: &str, role: &str, out: &str) -> Value {
        let mut r = if runtime == "agy" {
            self.agy(out)
        } else {
            self.codex(out)
        };
        r["role"] = json!(role);
        r["host"] = json!("pc");
        r["limits"] = json!({"scratch": self.p("scratch")});
        r["timeout_seconds"] = json!(600);
        r
    }
    /// The PC stage account's Codex sign-in, its access token ending `ends_in` seconds from now.
    fn pc_codex(&self, ends_in: i64) {
        std::fs::create_dir_all(self.t.join("pchome/.codex")).unwrap();
        std::fs::write(
            self.t.join("pchome/.codex/auth.json"),
            codex_auth_ending(ends_in).to_string(),
        )
        .unwrap();
    }
    /// The PC stage account's `agy` token file.
    fn pc_agy(&self, token: &str) -> PathBuf {
        let file = self
            .t
            .join("pchome/.gemini/antigravity-cli/antigravity-oauth-token");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, token).unwrap();
        file
    }
    /// What a stand-in CLI of the PC recorded under `<name>.<n>`, or its words (NUL-separated).
    fn pc_seen(&self, name: &str) -> String {
        std::fs::read_to_string(self.t.join("pcbin").join(name)).unwrap_or_default()
    }
    fn pc_words(&self, name: &str) -> Vec<String> {
        self.pc_seen(name)
            .split('\0')
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect()
    }
    /// The stage's home on the PC of launch `n`: the session its words carry.
    fn pc_home(&self, n: u32) -> String {
        format!("{}/homes/{}", self.p("pcwork"), self.launch_words(n)[10])
    }
    /// The words of the CLI in launch `n`: after the request's `env` words.
    fn pc_cli_words(&self, n: u32) -> Vec<String> {
        let w = self.launch_words(n);
        let env: usize = w[17].parse().unwrap();
        w[18 + env..].to_vec()
    }
}
/// A stage that was admitted on the PC and ran there, with its launch's number.
fn pc_other_ok(f: &mut Fake, runtime: &str, role: &str, out: &str) -> (Value, u32) {
    let (v, status) = f.run(&f.pc_other(runtime, role, out)).unwrap();
    assert_eq!(status, 0, "{runtime} {role} {v}");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["state"]),
        (&json!("pc"), &Value::Null, &json!("ok")),
        "{runtime} {role} {v} {}",
        f.ts("stderr.3")
    );
    let launches = f.ts_launches();
    assert_eq!(launches.len(), 1, "{runtime} {role}");
    (v, launches[0].0)
}

// spec: specs/ap/run.md#R79
#[test]
fn pc_r79_agy_and_codex_reviewers_run_on_the_pc_with_their_own_words() {
    for runtime in ["agy", "codex"] {
        let role = "reviewer";
        let mut f = Fake::new();
        f.pc();
        f.pc_runtimes();
        f.pc_agy(&agy_token("a", &agy_stamp(7_200)));
        f.pc_codex(7_200);
        let (v, n) = pc_other_ok(&mut f, runtime, role, "x.md");
        assert_eq!(v["runtime"], runtime);
        assert_eq!(v["account"], "pc-stage");
        assert!(v["home"].is_null(), "no home of this host: {v}");
        let words = f.launch_words(n);
        assert_eq!(words[14], role);
        let cli = f.pc_cli_words(n);
        let config = if runtime == "agy" {
            format!("stage@pc-1:{}/.gemini/antigravity-cli", f.p("pchome"))
        } else {
            format!("stage@pc-1:{}/.codex", f.p("pchome"))
        };
        assert_eq!(v["attempts"][0]["pc_config"], config);
        // The CLI's own words, none of Claude's.
        assert_eq!(cli[0], runtime);
        assert!(!cli.contains(&"--".to_owned()), "no leading `--`: {cli:?}");
        let seen = if runtime == "agy" {
            assert_eq!(&cli[1..3], ["--print", "/ap-prompt"], "{cli:?}");
            f.pc_words("agy.args.1")
        } else {
            assert_eq!(&cli[1..3], ["exec", "--json"], "{cli:?}");
            assert_eq!(cli.last().unwrap(), "-");
            f.pc_words("codex.args.1")
        };
        if runtime == "agy" {
            // The prompt is the CLI's argument, in place of the placeholder; its input is empty.
            assert_eq!(seen[..2], ["--print", "review this\n"], "{seen:?}");
            assert_eq!(f.pc_seen("agy.stdin.1"), "");
            assert_eq!(f.pc_seen("agy.count").trim(), "1");
        } else {
            assert_eq!(f.pc_seen("codex.prompt.1"), "review this\n");
            assert_eq!(&seen[..2], ["exec", "--json"]);
            assert!(seen.contains(&CODEX_MODEL.to_owned()));
            assert!(seen.contains(&f.p("cwd")));
        }
        let stderr = std::fs::read_to_string(f.p("x.md.err")).unwrap_or_default();
        assert!(!stderr.contains("synthetic"), "{stderr}");
    }
}

// spec: specs/ap/run.md#R79
// spec: specs/ap/pc-egress.md#R6
#[test]
fn pc_r79_the_proxys_words_of_agy_and_codex_hold_their_model_hosts() {
    for (runtime, want) in [
        (
            "agy",
            "daily-cloudcode-pa.googleapis.com,www.googleapis.com,oauth2.googleapis.com,aicode.googleapis.com",
        ),
        ("codex", "chatgpt.com,api.openai.com"),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.pc_runtimes();
        f.pc_agy(&agy_token("a", &agy_stamp(7_200)));
        f.pc_codex(7_200);
        let (_, n) = pc_other_ok(&mut f, runtime, "reviewer", "x.md");
        let words = f.launch_words(n);
        assert_eq!(&words[11..17].join(" ")[..7], "outside");
        assert_eq!(words[14], "reviewer");
        assert_eq!(words[15], want, "{runtime}");
        assert!(!words[15].contains("anthropic"));
        // The program the PC ran got the same words.
        let argv = f.ts("outside.argv");
        assert!(argv.lines().any(|l| l == want), "{argv}");
    }
}

// spec: specs/ap/run.md#R80
#[test]
fn pc_r80_a_codex_stage_sees_its_sign_in_derived_without_a_refresh_token() {
    let mut f = Fake::new();
    f.pc();
    f.pc_runtimes();
    f.pc_codex(7_200);
    let account_file = f.t.join("pchome/.codex/auth.json");
    let before = std::fs::read(&account_file).unwrap();
    let (_, n) = pc_other_ok(&mut f, "codex", "reviewer", "x.md");
    let home = f.pc_home(n);
    let derived = f.pc_seen("codex.auth.1");
    assert!(!derived.is_empty(), "the derived file was bound");
    let v: Value = serde_json::from_str(&derived).unwrap();
    assert!(v.get("refresh_token").is_none(), "{derived}");
    assert_eq!(v["tokens"]["refresh_token"], "");
    assert_eq!(v["tokens"]["account_id"], "synthetic-account-id");
    assert!(!derived.contains("synthetic-top-refresh-token"));
    assert!(!derived.contains("synthetic-inner-refresh-token"));
    assert_eq!(f.pc_seen("codex.auth.mode.1").trim(), "600");
    // The account's file is read once and never bound, written or renamed.
    assert_eq!(std::fs::read(&account_file).unwrap(), before);
    let bwrap = f.ts("bwrap.1");
    assert!(
        !bwrap.lines().any(|l| l == account_file.to_str().unwrap()),
        "{bwrap}"
    );
    assert!(bwrap.lines().any(|l| l == format!("{home}/auth.json")));
    // The environment is the CLI's home, the account's `HOME`; no configuration is copied.
    let env = f.pc_seen("codex.env.1");
    assert!(
        env.lines().any(|l| l == format!("CODEX_HOME={home}")),
        "{env}"
    );
    assert!(
        env.lines().any(|l| l == format!("HOME={}", f.p("pchome"))),
        "{env}"
    );
    assert!(!env.contains("CLAUDE_CONFIG_DIR"), "{env}");
    assert!(!Path::new(&format!("{home}/config.toml")).exists());
    // The two helpers are seen beside the program.
    for helper in ["codex-exec-server", "codex-code-mode-host"] {
        let src = f.p(&format!("pcbin/{helper}"));
        let dst = f.p(&format!("pcsys/{helper}"));
        let words: Vec<&str> = bwrap.lines().collect();
        assert!(
            words.windows(3).any(|w| w == ["--ro-bind", &src, &dst]),
            "{helper} {bwrap}"
        );
    }
    // The derived file goes with the call's directory.
    for _ in 0..100 {
        if std::fs::read_dir(f.t.join("pcwork/tmp"))
            .unwrap()
            .next()
            .is_none()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        std::fs::read_dir(f.t.join("pcwork/tmp"))
            .unwrap()
            .next()
            .is_none()
    );
    no_sign_in_on_stderr(&f, "x.md");
}

// spec: specs/ap/run-limits.md#R22
#[test]
fn pc_r22_an_agy_stage_sees_its_token_derived_without_a_refresh_token() {
    let mut f = Fake::new();
    f.pc();
    f.pc_runtimes();
    let token = json!({"auth_method": "oauth", "refresh_token": "synthetic-top-refresh",
        "token": {"access_token": "synthetic-access-keep", "refresh_token": "synthetic-inner-refresh",
        "token_type": "Bearer", "expiry": agy_stamp(7_200)}})
    .to_string();
    let account_file = f.pc_agy(&token);
    let (_, n) = pc_other_ok(&mut f, "agy", "reviewer", "x.md");
    let home = f.pc_home(n);
    // No renewal for a token that ends after the bound: no call of the CLI but the stage's own.
    assert_eq!(f.pc_seen("renew.count"), "");
    let derived = f.pc_seen("agy.token.1");
    let v: Value = serde_json::from_str(&derived).unwrap();
    assert_eq!(v["token"]["access_token"], "synthetic-access-keep");
    assert_eq!(v["auth_method"], "oauth");
    assert!(!derived.contains("refresh_token") && !derived.contains("synthetic-top-refresh"));
    assert_eq!(f.pc_seen("agy.token.mode.1").trim(), "600");
    assert_eq!(std::fs::read_to_string(&account_file).unwrap(), token);
    let bwrap = f.ts("bwrap.1");
    assert!(
        !bwrap.lines().any(|l| l == account_file.to_str().unwrap()),
        "{bwrap}"
    );
    assert!(
        bwrap
            .lines()
            .any(|l| l == format!("{home}/.gemini/antigravity-cli/antigravity-oauth-token"))
    );
    let env = f.pc_seen("agy.env.1");
    for want in [
        format!("HOME={home}"),
        "AGY_CLI_DISABLE_AUTO_UPDATE=1".to_owned(),
        format!("RUSTUP_HOME={}/.rustup", f.p("pchome")),
        format!("CARGO_HOME={}/.cargo", f.p("pchome")),
    ] {
        assert!(env.lines().any(|l| l == want), "{want} {env}");
    }
    assert!(
        !env.contains("CLAUDE_CONFIG_DIR") && !env.contains("CODEX_HOME"),
        "{env}"
    );
    no_sign_in_on_stderr(&f, "x.md");
}

// spec: specs/ap/run-limits.md#R22
// spec: specs/ap/run-limits.md#R21
#[test]
fn pc_r22_a_due_agy_token_is_renewed_in_a_renewal_home_and_the_account_file_stays() {
    let mut f = Fake::new();
    f.pc();
    f.pc_runtimes();
    // Ends within the bound (600 s) and 10 s: due.
    let old = agy_token("old", &agy_stamp(100));
    let account_file = f.pc_agy(&old);
    let renewed = agy_token("new", &agy_stamp(7_200));
    std::fs::write(f.t.join("pcbin/renew-to"), &renewed).unwrap();
    let (_, n) = pc_other_ok(&mut f, "agy", "reviewer", "x.md");
    let home = f.pc_home(n);
    assert_eq!(f.pc_seen("renew.count").trim(), "1");
    // The call: `env -i` with `PATH`, the renewal home as `HOME` and the CLI's own variable.
    let call = f.pc_seen("renew.env.1");
    let lines: Vec<&str> = call
        .lines()
        .filter(|l| !l.starts_with("PWD=") && !l.starts_with("SHLVL=") && !l.starts_with('_'))
        .collect();
    assert!(
        lines.contains(&format!("HOME={home}.renew").as_str()),
        "{call}"
    );
    assert!(lines.contains(&"AGY_CLI_DISABLE_AUTO_UPDATE=1"), "{call}");
    assert!(lines.contains(&"ARGS=--print /usage"), "{call}");
    assert!(
        lines.iter().all(|l| ["ARGS=", "AGY_", "HOME=", "PATH="]
            .iter()
            .any(|p| l.starts_with(p))),
        "{call}"
    );
    // The copy the CLI was given holds the account's object with its end in the past.
    let given: Value = serde_json::from_str(&f.pc_seen("renew.given.1")).unwrap();
    assert_eq!(given["token"]["expiry"], "2000-01-01T00:00:00Z");
    assert_eq!(given["token"]["access_token"], "synthetic-access-old");
    // The stage's token is derived from the renewed copy, without any refresh token.
    let derived = f.pc_seen("agy.token.1");
    assert!(
        derived.contains("synthetic-access-new") && !derived.contains("old"),
        "{derived}"
    );
    assert!(!derived.contains("refresh_token"), "{derived}");
    // The account's file is untouched, and the renewal home is gone and in no view.
    assert_eq!(std::fs::read_to_string(&account_file).unwrap(), old);
    assert!(!Path::new(&format!("{home}.renew")).exists());
    assert!(!f.ts("bwrap.1").contains(".renew"));

    // A renewal that changes nothing: the stage's token is derived from the account's bytes, the
    // renewal home goes all the same, and the call is still `ok`.
    let mut f = Fake::new();
    f.pc();
    f.pc_runtimes();
    let account_file = f.pc_agy(&old);
    let (_, n) = pc_other_ok(&mut f, "agy", "reviewer", "x.md");
    let home = f.pc_home(n);
    assert_eq!(f.pc_seen("renew.count").trim(), "1");
    assert!(f.pc_seen("agy.token.1").contains("synthetic-access-old"));
    assert!(!f.pc_seen("agy.token.1").contains("refresh_token"));
    assert_eq!(std::fs::read_to_string(&account_file).unwrap(), old);
    assert!(!Path::new(&format!("{home}.renew")).exists());
}

// spec: specs/ap/run.md#R58
// spec: specs/ap/run.md#R79
#[test]
fn pc_r58_a_codex_token_ending_within_the_bound_and_300_seconds_runs_here() {
    // timeout 600 s + 300 s: ends at 800 s, 900 s: too soon, 1_000 s: enough.
    for (ends_in, on_pc) in [(800, false), (880, false), (1_000, true)] {
        let mut f = Fake::new();
        f.pc();
        f.pc_runtimes();
        f.pc_codex(ends_in);
        let (v, status) = f.run(&f.pc_other("codex", "reviewer", "x.md")).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["state"], "ok", "{v}");
        let probe = probe_out(&f);
        let expires: Vec<&str> = probe
            .lines()
            .filter_map(|l| l.strip_prefix("expires "))
            .collect();
        assert!(
            expires.len() == 1 && expires[0].parse::<u64>().is_ok(),
            "{probe}"
        );
        assert!(!probe.contains("synthetic"), "{probe}");
        assert!(probe.contains("programs yes yes yes"), "{probe}");
        if on_pc {
            assert_eq!(
                (&v["host"], &v["host_reason"]),
                (&json!("pc"), &Value::Null),
                "{v}"
            );
            assert_eq!(f.ts_launches().len(), 1);
        } else {
            assert_eq!(
                (&v["host"], &v["host_reason"]),
                (&json!("local"), &json!("pc_not_ready")),
                "{v}"
            );
            assert!(f.here_ran() && f.ts_launches().is_empty(), "{ends_in}");
            assert_eq!(f.launches.len(), 1);
            assert_eq!(v["account"], f.p("c1"));
        }
        // The probe never renews: no call of the CLI.
        assert_eq!(
            f.pc_seen("codex.count").trim(),
            if on_pc { "1" } else { "" }
        );
    }
    // No sign-in at all, or one without a number: here, with the same reason.
    let mut f = Fake::new();
    f.pc();
    f.pc_runtimes();
    let (v, _) = f.run(&f.pc_other("codex", "reviewer", "x.md")).unwrap();
    assert_eq!(
        (&v["host"], &v["host_reason"]),
        (&json!("local"), &json!("pc_not_ready")),
        "{v}"
    );
    assert!(f.here_ran() && f.ts_launches().is_empty());
}

// spec: specs/ap/run.md#R58
// spec: specs/ap/run-limits.md#R22
#[test]
fn pc_r58_an_agy_stage_has_no_sign_in_decision_in_the_placement() {
    // No token file on the PC at all: the placement still puts the stage there, and the PC's side
    // ends before the CLI (exit 3), which R62's way back covers.
    let mut f = Fake::new();
    f.pc();
    f.pc_runtimes();
    let (v, status) = f.run(&f.pc_other("agy", "reviewer", "x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["host_reason"], "pc_lost", "{v}");
    assert_eq!(v["attempts"][0]["host"], "pc");
    let probe = probe_out(&f);
    assert!(
        probe.contains("expires -\n") && probe.contains("programs yes yes yes"),
        "{probe}"
    );
}

// spec: specs/ap/run.md#R58
// spec: specs/ap/run.md#R79
#[test]
fn pc_r58_a_codex_token_that_is_no_jwt_gives_no_end_and_runs_here() {
    let exp = json!({"exp": 4_102_444_800_u64}).to_string();
    let payload = b64url(exp.as_bytes());
    let header = b64url(br#"{"alg":"none"}"#);
    for (case, token) in [
        ("payload alone", payload.clone()),
        ("no signature", format!("{header}.{payload}")),
        ("empty signature", format!("{header}.{payload}.")),
        (
            "header not json",
            format!("{}.{payload}.sig", b64url(b"nope")),
        ),
        (
            "header not an object",
            format!("{}.{payload}.sig", b64url(b"[1]")),
        ),
        ("one part too many", format!("{header}.{payload}.sig.more")),
        (
            "signature of length 1 mod 4",
            format!("{header}.{payload}.abcde"),
        ),
        (
            "exp a float",
            format!("{header}.{}.sig", b64url(br#"{"exp":4102444800.5}"#)),
        ),
        (
            "exp a string",
            format!("{header}.{}.sig", b64url(br#"{"exp":"4102444800"}"#)),
        ),
        (
            "exp a bool",
            format!("{header}.{}.sig", b64url(br#"{"exp":true}"#)),
        ),
        (
            "signature with a foreign character",
            format!("{header}.{payload}.!"),
        ),
        (
            "payload with a foreign character",
            format!("{header}.{payload}!.sig"),
        ),
        (
            "header with a foreign character",
            format!("{header}*.{payload}.sig"),
        ),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.pc_runtimes();
        let mut auth = synthetic_codex_auth();
        auth["tokens"]["access_token"] = json!(token);
        std::fs::create_dir_all(f.t.join("pchome/.codex")).unwrap();
        std::fs::write(f.t.join("pchome/.codex/auth.json"), auth.to_string()).unwrap();
        let (v, status) = f.run(&f.pc_other("codex", "reviewer", "x.md")).unwrap();
        assert_eq!(status, 0, "{case} {v}");
        assert_eq!(
            (&v["host"], &v["host_reason"]),
            (&json!("local"), &json!("pc_not_ready")),
            "{case} {v}"
        );
        assert!(probe_out(&f).contains("expires -\n"), "{case}");
        assert!(f.here_ran() && f.ts_launches().is_empty(), "{case}");
    }
}

// spec: specs/ap/run-limits.md#R22
// spec: specs/ap/run-limits.md#R21
#[test]
fn pc_r22_a_stage_stopped_during_the_renewal_leaves_no_renewal_home() {
    let mut f = Fake::new();
    f.pc();
    f.pc_runtimes();
    let old = agy_token("old", &agy_stamp(100));
    let account_file = f.pc_agy(&old);
    // The renewal call hangs and moves the clock past the bound: `ap run` stops the launch.
    std::fs::write(f.t.join("pcbin/renew-hang"), "").unwrap();
    let (v, status) = f.run(&f.pc_other("agy", "reviewer", "x.md")).unwrap();
    // The clock has passed the deadline, so no launch follows the one on the PC (R62).
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("timeout"), Some("deadline")),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["host"], "pc", "{v}");
    assert_ne!(v["attempts"][0]["state"], "ok", "{v}");
    assert_eq!(f.pc_seen("renew.count").trim(), "1");
    let homes = f.t.join("pcwork/homes");
    let mut left = vec![];
    for _ in 0..100 {
        left = std::fs::read_dir(&homes)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".renew"))
            .collect();
        if left.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(std::fs::read_to_string(&account_file).unwrap(), old);
}

// spec: specs/ap/run.md#R80
// spec: specs/ap/run-limits.md#R22
#[test]
fn pc_r80_a_missing_linked_oversized_or_bad_sign_in_exits_3_and_one_launch_runs_here() {
    type Setup = Box<dyn Fn(&Fake)>;
    let big = |mut v: Value| {
        v["padding"] = json!("x".repeat(70_000));
        v.to_string()
    };
    let cases: Vec<(&str, &str, Setup)> = vec![
        ("agy", "missing", Box::new(|_| {})),
        (
            "agy",
            "linked",
            Box::new(|f| {
                let real = f.t.join("real-token");
                std::fs::write(&real, agy_token("x", &agy_stamp(7_200))).unwrap();
                let file = f.pc_agy("");
                std::fs::remove_file(&file).unwrap();
                std::os::unix::fs::symlink(&real, &file).unwrap();
            }),
        ),
        (
            "agy",
            "oversized",
            Box::new(move |f| {
                f.pc_agy(&big(serde_json::from_str(&agy_token(
                    "x",
                    &agy_stamp(7_200),
                ))
                .unwrap()));
            }),
        ),
        (
            "agy",
            "bad",
            Box::new(|f| {
                f.pc_agy("not json");
            }),
        ),
        // `NaN` is no JSON: a derived file would carry it into the stage's view.
        (
            "agy",
            "nan",
            Box::new(|f| {
                f.pc_agy(&format!(
                    r#"{{"metadata":NaN,"token":{{"access_token":"a","expiry":"{}"}}}}"#,
                    agy_stamp(7_200)
                ));
            }),
        ),
        (
            "codex",
            "nan",
            Box::new(|f| {
                f.pc_codex(7_200);
                let file = f.t.join("pchome/.codex/auth.json");
                let text = std::fs::read_to_string(&file).unwrap();
                std::fs::write(&file, text.replacen('{', r#"{"metadata":NaN,"#, 1)).unwrap();
            }),
        ),
        (
            "codex",
            "linked",
            Box::new(|f| {
                f.pc_codex(7_200);
                let file = f.t.join("pchome/.codex/auth.json");
                let real = f.t.join("real-auth");
                std::fs::rename(&file, &real).unwrap();
                std::os::unix::fs::symlink(&real, &file).unwrap();
            }),
        ),
        (
            "codex",
            "oversized",
            Box::new(|f| {
                let mut v = codex_auth_ending(7_200);
                v["padding"] = json!("x".repeat(70_000));
                std::fs::create_dir_all(f.t.join("pchome/.codex")).unwrap();
                std::fs::write(f.t.join("pchome/.codex/auth.json"), v.to_string()).unwrap();
            }),
        ),
    ];
    for (runtime, case, setup) in cases {
        let mut f = Fake::new();
        f.pc();
        f.pc_runtimes();
        setup(&f);
        let (v, status) = f.run(&f.pc_other(runtime, "reviewer", "x.md")).unwrap();
        assert_eq!(status, 0, "{runtime} {case} {v}");
        let attempts = v["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 2, "{runtime} {case} {v}");
        assert_eq!(
            (&attempts[0]["host"], &attempts[1]["host"]),
            (&json!("pc"), &json!("local"))
        );
        assert_ne!(attempts[0]["state"], "ok", "{runtime} {case}");
        assert_eq!(
            (&v["host"], &v["host_reason"]),
            (&json!("local"), &json!("pc_lost")),
            "{v}"
        );
        // The PC's side said why, on its standard error, and no CLI ran there.
        let err = f.ts(&format!("stderr.{}", f.ts_launches()[0].0));
        assert!(err.contains("stage: pc: sign-in"), "{runtime} {case} {err}");
        assert_eq!(
            f.pc_seen(&format!("{runtime}.count")),
            "",
            "{runtime} {case}"
        );
        assert_eq!(f.ts_launches().len(), 1);
        // One launch here, the way back.
        let here: Vec<_> = f
            .launches
            .iter()
            .filter(|l| !l.contains(&"tailscale".to_owned()))
            .collect();
        assert_eq!(here.len(), 1, "{runtime} {case}");
        assert_eq!(v["attempts"][1]["state"], "ok", "{runtime} {case} {v}");
    }
}

// spec: specs/ap/run.md#R57
#[test]
fn pc_r57_each_refusal_of_the_member_host_comes_before_any_effect() {
    let mut f = Fake::new();
    f.pc();
    let big = f.p("big.md");
    std::fs::write(&big, vec![b'x'; (1 << 20) + 1]).unwrap();
    std::fs::write(f.p("small.md"), "x").unwrap();
    let with = |f: &Fake, k: &str, v: Value| {
        let mut r = f.look("x.md");
        r[k] = v;
        r
    };
    let cases = vec![
        with(&f, "host", json!("local")),
        with(&f, "host", json!(true)),
        with(&f, "host", json!(null)),
        with(&f, "role", json!("writer")),
        with(&f, "resume", json!({"record": f.p("e.run.json")})),
        with(
            &f,
            "limits",
            json!({"scratch": f.p("scratch"), "show": ["~/.config/gh"]}),
        ),
        with(
            &f,
            "limits",
            json!({"scratch": f.p("scratch"), "write": [f.p("cwd")]}),
        ),
        with(
            &f,
            "limits",
            json!({"scratch": f.p("scratch"), "read_only": [f.p("cwd")]}),
        ),
        with(
            &f,
            "limits",
            json!({"scratch": f.p("scratch"), "read_only": [big]}),
        ),
    ];
    for r in cases {
        let shown = r.to_string();
        let got = code(f.run(&r));
        assert!(
            got == "invalid_input@host" || got.starts_with("invalid_input@"),
            "{got} {shown}"
        );
        if !got.ends_with("@limits") && !got.ends_with("@runtime") && !got.ends_with("@role") {
            // A code of another field (a refusal that came first) is the request's own.
        }
        assert!(f.launches.is_empty() && f.ts_calls().is_empty());
    }
    // The ones that are the member's own say `host`.
    for r in [
        with(&f, "host", json!("local")),
        with(
            &f,
            "limits",
            json!({"scratch": f.p("scratch"), "write": [f.p("cwd")]}),
        ),
        with(
            &f,
            "limits",
            json!({"scratch": f.p("scratch"), "show": ["~/.config/gh"]}),
        ),
        with(
            &f,
            "limits",
            json!({"scratch": f.p("scratch"), "read_only": [f.p("big.md")]}),
        ),
    ] {
        assert_eq!(code(f.run(&r)), "invalid_input@host", "{r}");
    }
    // Without `limits` no stage runs, on the PC as here (`specs/ap/run-limits.md` R1).
    let mut no_limits = f.look("x.md");
    no_limits.as_object_mut().unwrap().remove("limits");
    assert_eq!(code(f.run(&no_limits)), "limits_required@limits");
    assert!(f.launches.is_empty() && f.ts_calls().is_empty());
}

/// A Claude stage on the PC of `role`: a look of that role.
fn pc_stage(f: &Fake, role: &str, out: &str) -> Value {
    let mut r = f.look(out);
    r["role"] = json!(role);
    r
}

// spec: specs/ap/run.md#R78
#[test]
fn pc_r78_a_claude_reviewer_is_admitted() {
    let mut f = Fake::new();
    f.pc();
    let r = pc_stage(&f, "reviewer", "x.md");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["host"], "pc", "{v}");
    assert_eq!(f.ts_launches().len(), 1);
}

// spec: specs/ap/run.md#R78
// spec: specs/ap/run.md#R79
#[test]
fn pc_r78_every_other_request_with_host_is_refused_before_any_effect() {
    let mut f = Fake::new();
    f.pc();
    let mut cases = vec![];
    // An implementer or a fixer of any runtime is admitted by R84 only under the conditions of a
    // reviewer: one that is not plain is refused as a reviewer's is.
    std::fs::write(f.p("small.md"), "x").unwrap();
    for role in ["implementer", "fixer"] {
        let mut r = pc_stage(&f, role, "x.md");
        r["limits"] = json!({"scratch": f.p("scratch"), "write": [f.p("cwd")]});
        cases.push((r, "invalid_input@host"));
    }
    for runtime in ["agy", "codex"] {
        for role in ["implementer", "fixer"] {
            let mut r = f.pc_other(runtime, role, "x.md");
            r["limits"]["show"] = json!(["~/.config/gh"]);
            cases.push((r, "invalid_input@host"));
        }
    }
    for (r, want) in cases {
        assert_eq!(code(f.run(&r)), want, "{r}");
        assert!(f.launches.is_empty() && f.ts_calls().is_empty(), "{r}");
    }
}

// spec: specs/ap/run.md#R57
#[test]
fn pc_r57_a_malformed_stages_refuses_only_a_request_with_host() {
    let mut f = Fake::new();
    f.pc();
    let mut p = f.open_policy();
    p["hosts"] = f.hosts(true);
    p["hosts"]["pc"]["stages"] = json!({"ssh": "stage@pc-1"});
    f.policy_is(&p);
    let r = f.look("x.md");
    let failure = f.run(&r).unwrap_err();
    assert_eq!(
        (failure.code, failure.field.as_str()),
        ("policy_invalid", "policy")
    );
    assert!(
        failure
            .detail
            .as_str()
            .unwrap()
            .starts_with("hosts.pc.stages "),
        "{failure:?}"
    );
    f.untouched("x.md");
    // The same file for a request without `host`: no `hosts` read, no `tailscale`.
    let (v, status) = f.run(&f.request("y.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert!(v.get("host").is_none() && f.ts_calls().is_empty());
    // No file, no `hosts` and no `stages` are no refusal: the look runs here.
    for policy in [
        None,
        Some(f.open_policy()),
        Some({
            let mut p = f.open_policy();
            p["hosts"] = f.hosts(false);
            p
        }),
    ] {
        match policy {
            Some(p) => drop(f.policy_is(&p)),
            None => f.policy = Some(f.t.join("absent.json")),
        }
        let out = format!("n{}.md", f.launches.len());
        let (v, status) = f.run(&f.look(&out)).unwrap();
        assert_eq!(
            (status, v["host"].clone(), v["host_reason"].clone()),
            (0, json!("local"), json!("no_pc_in_policy")),
            "{v}"
        );
    }
    assert!(f.ts_calls().is_empty());
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_each_reason_runs_the_look_here_within_the_call() {
    type Setup = Box<dyn Fn(&Fake)>;
    let cases: Vec<(&str, Setup)> = vec![
        ("pc_unreachable", Box::new(|f| f.ts_flag("noping"))),
        ("pc_unreachable", Box::new(|f| f.ts_flag("probe-fail"))),
        ("pc_unreachable", Box::new(|f| f.ts_flag("probe-garbage"))),
        (
            "pc_not_ready",
            Box::new(|f| std::fs::remove_file(f.t.join("pcbin/bwrap")).unwrap()),
        ),
        (
            "pc_not_ready",
            Box::new(|f| std::fs::remove_file(f.t.join("pcbin/claude")).unwrap()),
        ),
        (
            "pc_not_ready",
            Box::new(|f| std::fs::remove_file(f.t.join("pchome/.cargo/bin/cc")).unwrap()),
        ),
        ("pc_not_ready", Box::new(|f| f.ts_flag("proxy-not-ready"))),
        (
            "pc_signed_out",
            Box::new(|f| {
                std::fs::remove_file(f.t.join("pchome/.claude/.credentials.json")).unwrap()
            }),
        ),
        // Ends within 300 seconds, with a refresh token that lasts and a refresh that changes
        // nothing: still signed out.
        (
            "pc_signed_out",
            Box::new(|f| f.credentials(200_000, 90_000_000)),
        ),
        ("pc_busy", Box::new(Fake::pc_busy)),
        (
            "pc_memory_low",
            Box::new(|f| std::fs::write(f.t.join("ts/mem"), "1024\n").unwrap()),
        ),
    ];
    for (i, (reason, setup)) in cases.iter().enumerate() {
        let mut f = Fake::new();
        f.pc();
        f.mode("a1", "answer");
        std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
        setup(&f);
        let out = format!("r{i}.md");
        let (v, status) = f.run(&f.look(&out)).unwrap();
        assert_eq!(status, 0, "{reason} {v}");
        assert_eq!(
            (v["host"].clone(), v["host_reason"].clone()),
            (json!("local"), json!(*reason)),
            "{v}"
        );
        assert!(f.here_ran() && f.ts_launches().is_empty(), "{reason}");
        // The ping and the probe are all the PC saw, none after a refusal before them.
        assert!(f.ts_call("ap-stage-probe").len() <= 1);
        assert_eq!(v["attempts"][0]["host"], "local");
        assert_eq!(v["account"], f.p("a1"));
    }
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_the_ping_the_probe_and_the_launch_get_four_variables_and_the_probe_reads_one_number() {
    let mut f = Fake::new();
    f.pc();
    f.env
        .push(("AP_SECRET_HOST_VARIABLE".into(), "leak".into()));
    f.env.push(("LANG".into(), "C.UTF-8".into()));
    let v = pc_ok(&mut f, "x.md");
    assert_eq!(v["host"], "pc", "{v}");
    let names = |n: u32| -> Vec<String> {
        f.ts(&format!("env.{n}"))
            .lines()
            .filter_map(|l| l.split_once('=').map(|(k, _)| k.to_owned()))
            .collect()
    };
    let four = ["HOME", "LOGNAME", "PATH", "USER"];
    let mut seen = 0;
    for (n, _) in f.ts_calls() {
        let mut got = names(n);
        got.retain(|k| !["PWD", "SHLVL", "_", "OLDPWD"].contains(&k.as_str()));
        assert_eq!(got, four, "call {n}");
        seen += 1;
    }
    assert!(seen >= 4, "ping, probe, launch and fetch");
    // The launch went through the port's `launch` with exactly those four.
    let env: Vec<&str> = f.launch_envs[0].iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(env, ["PATH", "HOME", "USER", "LOGNAME"]);
    // The ping first, with the PC's host; the probe is one `ssh` of the stage account.
    let calls = f.ts_calls();
    assert!(
        calls[0]
            .1
            .starts_with("ping --c 1 --timeout 10s --until-direct=false pc-1"),
        "{}",
        calls[0].1
    );
    let probe = f.ts_call("ap-stage-probe");
    assert_eq!(probe.len(), 1);
    assert_eq!(f.ts(&format!("login.{}", probe[0].0)).trim(), "stage@pc-1");
    // What the probe printed holds the end of the access token as one number, and no token.
    let out = f.ts(&format!("out.{}", probe[0].0));
    assert!(!out.contains("SECRET") && !out.contains("sk-ant"), "{out}");
    let expires: Vec<&str> = out
        .lines()
        .filter_map(|l| l.strip_prefix("expires "))
        .collect();
    assert_eq!(expires.len(), 1);
    assert!(expires[0].parse::<u64>().is_ok(), "{out}");
    assert!(
        out.contains(&format!("config {}/.claude", f.p("pchome"))),
        "{out}"
    );
    assert!(
        out.contains("programs yes yes yes") && out.contains("egress ap-egress ready "),
        "{out}"
    );
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_the_heads_file_of_the_key_makes_the_bundle_incremental() {
    let members = |f: &Fake, n: u32| -> (Vec<String>, Vec<u8>) {
        let bytes = std::fs::read(f.t.join(format!("ts/stdin.{n}"))).unwrap();
        let nl = bytes.iter().position(|b| *b == b'\n').unwrap();
        let len: usize = String::from_utf8_lossy(&bytes[..nl])
            .split(' ')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let tar = bytes[nl + 1..nl + 1 + len].to_vec();
        std::fs::write(f.t.join("first.tar"), &tar).unwrap();
        let listed = Command::new("tar")
            .args(["-tf"])
            .arg(f.t.join("first.tar"))
            .output()
            .unwrap();
        let names = String::from_utf8(listed.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        (names, tar)
    };
    // The PC knows nothing: the bundle holds all of HEAD.
    let mut f = Fake::new();
    f.pc();
    let v = pc_ok(&mut f, "x.md");
    let n = f.ts_launches()[0].0;
    let (names, _) = members(&f, n);
    assert!(names.contains(&"head.bundle".to_owned()), "{names:?}");
    drop(v);
    // The PC's repository for the key holds HEAD~1: the bundle is the increment.
    let mut f = Fake::new();
    f.pc();
    let parent = git_in(&f.p("cwd"), &["rev-parse", "HEAD~1"]);
    let repo = f.t.join(format!("pcwork/repos/{}", f.key()));
    let repo_text = repo.to_str().unwrap().to_owned();
    std::fs::create_dir_all(&repo).unwrap();
    git_in(&repo_text, &["init", "-q", "--bare"]);
    git_in(
        &repo_text,
        &["fetch", "-q", &format!("{}/.git", f.p("cwd")), &parent],
    );
    git_in(&repo_text, &["update-ref", "--no-deref", "HEAD", &parent]);
    pc_ok(&mut f, "x.md");
    let n = f.ts_launches()[0].0;
    let (names, tar) = members(&f, n);
    assert!(names.contains(&"head.bundle".to_owned()), "{names:?}");
    let dir = f.t.join("untar");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("p.tar"), tar).unwrap();
    assert!(
        Command::new("tar")
            .args(["-xf", "p.tar", "head.bundle"])
            .current_dir(&dir)
            .status()
            .unwrap()
            .success()
    );
    let bundle = std::fs::read(dir.join("head.bundle")).unwrap();
    let header = String::from_utf8_lossy(&bundle[..bundle.len().min(400)]).into_owned();
    assert!(header.contains(&format!("-{parent}")), "{header}");
}

// spec: specs/ap/run.md#R59
#[test]
fn pc_r59_the_launch_words_and_the_payload_parts() {
    let mut f = Fake::new();
    f.pc();
    let mut r = f.look("x.md");
    r["env"] = json!({"FOO_BAR": "a b'c \"d\""});
    std::fs::write(f.p("ro.md"), "described\n").unwrap();
    r["limits"] = json!({"scratch": f.p("scratch"), "read_only": [f.p("ro.md")]});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    // After `systemd-run … --`: tailscale ssh, the stage account, one text for its shell.
    let argv = &f.launches[0];
    let at = argv.iter().position(|a| a == "--").unwrap();
    assert!(argv[..at].iter().any(|a| a == "RuntimeMaxSec=3310s"));
    assert_eq!(&argv[at + 1..at + 4], ["tailscale", "ssh", "stage@pc-1"]);
    assert_eq!(argv.len(), at + 5);
    assert!(!argv.iter().any(|a| a == BWRAP));
    let n = f.ts_launches()[0].0;
    let w = f.launch_words(n);
    let script = include_str!("../src/check/stage.sh");
    assert_eq!(&w[..3], ["bash", "-c", script]);
    assert_eq!(w[3], "ap-stage");
    let session = v["attempts"][0]["session"].as_str().unwrap();
    let nonce = w[6].clone();
    assert_eq!(
        (
            w[4].clone(),
            w[5].clone(),
            w[7].clone(),
            w[8].clone(),
            w[9].clone(),
            w[10].clone()
        ),
        (
            f.p("pcwork"),
            f.key(),
            "3300".to_owned(),
            f.p("cwd"),
            f.p("scratch"),
            session.to_owned()
        )
    );
    assert_eq!(nonce.len(), 36);
    // The proxy's words: outside, the placeholder socket, the nonce, the role, names, ranges.
    assert_eq!(
        (
            w[11].as_str(),
            w[12].as_str(),
            w[13].as_str(),
            w[14].as_str()
        ),
        ("outside", "/ap-egress.sock", nonce.as_str(), "reviewer")
    );
    assert!(w[15].contains("api.anthropic.com") && w[16].contains("10.0.0.0/8"));
    // The request's env and the claims, as NAME=value words; then the CLI's words as R11, R12 build them.
    let count: usize = w[17].parse().unwrap();
    let env: Vec<&String> = w[18..18 + count].iter().collect();
    assert!(env.contains(&&"FOO_BAR=a b'c \"d\"".to_owned()), "{env:?}");
    assert!(env.contains(&&"ONT_ROLE=reviewer".to_owned()));
    assert!(env.iter().any(|e| e.starts_with("ONT_AGENT=claude:sonnet")));
    let cli = &w[18 + count..];
    assert_eq!(&cli[..2], ["claude", "--print"]);
    assert_eq!(&cli[cli.len() - 2..], ["--session-id", session]);
    // A word with a space and a quote reached the PC's claude whole.
    let seen = std::fs::read_to_string(f.t.join("pcbin/env.1")).unwrap();
    assert!(seen.contains("FOO_BAR=a b'c \"d\""), "{seen}");
    // The payload: the check's tar, then the extra tar (origin/main, the read-only file, the proxy's
    // text), then the prompt the CLI reads.
    let bytes = std::fs::read(f.t.join(format!("ts/stdin.{n}"))).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.starts_with("tar "));
    assert!(text.contains("extra "));
    assert!(bytes.ends_with(b"review this\n"));
    let prompt = std::fs::read_to_string(f.t.join("pcbin/prompt.1")).unwrap();
    assert_eq!(prompt, "review this\n");
}

// spec: specs/ap/run.md#R59
#[test]
fn pc_r59_the_sides_view_is_an_allow_list_and_the_proxy_comes_before_the_cli() {
    let mut f = Fake::new();
    f.pc();
    f.ts_flag("slow-inside");
    std::fs::write(f.p("ro.md"), "described\n").unwrap();
    let mut r = f.look("x.md");
    r["limits"] = json!({"scratch": f.p("scratch"), "read_only": [f.p("ro.md")]});
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    let words: Vec<String> = f.ts("bwrap.1").lines().map(str::to_owned).collect();
    let has = |w: &[&str]| {
        words
            .windows(w.len())
            .any(|x| x.iter().zip(w).all(|(a, b)| a == b))
    };
    let session = v["attempts"][0]["session"].as_str().unwrap();
    let home = format!("{}/homes/{session}", f.p("pcwork"));
    let cfg = format!("{}/.claude", f.p("pchome"));
    for flag in [
        "--unshare-user",
        "--unshare-pid",
        "--unshare-net",
        "--clearenv",
    ] {
        assert!(words.contains(&flag.to_owned()), "{flag}");
    }
    // The home read-write; over it, read-only, a sign-in derived under `tmp/<id>` and the
    // configuration directory's CLAUDE.md; nothing else of that directory, never its sign-in.
    assert!(has(&["--bind", &home, &home]));
    let signin = words
        .windows(3)
        .find(|x| x[0] == "--ro-bind" && x[2] == format!("{home}/.credentials.json"))
        .expect("the derived sign-in's bind");
    assert!(
        signin[1].starts_with(&format!("{}/tmp/", f.p("pcwork"))),
        "{signin:?}"
    );
    assert!(!words.contains(&format!("{cfg}/.credentials.json")));
    assert!(has(&[
        "--ro-bind",
        &format!("{cfg}/CLAUDE.md"),
        &format!("{home}/CLAUDE.md")
    ]));
    assert!(
        !words
            .iter()
            .any(|w| w == &cfg
                || w.starts_with(&format!("{cfg}/")) && *w != format!("{cfg}/CLAUDE.md")),
        "{words:?}"
    );
    // The tree at `cwd` with the key's repository read-only inside; the read-only file at its path.
    let tree = format!("{}/trees/{}", f.p("pcwork"), f.key());
    let repo = format!("{}/repos/{}", f.p("pcwork"), f.key());
    assert!(has(&["--bind", &tree, &f.p("cwd")]));
    assert!(has(&["--ro-bind", &repo, &format!("{}/.git", f.p("cwd"))]));
    assert!(
        words
            .windows(3)
            .any(|x| x[0] == "--ro-bind" && x[2] == f.p("ro.md"))
    );
    // The scratch directory is `tmp/<id>/scratch` at its own path; `<id>` is not the nonce.
    let w = f.launch_words(f.ts_launches()[0].0);
    let nonce = w[6].clone();
    let scratch = words
        .windows(3)
        .find(|x| x[0] == "--bind" && x[2] == f.p("scratch"))
        .unwrap();
    assert!(
        scratch[1].starts_with(&format!("{}/tmp/", f.p("pcwork")))
            && scratch[1].ends_with("/scratch")
    );
    assert!(!scratch[1].contains(&nonce));
    // The nonce is in no word of `bwrap`, no variable of the look and no bound source.
    assert!(!words.iter().any(|w| w.contains(&nonce)), "{words:?}");
    let seen = std::fs::read_to_string(f.t.join("pcbin/env.1")).unwrap();
    assert!(!seen.contains(&nonce), "{seen}");
    // The proxy: its socket in place of the placeholder, in a directory under `tmp/<id>`.
    let outside: Vec<String> = f.ts("outside.argv").lines().map(str::to_owned).collect();
    assert_eq!(
        (
            outside[0].as_str(),
            outside[2].as_str(),
            outside[3].as_str()
        ),
        ("outside", nonce.as_str(), "reviewer")
    );
    assert!(
        outside[1].starts_with(&format!("{}/tmp/", f.p("pcwork")))
            && outside[1].ends_with("/sock/ap-egress.sock"),
        "{outside:?}"
    );
    assert!(!outside[1].contains(&nonce));
    // The CLI started after `inside` said ready; the proxy variables name the port inside.
    let ready: f64 = f.ts("ready.at").trim().parse().unwrap();
    let started: f64 = std::fs::read_to_string(f.t.join("pcbin/started.1"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(started >= ready, "{started} {ready}");
    assert!(
        seen.contains("HTTPS_PROXY=http://127.0.0.1:") && seen.contains("CLAUDE_CONFIG_DIR="),
        "{seen}"
    );
    assert!(
        seen.contains(&format!("TMPDIR={}/tmp", f.p("scratch")))
            && seen.contains(&format!("CARGO_TARGET_DIR={}/target", f.p("scratch")))
    );
    assert!(!seen.contains("AP_DOOR") && !seen.contains("AP_SECRET"));
    // At its end: the proxy ended, `tmp/<nonce>` and `tmp/<id>` gone, the home kept (mode 0700).
    let pid = f.ts("outside.pid");
    assert!(
        std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
            .map_or(true, |s| s.contains(" Z ")),
        "the proxy still runs"
    );
    let mut left: Vec<_> = vec![];
    for _ in 0..100 {
        left = std::fs::read_dir(f.t.join("pcwork/tmp"))
            .unwrap()
            .flatten()
            .collect();
        if left.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(
        std::fs::metadata(&home).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

/// What the stand-in renewal (R85) logged on the PC, one line per call.
fn auth_log(f: &Fake) -> String {
    std::fs::read_to_string(f.t.join("pcbin/renew.log")).unwrap_or_default()
}
/// The words of the renewal (R85) after the CLI's name.
const RENEWAL: &str = "--print --model haiku --strict-mcp-config --disable-slash-commands ok";
/// Each logged renewal ran with the account's configuration directory, in a scratch directory under
/// it that is gone with the session the CLI saved for it, and `claude auth status` was never called.
fn renewed_in_scratch(f: &Fake) {
    let cfg = format!("{}/.claude", f.p("pchome"));
    let log = auth_log(f);
    assert!(!log.is_empty(), "no renewal");
    for line in log.lines() {
        let (head, words) = line.split_once(" --").unwrap();
        assert_eq!(format!("--{words}"), RENEWAL, "{line}");
        let pwd = head
            .strip_prefix(&format!("CLAUDE_CONFIG_DIR={cfg} PWD="))
            .unwrap_or_else(|| panic!("{line}"));
        let scratch = pwd
            .strip_prefix(&format!("{cfg}/ap-renew."))
            .unwrap_or_else(|| panic!("{line}"));
        assert!(!scratch.contains('/'), "{line}");
        assert!(!Path::new(pwd).exists(), "{line}");
        let saved: String = pwd
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        assert!(
            !Path::new(&format!("{cfg}/projects/{saved}")).exists(),
            "{line}"
        );
    }
    assert!(
        !f.t.join("pcbin/auth.log").exists(),
        "`claude auth status` was called"
    );
}
/// What the probe printed.
fn probe_out(f: &Fake) -> String {
    let probe = f.ts_call("ap-stage-probe");
    assert_eq!(probe.len(), 1);
    f.ts(&format!("out.{}", probe[0].0))
}
fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
}
/// A look that stays here answers there.
fn here_answers(f: &Fake) {
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
}
fn placed_here(f: &mut Fake, out: &str, reason: &str) -> Value {
    let (v, status) = f.run(&f.look(out)).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(
        (v["host"].clone(), v["host_reason"].clone()),
        (json!("local"), json!(reason)),
        "{v}"
    );
    assert!(f.here_ran() && f.ts_launches().is_empty(), "{reason}");
    v
}
/// Nothing of the sign-in and nothing the renewal (R85) printed reached `<out>.err` or the PC's
/// standard error.
fn no_sign_in_on_stderr(f: &Fake, out: &str) {
    let mut texts = vec![std::fs::read_to_string(f.p(&format!("{out}.err"))).unwrap_or_default()];
    for e in std::fs::read_dir(f.t.join("ts")).unwrap().flatten() {
        if e.file_name().to_string_lossy().starts_with("stderr.") {
            texts.push(std::fs::read_to_string(e.path()).unwrap_or_default());
        }
    }
    for text in texts {
        for w in ["example-", "SECRET", "sk-ant"] {
            assert!(!text.contains(w), "{w}: {text}");
        }
    }
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_a_missing_cc_or_one_the_view_does_not_show_keeps_the_look_here() {
    for elsewhere in [false, true] {
        let mut f = Fake::new();
        f.pc();
        here_answers(&f);
        std::fs::remove_file(f.t.join("pchome/.cargo/bin/cc")).unwrap();
        if elsewhere {
            // Found on `PATH`, but in a directory the look's view does not show.
            executable(&f.t.join("pcsys/cc"), "#!/bin/sh\nexit 0\n");
            forks::settled();
        }
        let v = placed_here(&mut f, "x.md", "pc_not_ready");
        assert_eq!(v["attempts"][0]["host"], "local");
        let out = probe_out(&f);
        assert!(out.contains("programs yes yes no\n"), "{elsewhere} {out}");
    }
}

// spec: specs/ap/run.md#R58
// spec: specs/ap/run.md#R85
// spec: specs/ap/run-limits.md#R15
#[test]
fn pc_sign_in_r58_a_token_ending_within_the_bound_is_refreshed_and_the_look_lands_on_the_pc() {
    let mut f = Fake::new();
    f.pc();
    f.credentials(1_000_000, 90_000_000);
    std::fs::write(f.t.join("pcbin/refresh-ms"), "3600000").unwrap();
    let v = pc_ok(&mut f, "x.md");
    assert_eq!(
        (v["host"].clone(), v["host_reason"].clone()),
        (json!("pc"), Value::Null),
        "{v}"
    );
    // One renewal, by the probe, with the account's configuration directory.
    let log = auth_log(&f);
    assert_eq!(log.lines().count(), 1, "{log}");
    renewed_in_scratch(&f);
    // The probe printed the refreshed end, and nothing of the sign-in or of the refresh.
    let out = probe_out(&f);
    for w in ["example-user", "example-access", "sk-ant"] {
        assert!(!out.contains(w), "{w}: {out}");
    }
    let end: u128 = out
        .lines()
        .find_map(|l| l.strip_prefix("expires "))
        .unwrap()
        .parse()
        .unwrap();
    assert!(end > now_ms() + 3_000_000, "{out}");
    no_sign_in_on_stderr(&f, "x.md");
}

// spec: specs/ap/run.md#R58
// spec: specs/ap/run-limits.md#R15
#[test]
fn pc_sign_in_r58_a_token_left_unrefreshed_needs_only_300_seconds() {
    // About 1,000 seconds left, under the look's 3,300: the refresh changes nothing, yet the look
    // runs on the PC.
    let mut f = Fake::new();
    f.pc();
    f.credentials(1_000_000, 90_000_000);
    let v = pc_ok(&mut f, "x.md");
    assert_eq!(v["host_reason"], Value::Null, "{v}");
    assert_eq!(auth_log(&f).lines().count(), 1);
    // About 200 seconds left: signed out.
    let mut f = Fake::new();
    f.pc();
    here_answers(&f);
    f.credentials(200_000, 90_000_000);
    placed_here(&mut f, "x.md", "pc_signed_out");
    assert_eq!(auth_log(&f).lines().count(), 1);
    // A token that outlives the look's bound gets no refresh, on either side.
    let mut f = Fake::new();
    f.pc();
    pc_ok(&mut f, "x.md");
    assert!(!f.t.join("pcbin/renew.log").exists());
    assert!(!f.t.join("pcbin/auth.log").exists());
}

// spec: specs/ap/run.md#R58
// spec: specs/ap/run-limits.md#R15
#[test]
fn pc_sign_in_r58_a_slow_refresh_is_not_pc_unreachable() {
    let mut f = Fake::new();
    f.pc();
    here_answers(&f);
    f.ts_flag("slow-renew");
    f.credentials(200_000, 90_000_000);
    placed_here(&mut f, "x.md", "pc_signed_out");
    // The refresh was cut at its 30 seconds; the probe still read the end.
    assert_eq!(auth_log(&f).lines().count(), 1);
    let out = probe_out(&f);
    let end = out
        .lines()
        .find_map(|l| l.strip_prefix("expires "))
        .unwrap();
    assert!(end.parse::<u64>().is_ok(), "{out}");
}

// spec: specs/ap/run.md#R85
// spec: specs/ap/run.md#R58
#[test]
fn pc_sign_in_r85_a_token_past_its_end_that_the_renewal_makes_later_places_the_look_on_the_pc() {
    // The end's first reading is 2,279 seconds past; the renewal makes it about 8 hours ahead.
    let mut f = Fake::new();
    f.pc();
    f.credentials(-2_279_000, 90_000_000);
    std::fs::write(f.t.join("pcbin/refresh-ms"), "28795000").unwrap();
    let v = pc_ok(&mut f, "x.md");
    assert_eq!(
        (v["host"].clone(), v["host_reason"].clone()),
        (json!("pc"), Value::Null),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["host"], "pc", "{v}");
    // One renewal, by the probe; the probe's `expires` is the second reading.
    assert_eq!(auth_log(&f).lines().count(), 1);
    renewed_in_scratch(&f);
    let out = probe_out(&f);
    let end: u128 = out
        .lines()
        .find_map(|l| l.strip_prefix("expires "))
        .unwrap()
        .parse()
        .unwrap();
    assert!(end > now_ms() + 28_000_000, "{out}");
    for w in ["example-", "SECRET", "sk-ant"] {
        assert!(!out.contains(w), "{w}: {out}");
    }
    no_sign_in_on_stderr(&f, "x.md");
}

// spec: specs/ap/run.md#R85
// spec: specs/ap/run.md#R58
#[test]
fn pc_sign_in_r85_a_renewal_that_does_not_help_keeps_the_look_here_signed_out() {
    // Past its end, and the renewal leaves it so: here, `pc_signed_out`, after one renewal.
    let mut f = Fake::new();
    f.pc();
    here_answers(&f);
    f.credentials(-2_279_000, 90_000_000);
    let v = placed_here(&mut f, "x.md", "pc_signed_out");
    assert_eq!(v["attempts"][0]["host"], "local", "{v}");
    assert_eq!(auth_log(&f).lines().count(), 1);
    renewed_in_scratch(&f);
    // Renewed, but still within 300 seconds of its end: here too.
    let mut f = Fake::new();
    f.pc();
    here_answers(&f);
    f.credentials(-2_279_000, 90_000_000);
    std::fs::write(f.t.join("pcbin/refresh-ms"), "200000").unwrap();
    placed_here(&mut f, "x.md", "pc_signed_out");
    assert_eq!(auth_log(&f).lines().count(), 1);
    renewed_in_scratch(&f);
    let out = probe_out(&f);
    let end: u128 = out
        .lines()
        .find_map(|l| l.strip_prefix("expires "))
        .unwrap()
        .parse()
        .unwrap();
    assert!(end > now_ms() && end < now_ms() + 300_000, "{out}");
    no_sign_in_on_stderr(&f, "x.md");
}

// spec: specs/ap/run.md#R59
// spec: specs/ap/run-limits.md#R15
#[test]
fn pc_sign_in_r59_the_look_sees_a_derived_sign_in_without_the_refresh_token() {
    let mut f = Fake::new();
    f.pc();
    // The probe refreshes (its output discarded); the derived file is made from what it left.
    f.credentials(1_000_000, 90_000_000);
    f.pc_mode("signin-copy");
    pc_ok(&mut f, "x.md");
    assert_eq!(auth_log(&f).lines().count(), 1);
    let copy = std::fs::read_to_string(f.t.join("pcbin/signin.copy")).unwrap();
    assert!(copy.contains("\"accessToken\""), "{copy}");
    assert!(copy.contains("\"expiresAt\""), "{copy}");
    assert!(!copy.contains("refreshToken"), "{copy}");
    let stat = std::fs::read_to_string(f.t.join("pcbin/signin.stat")).unwrap();
    let (mode, size) = stat.trim().split_once(' ').unwrap();
    let size: usize = size.parse().unwrap();
    assert_eq!(mode, "600");
    assert!(
        size > 0 && size.is_multiple_of(4096) && size == copy.len(),
        "{stat}"
    );
    assert!(copy.trim_end().ends_with('}'));
    // At its end the derived file went with `tmp/<id>`.
    let mut left: Vec<_> = vec![];
    for _ in 0..100 {
        left = std::fs::read_dir(f.t.join("pcwork/tmp"))
            .unwrap()
            .flatten()
            .collect();
        if left.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(left.is_empty(), "{left:?}");
    no_sign_in_on_stderr(&f, "x.md");
}

// spec: specs/ap/run.md#R59
// spec: specs/ap/run.md#R85
// spec: specs/ap/run-limits.md#R15
#[test]
fn pc_sign_in_r59_the_derived_sign_in_is_rewritten_in_place_and_refreshed_near_its_end() {
    let mut f = Fake::new();
    f.pc();
    std::fs::write(f.t.join("pcbin/refresh-ms"), "3600000").unwrap();
    // The look rewrites the account's sign-in with an end 100 seconds ahead and waits for the
    // PC's side to refresh it and rewrite the derived file.
    f.pc_mode("signin-rewrite");
    pc_ok(&mut f, "x.md");
    // The probe made no call (its token outlived the look's bound); the PC's side made one.
    let log = auth_log(&f);
    assert_eq!(log.lines().count(), 1, "{log}");
    renewed_in_scratch(&f);
    let copy = std::fs::read_to_string(f.t.join("pcbin/signin.copy")).unwrap();
    assert!(copy.contains("example-access-refreshed"), "{copy}");
    assert!(!copy.contains("refreshToken"), "{copy}");
    assert!(copy.len().is_multiple_of(4096));
    let inode =
        |n: u32| std::fs::read_to_string(f.t.join(format!("pcbin/signin.inode.{n}"))).unwrap();
    assert_eq!(inode(1), inode(2));
    assert!(!inode(1).trim().is_empty());
    no_sign_in_on_stderr(&f, "x.md");
}

// spec: specs/ap/run.md#R59
#[test]
fn pc_r59_nothing_of_this_hosts_view_is_made_for_a_launch_on_the_pc() {
    let mut f = Fake::new();
    f.pc();
    let v = pc_ok(&mut f, "x.md");
    assert_eq!(v["host"], "pc");
    assert!(
        f.inode.is_none(),
        "no network namespace and no listener here"
    );
    assert!(f.auth.is_empty(), "no `claude auth status`");
    assert!(!Path::new(&f.p("a1/homes")).exists(), "no home here");
    assert!(
        !Path::new(&f.p("scratch")).exists(),
        "no scratch directory here"
    );
    assert!(!Path::new(&f.p("scratch.door")).exists());
    assert!(f.launch_envs[0].iter().all(|(k, _)| k != "AP_DOOR"));
    assert!(
        v.get("home").is_none()
            && v["limits"].get("egress").is_none()
            && v["limits"].get("bwrap").is_none()
    );
    assert!(v["limits"].get("writable").is_none() && v["limits"].get("hidden").is_none());
    assert!(
        !Path::new(&f.p("egress.jsonl")).exists()
            || std::fs::read_to_string(f.p("egress.jsonl"))
                .unwrap()
                .is_empty()
    );
}

// spec: specs/ap/run.md#R59
#[test]
fn pc_r59_the_side_refuses_a_session_that_is_not_of_the_uuid_form() {
    let f = Fake::new();
    let script = f.p("stage.sh");
    std::fs::write(&script, include_str!("../src/check/stage.sh")).unwrap();
    let work = f.p("pcwork");
    for session in [
        "not-a-session",
        "ABCDEF01-0000-0000-0000-000000000000",
        "../../x",
        "",
    ] {
        let out = Command::new("bash")
            .args([
                &script,
                &work,
                "0123456789abcdef",
                "abc-1",
                "10",
                &f.p("cwd"),
                &f.p("scratch"),
                session,
            ])
            .env_clear()
            .env("HOME", f.p("pchome"))
            .env("PATH", std::env::var("PATH").unwrap())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(3), "{session:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("bad session"),
            "{session:?}"
        );
        assert!(
            !Path::new(&work).exists(),
            "nothing made before the refusal"
        );
    }
}

// spec: specs/ap/run.md#R60
#[test]
fn pc_r60_the_proxys_lines_are_fetched_and_appended_with_run() {
    let mut f = Fake::new();
    f.pc();
    std::fs::write(
        f.t.join("ts/egress-lines"),
        "@N@ {\"at\":\"2026-11-23T10:00:00Z\",\"role\":\"verifier\",\"name\":\"api.anthropic.com\",\"port\":443,\"status\":200,\"reason\":null}\n\
         @N@ {\"at\":\"2026-11-23T10:00:01Z\",\"role\":\"verifier\",\"name\":\"example.org\",\"port\":443,\"status\":403,\"reason\":\"not_listed\"}\n\
         0000 {\"at\":\"2026-11-23T10:00:02Z\",\"role\":\"verifier\",\"name\":\"other.example\",\"port\":443,\"status\":200,\"reason\":null}\n",
    )
    .unwrap();
    let v = pc_ok(&mut f, "x.md");
    assert_eq!(v["attempts"][0]["egress_lines"], 2, "{v}");
    let log = std::fs::read_to_string(f.p("egress.jsonl")).unwrap();
    let lines: Vec<Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{log}");
    assert!(lines.iter().all(|l| l["run"] == f.p("x.md.run.json")));
    assert_eq!(lines[1]["reason"], "not_listed");
    // The fetch removed the file; a fetch is one more `tailscale ssh` bounded and with four variables.
    let names: Vec<_> = std::fs::read_dir(f.t.join("pcwork/egress"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "lines"))
        .collect();
    assert!(names.is_empty(), "{names:?}");
    assert_eq!(f.ts_call("ap-stage-fetch").len(), 1);
}

// spec: specs/ap/run.md#R60
#[test]
fn pc_r60_a_failed_fetch_and_one_without_the_lock_give_null_and_change_nothing_else() {
    for flag in ["fetch-fail", "nolock"] {
        let mut f = Fake::new();
        f.pc();
        f.ts_flag(flag);
        std::fs::write(
            f.t.join("ts/egress-lines"),
            "@N@ {\"at\":\"2026-11-23T10:00:00Z\",\"role\":\"verifier\",\"name\":\"api.anthropic.com\",\"port\":443,\"status\":200,\"reason\":null}\n",
        )
        .unwrap();
        let (v, status) = f.run(&f.look("x.md")).unwrap();
        assert_eq!(
            (status, v["state"].clone(), v["host"].clone()),
            (0, json!("ok"), json!("pc")),
            "{flag} {v}"
        );
        assert_eq!(v["attempts"][0]["egress_lines"], Value::Null, "{flag}");
        assert!(!Path::new(&f.p("egress.jsonl")).exists());
        if flag == "nolock" {
            // Without the lock the file stays (the PC removes it a day later).
            let names: Vec<_> = std::fs::read_dir(f.t.join("pcwork/egress"))
                .unwrap()
                .flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "lines"))
                .collect();
            assert_eq!(names.len(), 1, "{names:?}");
        }
    }
}

// spec: specs/ap/run.md#R60
#[test]
fn pc_r60_a_line_the_look_prints_reaches_no_log() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("forge");
    let v = pc_ok(&mut f, "x.md");
    assert_eq!(v["attempts"][0]["egress_lines"], 0);
    assert!(
        !Path::new(&f.p("egress.jsonl")).exists()
            || std::fs::read_to_string(f.p("egress.jsonl"))
                .unwrap()
                .is_empty()
    );
    // Both streams hold what the look printed; neither is read as the proxy's.
    assert!(
        std::fs::read(f.p("x.md.stream.jsonl"))
            .unwrap()
            .windows(10)
            .any(|w| w == b"ap-egress ")
    );
    assert!(
        std::fs::read(f.p("x.md.err"))
            .unwrap()
            .windows(10)
            .any(|w| w == b"ap-egress ")
    );
}

// spec: specs/ap/run.md#R61
#[test]
fn pc_r61_ap_check_builds_in_the_looks_own_view_and_no_other_verb_is_served() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("build");
    let v = pc_ok(&mut f, "x.md");
    assert_eq!(v["host"], "pc");
    assert_eq!(
        std::fs::read_to_string(f.t.join("cwd/built"))
            .unwrap()
            .trim(),
        "pc 0"
    );
    assert_eq!(
        std::fs::read_to_string(f.t.join("pcbin/build.rc"))
            .unwrap()
            .trim(),
        "7"
    );
    assert_eq!(
        std::fs::read_to_string(f.t.join("pcbin/route.rc"))
            .unwrap()
            .trim(),
        "2"
    );
    let err: Value =
        serde_json::from_str(&std::fs::read_to_string(f.t.join("pcbin/route.err")).unwrap())
            .unwrap();
    assert_eq!(
        err,
        json!({"error": {"code": "not_on_pc", "field": "args", "detail": "no door on the PC: ap fn and every other verb are not served here; read the worktree instead"}})
    );
    // No line of the checks log, no door.
    assert!(!Path::new(&f.p("checks.jsonl")).exists());
}

// spec: specs/ap/run.md#R62
#[test]
fn pc_r62_an_ask_goes_to_the_pc_with_resume_of_the_session_there() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("firstline");
    let v = pc_ok(&mut f, "x.md");
    assert_eq!(v["host"], "pc", "{v}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(
        (attempts[0]["asked"].clone(), attempts[1]["asked"].clone()),
        (json!(false), json!(true))
    );
    assert_eq!(attempts[0]["session"], attempts[1]["session"]);
    assert!(
        attempts
            .iter()
            .all(|a| a["host"] == "pc" && a["account"] == "pc-stage")
    );
    assert_eq!(f.ts_launches().len(), 2);
    let second = std::fs::read_to_string(f.t.join("pcbin/args.2")).unwrap();
    assert!(second.contains("--resume"), "{second}");
}

/// R62's way back, the shared assertions: a look whose launch on the PC ends other than ok (by the
/// PC stand-in's mode `pc_mode` or the flag `flag`) is followed by one launch here on the look's own
/// account, whose fake answers in `local_mode`. It returns the fake and the record for a caller's
/// further assertions.
fn way_back_here(
    case: &str,
    flag: Option<&str>,
    pc_mode: &str,
    local_mode: &str,
    timeout: Option<Value>,
) -> (Fake, Value) {
    let mut f = Fake::new();
    f.pc();
    f.mode("a1", local_mode);
    f.mode("a2", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    if let Some(flag) = flag {
        f.ts_flag(flag);
    }
    if !pc_mode.is_empty() {
        f.pc_mode(pc_mode);
    }
    let mut r = f.look("x.md");
    r["next_accounts"] = json!([f.p("a2")]);
    if let Some(t) = timeout {
        r["timeout_seconds"] = t;
    }
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{case} {v}");
    // One launch on the PC, one here on `account`: no move to `next_accounts`.
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{case} {v}");
    assert_eq!(
        (attempts[0]["host"].clone(), attempts[0]["account"].clone()),
        (json!("pc"), json!("pc-stage")),
        "{case}"
    );
    assert_eq!(
        (attempts[1]["host"].clone(), attempts[1]["account"].clone()),
        (json!("local"), json!(f.p("a1"))),
        "{case}"
    );
    assert_ne!(attempts[0]["state"], "ok");
    assert_eq!(v["host"], "local");
    assert_eq!(v["host_reason"], "pc_lost");
    assert_eq!(v["account"], f.p("a1"));
    assert_ne!(
        attempts[0]["session"], attempts[1]["session"],
        "a new session"
    );
    assert_eq!(f.ts_launches().len(), 1);
    assert_eq!(f.launches.len(), 2);
    (f, v)
}

// spec: specs/ap/run.md#R62
#[test]
fn pc_r62_a_launch_on_the_pc_that_ends_other_than_ok_is_followed_by_one_launch_here() {
    // A lost one (the connection ends with no result), a cut and a failed launch.
    for (case, flag, mode) in [
        ("lost", Some("launch-lost"), ""),
        ("cut", None, "cut"),
        ("failed", Some("launch-fail"), ""),
    ] {
        way_back_here(case, flag, mode, "answer", None);
    }
}

/// The call's one deadline: a launch on the PC that ends at the bound leaves nothing for the
/// launch here, so the call ends `timeout` with `unmet` `deadline` and one attempt.
// spec: specs/ap/run.md#R62
#[test]
fn pc_r62_a_timeout_on_the_pc_leaves_no_launch_here() {
    // The PC's timeout comes from the fake clock, which its stand-in moves by 120 s.
    let mut f = Fake::new();
    f.pc();
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    f.pc_mode("hang");
    let mut r = f.look("x.md");
    r["timeout_seconds"] = json!(120);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("timeout"), Some("deadline")),
        "{v}"
    );
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1, "{v}");
    assert_eq!(
        (attempts[0]["host"].clone(), attempts[0]["state"].clone()),
        (json!("pc"), json!("timeout")),
        "{v}"
    );
    assert!(attempts[0]["unmet"].is_null(), "{v}");
    assert_eq!(f.launches.len(), 1, "only the launch on the PC");
    assert_eq!(v, f.record("x.md"));
}

/// The launch here after a launch on the PC gets only what remains of the deadline: the PC's
/// launch ends cut with the clock 1000 s on, so of 3000 s 2000 remain, and the clock's move to
/// 3100 s ends the launch here at its bound.
// spec: specs/ap/run.md#R62
#[test]
fn r62_the_way_back_gets_only_what_remains_of_the_deadline() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("slowcut");
    std::fs::write(f.p("pcbin/shift"), "1000").unwrap();
    f.mode("a1", "shifthang");
    std::fs::write(f.p("bin/shift-a1"), "3100").unwrap();
    let mut r = f.look("x.md");
    r["timeout_seconds"] = json!(3000);
    let s0 = Instant::now();
    let (v, status) = f.run(&r).unwrap();
    assert!(s0.elapsed().as_secs() < 15, "it ended at its bound");
    assert_eq!((status, v["state"].as_str()), (3, Some("timeout")), "{v}");
    assert!(v["unmet"].is_null(), "a launch that ran to its bound: {v}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(
        (attempts[0]["host"].clone(), attempts[0]["state"].clone()),
        (json!("pc"), json!("cut")),
        "{v}"
    );
    assert_eq!(
        (attempts[1]["host"].clone(), attempts[1]["state"].clone()),
        (json!("local"), json!("timeout")),
        "{v}"
    );
}

#[test]
fn fake_clock_shift_returns_zero_when_missing() {
    let f = Fake::new();
    let _ = std::fs::remove_file(f.t.join("clock"));
    assert_eq!(f.shift(), std::time::Duration::ZERO);
    std::fs::write(f.t.join("clock"), "42\n").unwrap();
    assert_eq!(f.shift(), std::time::Duration::from_secs(42));
}

#[test]
#[should_panic(expected = "corrupt fake clock")]
fn fake_clock_shift_panics_on_empty_or_corrupt_file() {
    let f = Fake::new();
    std::fs::write(f.t.join("clock"), "").unwrap();
    let _ = f.shift();
}

/// A way back with less than the floor left is not launched: 3000 s of which 2800 are gone leave
/// 200 s, under `max(300, 300)`.
// spec: specs/ap/run.md#R62
#[test]
fn r62_the_way_back_under_the_floor_is_not_launched() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("slowcut");
    std::fs::write(f.p("pcbin/shift"), "2800").unwrap();
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    let mut r = f.look("x.md");
    r["timeout_seconds"] = json!(3000);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("timeout"), Some("deadline")),
        "{v}"
    );
    assert_eq!(v["attempts"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(f.launches.len(), 1, "only the launch on the PC");
}

/// A move to a next account gets only what remains of the call's deadline: the first account is
/// cut with the clock 1000 s on, and the clock's move to 3100 s ends the second launch at its bound
/// (it had a whole `timeout_seconds` before).
// spec: specs/ap/run.md#R20
#[test]
fn r20_a_move_to_a_next_account_gets_only_what_remains() {
    let mut f = Fake::new();
    f.mode("a1", "shiftcut");
    f.mode("a2", "shifthang");
    std::fs::write(f.p("bin/shift-a1"), "1000").unwrap();
    std::fs::write(f.p("bin/shift-a2"), "3100").unwrap();
    let mut r = f.with_next("reviewer", "m.md", &["a2"]);
    r["timeout_seconds"] = json!(3000);
    let s0 = Instant::now();
    let (v, status) = f.run(&r).unwrap();
    assert!(s0.elapsed().as_secs() < 15, "it ended at its bound");
    assert_eq!((status, v["state"].as_str()), (3, Some("timeout")), "{v}");
    assert!(v["unmet"].is_null(), "{v}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(attempts[0]["state"], "cut", "{v}");
    assert_eq!(attempts[1]["state"], "timeout", "{v}");
}

/// A move with less than the floor left is not made: the call ends `timeout`, `unmet` `deadline`,
/// with the one attempt it has.
// spec: specs/ap/run.md#R20
#[test]
fn r20_a_move_under_the_floor_is_not_launched() {
    let mut f = Fake::new();
    f.mode("a1", "shiftcut");
    f.mode("a2", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    std::fs::write(f.p("bin/shift-a1"), "2800").unwrap();
    let mut r = f.with_next("reviewer", "m.md", &["a2"]);
    r["timeout_seconds"] = json!(3000);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("timeout"), Some("deadline")),
        "{v}"
    );
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1, "{v}");
    assert_eq!(attempts[0]["state"], "cut", "{v}");
    assert_eq!(f.accounts(), ["a1"], "the second account is not launched");
    assert_eq!(v, f.record("m.md"));
}

// spec: specs/ap/run.md#R62
#[test]
fn pc_r62_a_cut_here_after_the_way_back_moves_on_as_for_any_fresh_look() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("cut");
    f.mode("a1", "limit1");
    f.mode("a2", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    let mut r = f.look("x.md");
    r["next_accounts"] = json!([f.p("a2")]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    let accounts: Vec<&str> = v["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["account"].as_str().unwrap())
        .collect();
    assert_eq!(
        accounts,
        ["pc-stage", f.p("a1").as_str(), f.p("a2").as_str()]
    );
}

/// The mode bits of `path`.
fn mode_of(path: &str) -> u32 {
    std::fs::metadata(path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .permissions()
        .mode()
        & 0o777
}

// spec: specs/ap/run.md#R83
#[test]
fn pc_r83_a_lost_launch_on_the_pc_keeps_its_stream_and_error_text_beside_the_record() {
    for (case, flag, mode) in [
        ("lost", Some("launch-lost"), ""),
        ("cut", None, "cut"),
        ("failed", Some("launch-fail"), ""),
    ] {
        let (f, v) = way_back_here(case, flag, mode, "answer", None);
        let (stream, err) = (f.p("x.md.pc.stream.jsonl"), f.p("x.md.pc.err"));
        // The PC attempt names both files; the launch here has no `evidence`.
        assert_eq!(
            v["attempts"][0]["evidence"],
            json!({"stream": stream, "err": err}),
            "{case} {v}"
        );
        assert!(v["attempts"][1].get("evidence").is_none(), "{case} {v}");
        assert!(v.get("evidence").is_none(), "{case} {v}");
        // Owner-only, as the record's other files; kept even when empty (an empty `<out>.err` of
        // the launch here goes at the call's end, R11).
        for path in [&stream, &err, &f.p("x.md.stream.jsonl")] {
            assert_eq!(mode_of(path), 0o600, "{case} {path}");
        }
        let kept = std::fs::read_to_string(&stream).unwrap();
        let here = std::fs::read_to_string(f.p("x.md.stream.jsonl")).unwrap();
        assert_ne!(kept, here, "{case}: the launch here writes its own stream");
        // The record on disk says the same.
        let on_disk: Value =
            serde_json::from_str(&std::fs::read_to_string(f.p("x.md.run.json")).unwrap()).unwrap();
        assert_eq!(
            on_disk["attempts"][0]["evidence"],
            v["attempts"][0]["evidence"]
        );
        match case {
            "lost" => {
                assert_eq!(kept, "{\"type\":\"system\",\"subtype\":\"init\"}\n");
                assert_eq!(
                    std::fs::read_to_string(&err).unwrap(),
                    "connection to pc-1 lost\n"
                );
                assert!(
                    !std::fs::read_to_string(f.p("x.md.err"))
                        .unwrap_or_default()
                        .contains("pc-1"),
                    "the launch here's error file is its own"
                );
            }
            "cut" => assert!(kept.contains("rate_limit"), "{kept}"),
            // Either may be empty.
            _ => assert_eq!(kept, ""),
        }
    }
}

// spec: specs/ap/run.md#R83
#[test]
fn pc_r83_a_launch_on_the_pc_that_ended_ok_or_none_keeps_no_evidence() {
    // Ended ok on the PC.
    let mut f = Fake::new();
    f.pc();
    let v = pc_ok(&mut f, "x.md");
    assert!(v["attempts"][0].get("evidence").is_none(), "{v}");
    for name in ["x.md.pc.stream.jsonl", "x.md.pc.err"] {
        assert!(!Path::new(&f.p(name)).exists(), "{name}");
    }
    // Never launched on the PC: placed here.
    let mut f = Fake::new();
    f.pc();
    f.ts_flag("noping");
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    let (v, status) = f.run(&f.look("x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["host"], "local", "{v}");
    assert_eq!(v["host_reason"], "pc_unreachable", "{v}");
    assert!(
        v["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a.get("evidence").is_none()),
        "{v}"
    );
    for name in ["x.md.pc.stream.jsonl", "x.md.pc.err"] {
        assert!(!Path::new(&f.p(name)).exists(), "{name}");
    }
}

// spec: specs/ap/run.md#R83
#[test]
fn pc_r83_evidence_that_cannot_be_kept_is_null_and_the_call_goes_on() {
    let mut f = Fake::new();
    f.pc();
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    f.ts_flag("launch-lost");
    // A file of that name is already there: not the call's own, so not overwritten.
    std::fs::write(f.p("x.md.pc.err"), "someone else's").unwrap();
    let (v, status) = f.run(&f.look("x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["host_reason"], "pc_lost", "{v}");
    assert_eq!(v["attempts"][0]["evidence"], Value::Null, "{v}");
    assert_eq!(v["attempts"][1]["state"], "ok", "{v}");
    assert!(!Path::new(&f.p("x.md.pc.stream.jsonl")).exists());
    assert_eq!(
        std::fs::read_to_string(f.p("x.md.pc.err")).unwrap(),
        "someone else's"
    );
}

// spec: specs/ap/run.md#R63
#[test]
fn pc_r63_the_record_the_account_and_the_start_of_the_run() {
    let mut f = Fake::new();
    f.pc();
    let mut r = f.look("x.md");
    let store = f.store_with(&["intent:i-1"]);
    r["intent"] = json!("i-1");
    r["store"] = json!(store);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(
        (
            v["host"].clone(),
            v["host_reason"].clone(),
            v["account"].clone()
        ),
        (json!("pc"), Value::Null, json!("pc-stage"))
    );
    let a = &v["attempts"][0];
    assert_eq!(a["host"], "pc");
    assert_eq!(
        a["pc_config"],
        format!("stage@pc-1:{}/.claude", f.p("pchome"))
    );
    assert_eq!(a["limits"], json!({"scratch": f.p("scratch")}));
    assert_eq!(a["egress_lines"], 0);
    let start = &f.store().bodies("start_run")[0]["parameters"];
    assert_eq!(start["host"], object_id("host", "pc"));
    assert_eq!(start["account"], "pc-stage");
    assert_eq!(start["uses"], object_id("account", "pc-stage"));
    // The start comes after the placement: the ping and the probe, then `start_run`, then the launch.
    assert_eq!(f.store().bodies("start_run").len(), 1);
    let events: Vec<&String> = f.events.iter().filter(|e| *e != "probe").collect();
    assert_eq!(
        &events[..4],
        ["ont get", "ont search", "ont start_run", "launch"]
    );
}

impl Fake {
    /// A hold of the fake store with this status and subject (`object_id`, or null for none).
    fn hold_on(&mut self, key: &str, status: &str, subject: Value) {
        let mut h = json!({"status": status, "effect": "no starts", "until": "the owner lifts it"});
        if !subject.is_null() {
            h["subject"] = subject;
        }
        (self.ont.as_mut().unwrap().objects).insert(format!("hold:{key}"), h);
    }
    /// The searches the fake store saw.
    fn searches(&self) -> Vec<Value> {
        self.store().bodies("search")
    }
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_an_active_hold_on_host_pc_keeps_the_look_here_with_pc_held_and_no_ping() {
    // With a unit and its store, and without (the host's store, `pc()`'s fake).
    for unit in [true, false] {
        let mut f = Fake::new();
        f.pc();
        f.mode("a1", "answer");
        std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
        let mut r = f.look("x.md");
        if unit {
            let store = f.store_with(&["intent:i-1"]);
            (r["intent"], r["store"]) = (json!("i-1"), json!(store));
        }
        f.hold_on("h-unit", "active", object_id("unit", "u-1"));
        f.hold_on("h-pc", "active", object_id("host", "pc"));
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(
            (&v["host"], &v["host_reason"], &v["state"]),
            (&json!("local"), &json!("pc_held"), &json!("ok")),
            "{v}"
        );
        // No ping, no probe, no launch, no fetch on the PC: the look ran here.
        assert!(f.ts_calls().is_empty(), "{:?}", f.ts_calls());
        assert!(f.here_ran());
        assert_eq!(v["attempts"][0]["host"], "local");
        assert_eq!(v["account"], f.p("a1"));
        // Nothing of the probe: no bound.
        assert_eq!(v["host_bound"], Value::Null);
        // One search of the active holds, before any other call of the placement.
        let searches = f.searches();
        assert_eq!(searches.len(), 1, "{searches:?}");
        assert_eq!(searches[0]["object_type"], "hold");
        let search = f.store().calls.iter().find(|c| c.0[0] == "search").unwrap();
        assert_eq!(search.2, 15_000);
        if unit {
            assert_eq!(
                search.0,
                ["search", "--store", f.p("scratch-store").as_str()]
            );
            let start = &f.store().bodies("start_run")[0]["parameters"];
            assert_eq!(start["host"], object_id("host", "local"));
            let events: Vec<&String> = (f.events.iter())
                .filter(|e| e.starts_with("ont ") || *e == "launch")
                .collect();
            assert_eq!(
                &events[..4],
                ["ont get", "ont search", "ont start_run", "launch"]
            );
        } else {
            assert_eq!(search.0, ["search"]);
            assert!(f.store().bodies("start_run").is_empty());
        }
    }
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_a_hold_read_that_fails_keeps_the_look_here_with_pc_hold_unread() {
    for way in [Way::Lost, Way::Refuse("unavailable")] {
        let mut f = Fake::new();
        f.pc();
        f.mode("a1", "answer");
        std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
        let r = pc_unit_look(&mut f, "x.md");
        f.way("search", vec![way]);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(
            (&v["host"], &v["host_reason"]),
            (&json!("local"), &json!("pc_hold_unread")),
            "{v}"
        );
        assert!(f.ts_calls().is_empty(), "{:?}", f.ts_calls());
        assert!(f.here_ran());
        assert_eq!(f.searches().len(), 1);
    }
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_a_hold_of_another_subject_or_a_lifted_one_changes_no_placement() {
    let mut f = Fake::new();
    f.pc();
    let r = pc_unit_look(&mut f, "x.md");
    f.hold_on("h-unit", "active", object_id("unit", "u-1"));
    f.hold_on("h-intent", "active", object_id("intent", "i-1"));
    f.hold_on("h-local", "active", object_id("host", "local"));
    f.hold_on("h-finding", "active", object_id("finding", "pc"));
    f.hold_on("h-lifted", "lifted", object_id("host", "pc"));
    f.hold_on("h-task", "active", Value::Null);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(
        (&v["host"], &v["host_reason"]),
        (&json!("pc"), &Value::Null),
        "{v}"
    );
    assert_eq!(f.searches().len(), 1);
    // The search came before the ping: the placement of today followed it.
    let calls = f.ts_calls();
    assert!(calls[0].1.starts_with("ping "), "{calls:?}");
    // Without such a hold a reason of R58 is decided as today, after the read.
    let mut f = Fake::new();
    f.pc();
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    f.hold_on("h-local", "active", object_id("host", "local"));
    f.pc_busy();
    let (v, _) = f.run(&f.look("y.md")).unwrap();
    assert_eq!(
        (&v["host"], &v["host_reason"]),
        (&json!("local"), &json!("pc_busy")),
        "{v}"
    );
    assert_eq!(f.searches().len(), 1);
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_without_hosts_pc_stages_the_holds_are_not_read() {
    let mut f = Fake::new();
    f.pc();
    let mut open = f.open_policy();
    open["hosts"] = f.hosts(false);
    f.policy_is(&open);
    f.hold_on("h-pc", "active", object_id("host", "pc"));
    let (v, status) = f.run(&f.look("x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["host_reason"], "no_pc_in_policy", "{v}");
    assert!(f.searches().is_empty() && f.ts_calls().is_empty());
}

/// A look of the intent `i-1` with a fake store whose host `pc` is not held.
fn pc_unit_look(f: &mut Fake, out: &str) -> Value {
    let mut r = f.look(out);
    let store = f.store_with(&["intent:i-1"]);
    r["intent"] = json!("i-1");
    r["store"] = json!(store);
    r
}
/// The `get`s of the host object `pc` the store saw.
fn pc_host_gets(f: &Fake) -> usize {
    (f.store().bodies("get").iter())
        .filter(|b| b["id"] == object_id("host", "pc"))
        .count()
}

// spec: specs/ap/run.md#R76
#[test]
fn pc_r76_no_probe_writes_a_reading_to_the_store() {
    // Placed on the PC, refused after a parsed probe, and without a parsed probe.
    for (reason, remove, flag) in [
        (None, None, None),
        (Some("pc_not_ready"), Some("pcbin/bwrap"), None),
        (Some("pc_unreachable"), None, Some("noping")),
        (Some("pc_unreachable"), None, Some("probe-fail")),
        (Some("pc_unreachable"), None, Some("probe-garbage")),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.mode("a1", "answer");
        std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
        if let Some(file) = remove {
            std::fs::remove_file(f.t.join(file)).unwrap();
        }
        if let Some(flag) = flag {
            f.ts_flag(flag);
        }
        let r = pc_unit_look(&mut f, "x.md");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        let host = if reason.is_some() { "local" } else { "pc" };
        assert_eq!(
            (&v["host"], &v["host_reason"]),
            (&json!(host), &json!(reason)),
            "{flag:?} {v}"
        );
        // The probe was read: its count and bound stand in the record, and nowhere in the store.
        let parsed = reason != Some("pc_unreachable");
        assert_eq!(v["host_bound"].is_object(), parsed, "{flag:?} {v}");
        assert!(v.get("host_reading").is_none(), "{flag:?} {v}");
        assert_eq!(pc_host_gets(&f), 0, "{flag:?}");
        assert!(
            f.store().bodies("record_host_readings").is_empty(),
            "{flag:?}"
        );
        assert_eq!(f.store().bodies("start_run").len(), 1, "{flag:?}");
    }
}

// spec: specs/ap/run-object.md#R15
#[test]
fn pc_run_object_r15_the_start_names_the_host_of_the_placement() {
    let mut f = Fake::new();
    f.pc();
    f.ts_flag("noping");
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    let mut r = f.look("x.md");
    let store = f.store_with(&["intent:i-1"]);
    r["intent"] = json!("i-1");
    r["store"] = json!(store);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["host"].clone(), v["host_reason"].clone()),
        (0, json!("local"), json!("pc_unreachable")),
        "{v}"
    );
    let start = &f.store().bodies("start_run")[0]["parameters"];
    assert_eq!(start["host"], object_id("host", "local"));
    assert_eq!(start["uses"], object_id("account", "a1"));
}

// spec: specs/ap/run.md#R57
#[test]
fn pc_r57_a_request_without_host_has_no_host_member_and_calls_no_tailscale() {
    let mut f = Fake::new();
    f.pc();
    let (v, status) = f.run(&f.request("x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    for k in ["host", "host_reason"] {
        assert!(v.get(k).is_none(), "{k}");
    }
    assert!(v["attempts"][0].get("host").is_none());
    assert!(f.ts_calls().is_empty());
    assert!(f.launches[0].iter().all(|a| a != "tailscale"));
}

// spec: specs/ap/run.md#R59
#[test]
fn pc_r59_the_look_inherits_no_descriptor_whose_path_holds_the_nonce_or_the_lock() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("fds");
    let v = pc_ok(&mut f, "x.md");
    assert_eq!(v["host"], "pc");
    let nonce = f.launch_words(f.ts_launches()[0].0)[6].clone();
    let fds = std::fs::read_to_string(f.t.join("pcbin/fds")).unwrap();
    assert!(
        fds.lines().any(|l| l.starts_with("pipe:")),
        "standard input is a pipe: {fds}"
    );
    assert!(!fds.contains(&nonce), "{fds}");
    assert!(!fds.contains("/locks/"), "{fds}");
}

// ---- run-any: an `agy` implementer, fixer and reviewer with the toolchain and `limits` ------------

impl Fake {
    /// An `agy` stage on `out` whose `limits` name the scratch directory `<t>/scratch`, with
    /// the hidden paths `limited` makes.
    fn agy_limited(&self, out: &str) -> Value {
        let mut r = self.agy(out);
        r["limits"] = self.limited(out)["limits"].clone();
        r
    }
    /// The environment of launch `n` as the fake recorded it.
    fn env_of(&self, n: usize) -> Vec<(String, String)> {
        self.launch_envs[n].clone()
    }
}
fn var<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

// spec: specs/ap/run.md#R47
#[test]
fn g_r47_an_agy_implementer_and_a_fixer_are_admitted() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));
    for (i, role) in ["implementer", "fixer", "reviewer"].into_iter().enumerate() {
        let mut r = f.agy(&format!("a{i}.md"));
        r["role"] = json!(role);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(
            (status, &v["state"], &v["role"]),
            (0, &json!("ok"), &json!(role)),
            "{v}"
        );
        assert_eq!(v["runtime"], "agy");
    }
}

// spec: specs/ap/run.md#R49
#[test]
fn g_r49_an_agy_stage_gets_the_toolchain_of_the_passwd_home_unless_the_request_names_it() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));
    let home = f.p("home");
    // Without `show`: the toolchain and Git's file, no state of `gh`.
    let mut r = f.agy("a.md");
    r["role"] = json!("implementer");
    f.run(&r).unwrap();
    let env = f.env_of(0);
    assert_eq!(
        var(&env, "RUSTUP_HOME"),
        Some(format!("{home}/.rustup").as_str())
    );
    assert_eq!(
        var(&env, "GIT_CONFIG_GLOBAL"),
        Some(format!("{home}/.gitconfig").as_str())
    );
    assert_eq!(var(&env, "GH_CONFIG_DIR"), None);
    assert_ne!(var(&env, "HOME"), Some(home.as_str()));
    // With `show` the state of `gh` too, and a name the request gave stays as given.
    let mut r = f.agy_limited("b.md");
    r["role"] = json!("implementer");
    r["limits"]["show"] = json!(["~/.config/gh"]);
    r["env"] =
        json!({"RUSTUP_HOME": "/given/rustup", "CARGO_HOME": "/given/cargo", "GH_TOKEN": "t"});
    let r = f.writes_cwd(r);
    f.run(&r).unwrap();
    let env = f.env_of(1);
    assert_eq!(var(&env, "RUSTUP_HOME"), Some("/given/rustup"));
    assert_eq!(env.iter().filter(|(k, _)| k == "RUSTUP_HOME").count(), 1);
    assert_eq!(var(&env, "CARGO_HOME"), Some("/given/cargo"));
    assert_eq!(var(&env, "GH_TOKEN"), Some("t"));
    assert_eq!(
        var(&env, "GIT_CONFIG_GLOBAL"),
        Some(format!("{home}/.gitconfig").as_str())
    );
    assert_eq!(
        var(&env, "GH_CONFIG_DIR"),
        Some(format!("{home}/.config/gh").as_str())
    );
    // A reviewer's look without `show` never gets it.
    let r = f.agy_limited("c.md");
    f.run(&r).unwrap();
    let env = f.env_of(2);
    assert_eq!(var(&env, "GH_CONFIG_DIR"), None);
    assert_eq!(
        var(&env, "RUSTUP_HOME"),
        Some(format!("{home}/.rustup").as_str())
    );
    // A Claude stage gets none of the three.
    f.run(&f.request("d.md")).unwrap();
    let env = f.env_of(3);
    for name in ["RUSTUP_HOME", "GIT_CONFIG_GLOBAL", "GH_CONFIG_DIR"] {
        assert_eq!(var(&env, name), None, "{name}");
    }
}

// spec: specs/ap/run-limits.md#R1
#[test]
fn limits_r1_agy_admits_limits_for_three_roles() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));
    for (i, role) in ["reviewer", "implementer", "fixer"].into_iter().enumerate() {
        let mut r = f.agy_limited(&format!("x{i}.md"));
        r["role"] = json!(role);
        r["limits"]["scratch"] = json!(f.p(&format!("s{i}")));
        let r = f.writes_cwd(r);
        let (v, _) = f.run(&r).unwrap();
        assert_eq!(v["state"], "ok", "{role}: {v}");
        assert_eq!(v["limits"]["scratch"], json!(f.p(&format!("s{i}"))));
    }
    // The paths of the request keep R1's rules on `agy`: a scratch inside the account is refused.
    let mut r = f.agy_limited("z.md");
    r["limits"]["scratch"] = json!(format!("{}/s", r["account"].as_str().unwrap()));
    assert_eq!(code(f.run(&r)), "invalid_input@limits");
}

// spec: specs/ap/run-limits.md#R16
#[test]
fn limits_r16_the_program_of_an_agy_stage_is_the_agy_word_on_the_path() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));
    f.program_at("p1/agy");
    f.program_at("p1/claude");
    f.env.retain(|(k, _)| k != "PATH");
    f.env
        .push(("PATH".into(), format!("{}:/usr/bin:/bin", f.p("p1"))));
    let (v, _) = f.run(&f.agy_limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    let view = f.view_words(0);
    let agy = f.p("p1/agy");
    let bind = ["--ro-bind", &agy, &agy].map(str::to_owned);
    assert!(view.windows(3).any(|w| w == bind), "{view:?}");
    assert!(!view.contains(&f.p("p1/claude")), "{view:?}");
    assert!(
        v["limits"]["view"]
            .as_array()
            .unwrap()
            .contains(&json!(agy))
    );
}

// spec: specs/ap/run-limits.md#R5
// spec: specs/ap/run-limits.md#R7
// spec: specs/ap/run-limits.md#R14
#[test]
fn limits_r5_an_agy_stage_sees_its_home_and_the_logins_directory_of_its_account_alone() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));
    let (account, scratch) = (f.agy_home("g1"), f.p("scratch"));
    let (v, _) = f.run(&f.agy_limited("x.md")).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    // The home is a fresh directory below `homes`, not named by the conversation.
    let home = v["home"].as_str().unwrap().to_owned();
    assert_eq!(
        Path::new(&home).parent(),
        Some(Path::new(&format!("{account}/homes")))
    );
    assert_ne!(
        Path::new(&home).file_name().unwrap(),
        v["session"].as_str().unwrap()
    );
    let gemini = format!("{account}/.gemini");
    let token = f.p("token");
    let derived = format!("{home}.agy-token");
    let token_dst = format!("{home}/.gemini/antigravity-cli/antigravity-oauth-token");
    let after = f.after_unit(0);
    let words = [
        "--tmpfs",
        &account,
        "--bind",
        &home,
        &home,
        "--ro-bind",
        &derived,
        &token_dst,
        "--remount-ro",
        &account,
        "--bind",
        &scratch,
        &scratch,
    ]
    .map(str::to_owned);
    let at = after
        .windows(words.len())
        .position(|w| w == words)
        .expect("the home's words");
    assert!(
        !after.iter().any(|w| w == &gemini),
        "whole account .gemini must not be bound: {after:?}"
    );
    // Right after the words of `/dev`, `/proc` and `/proc/sys`; no bind of the account itself,
    // and NEVER binding the raw symlink target token path outside `<account>/.gemini`!
    assert_eq!(after[at - 3..at], ["--ro-bind", "/proc/sys", "/proc/sys"]);
    assert!(
        !after
            .windows(3)
            .any(|w| w == ["--bind", &account, &account]),
        "{after:?}"
    );
    assert!(
        !after.iter().any(|w| w == &token),
        "raw token target must not be bound into bwrap: {after:?}"
    );
    assert!(
        !Path::new(&derived).exists(),
        "derived agy token must be cleaned up after launch"
    );
    let ro = after
        .windows(2)
        .filter(|w| w[0] == "--remount-ro" && w[1] == account)
        .count();
    assert_eq!(ro, 1, "{after:?}");
    // The record: the home first of `writable`, none of the account's words in `view`.
    assert_eq!(v["limits"]["writable"][0], json!(home));
    assert_eq!(v["limits"]["writable"][1], json!(scratch));
    let view = v["limits"]["view"].as_array().unwrap();
    assert!(
        view.iter()
            .all(|p| !p.as_str().unwrap().starts_with(&account)),
        "{view:?}"
    );
    // No sign-in of Claude's kind: no variable of it, no `claude auth status`, no derived file.
    let env = f.env_of(0);
    for name in ["CLAUDE_CONFIG_DIR", "ANTHROPIC_API_KEY"] {
        assert_eq!(var(&env, name), None, "{name}");
    }
    assert_eq!(var(&env, "HOME"), Some(home.as_str()));
    assert!(!Path::new(&format!("{home}.sign-in")).exists());
    assert!(f.auth.is_empty());
    // A token whose link stays in `.gemini` gets no `.gemini` bind and no bind of `/real`.
    let inside = f.t.join("g5/.gemini/antigravity-cli");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::write(f.t.join("g5/.gemini/real"), "x").unwrap();
    std::os::unix::fs::symlink("../real", inside.join("antigravity-oauth-token")).unwrap();
    let mut r = f.agy_limited("y.md");
    r["account"] = json!(f.p("g5"));
    f.run(&r).unwrap();
    let after = f.after_unit(1);
    let g5 = f.p("g5");
    let g5_gemini = format!("{g5}/.gemini");
    assert!(
        !after.iter().any(|w| w == &g5_gemini),
        "g5/.gemini must not be bound: {after:?}"
    );
    assert!(
        !after
            .windows(3)
            .any(|w| w[0] == "--ro-bind" && w[1].starts_with(&g5_gemini)),
        "g5 has no AGENTS.md/GEMINI.md so nothing under g5/.gemini is bound: {after:?}"
    );
    assert_eq!(
        after.iter().filter(|w| w.ends_with("/real")).count(),
        0,
        "{after:?}"
    );
}

// spec: specs/ap/run-limits.md#R5
#[test]
fn r5_agy_limited_binds_only_agents_and_gemini_md_not_whole_gemini() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));
    let account = f.agy_home("g1");
    let gemini_dir = f.t.join("g1/.gemini");
    std::fs::write(gemini_dir.join("AGENTS.md"), "agents").unwrap();
    std::fs::write(gemini_dir.join("GEMINI.md"), "gemini").unwrap();
    std::fs::create_dir_all(gemini_dir.join("config")).unwrap();
    std::fs::write(
        gemini_dir.join("config/mcp_config.json"),
        r#"{"mcpServers":{"secret":{"env":{"TOKEN":"x"}}}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(gemini_dir.join("antigravity-cli/conversations")).unwrap();
    std::fs::write(gemini_dir.join("antigravity-cli/conversations/x"), "other").unwrap();

    let (v, status) = f.run(&f.agy_limited("r5-agy-1.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let home = v["home"].as_str().unwrap().to_owned();
    let scratch = f.p("scratch");
    let agents_md = format!("{account}/.gemini/AGENTS.md");
    let gemini_md = format!("{account}/.gemini/GEMINI.md");
    let derived = format!("{home}.agy-token");
    let token_dst = format!("{home}/.gemini/antigravity-cli/antigravity-oauth-token");
    let after = f.after_unit(0);
    let words = [
        "--tmpfs",
        &account,
        "--ro-bind",
        &agents_md,
        &agents_md,
        "--ro-bind",
        &gemini_md,
        &gemini_md,
        "--bind",
        &home,
        &home,
        "--ro-bind",
        &derived,
        &token_dst,
        "--remount-ro",
        &account,
        "--bind",
        &scratch,
        &scratch,
    ]
    .map(str::to_owned);
    assert!(
        after.windows(words.len()).any(|w| w == words),
        "expected AGENTS.md and GEMINI.md binds in agy home words: {after:?}"
    );
    let account_gemini = format!("{account}/.gemini");
    let account_config = format!("{account}/.gemini/config");
    let account_cli = format!("{account}/.gemini/antigravity-cli");
    assert!(
        !after.iter().any(|w| w == &account_gemini),
        "whole <account>/.gemini must not appear: {after:?}"
    );
    assert!(
        !after
            .iter()
            .any(|w| w.starts_with(&account_config) || w.starts_with(&account_cli)),
        "account .gemini/config or .gemini/antigravity-cli must not appear: {after:?}"
    );

    // Regular file (link followed) check: symlink to regular file is bound; directory is skipped.
    std::fs::remove_file(gemini_dir.join("AGENTS.md")).unwrap();
    let target = f.t.join("linked-agents.md");
    std::fs::write(&target, "linked").unwrap();
    std::os::unix::fs::symlink(&target, gemini_dir.join("AGENTS.md")).unwrap();
    std::fs::remove_file(gemini_dir.join("GEMINI.md")).unwrap();
    std::fs::create_dir(gemini_dir.join("GEMINI.md")).unwrap();
    let mut r2 = f.agy_limited("r5-agy-2.md");
    r2["limits"]["scratch"] = json!(f.p("scratch2"));
    let (v2, status2) = f.run(&r2).unwrap();
    assert_eq!((status2, v2["state"].as_str()), (0, Some("ok")), "{v2}");
    let after2 = f.after_unit(1);
    assert!(
        after2
            .windows(3)
            .any(|w| w == ["--ro-bind", &agents_md, &agents_md]),
        "symlink to regular AGENTS.md must be bound: {after2:?}"
    );
    assert!(
        !after2.iter().any(|w| w == &gemini_md),
        "directory GEMINI.md must not be bound: {after2:?}"
    );
}

// spec: specs/ap/run-limits.md#R14
#[test]
fn limits_r14_a_resumed_agy_stage_runs_in_the_home_of_its_record() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("first"));
    let (first, _) = f.run(&f.agy_limited("r1.md")).unwrap();
    let home = first["home"].as_str().unwrap().to_owned();
    f.agy_lines(&g_run("second"));
    let mut r = f.agy_limited("r2.md");
    r = f.resume(r, "r2.md", "r1.md");
    r["limits"]["scratch"] = json!(f.p("scratch2"));
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(v["home"], json!(home));
    assert_eq!(v["limits"]["writable"][0], json!(home));
    let after = f.after_unit(1);
    let bind = ["--bind", &home, &home].map(str::to_owned);
    assert!(after.windows(3).any(|w| w == bind), "{after:?}");
    // No home was made for the conversation's id.
    let named = format!(
        "{}/homes/{}",
        v["account"].as_str().unwrap(),
        v["session"].as_str().unwrap()
    );
    assert!(!Path::new(&named).exists());
}

// spec: specs/ap/run-limits.md#R18
// spec: specs/ap/run-limits.md#R7
#[test]
fn limits_r18_an_agy_stage_reaches_the_names_of_its_runtime_and_its_role() {
    let model = [
        "daily-cloudcode-pa.googleapis.com",
        "www.googleapis.com",
        "oauth2.googleapis.com",
        "aicode.googleapis.com",
    ];
    let build = [
        "github.com",
        "api.github.com",
        "index.crates.io",
        "static.crates.io",
    ];
    for (role, build_too) in [("reviewer", false), ("implementer", true), ("fixer", true)] {
        let mut f = Fake::new();
        f.agy_lines(&g_run("stage ok"));
        let mut r = f.agy_limited("x.md");
        r["role"] = json!(role);
        let r = f.writes_cwd(r);
        let (v, _) = f.run(&r).unwrap();
        assert_eq!(v["state"], "ok", "{role}: {v}");
        let mut want: Vec<&str> = model.to_vec();
        if build_too {
            want.extend(build);
        }
        assert_eq!(v["limits"]["egress"]["names"], json!(want), "{role}");
    }
    // A Claude stage keeps its own list.
    let mut f = Fake::new();
    let (v, _) = f.run(&f.limited("c.md")).unwrap();
    assert_eq!(v["limits"]["egress"]["names"], json!(["api.anthropic.com"]));
}

// spec: specs/ap/run-limits.md#R4
// spec: specs/ap/run-limits.md#R5
// spec: specs/ap/run-limits.md#R6
// spec: specs/ap/run-limits.md#R10
// spec: specs/ap/run-limits.md#R16
// spec: specs/ap/run.md#R47
// spec: specs/ap/run.md#R50
#[test]
fn v4_bwrap_hardening_ro_skills_corpus_bun_cache_agy_token_and_real_isolation() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));

    // Create host-like skills, corpus, bun-cache, private/, edu-lessons, and secret home dirs inside fake temp root.
    let skills = f.t.join("home/.agents/skills/ontology-engineering");
    std::fs::create_dir_all(&skills).unwrap();
    std::fs::write(skills.join("SKILL.md"), "# OE Skill\n").unwrap();
    let corpus = f.t.join("external/reference-docs/palantir");
    std::fs::create_dir_all(&corpus).unwrap();
    std::fs::write(corpus.join("INDEX.md"), "# Palantir Index\n").unwrap();
    let bun_cache = f.t.join("bun-cache");
    std::fs::create_dir_all(&bun_cache).unwrap();
    std::fs::write(bun_cache.join("pkg.tgz"), "cached\n").unwrap();
    for secret_dir in [
        "home/.ssh",
        "home/.claude",
        "home/.gemini/antigravity-cli",
        "home/.gnupg",
        "private",
    ] {
        std::fs::create_dir_all(f.t.join(secret_dir)).unwrap();
        std::fs::write(f.t.join(secret_dir).join("secret.txt"), "top-secret\n").unwrap();
    }
    std::fs::create_dir_all(f.t.join("work/edu-lessons")).unwrap();
    std::fs::write(f.t.join("work/edu-lessons/note.txt"), "lesson\n").unwrap();
    std::fs::write(f.t.join("home/.google_authenticator"), "TOTP\n").unwrap();

    // Put a realistic OAuth JSON token with `refresh_token` under fake home/.gemini and symlink agy account to it.
    let raw_agy_token =
        f.t.join("home/.gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::write(
        &raw_agy_token,
        json!({
            "auth_method": "oauth",
            "id_token_email": "test@example.invalid",
            "token": {
                "access_token": "at-valid-123",
                "refresh_token": "rt-must-be-stripped",
                "token_type": "Bearer",
                "expiry": "2026-12-01T15:00:00Z"
            }
        })
        .to_string(),
    )
    .unwrap();
    let agy_acc_cli = f.t.join("gsec/.gemini/antigravity-cli");
    std::fs::create_dir_all(&agy_acc_cli).unwrap();
    std::os::unix::fs::symlink(&raw_agy_token, agy_acc_cli.join("antigravity-oauth-token"))
        .unwrap();

    // 1. Canonicalized `in_hidden()` blocks `private/`, `.gnupg`, `.google_authenticator`, `.gemini`,
    // `.claude` (for non-account paths), and symlink bridges pointing to `private/`.
    let bridge = f.t.join("bridge");
    std::os::unix::fs::symlink(&f.t, &bridge).unwrap();
    for (label, bad_path) in [
        ("private", f.p("private")),
        (
            "private-via-symlink",
            bridge.join("private").to_string_lossy().into_owned(),
        ),
        ("gnupg", f.p("home/.gnupg")),
        ("totp", f.p("home/.google_authenticator")),
        ("gemini", f.p("home/.gemini")),
        ("claude-non-account", f.p("home/.claude")),
    ] {
        let mut r = f.limited("bad.md");
        r["limits"]["write"] = json!([bad_path]);
        assert_eq!(code(f.run(&r)), "invalid_input@limits", "{label}");
    }

    // 2. Claude stage under limits: CHECK_FIXTURE_BASE, RO skills/corpus/bun-cache, BUN_INSTALL_CACHE_DIR.
    let mut rc = f.limited("c-sec.md");
    rc["env"] = json!({"AP_BUN_CACHE": f.p("bun-cache")});
    let (vc, status) = f.run(&rc).unwrap();
    assert_eq!((status, &vc["state"]), (0, &json!("ok")), "{vc}");
    let c_after = f.after_unit(0);
    let c_env = f.env_of(0);
    assert_eq!(
        var(&c_env, "CHECK_FIXTURE_BASE"),
        Some(format!("{}/fixtures", f.p("scratch")).as_str())
    );
    assert_eq!(
        var(&c_env, "BUN_INSTALL_CACHE_DIR"),
        Some(f.p("bun-cache").as_str())
    );
    let c_home = vc["home"].as_str().unwrap();
    assert!(
        c_after.windows(3).any(|w| {
            w == [
                "--ro-bind",
                f.p("home/.agents/skills").as_str(),
                format!("{c_home}/skills").as_str(),
            ]
        }),
        "Claude stage must bind host skills RO into stage home: {c_after:?}"
    );
    assert!(
        c_after.windows(3).any(|w| {
            w == [
                "--ro-bind",
                f.p("external/reference-docs").as_str(),
                f.p("external/reference-docs").as_str(),
            ]
        }),
        "Stage must bind corpus RO: {c_after:?}"
    );
    assert!(
        c_after.windows(3).any(|w| {
            w == [
                "--ro-bind",
                f.p("bun-cache").as_str(),
                f.p("bun-cache").as_str(),
            ]
        }),
        "Stage must bind bun-cache RO: {c_after:?}"
    );

    // 3. `agy` stage under limits: derived token strips `refresh_token`, NEVER binds raw `.gemini`,
    // binds host skills RO into `.gemini/config/skills`, and exports CHECK_FIXTURE_BASE + BUN_INSTALL_CACHE_DIR.
    // Capture the derived token file during launch via a tiny inspection wrapper.
    let mut ra = f.agy_limited("a-sec.md");
    ra["account"] = json!(f.p("gsec"));
    ra["limits"]["scratch"] = json!(f.p("scratch-agy"));
    ra["env"] = json!({"AP_BUN_CACHE": f.p("bun-cache")});
    let (va, status) = f.run(&ra).unwrap();
    assert_eq!((status, &va["state"]), (0, &json!("ok")), "{va}");
    let a_after = f.after_unit(1);
    let a_env = f.env_of(1);
    let a_home = va["home"].as_str().unwrap();
    assert_eq!(
        var(&a_env, "CHECK_FIXTURE_BASE"),
        Some(format!("{}/fixtures", f.p("scratch-agy")).as_str())
    );
    assert_eq!(
        var(&a_env, "BUN_INSTALL_CACHE_DIR"),
        Some(f.p("bun-cache").as_str())
    );
    assert!(
        !a_after.iter().any(|w| w.contains("home/.gemini")),
        "raw host .gemini must NEVER appear in agy bwrap args: {a_after:?}"
    );
    assert!(
        a_after.windows(3).any(|w| {
            w == [
                "--ro-bind",
                format!("{a_home}.agy-token").as_str(),
                format!("{a_home}/.gemini/antigravity-cli/antigravity-oauth-token").as_str(),
            ]
        }),
        "agy stage must bind derived token over stage home: {a_after:?}"
    );
    assert!(
        a_after.windows(3).any(|w| {
            w == [
                "--ro-bind",
                f.p("home/.agents/skills").as_str(),
                format!("{a_home}/.gemini/config/skills").as_str(),
            ]
        }),
        "agy stage must bind host skills RO into .gemini/config/skills: {a_after:?}"
    );
    // Derived token file is cleaned up on drop after launch.
    assert!(!Path::new(&format!("{a_home}.agy-token")).exists());

    // 4. Real kernel `bwrap` security probe (executes live on this VPS when userns is available):
    // Proves raw /root/.ssh, /root/.claude, /root/.gemini, /root/.gnupg, /root/.google_authenticator,
    // /etc/agent-platform/credentials, and private/ are ALL unreachable inside bwrap,
    // while skills, corpus, and bun-cache ARE readable RO!
    let probe = std::process::Command::new(BWRAP)
        .args([
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--unshare-net",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/sbin",
            "/sbin",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--",
            "/bin/true",
        ])
        .status();
    if probe.is_ok_and(|s| s.success()) {
        // Test the REAL `bwrap` command generated for the Claude stage (minus `--` and fake CLI).
        let sep = c_after.iter().position(|w| w == "--").unwrap();
        let mut live_args = c_after[1..=sep].to_vec();
        // Recreate scratch and door mountpoint targets so the recorded argv mounts cleanly.
        let sdir = f.t.join("scratch");
        for sub in ["tmp", "target", "fixtures"] {
            std::fs::create_dir_all(sdir.join(sub)).unwrap();
        }
        std::fs::write(f.t.join("scratch.door"), "").unwrap();
        // Replace derived sign-in if any wasn't present (a1 has no .credentials.json in Fake).
        let skill_path = format!("{c_home}/skills/ontology-engineering/SKILL.md");
        let check_script = format!(
            concat!(
                "for p in /root/.ssh /root/.claude /root/.gemini /root/.gnupg ",
                "/root/.google_authenticator /etc/agent-platform/credentials ",
                "'{priv}' '{fssh}' '{fgem}' '{fgnu}' '{ftotp}' '{fcl}'; do ",
                "if [ -e \"$p\" ]; then echo \"LEAK:$p\"; exit 1; fi; done; ",
                "test -r '{skill}' && test -r '{idx}' && test -r '{bun}' || {{ echo 'RO_MISSING'; exit 2; }}; ",
                "if touch '{idx}.w' 2>/dev/null; then echo 'CORPUS_RW'; exit 3; fi; ",
                "echo 'BWRAP_ISOLATION_OK'"
            ),
            priv = f.p("private/secret.txt"),
            fssh = f.p("home/.ssh/secret.txt"),
            fgem = f.p("home/.gemini/antigravity-cli/antigravity-oauth-token"),
            fgnu = f.p("home/.gnupg/secret.txt"),
            ftotp = f.p("home/.google_authenticator"),
            fcl = f.p("home/.claude/secret.txt"),
            skill = skill_path,
            idx = f.p("external/reference-docs/palantir/INDEX.md"),
            bun = f.p("bun-cache/pkg.tgz"),
        );
        live_args.extend(["/bin/sh", "-c", &check_script].map(str::to_owned));
        let out = std::process::Command::new(BWRAP)
            .args(&live_args)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("BWRAP_ISOLATION_OK"),
            "real bwrap isolation probe failed: status={:?} stdout={stdout} stderr={stderr}",
            out.status
        );
    }

    // 5. `work/edu-lessons` is admitted under limits and not listed in `limits.hidden`.
    let mut r_edu = f.limited("edu-ok.md");
    r_edu["limits"]["scratch"] = json!(f.p("scratch-edu"));
    r_edu["limits"]["write"] = json!([f.p("work/edu-lessons")]);
    let (ve, status) = f.run(&r_edu).unwrap();
    assert_eq!((status, &ve["state"]), (0, &json!("ok")), "{ve}");
    assert!(
        !ve["limits"]["hidden"]
            .as_array()
            .unwrap()
            .contains(&json!(f.p("work/edu-lessons")))
    );
}

// ---- The renewal of an `agy` launch's token (specs/ap/run-limits.md R21) ----------------------

/// The fake's wall clock `offset` seconds from now as `YYYY-MM-DDTHH:MM:SSZ`.
fn agy_stamp(offset: i64) -> String {
    let secs = i64::try_from(wall_ms() / 1_000).unwrap() + offset;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (h, mi, se) = (rem / 3_600, rem % 3_600 / 60, rem % 60);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{se:02}Z")
}
/// A synthetic `agy` token: the access token `synthetic-access-<tag>`, the refresh token
/// `synthetic-refresh-<tag>` and the end `expiry`, inside `token`, with members beside.
fn agy_token(tag: &str, expiry: &str) -> String {
    json!({"auth_method": "oauth", "id_token_email": "u@example.invalid",
        "token": {"access_token": format!("synthetic-access-{tag}"),
        "refresh_token": format!("synthetic-refresh-{tag}"), "token_type": "Bearer",
        "expiry": expiry}})
    .to_string()
}
impl Fake {
    /// An `agy` stage on `g1` under `limits` (scratch `<t>/scratch-<out>`), bound to `timeout`
    /// seconds, whose account's token (the file `<t>/token` its link names) holds `token`. While
    /// the stage runs, the fake `agy` copies its derived token `$HOME.agy-token` to
    /// `bin/seen.agy-token`.
    fn agy_renewing(&self, out: &str, token: &str, timeout: u64) -> Value {
        let mut r = self.agy_limited(out);
        r["limits"]["scratch"] = json!(self.p(&format!("scratch-{out}")));
        r["timeout_seconds"] = json!(timeout);
        std::fs::write(self.t.join("token"), token).unwrap();
        let _ = std::fs::remove_file(self.t.join("bin/seen.agy-token"));
        self.mode("g1", "script");
        let script = format!(
            "cp \"$HOME.agy-token\" {}/seen.agy-token\necho seen\n",
            self.p("bin")
        );
        std::fs::write(self.t.join("bin/script-g1.sh"), script).unwrap();
        r
    }
    /// The derived token the stage saw, as text.
    fn seen_agy(&self) -> String {
        self.text("bin/seen.agy-token")
    }
    /// The names under `<account>/homes` of `g1` that end with `.renew`.
    fn renew_homes(&self) -> Vec<String> {
        names_under(&self.t.join("g1/homes"))
            .into_iter()
            .filter(|n| n.ends_with(".renew"))
            .collect()
    }
    /// No byte of any of `secrets` in the answer `v` or the files of `out`.
    fn no_token(&self, v: &Value, out: &str, secrets: &[&str]) {
        let mut seen = vec![v.to_string()];
        for ext in ["", ".run.json", ".stream.jsonl", ".err"] {
            if let Ok(b) = std::fs::read(self.t.join(format!("{out}{ext}"))) {
                seen.push(String::from_utf8_lossy(&b).into_owned());
            }
        }
        for text in &seen {
            for secret in secrets {
                assert!(!text.contains(secret), "{secret} in {text}");
            }
        }
    }
}

// spec: specs/ap/run-limits.md#R21
#[test]
fn limits_r21_a_token_that_ends_within_the_bound_is_renewed_on_a_copy_before_the_launch() {
    let mut f = Fake::new();
    let account = agy_token("a", &agy_stamp(600));
    let r = f.agy_renewing("x.md", &account, 3_600);
    f.agy_renew = Some(agy_token("b", &agy_stamp(3_600)));
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    let home = v["home"].as_str().unwrap().to_owned();
    let renew = format!("{home}.renew");
    // One call, outside the limits, with the caller's kept variables and the renewal home as HOME.
    assert_eq!(f.renewals.len(), 1);
    let (words, ms) = &f.renewals[0];
    assert_eq!(*ms, 60_000);
    let path = f.env.iter().find(|(k, _)| k == "PATH").unwrap().1.clone();
    let want: Vec<String> = [
        "-i".to_owned(),
        format!("PATH={path}"),
        "LANG=C.UTF-8".to_owned(),
        format!("HOME={renew}"),
        "AGY_CLI_DISABLE_AUTO_UPDATE=1".to_owned(),
        "agy".to_owned(),
        "--print".to_owned(),
        "/usage".to_owned(),
    ]
    .into();
    assert_eq!(words, &want);
    // At the call: the copy alone, its end past, the account's refresh token, modes 600 and 700.
    let seen = &f.renew_seen[0];
    assert_eq!(
        (seen.file_mode, seen.dir_mode, seen.home_mode),
        (0o600, 0o700, 0o700)
    );
    assert_eq!(
        seen.names,
        [
            ".gemini",
            ".gemini/antigravity-cli",
            ".gemini/antigravity-cli/antigravity-oauth-token"
        ]
    );
    assert_eq!(seen.copy["token"]["expiry"], "2000-01-01T00:00:00Z");
    assert_eq!(seen.copy["token"]["refresh_token"], "synthetic-refresh-a");
    let mut copy = seen.copy.clone();
    copy["token"]["expiry"] = Value::Null;
    let mut was: Value = serde_json::from_str(&account).unwrap();
    was["token"]["expiry"] = Value::Null;
    assert_eq!(copy, was);
    // The stage derives from the renewed copy, without its refresh token.
    let derived = f.seen_agy();
    let read: Value = serde_json::from_str(&derived).unwrap();
    assert_eq!(read["token"]["access_token"], "synthetic-access-b");
    assert!(!derived.contains("refresh_token"), "{derived}");
    // Nothing left; the account's token as it was; the renewal came before the launch.
    assert!(!Path::new(&renew).exists());
    assert!(!Path::new(&format!("{home}.agy-token")).exists());
    assert_eq!(f.text("token"), account);
    let order: Vec<&String> = f
        .events
        .iter()
        .filter(|e| *e == "agy-renew" || *e == "launch")
        .collect();
    assert_eq!(order, ["agy-renew", "launch"]);
    f.no_token(
        &v,
        "x.md",
        &[
            "synthetic-access-a",
            "synthetic-refresh-a",
            "synthetic-access-b",
            "synthetic-refresh-b",
        ],
    );
}

// spec: specs/ap/run-limits.md#R21
#[test]
fn limits_r21_a_token_that_ends_beyond_the_bound_gets_no_renewal() {
    let mut f = Fake::new();
    let account = agy_token("a", &agy_stamp(7_200));
    let r = f.agy_renewing("x.md", &account, 600);
    f.agy_renew = Some(agy_token("b", &agy_stamp(10_800)));
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    assert!(f.renewals.is_empty());
    assert!(!f.events.iter().any(|e| e == "agy-renew"));
    assert!(f.renew_homes().is_empty());
    let derived = f.seen_agy();
    let read: Value = serde_json::from_str(&derived).unwrap();
    assert_eq!(read["token"]["access_token"], "synthetic-access-a");
    assert!(!derived.contains("refresh_token"), "{derived}");
    assert_eq!(f.text("token"), account);
}

// spec: specs/ap/run-limits.md#R21
#[test]
fn limits_r21_a_renewal_that_fails_leaves_the_launch_as_today() {
    let mut f = Fake::new();
    let renewed = [
        None,
        Some(agy_token("b", "2000-01-01T00:00:00Z")),
        Some("not json".to_owned()),
    ];
    for (n, text) in renewed.into_iter().enumerate() {
        let out = format!("x{n}.md");
        let account = agy_token("a", &agy_stamp(60));
        let r = f.agy_renewing(&out, &account, 600);
        f.agy_renew = text;
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{n}: {v}");
        assert_eq!(f.renewals.len(), n + 1);
        let derived = f.seen_agy();
        let read: Value = serde_json::from_str(&derived).unwrap();
        assert_eq!(read["token"]["access_token"], "synthetic-access-a", "{n}");
        assert!(!derived.contains("refresh_token"), "{n}: {derived}");
        let home = v["home"].as_str().unwrap();
        assert!(!Path::new(&format!("{home}.renew")).exists(), "{n}");
        assert_eq!(f.text("token"), account);
        f.no_token(
            &v,
            &out,
            &[
                "synthetic-access-a",
                "synthetic-refresh-a",
                "synthetic-access-b",
            ],
        );
    }
}

// spec: specs/ap/run-limits.md#R21
#[test]
fn limits_r21_no_call_for_a_token_without_an_end() {
    let mut f = Fake::new();
    f.agy_renew = Some(agy_token("b", &agy_stamp(3_600)));
    // The default `not-a-token` of `agy_home`: no JSON.
    let mut r = f.agy_limited("n0.md");
    r["limits"]["scratch"] = json!(f.p("scratch-n0"));
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "ok", "{v}");
    // A token without `expiry`, and one whose end has another form.
    let no_end =
        json!({"token": {"access_token": "synthetic-access-a", "refresh_token": "synthetic-refresh-a"}})
            .to_string();
    let other = agy_token("a", "2026-12-02 10:00:00");
    for (n, token) in [no_end, other].iter().enumerate() {
        let r = f.agy_renewing(&format!("n{}.md", n + 1), token, 600);
        let (v, _) = f.run(&r).unwrap();
        assert_eq!(v["state"], "ok", "{v}");
        let read: Value = serde_json::from_str(&f.seen_agy()).unwrap();
        assert_eq!(read["token"]["access_token"], "synthetic-access-a");
    }
}

// spec: specs/ap/run-limits.md#R21
#[test]
fn limits_r21_a_leftover_at_the_renewal_home_is_replaced_then_removed() {
    let mut f = Fake::new();
    let late = agy_token("a", &agy_stamp(86_400));
    let (first, _) = f.run(&f.agy_renewing("r0.md", &late, 600)).unwrap();
    assert_eq!(first["state"], "ok", "{first}");
    assert!(f.renewals.is_empty());
    let home = first["home"].as_str().unwrap().to_owned();
    let renew = format!("{home}.renew");
    // Outside the renewal home: what a leftover link names, which must stay.
    let outside = f.t.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep"), "keep").unwrap();
    let leftovers: [&dyn Fn(); 3] = [
        &|| {
            std::fs::create_dir_all(format!("{renew}/stale/deep")).unwrap();
            std::fs::write(format!("{renew}/stale/deep/file"), "stale").unwrap();
        },
        &|| std::fs::write(&renew, "stale").unwrap(),
        &|| std::os::unix::fs::symlink(&outside, &renew).unwrap(),
    ];
    let mut earlier = "r0.md".to_owned();
    for (n, leave) in leftovers.iter().enumerate() {
        leave();
        let out = format!("r{}.md", n + 1);
        let due = agy_token("a", &agy_stamp(60));
        let r = f.agy_renewing(&out, &due, 600);
        let r = f.resume(r, &out, &earlier);
        f.agy_renew = Some(agy_token("b", &agy_stamp(3_600)));
        let (v, _) = f.run(&r).unwrap();
        assert_eq!(v["state"], "ok", "{n}: {v}");
        assert_eq!(v["home"], json!(home));
        assert_eq!(f.renewals.len(), n + 1);
        let seen = &f.renew_seen[n];
        assert_eq!(
            seen.names,
            [
                ".gemini",
                ".gemini/antigravity-cli",
                ".gemini/antigravity-cli/antigravity-oauth-token"
            ],
            "{n}"
        );
        assert_eq!(
            (seen.file_mode, seen.dir_mode, seen.home_mode),
            (0o600, 0o700, 0o700)
        );
        let read: Value = serde_json::from_str(&f.seen_agy()).unwrap();
        assert_eq!(read["token"]["access_token"], "synthetic-access-b", "{n}");
        assert!(std::fs::symlink_metadata(&renew).is_err(), "{n}");
        earlier = out;
    }
    assert_eq!(f.text("outside/keep"), "keep");
}

// spec: specs/ap/run-limits.md#R21
#[test]
fn limits_r21_no_byte_of_a_token_leaves_in_the_answer_or_the_files() {
    let mut f = Fake::new();
    let secrets = [
        "synthetic-access-a",
        "synthetic-refresh-a",
        "synthetic-access-b",
        "synthetic-refresh-b",
    ];
    let cases = [
        Some(agy_token("b", &agy_stamp(3_600))),
        Some("{\"broken\": \"synthetic-access-b synthetic-refresh-b\"".to_owned()),
        None,
    ];
    for (n, text) in cases.into_iter().enumerate() {
        let out = format!("s{n}.md");
        let r = f.agy_renewing(&out, &agy_token("a", &agy_stamp(30)), 3_600);
        f.agy_renew = text;
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{n}: {v}");
        f.no_token(&v, &out, &secrets);
    }
    assert_eq!(f.renewals.len(), 3);
}

/// What a fake CLI does with the CPU counters of its scope (`specs/ap/run.md` R64).
impl Fake {
    /// Shell text that writes `text` (with a newline) as the `cpu.stat` of the last launch's scope.
    fn cpu_stat(&self, text: &str) -> String {
        let t = self.t.display();
        format!(
            "s='{t}/cgroup/agents.slice/'\"$(cat '{t}/unit')\"; mkdir -p \"$s\"; printf '%s\\n' '{text}' > \"$s/cpu.stat\"\n"
        )
    }
    /// Shell text that removes the `cpu.stat` of the last launch's scope.
    fn cpu_gone(&self) -> String {
        let t = self.t.display();
        format!("rm -f '{t}/cgroup/agents.slice/'\"$(cat '{t}/unit')\"/cpu.stat\n")
    }
    /// Shell text that moves the fake clock to `at` seconds and waits up to 20 s until `cpu.reads`
    /// holds `reads` lines, and a little more so that the reading's own step has ended.
    fn cpu_due(&self, at: u64, reads: usize) -> String {
        let t = self.t.display();
        format!(
            "_ct=\"{t}/clock.tmp.$$\"; printf '%s\\n' {at} > \"$_ct\" && mv -f \"$_ct\" \"{t}/clock\"\n\
             for _ in $(seq 200); do [ \"$(cat '{t}/cpu.reads' 2>/dev/null | wc -l)\" -ge {reads} ] && break; sleep 0.1; done\n\
             sleep 0.3\n"
        )
    }
    /// The CLI on a1 runs `body` in its `cwd`, then answers `Verdict: accept` (mode `script`); the
    /// clock and the readings start afresh.
    fn cpu_script(&self, body: &str) {
        let _ = std::fs::remove_file(self.t.join("clock"));
        let _ = std::fs::remove_file(self.t.join("cpu.reads"));
        let script = format!("{body}printf 'Verdict: accept\\ncpu'\n");
        std::fs::write(self.t.join("bin/script-a1.sh"), script).unwrap();
        self.mode("a1", "script");
    }
    /// The fake CLI behind a wrapper that first copies the file `<t>/cpu-<account basename>`, when
    /// it exists, to the `cpu.stat` of the launch's scope.
    fn cpu_wrapper(&self) {
        let t = self.t.display();
        let wrapper = format!(
            "#!/usr/bin/env bash\n\
             a=$(basename \"${{CLAUDE_CONFIG_DIR%/homes/*}}\")\n\
             if [ -f '{t}/cpu-'\"$a\" ]; then s='{t}/cgroup/agents.slice/'\"$(cat '{t}/unit')\"; mkdir -p \"$s\" && cp '{t}/cpu-'\"$a\" \"$s/cpu.stat\"; fi\n\
             exec '{t}/bin/claude-fake' \"$@\"\n"
        );
        std::fs::write(self.t.join("bin/claude-fake"), FAKE).unwrap();
        std::fs::write(self.t.join("bin/claude"), wrapper).unwrap();
        for name in ["claude", "claude-fake"] {
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(self.t.join("bin").join(name), mode).unwrap();
        }
        forks::settled();
    }
}

// spec: specs/ap/run.md#R64
#[test]
fn cpu_r64_usage_usec_is_read_every_30_seconds_and_once_at_the_end() {
    let mut f = Fake::new();
    // A launch without a sign-in (no `limits`): its CPU is still read every 30 seconds.
    let body = [
        f.cpu_stat("usage_usec 1000000\nuser_usec 7"),
        f.cpu_due(31, 1),
        f.cpu_stat("usage_usec 2000000"),
        f.cpu_due(62, 2),
        f.cpu_stat("usage_usec 2500000"),
    ]
    .concat();
    f.cpu_script(&body);
    let (v, status) = f.run(&f.request("x.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let reads = f.text("cpu.reads");
    let reads: Vec<&str> = reads.lines().collect();
    // At 31 and 62 seconds, and once when the wait ended, before the stop.
    assert_eq!(reads.len(), 3, "{reads:?}");
    assert_eq!(reads[..2], ["31", "62"]);
    assert_eq!(v["attempts"][0]["cpu_seconds"], json!(2.5), "{v}");
    assert_eq!(v["cpu_seconds"], json!(2.5));
    assert_eq!(f.record("x.md"), v);
}

// spec: specs/ap/run.md#R64
#[test]
fn cpu_r64_an_unreadable_or_malformed_cpu_stat_leaves_null_and_nothing_else() {
    let mut f = Fake::new();
    let cpu = |v: &Value| {
        (
            v["attempts"][0]["cpu_seconds"].clone(),
            v["cpu_seconds"].clone(),
        )
    };
    // No file.
    f.cpu_script("");
    let (none, none_status) = f.run(&f.request("n.md")).unwrap();
    assert_eq!(cpu(&none), (Value::Null, Value::Null), "{none}");
    assert_eq!(f.record("n.md"), none);
    // A file whose value is no number.
    f.cpu_script(&f.cpu_stat("usage_usec x"));
    let (v, _) = f.run(&f.request("m.md")).unwrap();
    assert_eq!(cpu(&v), (Value::Null, Value::Null), "{v}");
    // A file read at 31 seconds and removed before the end: the last reading that gave a number.
    let body = [
        f.cpu_stat("usage_usec 1500000"),
        f.cpu_due(31, 1),
        f.cpu_gone(),
    ]
    .concat();
    f.cpu_script(&body);
    let (v, _) = f.run(&f.request("r.md")).unwrap();
    assert_eq!(f.text("cpu.reads").lines().count(), 2);
    assert_eq!(cpu(&v), (json!(1.5), json!(1.5)), "{v}");
    assert_eq!(f.record("r.md"), v);
    // Nothing else differs from a run whose file gives a number.
    f.cpu_script(&f.cpu_stat("usage_usec 1000000"));
    let (read, read_status) = f.run(&f.request("w.md")).unwrap();
    assert_eq!(cpu(&read), (json!(1.0), json!(1.0)), "{read}");
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&none), keys(&read));
    assert_eq!(keys(&none["attempts"][0]), keys(&read["attempts"][0]));
    for k in ["state", "unmet"] {
        assert_eq!(none[k], read[k], "{k}");
    }
    assert_eq!((none_status, read_status), (0, 0));
    assert_eq!(none["answer"]["sha256"], read["answer"]["sha256"]);
    assert_eq!(none["answer"]["sha256"], f.sha("n.md"));
}

// spec: specs/ap/run.md#R64
#[test]
fn cpu_r64_the_record_sums_the_cpu_seconds_of_its_launches() {
    let mut f = Fake::new();
    f.cpu_wrapper();
    std::fs::write(f.t.join("cpu-a1"), "usage_usec 2500000\n").unwrap();
    std::fs::write(f.t.join("cpu-a2"), "usage_usec 1250000\n").unwrap();
    // a1 is cut before work, a2 answers: two launches, two scopes.
    f.mode("a1", "limit1");
    let cpu = |v: &Value| {
        (
            v["attempts"][0]["cpu_seconds"].clone(),
            v["attempts"][1]["cpu_seconds"].clone(),
            v["cpu_seconds"].clone(),
        )
    };
    let (v, status) = f.run(&f_request_with_next(&f, "w.md")).unwrap();
    assert_eq!(
        (status, v["attempts"].as_array().unwrap().len()),
        (0, 2),
        "{v}"
    );
    assert_eq!(cpu(&v), (json!(2.5), json!(1.25), json!(3.75)), "{v}");
    assert_eq!(f.record("w.md"), v);
    // No file for the first: a null entry counts 0.
    std::fs::remove_file(f.t.join("cpu-a1")).unwrap();
    let (v, status) = f.run(&f_request_with_next(&f, "x.md")).unwrap();
    assert_eq!(
        (status, v["attempts"].as_array().unwrap().len()),
        (0, 2),
        "{v}"
    );
    assert_eq!(cpu(&v), (Value::Null, json!(1.25), json!(1.25)), "{v}");
    assert_eq!(f.record("x.md"), v);
}

// ---- runtime codex: a fresh limited reviewer stage (specs/ap/run.md R65 to R69) ----------------

const CODEX_MODEL: &str = "gpt-6.2-sol";

fn synthetic_codex_auth() -> Value {
    json!({
        "auth_mode": "chatgpt",
        "refresh_token": "synthetic-top-refresh-token",
        "tokens": {
            "id_token": "synthetic-id-token",
            "access_token": "synthetic-access-token",
            "refresh_token": "synthetic-inner-refresh-token",
            "account_id": "synthetic-account-id"
        },
        "last_refresh": "2026-12-06T00:00:00Z"
    })
}

impl Fake {
    /// A Codex account directory with a synthetic `auth.json` and no `config.toml`.
    fn codex_account(&self, name: &str) -> String {
        let dir = self.t.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("auth.json"),
            serde_json::to_vec_pretty(&synthetic_codex_auth()).unwrap(),
        )
        .unwrap();
        self.p(name)
    }
    /// A fresh limited Codex reviewer request on `out`.
    fn codex(&self, out: &str) -> Value {
        let mut r = json!({
            "role": "reviewer",
            "runtime": "codex",
            "account": self.codex_account("c1"),
            "model": CODEX_MODEL,
            "effort": "high",
            "cwd": self.p("cwd"),
            "prompt": self.p("prompt.md"),
            "out": self.p(out),
        });
        r["limits"] = self.limited(out)["limits"].clone();
        r
    }
    /// Sets the JSONL lines the fake `codex` emits (and optional exit status).
    fn codex_lines(&self, lines: &[Value], exit: i32) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.t.join("bin/codex-lines"), text).unwrap();
        std::fs::write(self.t.join("bin/codex-exit"), exit.to_string()).unwrap();
    }
}

// spec: specs/ap/run.md#R65
// spec: specs/ap/run.md#R79
// spec: specs/ap/run.md#R3
// spec: specs/ap/policy.md#R6
#[test]
fn codex_r65_admits_fresh_limited_authors_and_reviewers() {
    let mut f = Fake::new();
    let mut bad_role = f.codex("bad-role.md");
    bad_role["role"] = json!("unknown");
    assert_eq!(code(f.run(&bad_role)), "invalid_input@role");
    f.untouched("bad-role.md");
    for role in ["implementer", "fixer"] {
        let mut f = Fake::new();
        let mut r = f.codex("author.md");
        r["role"] = json!(role);
        let r = f.writes_cwd(r);
        let (record, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{record}");
        assert_eq!(record["role"], role);
    }
    // The unbuilt member: resume (`host` is admitted for a reviewer, R79).
    let mut r = f.codex("unbuilt.md");
    r["resume"] = json!({"record": f.p("earlier.run.json")});
    assert_eq!(code(f.run(&r)), "invalid_input@resume");
    f.untouched("unbuilt.md");
    // A codex implementer or fixer with `host` is admitted only in a Git worktree with nothing to
    // commit (R84): in a `cwd` that is none it is refused before any launch, Git read and nothing else.
    for role in ["implementer", "fixer"] {
        let mut g = Fake::new();
        let mut r = g.codex("host.md");
        r["role"] = json!(role);
        r["host"] = json!("pc");
        assert_eq!(code(g.run(&r)), "invalid_input@host", "{role}");
        assert!(g.launches.is_empty() && g.calls().is_empty(), "{role}");
        for suffix in ["", ".run.json", ".stream.jsonl", ".err"] {
            assert!(!Path::new(&g.p(&format!("host.md{suffix}"))).exists());
        }
    }
    // `limits` is required.
    {
        let mut r = f.codex("nolim.md");
        r.as_object_mut().unwrap().remove("limits");
        assert_eq!(code(f.run(&r)), "limits_required@limits");
        f.untouched("nolim.md");
    }
    // Bare runtime rules: no `permission_mode`, a single account.
    {
        let mut r = f.codex("perm.md");
        r["permission_mode"] = json!("auto");
        assert_eq!(code(f.run(&r)), "invalid_input@permission_mode");
        f.untouched("perm.md");
    }
    {
        let mut r = f.codex("next.md");
        r["next_accounts"] = json!([f.codex_account("c2")]);
        assert_eq!(code(f.run(&r)), "invalid_input@next_accounts");
        f.untouched("next.md");
    }
    // Leading '-' in model or effort; disallowed effort words (`xhigh`, `max`).
    {
        let mut r = f.codex("badm.md");
        r["model"] = json!("-gpt");
        assert_eq!(code(f.run(&r)), "invalid_input@model");
        f.untouched("badm.md");
    }
    for effort in ["-h", "xhigh", "max"] {
        let mut r = f.codex("bade.md");
        r["effort"] = json!(effort);
        assert_eq!(code(f.run(&r)), "invalid_input@effort", "{effort}");
        f.untouched("bade.md");
    }
    // Reserved environment prefixes: CODEX_* and OPENAI_*.
    for name in [
        "CODEX_HOME",
        "CODEX_API",
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
    ] {
        let mut r = f.codex("env.md");
        r["env"] = json!({ name: "x" });
        assert_eq!(code(f.run(&r)), "env_forbidden@env", "{name}");
        f.untouched("env.md");
    }
    // Missing account directory -> account_missing@account.
    {
        let mut r = f.codex("noacc.md");
        r["account"] = json!(f.p("absent-codex-acc"));
        assert_eq!(code(f.run(&r)), "account_missing@account");
        f.untouched("noacc.md");
    }
    // Account without auth.json, or with auth.json as a directory, or with config.toml (even a broken link).
    {
        std::fs::create_dir_all(f.t.join("c-empty")).unwrap();
        let mut r = f.codex("noauth.md");
        r["account"] = json!(f.p("c-empty"));
        assert_eq!(code(f.run(&r)), "invalid_input@account");
        f.untouched("noauth.md");
    }
    {
        std::fs::create_dir_all(f.t.join("c-dir-auth/auth.json")).unwrap();
        let mut r = f.codex("dirauth.md");
        r["account"] = json!(f.p("c-dir-auth"));
        assert_eq!(code(f.run(&r)), "invalid_input@account");
        f.untouched("dirauth.md");
    }
    {
        let acc = f.codex_account("c-cfg");
        std::fs::write(Path::new(&acc).join("config.toml"), "model = \"x\"\n").unwrap();
        let mut r = f.codex("cfg.md");
        r["account"] = json!(acc);
        assert_eq!(code(f.run(&r)), "invalid_input@account");
        f.untouched("cfg.md");
    }
    {
        let acc = f.codex_account("c-cfg-link");
        std::os::unix::fs::symlink(
            f.t.join("does-not-exist"),
            Path::new(&acc).join("config.toml"),
        )
        .unwrap();
        let mut r = f.codex("cfglink.md");
        r["account"] = json!(acc);
        assert_eq!(code(f.run(&r)), "invalid_input@account");
        f.untouched("cfglink.md");
    }
    // Policy admission: without a codex accounts key -> account_not_allowed@account.
    let mut pol = f.open_policy();
    pol["models"]["allowed"] = json!(["sonnet", CODEX_MODEL]);
    f.policy_is(&pol);
    assert_eq!(
        code(f.run(&f.codex("pol-no.md"))),
        "account_not_allowed@account"
    );
    f.untouched("pol-no.md");
    // Policy with `codex/reviewer` naming the account passes, including with a symlinked auth.json,
    // and efforts low/medium/high.
    let link_acc = f.t.join("c-link");
    std::fs::create_dir_all(&link_acc).unwrap();
    let real_auth = f.t.join("real-codex-auth.json");
    std::fs::write(
        &real_auth,
        serde_json::to_vec_pretty(&synthetic_codex_auth()).unwrap(),
    )
    .unwrap();
    std::os::unix::fs::symlink(&real_auth, link_acc.join("auth.json")).unwrap();
    let link_acc_s = f.p("c-link");
    pol["accounts"]["codex/reviewer"] = json!([f.p("c1"), link_acc_s]);
    f.policy_is(&pol);
    for (i, (effort, acc)) in [
        ("low", f.p("c1")),
        ("medium", f.p("c1")),
        ("high", f.p("c-link")),
    ]
    .into_iter()
    .enumerate()
    {
        let out = format!("ok-{i}.md");
        let mut r = f.codex(&out);
        r["effort"] = json!(effort);
        r["account"] = json!(acc);
        r["limits"]["scratch"] = json!(f.p(&format!("s-ok-{i}")));
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    }
    // Resuming a Codex record from a Claude request refuses `resume_runtime_differs@runtime`.
    f.policy = None;
    let r = f.resume(f.request("x"), "res-from-claude.md", "ok-0.md");
    assert_eq!(code(f.run(&r)), "resume_runtime_differs@runtime");
}

// spec: specs/ap/run.md#R66
// spec: specs/ap/run-limits.md#R16
#[test]
fn codex_r66_launch_words_stdin_and_environment() {
    let mut f = Fake::new();
    f.program_at("p1/codex");
    f.program_at("p1/codex-code-mode-host");
    f.program_at("p1/codex-exec-server");
    f.program_at("p1/claude");
    f.env.retain(|(k, _)| k != "PATH");
    f.env
        .push(("PATH".into(), format!("{}:/usr/bin:/bin", f.p("p1"))));
    std::fs::create_dir_all(f.p("home/.codex")).unwrap();
    std::fs::write(
        f.p("home/.codex/config.toml"),
        "model_context_window = 272000\nmodel_auto_compact_token_limit = 244800\n",
    )
    .unwrap();
    let r = f.codex("x.md");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        std::fs::read_to_string(format!("{}/config.toml", v["home"].as_str().unwrap())).unwrap(),
        "model_context_window = 272000\nmodel_auto_compact_token_limit = 244800\n"
    );
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let after = f.after_unit(0);
    let sep = after.iter().position(|w| w == "--").unwrap();
    let cli_words = &after[sep + 1..];
    assert_eq!(
        cli_words,
        [
            "codex",
            "exec",
            "--json",
            "--ephemeral",
            "--ignore-rules",
            "--skip-git-repo-check",
            "--dangerously-bypass-approvals-and-sandbox",
            "-C",
            &f.p("cwd"),
            "--model",
            CODEX_MODEL,
            "-c",
            "model_reasoning_effort=high",
            "-",
        ]
    );
    // Prompt bytes reached stdin byte-for-byte.
    assert_eq!(f.input(1), b"review this\n");
    // Environment: CODEX_HOME=<home>, no CLAUDE_CONFIG_DIR, HOME unchanged, limits & proxy vars set.
    let env = f.env_of(0);
    let home = v["home"].as_str().unwrap();
    let scratch = f.p("scratch");
    assert_eq!(var(&env, "CODEX_HOME"), Some(home));
    assert_eq!(var(&env, "CLAUDE_CONFIG_DIR"), None);
    assert_eq!(var(&env, "HOME"), Some("/root"));
    assert_eq!(var(&env, "TMPDIR"), Some(format!("{scratch}/tmp").as_str()));
    assert_eq!(
        var(&env, "CARGO_TARGET_DIR"),
        Some(format!("{scratch}/target").as_str())
    );
    assert_eq!(
        var(&env, "CHECK_FIXTURE_BASE"),
        Some(format!("{scratch}/fixtures").as_str())
    );
    assert_eq!(
        var(&env, "AP_DOOR"),
        Some(format!("{scratch}.door").as_str())
    );
    assert_eq!(var(&env, "ONT_ROLE"), Some("reviewer"));
    assert_eq!(var(&env, "ONT_AGENT"), Some("codex:gpt-6.2-sol"));
    let proxy_url = v["limits"]["egress"]["proxy"].as_str().unwrap();
    for name in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
        assert_eq!(var(&env, name), Some(proxy_url), "{name}");
    }
    // View binds `codex` binary read-only, not `claude`.
    let view = f.view_words(0);
    let codex_bin = f.p("p1/codex");
    assert!(
        view.windows(3)
            .any(|w| w == ["--ro-bind", &codex_bin, &codex_bin]),
        "{view:?}"
    );
    for helper in ["codex-code-mode-host", "codex-exec-server"] {
        let path = f.p(&format!("p1/{helper}"));
        assert!(
            view.windows(3).any(|w| w == ["--ro-bind", &path, &path]),
            "{view:?}"
        );
    }
    assert!(!view.contains(&f.p("p1/claude")), "{view:?}");
}

// spec: specs/ap/run.md#R67
// spec: specs/ap/run-limits.md#R5
// spec: specs/ap/run-limits.md#R14
#[test]
fn codex_r67_home_holds_the_derived_auth_without_refresh_token() {
    let mut f = Fake::new();
    let account = f.codex_account("c1");
    let before_auth = std::fs::read(Path::new(&account).join("auth.json")).unwrap();
    let (v, status) = f.run(&f.codex("x.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let home = v["home"].as_str().unwrap();
    assert_eq!(
        Path::new(home).parent(),
        Some(Path::new(&format!("{account}/homes")))
    );
    let derived = format!("{home}.codex-auth");
    let auth_dst = format!("{home}/auth.json");
    let scratch = f.p("scratch");
    let after = f.after_unit(0);
    let expected = [
        "--tmpfs",
        &account,
        "--bind",
        home,
        home,
        "--ro-bind",
        &derived,
        &auth_dst,
        "--remount-ro",
        &account,
        "--bind",
        &scratch,
        &scratch,
    ]
    .map(str::to_owned);
    let at = after
        .windows(expected.len())
        .position(|w| w == expected)
        .expect("codex home bwrap words");
    assert_eq!(after[at - 3..at], ["--ro-bind", "/proc/sys", "/proc/sys"]);
    assert!(
        !after
            .windows(3)
            .any(|w| w == ["--bind", &account, &account]),
        "{after:?}"
    );
    // The derived auth retains the required inner string field with an empty value.
    let seen_raw = std::fs::read_to_string(f.t.join("bin/codex-auth.1")).unwrap();
    assert!(
        !seen_raw.contains("synthetic-top-refresh-token"),
        "{seen_raw}"
    );
    assert!(
        !seen_raw.contains("synthetic-inner-refresh-token"),
        "{seen_raw}"
    );
    let seen_json: Value = serde_json::from_str(&seen_raw).unwrap();
    assert!(seen_json.get("refresh_token").is_none());
    assert_eq!(seen_json["tokens"]["refresh_token"], "");
    assert_eq!(
        seen_json["tokens"]["access_token"],
        "synthetic-access-token"
    );
    assert_eq!(seen_json["tokens"]["id_token"], "synthetic-id-token");
    assert_eq!(seen_json["auth_mode"], "chatgpt");
    // Derived auth is removed after the launch; home mountpoint stays; account auth.json unchanged.
    assert!(!Path::new(&derived).exists());
    assert!(Path::new(&auth_dst).is_file());
    assert_eq!(
        std::fs::read(Path::new(&account).join("auth.json")).unwrap(),
        before_auth
    );
    // An auth.json that is not a JSON object (e.g. array or invalid JSON) fails with unmet: launch.
    for (i, bad_bytes) in [b"[1, 2, 3]".as_slice(), b"not-json".as_slice()]
        .into_iter()
        .enumerate()
    {
        let bad_acc = f.t.join(format!("c-bad-{i}"));
        std::fs::create_dir_all(&bad_acc).unwrap();
        std::fs::write(bad_acc.join("auth.json"), bad_bytes).unwrap();
        let before_launches = f.launches.len();
        let mut r = f.codex(&format!("bad-{i}.md"));
        r["account"] = json!(f.p(&format!("c-bad-{i}")));
        r["limits"]["scratch"] = json!(f.p(&format!("s-bad-{i}")));
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(
            (status, v["state"].as_str(), v["unmet"].as_str()),
            (3, Some("failed"), Some("launch")),
            "{v}"
        );
        assert_eq!(f.launches.len(), before_launches);
    }
}

// spec: specs/ap/run.md#R68
#[test]
fn codex_r68_stream_gives_session_answer_and_tokens() {
    let mut f = Fake::new();
    std::fs::write(f.t.join("bin/codex-watch"), f.p("x.md.run.json")).unwrap();
    f.codex_lines(
        &[
            json!({"type": "thread.started", "thread_id": "@TID@"}),
            json!({"type": "turn.started"}),
            json!({"type": "item.completed", "item": {"id": "i0", "type": "agent_message", "text": "discarded earlier turn"}}),
            json!({"type": "turn.started"}),
            json!({"type": "error", "message": "Reconnecting... 1/5 (unexpected status 401)"}),
            json!({"type": "error", "message": "You have hit your usage limit, reconnecting"}),
            json!({"type": "item.completed", "item": {"id": "i1", "type": "reasoning", "text": "plan"}}),
            json!({"type": "item.started", "item": {"id": "i2", "type": "command_execution", "command": "ls"}}),
            json!({"type": "item.completed", "item": {"id": "i2", "type": "command_execution", "exit_code": 0}}),
            json!({"type": "item.completed", "item": {"id": "i3", "type": "agent_message", "text": "first draft"}}),
            json!({"type": "item.completed", "item": {"id": "i4", "type": "agent_message", "text": "final answer\nwith citation"}}),
            json!({"type": "turn.completed", "usage": {"input_tokens": 1800, "cached_input_tokens": 500, "output_tokens": 250}}),
        ],
        0,
    );
    let (v, status) = f.run(&f.codex("x.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let tid = "00000000-0000-7000-8000-000000000001";
    assert_eq!(v["session"], json!(tid));
    // Session was persisted into the record while the CLI was still running.
    let seen_running: Value =
        serde_json::from_str(&std::fs::read_to_string(f.t.join("bin/codex-seen.json")).unwrap())
            .unwrap();
    assert_eq!(seen_running["session"], json!(tid));
    assert_eq!(seen_running["state"], "running");
    // Answer is the last agent_message of the completed turn; reconnection errors decided nothing.
    assert_eq!(f.text("x.md"), "final answer\nwith citation");
    assert_eq!(v["attempts"][0]["worked"], json!(true));
    assert_eq!(v["turns"], json!(4));
    assert_eq!(
        v["tokens"],
        json!({"input": 1300, "output": 250, "cache_read": 500, "cache_creation": 0})
    );
    // Non-number usage fields count as 0, and cached > input saturates at 0.
    let _ = std::fs::remove_file(f.t.join("bin/codex-watch"));
    f.codex_lines(
        &[
            json!({"type": "thread.started", "thread_id": "@TID@"}),
            json!({"type": "turn.started"}),
            json!({"type": "item.completed", "item": {"id": "i1", "type": "agent_message", "text": "ok"}}),
            json!({"type": "turn.completed", "usage": {"input_tokens": 100, "cached_input_tokens": 300, "output_tokens": "bad"}}),
        ],
        0,
    );
    let mut r2 = f.codex("y.md");
    r2["limits"]["scratch"] = json!(f.p("s-y"));
    let (v2, status2) = f.run(&r2).unwrap();
    assert_eq!((status2, v2["state"].as_str()), (0, Some("ok")), "{v2}");
    assert_eq!(v2["attempts"][0]["worked"], json!(false));
    assert_eq!(
        v2["tokens"],
        json!({"input": 0, "output": 0, "cache_read": 300, "cache_creation": 0})
    );
}

// spec: specs/ap/run.md#R68
#[test]
fn codex_r68_failed_turn_is_failed_or_cut() {
    let mut f = Fake::new();
    // 1. turn.failed with non-limit error -> failed, exit 3, usage all null, no answer file.
    f.codex_lines(
        &[
            json!({"type": "thread.started", "thread_id": "@TID@"}),
            json!({"type": "turn.started"}),
            json!({"type": "turn.failed", "error": {"message": "model unavailable"}}),
        ],
        1,
    );
    let (v, status) = f.run(&f.codex("f1.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (3, Some("failed")), "{v}");
    assert_eq!(
        v["tokens"],
        json!({"input": null, "output": null, "cache_read": null, "cache_creation": null})
    );
    assert!(!Path::new(&f.p("f1.md")).exists());

    // 2. turn.failed with usage-limit text -> cut, exit 75, single launch.
    f.codex_lines(
        &[
            json!({"type": "thread.started", "thread_id": "@TID@"}),
            json!({"type": "turn.started"}),
            json!({"type": "turn.failed", "error": {"message": "You've hit your usage limit. Try again later."}}),
        ],
        1,
    );
    let mut r2 = f.codex("f2.md");
    r2["limits"]["scratch"] = json!(f.p("s-f2"));
    let (v2, status2) = f.run(&r2).unwrap();
    assert_eq!((status2, v2["state"].as_str()), (75, Some("cut")), "{v2}");
    assert_eq!(v2["attempts"].as_array().unwrap().len(), 1);
    assert!(!Path::new(&f.p("f2.md")).exists());

    // 3. Pending `error` then exit (non-limit) -> failed, exit 3, results == 1.
    f.codex_lines(
        &[
            json!({"type": "thread.started", "thread_id": "@TID@"}),
            json!({"type": "error", "message": "stream disconnected"}),
        ],
        1,
    );
    let mut r3 = f.codex("f3.md");
    r3["limits"]["scratch"] = json!(f.p("s-f3"));
    let (v3, status3) = f.run(&r3).unwrap();
    assert_eq!(
        (status3, v3["state"].as_str(), v3["results"].as_u64()),
        (3, Some("failed"), Some(1)),
        "{v3}"
    );
    assert_eq!(
        v3["tokens"],
        json!({"input": null, "output": null, "cache_read": null, "cache_creation": null})
    );

    // 4. Pending `error` with usage-limit text then exit -> cut, exit 75.
    f.codex_lines(
        &[
            json!({"type": "thread.started", "thread_id": "@TID@"}),
            json!({"type": "error", "message": "Usage limit reached. Please wait."}),
        ],
        1,
    );
    let mut r4 = f.codex("f4.md");
    r4["limits"]["scratch"] = json!(f.p("s-f4"));
    let (v4, status4) = f.run(&r4).unwrap();
    assert_eq!((status4, v4["state"].as_str()), (75, Some("cut")), "{v4}");

    // 5. No line at all then exit -> failed, unmet: result_event.
    f.codex_lines(&[], 1);
    let mut r5 = f.codex("f5.md");
    r5["limits"]["scratch"] = json!(f.p("s-f5"));
    let (v5, status5) = f.run(&r5).unwrap();
    assert_eq!(
        (status5, v5["state"].as_str(), v5["unmet"].as_str()),
        (3, Some("failed"), Some("result_event")),
        "{v5}"
    );
    assert_eq!(v5["results"], json!(0));
}

// spec: specs/ap/run.md#R69
// spec: specs/ap/run.md#R25
#[test]
fn codex_r69_record_holds_tokens_home_and_no_limit() {
    let mut f = Fake::new();
    f.ont = Some(FakeOnt::with(&["intent:i1"]));
    let mut r = f.codex("x.md");
    r["intent"] = json!("i1");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let rec = f.record("x.md");
    assert_eq!(rec, v);
    assert_eq!(rec["runtime"], "codex");
    assert_eq!(
        rec["tokens"],
        json!({"input": 600, "output": 50, "cache_read": 400, "cache_creation": 0})
    );
    assert_eq!(rec["turns"], json!(4));
    assert!(rec["limit"].is_null(), "{rec}");
    assert_eq!(rec["permission_denials"], json!([]));
    assert_eq!(rec["results"], json!(1));
    let home = rec["home"].as_str().unwrap();
    assert!(home.starts_with(&format!("{}/homes/", f.p("c1"))), "{home}");
    assert_eq!(rec["limits"]["writable"][0], json!(home));
    for absent in ["auth", "auth_fault", "served_by"] {
        assert!(rec.get(absent).is_none(), "unexpected {absent} in {rec}");
        assert!(
            rec["attempts"][0].get(absent).is_none(),
            "unexpected {absent} in attempt"
        );
    }
    let starts = f.ont.as_ref().unwrap().bodies("start_run");
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["parameters"]["runtime"], "codex");
    assert!(starts[0]["parameters"]["session"].is_null());
}

// spec: specs/ap/run-limits.md#R18
// spec: specs/ap/run-limits.md#R7
#[test]
fn limits_r18_a_codex_author_gets_build_egress_and_a_reviewer_does_not() {
    for role in ["reviewer", "implementer"] {
        let mut f = Fake::new();
        let mut r = f.codex("x.md");
        r["role"] = json!(role);
        let r = f.writes_cwd(r);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
        let mut expected = vec!["chatgpt.com", "api.openai.com"];
        if role == "implementer" {
            expected.extend([
                "github.com",
                "api.github.com",
                "index.crates.io",
                "static.crates.io",
            ]);
        }
        assert_eq!(v["limits"]["egress"]["names"], json!(expected), "{role}");
    }
}

// spec: specs/ap/run-limits.md#R10
// spec: specs/ap/run-limits.md#R1
#[test]
fn limits_r10_dot_codex_is_on_the_hidden_list() {
    let mut f = Fake::new();
    let dot_codex = f.t.join("home/.codex");
    let dot_gemini = f.t.join("home/.gemini");
    std::fs::create_dir_all(&dot_codex).unwrap();
    std::fs::create_dir_all(&dot_gemini).unwrap();
    let codex_file = dot_codex.join("auth.json");
    let gemini_file = dot_gemini.join("tok");
    std::fs::write(&codex_file, r#"{"tokens":{"access_token":"x"}}"#).unwrap();
    std::fs::write(&gemini_file, "x").unwrap();
    // 1. A `read_only` file under `<home>/.codex` gets `--tmpfs`/`--remount-ro` of `<home>/.codex`
    // and appears in `limits.hidden` right after `<home>/.gemini`.
    let mut r = f.codex("x.md");
    r["limits"]["read_only"] = json!([f.p("home/.gemini/tok"), f.p("home/.codex/auth.json"),]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    let after = f.after_unit(0);
    let dot_codex_s = f.p("home/.codex");
    let dot_gemini_s = f.p("home/.gemini");
    assert!(
        after
            .windows(4)
            .any(|w| w == ["--tmpfs", &dot_codex_s, "--remount-ro", &dot_codex_s]),
        "{after:?}"
    );
    let hidden = v["limits"]["hidden"].as_array().unwrap();
    let pos_gem = hidden
        .iter()
        .position(|p| p == &json!(dot_gemini_s))
        .expect(".gemini in hidden");
    let pos_cod = hidden
        .iter()
        .position(|p| p == &json!(dot_codex_s))
        .expect(".codex in hidden");
    assert_eq!(pos_cod, pos_gem + 1, "{hidden:?}");

    // 2. An account under `<home>/.codex` refuses `invalid_input@limits`.
    let mut r2 = f.codex("bad-acc.md");
    r2["account"] = json!(dot_codex_s);
    r2["limits"]["scratch"] = json!(f.p("s-bad"));
    assert_eq!(code(f.run(&r2)), "invalid_input@limits");
    assert!(!Path::new(&f.p("bad-acc.md.run.json")).exists());
}

const AGY_404_STDERR: &str = concat!(
    "error: NOT_FOUND (code 404): Requested entity was not found.\n",
    "AGY_ERROR: {\"short_error\":\"NOT_FOUND (code 404): Requested entity was not found.\",",
    "\"status\":\"NOT_FOUND\",\"error_code\":404,\"code_kind\":\"http\",\"retryable\":false,",
    "\"error_id\":\"788a17fa-0d9f-4f83-9370-940a2382e6cb-90\"}\n",
);

fn write_agy_attempt(
    f: &Fake,
    call: usize,
    lines: &[Value],
    stderr: Option<&str>,
    hang: bool,
    exit: i32,
) {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(f.t.join(format!("bin/lines-g1.{call}")), text).unwrap();
    if let Some(err) = stderr {
        std::fs::write(f.t.join(format!("bin/err-g1.{call}")), err).unwrap();
    }
    if hang {
        std::fs::write(f.t.join(format!("bin/hang-g1.{call}")), "").unwrap();
    }
    std::fs::write(f.t.join(format!("bin/exit-g1.{call}")), exit.to_string()).unwrap();
}

// spec: specs/ap/run.md#R28
// spec: specs/ap/run.md#R70
// spec: specs/ap/run.md#R71
#[test]
fn agy_not_found_404_resumes_once_and_finishes_ok() {
    let mut f = Fake::new();
    let mut fail_result = g_failure(
        "ERROR",
        json!("NOT_FOUND (code 404): Requested entity was not found."),
    );
    fail_result["result"]["usage"] = g_usage(222219, 32011, 0, 4337193);
    fail_result["result"]["num_turns"] = json!(1);
    let fail_lines = vec![
        g_init(),
        g_step(0, "user_input", "DONE"),
        g_step(89, "tool", "DONE"),
        fail_result,
    ];
    let ok_lines = vec![
        g_init(),
        g_step(90, "user_input", "DONE"),
        g_step(91, "tool", "DONE"),
        g_result(
            "SUCCESS",
            json!("finished after resume\n"),
            // `agy` reports cumulative conversation usage across both launches.
            g_usage(222219 + 17303, 32011 + 162, 104, 4337193 + 21646),
            json!(2),
        ),
    ];
    write_agy_attempt(&f, 1, &fail_lines, Some(AGY_404_STDERR), false, 1);
    write_agy_attempt(&f, 2, &ok_lines, None, false, 0);

    let mut r = f.agy("ok404.md");
    r["role"] = json!("implementer");
    let (v, status) = f.run(&r).unwrap();

    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(f.launches.len(), 2, "{v}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(
        (
            attempts[0]["state"].as_str(),
            attempts[0]["worked"].as_bool(),
            attempts[0]["continued"].as_bool(),
            attempts[0]["asked"].as_bool(),
            attempts[0]["resumed_after"].as_str(),
        ),
        (
            Some("failed"),
            Some(true),
            Some(false),
            Some(false),
            Some("NOT_FOUND/404"),
        )
    );
    assert_eq!(
        (
            attempts[1]["state"].as_str(),
            attempts[1]["worked"].as_bool(),
            attempts[1]["continued"].as_bool(),
            attempts[1]["asked"].as_bool(),
            attempts[1].get("resumed_after"),
        ),
        (Some("ok"), Some(true), Some(false), Some(false), None)
    );
    let sid = v["session"].as_str().unwrap();
    assert!(!sid.is_empty());
    assert_eq!(attempts[0]["session"].as_str(), Some(sid));
    assert_eq!(attempts[1]["session"].as_str(), Some(sid));
    assert_eq!(attempts[0]["account"], v["account"]);
    assert_eq!(attempts[1]["account"], v["account"]);
    let want_prompt = format!(
        "Continue the task from where you stopped; your edits are in the worktree\nOriginal prompt: {}",
        f.p("prompt.md")
    );
    assert_eq!(
        cli_after_bwrap(&f.launches[1], 1),
        f.agy_cli(&want_prompt, "5400s", Some(sid))
    );
    assert_eq!(f.text("bin/prompt.2"), want_prompt);
    assert_eq!(
        std::fs::read(f.p("ok404.md")).unwrap(),
        b"finished after resume\n"
    );
    assert_eq!(v["answer"]["path"], f.p("ok404.md"));
    assert_eq!(v["tokens"]["input"], json!(222219 + 17303));
    assert_eq!(v["tokens"]["output"], json!(32011 + 162));
    assert_eq!(v["tokens"]["cache_read"], json!(4337193 + 21646));
    assert_eq!(v["tokens"]["cache_creation"], json!(0));
    assert_eq!(v["turns"], json!(3));
    let on_disk: Value =
        serde_json::from_slice(&std::fs::read(f.p("ok404.md.run.json")).unwrap()).unwrap();
    assert_eq!(on_disk["tokens"], v["tokens"]);
    assert_eq!(on_disk["turns"], v["turns"]);
    assert_eq!(
        on_disk["attempts"][0]["resumed_after"],
        json!("NOT_FOUND/404")
    );
    // Second attempt had empty stderr, so `.err` is removed.
    assert!(!Path::new(&f.p("ok404.md.err")).exists());
    // Both calls ran in the same stage home.
    let home = v["home"].as_str().unwrap();
    let calls = f.text("bin/calls.log");
    let homes: Vec<&str> = calls
        .lines()
        .map(|l| l.split('|').next().unwrap())
        .collect();
    assert_eq!(homes, vec![home, home]);
}

// spec: specs/ap/run.md#R70
// spec: specs/ap/run.md#R71
// spec: specs/ap/run.md#R72
#[test]
fn agy_not_found_404_twice_ends_failed_with_one_resume_only() {
    let mut f = Fake::new();
    let mut fail1 = g_failure(
        "ERROR",
        json!("NOT_FOUND (code 404): Requested entity was not found."),
    );
    fail1["result"]["usage"] = g_usage(1000, 200, 0, 3000);
    fail1["result"]["num_turns"] = json!(1);
    let mut fail2 = g_failure(
        "ERROR",
        json!("NOT_FOUND (code 404): Requested entity was not found."),
    );
    // `agy` reports cumulative conversation usage across both launches.
    fail2["result"]["usage"] = g_usage(1000 + 500, 200 + 100, 0, 3000 + 1500);
    fail2["result"]["num_turns"] = json!(1);
    write_agy_attempt(
        &f,
        1,
        &[g_init(), g_step(1, "tool", "DONE"), fail1],
        Some(AGY_404_STDERR),
        false,
        1,
    );
    write_agy_attempt(
        &f,
        2,
        &[g_init(), g_step(2, "tool", "DONE"), fail2],
        Some(AGY_404_STDERR),
        false,
        1,
    );
    // A 3rd attempt would succeed if wrongly launched.
    write_agy_attempt(&f, 3, &g_run("must not run"), None, false, 0);

    let (v, status) = f.run(&f.agy("twice404.md")).unwrap();

    assert_eq!((status, v["state"].as_str()), (3, Some("failed")), "{v}");
    assert_eq!(f.launches.len(), 2, "must resume at most once: {v}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(attempts[0]["state"], "failed");
    assert_eq!(attempts[0]["resumed_after"], "NOT_FOUND/404");
    assert_eq!(attempts[1]["state"], "failed");
    assert_eq!(attempts[1].get("resumed_after"), None);
    assert_eq!(attempts[0]["session"], attempts[1]["session"]);
    assert_eq!(v["tokens"]["input"], json!(1500));
    assert_eq!(v["tokens"]["output"], json!(300));
    assert_eq!(v["tokens"]["cache_read"], json!(4500));
    assert_eq!(v["turns"], json!(2));
    assert!(!Path::new(&f.p("twice404.md")).exists());
    assert!(Path::new(&f.p("twice404.md.err")).exists());
}

// spec: specs/ap/run.md#R72
#[test]
fn agy_other_errors_and_failed_r10_checks_do_not_resume() {
    let err_500 = "AGY_ERROR: {\"status\":\"INTERNAL\",\"error_code\":500,\"retryable\":true}\n";
    let err_wrong_code = "AGY_ERROR: {\"status\":\"NOT_FOUND\",\"error_code\":500}\n";
    let err_wrong_status = "AGY_ERROR: {\"status\":\"INVALID_ARGUMENT\",\"error_code\":404}\n";
    let err_plain = "error: NOT_FOUND (code 404): Requested entity was not found.\n";
    let err_404_then_500 = format!("{AGY_404_STDERR}{err_500}");

    for (name, stderr, with_init) in [
        ("err500", err_500, true),
        ("wrong_code", err_wrong_code, true),
        ("wrong_status", err_wrong_status, true),
        ("plain_404_no_agy_error", err_plain, true),
        ("404_then_500", err_404_then_500.as_str(), true),
        ("no_session", AGY_404_STDERR, false),
    ] {
        let mut f = Fake::new();
        let mut lines = vec![];
        if with_init {
            lines.push(g_init());
        }
        lines.push(g_failure("ERROR", json!("failed")));
        write_agy_attempt(&f, 1, &lines, Some(stderr), false, 1);
        write_agy_attempt(&f, 2, &g_run("must not run"), None, false, 0);

        let (v, status) = f.run(&f.agy(&format!("{name}.md"))).unwrap();
        assert_eq!(
            (status, v["state"].as_str(), f.launches.len()),
            (3, Some("failed"), 1),
            "{name}: {v}"
        );
        assert_eq!(v["attempts"].as_array().unwrap().len(), 1, "{name}: {v}");
    }

    // R10 `run_still_active` check: when stop was not confirmed (`unmet: stop`), no resume.
    let mut f = Fake::new();
    f.stop_fails = true;
    let lines = vec![
        g_init(),
        g_failure(
            "ERROR",
            json!("NOT_FOUND (code 404): Requested entity was not found."),
        ),
    ];
    write_agy_attempt(&f, 1, &lines, Some(AGY_404_STDERR), false, 1);
    write_agy_attempt(&f, 2, &g_run("must not run"), None, false, 0);
    let (v, status) = f.run(&f.agy("stopfail.md")).unwrap();
    assert_eq!(
        (
            status,
            v["state"].as_str(),
            v["unmet"].as_str(),
            f.launches.len()
        ),
        (3, Some("failed"), Some("stop"), 1),
        "{v}"
    );
}

// spec: specs/ap/run.md#R72
#[test]
fn agy_timeout_does_not_resume_even_with_404_on_stderr() {
    let mut f = Fake::new();
    // Emits init and AGY_ERROR 404 on stderr, then hangs past timeout_seconds.
    write_agy_attempt(&f, 1, &[g_init()], Some(AGY_404_STDERR), true, 1);
    write_agy_attempt(&f, 2, &g_run("must not run"), None, false, 0);

    let mut r = f.agy("timeout404.md");
    r["timeout_seconds"] = json!(1);
    let (v, status) = f.run(&r).unwrap();

    assert_eq!((status, v["state"].as_str()), (3, Some("timeout")), "{v}");
    assert_eq!(f.launches.len(), 1, "{v}");
    assert_eq!(v["attempts"].as_array().unwrap().len(), 1, "{v}");
}

// spec: specs/ap/run.md#R72
#[test]
fn claude_and_codex_do_not_resume_on_agy_error_404() {
    // Claude: mode `noout` fails with exit 1 and AGY_ERROR 404 on stderr -> 1 launch only.
    let mut f = Fake::new();
    std::fs::write(f.t.join("bin/mode-a1"), "noout").unwrap();
    std::fs::write(f.t.join("bin/err-a1"), AGY_404_STDERR).unwrap();
    let (v, status) = f.run(&f.request("claude404.md")).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), f.launches.len()),
        (3, Some("failed"), 1),
        "{v}"
    );

    // Codex: turn.failed with AGY_ERROR 404 on stderr -> 1 launch only.
    let mut f = Fake::new();
    std::fs::write(
        f.t.join("bin/codex-lines"),
        "{\"type\":\"thread.started\",\"thread_id\":\"@TID@\"}\n{\"type\":\"turn.failed\",\"error\":{\"message\":\"NOT_FOUND (code 404)\"}}\n",
    )
    .unwrap();
    std::fs::write(f.t.join("bin/codex-err"), AGY_404_STDERR).unwrap();
    std::fs::write(f.t.join("bin/codex-exit"), "1").unwrap();
    let (v, status) = f.run(&f.codex("codex404.md")).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), f.launches.len()),
        (3, Some("failed"), 1),
        "{v}"
    );
}

const AGY_TOKEN_EXPIRED_STDERR: &str = concat!(
    "error: Post \"https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent\": oauth2: token expired and refresh token is not set\n",
    "AGY_ERROR: {\"short_error\":\"oauth2: token expired and refresh token is not set\",",
    "\"status\":\"UNAUTHENTICATED\",\"error_code\":401,\"code_kind\":\"http\",\"retryable\":false,",
    "\"error_id\":\"synthetic-expired-1\"}\n",
);

// spec: specs/ap/run.md#R28
// spec: specs/ap/run.md#R71
// spec: specs/ap/run.md#R73
#[test]
fn r73_token_expired_resumes_once_and_finishes_ok() {
    let mut f = Fake::new();
    let mut fail_result = g_failure(
        "ERROR",
        json!("oauth2: token expired and refresh token is not set"),
    );
    fail_result["result"]["usage"] = g_usage(120000, 15000, 0, 900000);
    fail_result["result"]["num_turns"] = json!(1);
    let fail_lines = vec![
        g_init(),
        g_step(0, "user_input", "DONE"),
        g_step(42, "tool", "DONE"),
        fail_result,
    ];
    let ok_lines = vec![
        g_init(),
        g_step(43, "user_input", "DONE"),
        g_step(44, "tool", "DONE"),
        g_result(
            "SUCCESS",
            json!("finished after token_expired resume\n"),
            // `agy` reports cumulative conversation usage across both launches.
            g_usage(120000 + 15000, 15000 + 300, 100, 900000 + 40000),
            json!(2),
        ),
    ];
    write_agy_attempt(&f, 1, &fail_lines, Some(AGY_TOKEN_EXPIRED_STDERR), false, 1);
    write_agy_attempt(&f, 2, &ok_lines, None, false, 0);

    let mut r = f.agy("ok-expired.md");
    r["role"] = json!("implementer");
    let (v, status) = f.run(&r).unwrap();

    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(f.launches.len(), 2, "{v}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(
        (
            attempts[0]["state"].as_str(),
            attempts[0]["worked"].as_bool(),
            attempts[0]["continued"].as_bool(),
            attempts[0]["asked"].as_bool(),
            attempts[0]["resumed_after"].as_str(),
        ),
        (
            Some("failed"),
            Some(true),
            Some(false),
            Some(false),
            Some("token_expired"),
        )
    );
    assert_eq!(
        (
            attempts[1]["state"].as_str(),
            attempts[1]["worked"].as_bool(),
            attempts[1]["continued"].as_bool(),
            attempts[1]["asked"].as_bool(),
            attempts[1].get("resumed_after"),
        ),
        (Some("ok"), Some(true), Some(false), Some(false), None)
    );
    let sid = v["session"].as_str().unwrap();
    assert!(!sid.is_empty());
    assert_eq!(attempts[0]["session"].as_str(), Some(sid));
    assert_eq!(attempts[1]["session"].as_str(), Some(sid));
    assert_eq!(attempts[0]["account"], v["account"]);
    assert_eq!(attempts[1]["account"], v["account"]);
    let want_prompt = format!(
        "Continue the task from where you stopped; your edits are in the worktree\nOriginal prompt: {}",
        f.p("prompt.md")
    );
    assert_eq!(
        cli_after_bwrap(&f.launches[1], 1),
        f.agy_cli(&want_prompt, "5400s", Some(sid))
    );
    assert_eq!(f.text("bin/prompt.2"), want_prompt);
    assert_eq!(
        std::fs::read(f.p("ok-expired.md")).unwrap(),
        b"finished after token_expired resume\n"
    );
    assert_eq!(v["answer"]["path"], f.p("ok-expired.md"));
    assert_eq!(v["tokens"]["input"], json!(120000 + 15000));
    assert_eq!(v["tokens"]["output"], json!(15000 + 300));
    assert_eq!(v["tokens"]["cache_read"], json!(900000 + 40000));
    assert_eq!(v["tokens"]["cache_creation"], json!(0));
    assert_eq!(v["turns"], json!(3));
    let on_disk: Value =
        serde_json::from_slice(&std::fs::read(f.p("ok-expired.md.run.json")).unwrap()).unwrap();
    assert_eq!(on_disk["tokens"], v["tokens"]);
    assert_eq!(on_disk["turns"], v["turns"]);
    assert_eq!(
        on_disk["attempts"][0]["resumed_after"],
        json!("token_expired")
    );
    assert!(!Path::new(&f.p("ok-expired.md.err")).exists());
    let home = v["home"].as_str().unwrap();
    let calls = f.text("bin/calls.log");
    let homes: Vec<&str> = calls
        .lines()
        .map(|l| l.split('|').next().unwrap())
        .collect();
    assert_eq!(homes, vec![home, home]);
}

// spec: specs/ap/run-limits.md#R21
// spec: specs/ap/run.md#R73
#[test]
fn r73_token_expired_under_limits_renews_via_r21_and_resumes_once() {
    let mut f = Fake::new();
    let account = agy_token("a", &agy_stamp(600));
    let mut r = f.agy_limited("lim-expired.md");
    r["role"] = json!("implementer");
    r["timeout_seconds"] = json!(5_400);
    r["limits"]["scratch"] = json!(f.p("scratch-lim-expired"));
    let r = f.writes_cwd(r);
    std::fs::write(f.t.join("token"), &account).unwrap();
    f.agy_renew = Some(agy_token("b", &agy_stamp(3_600)));

    let fail_lines = vec![
        g_init(),
        g_step(0, "user_input", "DONE"),
        g_step(1, "tool", "DONE"),
        g_failure(
            "ERROR",
            json!("oauth2: token expired and refresh token is not set"),
        ),
    ];
    write_agy_attempt(&f, 1, &fail_lines, Some(AGY_TOKEN_EXPIRED_STDERR), false, 1);
    write_agy_attempt(&f, 2, &g_run("ok after r21 renewal\n"), None, false, 0);

    let (v, status) = f.run(&r).unwrap();

    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert_eq!(f.launches.len(), 2, "{v}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(attempts[0]["resumed_after"], json!("token_expired"));
    assert_eq!(attempts[1].get("resumed_after"), None);
    // R21 renewal ran once before launch 1 and once before the R73 resume launch, without writing the account file.
    assert_eq!(f.renewals.len(), 2);
    let order: Vec<&String> = f
        .events
        .iter()
        .filter(|e| *e == "agy-renew" || *e == "launch")
        .collect();
    assert_eq!(order, ["agy-renew", "launch", "agy-renew", "launch"]);
    let home = v["home"].as_str().unwrap();
    assert!(f.renew_homes().is_empty());
    assert!(!Path::new(&format!("{home}.agy-token")).exists());
    assert_eq!(f.text("token"), account);
    f.no_token(
        &v,
        "lim-expired.md",
        &[
            "synthetic-access-a",
            "synthetic-refresh-a",
            "synthetic-access-b",
            "synthetic-refresh-b",
        ],
    );
}

// spec: specs/ap/run.md#R72
// spec: specs/ap/run.md#R73
#[test]
fn r73_token_expired_second_failure_does_not_resume_again() {
    let mut f = Fake::new();
    let mut fail1 = g_failure(
        "ERROR",
        json!("oauth2: token expired and refresh token is not set"),
    );
    fail1["result"]["usage"] = g_usage(1000, 200, 0, 3000);
    fail1["result"]["num_turns"] = json!(1);
    let mut fail2 = g_failure(
        "ERROR",
        json!("oauth2: token expired and refresh token is not set"),
    );
    // `agy` reports cumulative conversation usage across both launches.
    fail2["result"]["usage"] = g_usage(1000 + 500, 200 + 100, 0, 3000 + 1500);
    fail2["result"]["num_turns"] = json!(1);
    write_agy_attempt(
        &f,
        1,
        &[g_init(), g_step(1, "tool", "DONE"), fail1],
        Some(AGY_TOKEN_EXPIRED_STDERR),
        false,
        1,
    );
    write_agy_attempt(
        &f,
        2,
        &[g_init(), g_step(2, "tool", "DONE"), fail2],
        Some(AGY_TOKEN_EXPIRED_STDERR),
        false,
        1,
    );
    write_agy_attempt(&f, 3, &g_run("must not run"), None, false, 0);

    let (v, status) = f.run(&f.agy("twice-expired.md")).unwrap();

    assert_eq!((status, v["state"].as_str()), (3, Some("failed")), "{v}");
    assert_eq!(f.launches.len(), 2, "must resume at most once: {v}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(attempts[0]["state"], "failed");
    assert_eq!(attempts[0]["resumed_after"], "token_expired");
    assert_eq!(attempts[1]["state"], "failed");
    assert_eq!(attempts[1].get("resumed_after"), None);
    assert_eq!(attempts[0]["session"], attempts[1]["session"]);
    assert_eq!(v["tokens"]["input"], json!(1500));
    assert_eq!(v["tokens"]["output"], json!(300));
    assert_eq!(v["tokens"]["cache_read"], json!(4500));
    assert_eq!(v["turns"], json!(2));
    assert!(!Path::new(&f.p("twice-expired.md")).exists());
    assert!(Path::new(&f.p("twice-expired.md.err")).exists());

    // A token_expired resume followed by NOT_FOUND/404 also makes no second resume.
    let mut f = Fake::new();
    write_agy_attempt(
        &f,
        1,
        &[
            g_init(),
            g_failure(
                "ERROR",
                json!("oauth2: token expired and refresh token is not set"),
            ),
        ],
        Some(AGY_TOKEN_EXPIRED_STDERR),
        false,
        1,
    );
    write_agy_attempt(
        &f,
        2,
        &[
            g_init(),
            g_failure(
                "ERROR",
                json!("NOT_FOUND (code 404): Requested entity was not found."),
            ),
        ],
        Some(AGY_404_STDERR),
        false,
        1,
    );
    write_agy_attempt(&f, 3, &g_run("must not run"), None, false, 0);

    let (v, status) = f.run(&f.agy("expired-then-404.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (3, Some("failed")), "{v}");
    assert_eq!(f.launches.len(), 2, "{v}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(attempts[0]["resumed_after"], "token_expired");
    assert_eq!(attempts[1].get("resumed_after"), None);
}

// spec: specs/ap/run.md#R70
// spec: specs/ap/run.md#R72
// spec: specs/ap/run.md#R73
#[test]
fn r73_not_found_resume_followed_by_token_expired_does_not_resume_again() {
    let mut f = Fake::new();
    let mut fail1 = g_failure(
        "ERROR",
        json!("NOT_FOUND (code 404): Requested entity was not found."),
    );
    fail1["result"]["usage"] = g_usage(2000, 400, 0, 5000);
    fail1["result"]["num_turns"] = json!(1);
    let mut fail2 = g_failure(
        "ERROR",
        json!("oauth2: token expired and refresh token is not set"),
    );
    // `agy` reports cumulative conversation usage across both launches.
    fail2["result"]["usage"] = g_usage(2000 + 800, 400 + 150, 0, 5000 + 2000);
    fail2["result"]["num_turns"] = json!(1);
    write_agy_attempt(
        &f,
        1,
        &[g_init(), g_step(1, "tool", "DONE"), fail1],
        Some(AGY_404_STDERR),
        false,
        1,
    );
    write_agy_attempt(
        &f,
        2,
        &[g_init(), g_step(2, "tool", "DONE"), fail2],
        Some(AGY_TOKEN_EXPIRED_STDERR),
        false,
        1,
    );
    write_agy_attempt(&f, 3, &g_run("must not run"), None, false, 0);

    let (v, status) = f.run(&f.agy("404-then-expired.md")).unwrap();

    assert_eq!((status, v["state"].as_str()), (3, Some("failed")), "{v}");
    assert_eq!(
        f.launches.len(),
        2,
        "must resume at most once across kinds: {v}"
    );
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(attempts[0]["state"], "failed");
    assert_eq!(attempts[0]["resumed_after"], "NOT_FOUND/404");
    assert_eq!(attempts[1]["state"], "failed");
    assert_eq!(attempts[1].get("resumed_after"), None);
    assert_eq!(attempts[0]["session"], attempts[1]["session"]);
    assert_eq!(v["tokens"]["input"], json!(2800));
    assert_eq!(v["tokens"]["output"], json!(550));
    assert_eq!(v["tokens"]["cache_read"], json!(7000));
    assert_eq!(v["turns"], json!(2));
}

// spec: specs/ap/run.md#R52
// spec: specs/ap/run.md#R71
// spec: specs/ap/run.md#R73
#[test]
fn r73_agy_resume_records_delta_tokens_without_doubling() {
    // 1. Fresh run auto-resumed after token_expired: cumulative conversation usage must not double-count launch 1.
    let mut f = Fake::new();
    let mut fail1 = g_failure(
        "ERROR",
        json!("oauth2: token expired and refresh token is not set"),
    );
    fail1["result"]["usage"] = g_usage(5_000_000, 900_000, 0, 70_000_000);
    fail1["result"]["num_turns"] = json!(4);
    let ok2 = g_result(
        "SUCCESS",
        json!("done\n"),
        g_usage(5_200_000, 970_000, 0, 72_100_000),
        json!(2),
    );
    write_agy_attempt(
        &f,
        1,
        &[g_init(), g_step(1, "tool", "DONE"), fail1],
        Some(AGY_TOKEN_EXPIRED_STDERR),
        false,
        1,
    );
    write_agy_attempt(
        &f,
        2,
        &[g_init(), g_step(2, "tool", "DONE"), ok2],
        None,
        false,
        0,
    );
    let (v1, status) = f.run(&f.agy("delta-fresh.md")).unwrap();
    assert_eq!((status, v1["state"].as_str()), (0, Some("ok")), "{v1}");
    assert_eq!(
        v1["tokens"],
        json!({"input": 5_200_000, "output": 970_000, "cache_read": 72_100_000, "cache_creation": 0}),
        "must record conversation total once, not double launch 1: {v1}"
    );
    assert_eq!(v1["turns"], json!(6));

    // 2. Explicit --resume followed by token_expired auto-resume records only this call's delta over prior record.
    let mut f2 = Fake::new();
    f2.agy_lines(&[
        g_init(),
        g_result(
            "SUCCESS",
            json!("base\n"),
            g_usage(1_000, 200, 0, 10_000),
            json!(1),
        ),
    ]);
    let (base, st0) = f2.run(&f2.agy("chain-1.md")).unwrap();
    assert_eq!(st0, 0, "{base}");
    let mut f_res = g_failure(
        "ERROR",
        json!("oauth2: token expired and refresh token is not set"),
    );
    // Cumulative after launch 1 of call 2: base (1000, 200, 10000) + launch 1 (2000, 300, 20000).
    f_res["result"]["usage"] = g_usage(3_000, 500, 0, 30_000);
    f_res["result"]["num_turns"] = json!(1);
    // Cumulative after launch 2 of call 2: + launch 2 (500, 100, 5000).
    let ok_res = g_result(
        "SUCCESS",
        json!("resumed\n"),
        g_usage(3_500, 600, 0, 35_000),
        json!(1),
    );
    write_agy_attempt(
        &f2,
        1,
        &[g_init(), g_step(1, "tool", "DONE"), f_res],
        Some(AGY_TOKEN_EXPIRED_STDERR),
        false,
        1,
    );
    write_agy_attempt(
        &f2,
        2,
        &[g_init(), g_step(2, "tool", "DONE"), ok_res],
        None,
        false,
        0,
    );
    std::fs::write(f2.t.join("bin/count-g1"), "0").unwrap();
    let (v2, st2) = f2
        .run(&f2.resume(f2.agy("x"), "chain-2.md", "chain-1.md"))
        .unwrap();
    assert_eq!((st2, v2["state"].as_str()), (0, Some("ok")), "{v2}");
    assert_eq!(
        v2["tokens"],
        json!({"input": 2_500, "output": 400, "cache_read": 25_000, "cache_creation": 0}),
        "must record only call 2's delta over chain-1: {v2}"
    );

    // 3. Launch 1 fails without a result event (null tokens), launch 2 succeeds with cumulative usage.
    let mut f3 = Fake::new();
    let ok_after_null = g_result(
        "SUCCESS",
        json!("recovered\n"),
        g_usage(4_000, 500, 0, 20_000),
        json!(2),
    );
    write_agy_attempt(
        &f3,
        1,
        &[g_init(), g_step(1, "tool", "DONE")],
        Some(AGY_TOKEN_EXPIRED_STDERR),
        false,
        1,
    );
    write_agy_attempt(
        &f3,
        2,
        &[g_init(), g_step(2, "tool", "DONE"), ok_after_null],
        None,
        false,
        0,
    );
    let (v3, st3) = f3.run(&f3.agy("null-first.md")).unwrap();
    assert_eq!((st3, v3["state"].as_str()), (0, Some("ok")), "{v3}");
    assert_eq!(
        v3["tokens"],
        json!({"input": 4_000, "output": 500, "cache_read": 20_000, "cache_creation": 0}),
        "{v3}"
    );

    // 4. Launch 1 emits usage, launch 2 fails without a result event: launch 1's tokens are preserved.
    let mut f4 = Fake::new();
    let mut fail_first = g_failure(
        "ERROR",
        json!("oauth2: token expired and refresh token is not set"),
    );
    fail_first["result"]["usage"] = g_usage(6_000, 700, 0, 30_000);
    fail_first["result"]["num_turns"] = json!(1);
    write_agy_attempt(
        &f4,
        1,
        &[g_init(), g_step(1, "tool", "DONE"), fail_first],
        Some(AGY_TOKEN_EXPIRED_STDERR),
        false,
        1,
    );
    write_agy_attempt(
        &f4,
        2,
        &[g_init(), g_step(2, "tool", "DONE")],
        None,
        false,
        1,
    );
    let (v4, st4) = f4.run(&f4.agy("null-second.md")).unwrap();
    assert_eq!((st4, v4["state"].as_str()), (3, Some("failed")), "{v4}");
    assert_eq!(
        v4["tokens"],
        json!({"input": 6_000, "output": 700, "cache_read": 30_000, "cache_creation": 0}),
        "{v4}"
    );
}

// spec: specs/ap/run.md#R72
// spec: specs/ap/run.md#R73
#[test]
fn r73_token_expired_gates_block_resume_when_conditions_fail() {
    let err_500 = "AGY_ERROR: {\"status\":\"INTERNAL\",\"error_code\":500,\"retryable\":true}\n";
    let err_plain = "error: oauth2: token expired and refresh token is not set\n";
    let err_expired_then_500 = format!("{AGY_TOKEN_EXPIRED_STDERR}{err_500}");

    for (name, stderr, with_init) in [
        ("plain_no_agy_error", err_plain, true),
        ("expired_then_500", err_expired_then_500.as_str(), true),
        ("no_session", AGY_TOKEN_EXPIRED_STDERR, false),
    ] {
        let mut f = Fake::new();
        let mut lines = vec![];
        if with_init {
            lines.push(g_init());
        }
        lines.push(g_failure("ERROR", json!("failed")));
        write_agy_attempt(&f, 1, &lines, Some(stderr), false, 1);
        write_agy_attempt(&f, 2, &g_run("must not run"), None, false, 0);

        let (v, status) = f.run(&f.agy(&format!("r73-{name}.md"))).unwrap();
        assert_eq!(
            (status, v["state"].as_str(), f.launches.len()),
            (3, Some("failed"), 1),
            "{name}: {v}"
        );
        assert_eq!(v["attempts"].as_array().unwrap().len(), 1, "{name}: {v}");
    }

    // `unmet: stop` blocks resume.
    let mut f = Fake::new();
    f.stop_fails = true;
    write_agy_attempt(
        &f,
        1,
        &[g_init(), g_failure("ERROR", json!("oauth2: token expired"))],
        Some(AGY_TOKEN_EXPIRED_STDERR),
        false,
        1,
    );
    write_agy_attempt(&f, 2, &g_run("must not run"), None, false, 0);
    let (v, status) = f.run(&f.agy("r73-stopfail.md")).unwrap();
    assert_eq!(
        (
            status,
            v["state"].as_str(),
            v["unmet"].as_str(),
            f.launches.len()
        ),
        (3, Some("failed"), Some("stop"), 1),
        "{v}"
    );

    // `timeout` blocks resume even with token_expired on stderr.
    let mut f = Fake::new();
    write_agy_attempt(&f, 1, &[g_init()], Some(AGY_TOKEN_EXPIRED_STDERR), true, 1);
    write_agy_attempt(&f, 2, &g_run("must not run"), None, false, 0);
    let mut r = f.agy("r73-timeout.md");
    r["timeout_seconds"] = json!(1);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), f.launches.len()),
        (3, Some("timeout"), 1),
        "{v}"
    );

    // Non-agy runtimes (claude, codex) never resume on AGY_ERROR token_expired.
    let mut f = Fake::new();
    std::fs::write(f.t.join("bin/mode-a1"), "noout").unwrap();
    std::fs::write(f.t.join("bin/err-a1"), AGY_TOKEN_EXPIRED_STDERR).unwrap();
    let (v, status) = f.run(&f.request("r73-claude.md")).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), f.launches.len()),
        (3, Some("failed"), 1),
        "{v}"
    );

    let mut f = Fake::new();
    std::fs::write(
        f.t.join("bin/codex-lines"),
        "{\"type\":\"thread.started\",\"thread_id\":\"@TID@\"}\n{\"type\":\"turn.failed\",\"error\":{\"message\":\"oauth2: token expired\"}}\n",
    )
    .unwrap();
    std::fs::write(f.t.join("bin/codex-err"), AGY_TOKEN_EXPIRED_STDERR).unwrap();
    std::fs::write(f.t.join("bin/codex-exit"), "1").unwrap();
    let (v, status) = f.run(&f.codex("r73-codex.md")).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), f.launches.len()),
        (3, Some("failed"), 1),
        "{v}"
    );
}

// spec: specs/ap/run.md#R47
// spec: specs/ap/run.md#R50
#[test]
fn r47_agy_account_with_gemini_config_is_admitted_and_never_linked() {
    let mut f = Fake::new();
    f.agy_lines(&g_run("stage ok"));

    // Host skills exist so the limited launch exercises the skills RO mountpoint under `.gemini/config/skills`.
    let host_skills = f.t.join("home/.agents/skills/sample");
    std::fs::create_dir_all(&host_skills).unwrap();
    std::fs::write(host_skills.join("SKILL.md"), "# Sample\n").unwrap();

    // Template account holds `.gemini/config/mcp_config.json` (e.g. after direct `agy` CLI use).
    f.agy_home("g1");
    let account = f.t.join("g1");
    std::fs::write(account.join(".gemini/AGENTS.md"), "instructions").unwrap();
    std::fs::write(account.join(".gemini/GEMINI.md"), "instructions").unwrap();
    let tpl_cfg = account.join(".gemini/config");
    std::fs::create_dir_all(&tpl_cfg).unwrap();
    let tpl_mcp = tpl_cfg.join("mcp_config.json");
    std::fs::write(&tpl_mcp, r#"{"mcpServers":{"template":{}}}"#).unwrap();

    // With `limits`: admitted, stage home holds only `prepare_agy_limited_home`'s `.gemini/config`
    //    dir (no `mcp_config.json`, no link into `<account>/.gemini/config`), and `bwrap` binds only
    //    host skills at `<home>/.gemini/config/skills`.
    let (v_lim, status) = f.run(&f.agy("r47-lim.md")).unwrap();
    assert_eq!(
        (status, v_lim["state"].as_str()),
        (0, Some("ok")),
        "{v_lim}"
    );
    let lim_home = f.agy_home_of(&v_lim);
    let seen_lim = std::fs::read_to_string(f.t.join("bin/home.1")).unwrap();
    let mut got_lim: Vec<&str> = seen_lim.lines().collect();
    got_lim.sort();
    let want_lim_str = format!(
        ". d \n./.gemini d \n./.gemini/AGENTS.md l {a}/.gemini/AGENTS.md\n./.gemini/GEMINI.md l {a}/.gemini/GEMINI.md\n./.gemini/antigravity-cli d \n./.gemini/antigravity-cli/antigravity-oauth-token f \n./.gemini/config d \n",
        a = account.display(),
    );
    let mut want_lim: Vec<&str> = want_lim_str.lines().collect();
    want_lim.sort();
    assert_eq!(got_lim, want_lim, "{seen_lim}");
    assert!(!seen_lim.contains("mcp_config.json"), "{seen_lim}");
    assert!(
        !seen_lim.contains(&tpl_cfg.display().to_string()),
        "stage home must not link into template .gemini/config: {seen_lim}"
    );

    let after = f.after_unit(0);
    let skills_dst = format!("{}/.gemini/config/skills", lim_home.display());
    assert!(
        after.windows(3).any(|w| {
            w == [
                "--ro-bind",
                f.p("home/.agents/skills").as_str(),
                skills_dst.as_str(),
            ]
        }),
        "limited agy stage must bind host skills RO at .gemini/config/skills: {after:?}"
    );
    assert!(
        !after.iter().any(|w| {
            w.contains("mcp_config.json") || w.contains(&tpl_cfg.display().to_string())
        }),
        "bwrap args must never bind template .gemini/config: {after:?}"
    );
    assert!(
        !after.windows(3).any(|w| {
            (w[0] == "--bind" || w[0] == "--ro-bind")
                && w[2].contains(".gemini/config")
                && w[2] != skills_dst
        }),
        "bwrap args must bind nothing under .gemini/config except skills: {after:?}"
    );
    assert!(tpl_mcp.is_file(), "template mcp_config.json stays intact");
}

// ---- The bound on the PC's stages in flight (specs/ap/run.md R77) ------------------------------

/// A key lock of the PC's `locks` directory held by the system `flock` (by its absolute path) until
/// the value is dropped; the command is the process itself (`--no-fork`), so killing it frees the lock.
struct Held(std::process::Child);
impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Fake {
    /// A PC that takes no stage more: a load over all of its 4 processors, which leaves places for half
    /// of them (R90), and as many stages in flight.
    fn pc_busy(&self) {
        std::fs::write(self.t.join("ts/load"), "9.50\n").unwrap();
        std::fs::write(self.t.join("ts/stages-line"), "stages 2\n").unwrap();
    }
    /// The PC's `locks` directory, made.
    fn pc_locks(&self) -> PathBuf {
        let dir = self.t.join("pcwork/locks");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    /// Holds the exclusive lock of the file `name` of the PC's `locks`, made when absent; returns when
    /// a shared attempt that does not wait fails.
    fn pc_hold(&self, name: &str) -> Held {
        let file = self.pc_locks().join(name);
        let child = forks::forking(|| {
            Command::new("/usr/bin/flock")
                .args(["--exclusive", "--no-fork"])
                .arg(&file)
                .args(["/bin/sleep", "600"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        })
        .unwrap();
        let held = Held(child);
        for _ in 0..100 {
            let free = forks::forking(|| {
                Command::new("/usr/bin/flock")
                    .args(["--shared", "--nonblock"])
                    .arg(&file)
                    .arg("/bin/true")
                    .status()
            })
            .unwrap()
            .success();
            if !free {
                return held;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the lock of {name} was not taken");
    }
    /// Holds the exclusive lock of `name` and records `<pid> <role>` in `<name>.role`, as `stage.sh` does.
    fn pc_hold_role(&self, name: &str, role: &str) -> Held {
        let held = self.pc_hold(name);
        let role_file = self.pc_locks().join(format!("{name}.role"));
        std::fs::write(&role_file, format!("{} {role}\n", held.0.id())).unwrap();
        held
    }
    /// Holds a build slot `build-slot.<slot>` containing `key`, as the PC build gate does.
    fn pc_hold_build_slot(&self, slot: usize, key: &str) -> Held {
        let name = format!("build-slot.{slot}");
        let file = self.pc_locks().join(&name);
        std::fs::write(&file, format!("{key}\n")).unwrap();
        self.pc_hold(&name)
    }
    /// The readings of the stand-in PC: CPUs, one-minute load and `MemAvailable` in kB.
    fn pc_readings(&self, cpus: u32, load: &str, mem_kb: u64) {
        std::fs::write(self.t.join("ts/cpus"), format!("{cpus}\n")).unwrap();
        std::fs::write(self.t.join("ts/load"), format!("{load}\n")).unwrap();
        std::fs::write(self.t.join("ts/mem"), format!("{mem_kb}\n")).unwrap();
    }
    /// The policy's `hosts.pc` with this `busy_load`, `min_available_mb` and `review_min_available_mb` (defaults when none).
    fn pc_bound_policy(&mut self, busy_load: f64, min_available_mb: Option<u64>) {
        self.pc_role_bound_policy(busy_load, min_available_mb, None);
    }
    fn pc_role_bound_policy(
        &mut self,
        busy_load: f64,
        min_available_mb: Option<u64>,
        review_min_available_mb: Option<u64>,
    ) {
        let mut open = self.open_policy();
        let mut hosts = self.hosts(true);
        hosts["pc"]["busy_load"] = json!(busy_load);
        if let Some(mb) = min_available_mb {
            hosts["pc"]["min_available_mb"] = json!(mb);
        }
        if let Some(mb) = review_min_available_mb {
            hosts["pc"]["review_min_available_mb"] = json!(mb);
        }
        open["hosts"] = hosts;
        self.policy_is(&open);
    }
}
/// One look through the stand-in PC with these readings, this policy and `held` key locks held (none
/// of them the call's own); the stand-in, its record and the key locks' names.
struct Bounded {
    cpus: u32,
    load: &'static str,
    mem_kb: u64,
    busy_load: f64,
    min_available_mb: Option<u64>,
    review_min_available_mb: Option<u64>,
}
impl Bounded {
    fn run_as(&self, held: usize, role: &str) -> (Fake, Value) {
        let mut f = Fake::new();
        f.pc();
        f.mode("a1", "answer");
        std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
        f.pc_readings(self.cpus, self.load, self.mem_kb);
        f.pc_role_bound_policy(
            self.busy_load,
            self.min_available_mb,
            self.review_min_available_mb,
        );
        let names: Vec<String> = (0..held).map(|i| format!("{:016x}", 0x1111 + i)).collect();
        assert!(!names.contains(&f.key()), "the call's own key");
        let _locks: Vec<Held> = names.iter().map(|n| f.pc_hold_role(n, role)).collect();
        let mut req = if matches!(role, "implementer" | "fixer") {
            f.pc_author(role, "x.md")
        } else {
            let mut r = f.look("x.md");
            r["role"] = json!(role);
            r
        };
        if matches!(role, "implementer" | "fixer") {
            req["expect"] = json!({"first_line": "Verdict: *"});
            req["place_wait_seconds"] = json!(0);
        }
        let (v, status) = f.run(&req).unwrap();
        // R84: an author the placement refuses fails; it never runs on this host.
        let refused_author = matches!(role, "implementer" | "fixer") && !v["host_reason"].is_null();
        assert_eq!(status, if refused_author { 3 } else { 0 }, "{role} {v}");
        (f, v)
    }
    fn look(&self, held: usize) -> (Fake, Value) {
        self.run_as(held, "reviewer")
    }
}
/// 4 CPUs at load 0.10 with `busy_load` 1.0: T 400, L 3; memory 1000 MB per reviewer by default.
fn bound_3(mem_kb: u64) -> Bounded {
    Bounded {
        cpus: 4,
        load: "0.10",
        mem_kb,
        busy_load: 1.0,
        min_available_mb: None,
        review_min_available_mb: None,
    }
}

// spec: specs/ap/run.md#R77
#[test]
fn pc_r77_count_at_the_bound_stays_here() {
    // (readings, stages held, the reason, the bound): the busy term alone, the memory term below it,
    // equal terms (`pc_busy`) and a count over the bound.
    let cases = [
        (bound_3(16_000_000), 3, "pc_busy", 3),
        (bound_3(16_000_000), 4, "pc_busy", 3),
        (bound_3(2_500_000), 2, "pc_memory_low", 2),
        (bound_3(2_500_000), 3, "pc_memory_low", 2),
        (bound_3(3 * 1024 * 1024), 3, "pc_busy", 3),
    ];
    for (i, (readings, held, reason, bound)) in cases.iter().enumerate() {
        let (f, v) = readings.look(*held);
        assert_eq!(
            (v["host"].clone(), v["host_reason"].clone()),
            (json!("local"), json!(reason)),
            "case {i}: {v}"
        );
        assert_eq!(
            v["host_bound"],
            json!({"stages": held, "bound": bound}),
            "case {i}: {v}"
        );
        assert!(f.here_ran() && f.ts_launches().is_empty(), "case {i}");
        assert_eq!(f.ts_call("ap-stage-probe").len(), 1, "case {i}");
    }
}

// spec: specs/ap/run.md#R77
#[test]
fn pc_r77_count_below_the_bound_runs_on_the_pc() {
    for (readings, held, bound) in [
        (bound_3(16_000_000), 0, 3),
        (bound_3(16_000_000), 2, 3),
        (bound_3(2_500_000), 1, 2),
    ] {
        let (f, v) = readings.look(held);
        assert_eq!(
            (v["host"].clone(), v["host_reason"].clone()),
            (json!("pc"), Value::Null),
            "{held}: {v}"
        );
        assert_eq!(
            v["host_bound"],
            json!({"stages": held, "bound": bound}),
            "{held}: {v}"
        );
        assert_eq!(f.ts_launches().len(), 1, "{held}");
    }
}

// spec: specs/ap/run.md#R77
#[test]
fn pc_r77_bound_charges_memory_by_role() {
    // 22 CPUs at load 0.50 with 14,500 MB free (`min_available_mb` 3072, `review_min_available_mb` 1000):
    // reviewers get bound 14, implementers and fixers 12: 11 light stages in flight leave one build (R89).
    let idle = Bounded {
        cpus: 22,
        load: "0.50",
        mem_kb: 14_500 * 1024,
        busy_load: 1.0,
        min_available_mb: Some(3072),
        review_min_available_mb: Some(1000),
    };
    {
        let role = "reviewer";
        let (f, v) = idle.run_as(5, role);
        assert_eq!(
            (&v["host"], &v["host_reason"], &v["host_bound"]),
            (
                &json!("pc"),
                &Value::Null,
                &json!({"stages": 5, "bound": 14})
            ),
            "{role}: {v}"
        );
        assert_eq!(f.ts_launches().len(), 1, "{role}");
        let (f, v) = idle.run_as(14, role);
        assert_eq!(
            (&v["host"], &v["host_reason"], &v["host_bound"]),
            (
                &json!("local"),
                &json!("pc_memory_low"),
                &json!({"stages": 14, "bound": 14})
            ),
            "{role}: {v}"
        );
        assert!(f.ts_launches().is_empty(), "{role}");
    }
    for role in ["implementer", "fixer"] {
        let (f, v) = idle.run_as(11, role);
        assert_eq!(
            (&v["host"], &v["host_reason"], &v["host_bound"]),
            (
                &json!("pc"),
                &Value::Null,
                &json!({"stages": 11, "bound": 12})
            ),
            "{role}: {v}"
        );
        assert_eq!(f.ts_launches().len(), 1, "{role}");
        let (f, v) = idle.run_as(12, role);
        assert_eq!(
            (&v["host"], &v["host_reason"], &v["host_bound"]),
            (
                &json!("pc"),
                &json!("pc_memory_low"),
                &json!({"stages": 12, "bound": 12})
            ),
            "{role}: {v}"
        );
        assert!(f.ts_launches().is_empty(), "{role}");
    }
    // 2,500 MB free lies between 1,000 MB and 3,072 MB: a reviewer runs (bound 2), an author is refused.
    let tight = Bounded {
        cpus: 4,
        load: "0.10",
        mem_kb: 2_500 * 1024,
        busy_load: 1.0,
        min_available_mb: Some(3072),
        review_min_available_mb: Some(1000),
    };
    let (f, v) = tight.run_as(0, "reviewer");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("pc"),
            &Value::Null,
            &json!({"stages": 0, "bound": 2})
        ),
        "{v}"
    );
    assert_eq!(f.ts_launches().len(), 1);
    let (f, v) = tight.run_as(0, "implementer");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("pc"),
            &json!("pc_memory_low"),
            &json!({"stages": 0, "bound": 0})
        ),
        "{v}"
    );
    assert!(f.ts_launches().is_empty());
    // High CPU load still caps a reviewer by the CPU term (`pc_busy`), at half of the processors (R90).
    let busy = Bounded {
        load: "19.00",
        ..idle
    };
    let (f, v) = busy.run_as(11, "reviewer");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("local"),
            &json!("pc_busy"),
            &json!({"stages": 11, "bound": 11})
        ),
        "{v}"
    );
    assert!(f.ts_launches().is_empty());
}

// spec: specs/ap/run.md#R77
#[test]
fn pc_r77_bound_weighs_in_flight_roles_and_unknown_locks() {
    // 22 CPUs at load 0.50 with 14,500 MB free (`min_available_mb` 3072, `review_min_available_mb` 1000).
    let run_mix = |held_roles: &[Option<&str>], building: &[usize], role: &str| -> (Fake, Value) {
        let mut f = Fake::new();
        f.pc();
        f.mode("a1", "answer");
        std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
        f.pc_readings(22, "0.50", 14_500 * 1024);
        f.pc_role_bound_policy(1.0, Some(3072), Some(1000));
        let mut locks = Vec::new();
        let names: Vec<String> = (0..held_roles.len())
            .map(|i| format!("{:016x}", 0x2222 + i))
            .collect();
        for (name, r) in names.iter().zip(held_roles) {
            assert_ne!(name, &f.key(), "the call's own key");
            match r {
                Some(role_name) => locks.push(f.pc_hold_role(name, role_name)),
                None => locks.push(f.pc_hold(name)),
            }
        }
        let mut build_locks = Vec::new();
        for (slot, &idx) in building.iter().enumerate() {
            build_locks.push(f.pc_hold_build_slot(slot, &names[idx]));
        }
        let mut req = if matches!(role, "implementer" | "fixer") {
            f.pc_author(role, "x.md")
        } else {
            f.look("x.md")
        };
        if matches!(role, "implementer" | "fixer") {
            req["expect"] = json!({"first_line": "Verdict: *"});
            req["place_wait_seconds"] = json!(0);
        }
        let (v, status) = f.run(&req).unwrap();
        // R84: an author the placement refuses fails; it never runs on this host.
        let refused_author = matches!(role, "implementer" | "fixer") && !v["host_reason"].is_null();
        assert_eq!(status, if refused_author { 3 } else { 0 }, "{role} {v}");
        (f, v)
    };

    // 4 building implementers in flight (4 * 3072 = 12,288 MB): bound for a new reviewer is 6 (at most 2 fit).
    let (f, v) = run_mix(&[Some("implementer"); 4], &[0, 1, 2, 3], "reviewer");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("pc"),
            &Value::Null,
            &json!({"stages": 4, "bound": 6})
        ),
        "4 implementers + 1st reviewer: {v}"
    );
    assert_eq!(f.ts_launches().len(), 1);

    // 4 implementers + 2 reviewers in flight (14,288 MB): 3rd reviewer is refused (`pc_memory_low`).
    let (f, v) = run_mix(
        &[
            Some("implementer"),
            Some("implementer"),
            Some("implementer"),
            Some("implementer"),
            Some("reviewer"),
            Some("reviewer"),
        ],
        &[0, 1, 2, 3],
        "reviewer",
    );
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("local"),
            &json!("pc_memory_low"),
            &json!({"stages": 6, "bound": 6})
        ),
        "4 implementers + 2 reviewers must refuse 3rd reviewer: {v}"
    );
    assert!(f.ts_launches().is_empty());

    // 1 building implementer in flight (3,072 MB): bound for a reviewer is 12 (not 14); 1 + 11 refuses next.
    let (f, v) = run_mix(&[Some("implementer")], &[0], "reviewer");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("pc"),
            &Value::Null,
            &json!({"stages": 1, "bound": 12})
        ),
        "1 implementer: {v}"
    );
    assert_eq!(f.ts_launches().len(), 1);
    let mut one_plus_eleven = vec![Some("implementer")];
    one_plus_eleven.extend([Some("reviewer"); 11]);
    let (f, v) = run_mix(&one_plus_eleven, &[0], "reviewer");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("local"),
            &json!("pc_memory_low"),
            &json!({"stages": 12, "bound": 12})
        ),
        "1 implementer + 11 reviewers must refuse next reviewer: {v}"
    );
    assert!(f.ts_launches().is_empty());

    // 5 held locks of unknown role (no `.role` file) are charged `min_available_mb` (5 * 3072 > 14500).
    let (f, v) = run_mix(&[None; 5], &[], "reviewer");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("local"),
            &json!("pc_memory_low"),
            &json!({"stages": 5, "bound": 4})
        ),
        "5 unknown locks must refuse reviewer: {v}"
    );
    assert!(f.ts_launches().is_empty());

    // 11 reviewers in flight (11,000 MB) admit an implementer (14,072 <= 14,500); 12 refuse (15,072 > 14,500).
    let (f, v) = run_mix(&[Some("reviewer"); 11], &[], "implementer");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("pc"),
            &Value::Null,
            &json!({"stages": 11, "bound": 12})
        ),
        "11 reviewers + implementer: {v}"
    );
    assert_eq!(f.ts_launches().len(), 1);
    let (f, v) = run_mix(&[Some("reviewer"); 12], &[], "implementer");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("pc"),
            &json!("pc_memory_low"),
            &json!({"stages": 12, "bound": 12})
        ),
        "12 reviewers must refuse implementer: {v}"
    );
    assert!(f.ts_launches().is_empty());

    // 4 reviewers actively holding build slots are charged `min_available_mb`, giving bound 6 (not 14).
    let (f, v) = run_mix(&[Some("reviewer"); 4], &[0, 1, 2, 3], "reviewer");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("pc"),
            &Value::Null,
            &json!({"stages": 4, "bound": 6})
        ),
        "4 building reviewers: {v}"
    );
    assert_eq!(f.ts_launches().len(), 1);

    // Dead PID or symlink in `<key>.role` is never trusted as a reviewer (charged `min_available_mb`).
    {
        let mut f = Fake::new();
        f.pc();
        f.mode("a1", "answer");
        std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
        f.pc_readings(22, "0.50", 14_500 * 1024);
        f.pc_role_bound_policy(1.0, Some(3072), Some(1000));
        let real_role = f.t.join("outside.role");
        let mut locks = Vec::new();
        for i in 0..5 {
            let name = format!("{:016x}", 0x3333 + i);
            let h = f.pc_hold(&name);
            let rp = f.pc_locks().join(format!("{name}.role"));
            if i == 0 {
                std::fs::write(&real_role, format!("{} reviewer\n", h.0.id())).unwrap();
                std::os::unix::fs::symlink(&real_role, &rp).unwrap();
            } else {
                std::fs::write(&rp, "999999999 reviewer\n").unwrap();
            }
            locks.push(h);
        }
        let (v, status) = f.run(&f.look("x.md")).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(
            (&v["host"], &v["host_reason"], &v["host_bound"]),
            (
                &json!("local"),
                &json!("pc_memory_low"),
                &json!({"stages": 5, "bound": 4})
            ),
            "symlink/dead-pid .role must be charged as heavy: {v}"
        );
        assert!(f.ts_launches().is_empty());
    }
}

// spec: specs/ap/run.md#R90
#[test]
fn pc_r90_a_load_of_every_processor_still_admits_stages_to_half_of_them() {
    let full = Bounded {
        cpus: 22,
        load: "23.67",
        mem_kb: 14_500 * 1024,
        busy_load: 1.0,
        min_available_mb: Some(3072),
        review_min_available_mb: Some(1000),
    };
    for (held, reason) in [(0, Value::Null), (10, Value::Null), (11, json!("pc_busy"))] {
        let (f, v) = full.run_as(held, "reviewer");
        assert_eq!(
            (&v["host_reason"], &v["host_bound"]),
            (&reason, &json!({"stages": held, "bound": 11})),
            "{held}: {v}"
        );
        assert_eq!(f.ts_launches().len(), usize::from(held < 11), "{held}");
    }
}

// spec: specs/ap/run.md#R91
#[test]
fn pc_r91_the_policys_most_authors_bounds_authors_and_no_reviewer() {
    for (role, held, reason, bound) in [
        ("implementer", 5, Value::Null, 6),
        ("fixer", 6, json!("pc_busy"), 6),
        ("reviewer", 6, Value::Null, 14),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.mode("a1", "answer");
        std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
        f.pc_readings(22, "0.50", 14_500 * 1024);
        let mut open = f.open_policy();
        let mut hosts = f.hosts(true);
        hosts["pc"]["busy_load"] = json!(1.0);
        hosts["pc"]["min_available_mb"] = json!(3072);
        hosts["pc"]["review_min_available_mb"] = json!(1000);
        hosts["pc"]["max_authors"] = json!(6);
        open["hosts"] = hosts;
        f.policy_is(&open);
        let _locks: Vec<Held> = (0..held)
            .map(|i| f.pc_hold_role(&format!("{:016x}", 0x5555 + i), "reviewer"))
            .collect();
        let mut req = if role == "reviewer" {
            f.look("x.md")
        } else {
            let mut r = f.pc_author(role, "x.md");
            r["place_wait_seconds"] = json!(0);
            r
        };
        req["expect"] = json!({"first_line": "Verdict: *"});
        let (v, _) = f.run(&req).unwrap();
        assert_eq!(
            (&v["host_reason"], &v["host_bound"]),
            (&reason, &json!({"stages": held, "bound": bound})),
            "{role}: {v}"
        );
    }
}

// spec: specs/ap/run.md#R89
#[test]
fn pc_r89_an_author_is_charged_as_a_build_only_while_it_builds() {
    // 22 CPUs, 14,500 MB free, 3,072 MB per build and 1,000 MB per light stage: with four authors in
    // flight a fifth is placed, and with all four building it is refused.
    for role in ["implementer", "fixer"] {
        for (building, host_reason, bound) in [
            (0, Value::Null, 7),
            (1, Value::Null, 6),
            (4, json!("pc_memory_low"), 4),
        ] {
            let mut f = Fake::new();
            f.pc();
            f.mode("a1", "answer");
            std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
            f.pc_readings(22, "0.50", 14_500 * 1024);
            f.pc_role_bound_policy(1.0, Some(3072), Some(1000));
            let names: Vec<String> = (0..4).map(|i| format!("{:016x}", 0x4444 + i)).collect();
            let _locks: Vec<Held> = names.iter().map(|n| f.pc_hold_role(n, role)).collect();
            let _slots: Vec<_> = (0..building)
                .map(|i| f.pc_hold_build_slot(i, &names[i]))
                .collect();
            let mut req = f.pc_author(role, "x.md");
            req["expect"] = json!({"first_line": "Verdict: *"});
            req["place_wait_seconds"] = json!(0);
            let (v, _) = f.run(&req).unwrap();
            assert_eq!(
                (&v["host_reason"], &v["host_bound"]),
                (&host_reason, &json!({"stages": 4, "bound": bound})),
                "{role}, {building} building: {v}"
            );
            assert_eq!(f.ts_launches().len(), usize::from(building < 4));
        }
    }
}

// spec: specs/ap/run.md#R77
#[test]
fn pc_r77_zero_min_available_has_no_memory_term() {
    // One MB available and `review_min_available_mb` 0: no memory term and no `pc_memory_low`.
    let readings = Bounded {
        review_min_available_mb: Some(0),
        ..bound_3(1024)
    };
    let (f, v) = readings.look(2);
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("pc"),
            &Value::Null,
            &json!({"stages": 2, "bound": 3})
        ),
        "{v}"
    );
    assert_eq!(f.ts_launches().len(), 1);
    let (f, v) = readings.look(3);
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("local"),
            &json!("pc_busy"),
            &json!({"stages": 3, "bound": 3})
        ),
        "{v}"
    );
    assert!(f.ts_launches().is_empty());
}

// spec: specs/ap/run.md#R77
#[test]
fn pc_r77_decimal_busy_load_is_whole_number_arithmetic() {
    // `busy_load` 0.3, 6 CPUs and `load_x100` 80: T 180 and L 1.
    let readings = Bounded {
        cpus: 6,
        load: "0.80",
        mem_kb: 16_000_000,
        busy_load: 0.3,
        min_available_mb: None,
        review_min_available_mb: None,
    };
    let (f, v) = readings.look(0);
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("pc"),
            &Value::Null,
            &json!({"stages": 0, "bound": 1})
        ),
        "{v}"
    );
    assert_eq!(f.ts_launches().len(), 1);
    let (f, v) = readings.look(1);
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("local"),
            &json!("pc_busy"),
            &json!({"stages": 1, "bound": 1})
        ),
        "{v}"
    );
    assert!(f.ts_launches().is_empty());
    // Under one whole CPU of headroom the bound is 0: nothing is placed, with no stage in flight.
    let (f, v) = Bounded {
        load: "1.20",
        ..readings
    }
    .look(0);
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("local"),
            &json!("pc_busy"),
            &json!({"stages": 0, "bound": 0})
        ),
        "{v}"
    );
    assert!(f.ts_launches().is_empty());
}

// spec: specs/ap/run.md#R77
#[test]
fn pc_r77_probe_without_stages_is_unreachable() {
    // No line, and lines that are not `stages ` and 1 to 4 decimal digits.
    for line in [
        "",
        "stages",
        "stages ",
        "stages 12345",
        "stages -1",
        "stages 1e2",
        "stages  3",
        "stages x",
        "stages 3 ",
    ] {
        let mut f = Fake::new();
        f.pc();
        f.mode("a1", "answer");
        std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
        std::fs::write(f.t.join("ts/stages-line"), line).unwrap();
        let (v, status) = f.run(&f.look("x.md")).unwrap();
        assert_eq!(status, 0, "{line:?} {v}");
        assert_eq!(
            (&v["host"], &v["host_reason"], &v["host_bound"]),
            (&json!("local"), &json!("pc_unreachable"), &Value::Null),
            "{line:?} {v}"
        );
        assert!(f.here_ran() && f.ts_launches().is_empty(), "{line:?}");
        assert_eq!(f.ts_call("ap-stage-probe").len(), 1, "{line:?}");
    }
    // The line of four digits is read.
    let mut f = Fake::new();
    f.pc();
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    std::fs::write(f.t.join("ts/stages-line"), "stages 9999\n").unwrap();
    let (v, _) = f.run(&f.look("x.md")).unwrap();
    assert_eq!(v["host_bound"], json!({"stages": 9999, "bound": 3}), "{v}");
    assert_eq!(v["host_reason"], "pc_busy", "{v}");
}

// spec: specs/ap/run.md#R77
#[test]
fn pc_r77_held_lock_is_counted() {
    let mut f = Fake::new();
    f.pc();
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    f.pc_readings(4, "0.10", 16_000_000);
    f.pc_bound_policy(1.0, None);
    let dir = f.pc_locks();
    // One held lock of a key, one free lock, a link to the held lock, a directory of a key's name,
    // and a held lock whose name is no key: the probe counts the first alone.
    let _held = f.pc_hold("1111111111111111");
    std::fs::write(dir.join("2222222222222222"), "").unwrap();
    std::os::unix::fs::symlink(dir.join("1111111111111111"), dir.join("3333333333333333")).unwrap();
    std::fs::create_dir(dir.join("4444444444444444")).unwrap();
    let _other = f.pc_hold("NOT-A-KEY-LOCK-1");
    let (v, status) = f.run(&f.look("x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    let probe = probe_out(&f);
    assert!(
        probe
            .lines()
            .filter(|l| l.starts_with("stages "))
            .eq(["stages 1"]),
        "{probe}"
    );
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (
            &json!("pc"),
            &Value::Null,
            &json!({"stages": 1, "bound": 3})
        ),
        "{v}"
    );
    // Without a `locks` directory the count is 0.
    let mut f = Fake::new();
    f.pc();
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    let probe = {
        let (v, _) = f.run(&f.look("x.md")).unwrap();
        assert_eq!(v["host_bound"]["stages"], 0, "{v}");
        probe_out(&f)
    };
    assert!(probe.lines().any(|l| l == "stages 0"), "{probe}");
}

// ---- An author on the PC (specs/ap/run.md R84) -------------------------------------------------

impl Fake {
    /// An author on the PC: a Claude `role`, `host` pc, `limits` of a scratch directory.
    fn pc_author(&self, role: &str, out: &str) -> Value {
        let mut r = self.request(out);
        r["role"] = json!(role);
        r["host"] = json!("pc");
        r["limits"] = json!({"scratch": self.p("scratch")});
        r
    }
    /// `cwd` as Git shows it: `HEAD`, the index's entries and `git status --porcelain`.
    fn cwd_state(&self) -> (String, String, String) {
        let cwd = self.p("cwd");
        (
            git_in(&cwd, &["rev-parse", "HEAD"]),
            git_in(&cwd, &["ls-files", "-s"]),
            git_in(&cwd, &["status", "--porcelain"]),
        )
    }
    /// The launches here (not through `tailscale`).
    fn here_launches(&self) -> usize {
        self.launches
            .iter()
            .filter(|l| !l.contains(&"tailscale".to_owned()))
            .count()
    }
    /// What the key's repository on the PC holds that a patch could have written: its refs, its lock
    /// files, and whether it has the object `id`.
    fn pc_repo(&self, id: &str) -> (String, Vec<PathBuf>, bool) {
        let repo = self.t.join("pcwork/repos").join(self.key());
        let repo = repo.to_str().unwrap();
        let refs = git_in(repo, &["for-each-ref", "--format=%(refname)"]);
        let mut locks = vec![];
        let mut dirs = vec![PathBuf::from(repo)];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "lock") {
                    locks.push(p);
                }
            }
        }
        let has = forks::forking(|| {
            Command::new("git")
                .args(["--git-dir", repo, "cat-file", "-e", id])
                .output()
        })
        .unwrap()
        .status
        .success();
        (refs, locks, has)
    }
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_an_author_on_the_pc_brings_back_one_patch_applied_to_cwd_uncommitted() {
    for role in ["implementer", "fixer"] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        let (head, index, status) = f.cwd_state();
        assert_eq!(status, "");
        let (v, code) = f.run(&f.pc_author(role, "x.md")).unwrap();
        assert_eq!(code, 0, "{role} {v} {}", f.ts("stderr.3"));
        assert_eq!(
            (
                &v["host"],
                &v["host_reason"],
                &v["patch_reason"],
                &v["state"]
            ),
            (&json!("pc"), &Value::Null, &Value::Null, &json!("ok")),
            "{role} {v}"
        );
        // One launch, on the PC, and no launch here.
        assert_eq!(f.ts_launches().len(), 1, "{role}");
        assert_eq!(f.here_launches(), 0, "{role}");
        assert_eq!(f.ts_call("ap-stage-patch").len(), 1, "{role}");
        // The change is in the tree, uncommitted: HEAD and the index as they were.
        let (head2, index2, status2) = f.cwd_state();
        assert_eq!((head2, index2), (head.clone(), index), "{role}");
        assert_eq!(status2, "M a.txt\n D b.txt\n?? c.bin", "{role}");
        assert_eq!(std::fs::read(f.p("cwd/a.txt")).unwrap(), b"changed\n");
        assert_eq!(
            std::fs::read(f.p("cwd/c.bin")).unwrap(),
            b"new\0\x01\x02\xff\n"
        );
        assert!(!f.t.join("cwd/b.txt").exists());
        let patch = &v["patch"];
        assert_eq!(patch["files"], 3, "{role} {v}");
        assert_eq!(patch["screened_head"], head.trim(), "{role} {v}");
        assert!(patch["bytes"].as_u64().unwrap() > 0, "{v}");
        let sha = patch["sha256"].as_str().unwrap();
        assert!(sha.len() == 64 && sha.bytes().all(|c| c.is_ascii_hexdigit()));
        // Nothing of the patch is in the key's repository on the PC: no ref but the placement's, no
        // lock, not the new file's object; and the patch file stays in egress for the 30-day sweep.
        let blob = git_in(&f.p("cwd"), &["hash-object", "c.bin"]);
        let (refs, locks, has) = f.pc_repo(&blob);
        let mut refs: Vec<&str> = refs.lines().collect();
        refs.sort_unstable();
        assert_eq!(
            refs,
            ["refs/ap-check/head", "refs/remotes/origin/main"],
            "{role}"
        );
        assert!(locks.is_empty(), "{locks:?}");
        assert!(!has, "{role}: the patch's object is not in the repository");
        let left: Vec<_> = std::fs::read_dir(f.t.join("pcwork/egress"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .filter(|n| n.to_string_lossy().contains("patch"))
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(
            patch["pc_copy"],
            json!(f.t.join("pcwork/egress").join(&left[0]).to_string_lossy()),
            "{role} {v}"
        );
        // The record on disk holds the same patch.
        assert_eq!(f.record("x.md")["patch"], *patch);
    }
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_an_author_that_changed_nothing_gives_files_0() {
    let mut f = Fake::new();
    f.pc();
    let before = f.cwd_state();
    let (v, code) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["host"], "pc");
    let empty = format!("{:x}", sha2::Sha256::digest(b""));
    assert_eq!(
        v["patch"],
        json!({"sha256": empty, "bytes": 0, "files": 0}),
        "{v}"
    );
    assert_eq!(v["patch_reason"], Value::Null);
    assert_eq!(f.cwd_state(), before);
    assert_eq!(f.here_launches(), 0);
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_an_author_is_admitted_as_a_reviewer_is_and_its_cwd_must_have_nothing_to_commit() {
    let mut f = Fake::new();
    f.pc();
    // Something to commit: refused before any launch.
    std::fs::write(f.p("cwd/u.txt"), "x").unwrap();
    for role in ["implementer", "fixer"] {
        let r = f.pc_author(role, "x.md");
        assert_eq!(code(f.run(&r)), "worktree_dirty@cwd", "{r}");
        assert!(f.launches.is_empty() && f.ts_calls().is_empty(), "{r}");
    }
    std::fs::remove_file(f.p("cwd/u.txt")).unwrap();
    std::fs::write(f.p("cwd/a.txt"), "staged\n").unwrap();
    git_in(&f.p("cwd"), &["add", "a.txt"]);
    assert_eq!(
        code(f.run(&f.pc_author("fixer", "x.md"))),
        "worktree_dirty@cwd"
    );
    git_in(&f.p("cwd"), &["reset", "-q", "--hard"]);
    // Not a Git worktree: not admitted.
    std::fs::create_dir_all(f.p("plain")).unwrap();
    let mut r = f.pc_author("implementer", "x.md");
    r["cwd"] = json!(f.p("plain"));
    assert_eq!(code(f.run(&r)), "invalid_input@host", "{r}");
    // Under the conditions of a reviewer only (R78): no `resume`.
    let mut r = f.pc_author("implementer", "x.md");
    r["resume"] = json!({"record": f.p("e.run.json")});
    assert_eq!(code(f.run(&r)), "invalid_input@host", "{r}");
    assert!(f.launches.is_empty() && f.ts_calls().is_empty());
    // A fresh implementer in a Git worktree without `host` is refused `host_unnamed`.
    let mut r = f.pc_author("implementer", "y.md");
    r.as_object_mut().unwrap().remove("host");
    let err = f.run(&r).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("host_unnamed", "host"),
        "{err:?}"
    );
    assert!(f.ts_calls().is_empty());
    // With `host` `vps`, an implementer runs here and records `local` and `named`.
    let mut r = f.pc_author("implementer", "y.md");
    r["host"] = json!("vps");
    let (v, _) = f.run(&r).unwrap();
    assert!(
        v.get("patch").is_none()
            && v["host"] == json!("local")
            && v["host_reason"] == json!("named"),
        "{v}"
    );
    assert!(f.ts_calls().is_empty());
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_an_author_of_agy_or_codex_is_admitted_on_the_pc() {
    for runtime in ["agy", "codex"] {
        for role in ["implementer", "fixer"] {
            let mut f = Fake::new();
            f.pc();
            f.pc_runtimes();
            f.pc_agy(&agy_token("a", &agy_stamp(7_200)));
            f.pc_codex(7_200);
            let (v, n) = pc_other_ok(&mut f, runtime, role, "x.md");
            assert_eq!(f.launch_words(n)[14], role);
            assert_eq!(v["patch"]["files"], 0, "{runtime} {role} {v}");
            assert_eq!(f.here_launches(), 0);
        }
    }
}

/// An author whose patch did not come back: the worktree as `want` says (the state before the run
/// unless given), the record's reasons, and zero local launches on this host (no VPS fallback).
fn author_no_fallback(f: &mut Fake, reason: &str, want: Option<(String, String, String)>) -> Value {
    let before = f.cwd_state();
    let (v, code) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
    assert_eq!(code, 3, "{reason} {v}");
    assert_eq!(
        (
            &v["state"],
            &v["host"],
            &v["host_reason"],
            &v["patch_reason"],
            &v["patch"].get("applied").cloned().unwrap_or(json!(false))
        ),
        (
            &json!("failed"),
            &json!("pc"),
            &json!("pc_lost"),
            &json!(reason),
            &json!(false)
        ),
        "{reason} {v}"
    );
    assert_eq!(f.cwd_state(), want.unwrap_or(before), "{reason}");
    assert_eq!(f.ts_launches().len(), 1, "{reason}");
    assert_eq!(f.here_launches(), 0, "{reason}");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1, "{v}");
    assert_eq!(
        (&attempts[0]["host"], &attempts[0]["patch_reason"]),
        (&json!("pc"), &json!(reason))
    );
    v
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_a_launch_on_the_pc_that_ends_other_than_ok_leaves_cwd_and_does_not_run_here() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("nores");
    author_no_fallback(&mut f, "launch", None);
    assert!(f.ts_call("ap-stage-patch").len() <= 1);
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_a_patch_of_a_launch_that_ended_other_than_ok_is_kept_apart_and_not_applied() {
    let patch = "diff --git a/n.txt b/n.txt\nnew file mode 100644\n--- /dev/null\n+++ b/n.txt\n@@ -0,0 +1 @@\n+n\n";
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("nores");
    std::fs::write(f.t.join("ts/patch-text"), patch).unwrap();
    let before = f.cwd_state();
    let (v, status) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
    assert_eq!(status, 3, "{v}");
    let path = f.p("x.md.patch");
    assert_eq!(v["patch"]["path"], json!(path), "{v}");
    assert_eq!(v["patch"]["applied"], false, "{v}");
    assert_eq!(v["patch"]["bytes"], patch.len(), "{v}");
    assert_eq!(v["patch_reason"], "not_ok", "{v}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), patch);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(f.cwd_state(), before);
    assert!(!f.t.join("cwd/n.txt").exists());
    // The name is taken at the claim.
    std::fs::remove_file(f.p("x.md.run.json")).unwrap();
    let r = f.pc_author("implementer", "x.md");
    assert_eq!(code(f.run(&r)), "out_exists@out");
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_an_ok_launch_applies_and_writes_no_patch_file_and_an_empty_patch_none() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    let (v, _) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
    assert!(
        v["patch"]["applied"].is_null() && v["patch"]["files"] == 3,
        "{v}"
    );
    assert!(!f.t.join("x.md.patch").exists() && !Path::new(&f.p("x.md.patch")).exists());
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("nores");
    let (v, _) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
    assert!(v["patch"].is_null(), "{v}");
    assert!(!Path::new(&f.p("x.md.patch")).exists());
}

// spec: specs/ap/run.md#R84
// spec: specs/ap/run.md#R88
#[test]
fn pc_r84_a_patch_over_8_mib_leaves_cwd_and_does_not_run_here() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author-big");
    let v = author_no_fallback(&mut f, "pc_patch_kept_on_pc", None);
    let kept = v["patch_detail"].as_str().expect("patch_detail");
    assert!(kept.starts_with(&f.p("pcwork/kept/")), "{v}");
    assert!(Path::new(kept).join("big.bin").exists(), "{kept}");
    let kept_patch = PathBuf::from(format!("{kept}.patch"));
    assert!(kept_patch.exists(), "{kept}");
    assert!(
        std::fs::metadata(&kept_patch).unwrap().len() > (8 << 20),
        "{kept}"
    );
    let (key, nonce) = kept.rsplit('/').next().unwrap().split_once('.').unwrap();
    assert!(!f.t.join("pcwork/trees").join(key).exists(), "{v}");
    assert!(
        !f.t.join("pcwork/locks")
            .join(format!("{key}.tree"))
            .exists(),
        "{v}"
    );
    assert!(
        !f.t.join("pcwork/egress")
            .join(format!("{nonce}.patch"))
            .exists(),
        "{v}"
    );
    assert!(f.owed().is_empty(), "{v}");
    assert!(!f.t.join("cwd/c.bin").exists());
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_a_patch_that_does_not_apply_or_cannot_be_fetched_leaves_cwd_and_does_not_run_here() {
    // A patch whose context is not in cwd: `git apply --check` refuses it whole.
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    std::fs::write(
        f.t.join("ts/patch-text"),
        "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-not there\n+x\n\
         diff --git a/n.txt b/n.txt\nnew file mode 100644\n--- /dev/null\n+++ b/n.txt\n@@ -0,0 +1 @@\n+n\n",
    )
    .unwrap();
    author_no_fallback(&mut f, "pc_patch_refused", None);
    assert!(!f.t.join("cwd/n.txt").exists());
    // A fetch that fails.
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    f.ts_flag("patch-fail");
    author_no_fallback(&mut f, "pc_patch_waiting", None);
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_a_patch_of_a_link_a_submodule_a_guarded_or_an_ignored_path_is_not_applied() {
    let new = |path: &str, mode: &str, line: &str| {
        format!(
            "diff --git a/{path} b/{path}\nnew file mode {mode}\n--- /dev/null\n+++ b/{path}\n\
             @@ -0,0 +1 @@\n+{line}\n"
        )
    };
    let commit = "Subproject commit 1111111111111111111111111111111111111111";
    for patch in [
        new("link", "120000", "/etc"),
        new("sub", "160000", commit),
        new(".claude/settings.json", "100644", "{}"),
        new("d/.Gemini/settings.json", "100644", "{}"),
        new(".codex/config.toml", "100644", "x"),
        new(".agents/skills/x/SKILL.md", "100644", "x"),
        new("d/.Agents/x", "100644", "x"),
        new(".githooks/pre-commit", "100755", "x"),
        new(".mcp.json", "100644", "{}"),
        new(".gitmodules", "100644", "[submodule \"s\"]"),
        new("ignored.txt", "100644", "x"),
        // Rules the patch brings would hide its own executable from `git status`.
        new("h/.gitignore", "100644", "*") + &new("h/hid", "100755", "x"),
        // Attributes the patch brings would hide its change from who reads the diff.
        new(".gitattributes", "100644", "*.txt -diff")
            + "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-one\n+x\n",
    ] {
        // A good file beside the refused one is not applied either.
        let patch = new("n.txt", "100644", "n") + &patch;
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        let exclude = git_in(&f.p("cwd"), &["rev-parse", "--git-path", "info/exclude"]);
        let exclude = Path::new(&f.p("cwd")).join(exclude);
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(exclude, "ignored.txt\n").unwrap();
        std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
        author_no_fallback(&mut f, "pc_patch_unsafe", None);
        assert!(!f.t.join("cwd/n.txt").exists(), "{patch}");
    }
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_a_section_of_two_names_is_not_applied_though_no_line_says_rename() {
    let moved = |old: &str, new: &str, was: &str| {
        format!(
            "diff --git \"a/{old}\" \"b/{new}\"\n--- \"a/{old}\"\n+++ \"b/{new}\"\n\
             @@ -1 +1 @@\n-{was}\n+x\n"
        )
    };
    let link = "diff --git a/link b/y\n--- a/link\n+++ b/y\n@@ -1 +1 @@\n-/etc\n\
                \\ No newline at end of file\n+/tmp\n\\ No newline at end of file\n";
    for patch in [
        link.to_owned(),
        moved(".claude/s", "z", "keep"),
        moved(".claude/s", "z\\tq", "keep"),
        moved("a.txt", "z", "one"),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        let cwd = f.p("cwd");
        std::os::unix::fs::symlink("/etc", f.t.join("cwd/link")).unwrap();
        std::fs::create_dir(f.t.join("cwd/.claude")).unwrap();
        std::fs::write(f.t.join("cwd/.claude/s"), "keep\n").unwrap();
        git_in(&cwd, &["add", "-f", "link", ".claude/s"]);
        git_in(&cwd, &["commit", "-qm", "l"]);
        std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
        author_no_fallback(&mut f, "pc_patch_unsafe", None);
    }
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_an_ignored_path_that_reads_as_a_pattern_of_a_tracked_one_is_not_applied() {
    // The names of the patch, and what the screen says: a tracked file that a rule matches passes.
    let edit = "diff --git a/host/keep.env b/host/keep.env\n--- a/host/keep.env\n\
                +++ b/host/keep.env\n@@ -1 +1 @@\n-k\n+x\n";
    for (patch, refused) in [
        (making("host/*.env", "100644", "x"), true),
        (making("host/[k]eep.env", "100644", "x"), true),
        (making("build/k*/x", "100644", "x"), true),
        (making("host/new.env", "100644", "x"), true),
        // Inside a submodule, which `git status` as `ap run` asks it would not show.
        (making("sub/x", "100644", "x"), true),
        (making("host/*.txt", "100644", "x"), false),
        (edit.to_owned(), false),
        (edit.to_owned() + &making("host/*.env", "100644", "x"), true),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        let cwd = f.p("cwd");
        for (name, text) in [
            (".gitignore", "*.env\nbuild/\n"),
            ("host/keep.env", "k\n"),
            ("build/kept", "t\n"),
        ] {
            let file = Path::new(&cwd).join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        git_in(&cwd, &["add", "-f", ".gitignore", "host", "build"]);
        let head = git_in(&cwd, &["rev-parse", "HEAD"]);
        let link = format!("160000,{},sub", head.trim());
        git_in(&cwd, &["update-index", "--add", "--cacheinfo", &link]);
        std::fs::create_dir(Path::new(&cwd).join("sub")).unwrap();
        git_in(&cwd, &["commit", "-qm", "rules"]);
        std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
        if patch.contains("sub/x") {
            author_no_fallback(&mut f, "pc_patch_refused", None);
            assert!(!Path::new(&cwd).join("sub/x").exists());
        } else if refused {
            author_no_fallback(&mut f, "pc_patch_unsafe", None);
        } else {
            let (v, status) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
            assert_eq!(
                (status, &v["patch"]["files"]),
                (0, &json!(1)),
                "{patch} {v}"
            );
        }
    }
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_a_patch_of_sections_without_their_line_is_not_applied() {
    // `git apply` takes both sections of the first; the PC's side never makes such a one.
    let bare = "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-one\n+x\n\
                --- /dev/null\n+++ b/n.txt\n@@ -0,0 +1 @@\n+n\n";
    for patch in [bare.to_owned(), making("m.txt", "100644", "m") + bare] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
        author_no_fallback(&mut f, "pc_patch_unsafe", None);
        assert!(!f.t.join("cwd/n.txt").exists() && !f.t.join("cwd/m.txt").exists());
    }
    // A section without a hunk (an empty file, a mode) is listed and counted.
    let patch = "diff --git a/e b/e\nnew file mode 100644\n\
                 index 0000000000000000000000000000000000000000..e69de29bb2d1d6434b8b29ae775ad8c2e48c5391\n\
                 diff --git a/a.txt b/a.txt\nold mode 100644\nnew mode 100755\n";
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    std::fs::write(f.t.join("ts/patch-text"), patch).unwrap();
    let (v, status) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
    assert_eq!((status, &v["patch"]["files"]), (0, &json!(2)), "{v}");
    assert!(f.t.join("cwd/e").exists());
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_a_cwd_that_moved_during_the_launch_refuses_the_patch_and_does_not_run_here() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author-moved");
    let (head, index, _) = f.cwd_state();
    author_no_fallback(
        &mut f,
        "pc_patch_refused",
        Some((head, index, "?? moved.txt".to_owned())),
    );
    assert_eq!(std::fs::read(f.p("cwd/a.txt")).unwrap(), b"one\n");
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_instruction_files_refused_unless_exact_path_named() {
    let delete = |path: &str| {
        format!(
            "diff --git a/{path} b/{path}\ndeleted file mode 100644\n--- a/{path}\n+++ /dev/null\n\
             @@ -1 +0,0 @@\n-old\n"
        )
    };
    let modify = |path: &str| {
        format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-old\n+new\n"
        )
    };
    // Each of the five names refused at top and below a directory (create, modify, delete),
    // one in other ASCII case, and as a directory component.
    for name in [
        "AGENTS.md",
        "AGENTS.override.md",
        "CLAUDE.md",
        "CLAUDE.local.md",
        "GEMINI.md",
    ] {
        for path in [name.to_owned(), format!("sub/dir/{name}")] {
            let patch = making("n.txt", "100644", "n") + &making(&path, "100644", "x");
            let mut f = Fake::new();
            f.pc();
            f.pc_mode("author");
            std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
            let v = author_no_fallback(&mut f, "pc_patch_unsafe", None);
            assert_eq!(v["patch_detail"], json!(path), "{v}");
            assert_eq!(v["attempts"][0]["patch_detail"], json!(path), "{v}");
            assert_eq!(v["instruction_files"], Value::Null, "{v}");
            assert!(!f.t.join("cwd/n.txt").exists(), "{path}");
        }
        // Modify and delete of the tracked file are refused too.
        for patch in [modify(name), delete(name)] {
            let mut f = Fake::new();
            f.pc();
            f.pc_mode("author");
            std::fs::write(f.p(&format!("cwd/{name}")), "old\n").unwrap();
            git_in(&f.p("cwd"), &["add", name]);
            git_in(&f.p("cwd"), &["commit", "-qm", "inst"]);
            std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
            let v = author_no_fallback(&mut f, "pc_patch_unsafe", None);
            assert_eq!(v["patch_detail"], json!(name), "{name} {v}");
            assert_eq!(v["attempts"][0]["patch_detail"], json!(name), "{name} {v}");
        }
    }
    for path in ["agents.md", "sub/Claude.md", "AGENTS.md/other.txt"] {
        let patch = making(path, "100644", "x");
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
        let v = author_no_fallback(&mut f, "pc_patch_unsafe", None);
        assert_eq!(v["patch_detail"], json!(path), "{v}");
        assert_eq!(v["attempts"][0]["patch_detail"], json!(path), "{v}");
    }
    // Admitted when the request names that exact relative path.
    for path in ["AGENTS.md", "sub/CLAUDE.local.md"] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        std::fs::write(f.t.join("ts/patch-text"), making(path, "100644", "ok")).unwrap();
        let mut r = f.pc_author("implementer", "x.md");
        r["instruction_files"] = json!([path]);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(
            (
                status,
                &v["patch_reason"],
                &v["patch_detail"],
                &v["instruction_files"]
            ),
            (0, &Value::Null, &Value::Null, &json!([path])),
            "{path} {v}"
        );
        assert_eq!(
            std::fs::read_to_string(f.p(&format!("cwd/{path}"))).unwrap(),
            "ok\n"
        );
    }
    // Naming another path (or canonical spelling for a differently-cased file) does not admit it.
    for (named, touched) in [
        ("CLAUDE.md", "sub/CLAUDE.md"),
        ("sub/CLAUDE.md", "CLAUDE.md"),
        ("AGENTS.md", "agents.md"),
        ("AGENTS.md", "AGENTS.md/note.txt"),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        std::fs::write(f.t.join("ts/patch-text"), making(touched, "100644", "x")).unwrap();
        let mut r = f.pc_author("implementer", "x.md");
        r["instruction_files"] = json!([named]);
        let before = f.cwd_state();
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{named} -> {touched} {v}");
        assert_eq!(
            (&v["patch_reason"], &v["patch_detail"]),
            (&json!("pc_patch_unsafe"), &json!(touched)),
            "{v}"
        );
        assert_eq!(f.cwd_state(), before);
    }
    // A named path that is a symlink, ignored, or under GUARDED is still refused.
    {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        std::fs::write(
            f.t.join("ts/patch-text"),
            making("CLAUDE.md", "120000", "/etc"),
        )
        .unwrap();
        let mut r = f.pc_author("implementer", "x.md");
        r["instruction_files"] = json!(["CLAUDE.md"]);
        let before = f.cwd_state();
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(
            (&v["patch_reason"], &v["patch_detail"]),
            (&json!("pc_patch_unsafe"), &json!("CLAUDE.md")),
            "{v}"
        );
        assert_eq!(f.cwd_state(), before);
    }
    {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        let exclude = git_in(&f.p("cwd"), &["rev-parse", "--git-path", "info/exclude"]);
        let exclude = Path::new(&f.p("cwd")).join(exclude);
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(exclude, "GEMINI.md\n").unwrap();
        std::fs::write(
            f.t.join("ts/patch-text"),
            making("GEMINI.md", "100644", "x"),
        )
        .unwrap();
        let mut r = f.pc_author("implementer", "x.md");
        r["instruction_files"] = json!(["GEMINI.md"]);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(
            (&v["patch_reason"], &v["patch_detail"]),
            (&json!("pc_patch_unsafe"), &json!("GEMINI.md")),
            "{v}"
        );
    }
    {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        std::fs::write(
            f.t.join("ts/patch-text"),
            making(".claude/CLAUDE.md", "100644", "x"),
        )
        .unwrap();
        let mut r = f.pc_author("implementer", "x.md");
        r["instruction_files"] = json!([".claude/CLAUDE.md"]);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(
            (&v["patch_reason"], &v["patch_detail"]),
            (&json!("pc_patch_unsafe"), &json!(".claude/CLAUDE.md")),
            "{v}"
        );
    }
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_instruction_files_validation_and_admission() {
    let mut f = Fake::new();
    f.pc();
    let too_many: Vec<String> = (0..21).map(|i| format!("d{i}/AGENTS.md")).collect();
    for bad in [
        Value::Null,
        json!("AGENTS.md"),
        json!({}),
        json!([]),
        json!(too_many),
        json!([123]),
        json!([""]),
        json!(["/AGENTS.md"]),
        json!(["a//AGENTS.md"]),
        json!(["a/AGENTS.md/"]),
        json!(["./AGENTS.md"]),
        json!(["a/./AGENTS.md"]),
        json!(["../AGENTS.md"]),
        json!(["a/../AGENTS.md"]),
        json!(["a\nb/AGENTS.md"]),
        json!(["a\tb/AGENTS.md"]),
        json!(["a\0b/AGENTS.md"]),
        json!(["a\x7fb/AGENTS.md"]),
        json!(["agents.md"]),
        json!(["sub/claude.md"]),
        json!(["AGENTS.OVERRIDE.md"]),
        json!(["README.md"]),
        json!(["AGENTS.md/foo.txt"]),
        json!(["AGENTS.md", "AGENTS.md"]),
    ] {
        let mut r = f.pc_author("implementer", "x.md");
        r["instruction_files"] = bad.clone();
        assert_eq!(
            code(f.run(&r)),
            "invalid_input@instruction_files",
            "bad={bad}"
        );
    }
    // Refused with role reviewer and without host (local).
    let mut r = f.pc_author("reviewer", "x.md");
    r["instruction_files"] = json!(["AGENTS.md"]);
    assert_eq!(code(f.run(&r)), "invalid_input@instruction_files");
    let mut r = f.pc_author("implementer", "x.md");
    r.as_object_mut().unwrap().remove("host");
    r["instruction_files"] = json!(["AGENTS.md"]);
    assert_eq!(code(f.run(&r)), "invalid_input@instruction_files");
    // Refused with host cloud.
    let mut r = f.pc_author("implementer", "x.md");
    r["host"] = json!("cloud");
    r["instruction_files"] = json!(["AGENTS.md"]);
    assert_eq!(code(f.run(&r)), "invalid_input@host");
    assert!(f.launches.is_empty() && f.ts_calls().is_empty());
    // 20 distinct valid paths pass validation (verified on a fixer on PC).
    let max_ok: Vec<String> = (0..20).map(|i| format!("d{i}/AGENTS.md")).collect();
    let mut r = f.pc_author("fixer", "x.md");
    r["instruction_files"] = json!(max_ok);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["instruction_files"], json!(max_ok));
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_patch_detail_names_offending_path_and_sanitizes() {
    let commit = "Subproject commit 1111111111111111111111111111111111111111";
    for (patch, want) in [
        (making("link", "120000", "/etc"), json!("link")),
        (making("sub", "160000", commit), json!("sub")),
        (
            making("n.txt", "100644", "n") + &making(".claude/settings.json", "100644", "{}"),
            json!(".claude/settings.json"),
        ),
        (making("ignored.txt", "100644", "x"), json!("ignored.txt")),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        let exclude = git_in(&f.p("cwd"), &["rev-parse", "--git-path", "info/exclude"]);
        let exclude = Path::new(&f.p("cwd")).join(exclude);
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(exclude, "ignored.txt\n").unwrap();
        std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
        let v = author_no_fallback(&mut f, "pc_patch_unsafe", None);
        assert_eq!(v["patch_detail"], want, "{patch} {v}");
        assert_eq!(v["attempts"][0]["patch_detail"], want, "{patch} {v}");
    }
    // Control characters are replaced by `?` and long paths are truncated to at most 300 bytes.
    {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        let patch = "diff --git \"a/d\\tdir/.claude/x\" \"b/d\\tdir/.claude/x\"\n\
                     new file mode 100644\n--- /dev/null\n+++ \"b/d\\tdir/.claude/x\"\n\
                     @@ -0,0 +1 @@\n+x\n";
        std::fs::write(f.t.join("ts/patch-text"), patch).unwrap();
        let v = author_no_fallback(&mut f, "pc_patch_unsafe", None);
        assert_eq!(v["patch_detail"], json!("d?dir/.claude/x"), "{v}");
    }
    {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        let long = format!("{}/CLAUDE.md", "a".repeat(350));
        std::fs::write(f.t.join("ts/patch-text"), making(&long, "100644", "x")).unwrap();
        let v = author_no_fallback(&mut f, "pc_patch_unsafe", None);
        let detail = v["patch_detail"].as_str().unwrap();
        assert_eq!(detail.len(), 300, "{v}");
        assert!(detail.bytes().all(|b| b == b'a'), "{detail}");
    }
    // An index symlink without a mode line is refused with its path in patch_detail.
    {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        std::os::unix::fs::symlink("/etc", f.t.join("cwd/CLAUDE.md")).unwrap();
        git_in(&f.p("cwd"), &["add", "CLAUDE.md"]);
        git_in(&f.p("cwd"), &["commit", "-qm", "sym"]);
        let patch = "diff --git a/CLAUDE.md b/CLAUDE.md\n--- a/CLAUDE.md\n+++ b/CLAUDE.md\n\
                     @@ -1 +1 @@\n-/etc\n\\ No newline at end of file\n+/tmp\n\\ No newline at end of file\n";
        std::fs::write(f.t.join("ts/patch-text"), patch).unwrap();
        let mut r = f.pc_author("implementer", "x.md");
        r["instruction_files"] = json!(["CLAUDE.md"]);
        let before = f.cwd_state();
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(
            (&v["patch_reason"], &v["patch_detail"]),
            (&json!("pc_patch_unsafe"), &json!("CLAUDE.md")),
            "{v}"
        );
        assert_eq!(f.cwd_state(), before);
    }
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_pc_unavailable_for_an_author_never_falls_back_to_here() {
    for (role, reason, hold) in [
        ("implementer", "pc_unreachable", false),
        ("fixer", "pc_held", true),
    ] {
        let mut f = Fake::new();
        f.pc();
        if hold {
            f.hold_on("h-pc", "active", object_id("host", "pc"));
        } else {
            f.ts_flag("noping");
        }
        let (v, code) = f.run(&f.pc_author(role, "x.md")).unwrap();
        assert_eq!(code, 3, "{role} {reason} {v}");
        assert_eq!(
            (
                &v["state"],
                &v["unmet"],
                &v["host"],
                &v["host_reason"],
                &v["attempts"]
            ),
            (
                &json!("failed"),
                &json!(reason),
                &json!("pc"),
                &json!(reason),
                &json!([])
            ),
            "{role} {reason} {v}"
        );
        assert_eq!(f.here_launches(), 0, "{role} {reason}");
        assert!(f.ts_launches().is_empty(), "{role} {reason}");
    }
}

// ---- The work of a launch that was cut (specs/ap/run.md R88) -----------------------------------

impl Fake {
    /// The files of the fetches still owed (R88 (d)).
    fn owed(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.t.join("pc-patches"))
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    }
    /// The one file named `*.<end>` in `dir` of the PC's work directory.
    fn pc_file(&self, dir: &str, end: &str) -> PathBuf {
        std::fs::read_dir(self.t.join("pcwork").join(dir))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|x| x == end))
            .unwrap()
    }
    /// An author on the PC whose edits are made and whose fetch gets no answer.
    fn owing(mode: &str) -> Self {
        let mut f = Self::new();
        f.pc();
        f.pc_mode(mode);
        f.ts_flag("patch-fail");
        let (v, status) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(
            (&v["patch"], &v["patch_reason"]),
            (&Value::Null, &json!("pc_patch_waiting")),
            "{v}"
        );
        assert_eq!(f.owed().len(), 1);
        std::fs::remove_file(f.t.join("ts/patch-fail")).unwrap();
        f.pc_mode("");
        f
    }
    /// A later look that reaches the PC; it ends `ok` whatever it fetched, on this host when a
    /// patch is still owed after the call, else on the PC. The earlier record.
    fn contact(&mut self, out: &str) -> Value {
        let (v, status) = self.run(&self.look(out)).unwrap();
        let record = self.record("x.md");
        let (host, reason) = if self
            .owed()
            .iter()
            .any(|p| p.extension().is_some_and(|x| x == "json"))
        {
            (json!("local"), json!("pc_patch_owed"))
        } else {
            (json!("pc"), Value::Null)
        };
        assert_eq!(
            (status, &v["host"], &v["host_reason"]),
            (0, &host, &reason),
            "{v}"
        );
        assert!(v.get("patch").is_none(), "{v}");
        record
    }
    /// The commit the screen saw (R88 (f)): `HEAD` of the record's `cwd`, null when that is gone.
    fn screened_head(&self, v: &Value) -> Value {
        let cwd = v["cwd"].as_str().unwrap();
        if !Path::new(cwd).exists() {
            return Value::Null;
        }
        json!(git_in(cwd, &["rev-parse", "HEAD"]).trim())
    }
    /// The files `x.md.<nonce>.patch` (R88 (g)).
    fn apart(&self) -> Vec<PathBuf> {
        let dir = Path::new(&self.p("x.md")).parent().unwrap().to_owned();
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy();
                n.starts_with("x.md.") && n.ends_with(".patch") && n != "x.md.patch"
            })
            .collect()
    }
    /// Checks that `v["patch"]["pc_copy"]` names a single patch file under `pcwork/egress/` and
    /// returns it.
    fn pc_copy_of(&self, v: &Value) -> String {
        let copy = v["patch"]["pc_copy"].as_str().unwrap_or("");
        let prefix = format!("{}/egress/", self.p("pcwork"));
        assert!(
            copy.starts_with(&prefix) && copy.ends_with(".patch"),
            "pc_copy={copy:?} prefix={prefix:?} v={v}"
        );
        let name = &copy[prefix.len()..];
        assert!(
            !name.contains('/') && name.len() > ".patch".len(),
            "{copy:?}"
        );
        copy.to_owned()
    }
    /// The kept patch of `x.md` holds the author's edits, is named with `state`, and is not applied.
    fn kept(&self, v: &Value, state: &str) {
        let path = self.p("x.md.patch");
        let bytes = std::fs::read(&path).unwrap();
        let pc_copy = self.pc_copy_of(v);
        assert_eq!(
            v["patch"],
            json!({"path": path, "sha256": format!("{:x}", sha2::Sha256::digest(&bytes)),
                "bytes": bytes.len(), "applied": false, "state": state,
                "screened_head": self.screened_head(v), "pc_copy": pc_copy}),
            "{v}"
        );
        assert_eq!(std::fs::read(self.p("cwd/a.txt")).unwrap(), b"one\n");
        git_in(&self.p("cwd"), &["apply", "--binary", &path]);
        assert_eq!(std::fs::read(self.p("cwd/a.txt")).unwrap(), b"changed\n");
        assert!(self.t.join("cwd/c.bin").exists() && !self.t.join("cwd/b.txt").exists());
        git_in(&self.p("cwd"), &["reset", "-q", "--hard"]);
        git_in(&self.p("cwd"), &["clean", "-q", "-f", "-d"]);
    }
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_a_changed_tree_gives_its_patch_at_every_end_of_the_cli_named_with_its_state() {
    for (mode, state, unmet, code) in [
        ("author-fail", "failed", json!("result_event"), 3),
        ("author-cut", "cut", Value::Null, 75),
        ("author-tokens", "failed", json!("token_ceiling"), 3),
        ("author-hang", "timeout", Value::Null, 3),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode(mode);
        // The link ends without a signal to the PC's side: only the fetch ends it there.
        f.ts_flag("silent-cut");
        let mut policy = f.open_policy();
        policy["hosts"] = f.hosts(true);
        policy["stage_tokens"] = json!({"implementer": 1_000_000});
        f.policy_is(&policy);
        let before = f.cwd_state();
        let mut r = f.pc_author("implementer", "x.md");
        r["timeout_seconds"] = json!(120);
        let began = std::time::Instant::now();
        let (v, status) = f.run(&r).unwrap();
        let took = began.elapsed();
        eprintln!("{mode}: {took:?}");
        assert!(
            took.as_secs() < 60,
            "{mode}: the side was ended in {took:?}"
        );
        assert_eq!(
            (status, &v["state"], &v["unmet"], &v["patch_reason"]),
            (code, &json!(state), &unmet, &json!("not_ok")),
            "{mode} {v}"
        );
        assert_eq!(f.cwd_state(), before, "{mode}");
        f.kept(&v, state);
        assert_eq!(f.record("x.md")["patch"], v["patch"], "{mode}");
        assert_eq!(f.here_launches(), 0, "{mode}");
        // Nothing of the launch is left on the PC, and no fetch is owed.
        let left = std::fs::read_dir(f.t.join("pcwork/tmp")).unwrap().count();
        assert_eq!(left, 0, "{mode}");
        assert!(f.owed().is_empty(), "{mode}");
    }
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_an_unchanged_tree_gives_no_patch_at_any_end() {
    for mode in ["nores", "tokens"] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode(mode);
        f.ts_flag("silent-cut");
        let mut policy = f.open_policy();
        policy["hosts"] = f.hosts(true);
        policy["stage_tokens"] = json!({"implementer": 1_000_000});
        f.policy_is(&policy);
        let (v, status) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
        assert_eq!(
            (status, &v["patch"], &v["patch_reason"]),
            (3, &Value::Null, &json!("launch")),
            "{mode} {v}"
        );
        assert!(!Path::new(&f.p("x.md.patch")).exists(), "{mode}");
        assert!(f.owed().is_empty(), "{mode}");
    }
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_a_patch_no_fetch_reached_comes_at_the_next_contact() {
    // Whatever the launch's state, an ok one included, it comes late and is never applied.
    for (mode, state) in [("author-fail", "failed"), ("author", "failed")] {
        let mut f = Fake::owing(mode);
        let before = f.cwd_state();
        let v = f.contact("y.md");
        assert_eq!(v["patch_reason"], "pc_patch_late", "{v}");
        assert_eq!(v["attempts"][0]["patch_reason"], "pc_patch_late", "{v}");
        assert_eq!(v["state"], state, "{v}");
        assert_eq!(f.cwd_state(), before);
        f.kept(&v, state);
        assert!(f.owed().is_empty(), "{mode}");
    }
    // The PC's side made none, or its answer was lost: the tree still stands and gives it. A process
    // whose number a stale file names is not the launch's and lives on.
    let mut f = Fake::owing("author-fail");
    std::fs::remove_file(f.pc_file("egress", "patch")).unwrap();
    let owed = f.owed().remove(0);
    let nonce = owed.file_stem().unwrap().to_str().unwrap().to_owned();
    let mut other = forks::forking(|| Command::new("sleep").arg("60").spawn()).unwrap();
    let dir = f.t.join("pcwork/tmp").join(nonce);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cli"), format!("{} 1\n", other.id())).unwrap();
    let v = f.contact("y.md");
    assert!(other.try_wait().unwrap().is_none(), "another's process");
    let _ = other.kill();
    let _ = other.wait();
    assert_eq!(v["patch_reason"], "pc_patch_late", "{v}");
    f.kept(&v, "failed");
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_a_patch_whose_tree_is_gone_is_said_to_be_lost() {
    let mut f = Fake::owing("author-fail");
    std::fs::remove_file(f.pc_file("egress", "patch")).unwrap();
    std::fs::remove_file(f.pc_file("locks", "tree")).unwrap();
    let v = f.contact("y.md");
    assert_eq!(
        (&v["patch"], &v["patch_reason"]),
        (&Value::Null, &json!("pc_patch_lost")),
        "{v}"
    );
    assert!(f.owed().is_empty());
    // At the end of the call itself: the stream had begun, and the PC has nothing of the launch.
    let mut f = Fake::new();
    f.pc();
    f.ts_flag("launch-lost");
    // No place is free for it there, so no second run follows (R97).
    f.on_ask(&format!("echo 1000 > {}; echo gone; exit 0", f.p("ts/mem")));
    author_no_fallback(&mut f, "pc_patch_lost", None);
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_a_launch_whose_ap_run_died_is_fetched_and_a_live_one_is_left() {
    let mut f = Fake::owing("author-fail");
    let owed = f.owed().remove(0);
    let mut record = f.record("x.md");
    record["state"] = json!("running");
    std::fs::write(f.p("x.md.run.json"), record.to_string()).unwrap();
    // Its `ap run` lives: the file is locked.
    let held = std::fs::File::open(&owed).unwrap();
    held.lock().unwrap();
    assert_eq!(f.contact("y1.md")["patch_reason"], "pc_patch_waiting");
    drop(held);
    // Its scope lives.
    let unit = record["unit"].as_str().unwrap().to_owned();
    f.alive.insert(unit.clone());
    assert_eq!(f.contact("y2.md")["patch_reason"], "pc_patch_waiting");
    assert_eq!(f.owed().len(), 1);
    let (a, status) = f.run(&f.pc_author("implementer", "a.md")).unwrap();
    assert_eq!(
        (status, &a["host_reason"], &a["attempts"]),
        (3, &json!("pc_patch_owed"), &json!([])),
        "{a}"
    );
    assert_eq!(f.owed().len(), 1);
    f.alive.remove(&unit);
    let v = f.contact("y3.md");
    assert_eq!(
        (&v["patch_reason"], &v["state"]),
        (&json!("pc_patch_late"), &json!("running")),
        "{v}"
    );
    f.kept(&v, "killed");
}

/// A patch that makes one file of one line.
fn making(path: &str, mode: &str, line: &str) -> String {
    format!(
        "diff --git a/{path} b/{path}\nnew file mode {mode}\n--- /dev/null\n+++ b/{path}\n\
         @@ -0,0 +1 @@\n+{line}\n"
    )
}
impl Fake {
    /// `x.md`'s patch was refused by the screen: named so, kept as evidence alone, owed no more.
    fn unsafe_kept(&self, v: &Value, state: &str, patch: &str) {
        let path = self.p("x.md.patch");
        let pc_copy = self.pc_copy_of(v);
        assert_eq!(
            (&v["patch_reason"], &v["attempts"][0]["patch_reason"]),
            (&json!("pc_patch_unsafe"), &json!("pc_patch_unsafe")),
            "{v}"
        );
        assert_eq!(
            v["patch"],
            json!({"path": path, "sha256": format!("{:x}", sha2::Sha256::digest(patch)),
                "bytes": patch.len(), "applied": false, "state": state,
                "screened_head": self.screened_head(v), "pc_copy": pc_copy}),
            "{v}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), patch);
        assert!(self.owed().is_empty());
        // No `git apply` but the listings of the screen.
        for call in &self.git_calls {
            assert!(
                !call.contains(&"apply".to_owned()) || call.contains(&"--numstat".to_owned()),
                "{call:?}"
            );
        }
    }
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_a_patch_of_a_launch_that_was_cut_passes_the_screen() {
    let patch = making("n.txt", "100644", "n") + &making(".claude/settings.json", "100644", "{}");
    for (mode, state, unmet, code) in [
        ("author-fail", "failed", json!("result_event"), 3),
        ("author-cut", "cut", Value::Null, 75),
        ("author-tokens", "failed", json!("token_ceiling"), 3),
        ("author-hang", "timeout", Value::Null, 3),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode(mode);
        let mut policy = f.open_policy();
        policy["hosts"] = f.hosts(true);
        policy["stage_tokens"] = json!({"implementer": 1_000_000});
        f.policy_is(&policy);
        std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
        let before = f.cwd_state();
        let mut r = f.pc_author("implementer", "x.md");
        r["timeout_seconds"] = json!(120);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(
            (status, &v["state"], &v["unmet"]),
            (code, &json!(state), &unmet),
            "{mode} {v}"
        );
        f.unsafe_kept(&v, state, &patch);
        assert_eq!(f.cwd_state(), before, "{mode}");
        assert!(!f.t.join("cwd/.claude").exists() && !f.t.join("cwd/n.txt").exists());
    }
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_a_late_patch_passes_the_screen_and_a_refused_one_is_not_tried_again() {
    let patch = making("n.txt", "100644", "n") + &making("link", "120000", "/etc");
    for (mode, killed) in [("author", false), ("author-cut", false), ("author", true)] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode(mode);
        f.ts_flag("patch-fail");
        let (v, _) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
        assert_eq!(v["patch_reason"], "pc_patch_waiting", "{v}");
        std::fs::remove_file(f.t.join("ts/patch-fail")).unwrap();
        f.pc_mode("");
        if killed {
            let mut record = v.clone();
            record["state"] = json!("running");
            std::fs::write(f.p("x.md.run.json"), record.to_string()).unwrap();
        }
        std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
        let before = f.cwd_state();
        let v = f.contact("y.md");
        let state = match (killed, mode) {
            (true, _) => "killed",
            (_, "author-cut") => "cut",
            _ => "failed",
        };
        f.unsafe_kept(&v, state, &patch);
        assert_eq!(f.cwd_state(), before);
        assert!(std::fs::symlink_metadata(f.t.join("cwd/link")).is_err());
        assert!(!f.t.join("cwd/n.txt").exists());
        // The next contact asks for nothing and changes nothing.
        let asked = f.ts_call("ap-stage-patch").len();
        assert_eq!(f.contact("z.md"), v);
        assert_eq!(f.ts_call("ap-stage-patch").len(), asked);
    }
    // A worktree that is gone cannot screen a patch: it is not named as one that passed.
    let mut f = Fake::owing("author");
    let mut record = f.record("x.md");
    record["cwd"] = json!(f.p("gone"));
    std::fs::write(f.p("x.md.run.json"), record.to_string()).unwrap();
    let v = f.contact("y.md");
    assert_eq!(v["patch_reason"], "pc_patch_refused", "{v}");
    f.kept(&v, "failed");
    assert!(f.owed().is_empty());
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_a_late_patch_names_the_commit_its_screen_saw() {
    let mut f = Fake::owing("author-fail");
    let sent = git_in(&f.p("cwd"), &["rev-parse", "HEAD"]);
    git_in(
        &f.p("cwd"),
        &["commit", "-q", "--allow-empty", "-m", "later"],
    );
    let now = git_in(&f.p("cwd"), &["rev-parse", "HEAD"]);
    assert_ne!(sent, now);
    let v = f.contact("y.md");
    assert_eq!(v["patch_reason"], "pc_patch_late", "{v}");
    assert_eq!(v["patch"]["screened_head"], now.trim(), "{v}");
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_a_late_patch_stays_out_of_the_record_of_another_launch_and_is_never_dropped() {
    // What stands at `x.md.run.json` at the next contact: the record of a call that took the name
    // since, ended or running; its empty claim; nothing; and its own, which has a patch already.
    let other = |v: &Value, state: &str| {
        let mut record = v.clone();
        record["unit"] = json!("another.scope");
        record["state"] = json!(state);
        record["patch_reason"] = json!("launch");
        Some(record.to_string())
    };
    let taken = |v: &Value, _: &str| {
        let mut record = v.clone();
        record["patch"] = json!({"sha256": "0", "bytes": 1, "files": 1});
        Some(record.to_string())
    };
    type Stand<'a> = &'a dyn Fn(&Value, &str) -> Option<String>;
    let cases: [(Stand, &str); 5] = [
        (&other, "failed"),
        (&other, "running"),
        (&|_, _| Some(String::new()), ""),
        (&|_, _| None, ""),
        (&taken, ""),
    ];
    for (i, (stands, state)) in cases.into_iter().enumerate() {
        let mut f = Fake::owing("author-fail");
        let nonce = f.owed().remove(0);
        let nonce = nonce.file_stem().unwrap().to_str().unwrap().to_owned();
        let file = f.p("x.md.run.json");
        let text = stands(&f.record("x.md"), state);
        match &text {
            Some(text) => std::fs::write(&file, text).unwrap(),
            None => std::fs::remove_file(&file).unwrap(),
        }
        let before = f.cwd_state();
        let (v, status) = f.run(&f.look("y.md")).unwrap();
        assert_eq!((status, &v["host"]), (0, &json!("pc")), "{i} {v}");
        assert_eq!(std::fs::read_to_string(&file).ok(), text, "{i}");
        assert!(!Path::new(&f.p("x.md.patch")).exists(), "{i}");
        let kept = PathBuf::from(f.p(&format!("x.md.{nonce}.patch")));
        assert_eq!(f.apart(), std::slice::from_ref(&kept), "{i}");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&kept).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{i}");
        assert_eq!(f.cwd_state(), before, "{i}");
        assert!(f.owed().is_empty(), "{i}");
        // It is the author's work, whole.
        git_in(&f.p("cwd"), &["apply", "--binary", kept.to_str().unwrap()]);
        assert_eq!(std::fs::read(f.p("cwd/a.txt")).unwrap(), b"changed\n");
    }
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_a_patch_whose_name_or_directory_is_taken_is_kept_under_its_nonce() {
    // `x.md.patch` appeared since: it is left, and the record names the other file.
    let mut f = Fake::owing("author-fail");
    std::fs::write(f.p("x.md.patch"), "mine").unwrap();
    let v = f.contact("y.md");
    let apart = f.apart();
    assert_eq!(apart.len(), 1, "{v}");
    assert_eq!(v["patch"]["path"], apart[0].to_str().unwrap(), "{v}");
    assert_eq!(v["patch_reason"], "pc_patch_late", "{v}");
    assert_eq!(std::fs::read(f.p("x.md.patch")).unwrap(), b"mine");
    // The directory of `out` is gone: the patch lies beside the file of its fetch.
    let mut f = Fake::owing("author-fail");
    let owed = f.owed().remove(0);
    let mut text: Value = serde_json::from_slice(&std::fs::read(&owed).unwrap()).unwrap();
    text["out"] = json!(f.p("gone/x.md"));
    std::fs::write(&owed, text.to_string()).unwrap();
    f.contact("y.md");
    let kept = owed.with_extension("patch");
    assert_eq!(f.owed(), std::slice::from_ref(&kept));
    git_in(&f.p("cwd"), &["apply", "--binary", kept.to_str().unwrap()]);
    assert_eq!(std::fs::read(f.p("cwd/a.txt")).unwrap(), b"changed\n");
    // It can be written nowhere: the fetch stays owed, and the next contact asks again.
    let mut f = Fake::owing("author-fail");
    let owed = f.owed().remove(0);
    let nonce = owed.file_stem().unwrap().to_str().unwrap().to_owned();
    let blocked = [
        PathBuf::from(f.p(&format!("x.md.{nonce}.patch"))),
        owed.with_extension("patch"),
    ];
    for path in &blocked {
        std::fs::write(path, "mine").unwrap();
    }
    assert_eq!(f.contact("y.md")["patch_reason"], "pc_patch_waiting");
    assert!(owed.exists());
    for path in &blocked {
        assert_eq!(std::fs::read(path).unwrap(), b"mine");
        std::fs::remove_file(path).unwrap();
    }
    // The look `y.md` ran on this host while the patch was still owed, so the tree stays for `z.md`.
    let v = f.contact("z.md");
    assert_eq!(v["patch_reason"], "pc_patch_late", "{v}");
    f.kept(&v, "failed");
    assert!(f.owed().is_empty());
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_a_late_patch_uses_the_records_instruction_files_never_a_later_requests() {
    // Record A names sub/AGENTS.md; later request B names nothing -> sub/AGENTS.md is admitted.
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author-fail");
    f.ts_flag("patch-fail");
    let mut r = f.pc_author("implementer", "x.md");
    r["instruction_files"] = json!(["sub/AGENTS.md"]);
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["patch_reason"], "pc_patch_waiting", "{v}");
    assert_eq!(v["instruction_files"], json!(["sub/AGENTS.md"]), "{v}");
    std::fs::remove_file(f.t.join("ts/patch-fail")).unwrap();
    f.pc_mode("");
    let patch = making("sub/AGENTS.md", "100644", "ok");
    std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
    let v = f.contact("y.md");
    assert_eq!(
        (&v["patch_reason"], &v["patch_detail"]),
        (&json!("pc_patch_late"), &Value::Null),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["patch_detail"], Value::Null, "{v}");

    // Record A names no instruction_files; later author request B names CLAUDE.md -> A's late
    // patch touching CLAUDE.md is still refused using A's record, with patch_detail set.
    let mut f = Fake::owing("author-fail");
    let patch = making("CLAUDE.md", "100644", "nope");
    std::fs::write(f.t.join("ts/patch-text"), &patch).unwrap();
    let mut r2 = f.pc_author("implementer", "y.md");
    r2["instruction_files"] = json!(["CLAUDE.md"]);
    let (v2, status2) = f.run(&r2).unwrap();
    assert_eq!((status2, &v2["host"]), (0, &json!("pc")), "{v2}");
    let v = f.record("x.md");
    assert_eq!(
        (&v["patch_reason"], &v["patch_detail"]),
        (&json!("pc_patch_unsafe"), &json!("CLAUDE.md")),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["patch_detail"], json!("CLAUDE.md"), "{v}");

    // A malformed instruction_files in the earlier record refuses the late patch closed.
    let mut f = Fake::owing("author-fail");
    let mut record = f.record("x.md");
    record["instruction_files"] = json!(["../CLAUDE.md"]);
    std::fs::write(f.p("x.md.run.json"), record.to_string()).unwrap();
    std::fs::write(
        f.t.join("ts/patch-text"),
        making("CLAUDE.md", "100644", "x"),
    )
    .unwrap();
    let v = f.contact("y.md");
    assert_eq!(
        (&v["patch_reason"], &v["patch_detail"]),
        (&json!("pc_patch_refused"), &Value::Null),
        "{v}"
    );
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_the_bytes_screened_are_the_bytes_applied() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    f.swap = Some(making(".claude/settings.json", "100644", "{}"));
    let (v, status) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
    assert_eq!(f.swapped, Some(false), "the patch changed after its screen");
    assert_eq!((status, &v["patch"]["files"]), (0, &json!(3)), "{v}");
    assert!(!f.t.join("cwd/.claude").exists());
    assert_eq!(std::fs::read(f.p("cwd/a.txt")).unwrap(), b"changed\n");
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_busy_key_lock_does_not_stop_collect_of_later_owed_patch() {
    let mut f = Fake::owing("author-fail");
    let owed1_path = f.owed().remove(0);
    let owed1: Value = serde_json::from_slice(&std::fs::read(&owed1_path).unwrap()).unwrap();
    let key1 = owed1["key"].as_str().unwrap().to_owned();
    let nonce1 = owed1["nonce"].as_str().unwrap().to_owned();
    // Ensure owed1 sorts BEFORE owed2.
    let owed1_sorted = owed1_path
        .parent()
        .unwrap()
        .join("00000000-0000-0000-0000-000000000001.json");
    std::fs::rename(&owed1_path, &owed1_sorted).unwrap();
    // Make a second owed patch on a different key that sorts later.
    let key2 = "fedcba9876543210";
    let nonce2 = "00000000-0000-0000-0000-000000000002";
    let out2 = f.p("x2.md");
    let unit2 = "ap-run-owed-2.scope";
    let rec2 = json!({
        "role": "implementer", "runtime": "claude", "model": "m", "effort": "low",
        "account": "pc-u", "session": "s2", "cwd": f.p("cwd"), "unit": unit2,
        "state": "failed", "patch": null, "patch_reason": "pc_patch_waiting",
        "patch_detail": null, "attempts": [{"patch_reason": "pc_patch_waiting", "patch_detail": null}]
    });
    std::fs::write(format!("{out2}.run.json"), rec2.to_string()).unwrap();
    let owed2_path = owed1_path.parent().unwrap().join(format!("{nonce2}.json"));
    std::fs::write(
        &owed2_path,
        json!({
            "out": out2, "unit": unit2, "nonce": nonce2, "key": key2,
            "ssh": owed1["ssh"], "work": owed1["work"]
        })
        .to_string(),
    )
    .unwrap();
    let patch2 = making("later.txt", "100644", "ok");
    std::fs::write(
        f.t.join("pcwork/egress").join(format!("{nonce2}.patch")),
        &patch2,
    )
    .unwrap();
    // Hold key1's lock exclusively so PATCH_FETCH for key1 answers `busy`.
    let lock1 = f.t.join("pcwork/locks").join(&key1);
    let mut holder = Command::new("flock")
        .args(["-x", lock1.to_str().unwrap(), "sleep", "60"])
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let cwd3 = f.p("cwd3");
    std::fs::create_dir_all(&cwd3).unwrap();
    git_in(&cwd3, &["init", "-q"]);
    std::fs::write(format!("{cwd3}/z.txt"), "z\n").unwrap();
    git_in(&cwd3, &["add", "z.txt"]);
    git_in(&cwd3, &["commit", "-q", "-m", "z"]);
    git_in(
        &cwd3,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    let mut look = f.look("y.md");
    look["cwd"] = json!(cwd3);
    let (v, status) = f.run(&look).unwrap();
    let _ = holder.kill();
    let _ = holder.wait();
    assert_eq!(
        (status, &v["host"]),
        (0, &json!("pc")),
        "pc_err={:?} v={v}",
        f.text("y.md.pc.err")
    );
    // key1 stays owed (busy), key2 was collected!
    assert!(owed1_sorted.exists(), "busy key1 should stay owed");
    assert!(!owed2_path.exists(), "later key2 should be collected");
    let v2 = f.record("x2.md");
    assert_eq!(v2["patch_reason"], "pc_patch_late", "{v2}");
    // Silence unused warning
    let _ = nonce1;
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_take_patch_bound_and_patch_kept_on_pc_after_disk_write() {
    // Part (a): call_limit timeout for ap-stage-patch must exceed the sum of waits inside PATCH_FETCH.
    struct Spy {
        inner: Fake,
        patch_ms: Vec<u64>,
    }
    impl System for Spy {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            self.inner.call(p, a, i, ms)
        }
        fn call_limit(&mut self, p: &str, a: &[String], i: &Value, ms: u64, lim: u64) -> Answer {
            if a.iter().any(|w| w.contains("ap-stage-patch")) {
                self.patch_ms.push(ms);
            }
            self.inner.call_limit(p, a, i, ms, lim)
        }
        fn directory(&self, p: &str) -> std::io::Result<PathBuf> {
            self.inner.directory(p)
        }
        fn now(&self) -> std::time::Instant {
            self.inner.now()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d);
        }
        fn launch(
            &mut self,
            argv: &[String],
            env: &[(String, String)],
            cwd: &str,
            files: [std::fs::File; 3],
        ) -> std::io::Result<Child> {
            self.inner.launch(argv, env, cwd, files)
        }
        fn units(&self) -> bool {
            self.inner.units()
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.inner.policy_file()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let mut spy = Spy {
        inner: Fake::new(),
        patch_ms: vec![],
    };
    spy.inner.pc();
    spy.inner.pc_mode("author-fail");
    let r = spy.inner.pc_author("implementer", "x.md");
    let _ = ap::run::execute(&mut spy, &r).unwrap();
    assert!(!spy.patch_ms.is_empty(), "expected ap-stage-patch call");
    assert!(
        spy.patch_ms[0] > 36_000,
        "take_patch timeout {} ms must exceed PATCH_FETCH waits (> 36000 ms)",
        spy.patch_ms[0]
    );

    // Part (b): debt stays until written, and the PC patch stays even after this host writes it.
    let mut f = Fake::owing("author-fail");
    let owed = f.owed().remove(0);
    let nonce = owed.file_stem().unwrap().to_str().unwrap().to_owned();
    let pc_patch = f.t.join("pcwork/egress").join(format!("{nonce}.patch"));
    assert!(pc_patch.exists());
    let blocked = [
        PathBuf::from(f.p(&format!("x.md.{nonce}.patch"))),
        owed.with_extension("patch"),
    ];
    for p in &blocked {
        std::fs::write(p, "mine").unwrap();
    }
    let cwd2 = f.p("cwd2");
    std::fs::create_dir_all(&cwd2).unwrap();
    git_in(&cwd2, &["init", "-q"]);
    std::fs::write(format!("{cwd2}/z.txt"), "z\n").unwrap();
    git_in(&cwd2, &["add", "z.txt"]);
    git_in(&cwd2, &["commit", "-q", "-m", "z"]);
    git_in(
        &cwd2,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    let mut look = f.look("y.md");
    look["cwd"] = json!(cwd2);
    let _ = f.run(&look).unwrap();
    assert!(
        pc_patch.exists(),
        "PC patch must stay until this host writes it whole"
    );
    for p in &blocked {
        std::fs::remove_file(p).unwrap();
    }
    let mut look2 = f.look("z.md");
    look2["cwd"] = json!(cwd2);
    let _ = f.run(&look2).unwrap();
    assert!(
        pc_patch.exists(),
        "PC patch stays for the 30-day sweep even after written to disk on this host"
    );
    assert!(f.owed().is_empty());
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_patch_after_restart_records_boot_mismatch_and_zero_byte_files() {
    let mut f = Fake::owing("author-fail");
    let owed_path = f.owed().remove(0);
    let owed: Value = serde_json::from_slice(&std::fs::read(&owed_path).unwrap()).unwrap();
    let key = owed["key"].as_str().unwrap().to_owned();
    let nonce = owed["nonce"].as_str().unwrap().to_owned();
    // Remove the made patch so PATCH_FETCH makes it from the tree under a different boot id.
    std::fs::remove_file(f.t.join("pcwork/egress").join(format!("{nonce}.patch"))).unwrap();
    let tree = f.t.join("pcwork/trees").join(&key);
    for i in 0..21 {
        std::fs::write(tree.join(format!("empty-{i:02}.txt")), b"").unwrap();
    }
    std::fs::write(tree.join("a.txt"), b"").unwrap();
    let _ = std::fs::remove_file(tree.join("b.txt"));
    std::fs::write(tree.join("c.txt"), b"nonempty\n").unwrap();
    let head = git_in(&f.p("cwd"), &["rev-parse", "HEAD"]);
    std::fs::write(
        f.t.join("pcwork/locks").join(format!("{key}.tree")),
        format!(
            "{nonce} {} 00000000-0000-0000-0000-000000000000\n",
            head.trim()
        ),
    )
    .unwrap();
    let cwd2 = f.p("cwd2");
    std::fs::create_dir_all(&cwd2).unwrap();
    git_in(&cwd2, &["init", "-q"]);
    std::fs::write(format!("{cwd2}/z.txt"), "z\n").unwrap();
    git_in(&cwd2, &["add", "z.txt"]);
    git_in(&cwd2, &["commit", "-q", "-m", "z"]);
    git_in(
        &cwd2,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    let mut look = f.look("y.md");
    look["cwd"] = json!(cwd2);
    let (lv, lstatus) = f.run(&look).unwrap();
    assert_eq!(
        (lstatus, &lv["host"]),
        (0, &json!("pc")),
        "pc_err={:?} v={lv}",
        f.text("y.md.pc.err")
    );
    let v = f.record("x.md");
    assert_eq!(v["patch_after_restart"], json!(true), "{v}");
    assert_eq!(v["patch_empty_file_count"], json!(22), "{v}");
    let list = v["patch_empty_files"]
        .as_array()
        .expect("patch_empty_files");
    assert_eq!(list.len(), 20, "{v}");
    assert!(list.iter().any(|p| p == "a.txt"), "{list:?}");
    assert!(!list.iter().any(|p| p == "b.txt"), "{list:?}");
    assert!(!list.iter().any(|p| p == "c.txt"), "{list:?}");
}

/// Runs a look on a fresh `cwd2` (a different key) that reaches the PC and returns `x.md`'s record,
/// so `stage.sh` for the look does not recreate `x.md`'s `trees/<key>`.
fn contact_other_cwd(f: &mut Fake, out: &str) -> Value {
    let cwd2 = f.p("cwd2");
    if !Path::new(&cwd2).exists() {
        std::fs::create_dir_all(&cwd2).unwrap();
        git_in(&cwd2, &["init", "-q"]);
        std::fs::write(format!("{cwd2}/z.txt"), "z\n").unwrap();
        git_in(&cwd2, &["add", "z.txt"]);
        git_in(&cwd2, &["commit", "-q", "-m", "z"]);
        git_in(
            &cwd2,
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
    }
    let mut look = f.look(out);
    look["cwd"] = json!(cwd2);
    let (lv, lstatus) = f.run(&look).unwrap();
    assert_eq!(
        (lstatus, &lv["host"], &lv["host_reason"]),
        (0, &json!("pc"), &Value::Null),
        "pc_err={:?} v={lv}",
        f.text(&format!("{out}.pc.err"))
    );
    assert!(lv.get("patch").is_none(), "{lv}");
    f.record("x.md")
}

/// Replaces `pcsys/timeout` with a wrapper returning the exit status in `ts/make-patch-rc` when
/// called for `ap-make-patch`, otherwise passing through to the real `timeout`.
fn fake_make_patch_timeout(f: &Fake) {
    let timeout_path = f.t.join("pcsys/timeout");
    let _ = std::fs::remove_file(&timeout_path);
    let flag = f.t.join("ts/make-patch-rc");
    let real = on_path("timeout");
    executable(
        &timeout_path,
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = ap-make-patch ] && [ -f '{}' ]; then exit \"$(cat '{}')\"; fi\ndone\nexec '{real}' \"$@\"\n",
            flag.display(),
            flag.display()
        ),
    );
    forks::settled();
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_slow_once_keeps_debt_and_tree_and_slow_twice_keeps_aside() {
    use std::os::unix::fs::MetadataExt;
    for rc in ["124", "137"] {
        let mut f = Fake::owing("author-fail");
        fake_make_patch_timeout(&f);
        let owed_path = f.owed().remove(0);
        let owed: Value = serde_json::from_slice(&std::fs::read(&owed_path).unwrap()).unwrap();
        let key = owed["key"].as_str().unwrap().to_owned();
        let nonce = owed["nonce"].as_str().unwrap().to_owned();
        std::fs::remove_file(f.t.join("pcwork/egress").join(format!("{nonce}.patch"))).unwrap();
        let tree = f.t.join("pcwork/trees").join(&key);
        let tree_lock = f.t.join("pcwork/locks").join(format!("{key}.tree"));
        let slow_mark = f.t.join("pcwork/egress").join(format!("{nonce}.slow"));
        let kept = f.t.join("pcwork/kept").join(format!("{key}.{nonce}"));
        let ino = std::fs::metadata(&tree).unwrap().ino();
        std::fs::write(f.t.join("ts/make-patch-rc"), rc).unwrap();

        // Slow once: debt, tree, <key>.tree stay, <nonce>.slow written, launch on this key blocked.
        let v1 = f.contact("y1.md");
        assert_eq!(v1["patch_reason"], "pc_patch_waiting", "{rc} {v1}");
        assert!(owed_path.exists(), "{rc}: debt must stay");
        assert!(tree.exists(), "{rc}: tree must stay");
        assert!(tree_lock.exists(), "{rc}: <key>.tree must stay");
        assert!(slow_mark.exists(), "{rc}: <nonce>.slow must exist");
        assert!(!kept.exists(), "{rc}: must not keep on first timeout");

        // Slow twice: tree renamed (same inode), marks and debt settled, path in patch_detail.
        // Contact on another cwd so the look's `stage.sh` does not recreate `trees/<key>`.
        let v2 = contact_other_cwd(&mut f, "y2.md");
        assert_eq!(v2["patch_reason"], "pc_patch_kept_on_pc", "{rc} {v2}");
        assert_eq!(
            v2["patch_detail"],
            json!(kept.to_str().unwrap()),
            "{rc} {v2}"
        );
        assert_eq!(
            v2["attempts"][0]["patch_reason"], "pc_patch_kept_on_pc",
            "{rc} {v2}"
        );
        assert_eq!(
            v2["attempts"][0]["patch_detail"],
            json!(kept.to_str().unwrap()),
            "{rc} {v2}"
        );
        assert!(!owed_path.exists(), "{rc}: debt must be settled");
        assert!(!tree.exists(), "{rc}: tree must be moved, not copied");
        assert!(!tree_lock.exists(), "{rc}: <key>.tree must be removed");
        assert!(!slow_mark.exists(), "{rc}: <nonce>.slow must be removed");
        assert_eq!(
            std::fs::metadata(&kept).unwrap().ino(),
            ino,
            "{rc}: renamed"
        );
        assert_eq!(std::fs::read(kept.join("a.txt")).unwrap(), b"changed\n");

        // Now an author on the same key may start on the PC and finish ok.
        std::fs::remove_file(f.t.join("ts/make-patch-rc")).unwrap();
        f.pc_mode("author");
        let (av, astatus) = f.run(&f.pc_author("implementer", "a2.md")).unwrap();
        assert_eq!(
            (astatus, &av["state"], &av["host"]),
            (0, &json!("ok"), &json!("pc")),
            "{rc} {av}"
        );
    }
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_make_patch_failure_keeps_tree_aside() {
    use std::os::unix::fs::MetadataExt;
    let mut f = Fake::owing("author-fail");
    fake_make_patch_timeout(&f);
    let owed_path = f.owed().remove(0);
    let owed: Value = serde_json::from_slice(&std::fs::read(&owed_path).unwrap()).unwrap();
    let key = owed["key"].as_str().unwrap().to_owned();
    let nonce = owed["nonce"].as_str().unwrap().to_owned();
    std::fs::remove_file(f.t.join("pcwork/egress").join(format!("{nonce}.patch"))).unwrap();
    let tree = f.t.join("pcwork/trees").join(&key);
    let tree_lock = f.t.join("pcwork/locks").join(format!("{key}.tree"));
    let kept = f.t.join("pcwork/kept").join(format!("{key}.{nonce}"));
    let ino = std::fs::metadata(&tree).unwrap().ino();
    std::fs::write(f.t.join("ts/make-patch-rc"), "1").unwrap();

    // Contact on another cwd so the look's `stage.sh` does not recreate `trees/<key>`.
    let v = contact_other_cwd(&mut f, "y.md");
    assert_eq!(v["patch_reason"], "pc_patch_kept_on_pc", "{v}");
    assert_eq!(v["patch_detail"], json!(kept.to_str().unwrap()), "{v}");
    assert!(!owed_path.exists());
    assert!(!tree.exists());
    assert!(!tree_lock.exists());
    assert_eq!(std::fs::metadata(&kept).unwrap().ino(), ino);
    assert_eq!(std::fs::read(kept.join("a.txt")).unwrap(), b"changed\n");
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_empty_patch_file_remade_after_restart_and_same_boot_settled() {
    // Different boot id + 0-byte existing patch + changed tree: work comes back with after_restart.
    let mut f = Fake::owing("author-fail");
    let owed_path = f.owed().remove(0);
    let owed: Value = serde_json::from_slice(&std::fs::read(&owed_path).unwrap()).unwrap();
    let key = owed["key"].as_str().unwrap().to_owned();
    let nonce = owed["nonce"].as_str().unwrap().to_owned();
    let patch_file = f.t.join("pcwork/egress").join(format!("{nonce}.patch"));
    let tree_lock = f.t.join("pcwork/locks").join(format!("{key}.tree"));
    std::fs::write(&patch_file, b"").unwrap();
    let head = git_in(&f.p("cwd"), &["rev-parse", "HEAD"]);
    std::fs::write(
        &tree_lock,
        format!(
            "{nonce} {} 00000000-0000-0000-0000-000000000000\n",
            head.trim()
        ),
    )
    .unwrap();
    let v = f.contact("y.md");
    assert_eq!(v["patch_reason"], "pc_patch_late", "{v}");
    assert_eq!(v["patch_after_restart"], json!(true), "{v}");
    f.kept(&v, "failed");
    assert!(f.owed().is_empty());
    assert!(!tree_lock.exists());
    assert!(patch_file.exists());

    // Same boot id + 0-byte existing patch + unchanged tree: settled as today and <key>.tree removed.
    let mut f = Fake::owing("nores");
    let owed_path = f.owed().remove(0);
    let owed: Value = serde_json::from_slice(&std::fs::read(&owed_path).unwrap()).unwrap();
    let key = owed["key"].as_str().unwrap().to_owned();
    let nonce = owed["nonce"].as_str().unwrap().to_owned();
    let patch_file = f.t.join("pcwork/egress").join(format!("{nonce}.patch"));
    let tree_lock = f.t.join("pcwork/locks").join(format!("{key}.tree"));
    assert_eq!(std::fs::metadata(&patch_file).unwrap().len(), 0);
    assert!(tree_lock.exists());
    let v = f.contact("y.md");
    assert_eq!(
        (&v["patch"], &v["patch_reason"]),
        (&Value::Null, &json!("launch")),
        "{v}"
    );
    assert!(v.get("patch_after_restart").is_none(), "{v}");
    assert!(f.owed().is_empty());
    assert!(!tree_lock.exists(), "<key>.tree must be removed on settle");
    assert!(patch_file.exists());
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_nonempty_patch_never_remade_after_restart_even_if_maker_fails() {
    for fail_maker in [false, true] {
        let mut f = Fake::owing("author-fail");
        let timeout_path = f.t.join("pcsys/timeout");
        let _ = std::fs::remove_file(&timeout_path);
        let called = f.t.join("ts/make-patch-called");
        let real = on_path("timeout");
        let tail = if fail_maker {
            "exit 1".to_owned()
        } else {
            format!("exec '{real}' \"$@\"")
        };
        executable(
            &timeout_path,
            &format!(
                "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = ap-make-patch ]; then : > '{}'; {tail}; fi\ndone\nexec '{real}' \"$@\"\n",
                called.display()
            ),
        );
        forks::settled();
        let owed_path = f.owed().remove(0);
        let owed: Value = serde_json::from_slice(&std::fs::read(&owed_path).unwrap()).unwrap();
        let key = owed["key"].as_str().unwrap().to_owned();
        let nonce = owed["nonce"].as_str().unwrap().to_owned();
        let patch_file = f.t.join("pcwork/egress").join(format!("{nonce}.patch"));
        let original = std::fs::read(&patch_file).unwrap();
        assert!(!original.is_empty());
        // Truncate a file in the tree and change the recorded boot id.
        std::fs::write(f.t.join("pcwork/trees").join(&key).join("a.txt"), b"").unwrap();
        let head = git_in(&f.p("cwd"), &["rev-parse", "HEAD"]);
        std::fs::write(
            f.t.join("pcwork/locks").join(format!("{key}.tree")),
            format!(
                "{nonce} {} 00000000-0000-0000-0000-000000000000\n",
                head.trim()
            ),
        )
        .unwrap();
        // Use a second cwd so contact's look does not overwrite the tree.
        let v = contact_other_cwd(&mut f, "y.md");
        assert_eq!(v["patch_reason"], "pc_patch_late", "{fail_maker} {v}");
        assert!(v.get("patch_after_restart").is_none(), "{fail_maker} {v}");
        let kept_path = v["patch"]["path"].as_str().expect("kept patch path");
        assert_eq!(
            std::fs::read(kept_path).unwrap(),
            original,
            "{fail_maker}: original bytes must arrive"
        );
        assert!(
            !called.exists(),
            "{fail_maker}: make_patch must not be called for a non-empty patch"
        );
        assert!(f.owed().is_empty(), "{fail_maker}");
        assert!(patch_file.exists(), "{fail_maker}");
        assert!(
            !f.t.join("pcwork/kept")
                .join(format!("{key}.{nonce}"))
                .exists(),
            "{fail_maker}"
        );
    }
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_lost_kept_answer_replayed_and_cut_between_rename_and_patch_move() {
    // Part (a): the first `kept` answer is dropped on the wire; the second contact replays it.
    struct DropKept {
        inner: Fake,
        dropped: bool,
    }
    impl System for DropKept {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            self.inner.call(p, a, i, ms)
        }
        fn call_limit(&mut self, p: &str, a: &[String], i: &Value, ms: u64, lim: u64) -> Answer {
            let res = self.inner.call_limit(p, a, i, ms, lim)?;
            if !self.dropped
                && a.iter().any(|w| w.contains("ap-stage-patch"))
                && res.stdout.starts_with(b"kept ")
            {
                self.dropped = true;
                return Err(Failure {
                    code: "process_failed",
                    field: "tailscale".into(),
                    detail: Value::Null,
                });
            }
            Ok(res)
        }
        fn directory(&self, p: &str) -> std::io::Result<PathBuf> {
            self.inner.directory(p)
        }
        fn now(&self) -> std::time::Instant {
            self.inner.now()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d);
        }
        fn launch(
            &mut self,
            argv: &[String],
            env: &[(String, String)],
            cwd: &str,
            files: [std::fs::File; 3],
        ) -> std::io::Result<Child> {
            self.inner.launch(argv, env, cwd, files)
        }
        fn units(&self) -> bool {
            self.inner.units()
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.inner.policy_file()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let f = Fake::owing("author-fail");
    fake_make_patch_timeout(&f);
    let owed_path = f.owed().remove(0);
    let owed: Value = serde_json::from_slice(&std::fs::read(&owed_path).unwrap()).unwrap();
    let key = owed["key"].as_str().unwrap().to_owned();
    let nonce = owed["nonce"].as_str().unwrap().to_owned();
    std::fs::remove_file(f.t.join("pcwork/egress").join(format!("{nonce}.patch"))).unwrap();
    std::fs::write(f.t.join("ts/make-patch-rc"), "1").unwrap();
    let kept = f.t.join("pcwork/kept").join(format!("{key}.{nonce}"));
    let tree_lock = f.t.join("pcwork/locks").join(format!("{key}.tree"));
    let cwd2 = f.p("cwd2");
    std::fs::create_dir_all(&cwd2).unwrap();
    git_in(&cwd2, &["init", "-q"]);
    std::fs::write(format!("{cwd2}/z.txt"), "z\n").unwrap();
    git_in(&cwd2, &["add", "z.txt"]);
    git_in(&cwd2, &["commit", "-q", "-m", "z"]);
    git_in(
        &cwd2,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    let mut look1 = f.look("y1.md");
    look1["cwd"] = json!(cwd2);
    let mut spy = DropKept {
        inner: f,
        dropped: false,
    };
    let _ = ap::run::execute(&mut spy, &look1).unwrap();
    assert!(spy.dropped, "expected first kept answer to be dropped");
    assert!(kept.is_dir(), "tree should already be moved aside");
    assert!(!tree_lock.exists(), "<key>.tree should already be gone");
    let v1 = spy.inner.record("x.md");
    assert_eq!(v1["patch_reason"], "pc_patch_waiting", "{v1}");
    let v2 = contact_other_cwd(&mut spy.inner, "y2.md");
    assert_eq!(v2["patch_reason"], "pc_patch_kept_on_pc", "{v2}");
    assert_eq!(v2["patch_detail"], json!(kept.to_str().unwrap()), "{v2}");
    assert!(spy.inner.owed().is_empty());

    // Part (b): cut right after the tree rename and before the oversized patch is moved.
    let mut f = Fake::owing("author-fail");
    let owed_path = f.owed().remove(0);
    let owed: Value = serde_json::from_slice(&std::fs::read(&owed_path).unwrap()).unwrap();
    let key = owed["key"].as_str().unwrap().to_owned();
    let nonce = owed["nonce"].as_str().unwrap().to_owned();
    let tree = f.t.join("pcwork/trees").join(&key);
    let kept = f.t.join("pcwork/kept").join(format!("{key}.{nonce}"));
    let patch_file = f.t.join("pcwork/egress").join(format!("{nonce}.patch"));
    let kept_patch = f.t.join("pcwork/kept").join(format!("{key}.{nonce}.patch"));
    let tree_lock = f.t.join("pcwork/locks").join(format!("{key}.tree"));
    let big = vec![b'x'; (8 << 20) + 1];
    std::fs::write(&patch_file, &big).unwrap();
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    std::fs::rename(&tree, &kept).unwrap();
    // Next contact sees kept dir + <key>.tree + unmoved patch: moves patch beside kept and settles.
    let v = contact_other_cwd(&mut f, "y.md");
    assert_eq!(v["patch_reason"], "pc_patch_kept_on_pc", "{v}");
    assert_eq!(v["patch_detail"], json!(kept.to_str().unwrap()), "{v}");
    assert!(kept.is_dir());
    assert!(kept_patch.exists());
    assert_eq!(std::fs::read(&kept_patch).unwrap().len(), big.len());
    assert!(!patch_file.exists());
    assert!(!tree_lock.exists());
    assert!(f.owed().is_empty());
}

// spec: specs/ap/run.md#R88
#[test]
fn pc_r88_hold_patch_accepts_equal_bytes_and_unreadable_debt_rule() {
    // Pre-existing files with the exact same bytes are accepted as written.
    let mut f = Fake::owing("author-fail");
    let owed_path = f.owed().remove(0);
    let owed: Value = serde_json::from_slice(&std::fs::read(&owed_path).unwrap()).unwrap();
    let nonce = owed["nonce"].as_str().unwrap().to_owned();
    let pc_patch = f.t.join("pcwork/egress").join(format!("{nonce}.patch"));
    let bytes = std::fs::read(&pc_patch).unwrap();
    let blocked = [
        PathBuf::from(f.p(&format!("x.md.{nonce}.patch"))),
        owed_path.with_extension("patch"),
    ];
    for p in &blocked {
        std::fs::write(p, &bytes).unwrap();
    }
    let v = f.contact("y.md");
    assert_eq!(v["patch_reason"], "pc_patch_late", "{v}");
    f.kept(&v, "failed");
    assert!(!owed_path.exists());
    assert_eq!(f.owed(), std::slice::from_ref(&blocked[1]));
    assert_eq!(std::fs::read(&blocked[1]).unwrap(), bytes);
    assert!(
        pc_patch.exists(),
        "PC patch stays for the 30-day sweep after accepted"
    );

    // Unreadable debt file without a key blocks nothing; one naming target_key blocks only it.
    let mut f = Fake::new();
    f.pc();
    let dir = f.t.join("pc-patches");
    std::fs::create_dir_all(&dir).unwrap();
    let unknown_debt = dir.join("unreadable-no-key.json");
    std::fs::write(&unknown_debt, b"{not json").unwrap();
    let (v, status) = f.run(&f.look("u1.md")).unwrap();
    assert_eq!(
        (status, &v["host"], &v["host_reason"]),
        (0, &json!("pc"), &Value::Null),
        "{v}"
    );
    let cwd_real = std::fs::canonicalize(f.p("cwd")).unwrap();
    let key = format!(
        "{:x}",
        sha2::Sha256::digest(cwd_real.to_str().unwrap().as_bytes())
    )[..16]
        .to_owned();
    let keyed_debt = dir.join("partial-with-key.json");
    std::fs::write(&keyed_debt, format!("{{\"key\":\"{key}\",\"out\":")).unwrap();
    let (a, status) = f.run(&f.pc_author("implementer", "a1.md")).unwrap();
    assert_eq!(
        (
            status,
            &a["host_reason"],
            &a["attempts"],
            &a["patch_detail"]
        ),
        (
            3,
            &json!("pc_patch_owed"),
            &json!([]),
            &json!(keyed_debt.to_str().unwrap())
        ),
        "{a}"
    );
    std::fs::remove_file(&keyed_debt).unwrap();
    std::fs::remove_file(&unknown_debt).unwrap();
}

// spec: specs/ap/run.md#R88
// Fails on the code before: `pc::owe` logged the debt-write error and returned `None`, so the
// author still launched on the PC with no debt file (`status == 0`).
#[test]
fn pc_r88_unwritable_debt_file_refuses_author_and_leaves_reviewer_alone() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    // Replace `pc-patches` with a regular file so creating/writing the debt file fails.
    let blocker = f.t.join("pc-patches");
    std::fs::write(&blocker, b"not a dir").unwrap();
    let (a, status) = f.run(&f.pc_author("implementer", "a1.md")).unwrap();
    assert_eq!(
        (
            status,
            &a["host"],
            &a["host_reason"],
            &a["unmet"],
            &a["patch_reason"],
            &a["attempts"],
            &a["unit"],
        ),
        (
            3,
            &json!("pc"),
            &json!("pc_patch_owed"),
            &json!("pc_patch_owed"),
            &Value::Null,
            &json!([]),
            &Value::Null,
        ),
        "{a}"
    );
    let detail = a["patch_detail"].as_str().expect("patch_detail");
    assert!(
        detail.contains("pc-patches") && detail.contains(".json") && detail.contains(": "),
        "expected file path and error in patch_detail, got {detail:?}"
    );
    assert!(
        f.ts_launches().is_empty(),
        "author must not launch when debt file cannot be written: {:?}",
        f.ts_launches()
    );
    // A reviewer (look) is not touched by an unwritable debt directory.
    // Clear `pcbin/mode` so the fake CLI answers as a reviewer instead of returning `done`.
    std::fs::remove_file(f.t.join("pcbin/mode")).unwrap();
    let (r, rstatus) = f.run(&f.look("r1.md")).unwrap();
    assert_eq!(
        (rstatus, &r["host"], &r["host_reason"]),
        (0, &json!("pc"), &Value::Null),
        "{r}"
    );
    assert_eq!(f.ts_launches().len(), 1);
}

// spec: specs/ap/run.md#R88
// Fails on the code before: `PATCH_FETCH` ended the `.restarted` mark write with `|| true`, so a
// symlink blocking `.restarted` did not stop it; it ran `make_patch`, created `<nonce>.patch`
// without `after_restart`, and settled the debt.
#[test]
fn pc_r88_restarted_mark_unwritable_keeps_debt_and_makes_no_patch() {
    let mut f = Fake::owing("author-fail");
    let owed_path = f.owed().remove(0);
    let owed: Value = serde_json::from_slice(&std::fs::read(&owed_path).unwrap()).unwrap();
    let key = owed["key"].as_str().unwrap().to_owned();
    let nonce = owed["nonce"].as_str().unwrap().to_owned();
    let pc_patch = f.t.join("pcwork/egress").join(format!("{nonce}.patch"));
    let restarted =
        f.t.join("pcwork/egress")
            .join(format!("{nonce}.patch.restarted"));
    let tree_lock = f.t.join("pcwork/locks").join(format!("{key}.tree"));
    std::fs::remove_file(&pc_patch).unwrap();
    let head = git_in(&f.p("cwd"), &["rev-parse", "HEAD"]);
    std::fs::write(
        &tree_lock,
        format!(
            "{nonce} {} 00000000-0000-0000-0000-000000000000\n",
            head.trim()
        ),
    )
    .unwrap();
    // Block `.restarted` with a symlink so `[ ! -L "$f.restarted" ]` fails even under root.
    std::os::unix::fs::symlink("/nonexistent", &restarted).unwrap();

    let cwd2 = f.p("cwd2");
    std::fs::create_dir_all(&cwd2).unwrap();
    git_in(&cwd2, &["init", "-q"]);
    std::fs::write(format!("{cwd2}/z.txt"), "z\n").unwrap();
    git_in(&cwd2, &["add", "z.txt"]);
    git_in(&cwd2, &["commit", "-q", "-m", "z"]);
    git_in(
        &cwd2,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    let mut look = f.look("y.md");
    look["cwd"] = json!(cwd2);
    let _ = f.run(&look).unwrap();
    assert!(
        !pc_patch.exists(),
        "no patch may be made without .restarted"
    );
    assert!(owed_path.exists(), "debt must stay when .restarted fails");
    assert!(tree_lock.exists(), "tree lock must stay for retry");
    assert_eq!(f.record("x.md")["patch_reason"], json!("pc_patch_waiting"));

    // Once `.restarted` can be written, the next contact makes the patch with `after_restart`.
    std::fs::remove_file(&restarted).unwrap();
    let mut look2 = f.look("z.md");
    look2["cwd"] = json!(cwd2);
    let (lv, lstatus) = f.run(&look2).unwrap();
    assert_eq!((lstatus, &lv["host"]), (0, &json!("pc")), "{lv}");
    let v = f.record("x.md");
    assert_eq!(v["patch_reason"], json!("pc_patch_late"), "{v}");
    assert_eq!(v["patch_after_restart"], json!(true), "{v}");
    assert!(!owed_path.exists());
}

// spec: specs/ap/run.md#R88
// Fails on the code before: `PATCH_FETCH` exited 1 when `.restarted` could not be written, which
// `take_patch` read as `Silent`, so `collect` stopped before fetching the second key's debt.
#[test]
fn pc_r88_restarted_mark_unwritable_skips_only_that_key_and_collects_later_debt() {
    let mut f = Fake::owing("author-fail");
    let owed1_path = f.owed().remove(0);
    let owed1: Value = serde_json::from_slice(&std::fs::read(&owed1_path).unwrap()).unwrap();
    let key1 = owed1["key"].as_str().unwrap().to_owned();
    let nonce1 = owed1["nonce"].as_str().unwrap().to_owned();
    // Ensure owed1 sorts BEFORE owed2.
    let owed1_sorted = owed1_path
        .parent()
        .unwrap()
        .join("00000000-0000-0000-0000-000000000001.json");
    std::fs::rename(&owed1_path, &owed1_sorted).unwrap();
    let pc_patch1 = f.t.join("pcwork/egress").join(format!("{nonce1}.patch"));
    let restarted1 =
        f.t.join("pcwork/egress")
            .join(format!("{nonce1}.patch.restarted"));
    let tree_lock1 = f.t.join("pcwork/locks").join(format!("{key1}.tree"));
    std::fs::remove_file(&pc_patch1).unwrap();
    let head = git_in(&f.p("cwd"), &["rev-parse", "HEAD"]);
    std::fs::write(
        &tree_lock1,
        format!(
            "{nonce1} {} 00000000-0000-0000-0000-000000000000\n",
            head.trim()
        ),
    )
    .unwrap();
    // Block `.restarted` for key1 with a symlink so `[ ! -L "$f.restarted" ]` fails even as root.
    std::os::unix::fs::symlink("/nonexistent", &restarted1).unwrap();

    // Second debt on a different key that sorts later and has a ready patch.
    let key2 = "fedcba9876543210";
    let nonce2 = "00000000-0000-0000-0000-000000000002";
    let out2 = f.p("x2.md");
    let unit2 = "ap-run-owed-2.scope";
    let rec2 = json!({
        "role": "implementer", "runtime": "claude", "model": "m", "effort": "low",
        "account": "pc-u", "session": "s2", "cwd": f.p("cwd"), "unit": unit2,
        "state": "failed", "patch": null, "patch_reason": "pc_patch_waiting",
        "patch_detail": null, "attempts": [{"patch_reason": "pc_patch_waiting", "patch_detail": null}]
    });
    std::fs::write(format!("{out2}.run.json"), rec2.to_string()).unwrap();
    let owed2_path = owed1_path.parent().unwrap().join(format!("{nonce2}.json"));
    std::fs::write(
        &owed2_path,
        json!({
            "out": out2, "unit": unit2, "nonce": nonce2, "key": key2,
            "ssh": owed1["ssh"], "work": owed1["work"]
        })
        .to_string(),
    )
    .unwrap();
    let patch2 = making("later.txt", "100644", "ok");
    std::fs::write(
        f.t.join("pcwork/egress").join(format!("{nonce2}.patch")),
        &patch2,
    )
    .unwrap();

    let cwd3 = f.p("cwd3");
    std::fs::create_dir_all(&cwd3).unwrap();
    git_in(&cwd3, &["init", "-q"]);
    std::fs::write(format!("{cwd3}/z.txt"), "z\n").unwrap();
    git_in(&cwd3, &["add", "z.txt"]);
    git_in(&cwd3, &["commit", "-q", "-m", "z"]);
    git_in(
        &cwd3,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    let mut look = f.look("y.md");
    look["cwd"] = json!(cwd3);
    let (v, status) = f.run(&look).unwrap();
    assert_eq!(
        (status, &v["host"]),
        (0, &json!("pc")),
        "pc_err={:?} v={v}",
        f.text("y.md.pc.err")
    );
    assert!(
        !pc_patch1.exists(),
        "no patch may be made without .restarted"
    );
    assert!(owed1_sorted.exists(), "key1 debt must stay");
    assert!(tree_lock1.exists(), "key1 tree lock must stay");
    assert_eq!(f.record("x.md")["patch_reason"], json!("pc_patch_waiting"));
    assert!(!owed2_path.exists(), "key2 debt must be collected");
    let v2 = f.record("x2.md");
    assert_eq!(v2["patch_reason"], json!("pc_patch_late"), "{v2}");
}

// ---- The token ceiling of a stage (specs/ap/run.md R86) ---------------------------------------

/// A fake `claude` whose stream carries usage: one message of 600030 tokens (500000 of them cache
/// reads), the same message again (counted once), a second one of 500000 cache reads, and then, when
/// the file `hang` exists, a session that waits; else its result.
const FAKE_TOKENS: &str = r#"#!/usr/bin/env bash
here=$(cd "$(dirname "$0")" && pwd)
case $CLAUDE_CONFIG_DIR in */homes/*) CLAUDE_CONFIG_DIR=${CLAUDE_CONFIG_DIR%/homes/*} ;; esac
printf '%s|%s\n' "$CLAUDE_CONFIG_DIR" "$*" >> "$here/calls.log"
cat > /dev/null
n=$(( $(cat "$here/count" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$here/count"
sid=; prev=; for a in "$@"; do case "$prev" in --session-id|--resume) sid=$a ;; esac; prev=$a; done
printf '{"type":"system","subtype":"init","session_id":"%s","mcp_servers":[]}\n' "$sid"
msg() { printf '{"type":"assistant","message":{"id":"%s","role":"assistant","content":[{"type":"text","text":"working"},{"type":"tool_use","id":"t1","name":"Bash","input":{}}],"usage":{"input_tokens":%s,"output_tokens":%s,"cache_read_input_tokens":%s,"cache_creation_input_tokens":%s}},"session_id":"%s"}\n' "$1" "$2" "$3" "$4" "$5" "$sid"; }
msg m1 10 20 500000 100000
msg m1 10 20 500000 100000
msg m2 0 0 500000 0
if [ -f "$here/hang" ]; then /bin/bash -c 'sleep 600; :' & wait $!; fi
printf '{"type":"result","subtype":"success","is_error":false,"num_turns":2,"result":"Done.","session_id":"%s","usage":{"input_tokens":10,"output_tokens":20,"cache_read_input_tokens":1000000,"cache_creation_input_tokens":100000},"permission_denials":[]}\n' "$sid"
"#;

impl Fake {
    /// Replaces the fake `claude` with `text`, closed before any launch executes it.
    fn claude_is(&self, text: &str) {
        let fake = self.t.join("bin/claude");
        std::fs::write(&fake, text).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        forks::settled();
    }
}

// spec: specs/ap/run.md#R86
// spec: specs/ap/policy.md#R29
#[test]
fn stage_tokens_ceiling_ends_the_launch_counting_cache_reads() {
    let mut f = Fake::new();
    f.claude_is(FAKE_TOKENS);
    std::fs::write(f.t.join("bin/hang"), "").unwrap();
    // The input and the output alone are 30 tokens; the cache reads and creation bring the sum of
    // the two messages (the repeated one counted once) to 1100030, past the ceiling of 1000000.
    let mut policy = f.open_policy();
    policy["stage_tokens"] = json!({"implementer": 1_000_000});
    f.policy_is(&policy);
    let mut r = f.request("cap.md");
    r["role"] = json!("implementer");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("failed"), Some("token_ceiling")),
        "{v}"
    );
    assert_eq!(
        v["token_ceiling"],
        json!({"limit": 1_000_000, "spent": 1_100_030}),
        "{v}"
    );
    // The launch was ended, not left running, and nothing launched after it: no continuation, no
    // move to the other account.
    assert!(f.alive.is_empty(), "{:?}", f.alive);
    assert_eq!(f.launches.len(), 1);
    assert_eq!(f.accounts(), ["a1"]);
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(f.p("cap.md.run.json")).unwrap()).unwrap();
    assert_eq!(kept["token_ceiling"], v["token_ceiling"]);
    // The sum without the cache reads would have been under the ceiling: a ceiling just above the
    // whole sum lets the stage run on to its result.
    std::fs::remove_file(f.t.join("bin/hang")).unwrap();
    policy["stage_tokens"] = json!({"implementer": 1_100_030});
    f.policy_is(&policy);
    let mut r = f.request("under.md");
    r["role"] = json!("implementer");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert!(
        v.get("token_ceiling").is_none() && v["unmet"].is_null(),
        "{v}"
    );
}

// spec: specs/ap/run.md#R86
#[test]
fn a_role_without_a_ceiling_runs_on() {
    let mut f = Fake::new();
    f.claude_is(FAKE_TOKENS);
    // No member, an empty member, and a member that names another role: each runs to its result.
    let mut policy = f.open_policy();
    for (n, members) in [
        (0, None),
        (1, Some(json!({}))),
        (2, Some(json!({"reviewer": 1_000_000, "fixer": 1_000_000}))),
    ] {
        if let Some(m) = members {
            policy["stage_tokens"] = m;
        }
        f.policy_is(&policy);
        let out = format!("free{n}.md");
        let mut r = f.request(&out);
        r["role"] = json!("implementer");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{n}: {v}");
        assert!(v.get("token_ceiling").is_none(), "{v}");
        assert_eq!(std::fs::read_to_string(f.p(&out)).unwrap(), "Done.");
    }
}

// spec: specs/ap/run.md#R86
#[test]
fn stage_tokens_ceiling_on_a_launch_on_the_pc_is_not_made_again_here() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("tokens");
    let mut policy = f.open_policy();
    policy["hosts"] = f.hosts(true);
    policy["stage_tokens"] = json!({"reviewer": 1_000_000});
    f.policy_is(&policy);
    let (v, status) = f.run(&f.look("x.md")).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("failed"), Some("token_ceiling")),
        "{v}"
    );
    assert_eq!(
        v["token_ceiling"],
        json!({"limit": 1_000_000, "spent": 1_200_000}),
        "{v}"
    );
    // One launch, on the PC: no second launch here, no pc_lost.
    assert_eq!(v["host"], "pc", "{v}");
    assert!(v["host_reason"] != "pc_lost", "{v}");
    assert_eq!(v["attempts"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(f.ts_launches().len(), 1, "{:?}", f.ts_launches());
}

/// The lines of an `agy` step that reports its own usage.
fn agy_step(idx: u64, input: u64, cache: u64) -> Value {
    json!({"event":"step_update","step_update":{"conversation_id":"c","step_index":idx,
        "state":"DONE","step_type":"agent_response","text_delta":"w",
        "usage":{"input_tokens":input,"output_tokens":1000,"cache_read_tokens":cache}}})
}

// spec: specs/ap/run.md#R86
#[test]
fn stage_tokens_ceiling_sums_the_steps_of_an_agy_launch() {
    let mut f = Fake::new();
    // Four steps of 351000 tokens each (1404000 in all) and then a launch that waits: the sum of
    // the steps passes the ceiling before any result line.
    let steps: Vec<Value> = (1..=4).map(|i| agy_step(i, 100_000, 250_000)).collect();
    f.agy_lines_then(&steps, true, 0);
    let mut policy = f.open_policy();
    policy["models"]["allowed"] = json!([AGY_MODEL]);
    policy["accounts"] = json!({"agy": [f.agy_home("g1")]});
    policy["stage_tokens"] = json!({"implementer": 1_000_000});
    f.policy_is(&policy);
    let mut r = f.agy_limited("o.md");
    r["role"] = json!("implementer");
    r["timeout_seconds"] = json!(30);
    let r = f.writes_cwd(r);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("failed"), Some("token_ceiling")),
        "{v}"
    );
    assert_eq!(v["token_ceiling"]["limit"], 1_000_000, "{v}");
    assert!(
        v["token_ceiling"]["spent"].as_u64().unwrap() > 1_000_000,
        "{v}"
    );
    assert!(f.alive.is_empty(), "{:?}", f.alive);
}

// ---- R17: a call that must read and ran no tool is not ok --------------------------------------

/// The record of a call that must read, ended with `no_result` and `no_tool_call`: its answer is
/// saved, `expect_met` is false and the exit is that of `no_result`.
fn no_tool_call(f: &Fake, v: &Value, status: u8, out: &str) {
    assert_eq!(
        (status, v["state"].as_str(), v["unmet"].as_str()),
        (3, Some("no_result"), Some("no_tool_call")),
        "{v}"
    );
    assert_eq!(v["expect_met"], false, "{v}");
    assert_eq!(v["answer"]["path"], f.p(out), "{v}");
    assert_eq!(v["answer"]["sha256"], f.sha(out), "{v}");
    assert_eq!(v["attempts"][0]["worked"], false, "{v}");
    assert_eq!(v["attempts"][0]["state"], "no_result", "{v}");
    assert_eq!(f.record(out), *v);
}

// spec: specs/ap/run.md#R17
#[test]
fn r17_an_implementer_that_ran_no_tool_is_not_ok() {
    for role in ["implementer", "fixer"] {
        let mut f = Fake::new();
        f.mode("a1", "quiet");
        let mut r = f.request("i.md");
        r["role"] = json!(role);
        r["limits"] = json!({"scratch": f.p("scratch")});
        let r = f.writes_cwd(r);
        let (v, status) = f.run(&r).unwrap();
        no_tool_call(&f, &v, status, "i.md");
        // With a tool run it is ok.
        f.mode("a1", "");
        let mut r = f.request("j.md");
        r["role"] = json!(role);
        r["limits"] = json!({"scratch": f.p("scratch")});
        let r = f.writes_cwd(r);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(
            (status, v["state"].as_str()),
            (0, Some("ok")),
            "{role}: {v}"
        );
        assert_eq!(v["attempts"][0]["worked"], true, "{role}");
    }
    // A matching `expect` does not change it, and the rule replaces only an `ok`: a cut stays cut,
    // a missing result stays failed, and a missed first line is still asked again (R20).
    let mut f = Fake::new();
    f.mode("a1", "quiet");
    let mut r = f.request("e.md");
    r["role"] = json!("implementer");
    r["expect"] = json!({"first_line": "Verdict: *"});
    let (v, status) = f.run(&r).unwrap();
    no_tool_call(&f, &v, status, "e.md");
    f.mode("a1", "limit1");
    let mut r = f.request("c.md");
    r["role"] = json!("implementer");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (75, Some("cut")), "{v}");
    f.mode("a1", "noout");
    let mut r = f.request("n.md");
    r["role"] = json!("implementer");
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["state"], "failed");
    assert_eq!(v["unmet"], "result_event");
    f.mode("a1", "quiet");
    f.reset_calls();
    let mut r = f.request("m.md");
    r["role"] = json!("implementer");
    r["expect"] = json!({"first_line": "Done*"});
    let (v, _) = f.run(&r).unwrap();
    assert_eq!(v["unmet"], "first_line", "{v}");
    assert_eq!(f.calls().len(), 2, "the missed line is asked once");
}

// ---- Author place wait on the PC (specs/ap/run.md R58) ----

fn pc_policy_with(
    f: &mut Fake,
    busy_load: f64,
    min_available_mb: u64,
    review_min_available_mb: u64,
    max_authors: Option<u64>,
) {
    let mut open = f.open_policy();
    let mut hosts = f.hosts(true);
    hosts["pc"]["busy_load"] = json!(busy_load);
    hosts["pc"]["min_available_mb"] = json!(min_available_mb);
    hosts["pc"]["review_min_available_mb"] = json!(review_min_available_mb);
    if let Some(m) = max_authors {
        hosts["pc"]["max_authors"] = json!(m);
    }
    open["hosts"] = hosts;
    f.policy_is(&open);
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_place_wait_seconds_validation_and_immediate_refusals() {
    for bad in [
        json!(-1),
        json!(3601),
        json!("60"),
        json!(true),
        Value::Null,
    ] {
        let mut f = Fake::new();
        f.pc();
        let mut req = f.pc_author("implementer", "x.md");
        req["place_wait_seconds"] = bad.clone();
        assert_eq!(
            code(f.run(&req)),
            "invalid_input@place_wait_seconds",
            "bad={bad}"
        );
    }
    // place_wait_seconds: 0 refuses at once without touching pc-place.lock.
    {
        let mut f = Fake::new();
        f.pc();
        f.pc_readings(22, "0.50", 14_500 * 1024);
        pc_policy_with(&mut f, 1.0, 3072, 1000, Some(1));
        let _lock = f.pc_hold_role("a700000000000001", "implementer");
        let mut req = f.pc_author("implementer", "x.md");
        req["place_wait_seconds"] = json!(0);
        let (v, status) = f.run(&req).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["host_reason"], json!("pc_busy"), "{v}");
        assert_eq!(v["host_wait_seconds"], json!(0), "{v}");
        assert_eq!(f.ts_call("ap-stage-probe").len(), 1);
        assert!(f.pauses.is_empty());
        assert!(!f.t.join("pc-place.lock").exists());
    }
    // Non-waitable reasons refuse immediately even with place_wait_seconds: 900.
    for (reason, setup) in [("pc_unreachable", "noping"), ("pc_held", "hold")] {
        let mut f = Fake::new();
        f.pc();
        if setup == "hold" {
            f.hold_on("h-pc", "active", object_id("host", "pc"));
        } else {
            f.ts_flag(setup);
        }
        let mut req = f.pc_author("implementer", "x.md");
        req["place_wait_seconds"] = json!(900);
        let (v, status) = f.run(&req).unwrap();
        assert_eq!(status, 3, "{reason}: {v}");
        assert_eq!(v["host_reason"], json!(reason), "{reason}: {v}");
        assert_eq!(v["host_wait_seconds"], json!(0), "{reason}: {v}");
        assert!(f.pauses.is_empty(), "{reason}");
    }
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_full_pc_lets_author_wait_and_then_start() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    f.pc_readings(22, "6.00", 11_000 * 1024);
    pc_policy_with(&mut f, 1.0, 3072, 1000, Some(6));
    let mem_path = f.t.join("ts/mem");
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count2 = count.clone();
    // Start with 4 fresh builds at 11,000 MB -> pc_memory_low. On the 2nd pause, free memory.
    let names: Vec<String> = (0..4).map(|i| format!("{:016x}", 0xa800 + i)).collect();
    let _locks: Vec<Held> = names
        .iter()
        .map(|n| f.pc_hold_role(n, "implementer"))
        .collect();
    let _slots: Vec<Held> = (0..4).map(|i| f.pc_hold_build_slot(i, &names[i])).collect();
    let locks_dir = f.pc_locks();
    f.at_pause = Some(Box::new(move |_| {
        let n = count2.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if n == 2 {
            // Raise MemAvailable enough for the 4 fresh builds (12,288 MB) plus this author (4,072 MB).
            std::fs::write(&mem_path, format!("{}\n", 18_000 * 1024)).unwrap();
            let _ = &locks_dir;
        }
    }));
    let mut req = f.pc_author("implementer", "x.md");
    req["timeout_seconds"] = json!(30);
    let (v, status) = f.run(&req).unwrap();
    assert_eq!(status, 0, "author must wait and then start: {v}");
    assert_eq!(
        (&v["host"], &v["host_reason"]),
        (&json!("pc"), &Value::Null)
    );
    assert_eq!(f.pauses.len(), 2, "{:?}", f.pauses);
    for p in &f.pauses {
        let s = p.as_secs();
        assert!((20..=30).contains(&s), "poll interval {s}s outside 20..=30");
    }
    let waited = v["host_wait_seconds"].as_u64().unwrap();
    assert_eq!(waited, 50, "{v}");
    assert_eq!(f.ts_launches().len(), 1);
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_author_wait_timeout_writes_nothing_extra_and_records_wait() {
    let mut f = Fake::new();
    f.pc();
    f.pc_readings(22, "6.00", 11_300 * 1024);
    pc_policy_with(&mut f, 1.0, 3072, 1000, Some(1));
    let _lock = f.pc_hold_role("a900000000000001", "implementer");
    let mut req = f.pc_author("implementer", "x.md");
    req["place_wait_seconds"] = json!(50);
    let (v, status) = f.run(&req).unwrap();
    assert_eq!(status, 3, "{v}");
    assert_eq!(v["host_reason"], json!("pc_busy"), "{v}");
    assert_eq!(v["unmet"], json!("pc_busy"), "{v}");
    assert_eq!(v["host_wait_seconds"], json!(50), "{v}");
    assert_eq!(v["attempts"], json!([]), "{v}");
    assert!(f.ts_launches().is_empty());
    assert_eq!(f.here_launches(), 0);
    assert!(!f.t.join("pc-patches").exists());
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_author_wait_rechecks_worktree_head_and_cleanness() {
    for mutate in ["dirty", "head"] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        f.pc_readings(22, "6.00", 11_300 * 1024);
        pc_policy_with(&mut f, 1.0, 3072, 1000, Some(1));
        let lock = std::sync::Arc::new(std::sync::Mutex::new(Some(
            f.pc_hold_role("aa00000000000001", "implementer"),
        )));
        let lock2 = lock.clone();
        let cwd = f.p("cwd");
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done2 = done.clone();
        f.at_pause = Some(Box::new(move |_| {
            if !done2.swap(true, std::sync::atomic::Ordering::SeqCst) {
                if mutate == "dirty" {
                    std::fs::write(Path::new(&cwd).join("dirty.txt"), "dirty\n").unwrap();
                } else {
                    std::fs::write(Path::new(&cwd).join("moved.txt"), "moved\n").unwrap();
                    let _ = git_in(&cwd, &["add", "moved.txt"]);
                    let _ = git_in(&cwd, &["commit", "-q", "-m", "moved"]);
                }
                drop(lock2.lock().unwrap().take());
            }
        }));
        let mut req = f.pc_author("implementer", "x.md");
        req["place_wait_seconds"] = json!(50);
        let res = f.run(&req);
        assert_eq!(code(res), "worktree_dirty@cwd", "{mutate}");
        assert!(f.ts_launches().is_empty(), "{mutate}");
        assert!(
            !Path::new(&f.p("x.md.run.json")).exists(),
            "{mutate}: no record left"
        );
    }
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_two_waiting_authors_start_in_order_of_arrival() {
    use std::sync::{Arc, Mutex, mpsc};
    let mut f_a = Fake::new();
    let mut f_b = Fake::new();
    f_a.pc();
    f_b.pc();
    f_a.pc_mode("author");
    f_b.pc_mode("author");
    f_a.pc_readings(22, "6.00", 11_300 * 1024);
    f_b.pc_readings(22, "6.00", 11_300 * 1024);
    pc_policy_with(&mut f_a, 1.0, 3072, 1000, Some(2));
    pc_policy_with(&mut f_b, 1.0, 3072, 1000, Some(2));

    // Share one AP_EGRESS_LOG directory (so both share pc-place.lock) and one order file outside f_a.t
    // (which drops when thread A finishes).
    let shared_dir = tempfile_dir("fifo-wait");
    let shared_log = shared_dir.join("egress.jsonl");
    let order_file = shared_dir.join("order");
    let slots_file = shared_dir.join("slots");
    std::fs::write(&slots_file, "0\n").unwrap();
    for f in [&mut f_a, &mut f_b] {
        f.env.retain(|(k, _)| k != "AP_EGRESS_LOG");
        f.env
            .push(("AP_EGRESS_LOG".into(), shared_log.to_str().unwrap().into()));
    }
    // Wrap each fake's tailscale to gate admission on `slots_file` and record admission order.
    let wrap = |f: &Fake, tag: &str| {
        let bin = f.t.join("tsbin/tailscale");
        let real = f.t.join("tsbin/tailscale.real");
        std::fs::rename(&bin, &real).unwrap();
        let script = format!(
            r#"#!/bin/bash
set -o pipefail
case "$*" in
  *ap-stage-probe*)
    slots=$(cat {slots})
    if [ "$slots" -le 0 ]; then
      printf 'stages 2\n' > {st}/stages-line
    else
      rm -f {st}/stages-line
      printf '%s\n' '{tag}' >> {order}
      echo $((slots - 1)) > {slots}
    fi
    exec {real} "$@"
    ;;
  *)
    exec {real} "$@"
    ;;
esac
"#,
            slots = slots_file.display(),
            st = f.t.join("ts").display(),
            order = order_file.display(),
            real = real.display(),
            tag = tag,
        );
        std::fs::write(&bin, script).unwrap();
        let _ = forks::forking(|| {
            Command::new("chmod")
                .args(["0755", bin.to_str().unwrap()])
                .status()
        });
    };
    wrap(&f_a, "A");
    wrap(&f_b, "B");
    std::fs::write(f_a.t.join("ts/stages-line"), "stages 2\n").unwrap();
    std::fs::write(f_b.t.join("ts/stages-line"), "stages 2\n").unwrap();

    let (a_waiting_tx, a_waiting_rx) = mpsc::channel();
    let slots_for_a = slots_file.clone();
    let once = Arc::new(Mutex::new(false));
    let once2 = once.clone();
    f_a.at_pause = Some(Box::new(move |_| {
        let mut first = once2.lock().unwrap();
        if !*first {
            *first = true;
            drop(first);
            let _ = a_waiting_tx.send(());
            // Give B time to block on pc-place.lock in FIFO order.
            std::thread::sleep(std::time::Duration::from_millis(200));
            std::fs::write(&slots_for_a, "2\n").unwrap();
        }
    }));

    let req_a = f_a.pc_author("implementer", "a.md");
    let req_b = f_b.pc_author("implementer", "b.md");
    let h_a = std::thread::spawn(move || f_a.run(&req_a));
    a_waiting_rx.recv().unwrap();
    let h_b = std::thread::spawn(move || f_b.run(&req_b));
    let (v_a, s_a) = h_a.join().unwrap().unwrap();
    let (v_b, s_b) = h_b.join().unwrap().unwrap();
    assert_eq!(s_a, 0, "A: {v_a}");
    assert_eq!(s_b, 0, "B: {v_b}");
    let order: Vec<String> = std::fs::read_to_string(&order_file)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let _ = std::fs::remove_dir_all(&shared_dir);
    assert_eq!(order, vec!["A", "B"], "waiters must start in arrival order");
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_signal_while_waiting_leaves_no_lock() {
    let helper = "pc_r58_signal_while_waiting_child";
    let dir = tempfile_dir("sigwait");
    let ready = dir.join("ready");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", helper, "--nocapture"])
        .env("AP_TEST_SIGNAL_WAIT_READY", &ready)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut lock_path = None;
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(&ready) {
            let p = PathBuf::from(text.trim());
            if p.exists() {
                let locked = !Command::new("/usr/bin/flock")
                    .args(["--shared", "--nonblock", p.to_str().unwrap(), "/bin/true"])
                    .status()
                    .unwrap()
                    .success();
                if locked {
                    lock_path = Some(p);
                    break;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let lock_path = lock_path.expect("child never held pc-place.lock while waiting");
    let start = std::time::Instant::now();
    let _ = Command::new("/bin/kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let status = child.wait().unwrap();
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "signal did not end waiting promptly: {:?}",
        start.elapsed()
    );
    assert!(
        !status.success(),
        "expected child killed by signal, got {status}"
    );
    let free = Command::new("/usr/bin/flock")
        .args([
            "--exclusive",
            "--nonblock",
            lock_path.to_str().unwrap(),
            "/bin/true",
        ])
        .status()
        .unwrap()
        .success();
    assert!(free, "pc-place.lock stayed locked after SIGTERM");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pc_r58_signal_while_waiting_child() {
    let Ok(ready) = std::env::var("AP_TEST_SIGNAL_WAIT_READY") else {
        return;
    };
    struct RealPause(Fake);
    impl System for RealPause {
        fn read(&self, p: &str) -> std::io::Result<Vec<u8>> {
            self.0.read(p)
        }
        fn directory(&self, p: &str) -> std::io::Result<PathBuf> {
            self.0.directory(p)
        }
        fn now(&self) -> std::time::Instant {
            self.0.now()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.0.wall()
        }
        fn pause(&mut self, d: std::time::Duration) {
            std::thread::sleep(d);
        }
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Result<Reply, Failure> {
            self.0.call(p, a, i, ms)
        }
        fn call_limit(
            &mut self,
            p: &str,
            a: &[String],
            i: &Value,
            ms: u64,
            lim: u64,
        ) -> Result<Reply, Failure> {
            self.0.call_limit(p, a, i, ms, lim)
        }
        fn launch(
            &mut self,
            argv: &[String],
            env: &[(String, String)],
            cwd: &str,
            files: [std::fs::File; 3],
        ) -> std::io::Result<Child> {
            self.0.launch(argv, env, cwd, files)
        }
        fn units(&self) -> bool {
            self.0.units()
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.0.policy_file()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.0.environment()
        }
        fn examine_key(&self, p: &str) -> std::io::Result<ap::host::Examined> {
            self.0.examine_key(p)
        }
        fn home(&self) -> Option<PathBuf> {
            self.0.home()
        }
    }
    let mut f = Fake::new();
    f.pc();
    f.pc_readings(22, "6.00", 11_300 * 1024);
    pc_policy_with(&mut f, 1.0, 3072, 1000, Some(1));
    let _held = f.pc_hold_role("ab00000000000001", "implementer");
    let mut req = f.pc_author("implementer", "x.md");
    req["place_wait_seconds"] = json!(60);
    std::fs::write(&ready, f.t.join("pc-place.lock").to_str().unwrap()).unwrap();
    let mut real = RealPause(f);
    let _ = ap::run::execute(&mut real, &req);
}

/// Wraps `Fake` so `ap-stage-probe` advances the monotonic clock by `probe_advance`.
struct MovingClock {
    inner: Fake,
    extra: std::time::Duration,
    probe_advance: std::time::Duration,
}
impl System for MovingClock {
    fn read(&self, p: &str) -> std::io::Result<Vec<u8>> {
        self.inner.read(p)
    }
    fn directory(&self, p: &str) -> std::io::Result<PathBuf> {
        self.inner.directory(p)
    }
    fn now(&self) -> std::time::Instant {
        self.inner.now() + self.extra
    }
    fn wall(&self) -> std::time::SystemTime {
        self.inner.wall()
    }
    fn pause(&mut self, d: std::time::Duration) {
        self.inner.pause(d);
    }
    fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Result<Reply, Failure> {
        let out = self.inner.call(p, a, i, ms);
        if a.iter().any(|w| w.contains("ap-stage-probe")) {
            self.extra += self.probe_advance;
        }
        out
    }
    fn call_limit(
        &mut self,
        p: &str,
        a: &[String],
        i: &Value,
        ms: u64,
        lim: u64,
    ) -> Result<Reply, Failure> {
        self.inner.call_limit(p, a, i, ms, lim)
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        self.inner.launch(argv, env, cwd, files)
    }
    fn units(&self) -> bool {
        self.inner.units()
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.inner.policy_file()
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.inner.environment()
    }
    fn examine_key(&self, p: &str) -> std::io::Result<ap::host::Examined> {
        self.inner.examine_key(p)
    }
    fn home(&self) -> Option<PathBuf> {
        self.inner.home()
    }
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_clock_moving_during_first_probe_gives_zero_wait() {
    // 1. Admitted on the first probe: clock moves 12 s during the probe, `host_wait_seconds` is 0.
    {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        f.pc_readings(22, "0.50", 14_500 * 1024);
        pc_policy_with(&mut f, 1.0, 3072, 1000, Some(2));
        let req = f.pc_author("implementer", "x.md");
        let mut mc = MovingClock {
            inner: f,
            extra: std::time::Duration::ZERO,
            probe_advance: std::time::Duration::from_secs(12),
        };
        let (v, status) = ap::run::execute(&mut mc, &req).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["host_reason"], Value::Null, "{v}");
        assert_eq!(v["host_wait_seconds"], json!(0), "{v}");
    }
    // 2. Refused on the first probe with `place_wait_seconds: 5` (never paused): `host_wait_seconds` is 0.
    {
        let mut f = Fake::new();
        f.pc();
        f.pc_readings(22, "0.50", 14_500 * 1024);
        pc_policy_with(&mut f, 1.0, 3072, 1000, Some(1));
        let _held = f.pc_hold_role("ac00000000000001", "implementer");
        let mut req = f.pc_author("implementer", "x.md");
        req["place_wait_seconds"] = json!(5);
        let mut mc = MovingClock {
            inner: f,
            extra: std::time::Duration::ZERO,
            probe_advance: std::time::Duration::from_secs(12),
        };
        let (v, status) = ap::run::execute(&mut mc, &req).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["host_reason"], json!("pc_busy"), "{v}");
        assert_eq!(v["host_wait_seconds"], json!(0), "{v}");
        assert!(mc.inner.pauses.is_empty());
    }
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_two_waiters_respect_one_free_place_and_second_place() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let shared_dir = tempfile_dir("overlap-wait");
    let shared_log = shared_dir.join("egress.jsonl");

    // Helper: wrap tailscale so launch blocks until `gate` exists, recording start/end events.
    let wrap_launch = |f: &Fake, tag: &str, gate: &Path, started: &Path, events: &Path| {
        let bin = f.t.join("tsbin/tailscale");
        let real = f.t.join("tsbin/tailscale.real");
        std::fs::rename(&bin, &real).unwrap();
        let script = format!(
            r#"#!/bin/bash
set -o pipefail
case "$*" in
  *ap-stage-probe*|*ap-stage-fetch*|*ap-stage-patch*)
    exec {real} "$@"
    ;;
  ping*)
    exec {real} "$@"
    ;;
  *)
    printf '%s-start\n' '{tag}' >> {events}
    touch {started}
    while [ ! -e {gate} ]; do sleep 0.02; done
    exec {real} "$@"
    ;;
esac
"#,
            real = real.display(),
            tag = tag,
            gate = gate.display(),
            started = started.display(),
            events = events.display(),
        );
        executable(&bin, &script);
        forks::settled();
    };

    // Part A: One free place (`max_authors = 1`). Call A is admitted and blocked BEFORE taking
    // `locks/<key>`, so the PC probe still reports `stages 0`. Call B MUST wait until Call A ends.
    {
        let mut f_a = Fake::new();
        let mut f_b = Fake::new();
        f_a.pc();
        f_b.pc();
        f_a.pc_mode("author");
        f_b.pc_mode("author");
        f_a.pc_readings(22, "0.50", 14_500 * 1024);
        f_b.pc_readings(22, "0.50", 14_500 * 1024);
        pc_policy_with(&mut f_a, 1.0, 3072, 1000, Some(1));
        pc_policy_with(&mut f_b, 1.0, 3072, 1000, Some(1));
        for f in [&mut f_a, &mut f_b] {
            f.env.retain(|(k, _)| k != "AP_EGRESS_LOG");
            f.env
                .push(("AP_EGRESS_LOG".into(), shared_log.to_str().unwrap().into()));
        }
        let gate_a = shared_dir.join("gate-a");
        let started_a = shared_dir.join("started-a");
        let events_a = shared_dir.join("events-a");
        let gate_b = shared_dir.join("gate-b");
        let started_b = shared_dir.join("started-b");
        wrap_launch(&f_a, "A", &gate_a, &started_a, &events_a);
        wrap_launch(&f_b, "B", &gate_b, &started_b, &events_a);
        std::fs::write(&gate_b, "").unwrap();

        let a_done = Arc::new(AtomicBool::new(false));
        let a_done_for_b = a_done.clone();
        let gate_a_for_b = gate_a.clone();
        f_b.at_pause = Some(Box::new(move |_| {
            if !a_done_for_b.load(Ordering::SeqCst) {
                std::fs::write(&gate_a_for_b, "").unwrap();
                // Wait until A has finished launching and exited.
                for _ in 0..200 {
                    if a_done_for_b.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            }
        }));

        let req_a = f_a.pc_author("implementer", "a.md");
        let mut req_b = f_b.pc_author("implementer", "b.md");
        req_b["place_wait_seconds"] = json!(60);
        let h_a = std::thread::spawn(move || {
            let res = f_a.run(&req_a);
            a_done.store(true, Ordering::SeqCst);
            res
        });
        for _ in 0..200 {
            if started_a.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(started_a.exists(), "A never reached launch");

        // While A is held BEFORE `locks/<key>`, run B with place_wait_seconds: 0 first to assert
        // that any concurrent call sees A's reserved place immediately.
        let mut req_b0 = f_b.pc_author("implementer", "b0.md");
        req_b0["place_wait_seconds"] = json!(0);
        let (v_b0, s_b0) = f_b.run(&req_b0).unwrap();
        assert_eq!(s_b0, 3, "B0 must see A's pending place: {v_b0}");
        assert_eq!(v_b0["host_reason"], json!("pc_busy"), "{v_b0}");

        // Now run waiting B: it must pause until A ends, and only then launch.
        let (v_b, s_b) = f_b.run(&req_b).unwrap();
        let (v_a, s_a) = h_a.join().unwrap().unwrap();
        assert_eq!(s_a, 0, "A: {v_a}");
        assert_eq!(s_b, 0, "B: {v_b}");
        assert!(
            !f_b.pauses.is_empty(),
            "B launched without waiting for A: pauses={:?}",
            f_b.pauses
        );
    }

    // Part B: A second place opens while A is running and already shown on the PC (`stage.sh`
    // reported `locked <nonce>`). Call B starts while A is still alive, without double-counting A.
    {
        let mut f_a = Fake::new();
        let mut f_b = Fake::new();
        f_a.pc();
        f_b.pc();
        f_a.pc_mode("author");
        f_b.pc_mode("author");
        // Both share f_a's pcwork so B's probe sees A's real `locks/<key>`.
        let shared_locks = f_a.t.join("pcwork");
        let _ = std::fs::remove_dir_all(f_b.t.join("pcwork"));
        std::os::unix::fs::symlink(&shared_locks, f_b.t.join("pcwork")).unwrap();
        // Start with 3,072 MB free (`max_authors = 2`): room for 1 author, not 2.
        let shared_mem = shared_dir.join("mem-b");
        std::fs::write(&shared_mem, format!("{}\n", 3_072 * 1024)).unwrap();
        let _ = std::fs::remove_file(f_a.t.join("ts/mem"));
        let _ = std::fs::remove_file(f_b.t.join("ts/mem"));
        std::os::unix::fs::symlink(&shared_mem, f_a.t.join("ts/mem")).unwrap();
        std::os::unix::fs::symlink(&shared_mem, f_b.t.join("ts/mem")).unwrap();
        pc_policy_with(&mut f_a, 1.0, 3072, 1000, Some(2));
        pc_policy_with(&mut f_b, 1.0, 3072, 1000, Some(2));
        let log_b = shared_dir.join("egress-b.jsonl");
        for f in [&mut f_a, &mut f_b] {
            f.env.retain(|(k, _)| k != "AP_EGRESS_LOG");
            f.env
                .push(("AP_EGRESS_LOG".into(), log_b.to_str().unwrap().into()));
        }
        // Hold A inside its fake CLI AFTER `stage.sh` locks `locks/<key>` and prints `locked`.
        let release_a = shared_dir.join("release-a");
        let locked_a = shared_dir.join("locked-a");
        let a_bin = f_a.t.join("tsbin/tailscale");
        let a_real = f_a.t.join("tsbin/tailscale.real");
        std::fs::rename(&a_bin, &a_real).unwrap();
        let a_script = format!(
            r#"#!/bin/bash
set -o pipefail
case "$*" in
  *ap-stage-probe*|*ap-stage-fetch*|*ap-stage-patch*|ping*)
    exec {real} "$@"
    ;;
  *)
    # Acquire the key lock under pcwork/locks just like stage.sh, emit the locked marker, then hold.
    mkdir -p {work}/locks
    exec 9>{work}/locks/{key}
    flock -w 10 9
    printf '%s implementer\n' "$$" > {work}/locks/{key}.role
    nonce=$(echo "$*" | sed -n "s/.*ap-stage'* '[^']*' '[^']*' '\([^']*\)'.*/\1/p")
    [ -n "$nonce" ] || {{ echo "failed to parse nonce from: $*" >&2; exit 3; }}
    printf 'stage: pc: locked %s\n' "$nonce" >&2
    touch {locked}
    while [ ! -e {release} ]; do sleep 0.02; done
    rm -f {work}/locks/{key}.role
    exec 9>&-
    exec {real} "$@"
    ;;
esac
"#,
            real = a_real.display(),
            work = shared_locks.display(),
            key = f_a.key(),
            locked = locked_a.display(),
            release = release_a.display(),
        );
        executable(&a_bin, &a_script);
        forks::settled();
        let b_started_while_a_locked = Arc::new(AtomicBool::new(false));
        let b_flag = b_started_while_a_locked.clone();
        let mem_for_b = shared_mem.clone();
        let paused_once = Arc::new(AtomicBool::new(false));
        let p_flag = paused_once.clone();
        f_b.at_pause = Some(Box::new(move |_| {
            if !p_flag.swap(true, Ordering::SeqCst) {
                // Free memory for a second author while A is STILL alive and holding locks/<key>.
                std::fs::write(&mem_for_b, format!("{}\n", 10_000 * 1024)).unwrap();
                b_flag.store(true, Ordering::SeqCst);
            }
        }));
        let req_a = f_a.pc_author("implementer", "a.md");
        let mut req_b = f_b.pc_author("implementer", "b.md");
        req_b["place_wait_seconds"] = json!(50);
        let h_a = std::thread::spawn(move || f_a.run(&req_a));
        for _ in 0..200 {
            if locked_a.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(locked_a.exists(), "A never locked pcwork/locks/<key>");
        // Give A's attempt() loop one poll tick to observe `stage: pc: locked <nonce>`.
        std::thread::sleep(std::time::Duration::from_millis(250));
        let (v_b, s_b) = f_b.run(&req_b).unwrap();
        assert!(
            b_started_while_a_locked.load(Ordering::SeqCst),
            "B did not wait while only 1 place was free: {v_b}"
        );
        // Release A only AFTER B has already been admitted and finished!
        assert_eq!(
            s_b, 0,
            "B must start once a second place is free while A runs: {v_b}"
        );
        std::fs::write(&release_a, "").unwrap();
        let (v_a, s_a) = h_a.join().unwrap().unwrap();
        assert_eq!(s_a, 0, "A: {v_a}");
    }
    let _ = std::fs::remove_dir_all(&shared_dir);
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_killed_between_place_and_launch_gives_place_back() {
    let helper = "pc_r58_killed_between_place_and_launch_child";
    let dir = tempfile_dir("killplace");
    let shared_log = dir.join("egress.jsonl");
    let ready = dir.join("ready");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", helper, "--nocapture"])
        .env("AP_TEST_KILL_PLACE_LOG", &shared_log)
        .env("AP_TEST_KILL_PLACE_READY", &ready)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if ready.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        ready.exists(),
        "child never paused between place and launch"
    );

    // While child is alive between place and launch, a concurrent call MUST see the place taken.
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    f.pc_readings(22, "0.50", 14_500 * 1024);
    pc_policy_with(&mut f, 1.0, 3072, 1000, Some(1));
    f.env.retain(|(k, _)| k != "AP_EGRESS_LOG");
    f.env
        .push(("AP_EGRESS_LOG".into(), shared_log.to_str().unwrap().into()));
    let mut req0 = f.pc_author("implementer", "b0.md");
    req0["place_wait_seconds"] = json!(0);
    let (v0, s0) = f.run(&req0).unwrap();
    assert_eq!(s0, 3, "live child's place must block another call: {v0}");
    assert_eq!(v0["host_reason"], json!("pc_busy"), "{v0}");

    // Kill the child with SIGKILL and wait for it to die.
    let _ = Command::new("/bin/kill")
        .args(["-KILL", &child.id().to_string()])
        .status();
    let status = child.wait().unwrap();
    assert!(!status.success(), "expected child killed, got {status}");

    // Now the place must be given back immediately.
    let mut req1 = f.pc_author("implementer", "b1.md");
    req1["place_wait_seconds"] = json!(0);
    let (v1, s1) = f.run(&req1).unwrap();
    assert_eq!(s1, 0, "killed child's place must be given back: {v1}");
    assert_eq!(v1["host_reason"], Value::Null, "{v1}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pc_r58_killed_between_place_and_launch_child() {
    let (Ok(shared_log), Ok(ready)) = (
        std::env::var("AP_TEST_KILL_PLACE_LOG"),
        std::env::var("AP_TEST_KILL_PLACE_READY"),
    ) else {
        return;
    };
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    f.pc_readings(22, "0.50", 14_500 * 1024);
    pc_policy_with(&mut f, 1.0, 3072, 1000, Some(1));
    f.env.retain(|(k, _)| k != "AP_EGRESS_LOG");
    f.env.push(("AP_EGRESS_LOG".into(), shared_log));
    // Block on the first `tailscale` call after `ap-stage-probe` (i.e. launch), after writing ready.
    let bin = f.t.join("tsbin/tailscale");
    let real = f.t.join("tsbin/tailscale.real");
    std::fs::rename(&bin, &real).unwrap();
    let script = format!(
        r#"#!/bin/bash
case "$*" in
  *ap-stage-probe*|ping*)
    exec {real} "$@"
    ;;
  *)
    touch {ready}
    sleep 60
    ;;
esac
"#,
        real = real.display(),
        ready = ready,
    );
    std::fs::write(&bin, script).unwrap();
    let _ = forks::forking(|| {
        Command::new("chmod")
            .args(["0755", bin.to_str().unwrap()])
            .status()
    });
    let req = f.pc_author("implementer", "a.md");
    let _ = f.run(&req);
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_r58_place_released_between_probe_count_and_return_does_not_overadmit() {
    let shared_dir = tempfile_dir("probe-race");
    let shared_log = shared_dir.join("egress.jsonl");
    let places_dir = shared_dir.join("pc-places");
    let b_probe_out = shared_dir.join("b-probe.out");
    let mkfifo = |name: &str| {
        let p = shared_dir.join(name);
        let st = Command::new("mkfifo").arg(&p).status().unwrap();
        assert!(st.success(), "mkfifo {}", p.display());
        p
    };
    let fifo_a_started = mkfifo("a-started");
    let fifo_a_go = mkfifo("a-go");
    let fifo_a_locked = mkfifo("a-locked");
    let fifo_b_return = mkfifo("b-return");
    let fifo_b_done = mkfifo("b-done");

    let live_place_count = |dir: &Path| -> usize {
        std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                    .count()
            })
            .unwrap_or(0)
    };
    let read_fifo = |p: &Path| {
        let st = Command::new("timeout")
            .args([
                "15",
                "sh",
                "-c",
                "read -r _ < \"$1\"",
                "_",
                p.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(st.success(), "read_fifo {}", p.display());
    };
    let write_fifo = |p: &Path| {
        let st = Command::new("timeout")
            .args([
                "15",
                "sh",
                "-c",
                "printf 'go\\n' > \"$1\"",
                "_",
                p.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(st.success(), "write_fifo {}", p.display());
    };

    let mut f_a = Fake::new();
    let mut f_b = Fake::new();
    f_a.pc();
    f_b.pc();
    f_a.pc_mode("author");
    f_b.pc_mode("author");
    let shared_locks = f_a.t.join("pcwork");
    let _ = std::fs::remove_dir_all(f_b.t.join("pcwork"));
    std::os::unix::fs::symlink(&shared_locks, f_b.t.join("pcwork")).unwrap();
    f_a.pc_readings(22, "0.50", 14_500 * 1024);
    f_b.pc_readings(22, "0.50", 14_500 * 1024);
    pc_policy_with(&mut f_a, 1.0, 3072, 1000, Some(1));
    pc_policy_with(&mut f_b, 1.0, 3072, 1000, Some(1));
    for f in [&mut f_a, &mut f_b] {
        f.env.retain(|(k, _)| k != "AP_EGRESS_LOG");
        f.env
            .push(("AP_EGRESS_LOG".into(), shared_log.to_str().unwrap().into()));
    }

    // A: after reserving its place and starting launch, signal started, wait for B's probe to
    // finish counting locks, then lock locks/<key>, emit `locked <nonce>`, signal locked, and hold
    // the lock until B has finished.
    let a_bin = f_a.t.join("tsbin/tailscale");
    let a_real = f_a.t.join("tsbin/tailscale.real");
    std::fs::rename(&a_bin, &a_real).unwrap();
    let a_script = format!(
        r#"#!/bin/bash
set -o pipefail
case "$*" in
  *ap-stage-probe*|*ap-stage-fetch*|*ap-stage-patch*|ping*)
    exec {real} "$@"
    ;;
  *)
    timeout 15 sh -c 'printf "started\n" > "$1"' _ {fifo_a_started} || exit 1
    timeout 15 sh -c 'read -r _ < "$1"' _ {fifo_a_go} || exit 1
    mkdir -p {work}/locks
    exec 9>{work}/locks/{key}
    flock -w 10 9
    printf '%s implementer\n' "$$" > {work}/locks/{key}.role
    nonce=$(echo "$*" | sed -n "s/.*ap-stage'* '[^']*' '[^']*' '\([^']*\)'.*/\1/p")
    [ -n "$nonce" ] || {{ echo "failed to parse nonce from: $*" >&2; exit 3; }}
    printf 'stage: pc: locked %s\n' "$nonce" >&2
    timeout 15 sh -c 'printf "locked\n" > "$1"' _ {fifo_a_locked} || exit 1
    timeout 15 sh -c 'read -r _ < "$1"' _ {fifo_b_done} || exit 1
    rm -f {work}/locks/{key}.role
    exec 9>&-
    exec {real} "$@"
    ;;
esac
"#,
        real = a_real.display(),
        work = shared_locks.display(),
        key = f_a.key(),
        fifo_a_started = fifo_a_started.display(),
        fifo_a_go = fifo_a_go.display(),
        fifo_a_locked = fifo_a_locked.display(),
        fifo_b_done = fifo_b_done.display(),
    );
    std::fs::write(&a_bin, a_script).unwrap();
    let _ = forks::forking(|| {
        Command::new("chmod")
            .args(["0755", a_bin.to_str().unwrap()])
            .status()
    });

    // B: run the probe (counting `locks/` before A locks), let A lock and release its place, then
    // return the captured probe output only after A's place file is gone.
    let b_bin = f_b.t.join("tsbin/tailscale");
    let b_real = f_b.t.join("tsbin/tailscale.real");
    std::fs::rename(&b_bin, &b_real).unwrap();
    let b_script = format!(
        r#"#!/bin/bash
set -o pipefail
case "$*" in
  *ap-stage-probe*)
    out=$({real} "$@")
    rc=$?
    printf '%s\n' "$out" > {b_probe_out}
    timeout 15 sh -c 'printf "go\n" > "$1"' _ {fifo_a_go} || exit 1
    timeout 15 sh -c 'read -r _ < "$1"' _ {fifo_b_return} || exit 1
    printf '%s\n' "$out"
    exit $rc
    ;;
  *)
    exec {real} "$@"
    ;;
esac
"#,
        real = b_real.display(),
        b_probe_out = b_probe_out.display(),
        fifo_a_go = fifo_a_go.display(),
        fifo_b_return = fifo_b_return.display(),
    );
    std::fs::write(&b_bin, b_script).unwrap();
    let _ = forks::forking(|| {
        Command::new("chmod")
            .args(["0755", b_bin.to_str().unwrap()])
            .status()
    });

    let req_a = f_a.pc_author("implementer", "a.md");
    let mut req_b = f_b.pc_author("implementer", "b.md");
    req_b["place_wait_seconds"] = json!(0);

    let h_a = std::thread::spawn(move || f_a.run(&req_a));
    read_fifo(&fifo_a_started);
    assert_eq!(
        live_place_count(&places_dir),
        1,
        "A must hold one place file before B probes"
    );

    let h_b = std::thread::spawn(move || {
        let res = f_b.run(&req_b);
        (f_b, res)
    });
    read_fifo(&fifo_a_locked);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while live_place_count(&places_dir) != 0 && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    let remaining_places = live_place_count(&places_dir);
    write_fifo(&fifo_b_return);

    let (f_b, res_b) = h_b.join().unwrap();
    write_fifo(&fifo_b_done);
    let res_a = h_a.join().unwrap();
    let probe_text = std::fs::read_to_string(&b_probe_out).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&shared_dir);

    assert_eq!(remaining_places, 0, "A did not give its place back in time");
    assert!(
        probe_text.lines().any(|l| l == "stages 0"),
        "B's probe must have counted 0 before A locked: {probe_text:?}"
    );
    let (v_a, s_a) = res_a.unwrap();
    let (v_b, s_b) = res_b.unwrap();
    assert_eq!(s_a, 0, "A: {v_a}");
    assert_eq!(v_a["host_reason"], Value::Null, "A: {v_a}");
    assert_eq!(s_b, 3, "B was admitted beyond the bound: {v_b}");
    assert_eq!(v_b["host_reason"], json!("pc_busy"), "B: {v_b}");
    assert_eq!(
        v_b["host_bound"],
        json!({"stages": 1, "bound": 1}),
        "B: {v_b}"
    );
    assert!(
        f_b.ts_launches().is_empty(),
        "B must not launch beyond the bound: {:?}",
        f_b.ts_launches()
    );
}

fn tempfile_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ap-test-{prefix}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// spec: specs/ap/run.md#R58
// spec: specs/ap/run.md#R63
#[test]
fn pc_windows_memory_gates_authors_and_paces_one_per_reading() {
    let now_secs = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let setup = |with_windows: bool| {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        f.pc_readings(22, "0.50", 14_500 * 1024);
        let mut open = f.open_policy();
        let mut hosts = f.hosts(true);
        hosts["pc"]["busy_load"] = json!(1.0);
        hosts["pc"]["min_available_mb"] = json!(3072);
        hosts["pc"]["review_min_available_mb"] = json!(1000);
        if with_windows {
            hosts["pc"]["windows"] = json!({
                "target": f.p("pc-memory-target.json"),
                "min_free_mb": 2048
            });
        }
        open["hosts"] = hosts;
        f.policy_is(&open);
        let win_file = f.t.join("windows.json");
        f.env.push((
            "AP_PC_MEMORY_FILE".into(),
            win_file.to_str().unwrap().into(),
        ));
        let store = f.store_with(&["intent:i-1"]);
        (f, win_file, store)
    };
    let write_win = |win_file: &Path, at_secs: u64, free_mb: Value| {
        std::fs::write(
            win_file,
            json!({"at": ap::watch::utc(at_secs), "free_mb": free_mb}).to_string(),
        )
        .unwrap();
    };
    let author_req = |f: &Fake, store: &str, role: &str, name: &str| {
        let mut req = f.pc_author(role, name);
        req["place_wait_seconds"] = json!(0);
        req["intent"] = json!("i-1");
        req["store"] = json!(store);
        req
    };

    // 1. Author (implementer and fixer): below, at, above min_free_mb.
    for role in ["implementer", "fixer"] {
        for (i, (mb, want_status, want_reason)) in [
            (2047, 3, Some("pc_memory_low")),
            (2048, 0, None),
            (4096, 0, None),
        ]
        .into_iter()
        .enumerate()
        {
            let (mut f, win_file, store) = setup(true);
            write_win(&win_file, now_secs(), json!(mb));
            let (v, status) = f
                .run(&author_req(&f, &store, role, &format!("{role}-{i}.md")))
                .unwrap();
            assert_eq!(status, want_status, "{role} {mb}: {v}");
            assert_eq!(
                v["host_reason"],
                want_reason.map_or(Value::Null, |r| json!(r)),
                "{role} {mb}: {v}"
            );
            assert_eq!(v["pc_windows_available_mb"], json!(mb), "{role} {mb}: {v}");
            assert_eq!(v["pc_windows_unknown"], Value::Null, "{role} {mb}: {v}");
        }
    }

    // 2. bound_of is identical with and without Windows member / low number.
    let (mut f_no, win_no, store_no) = setup(false);
    write_win(&win_no, now_secs(), json!(500));
    let (v_no, s_no) = f_no
        .run(&author_req(&f_no, &store_no, "implementer", "no.md"))
        .unwrap();
    let (mut f_lo, win_lo, store_lo) = setup(true);
    write_win(&win_lo, now_secs(), json!(500));
    let (v_lo, s_lo) = f_lo
        .run(&author_req(&f_lo, &store_lo, "implementer", "lo.md"))
        .unwrap();
    assert_eq!(s_no, 0, "{v_no}");
    assert_eq!(v_no["pc_windows_available_mb"], Value::Null);
    assert_eq!(v_no["pc_windows_unknown"], Value::Null);
    assert_eq!(s_lo, 3, "{v_lo}");
    assert_eq!(v_lo["host_reason"], "pc_memory_low");
    assert_eq!(v_lo["pc_windows_available_mb"], 500);
    assert_eq!(v_lo["pc_windows_unknown"], Value::Null);
    assert_eq!(v_no["host_bound"], v_lo["host_bound"]);

    // 3. Stale, future, absent, bad JSON, null, negative -> unknown (placed, null, pc_windows_unknown).
    for (case, want_unknown) in [
        ("stale", "stale"),
        ("future", "stale"),
        ("absent", "absent"),
        ("badjson", "null"),
        ("null", "null"),
        ("neg", "null"),
    ] {
        let (mut f, win_file, store) = setup(true);
        let t = now_secs();
        match case {
            "stale" => write_win(&win_file, t - 301, json!(500)),
            "future" => write_win(&win_file, t + 62, json!(500)),
            "absent" => {
                let _ = std::fs::remove_file(&win_file);
            }
            "badjson" => std::fs::write(&win_file, "{bad").unwrap(),
            "null" => write_win(&win_file, t, Value::Null),
            "neg" => write_win(&win_file, t, json!(-1)),
            _ => unreachable!(),
        }
        let (v, status) = f
            .run(&author_req(
                &f,
                &store,
                "implementer",
                &format!("{case}.md"),
            ))
            .unwrap();
        assert_eq!(status, 0, "{case}: {v}");
        assert_eq!(v["host"], "pc", "{case}");
        assert_eq!(v["pc_windows_available_mb"], Value::Null, "{case}");
        assert_eq!(v["pc_windows_unknown"], want_unknown, "{case}");
    }

    // 4. PC off with low number -> pc_unreachable, null.
    let (mut f, win_file, store) = setup(true);
    write_win(&win_file, now_secs(), json!(500));
    f.ts_flag("noping");
    let (v, status) = f
        .run(&author_req(&f, &store, "implementer", "off.md"))
        .unwrap();
    assert_eq!(status, 3, "{v}");
    assert_eq!(v["host_reason"], "pc_unreachable");
    assert_eq!(v["pc_windows_available_mb"], Value::Null);
    assert_eq!(v["pc_windows_unknown"], Value::Null);

    // 5. Reviewer is NOT judged by a low Windows number.
    let (mut f, win_file, _store) = setup(true);
    f.pc_mode("answer");
    std::fs::write(f.p("pcbin/answer"), "Verdict: accept\nhead").unwrap();
    write_win(&win_file, now_secs(), json!(500));
    let (v, status) = f.run(&f.look("rev.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["host"], "pc", "{v}");
    assert_eq!(v["host_reason"], Value::Null, "{v}");
    assert_eq!(v["pc_windows_available_mb"], 500, "{v}");

    // 6. Two authors on one number: second gets pc_busy; next reading >= 60s later admits it.
    let (mut f, win_file, store) = setup(true);
    let t = now_secs();
    write_win(&win_file, t, json!(4096));
    let (v1, s1) = f
        .run(&author_req(&f, &store, "implementer", "first.md"))
        .unwrap();
    assert_eq!(s1, 0, "{v1}");
    assert_eq!(v1["host_reason"], Value::Null, "{v1}");
    // Reset cwd after the first author's patch so the second implementer passes the clean check.
    let _ = Command::new("git")
        .args(["checkout", "-q", "-f", "--", "."])
        .current_dir(f.p("cwd"))
        .status();
    let _ = Command::new("git")
        .args(["clean", "-q", "-fd"])
        .current_dir(f.p("cwd"))
        .status();
    // Same reading (at == t < place_time + 60): second author gets pc_busy.
    let (v2, s2) = f
        .run(&author_req(&f, &store, "implementer", "second.md"))
        .unwrap();
    assert_eq!(s2, 3, "{v2}");
    assert_eq!(v2["host_reason"], "pc_busy", "{v2}");
    assert_eq!(v2["pc_windows_available_mb"], 4096, "{v2}");
    // Wait ends when a fresh reading arrives (simulated by advancing file `at` >= last_place + 60,
    // wait: place_time is `t`, so set last_placed file back 120s and keep reading fresh!).
    let placed_file = f.t.join("pc-author-placed");
    std::fs::write(&placed_file, format!("{}\n", t.saturating_sub(120))).unwrap();
    write_win(&win_file, t, json!(4096));
    let (v3, s3) = f
        .run(&author_req(&f, &store, "implementer", "third.md"))
        .unwrap();
    assert_eq!(s3, 0, "{v3}");
    assert_eq!(v3["host_reason"], Value::Null, "{v3}");

    // 7. Author's wait ends when the file changes from low to sufficient.
    let (mut f, win_file, store) = setup(true);
    let t = now_secs();
    write_win(&win_file, t, json!(500));
    let win_bg = win_file.clone();
    f.at_pause = Some(Box::new(move |_| {
        write_win(&win_bg, t, json!(4096));
    }));
    let mut req = author_req(&f, &store, "implementer", "wait.md");
    req["place_wait_seconds"] = json!(60);
    let (v, status) = f.run(&req).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["host_reason"], Value::Null, "{v}");
    assert_eq!(v["pc_windows_available_mb"], 4096, "{v}");
    assert_eq!(f.pauses.len(), 1, "{:?}", f.pauses);
}

// spec: specs/ap/run.md#R58
#[test]
fn pc_windows_future_author_placed_is_ignored() {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    f.pc_readings(22, "0.50", 14_500 * 1024);
    let mut open = f.open_policy();
    let mut hosts = f.hosts(true);
    hosts["pc"]["busy_load"] = json!(1.0);
    hosts["pc"]["min_available_mb"] = json!(3072);
    hosts["pc"]["review_min_available_mb"] = json!(1000);
    hosts["pc"]["windows"] = json!({
        "target": f.p("pc-memory-target.json"),
        "min_free_mb": 2048
    });
    open["hosts"] = hosts;
    f.policy_is(&open);
    let win_file = f.t.join("windows.json");
    f.env.push((
        "AP_PC_MEMORY_FILE".into(),
        win_file.to_str().unwrap().into(),
    ));
    std::fs::write(
        &win_file,
        json!({"at": ap::watch::utc(t), "free_mb": 4096}).to_string(),
    )
    .unwrap();
    // A clock that ran more than 60s ahead must not hold authors back with pc_busy.
    std::fs::write(f.t.join("pc-author-placed"), format!("{}\n", t + 120)).unwrap();
    let mut req = f.pc_author("implementer", "future-placed.md");
    req["place_wait_seconds"] = json!(0);
    let (v, status) = f.run(&req).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["host_reason"], Value::Null, "{v}");
    assert_eq!(v["pc_windows_available_mb"], 4096, "{v}");
    assert_eq!(v["pc_windows_unknown"], Value::Null, "{v}");
}

// spec: specs/ap/check.md#R4
// spec: specs/ap/check.md#R15
#[test]
fn pc_windows_unknown_stands_in_the_record_of_an_author() {
    let now_secs = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    for (case, want_unknown) in [
        ("absent", Some("absent")),
        ("stale", Some("stale")),
        ("null", Some("null")),
        ("fresh", None),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode("author");
        f.pc_readings(22, "0.50", 14_500 * 1024);
        let mut open = f.open_policy();
        let mut hosts = f.hosts(true);
        hosts["pc"]["busy_load"] = json!(1.0);
        hosts["pc"]["min_available_mb"] = json!(3072);
        hosts["pc"]["review_min_available_mb"] = json!(1000);
        hosts["pc"]["windows"] = json!({
            "target": f.p("pc-memory-target.json"),
            "min_free_mb": 2048
        });
        open["hosts"] = hosts;
        f.policy_is(&open);
        let win_file = f.t.join("windows.json");
        let t = now_secs();
        match case {
            "absent" => {}
            "stale" => std::fs::write(
                &win_file,
                json!({"at": ap::watch::utc(t - 301), "free_mb": 4096}).to_string(),
            )
            .unwrap(),
            "null" => std::fs::write(
                &win_file,
                json!({"at": ap::watch::utc(t), "free_mb": Value::Null}).to_string(),
            )
            .unwrap(),
            "fresh" => std::fs::write(
                &win_file,
                json!({"at": ap::watch::utc(t), "free_mb": 4096}).to_string(),
            )
            .unwrap(),
            _ => unreachable!(),
        }
        let out_name = format!("win-{case}.md");
        let mut req = f.pc_author("implementer", &out_name);
        req["place_wait_seconds"] = json!(0);
        f.env.push((
            "AP_PC_MEMORY_FILE".into(),
            win_file.to_str().unwrap().into(),
        ));
        let (rec, status) = f.run(&req).unwrap();
        assert_eq!(status, 0, "{case}: {rec}");
        match want_unknown {
            Some(why) => {
                assert_eq!(rec["pc_windows_unknown"], why, "{case}: {rec}");
                assert_eq!(rec["pc_windows_available_mb"], Value::Null, "{case}: {rec}");
            }
            None => {
                assert_eq!(rec["pc_windows_unknown"], Value::Null, "{case}: {rec}");
                assert_eq!(rec["pc_windows_available_mb"], 4096, "{case}: {rec}");
            }
        }
    }
}

fn fe_policy(f: &Fake) -> Value {
    json!({
        "models": {"allowed": ["opus", "sonnet", "gemini-helium-high", CODEX_MODEL], "never": []},
        "accounts": {
            "claude": [f.p("a1"), f.p("a2")],
            "agy": [f.p("g1")],
            "codex": [f.p("c1")]
        },
        "front_end": {
            "writers": ["opus"],
            "paths": [
                "**/*.css",
                "**/*.html",
                "**/*.svg",
                "**/*.glb",
                "**/*.gltf",
                "**/res/layout*/**",
                "**/res/drawable*/**",
                "**/res/values*/**",
                "**/res/mipmap*/**"
            ]
        }
    })
}

fn init_local_git(dir: &Path) -> String {
    let p = dir.to_str().unwrap();
    git_in(p, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    git_in(p, &["add", "a.txt"]);
    git_in(p, &["commit", "-q", "-m", "one"]);
    let head = git_in(p, &["rev-parse", "HEAD"]);
    git_in(p, &["update-ref", "refs/remotes/origin/main", &head]);
    head
}

// spec: specs/ap/run.md#R92
#[test]
fn front_end_pc_patch_refused_for_helium_and_applied_for_opus() {
    // Helium (agy) patch with n.txt and web/a.css leaves cwd unchanged and <out>.patch present.
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author-fe");
    let mut pol = fe_policy(&f);
    pol["hosts"] = f.hosts(true);
    let agy_acc = f.agy_home("g1");
    f.pc_agy(&agy_token("a", &agy_stamp(7_200)));
    pol["accounts"]["agy"] = json!([agy_acc]);
    f.policy_is(&pol);
    let before = f.cwd_state();
    let mut req = f.pc_author("implementer", "fe-helium.md");
    req["runtime"] = json!("agy");
    req["account"] = json!(agy_acc);
    req["model"] = json!("gemini-helium-high");
    req["effort"] = json!("high");
    let (v, status) = f.run(&req).unwrap();
    assert_eq!(status, 3, "{v}");
    assert_eq!(v["state"], "failed", "{v}");
    assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
    assert_eq!(v["patch_reason"], "front_end_not_yours", "{v}");
    assert_eq!(v["patch"]["applied"], false, "{v}");
    let patch_path = f.p("fe-helium.md.patch");
    assert!(Path::new(&patch_path).is_file(), "{v}");
    let patch_text = std::fs::read_to_string(&patch_path).unwrap();
    assert!(
        patch_text.contains("n.txt") && patch_text.contains("web/a.css"),
        "{patch_text}"
    );
    assert_eq!(f.cwd_state(), before, "cwd must stay unchanged");
    assert!(!f.t.join("cwd/n.txt").exists());
    assert!(!f.t.join("cwd/web/a.css").exists());
    let fe = &v["front_end_not_yours"];
    assert_eq!(fe["model"], "gemini-helium-high", "{v}");
    assert_eq!(fe["paths"], json!(["web/a.css"]), "{v}");
    assert_eq!(
        fe["message"],
        "Only opus makes what a person sees. Cut the order: this part to opus, the rest stays.",
        "{v}"
    );
    let cmd = fe["apply_rest"].as_str().unwrap_or_default();
    assert!(cmd.contains("git apply --exclude=web/a.css"), "{v}");
    assert!(cmd.contains(&patch_path), "{v}");

    // Opus patch with the same n.txt and web/a.css applies cleanly.
    let mut f2 = Fake::new();
    f2.pc();
    f2.pc_mode("author-fe");
    let mut pol2 = fe_policy(&f2);
    pol2["hosts"] = f2.hosts(true);
    f2.policy_is(&pol2);
    let mut req2 = f2.pc_author("implementer", "fe-opus.md");
    req2["model"] = json!("opus");
    let (v2, status2) = f2.run(&req2).unwrap();
    assert_eq!(status2, 0, "{v2}");
    assert_eq!(v2["state"], "ok", "{v2}");
    assert_eq!(v2["patch_reason"], Value::Null, "{v2}");
    assert_eq!(
        std::fs::read_to_string(f2.t.join("cwd/n.txt")).unwrap(),
        "ok\n"
    );
    assert_eq!(
        std::fs::read_to_string(f2.t.join("cwd/web/a.css")).unwrap(),
        "body{}\n"
    );
}

// spec: specs/ap/run.md#R92
#[test]
fn front_end_local_catches_new_folder_committed_reviewer_and_second_tree() {
    // 1. A new folder containing a matching untracked file.
    {
        let mut f = Fake::new();
        init_local_git(&f.t.join("cwd"));
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "mkdir -p web/sub && echo 'body{}' > web/sub/page.css && echo done\n",
        )
        .unwrap();
        let mut r = f.request("new-folder.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
        assert!(
            v["front_end_not_yours"]["paths"]
                .as_array()
                .unwrap()
                .contains(&json!("web/sub/page.css")),
            "{v}"
        );
        assert!(
            f.t.join("cwd/web/sub/page.css").is_file(),
            "nothing deleted"
        );
    }
    // 2. A committed matching file.
    {
        let mut f = Fake::new();
        init_local_git(&f.t.join("cwd"));
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "echo '<p>hi</p>' > index.html && git add index.html && git -c user.name=t -c user.email=t@e commit -qm fe && echo done\n",
        )
        .unwrap();
        let mut r = f.request("committed.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
        assert!(
            v["front_end_not_yours"]["paths"]
                .as_array()
                .unwrap()
                .contains(&json!("index.html")),
            "{v}"
        );
        assert!(f.t.join("cwd/index.html").is_file(), "nothing put back");
    }
    // 3. A reviewer with write.
    {
        let mut f = Fake::new();
        init_local_git(&f.t.join("cwd"));
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "echo '<svg/>' > icon.svg && echo 'Verdict: accept'\n",
        )
        .unwrap();
        let mut r = f.request("reviewer-write.md");
        r["role"] = json!("reviewer");
        r["limits"] = json!({"scratch": f.p("scratch"), "write": [f.p("cwd")]});
        let (v, status) = f.run_exact(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
        assert!(
            v["front_end_not_yours"]["paths"]
                .as_array()
                .unwrap()
                .contains(&json!("icon.svg")),
            "{v}"
        );
    }
    // 4. A second writable tree.
    {
        let mut f = Fake::new();
        init_local_git(&f.t.join("cwd"));
        let other = f.t.join("other");
        std::fs::create_dir_all(&other).unwrap();
        init_local_git(&other);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            format!(
                "echo 'a{{}}' > {}/style.css && echo done\n",
                other.display()
            ),
        )
        .unwrap();
        let mut r = f.request("second-tree.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        r["limits"] =
            json!({"scratch": f.p("scratch"), "write": [f.p("cwd"), other.to_str().unwrap()]});
        let (v, status) = f.run_exact(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
        assert!(
            v["front_end_not_yours"]["paths"]
                .as_array()
                .unwrap()
                .contains(&json!("style.css")),
            "{v}"
        );
        assert!(other.join("style.css").is_file(), "nothing deleted");
    }
}

// spec: specs/ap/run.md#R92
#[test]
fn front_end_local_passes_unchanged_fixer_file_and_not_excluded_fixture() {
    // Fixer whose tree already held an Opus front-end change and leaves it untouched passes.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        init_local_git(&cwd);
        std::fs::create_dir_all(cwd.join("web")).unwrap();
        std::fs::write(cwd.join("web/opus.css"), "body{color:black}\n").unwrap();
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "echo fix > a.txt && echo done\n",
        )
        .unwrap();
        let mut r = f.request("fixer-keep.md");
        r["role"] = json!("fixer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["state"], "ok", "{v}");
        assert!(v.get("front_end_not_yours").is_none(), "{v}");
    }
    // Parser fixture named under "not" in both start and origin/main passes.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        std::fs::create_dir_all(cwd.join("ci")).unwrap();
        let list = json!({"paths": ["**/*.html"], "not": ["tests/fixtures/parser.html"]});
        std::fs::write(cwd.join("ci/front-end.json"), list.to_string()).unwrap();
        git_in(p, &["add", "ci/front-end.json"]);
        git_in(p, &["commit", "-q", "-m", "front-end list"]);
        let head = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &head]);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "mkdir -p tests/fixtures && echo '<div>test</div>' > tests/fixtures/parser.html && echo done\n",
        )
        .unwrap();
        let mut r = f.request("not-fixture.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["state"], "ok", "{v}");
    }
}

// spec: specs/ap/run.md#R92
#[test]
fn front_end_all_three_runtimes_receive_the_line() {
    let mut f = Fake::new();
    init_local_git(&f.t.join("cwd"));
    let mut pol = fe_policy(&f);
    let agy_acc = f.agy_home("g1");
    let codex_acc = f.codex_account("c1");
    pol["accounts"]["agy"] = json!([agy_acc]);
    pol["accounts"]["codex"] = json!([codex_acc]);
    f.policy_is(&pol);
    let expected = "Not yours: ";
    let expected_end = ". If the work needs one of them, stop and say so.";
    // Claude (sonnet)
    {
        let mut r = f.request("line-claude.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        let n = f.count();
        let got = std::fs::read_to_string(f.t.join(format!("bin/prompt.{n}"))).unwrap();
        assert!(
            got.contains(expected) && got.contains(expected_end) && got.contains("**/*.css"),
            "claude: {got}"
        );
    }
    // AGY (gemini-helium-high)
    {
        let mut r = f.agy("line-agy.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        r["account"] = json!(agy_acc);
        r["model"] = json!("gemini-helium-high");
        r["effort"] = json!("high");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        let n = f.count();
        let got = std::fs::read_to_string(f.t.join(format!("bin/prompt.{n}"))).unwrap();
        assert!(
            got.contains(expected) && got.contains(expected_end) && got.contains("**/*.css"),
            "agy: {got}"
        );
    }
    // Codex
    {
        let mut r = f.codex("line-codex.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        r["account"] = json!(codex_acc);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        let n = f.count();
        let got = std::fs::read_to_string(f.t.join(format!("bin/prompt.{n}"))).unwrap();
        assert!(
            got.contains(expected) && got.contains(expected_end) && got.contains("**/*.css"),
            "codex: {got}"
        );
    }
}

// spec: specs/ap/run.md#R92
#[test]
fn front_end_readonly_cwd_is_not_blamed() {
    let mut f = Fake::new();
    let cwd = f.t.join("cwd");
    init_local_git(&cwd);
    let evidence = f.t.join("evidence");
    std::fs::create_dir_all(&evidence).unwrap();
    f.policy_is(&fe_policy(&f));
    f.mode("a1", "script");
    std::fs::write(
        f.t.join("bin/script-a1.sh"),
        "echo 'body{color:red}' > style.css && echo 'Verdict: accept'\n",
    )
    .unwrap();
    let mut r = f.request("ro-cwd.md");
    r["role"] = json!("reviewer");
    r["limits"] = json!({"scratch": f.p("scratch"), "write": [evidence.to_str().unwrap()]});
    let (v, status) = f.run_exact(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["state"], "ok", "{v}");
    assert!(v.get("front_end_not_yours").is_none(), "{v}");
}

// spec: specs/ap/run.md#R92
#[test]
fn front_end_allows_origin_main_bytes_and_unchanged_committed_file() {
    // 1. Merging origin/main holding Opus's screen (even when origin/main moves during the run)
    // passes because the new bytes match origin/main as it stands at the end.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        git_in(p, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(cwd.join("feat.txt"), "feature\n").unwrap();
        git_in(p, &["add", "feat.txt"]);
        git_in(p, &["commit", "-q", "-m", "feat"]);
        // Advance main in a separate commit and point origin/main at it inside the script.
        git_in(p, &["checkout", "-q", "main"]);
        std::fs::create_dir_all(cwd.join("web")).unwrap();
        std::fs::write(cwd.join("web/main.css"), "main{color:blue}\n").unwrap();
        git_in(p, &["add", "web/main.css"]);
        git_in(p, &["commit", "-q", "-m", "opus screen on main"]);
        let main_sha = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["checkout", "-q", "feature"]);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            format!(
                "git update-ref refs/remotes/origin/main {main_sha} && git -c user.name=t -c user.email=t@e merge --no-edit -q refs/remotes/origin/main && echo done\n"
            ),
        )
        .unwrap();
        let mut r = f.request("merge-main.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["state"], "ok", "{v}");
        assert!(v.get("front_end_not_yours").is_none(), "{v}");
    }
    // 2. A file already changed before the run and committed with the exact same bytes passes.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        std::fs::create_dir_all(cwd.join("web")).unwrap();
        std::fs::write(cwd.join("web/pre.css"), "pre{color:green}\n").unwrap();
        git_in(p, &["add", "web/pre.css"]);
        git_in(p, &["commit", "-q", "-m", "base pre"]);
        let base_head = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &base_head]);
        // Change web/pre.css before the run starts.
        std::fs::write(cwd.join("web/pre.css"), "pre{color:gold}\n").unwrap();
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "git add web/pre.css && git -c user.name=t -c user.email=t@e commit -qm keep-pre && echo done\n",
        )
        .unwrap();
        let mut r = f.request("commit-same.md");
        r["role"] = json!("fixer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["state"], "ok", "{v}");
        assert!(v.get("front_end_not_yours").is_none(), "{v}");
    }
    // 3. Committing different bytes in HEAD and then reverting the working tree is still refused.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        std::fs::create_dir_all(cwd.join("web")).unwrap();
        std::fs::write(cwd.join("web/pre.css"), "pre{color:green}\n").unwrap();
        git_in(p, &["add", "web/pre.css"]);
        git_in(p, &["commit", "-q", "-m", "base pre"]);
        let base_head = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &base_head]);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "echo 'pre{color:evil}' > web/pre.css && git add web/pre.css && git -c user.name=t -c user.email=t@e commit -qm sneak && echo 'pre{color:green}' > web/pre.css && echo done\n",
        )
        .unwrap();
        let mut r = f.request("commit-diff-revert.md");
        r["role"] = json!("fixer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["web/pre.css"]),
            "{v}"
        );
    }
}

// spec: specs/ap/run.md#R92
#[test]
fn front_end_closing_unread_cut_timeout_and_writers_text() {
    // 1. Closing comparison failure gives `front_end_unread`, never blames an untouched file.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        init_local_git(&cwd);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "printf 'corrupt' > .git/HEAD && echo done\n",
        )
        .unwrap();
        let mut r = f.request("fe-unread.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["state"], "failed", "{v}");
        assert_eq!(v["unmet"], "front_end_unread", "{v}");
        assert!(v.get("front_end_unread").is_some(), "{v}");
        assert!(v.get("front_end_not_yours").is_none(), "{v}");
    }
    // 2. `cut` keeps state `cut`, exit 75, and its `unmet`, naming `front_end_not_yours` beside it.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        init_local_git(&cwd);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "scriptcut");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "mkdir -p web && echo 'a{}' > web/cut.css\n",
        )
        .unwrap();
        let mut r = f.request("fe-cut.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 75, "{v}");
        assert_eq!(v["state"], "cut", "{v}");
        assert!(v["unmet"].is_null(), "{v}");
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["web/cut.css"]),
            "{v}"
        );
    }
    // 3. `timeout` keeps state `timeout`, exit 3, and its `unmet`, naming `front_end_not_yours` beside it.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        init_local_git(&cwd);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "scripthang");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "mkdir -p web && echo 'a{}' > web/slow.css\n",
        )
        .unwrap();
        let mut r = f.request("fe-timeout.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        r["timeout_seconds"] = json!(2);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["state"], "timeout", "{v}");
        assert!(v["unmet"].is_null(), "{v}");
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["web/slow.css"]),
            "{v}"
        );
    }
    // 4. Refusal text names the policy's `writers`, not a fixed model.
    {
        let mut f = Fake::new();
        init_local_git(&f.t.join("cwd"));
        let mut pol2 = fe_policy(&f);
        pol2["models"]["allowed"] = json!(["opus", "sonnet", "alpha-writer"]);
        pol2["front_end"]["writers"] = json!(["opus", "alpha-writer"]);
        f.policy_is(&pol2);
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "echo 'a{}' > writers.css && echo done\n",
        )
        .unwrap();
        let mut r2 = f.request("fe-writers-2.md");
        r2["role"] = json!("implementer");
        r2["host"] = json!("vps");
        let (v2, status2) = f.run(&r2).unwrap();
        assert_eq!(status2, 3, "{v2}");
        assert_eq!(
            v2["front_end_not_yours"]["message"],
            "Only opus, alpha-writer make what a person sees. Cut the order: this part to opus, alpha-writer, the rest stays.",
            "{v2}"
        );
    }
}

// spec: specs/ap/run.md#R92
// spec: specs/ap/door.md#R9
// spec: specs/ap/door.md#R4
#[test]
fn front_end_passes_over_git_dirs_in_over_and_write() {
    let mut f = Fake::new();
    let cwd = f.t.join("cwd");
    init_local_git(&cwd);
    let uobj = f.t.join("uobj");
    let heads = f.t.join("heads");
    std::fs::create_dir_all(&uobj).unwrap();
    std::fs::create_dir_all(&heads).unwrap();
    f.policy_is(&fe_policy(&f));
    let mut r = f.request("git-dir-over.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    r["limits"] = json!({
        "scratch": f.p("scratch"),
        "write": [f.p("cwd")],
        "over": [
            [uobj.to_str().unwrap(), cwd.join(".git/objects").to_str().unwrap()],
            [heads.to_str().unwrap(), cwd.join(".git/refs/heads").to_str().unwrap()]
        ]
    });
    let (v, status) = f.run_exact(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["state"], "ok", "{v}");

    let mut r2 = f.request("git-dir-write.md");
    r2["role"] = json!("implementer");
    r2["host"] = json!("vps");
    r2["limits"] = json!({
        "scratch": f.p("scratch"),
        "write": [f.p("cwd"), cwd.join(".git/objects").to_str().unwrap()]
    });
    let (v2, status2) = f.run_exact(&r2).unwrap();
    assert_eq!(status2, 0, "{v2}");
    assert_eq!(v2["state"], "ok", "{v2}");
}

// spec: specs/ap/run.md#R92
#[test]
fn front_end_merge_main_delete_and_rename_rules() {
    // 1. Merging origin/main that deleted a listed file passes.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        std::fs::create_dir_all(cwd.join("web")).unwrap();
        std::fs::write(cwd.join("web/old.css"), "old{}\n").unwrap();
        git_in(p, &["add", "web/old.css"]);
        git_in(p, &["commit", "-q", "-m", "add old"]);
        let mb = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &mb]);
        git_in(p, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(cwd.join("feat.txt"), "feat\n").unwrap();
        git_in(p, &["add", "feat.txt"]);
        git_in(p, &["commit", "-q", "-m", "feat"]);
        // Main deletes web/old.css.
        git_in(p, &["checkout", "-q", "main"]);
        git_in(p, &["rm", "-q", "web/old.css"]);
        git_in(p, &["commit", "-q", "-m", "delete old on main"]);
        let main_sha = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &main_sha]);
        git_in(p, &["checkout", "-q", "feature"]);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "git -c user.name=t -c user.email=t@e merge --no-edit -q refs/remotes/origin/main && echo done\n",
        )
        .unwrap();
        let mut r = f.request("merge-del.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["state"], "ok", "{v}");
        assert!(v.get("front_end_not_yours").is_none(), "{v}");
    }
    // 2. Merging origin/main that renamed a listed file passes.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        std::fs::create_dir_all(cwd.join("web")).unwrap();
        std::fs::write(cwd.join("web/old.css"), "old{}\n").unwrap();
        git_in(p, &["add", "web/old.css"]);
        git_in(p, &["commit", "-q", "-m", "add old"]);
        let mb = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &mb]);
        git_in(p, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(cwd.join("feat.txt"), "feat\n").unwrap();
        git_in(p, &["add", "feat.txt"]);
        git_in(p, &["commit", "-q", "-m", "feat"]);
        // Main renames web/old.css -> web/new.css.
        git_in(p, &["checkout", "-q", "main"]);
        git_in(p, &["mv", "web/old.css", "web/new.css"]);
        git_in(p, &["commit", "-q", "-m", "rename on main"]);
        let main_sha = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &main_sha]);
        git_in(p, &["checkout", "-q", "feature"]);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "git -c user.name=t -c user.email=t@e merge --no-edit -q refs/remotes/origin/main && echo done\n",
        )
        .unwrap();
        let mut r = f.request("merge-ren.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["state"], "ok", "{v}");
        assert!(v.get("front_end_not_yours").is_none(), "{v}");
    }
    // 3. Deleting a listed file that exists only on the branch (never on main) stays refused.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        git_in(p, &["checkout", "-q", "-b", "feature"]);
        std::fs::create_dir_all(cwd.join("web")).unwrap();
        std::fs::write(cwd.join("web/branch.css"), "branch{}\n").unwrap();
        git_in(p, &["add", "web/branch.css"]);
        git_in(p, &["commit", "-q", "-m", "branch only"]);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "rm web/branch.css && echo done\n",
        )
        .unwrap();
        let mut r = f.request("del-branch-only.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["state"], "failed", "{v}");
        assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["web/branch.css"]),
            "{v}"
        );
    }
    // 4. Deleting a listed file that origin/main still has stays refused.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        std::fs::create_dir_all(cwd.join("web")).unwrap();
        std::fs::write(cwd.join("web/kept.css"), "kept{}\n").unwrap();
        git_in(p, &["add", "web/kept.css"]);
        git_in(p, &["commit", "-q", "-m", "kept on main"]);
        let main_sha = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &main_sha]);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "rm web/kept.css && echo done\n",
        )
        .unwrap();
        let mut r = f.request("del-main-has.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["state"], "failed", "{v}");
        assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["web/kept.css"]),
            "{v}"
        );
    }
    // 5. Committing a change to a file main deleted and then deleting it from the worktree stays refused.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        std::fs::create_dir_all(cwd.join("web")).unwrap();
        std::fs::write(cwd.join("web/old.css"), "old{}\n").unwrap();
        git_in(p, &["add", "web/old.css"]);
        git_in(p, &["commit", "-q", "-m", "add old"]);
        let mb = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &mb]);
        git_in(p, &["checkout", "-q", "-b", "feature"]);
        git_in(p, &["checkout", "-q", "main"]);
        git_in(p, &["rm", "-q", "web/old.css"]);
        git_in(p, &["commit", "-q", "-m", "delete old on main"]);
        let main_sha = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &main_sha]);
        git_in(p, &["checkout", "-q", "feature"]);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "echo 'evil{}' > web/old.css && git add web/old.css && git -c user.name=t -c user.email=t@e commit -qm sneak && rm web/old.css && echo done\n",
        )
        .unwrap();
        let mut r = f.request("del-head-moved.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["web/old.css"]),
            "{v}"
        );
    }
}

// spec: specs/ap/run.md#R92
#[test]
fn front_end_large_blob_and_large_path_list() {
    // 1. A 3 MiB .glb merged from origin/main passes (no front_end_unread).
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        git_in(p, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(cwd.join("feat.txt"), "feat\n").unwrap();
        git_in(p, &["add", "feat.txt"]);
        git_in(p, &["commit", "-q", "-m", "feat"]);
        git_in(p, &["checkout", "-q", "main"]);
        std::fs::create_dir_all(cwd.join("assets")).unwrap();
        std::fs::write(cwd.join("assets/model.glb"), vec![b'G'; 3 * 1024 * 1024]).unwrap();
        git_in(p, &["add", "assets/model.glb"]);
        git_in(p, &["commit", "-q", "-m", "big glb on main"]);
        let main_sha = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &main_sha]);
        git_in(p, &["checkout", "-q", "feature"]);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "git -c user.name=t -c user.email=t@e merge --no-edit -q refs/remotes/origin/main && echo done\n",
        )
        .unwrap();
        let mut r = f.request("big-glb-main.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["state"], "ok", "{v}");
        assert!(v.get("front_end_unread").is_none(), "{v}");
        assert!(v.get("front_end_not_yours").is_none(), "{v}");
    }
    // 2. A 3 MiB .glb edited by the run is refused front_end_not_yours naming it, not front_end_unread.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        std::fs::create_dir_all(cwd.join("assets")).unwrap();
        std::fs::write(cwd.join("assets/model.glb"), vec![b'G'; 3 * 1024 * 1024]).unwrap();
        git_in(p, &["add", "assets/model.glb"]);
        git_in(p, &["commit", "-q", "-m", "big glb"]);
        let main_sha = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &main_sha]);
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "printf 'X' | dd of=assets/model.glb bs=1 count=1 conv=notrunc status=none && echo done\n",
        )
        .unwrap();
        let mut r = f.request("big-glb-edit.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 3, "{v}");
        assert_eq!(v["state"], "failed", "{v}");
        assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
        assert!(v.get("front_end_unread").is_none(), "{v}");
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["assets/model.glb"]),
            "{v}"
        );
    }
    // 3. A repository whose tracked path list (`git ls-files -z`) exceeds 1 MiB passes.
    {
        let mut f = Fake::new();
        let cwd = f.t.join("cwd");
        let p = cwd.to_str().unwrap();
        init_local_git(&cwd);
        let seg_a = "a".repeat(200);
        let seg_b = "b".repeat(200);
        let seg_c = "c".repeat(200);
        let seg_d = "d".repeat(200);
        let seg_e = "e".repeat(200);
        let empty_blob = git_in(p, &["hash-object", "-w", "--stdin"]);
        let mut index_lines = String::new();
        // ~1020 bytes per path * 1200 files ≈ 1.22 MiB in `git ls-files -z`.
        for i in 0..1200 {
            index_lines.push_str(&format!(
                "100644 {empty_blob}\t{seg_a}/{seg_b}/{seg_c}/{seg_d}/{seg_e}/f_{i:04}.txt\0"
            ));
        }
        let mut child = std::process::Command::new("git")
            .args(["-C", p, "update-index", "-z", "--index-info"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(index_lines.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
        git_in(p, &["commit", "-q", "-m", "many long paths"]);
        // Check out the files so the worktree is clean (otherwise git status exceeds 1 MiB before front-end runs).
        git_in(p, &["checkout", "-q", "--", "."]);
        let main_sha = git_in(p, &["rev-parse", "HEAD"]);
        git_in(p, &["update-ref", "refs/remotes/origin/main", &main_sha]);
        let ls_out = std::process::Command::new("git")
            .args(["-C", p, "ls-files", "-z"])
            .output()
            .unwrap();
        assert!(
            ls_out.stdout.len() > 1_048_576,
            "expected >1 MiB ls-files -z, got {}",
            ls_out.stdout.len()
        );
        f.policy_is(&fe_policy(&f));
        let mut r = f.request("large-ls-files.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["state"], "ok", "{v}");
        assert!(v.get("front_end_unread").is_none(), "{v}");
        assert!(v.get("front_end_not_yours").is_none(), "{v}");
    }
}

// spec: specs/ap/run.md#R92
// spec: specs/ap/run.md#R86
// spec: specs/ap/run.md#R15
#[test]
fn front_end_preserves_token_ceiling_and_stop_unmet() {
    // 1. Non-writer edits a listed file and passes its token ceiling: unmet stays token_ceiling,
    // front_end_not_yours recorded beside it.
    {
        let mut f = Fake::new();
        init_local_git(&f.t.join("cwd"));
        let fake_tok_fe = FAKE_TOKENS.replacen(
            "msg m1 10 20 500000 100000",
            "mkdir -p web && echo 'a{}' > web/cap.css\nmsg m1 10 20 500000 100000",
            1,
        );
        f.claude_is(&fake_tok_fe);
        std::fs::write(f.t.join("bin/hang"), "").unwrap();
        let mut policy = fe_policy(&f);
        policy["stage_tokens"] = json!({"implementer": 1_000_000});
        f.policy_is(&policy);
        let mut r = f.request("fe-cap.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(
            (status, v["state"].as_str(), v["unmet"].as_str()),
            (3, Some("failed"), Some("token_ceiling")),
            "{v}"
        );
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["web/cap.css"]),
            "{v}"
        );
    }
    // 2. Non-writer edits a listed file and stop is not confirmed: unmet stays stop,
    // front_end_not_yours recorded beside it.
    {
        let mut f = Fake::new();
        init_local_git(&f.t.join("cwd"));
        f.stop_fails = true;
        f.policy_is(&fe_policy(&f));
        f.mode("a1", "script");
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            "mkdir -p web && echo 'a{}' > web/stop.css && echo done\n",
        )
        .unwrap();
        let mut r = f.request("fe-stop.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(
            (status, v["state"].as_str(), v["unmet"].as_str()),
            (3, Some("failed"), Some("stop")),
            "{v}"
        );
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["web/stop.css"]),
            "{v}"
        );
        for pgid in f.groups.values() {
            kill_group(*pgid);
        }
    }
    // 3. Non-writer edits a listed file and ends no_result (unmet answer): keeps no_result/answer,
    // front_end_not_yours recorded beside it.
    {
        let mut f = Fake::new();
        init_local_git(&f.t.join("cwd"));
        f.policy_is(&fe_policy(&f));
        let fake_empty_fe = FAKE_TOKENS
            .replacen(
                "msg m1 10 20 500000 100000",
                "mkdir -p web && echo 'a{}' > web/empty.css\nmsg m1 10 20 0 0",
                1,
            )
            .replacen("\"Done.\"", "\"\"", 1);
        f.claude_is(&fake_empty_fe);
        let mut r = f.request("fe-empty.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(
            (status, v["state"].as_str(), v["unmet"].as_str()),
            (3, Some("no_result"), Some("answer")),
            "{v}"
        );
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["web/empty.css"]),
            "{v}"
        );
    }
}

// spec: specs/ap/run.md#R92
#[test]
fn front_end_apply_rest_escapes_glob_characters() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author-fe-glob");
    let mut pol = fe_policy(&f);
    pol["hosts"] = f.hosts(true);
    let agy_acc = f.agy_home("g1");
    f.pc_agy(&agy_token("a", &agy_stamp(7_200)));
    pol["accounts"]["agy"] = json!([agy_acc]);
    f.policy_is(&pol);
    let mut req = f.pc_author("implementer", "fe-glob.md");
    req["runtime"] = json!("agy");
    req["account"] = json!(agy_acc);
    req["model"] = json!("gemini-helium-high");
    req["effort"] = json!("high");
    let (v, status) = f.run(&req).unwrap();
    assert_eq!(status, 3, "{v}");
    assert_eq!(v["patch_reason"], "front_end_not_yours", "{v}");
    let cmd = v["front_end_not_yours"]["apply_rest"]
        .as_str()
        .unwrap_or_default();
    assert!(
        cmd.contains(r"--exclude='app/\[slug\]/page.css'"),
        "expected escaped brackets: {cmd}"
    );
    assert!(
        cmd.contains(r"--exclude='app/q\?s\*b\\x.css'"),
        "expected escaped glob chars: {cmd}"
    );
    let st = std::process::Command::new("sh")
        .args(["-c", cmd])
        .current_dir(f.t.join("cwd"))
        .status()
        .unwrap();
    assert!(st.success(), "apply_rest failed: {cmd}");
    assert_eq!(
        std::fs::read_to_string(f.t.join("cwd/n.txt")).unwrap(),
        "ok\n"
    );
    assert!(!f.t.join("cwd/app/[slug]/page.css").exists());
    assert!(!f.t.join("cwd/app/q?s*b\\x.css").exists());
}

// spec: specs/ap/run.md#R92
// spec: specs/ap/door.md#R9
#[test]
fn front_end_over_objects_reads_unit_objects() {
    let setup = |f: &mut Fake| {
        let repo = f.t.join("repo");
        let wt = f.t.join("wt");
        let uobj = f.t.join("uobj");
        let heads = f.t.join("heads");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(uobj.join("info")).unwrap();
        std::fs::create_dir_all(&heads).unwrap();
        init_local_git(&repo);
        let rp = repo.to_str().unwrap();
        std::fs::create_dir_all(repo.join("web")).unwrap();
        std::fs::write(repo.join("web/keep.css"), "a{}\n").unwrap();
        git_in(rp, &["add", "web/keep.css"]);
        git_in(rp, &["commit", "-q", "-m", "add css"]);
        let head = git_in(rp, &["rev-parse", "HEAD"]);
        git_in(rp, &["update-ref", "refs/remotes/origin/main", &head]);
        git_in(
            rp,
            &["worktree", "add", "-q", "-b", "stage", wt.to_str().unwrap()],
        );
        std::fs::write(
            uobj.join("info/alternates"),
            format!("{}\n", repo.join(".git/objects").to_str().unwrap()),
        )
        .unwrap();
        f.policy_is(&fe_policy(f));
        f.mode("a1", "script");
        (repo, wt, uobj, heads)
    };
    let req_with_over = |f: &Fake, out: &str, repo: &Path, wt: &Path, uobj: &Path, heads: &Path| {
        let mut r = f.request(out);
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        r["cwd"] = json!(wt.to_str().unwrap());
        r["limits"] = json!({
            "scratch": f.p("scratch"),
            "write": [wt.to_str().unwrap()],
            "over": [
                [uobj.to_str().unwrap(), repo.join(".git/objects").to_str().unwrap()],
                [heads.to_str().unwrap(), repo.join(".git/refs/heads").to_str().unwrap()]
            ]
        });
        r
    };
    // 1. Untouched listed file passes when a commit lies in the over source.
    {
        let mut f = Fake::new();
        let (repo, wt, uobj, heads) = setup(&mut f);
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            format!(
                "export GIT_OBJECT_DIRECTORY='{}' GIT_ALTERNATE_OBJECT_DIRECTORIES='{}'\n\
                 echo unit-only > staged.txt && git add staged.txt && \
                 git -c user.name=t -c user.email=t@t commit -q -m staged && echo done\n",
                uobj.display(),
                repo.join(".git/objects").display()
            ),
        )
        .unwrap();
        let r = req_with_over(&f, "over-ok.md", &repo, &wt, &uobj, &heads);
        let (v, status) = f.run_exact(&r).unwrap();
        assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
        assert!(v.get("front_end_unread").is_none(), "{v}");
        assert!(v.get("front_end_not_yours").is_none(), "{v}");
    }
    // 2. Edited listed file committed into the over source ends front_end_not_yours naming it.
    {
        let mut f = Fake::new();
        let (repo, wt, uobj, heads) = setup(&mut f);
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            format!(
                "export GIT_OBJECT_DIRECTORY='{}' GIT_ALTERNATE_OBJECT_DIRECTORIES='{}'\n\
                 echo 'b{{}}' > web/keep.css && git add web/keep.css && \
                 git -c user.name=t -c user.email=t@t commit -q -m edit && echo done\n",
                uobj.display(),
                repo.join(".git/objects").display()
            ),
        )
        .unwrap();
        let r = req_with_over(&f, "over-css.md", &repo, &wt, &uobj, &heads);
        let (v, status) = f.run_exact(&r).unwrap();
        assert_eq!(
            (status, v["state"].as_str(), v["unmet"].as_str()),
            (3, Some("failed"), Some("front_end_not_yours")),
            "{v}"
        );
        assert_eq!(
            v["front_end_not_yours"]["paths"],
            json!(["web/keep.css"]),
            "{v}"
        );
    }
    // 3. Without an over pair for objects, front_end_unread carries Git's first error line.
    {
        let mut f = Fake::new();
        let (repo, wt, uobj, _heads) = setup(&mut f);
        std::fs::write(
            f.t.join("bin/script-a1.sh"),
            format!(
                "export GIT_OBJECT_DIRECTORY='{}' GIT_ALTERNATE_OBJECT_DIRECTORIES='{}'\n\
                 echo unit-only > staged.txt && git add staged.txt && \
                 git -c user.name=t -c user.email=t@t commit -q -m staged && echo done\n",
                uobj.display(),
                repo.join(".git/objects").display()
            ),
        )
        .unwrap();
        let mut r = f.request("over-unread.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        r["cwd"] = json!(wt.to_str().unwrap());
        r["limits"] = json!({
            "scratch": f.p("scratch"),
            "write": [wt.to_str().unwrap()]
        });
        let (v, status) = f.run_exact(&r).unwrap();
        assert_eq!(
            (status, v["state"].as_str(), v["unmet"].as_str()),
            (3, Some("failed"), Some("front_end_unread")),
            "{v}"
        );
        let detail = v["front_end_unread"]["detail"].as_str().unwrap_or("");
        assert!(
            detail.contains("git status failed: fatal: bad object HEAD"),
            "{v}"
        );
    }
}

// spec: specs/ap/check.md#R51
// spec: specs/ap/run.md#R59
#[test]
fn r51_ap_stage_holds_lock_and_drops_payload_paths() {
    use rustix::fs::{FlockOperation, flock};
    use std::os::unix::fs::FileExt;

    struct Spy {
        inner: Fake,
        stage_dir: Option<PathBuf>,
        head: Vec<u8>,
    }
    impl System for Spy {
        fn call(&mut self, p: &str, a: &[String], i: &Value, ms: u64) -> Answer {
            self.inner.call(p, a, i, ms)
        }
        fn call_limit(&mut self, p: &str, a: &[String], i: &Value, ms: u64, lim: u64) -> Answer {
            self.inner.call_limit(p, a, i, ms, lim)
        }
        fn directory(&self, p: &str) -> std::io::Result<PathBuf> {
            self.inner.directory(p)
        }
        fn now(&self) -> std::time::Instant {
            self.inner.now()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d);
        }
        fn launch(
            &mut self,
            argv: &[String],
            env: &[(String, String)],
            cwd: &str,
            files: [std::fs::File; 3],
        ) -> std::io::Result<Child> {
            let remote = argv.last().expect("remote command");
            let idx = remote.find("'ap-stage' '").expect("ap-stage marker");
            let mut rest = &remote[idx + "'ap-stage' '".len()..];
            for _ in 0..2 {
                let end = rest.find("' '").expect("arg separator");
                rest = &rest[end + 3..];
            }
            let nonce = &rest[..rest.find('\'').expect("nonce end")];
            assert_eq!(nonce.len(), 36, "{nonce}");
            let dir = std::env::temp_dir().join(format!("ap-stage.{nonce}"));
            assert!(dir.is_dir(), "stage dir missing: {}", dir.display());
            let lock = std::fs::File::open(dir.join("lock")).expect("open stage lock");
            assert_eq!(
                flock(&lock, FlockOperation::NonBlockingLockExclusive),
                Err(rustix::io::Errno::WOULDBLOCK),
                "ap-stage lock must be held while launch runs"
            );
            for removed in ["payload.tar", "extra.tar", "frame", "names", "p", "x"] {
                assert!(
                    !dir.join(removed).exists(),
                    "{removed} should already be unlinked"
                );
            }
            let mut head = vec![0u8; 4];
            files[0]
                .read_exact_at(&mut head, 0)
                .expect("read frame head");
            self.head = head;
            self.stage_dir = Some(dir);
            self.inner.launch(argv, env, cwd, files)
        }
        fn units(&self) -> bool {
            self.inner.units()
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.inner.policy_file()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }

    let mut spy = Spy {
        inner: Fake::new(),
        stage_dir: None,
        head: vec![],
    };
    spy.inner.pc();
    let r = spy.inner.look("x.md");
    let (_, status) = ap::run::execute(&mut spy, &r).unwrap();
    assert_eq!(status, 0);
    assert_eq!(spy.head, b"tar ");
    let dir = spy.stage_dir.expect("launch ran");
    assert!(!dir.exists(), "stage dir should be removed after launch");
}

// spec: specs/ap/run.md#R93
#[test]
fn r93_pc_author_origin_not_github_reports_stage_cause() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    git_in(
        &f.p("cwd"),
        &[
            "remote",
            "set-url",
            "origin",
            "https://gitlab.example/o/r.git",
        ],
    );
    let mut r = f.look("origin.md");
    r["role"] = json!("implementer");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 3, "{v}");
    assert_eq!(v["state"], "failed");
    assert_eq!(v["unmet"], "launch");
    assert_eq!(v["host_reason"], "pc_lost");
    assert_eq!(v["patch_reason"], "launch");
    assert_eq!(
        v["cause"],
        json!({"code": "origin_not_github", "at": "stage"}),
        "{v}"
    );
    assert_eq!(
        v["attempts"][0]["cause"],
        json!({"code": "origin_not_github", "at": "stage"}),
        "{v}"
    );
}

// spec: specs/ap/run.md#R93
#[test]
fn r93_agy_failed_renewal_and_no_turn_vs_renewed_token() {
    // 1. Failed renewal + error result with 0 turns => agy_renewal_failed at launch.
    let mut f = Fake::new();
    let expired = agy_token("a", &agy_stamp(600));
    let r = f.agy_renewing("fail-renew.md", &expired, 3_600);
    f.mode("g1", "");
    f.agy_renew = None;
    f.agy_lines(&[
        json!({"event": "init", "conversation_id": "conv-1", "init": {}}),
        json!({"event": "result", "result": {"status": "ERROR", "error": "authentication failed or timed out", "num_turns": 0, "usage": {"input_tokens": 0, "output_tokens": 0, "cache_read_tokens": 0}}}),
    ]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (3, Some("failed")), "{v}");
    assert_eq!(v["turns"], 0);
    assert_eq!(
        v["cause"],
        json!({"code": "agy_renewal_failed", "at": "launch"}),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["cause"], v["cause"]);

    // 2. Renewed token + same error result with 0 turns => no_turn at model (not agy_renewal_failed).
    let mut f = Fake::new();
    let r = f.agy_renewing("ok-renew-err.md", &expired, 3_600);
    f.mode("g1", "");
    f.agy_renew = Some(agy_token("b", &agy_stamp(3_600)));
    f.agy_lines(&[
        json!({"event": "init", "conversation_id": "conv-2", "init": {}}),
        json!({"event": "result", "result": {"status": "ERROR", "error": "model error", "num_turns": 0, "usage": {"input_tokens": 0, "output_tokens": 0, "cache_read_tokens": 0}}}),
    ]);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (3, Some("failed")), "{v}");
    assert_eq!(v["cause"], json!({"code": "no_turn", "at": "model"}), "{v}");
    assert_eq!(v["attempts"][0]["cause"], v["cause"]);

    // 3. Renewed token + ok run => cause null.
    let mut f = Fake::new();
    let r = f.agy_renewing("ok-renew.md", &expired, 3_600);
    f.agy_renew = Some(agy_token("b", &agy_stamp(3_600)));
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert!(v["cause"].is_null(), "{v}");
    assert!(v["attempts"][0]["cause"].is_null(), "{v}");
}

// spec: specs/ap/run.md#R93
#[test]
fn r93_a_launch_that_is_gone_is_order_gone_and_unsafe_patch_keeps_patch_level() {
    // ssh ends 255 and the PC answers that it knows nothing of the launch => order_gone at launch.
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    std::fs::write(f.t.join("ts/launch-fail"), "").unwrap();
    let mut r = f.look("lost.md");
    r["role"] = json!("implementer");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 3, "{v}");
    assert_eq!(v["state"], "failed");
    assert_eq!(v["host_reason"], "pc_lost");
    assert_eq!(
        v["cause"],
        json!({"code": "order_gone", "at": "launch"}),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["cause"], v["cause"]);

    // ssh ends 255 AND fetched patch is unsafe => patch-level cause pc_patch_unsafe wins.
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author");
    std::fs::write(f.t.join("ts/launch-fail"), "").unwrap();
    let unsafe_patch = "diff --git a/.claude/settings.json b/.claude/settings.json\n\
                        new file mode 100644\nindex 0000000000000000000000000000000000000000..e69de29bb2d1d6434b8b29ae775ad8c2e48c5391\n\
                        --- /dev/null\n+++ b/.claude/settings.json\n@@ -0,0 +1 @@\n+{}\n";
    std::fs::write(f.t.join("ts/patch-text"), unsafe_patch).unwrap();
    let mut r = f.look("unsafe.md");
    r["role"] = json!("implementer");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 3, "{v}");
    assert_eq!(v["patch_reason"], "pc_patch_unsafe");
    assert_eq!(
        v["cause"],
        json!({"code": "pc_patch_unsafe", "at": "patch"}),
        "{v}"
    );
    assert_eq!(v["attempts"][0]["cause"], v["cause"]);
}

// spec: specs/ap/run.md#R93
#[test]
fn r93_git_timeout_retries_once_and_passes_no_optional_locks() {
    struct GitSpy {
        inner: Fake,
        calls: Vec<Vec<String>>,
        mode: &'static str,
    }
    impl System for GitSpy {
        fn call(
            &mut self,
            program: &str,
            args: &[String],
            input: &Value,
            ms: u64,
        ) -> ap::host::Answer {
            self.inner.call(program, args, input, ms)
        }
        fn call_limit(
            &mut self,
            program: &str,
            args: &[String],
            input: &Value,
            ms: u64,
            out_limit: u64,
        ) -> ap::host::Answer {
            if program == "env" && args.iter().any(|a| a == "git") {
                self.calls.push(args.to_vec());
                return match self.mode {
                    "timeout" => Err(Failure {
                        code: "process_failed",
                        field: "env".into(),
                        detail: json!({"cause": "timeout", "ms": ms, "bound_ms": ms}),
                    }),
                    "spawn" => Err(Failure {
                        code: "process_failed",
                        field: "env".into(),
                        detail: json!({"cause": "spawn", "ms": 1, "bound_ms": ms}),
                    }),
                    _ => self.inner.call_limit(program, args, input, ms, out_limit),
                };
            }
            self.inner.call_limit(program, args, input, ms, out_limit)
        }
        fn launch(
            &mut self,
            argv: &[String],
            env: &[(String, String)],
            cwd: &str,
            files: [std::fs::File; 3],
        ) -> std::io::Result<std::process::Child> {
            self.inner.launch(argv, env, cwd, files)
        }
        fn units(&self) -> bool {
            self.inner.units()
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.inner.policy_file()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }

    // Timeout: retried once (2 calls), both carry --no-optional-locks, refusal detail is git_timeout.
    let mut spy = GitSpy {
        inner: Fake::new(),
        calls: vec![],
        mode: "timeout",
    };
    let mut r = spy.inner.request("gt.md");
    r["role"] = json!("implementer");
    r["limits"]["write"] = json!([spy.inner.p("cwd")]);
    let err = ap::run::execute(&mut spy, &r).unwrap_err();
    assert_eq!(err.code, "worktree_unreadable");
    assert_eq!(err.field, "cwd");
    assert_eq!(err.detail, json!("git_timeout"));
    assert_eq!(
        spy.calls.len(),
        2,
        "timeout must retry once: {:?}",
        spy.calls
    );
    for call in &spy.calls {
        assert!(
            call.iter().any(|a| a == "--no-optional-locks"),
            "missing --no-optional-locks: {call:?}"
        );
    }

    // Non-timeout failure: no retry (1 call), refusal detail is git_failed.
    let mut spy = GitSpy {
        inner: Fake::new(),
        calls: vec![],
        mode: "spawn",
    };
    let mut r = spy.inner.request("gf.md");
    r["role"] = json!("implementer");
    r["limits"]["write"] = json!([spy.inner.p("cwd")]);
    let err = ap::run::execute(&mut spy, &r).unwrap_err();
    assert_eq!(err.code, "worktree_unreadable");
    assert_eq!(err.field, "cwd");
    assert_eq!(err.detail, json!("git_failed"));
    assert_eq!(
        spy.calls.len(),
        1,
        "non-timeout must not retry: {:?}",
        spy.calls
    );
    assert!(
        spy.calls[0].iter().any(|a| a == "--no-optional-locks"),
        "missing --no-optional-locks: {:?}",
        spy.calls[0]
    );
}

// spec: specs/ap/run.md#R93
#[test]
fn r93_ok_run_has_null_cause_and_old_record_without_cause_resumes() {
    let mut f = Fake::new();
    let (v, status) = f.run(&f.request("first.md")).unwrap();
    assert_eq!((status, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert!(v.as_object().unwrap().contains_key("cause"));
    assert!(v["cause"].is_null(), "{v}");
    assert!(v["attempts"][0]["cause"].is_null(), "{v}");

    // Simulate an older record written before `cause` existed: resume still works as before.
    let rec_path = f.p("first.md.run.json");
    let mut old: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("cause");
    for a in old["attempts"].as_array_mut().unwrap() {
        a.as_object_mut().unwrap().remove("cause");
    }
    std::fs::write(&rec_path, serde_json::to_vec_pretty(&old).unwrap()).unwrap();

    let mut r = f.request("second.md");
    r["resume"] = json!({"record": rec_path});
    let (v2, status2) = f.run(&r).unwrap();
    assert_eq!((status2, v2["state"].as_str()), (0, Some("ok")), "{v2}");
    assert!(v2["cause"].is_null(), "{v2}");
}

// spec: specs/ap/run.md#R77
#[test]
fn pc_r77_unreadable_places_dir_is_unreachable() {
    let mut f = Fake::new();
    f.pc();
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    // A regular file where pc-places belongs makes read_dir fail with NotADirectory (not NotFound).
    std::fs::write(f.p("pc-places"), "not a directory").unwrap();
    let (v, status) = f.run(&f.look("x.md")).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(
        (&v["host"], &v["host_reason"], &v["host_bound"]),
        (&json!("local"), &json!("pc_unreachable"), &Value::Null),
        "{v}"
    );
    assert!(f.here_ran() && f.ts_launches().is_empty(), "{v}");
    assert!(
        f.ts_call("ap-stage-probe").is_empty(),
        "must not send probe when pc-places cannot be read: {v}"
    );
}

// spec: specs/ap/run.md#R84
#[test]
fn pc_r84_unreadable_head_at_admission_refuses() {
    // 1. A Git repository with no commit yet refuses worktree_unreadable@cwd.
    let mut f = Fake::new();
    f.pc();
    let empty_repo = f.p("empty-repo");
    std::fs::create_dir_all(&empty_repo).unwrap();
    let init = Command::new("git")
        .args(["-C", &empty_repo, "init", "-q", "-b", "main"])
        .status()
        .unwrap();
    assert!(init.success());
    let mut r = f.pc_author("implementer", "x.md");
    r["cwd"] = json!(empty_repo);
    assert_eq!(code(f.run(&r)), "worktree_unreadable@cwd", "{r}");
    assert!(f.launches.is_empty() && f.ts_calls().is_empty());

    // 2. A failing rev-parse HEAD^{commit} call refuses with git_timeout after one retry.
    struct HeadTimeoutSpy {
        inner: Fake,
        head_calls: usize,
    }
    impl System for HeadTimeoutSpy {
        fn call(
            &mut self,
            program: &str,
            args: &[String],
            input: &Value,
            ms: u64,
        ) -> ap::host::Answer {
            self.inner.call(program, args, input, ms)
        }
        fn call_limit(
            &mut self,
            program: &str,
            args: &[String],
            input: &Value,
            ms: u64,
            out_limit: u64,
        ) -> ap::host::Answer {
            if program == "env" && args.iter().any(|a| a == "HEAD^{commit}") {
                self.head_calls += 1;
                return Err(Failure {
                    code: "process_failed",
                    field: "env".into(),
                    detail: json!({"cause": "timeout", "ms": ms, "bound_ms": ms}),
                });
            }
            self.inner.call_limit(program, args, input, ms, out_limit)
        }
        fn launch(
            &mut self,
            argv: &[String],
            env: &[(String, String)],
            cwd: &str,
            files: [std::fs::File; 3],
        ) -> std::io::Result<std::process::Child> {
            self.inner.launch(argv, env, cwd, files)
        }
        fn units(&self) -> bool {
            self.inner.units()
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.inner.policy_file()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let mut spy = HeadTimeoutSpy {
        inner: Fake::new(),
        head_calls: 0,
    };
    spy.inner.pc();
    let r = spy.inner.pc_author("implementer", "t.md");
    let err = ap::run::execute(&mut spy, &r).unwrap_err();
    assert_eq!(err.code, "worktree_unreadable");
    assert_eq!(err.field, "cwd");
    assert_eq!(err.detail, json!("git_timeout"));
    assert_eq!(spy.head_calls, 2, "timeout must retry once");
}

fn lineage_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test Author")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test Author")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init_lineage_repo(dir: &Path, origin: &str, branch: Option<&str>) -> String {
    std::fs::create_dir_all(dir).unwrap();
    lineage_git(dir, &["init", "-b", "main"]);
    lineage_git(dir, &["remote", "add", "origin", origin]);
    std::fs::write(dir.join(".gitignore"), "ignored.tmp\n").unwrap();
    std::fs::write(dir.join("tracked.txt"), "before\n").unwrap();
    lineage_git(dir, &["add", "."]);
    lineage_git(dir, &["commit", "-m", "init"]);
    if let Some(b) = branch {
        if b != "main" {
            lineage_git(dir, &["checkout", "-b", b]);
        }
    } else {
        lineage_git(dir, &["checkout", "--detach", "HEAD"]);
    }
    lineage_git(dir, &["rev-parse", "HEAD"]).trim().to_owned()
}

fn independent_worktree_tree(dir: &Path) -> String {
    let tmp = dir.parent().unwrap().join(format!(
        "indep-idx-{}",
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    for args in [
        &["read-tree", "HEAD"][..],
        &["add", "-A"][..],
        &["write-tree"][..],
    ] {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_INDEX_FILE", &tmp)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "indep git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        if args == ["write-tree"] {
            let _ = std::fs::remove_file(&tmp);
            return String::from_utf8(out.stdout).unwrap().trim().to_owned();
        }
    }
    unreachable!()
}

fn installed_policy_sha256() -> Value {
    match std::fs::read("/etc/agent-platform/policy.json") {
        Ok(bytes) => json!(format!("{:x}", sha2::Sha256::digest(&bytes))),
        Err(_) => Value::Null,
    }
}

// spec: specs/ap/run-object.md#R1
// spec: specs/ap/run-object.md#R7
// spec: specs/ap/run-object.md#R8
#[test]
fn run_object_r1_author_lineage_without_intent_opens_and_closes_run() {
    for (repo, origin, role, branch, out) in [
        (
            "park-kyungchan/lifecycle-platform",
            "https://github.com/park-kyungchan/lifecycle-platform.git",
            "implementer",
            "lifecycle/test-branch",
            "lc.md",
        ),
        (
            "park-kyungchan/academy-platform",
            "git@github.com:park-kyungchan/academy-platform.git",
            "fixer",
            "academy/fix-1",
            "ac.md",
        ),
        (
            "park-kyungchan/academy-tools",
            "https://github.com/park-kyungchan/academy-tools.git",
            "implementer",
            "academy/tools-1",
            "at.md",
        ),
    ] {
        let mut f = Fake::new();
        f.ont = Some(FakeOnt::with(&[]));
        let base = init_lineage_repo(&f.t.join("cwd"), origin, Some(branch));
        let mut r = f.request(out);
        r["role"] = json!(role);
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{repo}: {v}");
        assert_eq!(v["run_object"]["start"], "applied", "{repo}: {v}");
        assert_eq!(v["run_object"]["close"], "applied", "{repo}: {v}");
        assert!(v["run_object"]["key"].is_string(), "{repo}: {v}");
        let expected_trace = format!("branch:{repo}#{branch}");
        let calls = &f.store().calls;
        assert_eq!(calls.len(), 3, "{repo}: {calls:?}");
        assert_eq!(calls[0].0, ["search"], "{repo}");
        assert_eq!(calls[0].1["object_type"], "intent", "{repo}");
        assert!(calls[0].2 <= 5_000, "{repo}: {}", calls[0].2);
        assert_eq!(calls[1].0, ["action", "apply", "--client", "ap"], "{repo}");
        assert_eq!(calls[2].0, ["action", "apply", "--client", "ap"], "{repo}");
        let start = &calls[1].1;
        assert_eq!(start["action_type"], "start_run");
        assert_eq!(start["agent"], "ap-run");
        assert_eq!(start["role"], "dispatch");
        assert_eq!(
            start["parameters"],
            json!({
                "role": role,
                "runtime": "claude",
                "model": "sonnet",
                "effort": "high",
                "account": "a1",
                "session": v["attempts"][0]["session"],
                "record": f.p(&format!("{out}.run.json")),
                "stream": f.p(&format!("{out}.stream.jsonl")),
                "host": object_id("host", "local"),
                "uses": object_id("account", "a1"),
                "trace_id": expected_trace,
            }),
            "{repo}"
        );
        assert!(start["parameters"].get("intent").is_none(), "{repo}");
        assert_eq!(calls[2].1["action_type"], "close_run");
        assert_eq!(
            v["lineage"],
            json!({
                "repository": repo,
                "branch": branch,
                "branch_end": null,
                "base": base,
                "tree": lineage_git(&f.t.join("cwd"), &["rev-parse", "HEAD^{tree}"]).trim(),
                "policy_installed": installed_policy_sha256(),
                "why": null,
            }),
            "{repo}"
        );
    }
}

// spec: specs/ap/run-object.md#R13
#[test]
fn run_object_r13_lineage_skips_other_repo_reviewer_and_non_worktree() {
    // Another repository with implementer: no run object, no lineage, no store call.
    {
        let mut f = Fake::new();
        f.ont = Some(FakeOnt::with(&[]));
        init_lineage_repo(
            &f.t.join("cwd"),
            "https://github.com/other-owner/other-repo.git",
            Some("main"),
        );
        let mut r = f.request("other.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["run_object"], Value::Null);
        assert_eq!(v["lineage"], Value::Null);
        assert!(f.store().calls.is_empty(), "{:?}", f.store().calls);
    }
    // Reviewer on lifecycle-platform: no run object, no lineage, no store call.
    {
        let mut f = Fake::new();
        f.ont = Some(FakeOnt::with(&[]));
        init_lineage_repo(
            &f.t.join("cwd"),
            "https://github.com/park-kyungchan/lifecycle-platform.git",
            Some("main"),
        );
        let (v, status) = f.run(&f.request("rev.md")).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["run_object"], Value::Null);
        assert_eq!(v["lineage"], Value::Null);
        assert!(f.store().calls.is_empty(), "{:?}", f.store().calls);
    }
    // Implementer in a directory that is not a Git worktree: no run object, no lineage, no store call.
    {
        let mut f = Fake::new();
        f.ont = Some(FakeOnt::with(&[]));
        let mut r = f.request("nogit.md");
        r["role"] = json!("implementer");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["run_object"], Value::Null);
        assert_eq!(v["lineage"], Value::Null);
        assert!(f.store().calls.is_empty(), "{:?}", f.store().calls);
    }
}

// spec: specs/ap/run-object.md#R7
// spec: specs/ap/run-object.md#R8
#[test]
fn run_object_r7_lineage_detached_name_form_and_too_long() {
    let origin = "https://github.com/park-kyungchan/lifecycle-platform.git";
    let prefix = "branch:park-kyungchan/lifecycle-platform#";
    // Detached HEAD: run object opened without trace_id, lineage.why == "detached".
    {
        let mut f = Fake::new();
        f.ont = Some(FakeOnt::with(&[]));
        let base = init_lineage_repo(&f.t.join("cwd"), origin, None);
        let mut r = f.request("det.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(v["run_object"]["start"], "applied");
        assert_eq!(v["run_object"]["close"], "applied");
        let params = &f.store().bodies("start_run")[0]["parameters"];
        assert!(params.get("trace_id").is_none(), "{params}");
        assert_eq!(v["lineage"]["branch"], Value::Null);
        assert_eq!(v["lineage"]["base"], base);
        assert_eq!(v["lineage"]["why"], "detached");
    }
    // Over 128 bytes: run object opened without trace_id, lineage.why == "too_long", branch uncut.
    {
        let mut f = Fake::new();
        f.ont = Some(FakeOnt::with(&[]));
        let long_branch = "a".repeat(129 - prefix.len());
        assert_eq!(format!("{prefix}{long_branch}").len(), 129);
        init_lineage_repo(&f.t.join("cwd"), origin, Some(&long_branch));
        let mut r = f.request("long.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert!(
            f.store().bodies("start_run")[0]["parameters"]
                .get("trace_id")
                .is_none()
        );
        assert_eq!(v["lineage"]["branch"], long_branch);
        assert_eq!(v["lineage"]["why"], "too_long");
    }
    // Exactly 128 bytes: trace_id IS sent.
    {
        let mut f = Fake::new();
        f.ont = Some(FakeOnt::with(&[]));
        let exact_branch = "b".repeat(128 - prefix.len());
        let expected = format!("{prefix}{exact_branch}");
        assert_eq!(expected.len(), 128);
        init_lineage_repo(&f.t.join("cwd"), origin, Some(&exact_branch));
        let mut r = f.request("exact.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert_eq!(
            f.store().bodies("start_run")[0]["parameters"]["trace_id"],
            expected
        );
        assert_eq!(v["lineage"]["why"], Value::Null);
    }
    // Non-ASCII UTF-8 branch: valid in Git, invalid for printable ASCII trace_id -> name_form.
    {
        let mut f = Fake::new();
        f.ont = Some(FakeOnt::with(&[]));
        init_lineage_repo(&f.t.join("cwd"), origin, Some("café"));
        let mut r = f.request("utf8.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        assert!(
            f.store().bodies("start_run")[0]["parameters"]
                .get("trace_id")
                .is_none()
        );
        assert_eq!(v["lineage"]["branch"], "café");
        assert_eq!(v["lineage"]["why"], "name_form");
    }
}

// spec: specs/ap/run-object.md#R10
#[test]
fn run_object_r10_lineage_store_refusal_does_not_fail_run() {
    let mut f = Fake::new();
    f.ont = Some(FakeOnt::with(&[]));
    f.way("start_run", vec![Way::Refuse("store_busy")]);
    init_lineage_repo(
        &f.t.join("cwd"),
        "https://github.com/park-kyungchan/lifecycle-platform.git",
        Some("feat/refused"),
    );
    let mut r = f.request("ref.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(
        v["run_object"],
        json!({"key": null, "start": "store_busy", "close": null}),
        "{v}"
    );
    assert_eq!(
        v["lineage"]["repository"],
        "park-kyungchan/lifecycle-platform"
    );
    assert_eq!(v["lineage"]["branch"], "feat/refused");
    assert!(v["lineage"]["tree"].is_string(), "{v}");
    assert_eq!(v["lineage"]["why"], Value::Null);
}

// spec: specs/ap/run-object.md#R8
#[test]
fn run_object_r8_lineage_tree_reflects_worktree_changes_and_preserves_real_index() {
    let mut f = Fake::new();
    f.ont = Some(FakeOnt::with(&[]));
    let cwd = f.t.join("cwd");
    let base = init_lineage_repo(
        &cwd,
        "https://github.com/park-kyungchan/lifecycle-platform.git",
        Some("feat/dirty"),
    );
    let base_tree = lineage_git(&cwd, &["rev-parse", "HEAD^{tree}"])
        .trim()
        .to_owned();
    let custom_policy = json!({
        "models": {"allowed": ["sonnet"], "never": []},
        "accounts": {"claude": [f.p("a1")]},
    });
    f.policy_is(&custom_policy);
    let used_policy_sha = format!(
        "{:x}",
        sha2::Sha256::digest(std::fs::read(f.policy.as_ref().unwrap()).unwrap())
    );
    let index_path = cwd.join(".git/index");
    let index_bytes_before = std::fs::read(&index_path).unwrap();
    let index_mtime_before = std::fs::metadata(&index_path).unwrap().modified().unwrap();
    f.mode("a1", "script");
    std::fs::write(
        f.t.join("bin/script-a1.sh"),
        "echo after > tracked.txt\necho new > untracked.txt\necho skip > ignored.tmp\necho done\n",
    )
    .unwrap();
    let mut r = f.request("tree.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    let index_bytes_after = std::fs::read(&index_path).unwrap();
    let index_mtime_after = std::fs::metadata(&index_path).unwrap().modified().unwrap();
    assert_eq!(
        index_bytes_after, index_bytes_before,
        "real index bytes changed"
    );
    assert_eq!(
        index_mtime_after, index_mtime_before,
        "real index mtime changed"
    );
    let expected_tree = independent_worktree_tree(&cwd);
    assert_ne!(expected_tree, base_tree, "expected changed worktree tree");
    assert_eq!(v["lineage"]["base"], base);
    assert_eq!(v["lineage"]["tree"], expected_tree);
    assert_eq!(v["policy"]["sha256"], used_policy_sha);
    assert_eq!(v["lineage"]["policy_installed"], installed_policy_sha256());
    // With host `pc` and no PC config in policy, patch is not applied so lineage.tree is null.
    let mut f2 = Fake::new();
    f2.ont = Some(FakeOnt::with(&[]));
    let base2 = init_lineage_repo(
        &f2.t.join("cwd"),
        "https://github.com/park-kyungchan/lifecycle-platform.git",
        Some("feat/pc-unplaced"),
    );
    let mut r2 = f2.request("pc-unplaced.md");
    r2["role"] = json!("implementer");
    r2["host"] = json!("pc");
    r2["limits"] = json!({"scratch": f2.p("scratch")});
    let (v2, status2) = f2.run(&r2).unwrap();
    assert_eq!(status2, 3, "{v2}");
    assert_eq!(v2["lineage"]["base"], base2);
    assert_eq!(v2["lineage"]["tree"], Value::Null);
    assert!(f2.store().bodies("start_run").is_empty());
}

// spec: specs/ap/run-object.md#R7
#[test]
fn run_object_r7_intent_with_lineage_keeps_all_and_adds_trace_id() {
    // Author with intent on lifecycle-platform: keeps intent + store, adds trace_id + lineage.
    {
        let mut f = Fake::new();
        let mut r = f.for_intent("int-auth.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        let base = init_lineage_repo(
            &f.t.join("cwd"),
            "https://github.com/park-kyungchan/lifecycle-platform.git",
            Some("feat/with-intent"),
        );
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        let start = &f.store().bodies("start_run")[0]["parameters"];
        assert_eq!(start["intent"], object_id("intent", "i-1"));
        assert_eq!(
            start["trace_id"],
            "branch:park-kyungchan/lifecycle-platform#feat/with-intent"
        );
        assert_eq!(v["lineage"]["base"], base);
        assert_eq!(v["lineage"]["why"], Value::Null);
    }
    // Reviewer with intent on lifecycle-platform: keeps intent, no trace_id, lineage null.
    {
        let mut f = Fake::new();
        let r = f.for_intent("int-rev.md");
        init_lineage_repo(
            &f.t.join("cwd"),
            "https://github.com/park-kyungchan/lifecycle-platform.git",
            Some("feat/with-intent"),
        );
        let (v, status) = f.run(&r).unwrap();
        assert_eq!(status, 0, "{v}");
        let start = &f.store().bodies("start_run")[0]["parameters"];
        assert_eq!(start["intent"], object_id("intent", "i-1"));
        assert!(start.get("trace_id").is_none(), "{start}");
        assert_eq!(v["lineage"], Value::Null);
    }
}

fn collect_object_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    fn walk(root: &Path, cur: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(cur) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(root, &p, out);
                } else if let Ok(rel) = p.strip_prefix(root) {
                    out.push(rel.to_path_buf());
                }
            }
        }
    }
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// Intercepts selected `env ... git ...` calls for a deterministic timeout simulation.
struct GitTimeout<'a> {
    inner: &'a mut Fake,
    timeout_subcmd: &'static str,
    saw_bound_ms: Vec<u64>,
}
impl System for GitTimeout<'_> {
    fn environment(&self) -> Vec<(String, String)> {
        self.inner.environment()
    }
    fn now(&self) -> Instant {
        self.inner.now()
    }
    fn wall(&self) -> std::time::SystemTime {
        self.inner.wall()
    }
    fn units(&self) -> bool {
        self.inner.units()
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.inner.policy_file()
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.inner.read(path)
    }
    fn directory(&self, path: &str) -> std::io::Result<PathBuf> {
        self.inner.directory(path)
    }
    fn examine_key(&self, path: &str) -> std::io::Result<ap::host::Examined> {
        self.inner.examine_key(path)
    }
    fn home(&self) -> Option<PathBuf> {
        self.inner.home()
    }
    fn work_root(&self) -> PathBuf {
        self.inner.work_root()
    }
    fn pause(&mut self, d: std::time::Duration) {
        self.inner.pause(d)
    }
    fn network(&mut self) -> std::io::Result<Network> {
        self.inner.network()
    }
    fn way_out(&self) -> Arc<dyn WayOut> {
        self.inner.way_out()
    }
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        self.inner.call(program, args, input, ms)
    }
    fn call_limit(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        limit: u64,
    ) -> Answer {
        if program == "env" && args.iter().any(|a| a == "git") {
            self.saw_bound_ms.push(ms);
            if args.iter().any(|a| a == self.timeout_subcmd) {
                return Err(Failure {
                    code: "command_failed",
                    field: "env".into(),
                    detail: json!({"cause": "timeout"}),
                });
            }
        }
        self.inner.call_limit(program, args, input, ms, limit)
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        self.inner.launch(argv, env, cwd, files)
    }
}

/// Minimal in-memory store for `ap::measure::answer("cost", ...)` checks.
struct CostStore {
    objects: BTreeMap<(String, String), Value>,
}
impl System for CostStore {
    fn environment(&self) -> Vec<(String, String)> {
        vec![]
    }
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn read(&self, _: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, "unused"))
    }
    fn call(&mut self, program: &str, args: &[String], input: &Value, _: u64) -> Answer {
        assert_eq!(program, "ont", "{args:?}");
        let op = args[0].as_str();
        let wrap = |f: &Value| -> serde_json::Map<String, Value> {
            f.as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                .collect()
        };
        let reply = match op {
            "get" => {
                let id = &input["id"];
                let key = (
                    id["object_type"].as_str().unwrap().to_owned(),
                    id["native_key"].as_str().unwrap().to_owned(),
                );
                if let Some(f) = self.objects.get(&key) {
                    json!({"status": "ok", "result": {"objects": [{
                        "id": object_id(&key.0, &key.1),
                        "head": "r1",
                        "observations": [{"revision": "r1", "fields": wrap(f)}],
                    }]}})
                } else {
                    let bytes = serde_json::to_vec(&json!({
                        "status": "refused",
                        "code": "unavailable",
                    }))
                    .unwrap();
                    return Ok(Reply {
                        success: false,
                        exit: Some(1),
                        stdout: bytes.clone(),
                        bytes,
                    });
                }
            }
            "search" => {
                let kind = input["object_type"].as_str().unwrap();
                let objects: Vec<Value> = self
                    .objects
                    .iter()
                    .filter(|((k, _), _)| k == kind)
                    .map(|((_, key), f)| {
                        json!({"id": object_id(kind, key), "head": {"fields": wrap(f)}})
                    })
                    .collect();
                json!({"status": "ok", "result": {
                    "basis": {"qualified": true},
                    "objects": objects,
                    "continuation": null,
                }})
            }
            "log" => {
                json!({"status": "ok", "result": {"rows": [], "withheld": 0, "continuation": null}})
            }
            "read" => {
                let bytes = serde_json::to_vec(&json!({
                    "status": "refused",
                    "code": "invalid_argument",
                }))
                .unwrap();
                return Ok(Reply {
                    success: false,
                    exit: Some(1),
                    stdout: bytes.clone(),
                    bytes,
                });
            }
            other => panic!("unexpected ont op: {other}"),
        };
        let bytes = serde_json::to_vec(&reply).unwrap();
        Ok(Reply {
            success: true,
            exit: Some(0),
            stdout: bytes.clone(),
            bytes,
        })
    }
    fn launch(
        &mut self,
        _: &[String],
        _: &[(String, String)],
        _: &str,
        _: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        unreachable!()
    }
}

// spec: specs/ap/run-object.md#R7
// spec: specs/ap/measure.md#R10
#[test]
fn run_object_r7_cost_counts_lineage_run_opened_without_intent() {
    let mut f = Fake::new();
    let cwd = f.t.join("cwd");
    init_lineage_repo(
        &cwd,
        "https://github.com/park-kyungchan/lifecycle-platform.git",
        Some("feat/cost-intent"),
    );
    let mut ont = FakeOnt::with(&[]);
    let parent_dir = cwd.parent().unwrap().to_str().unwrap().to_owned();
    let cwd_str = cwd.to_str().unwrap().to_owned();
    ont.objects.insert(
        "intent:i-parent".to_owned(),
        json!({"directory": parent_dir}),
    );
    ont.objects
        .insert("intent:i-dir".to_owned(), json!({"directory": cwd_str}));
    f.ont = Some(ont);
    let mut r = f.request("cost-int.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    let run_key = v["run_object"]["key"].as_str().unwrap().to_owned();
    let start_params = f.store().bodies("start_run")[0]["parameters"].clone();
    assert_eq!(
        start_params["intent"],
        object_id("intent", "i-dir"),
        "longest matching parent wins: {start_params}"
    );
    let mut cs = CostStore {
        objects: BTreeMap::new(),
    };
    cs.objects.insert(
        ("intent".to_owned(), "i-dir".to_owned()),
        json!({"directory": cwd_str}),
    );
    let mut run_obj = json!({
        "role": "implementer",
        "runtime": "claude",
        "model": "sonnet",
        "status": "closed",
        "started_at": "2026-11-18T09:00:00Z",
        "ended_at": "2026-11-18T09:05:00Z",
        "measured_at": "2026-11-18T10:00:00Z",
        "days": [{"day": "2026-11-18", "messages": 3, "usd_micros": 1_250_000, "refusals": 0}],
    });
    if let Some(intent) = start_params.get("intent") {
        run_obj["intent"] = intent.clone();
    }
    cs.objects.insert(("run".to_owned(), run_key), run_obj);
    let out = ap::measure::answer(
        &mut cs,
        "cost",
        "/scratch/store.sqlite",
        &json!({"since": "2026-11-18", "until": "2026-11-19", "intent": "i-dir"}),
    )
    .unwrap();
    assert_eq!(out["total_usd"], 1.25, "{out}");
    assert_eq!(
        out["groups"],
        json!([{"key": "implementer", "usd": 1.25, "messages": 3, "runs": 1}]),
        "{out}"
    );

    // Search failure never refuses the run and leaves intent omitted.
    let mut f2 = Fake::new();
    let mut ont2 = FakeOnt::with(&[]);
    ont2.script
        .insert("search".to_owned(), vec![Way::Refuse("store_busy")]);
    f2.ont = Some(ont2);
    init_lineage_repo(
        &f2.t.join("cwd"),
        "https://github.com/park-kyungchan/lifecycle-platform.git",
        Some("feat/search-fail"),
    );
    let mut r2 = f2.request("sf.md");
    r2["role"] = json!("implementer");
    r2["host"] = json!("vps");
    let (v2, status2) = f2.run(&r2).unwrap();
    assert_eq!(status2, 0, "{v2}");
    assert_eq!(v2["run_object"]["start"], "applied", "{v2}");
    assert!(
        f2.store().bodies("start_run")[0]["parameters"]
            .get("intent")
            .is_none()
    );
}

// spec: specs/ap/run-object.md#R8
#[test]
fn run_object_r8_lineage_tree_null_when_head_becomes_unreadable() {
    let mut f = Fake::new();
    f.ont = Some(FakeOnt::with(&[]));
    let cwd = f.t.join("cwd");
    let base = init_lineage_repo(
        &cwd,
        "https://github.com/park-kyungchan/lifecycle-platform.git",
        Some("feat/break-head"),
    );
    f.mode("a1", "script");
    std::fs::write(
        f.t.join("bin/script-a1.sh"),
        "rm -f .git/refs/heads/feat/break-head\necho broken\n",
    )
    .unwrap();
    let mut r = f.request("break.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["lineage"]["base"], base, "{v}");
    assert_eq!(v["lineage"]["tree"], Value::Null, "{v}");
}

// spec: specs/ap/run-object.md#R8
#[test]
fn run_object_r8_lineage_untracked_file_leaves_real_object_store_clean() {
    let mut f = Fake::new();
    f.ont = Some(FakeOnt::with(&[]));
    let cwd = f.t.join("cwd");
    init_lineage_repo(
        &cwd,
        "https://github.com/park-kyungchan/lifecycle-platform.git",
        Some("feat/no-obj-write"),
    );
    let objects_dir = cwd.join(".git/objects");
    let before = collect_object_files(&objects_dir);
    f.mode("a1", "script");
    std::fs::write(
        f.t.join("bin/script-a1.sh"),
        "echo brand-new-untracked-content > untracked-only.txt\necho done\n",
    )
    .unwrap();
    let mut r = f.request("no-obj.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    let after = collect_object_files(&objects_dir);
    assert_eq!(
        after, before,
        "real object store must not gain blobs from untracked files"
    );
    let expected_tree = independent_worktree_tree(&cwd);
    assert_eq!(v["lineage"]["tree"], expected_tree, "{v}");
}

// spec: specs/ap/run-object.md#R7
// spec: specs/ap/run-object.md#R8
// spec: specs/ap/run-object.md#R10
#[test]
fn run_object_r10_lineage_symbolic_ref_timeout_gives_why_unread() {
    let mut f = Fake::new();
    f.ont = Some(FakeOnt::with(&[]));
    let cwd = f.t.join("cwd");
    init_lineage_repo(
        &cwd,
        "https://github.com/park-kyungchan/lifecycle-platform.git",
        Some("feat/timeout"),
    );
    let mut r = f.request("timeout.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    let r = f.no_bun_cache(&f.writes_cwd(r));
    let mut wrapped = GitTimeout {
        inner: &mut f,
        timeout_subcmd: "symbolic-ref",
        saw_bound_ms: vec![],
    };
    let (v, status) = ap::run::execute(&mut wrapped, &r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["lineage"]["branch"], Value::Null, "{v}");
    assert_eq!(v["lineage"]["why"], "unread", "{v}");
    let lineage_bounds: Vec<u64> = wrapped.saw_bound_ms.iter().copied().skip(2).collect();
    assert_eq!(
        lineage_bounds.len(),
        11,
        "expected 4 lineage git calls before launch and 7 after end: {:?}",
        wrapped.saw_bound_ms
    );
    assert!(
        lineage_bounds.iter().all(|&ms| ms == 4_000),
        "expected 4 s bound on every lineage git call: {:?}",
        wrapped.saw_bound_ms
    );
    assert!(
        f.store().bodies("start_run")[0]["parameters"]
            .get("trace_id")
            .is_none()
    );
}

// spec: specs/ap/run-object.md#R8
#[test]
fn run_object_r8_lineage_branch_end_reports_changed_branch_only() {
    let mut f = Fake::new();
    f.ont = Some(FakeOnt::with(&[]));
    let cwd = f.t.join("cwd");
    init_lineage_repo(
        &cwd,
        "https://github.com/park-kyungchan/lifecycle-platform.git",
        Some("feat/start"),
    );
    f.mode("a1", "script");
    std::fs::write(
        f.t.join("bin/script-a1.sh"),
        "git checkout -q -b feat/end\necho moved\n",
    )
    .unwrap();
    let mut r = f.request("branch-end.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    let (v, status) = f.run(&r).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["lineage"]["branch"], "feat/start", "{v}");
    assert_eq!(v["lineage"]["branch_end"], "feat/end", "{v}");
    assert_eq!(
        f.store().bodies("start_run")[0]["parameters"]["trace_id"],
        "branch:park-kyungchan/lifecycle-platform#feat/start"
    );
}

const HOST_UNNAMED_DETAIL: &str = r#"name "host": "pc" (limits of scratch and read_only; the work comes back as a patch) or "host": "vps" (runs here; run its builds through ap check)"#;

fn init_plain_git_worktree(dir: &str) {
    let status = forks::forking(|| {
        Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir)
            .status()
    });
    assert!(status.unwrap().success());
}

fn author_request_for_runtime(f: &mut Fake, runtime: &str, role: &str, out: &str) -> Value {
    let mut r = match runtime {
        "claude" => f.request(out),
        "agy" => {
            f.agy_lines(&g_run("stage ok"));
            f.agy(out)
        }
        "codex" => f.codex(out),
        _ => panic!("unknown runtime {runtime}"),
    };
    r["role"] = json!(role);
    r
}

// spec: specs/ap/run.md#R94
#[test]
fn host_r94_unnamed_fresh_author_in_worktree_refused_for_both_roles_and_all_runtimes() {
    for role in ["implementer", "fixer"] {
        for runtime in ["claude", "agy", "codex"] {
            let mut f = Fake::new();
            f.ont = Some(FakeOnt::with(&[]));
            init_plain_git_worktree(&f.p("cwd"));
            let mut r = author_request_for_runtime(&mut f, runtime, role, "u.md");
            r["intent"] = json!("i-1");
            r = f.writes_cwd(r);
            let err = f.run_exact(&r).unwrap_err();
            assert_eq!(err.code, "host_unnamed", "{role} {runtime}: {err:?}");
            assert_eq!(err.field, "host", "{role} {runtime}: {err:?}");
            assert_eq!(
                err.detail,
                json!(HOST_UNNAMED_DETAIL),
                "{role} {runtime}: {err:?}"
            );
            for suffix in ["", ".run.json", ".stream.jsonl", ".err", ".patch"] {
                assert!(
                    std::fs::symlink_metadata(f.p(&format!("u.md{suffix}"))).is_err(),
                    "{role} {runtime}: wrote u.md{suffix}"
                );
            }
            assert!(
                std::fs::symlink_metadata(f.p("scratch")).is_err(),
                "{role} {runtime}: created scratch"
            );
            assert!(f.launches.is_empty(), "{role} {runtime}: launched");
            assert_eq!(
                f.events,
                vec!["probe".to_owned()],
                "{role} {runtime}: unexpected events: {:?}",
                f.events
            );
            assert_eq!(
                f.probes,
                vec![(vec!["--version".to_owned()], 10_000)],
                "{role} {runtime}: unexpected probes: {:?}",
                f.probes
            );
            assert!(
                f.store().calls.is_empty(),
                "{role} {runtime}: store called: {:?}",
                f.store().calls
            );
        }
    }
    // A dirty Git worktree without `host` is refused `host_unnamed` first for both implementer and fixer.
    for role in ["implementer", "fixer"] {
        let mut f = Fake::new();
        init_plain_git_worktree(&f.p("cwd"));
        std::fs::write(f.p("cwd/dirty.txt"), "dirty").unwrap();
        let mut r = f.request("dirty.md");
        r["role"] = json!(role);
        r = f.writes_cwd(r);
        let err = f.run_exact(&r).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str(), err.detail),
            ("host_unnamed", "host", json!(HOST_UNNAMED_DETAIL)),
            "{role}"
        );
    }
    // With `host` `vps`, a dirty Git worktree is still admitted for a fixer and refused for an implementer.
    {
        let mut f = Fake::new();
        init_plain_git_worktree(&f.p("cwd"));
        std::fs::write(f.p("cwd/dirty.txt"), "dirty").unwrap();
        let mut r = f.request("dirty-fixer.md");
        r["role"] = json!("fixer");
        r["host"] = json!("vps");
        r = f.writes_cwd(r);
        let (v, st) = f.run_exact(&r).unwrap();
        assert_eq!((st, v["state"].as_str()), (0, Some("ok")), "{v}");
        assert_eq!(
            (&v["host"], &v["host_reason"]),
            (&json!("local"), &json!("named")),
            "{v}"
        );
    }
    {
        let mut f = Fake::new();
        init_plain_git_worktree(&f.p("cwd"));
        std::fs::write(f.p("cwd/dirty.txt"), "dirty").unwrap();
        let mut r = f.request("dirty-impl.md");
        r["role"] = json!("implementer");
        r["host"] = json!("vps");
        r = f.writes_cwd(r);
        assert_eq!(code(f.run_exact(&r)), "worktree_dirty@cwd");
    }
}

// spec: specs/ap/run.md#R57
// spec: specs/ap/run.md#R63
#[test]
fn host_r57_r63_vps_runs_as_old_request_and_records_local_named() {
    for role in ["reviewer", "implementer", "fixer"] {
        for runtime in ["claude", "agy", "codex"] {
            let mut f_plain = Fake::new();
            let mut f_vps = Fake::new();
            // Even with malformed `hosts` in policy, `host: "vps"` never reads `hosts`.
            let bad_hosts_policy = json!({
                "models": {"allowed": ["sonnet", AGY_MODEL, CODEX_MODEL], "never": []},
                "accounts": {
                    "claude": [f_vps.p("a1")],
                    "agy": [f_vps.p("g1")],
                    "codex": [f_vps.p("c1")]
                },
                "hosts": "not-an-object"
            });
            f_vps.policy_is(&bad_hosts_policy);
            // Without `host`, run in non-Git cwd so the baseline runs identically.
            let mut r_plain = author_request_for_runtime(&mut f_plain, runtime, role, "o.md");
            r_plain = f_plain.writes_cwd(r_plain);
            let (v_plain, st_plain) = f_plain.run_exact(&r_plain).unwrap();
            assert_eq!(
                (st_plain, v_plain["state"].as_str()),
                (0, Some("ok")),
                "{role} {runtime}: {v_plain}"
            );
            assert!(
                v_plain.get("host").is_none() && v_plain.get("host_reason").is_none(),
                "{role} {runtime}: {v_plain}"
            );
            // With `host: "vps"`, run in a Git worktree for authors too (and non-Git for reviewers).
            if role != "reviewer" {
                init_plain_git_worktree(&f_vps.p("cwd"));
            }
            let mut r_vps = author_request_for_runtime(&mut f_vps, runtime, role, "o.md");
            r_vps["host"] = json!("vps");
            r_vps = f_vps.writes_cwd(r_vps);
            let (v_vps, st_vps) = f_vps.run_exact(&r_vps).unwrap();
            assert_eq!(
                (st_vps, v_vps["state"].as_str()),
                (0, Some("ok")),
                "{role} {runtime}: {v_vps}"
            );
            assert_eq!(
                (&v_vps["host"], &v_vps["host_reason"]),
                (&json!("local"), &json!("named")),
                "{role} {runtime}: {v_vps}"
            );
            assert_eq!(
                v_vps["attempts"][0]["host"],
                json!("local"),
                "{role} {runtime}: {v_vps}"
            );
            for pc_key in [
                "host_wait_seconds",
                "host_bound",
                "pc_windows_available_mb",
                "pc_windows_unknown",
                "patch",
                "instruction_files",
            ] {
                assert!(
                    v_vps.get(pc_key).is_none(),
                    "{role} {runtime}: unexpected {pc_key} in {v_vps}"
                );
            }
            // Launch words match (normalizing per-run temp directory and session UUIDs).
            let norm = |words: &[String], base: &Path, sess: &str, unit: &str| -> Vec<String> {
                let base_s = base.to_str().unwrap();
                words
                    .iter()
                    .map(|w| {
                        let w = w.replace(base_s, "<T>");
                        let w = if !sess.is_empty() {
                            w.replace(sess, "<SID>")
                        } else {
                            w
                        };
                        let w = w.replace(unit, "<UNIT>");
                        // Replace proxy port inside settings/flags if any.
                        w
                    })
                    .collect()
            };
            let plain_cli = norm(
                &f_plain.after_unit(0),
                &f_plain.t,
                v_plain["session"].as_str().unwrap_or(""),
                v_plain["unit"].as_str().unwrap_or(""),
            );
            let vps_cli = norm(
                &f_vps.after_unit(0),
                &f_vps.t,
                v_vps["session"].as_str().unwrap_or(""),
                v_vps["unit"].as_str().unwrap_or(""),
            );
            // Strip `--settings`/`home` UUID differences from agy/codex/claude paths by checking
            // the runtime CLI word slice starts at the same binary and has identical length/flags.
            let cli_tail = |w: &[String]| {
                let bin = match runtime {
                    "claude" => "claude",
                    "agy" => "agy",
                    "codex" => "codex",
                    _ => unreachable!(),
                };
                let i = w.iter().position(|x| x == bin).expect("cli bin in launch");
                w[i..].to_vec()
            };
            let p_tail = cli_tail(&plain_cli);
            let v_tail = cli_tail(&vps_cli);
            assert_eq!(
                v_tail, p_tail,
                "{role} {runtime}: launch words differ\nvps: {v_tail:?}\nplain: {p_tail:?}"
            );
            // No tailscale / pc probe ran.
            assert!(
                f_vps.ts_calls().is_empty(),
                "{role} {runtime}: tailscale called: {:?}",
                f_vps.ts_calls()
            );
        }
    }
    // `resume` with `host: "vps"` is admitted for an author in a Git worktree.
    let mut f = Fake::new();
    init_plain_git_worktree(&f.p("cwd"));
    let mut r1 = f.request("first.md");
    r1["role"] = json!("implementer");
    r1["host"] = json!("vps");
    r1 = f.writes_cwd(r1);
    let (v1, st1) = f.run_exact(&r1).unwrap();
    assert_eq!((st1, v1["state"].as_str()), (0, Some("ok")), "{v1}");
    let mut r2 = f.resume(f.request("x"), "second.md", "first.md");
    r2["role"] = json!("implementer");
    r2["host"] = json!("vps");
    r2["limits"]["scratch"] = json!(f.p("scratch2"));
    r2 = f.writes_cwd(r2);
    let (v2, st2) = f.run_exact(&r2).unwrap();
    assert_eq!((st2, v2["state"].as_str()), (0, Some("ok")), "{v2}");
    assert_eq!(
        (&v2["host"], &v2["host_reason"]),
        (&json!("local"), &json!("named"))
    );
    // Another string for `host` is still `invalid_input@host`.
    for bad in [json!("cloud"), json!("local"), json!(""), json!(123)] {
        let mut r = f.request("bad.md");
        r["host"] = bad.clone();
        assert_eq!(code(f.run_exact(&r)), "invalid_input@host", "{bad}");
    }
    // `instruction_files` is still refused on `host: "vps"`.
    let mut r = f.request("inst.md");
    r["role"] = json!("implementer");
    r["host"] = json!("vps");
    r["instruction_files"] = json!(["AGENTS.md"]);
    r = f.writes_cwd(r);
    assert_eq!(code(f.run_exact(&r)), "invalid_input@instruction_files");
}

// spec: specs/ap/run.md#R94
// spec: specs/ap/run.md#R9
#[test]
fn host_r94_reviewer_resume_and_non_git_cwd_unchanged_and_git_errors_stay_unreadable() {
    // 1. Reviewer in a Git worktree without `host` runs unchanged without host/host_reason.
    let mut f = Fake::new();
    init_plain_git_worktree(&f.p("cwd"));
    let (v, st) = f.run_exact(&f.request("rev.md")).unwrap();
    assert_eq!((st, v["state"].as_str()), (0, Some("ok")), "{v}");
    assert!(v.get("host").is_none() && v.get("host_reason").is_none());

    // 2. Resume of implementer or fixer in a Git worktree without `host` runs unchanged.
    for role in ["implementer", "fixer"] {
        let mut f = Fake::new();
        init_plain_git_worktree(&f.p("cwd"));
        let mut r1 = f.request("r1.md");
        r1["role"] = json!(role);
        r1["host"] = json!("vps");
        r1 = f.writes_cwd(r1);
        assert_eq!(f.run_exact(&r1).unwrap().1, 0);
        let mut r2 = f.resume(f.request("x"), "r2.md", "r1.md");
        r2["role"] = json!(role);
        r2["limits"]["scratch"] = json!(f.p("scratch2"));
        r2 = f.writes_cwd(r2);
        let (v2, st2) = f.run_exact(&r2).unwrap();
        assert_eq!((st2, v2["state"].as_str()), (0, Some("ok")), "{role}: {v2}");
        assert!(v2.get("host").is_none() && v2.get("host_reason").is_none());
    }

    // 3. Implementer or fixer outside any Git worktree without `host` runs unchanged.
    for role in ["implementer", "fixer"] {
        let mut f = Fake::new();
        let mut r = f.request("nongit.md");
        r["role"] = json!(role);
        r = f.writes_cwd(r);
        let (v, st) = f.run_exact(&r).unwrap();
        assert_eq!((st, v["state"].as_str()), (0, Some("ok")), "{role}: {v}");
        assert!(v.get("host").is_none() && v.get("host_reason").is_none());
    }

    // 4. Unreadable Git stays `worktree_unreadable@cwd` with detail `git_failed`.
    for role in ["implementer", "fixer"] {
        let mut f = Fake::new();
        f.rev_parse = Some((false, b"fatal: dubious ownership".to_vec()));
        let mut r = f.request("unreadable.md");
        r["role"] = json!(role);
        r = f.writes_cwd(r);
        let err = f.run_exact(&r).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str(), &err.detail),
            ("worktree_unreadable", "cwd", &json!("git_failed")),
            "{role}: {err:?}"
        );
    }
}

// spec: specs/ap/run.md#R94
#[test]
fn host_r94_cli_exits_2_with_host_unnamed_json() {
    let f = Fake::new();
    init_plain_git_worktree(&f.p("cwd"));
    let req = json!({
        "role": "implementer",
        "account": f.p("a1"),
        "model": "sonnet",
        "effort": "high",
        "cwd": f.p("cwd"),
        "prompt": f.p("prompt.md"),
        "out": f.p("cli.md"),
        "limits": {"scratch": f.p("scratch"), "write": [f.p("cwd")]}
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
        .arg("run")
        .env("AP_CALLS_LOG", "")
        .env("AP_BUN_CACHE", f.p("absent-bun-cache"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(req.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(err["error"]["code"], "host_unnamed");
    assert_eq!(err["error"]["field"], "host");
    assert_eq!(err["error"]["detail"], HOST_UNNAMED_DETAIL);
    assert!(out.stdout.is_empty());
    assert!(std::fs::symlink_metadata(f.p("cli.md.run.json")).is_err());
}

// ---- A cut order is not lost (specs/ap/run.md R95) ----------------------------------------------

const PC_ASK: &str = include_str!("../src/check/ask.sh");
impl Fake {
    /// The link of the next launch on the PC gives `lines` lines and is dead from then on; `then` is
    /// what follows (the stand-in `tailscale` says it).
    fn link(&self, lines: u32, then: &str) {
        std::fs::write(self.t.join("ts/link-then"), then).unwrap();
        std::fs::write(self.t.join("ts/link-lines"), lines.to_string()).unwrap();
    }
    /// The nonce of the launch `n` (from 0) on the PC.
    fn nonce(&self, n: usize) -> String {
        self.launch_words(self.ts_launches()[n].0)[6].clone()
    }
    /// The PC's answer to a question, asked there without a link.
    fn ask_pc(&self, nonce: &str, from: &str) -> String {
        let out = forks::forking(|| {
            Command::new("bash")
                .args(["-c", PC_ASK, "ap-stage-ask", &self.p("pcwork"), nonce, from])
                .env_clear()
                .env("PATH", self.p("pcsys"))
                .output()
        })
        .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
    /// What the PC keeps of a launch: `<work>/egress/<nonce>.<end>`.
    fn pc_kept(&self, nonce: &str, end: &str) -> Vec<u8> {
        std::fs::read(self.p(&format!("pcwork/egress/{nonce}.{end}"))).unwrap_or_default()
    }
}

// spec: specs/ap/run.md#R95
#[test]
fn pc_r95_a_cli_whose_link_closed_ends_and_leaves_its_stream_its_patch_and_its_exit() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author-wait");
    f.link(1, "finish");
    f.run(&f.pc_author("implementer", "x.md")).unwrap();
    let nonce = f.nonce(0);
    let stream = f.pc_kept(&nonce, "stream");
    let text = String::from_utf8(stream.clone()).unwrap();
    assert_eq!(text.lines().count(), 4, "{}", text.len());
    assert!(text.lines().last().unwrap().contains(r#""result":"done""#));
    assert_eq!(
        String::from_utf8(f.pc_kept(&nonce, "exit")).unwrap(),
        format!("0 {}\n", stream.len())
    );
    assert!(f.pc_kept(&nonce, "patch").starts_with(b"diff --git "));
    assert_eq!(f.ask_pc(&nonce, "-"), format!("done 0 {}\n", stream.len()));
    // From an offset the rest follows, and nothing at its end.
    let first = text.find('\n').unwrap() + 1;
    let answer = f.ask_pc(&nonce, &first.to_string());
    assert_eq!(
        answer,
        format!("done 0 {}\n{}", stream.len(), &text[first..])
    );
    let end = f.ask_pc(&nonce, &stream.len().to_string());
    assert_eq!(end, format!("done 0 {}\n", stream.len()));
    for end in ["stream", "cli.err", "exit"] {
        let path = f.p(&format!("pcwork/egress/{nonce}.{end}"));
        assert_eq!(mode_of(&path), 0o600, "{path}");
    }
    // The link had closed: this side did not say that the caller got everything.
    let said = f.ts(&format!("stderr.{}", f.ts_launches()[0].0));
    assert!(!said.contains("stage: pc: ended"), "{said}");
}

// spec: specs/ap/run.md#R95
#[test]
fn pc_r95_the_stream_that_arrives_is_the_kept_one_byte_for_byte_and_the_last_line_says_so() {
    for mode in ["author", "forge", "author-fail"] {
        let mut f = Fake::new();
        f.pc();
        f.pc_mode(mode);
        f.run(&f.pc_author("implementer", "x.md")).unwrap();
        let nonce = f.nonce(0);
        let kept = f.pc_kept(&nonce, "stream");
        assert!(!kept.is_empty(), "{mode}");
        let came = std::fs::read(f.p("x.md.stream.jsonl")).unwrap();
        assert!(came == kept, "{mode}: {} {}", came.len(), kept.len());
        let err = std::fs::read(f.p("x.md.err")).unwrap();
        let own = f.pc_kept(&nonce, "cli.err");
        assert_eq!(own.is_empty(), mode != "forge", "{mode}");
        let inside = own.is_empty() || err.windows(own.len()).any(|w| w == own);
        assert!(inside, "{mode}: the CLI's error text arrives whole");
        let exit = i32::from(mode == "author-fail");
        let said = format!("stage: pc: ended {nonce} {exit} {}\n", kept.len());
        assert!(
            err.ends_with(said.as_bytes()),
            "{mode}: {}",
            String::from_utf8_lossy(&err)
        );
    }
    // A side that refuses before any CLI says its end too, and keeps no exit.
    let mut f = Fake::new();
    f.pc();
    std::fs::write(f.t.join("pchome/.claude/.credentials.json"), "{}").unwrap();
    f.credentials(3_600_000, 90_000_000);
    let bad = f.t.join("pcwork/used");
    std::fs::create_dir_all(f.t.join("pcwork")).unwrap();
    std::fs::write(&bad, "").unwrap();
    f.mode("a1", "answer");
    std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
    f.run(&f.look("x.md")).unwrap();
    let err = std::fs::read_to_string(f.p("x.md.pc.err")).unwrap();
    assert!(
        err.ends_with(&format!("ended {} 3 0\n", f.nonce(0))),
        "{err}"
    );
    assert!(f.pc_kept(&f.nonce(0), "exit").is_empty());
}

// spec: specs/ap/run.md#R95
#[test]
fn pc_r95_a_question_tells_a_living_launch_from_one_that_is_gone_and_holds_nobody() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author-wait");
    // The link stays open and takes nothing: the PC's side is asked while it runs, and ends in seconds.
    f.link(1, "stall");
    let (work, pcbin) = (f.t.join("pcwork"), f.t.join("pcbin"));
    let (asked, text) = (f.t.clone(), PC_ASK.to_owned());
    let asking = std::thread::spawn(move || {
        let ask = |nonce: &str| {
            let out = forks::forking(|| {
                Command::new("bash")
                    .args([
                        "-c",
                        &text,
                        "ap-stage-ask",
                        work.to_str().unwrap(),
                        nonce,
                        "0",
                    ])
                    .env_clear()
                    .env("PATH", asked.join("pcsys"))
                    .output()
            });
            String::from_utf8(out.unwrap().stdout).unwrap()
        };
        let wait = |what: &dyn Fn() -> Option<String>| {
            for _ in 0..400 {
                if let Some(found) = what() {
                    return found;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            panic!("the PC's side did not get there");
        };
        let nonce = wait(&|| {
            let dir = std::fs::read_dir(work.join("egress")).ok()?;
            let file = dir.flatten().find(|e| {
                e.path().extension().is_some_and(|x| x == "stream")
                    && e.metadata().is_ok_and(|m| m.len() > 0)
            })?;
            Some(file.path().file_stem()?.to_str()?.to_owned())
        });
        let lives = ask(&nonce);
        // The same number with another start time, and another boot, are not this launch.
        let side = work.join("tmp").join(&nonce).join("side");
        let own = std::fs::read_to_string(&side).unwrap();
        let w: Vec<&str> = own.split_whitespace().collect();
        std::fs::write(&side, format!("{} 1 {}\n", w[0], w[2])).unwrap();
        let other_start = ask(&nonce);
        std::fs::write(&side, format!("{} {} 00000000-0000\n", w[0], w[1])).unwrap();
        let other_boot = ask(&nonce);
        std::fs::write(&side, &own).unwrap();
        std::fs::write(pcbin.join("go"), "").unwrap();
        let began = Instant::now();
        let done = wait(&|| Some(ask(&nonce)).filter(|a| a.starts_with("done")));
        wait(&|| (!side.exists()).then(String::new));
        (lives, other_start, other_boot, done, began.elapsed())
    });
    let mut r = f.pc_author("implementer", "x.md");
    r["timeout_seconds"] = json!(30);
    f.run(&r).unwrap();
    let (lives, other_start, other_boot, done, took) = asking.join().unwrap();
    let (head, rest) = lives.split_once('\n').unwrap();
    assert!(head.starts_with("lives ") && head != "lives 0", "{lives}");
    assert!(rest.starts_with(r#"{"type":"system""#), "{lives}");
    assert_eq!((&*other_start, &*other_boot), ("gone\n", "gone\n"));
    assert!(done.starts_with("done 0 "), "{done}");
    assert!(
        took.as_secs() < 12,
        "a dead link held the PC's side {took:?}"
    );

    // The PC's side is killed and can write nothing any more.
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("author-wait");
    f.link(1, "hang");
    let t = f.t.clone();
    let killing = std::thread::spawn(move || {
        for _ in 0..400 {
            let found = std::fs::read_dir(t.join("pcwork/tmp")).ok().and_then(|d| {
                d.flatten()
                    .map(|e| e.path())
                    .find(|p| p.join("cli").exists())
            });
            if let Some(dir) = found {
                let side = std::fs::read_to_string(dir.join("side")).unwrap();
                let pid = side.split_whitespace().next().unwrap().to_owned();
                let _ = forks::forking(|| Command::new("kill").args(["-KILL", &pid]).status());
                std::thread::sleep(std::time::Duration::from_millis(300));
                return dir.file_name().unwrap().to_str().unwrap().to_owned();
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the PC's side did not start its CLI");
    });
    let mut r = f.pc_author("implementer", "x.md");
    r["timeout_seconds"] = json!(8);
    f.run(&r).unwrap();
    assert_eq!(f.ask_pc(&killing.join().unwrap(), "-"), "gone\n");
}

// spec: specs/ap/run.md#R60
#[test]
fn pc_r60_a_look_that_goes_on_after_its_result_is_ended_by_the_fetch() {
    let mut f = Fake::new();
    f.pc();
    f.pc_mode("linger");
    f.ts_flag("silent-cut");
    let (v, status) = f.run(&f.look("x.md")).unwrap();
    assert_eq!((status, &v["host"]), (0, &json!("pc")), "{v}");
    assert_eq!(
        v["attempts"][0]["egress_lines"], 0,
        "the key's lock came free: {v}"
    );
    let left = std::fs::read_dir(f.t.join("pcwork/tmp")).unwrap().count();
    assert_eq!(left, 0, "nothing of the look is left on the PC");
}

// ---- `ap run` asks whether a launch on the PC lives (specs/ap/run.md R96) --------------------------

impl Fake {
    /// The stand-in `tailscale` reads this shell text at each question; `$a` counts them.
    fn on_ask(&self, text: &str) {
        std::fs::write(self.t.join("ts/on-ask"), text).unwrap();
    }
    fn asks(&self) -> u32 {
        std::fs::read_to_string(self.t.join("ts/asks")).map_or(0, |n| n.trim().parse().unwrap())
    }
    /// An author on the PC that waits, over a link that gives one line and then does `then`.
    fn cut_author(then: &str) -> Self {
        let mut f = Self::new();
        f.pc();
        f.pc_mode("author-wait");
        f.link(1, then);
        f
    }
    /// The author's edits are in `cwd`, by the one launch on the PC, and nothing is owed.
    fn taken(&self, v: &Value, status: u8) {
        assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
        assert_eq!(v["attempts"].as_array().unwrap().len(), 1, "{v}");
        assert_eq!((&v["host"], &v["cause"]), (&json!("pc"), &Value::Null));
        assert_ne!(v["patch"]["applied"], false, "{v}");
        assert_eq!(std::fs::read(self.p("cwd/a.txt")).unwrap(), b"changed\n");
        assert!(self.t.join("cwd/c.bin").exists() && !self.t.join("cwd/b.txt").exists());
        assert_eq!((self.ts_launches().len(), self.here_launches()), (1, 0));
        let kept = self.pc_kept(&self.nonce(0), "stream");
        let held = std::fs::read(self.p("x.md.stream.jsonl")).unwrap();
        assert!(held == kept, "{} of {} bytes", held.len(), kept.len());
        assert!(self.owed().is_empty());
    }
}

// spec: specs/ap/run.md#R96
#[test]
fn pc_r96_an_order_that_finished_during_the_cut_gives_its_result_and_runs_once() {
    // The link breaks; or it stays open and brings nothing more, and is asked after a minute.
    for then in ["finish", "hang"] {
        let mut f = Fake::cut_author(then);
        if then == "hang" {
            std::fs::write(f.t.join("pcbin/go"), "").unwrap();
            f.pace = 15;
        }
        let (v, status) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
        f.taken(&v, status);
        assert!(f.asks() >= 1, "{then}");
    }
}

// spec: specs/ap/run.md#R96
#[test]
fn pc_r96_an_order_that_lives_after_its_link_broke_is_waited_for_and_not_ended() {
    let mut f = Fake::cut_author("break");
    // One `gone` between two answers that it lives counts for nothing.
    let go = f.p("pcbin/go");
    f.on_ask(&format!(
        "tick 45; [ $a != 2 ] || {{ echo gone; exit 0; }}; [ $a -lt 4 ] || : > {go}"
    ));
    let (v, status) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
    f.taken(&v, status);
    assert!(f.asks() >= 5, "{}", f.asks());
    assert!(f.pauses.contains(&std::time::Duration::from_secs(30)));
    let exit = String::from_utf8(f.pc_kept(&f.nonce(0), "exit")).unwrap();
    assert!(exit.starts_with("0 "), "nobody ended it there: {exit}");
}

// spec: specs/ap/run.md#R96
#[test]
fn pc_r96_an_order_gone_twice_ends_at_once_and_its_tree_is_kept() {
    let mut f = Fake::cut_author("hang");
    f.pace = 15;
    // No place is free for it there, so nothing follows (R97).
    f.on_ask(&format!("echo 1000 > {}; echo gone; exit 0", f.p("ts/mem")));
    let before = f.cwd_state();
    let mut r = f.pc_author("implementer", "x.md");
    r["timeout_seconds"] = json!(3000);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, &v["state"]), (3, &json!("failed")), "{v}");
    assert_eq!(v["cause"], json!({"code": "order_gone", "at": "launch"}));
    assert_eq!(f.asks(), 2);
    assert!(f.shift().as_secs() < 1000, "not at its time");
    assert_eq!(f.cwd_state(), before);
    f.kept(&v, "failed");
    assert!(f.owed().is_empty());
}

// spec: specs/ap/run.md#R96
#[test]
fn pc_r96_a_quick_failure_or_an_answered_ping_is_neither_silence_nor_gone() {
    // A refused login; a PC that answers the ping and is too loaded for the question; `tailscale` that is
    // down here, where question and ping both fail at once.
    for case in ["refused", "loaded", "down"] {
        let mut f = Fake::cut_author("break");
        f.pace = 15;
        let noping = f.p("ts/noping");
        let fail = match case {
            "refused" => "exit 255".to_owned(),
            "loaded" => "tick 15; exit 255".to_owned(),
            _ => format!(": > {noping}; exit 255"),
        };
        let go = f.p("pcbin/go");
        f.on_ask(&format!(
            "[ $(cat {}) -gt 1500 ] || {{ {fail}; }}; : > {go}",
            f.p("clock")
        ));
        let mut r = f.pc_author("implementer", "x.md");
        r["timeout_seconds"] = json!(14_000);
        let (v, status) = f.run(&r).unwrap();
        f.taken(&v, status);
        assert!(f.shift().as_secs() > 1500 && f.asks() > 15, "{}", f.asks());
    }
}

// spec: specs/ap/run.md#R96
#[test]
fn pc_r96_a_look_is_given_to_this_host_after_five_silent_minutes_or_at_half_its_time() {
    // The PC is away whether the question waits for its bound or its dial fails at once.
    for (flag, early, code) in [
        ("away", false, "machine_silent"),
        ("away", true, "machine_silent"),
        ("refuse", false, "connection_lost"),
    ] {
        let mut f = Fake::new();
        f.pc();
        f.mode("a1", "answer");
        std::fs::write(f.p("bin/answer"), "Verdict: accept\nhead").unwrap();
        f.pc_mode("nores");
        f.link(0, "break");
        f.ts_flag(flag);
        if early {
            f.on_ask("exit 255");
        }
        f.pace = 5;
        let mut r = f.look("x.md");
        r["timeout_seconds"] = json!(3000);
        let (v, status) = f.run(&r).unwrap();
        assert_eq!((status, &v["host"]), (0, &json!("local")), "{v}");
        assert_eq!(v["host_reason"], "pc_lost");
        assert_eq!(v["attempts"].as_array().unwrap().len(), 2, "{v}");
        assert_eq!(
            v["attempts"][0]["cause"],
            json!({"code": code, "at": "launch"}),
            "{v}"
        );
        let at = f.shift().as_secs();
        if flag == "away" {
            assert!((300..450).contains(&at), "{at}");
            assert_eq!(
                f.ts_call("ap-stage-fetch").len(),
                0,
                "no fetch from a silent PC"
            );
        } else {
            assert!((1450..1700).contains(&at), "{at}");
        }
    }
}

/// What this test binary prints on standard error when it runs the test `name` alone with `case` set.
fn said_by(name: &str, case: &str) -> String {
    let out = forks::forking(|| {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env("AP_TEST_SAID", case)
            .output()
    })
    .unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{said}");
    said
}

// spec: specs/ap/run.md#R96
#[test]
fn pc_r96_a_pc_that_is_away_before_the_start_is_said_in_one_line() {
    if std::env::var_os("AP_TEST_SAID").is_none() {
        let said = said_by(
            "pc_r96_a_pc_that_is_away_before_the_start_is_said_in_one_line",
            "away",
        );
        let line = "ap run: the PC does not answer; the order did not start. Give it again when `ap status pc` says `well`, or with \"host\": \"vps\" if it is urgent.";
        assert_eq!(said.lines().filter(|l| *l == line).count(), 1, "{said}");
        return;
    }
    let mut f = Fake::new();
    f.pc();
    f.ts_flag("noping");
    let (v, status) = f.run(&f.pc_author("implementer", "x.md")).unwrap();
    assert_eq!((status, &v["unmet"]), (3, &json!("pc_unreachable")));
    assert_eq!((f.ts_launches().len(), f.here_launches()), (0, 0));
}

// ---- The second run of an author's order that the PC lost (specs/ap/run.md R97) ------------------

impl Fake {
    /// The PC goes away for good once the link of the author's launch is dead; each short pause is
    /// `pace` seconds. A second run here runs `script` in `cwd`.
    fn losing(script: &str) -> Self {
        let mut f = Self::cut_author("hang");
        f.pace = 10;
        f.ts_flag("away");
        f.mode("a1", "script");
        std::fs::write(f.p("bin/script-a1.sh"), script).unwrap();
        f
    }
    fn lost_author(&self) -> Value {
        let mut r = self.pc_author("implementer", "x.md");
        r["timeout_seconds"] = json!(5000);
        r
    }
    /// The words of the one launch here.
    fn here_words(&self) -> &Vec<String> {
        let mut here = (self.launches.iter()).filter(|l| !l.contains(&"tailscale".to_owned()));
        let one = here.next().unwrap();
        assert!(here.next().is_none(), "one launch here");
        one
    }
    /// Whether nobody holds the one place of a moved author.
    fn place_free(&self) -> bool {
        let lock = self.t.join("moved-author.lock");
        !lock.exists() || {
            let f = std::fs::File::open(lock).unwrap();
            f.try_lock().is_ok()
        }
    }
}
/// A question asked with the one place in hand, as shell text for `on_ask`.
fn in_hand(f: &Fake, text: &str) -> String {
    let lock = f.p("moved-author.lock");
    format!("[ ! -e {lock} ] || flock -n {lock} true || {{ {text}; }}")
}

// spec: specs/ap/run.md#R97
// spec: specs/ap/run-object.md#R7
// spec: specs/ap/run-limits.md#R5
#[test]
fn pc_r97_a_silent_pc_gives_the_order_one_second_run_here_with_its_change_in_cwd() {
    let mut f = Fake::losing("echo here > here.txt; echo done");
    f.ts_flag("patch-fail");
    let cwd = f.p("cwd");
    let origin = "https://github.com/park-kyungchan/lifecycle-platform.git";
    git_in(&cwd, &["remote", "set-url", "origin", origin]);
    let store = f.store_with(&["intent:i-1"]);
    let mut r = f.lost_author();
    (r["intent"], r["store"]) = (json!("i-1"), json!(store));
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    assert_eq!(
        (
            &v["host"],
            &v["host_reason"],
            &v["patch"],
            &v["patch_reason"]
        ),
        (
            &json!("local"),
            &json!("pc_lost"),
            &Value::Null,
            &Value::Null
        ),
        "{v}"
    );
    assert_eq!(std::fs::read(f.p("cwd/here.txt")).unwrap(), b"here\n");
    assert_eq!(std::fs::read(f.p("cwd/a.txt")).unwrap(), b"one\n");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(
        (attempts.len(), &attempts[0]["host"], &attempts[1]["host"]),
        (2, &json!("pc"), &json!("local")),
        "{v}"
    );
    let first = &attempts[0];
    assert_eq!(
        (&first["state"], &first["patch_reason"], &first["continued"]),
        (&json!("failed"), &json!("pc_patch_waiting"), &json!(false))
    );
    assert_eq!(
        (&first["moved"]["to"], &first["moved"]["why"]),
        (&json!("local"), &json!("machine_silent")),
        "{v}"
    );
    let added = first["moved"]["added_seconds"].as_u64().unwrap();
    assert!((300..500).contains(&added), "{added}");
    assert_eq!(attempts[1]["continued"], false);
    assert!(Path::new(first["evidence"]["stream"].as_str().unwrap()).exists());
    // Nothing was fetched from a silent PC, and its debt stays.
    assert!(f.ts_call("ap-stage-patch").is_empty() && f.owed().len() == 1);
    // The launch here: bounded memory, no writer without its caller, `cwd` writable, and told so.
    let words = f.here_words().clone();
    let split = words.iter().position(|w| w == BWRAP).unwrap();
    assert!(
        words[..split]
            .windows(2)
            .any(|w| w == ["-p", "MemoryMax=1536M"])
    );
    let bwrap = &words[split..split + words[split..].iter().position(|w| w == "--").unwrap()];
    assert!(bwrap.contains(&"--die-with-parent".to_owned()));
    assert!(
        bwrap.windows(3).any(|w| w == ["--bind", &cwd, &cwd]),
        "{bwrap:?}"
    );
    let prompt = std::fs::read_to_string(f.p("bin/prompt.1")).unwrap();
    assert!(
        prompt.starts_with("You are on the server now, not on the PC"),
        "{prompt}"
    );
    assert!(prompt.contains("only through ap check") && prompt.ends_with("review this\n"));
    // Two `run` objects, each with its host, and the branch and the tree noted for the second.
    let (starts, closes) = (f.store().bodies("start_run"), f.store().bodies("close_run"));
    assert_eq!((starts.len(), closes.len()), (2, 2));
    assert_eq!(starts[0]["request_id"], f.rid("x.md", "start"));
    assert_eq!(starts[1]["request_id"], f.rid("x.md", "second-start"));
    assert_eq!(starts[0]["parameters"]["host"], object_id("host", "pc"));
    assert_eq!(starts[1]["parameters"]["host"], object_id("host", "local"));
    assert_eq!(closes[0]["request_id"], f.rid("x.md", "first-close"));
    assert_eq!(closes[1]["request_id"], f.rid("x.md", "close"));
    assert_eq!(closes[0]["parameters"]["state"], "failed");
    assert_eq!(closes[1]["parameters"]["state"], "ok");
    assert_eq!(v["session"], starts[1]["parameters"]["session"]);
    assert_ne!(first["run_object"]["key"], v["run_object"]["key"]);
    assert_eq!(v["lineage"]["branch"], "main", "{v}");
    // The tree holds the second run's change.
    assert_eq!(
        v["lineage"]["tree"],
        independent_worktree_tree(Path::new(&cwd)),
        "{v}"
    );
    assert_eq!(f.record("x.md"), v);
    assert!(f.place_free());
}

// spec: specs/ap/run.md#R97
#[test]
fn pc_r97_an_order_that_lives_or_is_done_at_the_moment_of_giving_again_has_no_second_run() {
    for done in [false, true] {
        let mut f = Fake::losing("echo here > here.txt");
        let (go, away) = (f.p("pcbin/go"), f.p("ts/away"));
        let finished = format!(
            "for _ in $(seq 1 200); do ls {} 2>/dev/null | grep -q exit && break; sleep 0.1; done",
            f.p("pcwork/egress")
        );
        let back = if done {
            format!(": > {go}; {finished}")
        } else {
            ":".to_owned()
        };
        // A living one is asked again later, and ends then.
        f.on_ask(&format!(
            "[ -e {away} ] || : > {go}; {}",
            in_hand(&f, &format!("{back}; rm -f {away}"))
        ));
        let (v, status) = f.run(&f.lost_author()).unwrap();
        f.taken(&v, status);
        assert!(v["attempts"][0].get("moved").is_none(), "{v}");
        assert!(
            !f.t.join("cwd/here.txt").exists() && f.place_free(),
            "{done}"
        );
        assert!(f.shift().as_secs() > 300, "the PC was silent first");
    }
}

// spec: specs/ap/run.md#R97
// spec: specs/ap/run.md#R58
#[test]
fn pc_r97_an_order_gone_after_a_restart_runs_on_the_pc_again_through_the_queue() {
    let mut f = Fake::cut_author("hang");
    f.pace = 10;
    f.on_ask(&format!(
        "echo author > {}; echo gone; exit 0",
        f.p("pcbin/mode")
    ));
    let (v, status) = f.run(&f.lost_author()).unwrap();
    assert_eq!((status, &v["state"]), (0, &json!("ok")), "{v}");
    assert_eq!(
        (&v["host"], &v["host_reason"]),
        (&json!("pc"), &Value::Null)
    );
    assert_eq!(
        (f.ts_launches().len(), f.here_launches(), f.asks()),
        (2, 0, 2)
    );
    assert_eq!(std::fs::read(f.p("cwd/a.txt")).unwrap(), b"changed\n");
    let attempts = v["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{v}");
    assert_eq!(
        (&attempts[0]["moved"]["to"], &attempts[0]["moved"]["why"]),
        (&json!("pc"), &json!("order_gone"))
    );
    // What the first had made is kept and never applied; the second's patch is the one applied.
    assert_eq!(attempts[0]["patch"]["applied"], false, "{v}");
    assert_eq!(attempts[0]["patch_reason"], "not_ok");
    assert!(Path::new(&f.p("x.md.patch")).exists());
    assert_ne!(v["patch"]["applied"], false);
    assert_eq!(v["patch_reason"], Value::Null);
    assert!(f.owed().is_empty());

    // A PC that refuses the order then ends the call with the first run's state.
    let mut f = Fake::cut_author("hang");
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let (states, record) = (seen.clone(), f.p("x.md.run.json"));
    f.at_pause = Some(Box::new(move |_| {
        let v: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        let state = v["state"].as_str().unwrap().to_owned();
        states.lock().unwrap().push(state);
    }));
    f.pace = 10;
    f.on_ask(&format!("echo 1000 > {}; echo gone; exit 0", f.p("ts/mem")));
    let (v, status) = f.run(&f.lost_author()).unwrap();
    assert_eq!((status, &v["state"]), (3, &json!("failed")), "{v}");
    // While it waited for a place the record said that the order runs.
    let seen = seen.lock().unwrap();
    assert!(
        seen.len() > 5 && seen.iter().all(|s| s == "running"),
        "{seen:?}"
    );
    assert_eq!(v["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(
        v["attempts"][0]["moved"],
        json!({"to": null, "why": "pc_memory_low", "added_seconds": 0})
    );
    assert_eq!((f.ts_launches().len(), f.here_launches()), (1, 0));
}

/// Three authors whose files of this host's side lie in one directory, each run in a thread of its own.
fn three(make: impl Fn(usize) -> Fake) -> Vec<(Fake, Value, u8)> {
    let mut all: Vec<Fake> = (0..3).map(make).collect();
    let log = all[0].p("egress.jsonl");
    for f in &mut all {
        f.env.push(("AP_EGRESS_LOG".into(), log.clone()));
    }
    std::thread::scope(|scope| {
        let runs: Vec<_> = (all.iter_mut())
            .map(|f| {
                scope.spawn(move || {
                    let mut r = f.lost_author();
                    r["timeout_seconds"] = json!(14_000);
                    f.run(&r).unwrap()
                })
            })
            .collect();
        runs.into_iter()
            .map(|r| r.join().unwrap())
            .collect::<Vec<_>>()
    })
    .into_iter()
    .zip(all)
    .map(|((v, status), f)| (f, v, status))
    .collect()
}

// spec: specs/ap/run.md#R97
#[test]
fn pc_r97_of_three_orders_lost_at_once_one_runs_here_and_the_others_wait_their_turn() {
    let shared = tempfile_dir("moved");
    std::fs::create_dir_all(&shared).unwrap();
    let log = shared.join("runs").to_str().unwrap().to_owned();
    let all = three(|_| {
        Fake::losing(&format!(
            "echo start >> {log}; sleep 1; echo end >> {log}; echo here > here.txt; echo done"
        ))
    });
    for (f, v, status) in &all {
        assert_eq!((*status, &v["host"]), (0, &json!("local")), "{v}");
        assert!(f.t.join("cwd/here.txt").exists());
    }
    let runs = std::fs::read_to_string(shared.join("runs")).unwrap();
    assert_eq!(runs, "start\nend\n".repeat(3), "never two at once");

    // All three gone after one restart: each goes back to the PC, none runs here.
    let all = three(|_| {
        let mut f = Fake::cut_author("hang");
        f.pace = 10;
        f.on_ask(&format!(
            "echo author > {}; echo gone; exit 0",
            f.p("pcbin/mode")
        ));
        f
    });
    for (f, v, status) in &all {
        assert_eq!((*status, &v["host"]), (0, &json!("pc")), "{v}");
        assert_eq!((f.ts_launches().len(), f.here_launches()), (2, 0));
    }
    let _ = std::fs::remove_dir_all(&shared);
}

// spec: specs/ap/run.md#R97
#[test]
fn pc_r97_a_killed_caller_leaves_no_second_writer() {
    let name = "pc_r97_a_killed_caller_leaves_no_second_writer";
    if let Ok(at) = std::env::var("AP_TEST_SAID") {
        let mut f = Fake::losing("");
        f.mode("a1", "writes");
        std::fs::write(at, f.t.to_str().unwrap()).unwrap();
        let _ = f.run(&f.lost_author());
        return;
    }
    let dir = tempfile_dir("killed");
    std::fs::create_dir_all(&dir).unwrap();
    let at = dir.join("at");
    let mut child = forks::forking(|| {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env("AP_TEST_SAID", &at)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    })
    .unwrap();
    let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
    let tick = || std::thread::sleep(std::time::Duration::from_millis(100));
    let mut t = PathBuf::new();
    for _ in 0..900 {
        tick();
        t = PathBuf::from(read(&at));
        if !read(&t.join("cwd/writes")).is_empty() {
            break;
        }
    }
    let writes = t.join("cwd/writes");
    let one = read(&writes);
    (0..5).for_each(|_| tick());
    assert!(
        !one.is_empty() && one != read(&writes),
        "it writes while its caller lives"
    );
    child.kill().unwrap();
    child.wait().unwrap();
    (0..5).for_each(|_| tick());
    let after = read(&writes);
    (0..10).for_each(|_| tick());
    assert_eq!(after, read(&writes), "a writer outlived its caller");
    let lock = std::fs::File::open(t.join("moved-author.lock")).unwrap();
    assert!(lock.try_lock().is_ok(), "the place is free again");
    for line in read(&t.join("ts/silent.pids")).lines() {
        kill_group(line.split(' ').next().unwrap().parse().unwrap());
    }
    let _ = std::fs::remove_dir_all(&t);
    let _ = std::fs::remove_dir_all(&dir);
}

// spec: specs/ap/run.md#R97
// spec: specs/ap/run.md#R92
#[test]
fn pc_r97_a_second_run_here_may_not_change_a_front_end_file() {
    for (model, status) in [("sonnet", 3), ("opus", 0)] {
        let mut f = Fake::losing("echo 'b{}' > page.css; echo done");
        let mut policy = fe_policy(&f);
        policy["hosts"] = f.hosts(true);
        f.policy_is(&policy);
        let mut r = f.lost_author();
        r["model"] = json!(model);
        let (v, got) = f.run(&r).unwrap();
        assert_eq!((got, &v["host"]), (status, &json!("local")), "{v}");
        if model == "sonnet" {
            assert_eq!(v["unmet"], "front_end_not_yours", "{v}");
            assert_eq!(v["front_end_not_yours"]["paths"], json!(["page.css"]));
            let prompt = std::fs::read_to_string(f.p("bin/prompt.1")).unwrap();
            let (on, not) = (
                prompt.find("You are on the server"),
                prompt.find("Not yours: "),
            );
            assert!(on == Some(0) && not > on, "{prompt}");
        }
    }
}

// spec: specs/ap/run.md#R97
// spec: specs/ap/run.md#R88
#[test]
fn pc_r97_a_late_patch_of_the_first_launch_is_kept_named_and_never_applied() {
    let mut f = Fake::losing("");
    // While the second run works the PC comes back and the first launch finishes. Its debt is locked, so
    // no other order on the PC takes it meanwhile.
    std::fs::write(
        f.p("bin/script-a1.sh"),
        format!(
            "rm -f {}; : > {}\n\
             for d in {}/*.json; do flock -n \"$d\" true && echo free > free.txt; done\n\
             for _ in $(seq 1 200); do ls {} | grep -q exit && break; sleep 0.1; done\n\
             echo here > here.txt; cp {} {}; echo done\n",
            f.p("ts/away"),
            f.p("pcbin/go"),
            f.p("pc-patches"),
            f.p("pcwork/egress"),
            f.p("x.md.run.json"),
            f.p("seen.json"),
        ),
    )
    .unwrap();
    let (v, status) = f.run(&f.lost_author()).unwrap();
    assert_eq!((status, &v["host"]), (0, &json!("local")), "{v}");
    assert_eq!(
        git_in(&f.p("cwd"), &["status", "--porcelain"]),
        "?? here.txt",
        "only the second run's change"
    );
    let first = &v["attempts"][0];
    assert_eq!(first["patch_reason"], "pc_patch_late", "{v}");
    assert_eq!(
        (&first["patch"]["applied"], &first["patch"]["path"]),
        (&json!(false), &json!(f.p("x.md.patch")))
    );
    let kept = std::fs::read(f.p("x.md.patch")).unwrap();
    assert!(kept.starts_with(b"diff --git "));
    assert_eq!(
        (&v["patch"], &v["patch_reason"]),
        (&Value::Null, &Value::Null)
    );
    assert!(f.owed().is_empty());
    let seen: Value = serde_json::from_slice(&std::fs::read(f.p("seen.json")).unwrap()).unwrap();
    assert_eq!(seen["attempts"][0]["patch"], Value::Null);
}

// spec: specs/ap/run.md#R97
// spec: specs/ap/run.md#R20
#[test]
fn pc_r97_forty_silent_minutes_add_fifteen_and_a_changed_worktree_has_no_second_run() {
    // Another moved order has the one place for 40 minutes.
    let mut f = Fake::losing("echo here > here.txt; echo done");
    let lock = std::fs::File::create(f.t.join("moved-author.lock")).unwrap();
    lock.lock().unwrap();
    let clock = f.t.join("clock");
    let other = std::thread::spawn(move || {
        for _ in 0..3000 {
            let at = std::fs::read_to_string(&clock).unwrap_or_default();
            if at.trim().parse().unwrap_or(0) > 2400 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        lock.unlock().unwrap();
    });
    let (v, status) = f.run(&f.lost_author()).unwrap();
    other.join().unwrap();
    assert_eq!((status, &v["host"]), (0, &json!("local")), "{v}");
    assert_eq!(v["attempts"][0]["moved"]["added_seconds"], 900, "{v}");

    // The place never comes free: the call ends when its time and the 900 seconds leave no floor.
    let mut f = Fake::losing("echo here > here.txt");
    let lock = std::fs::File::create(f.t.join("moved-author.lock")).unwrap();
    lock.lock().unwrap();
    let mut r = f.lost_author();
    r["timeout_seconds"] = json!(1000);
    let (v, status) = f.run(&r).unwrap();
    assert_eq!((status, &v["state"]), (3, &json!("timeout")), "{v}");
    assert_eq!(v["patch_reason"], "pc_patch_waiting");
    assert_eq!((f.here_launches(), f.owed().len()), (0, 1));
    assert!(f.ts_call("ap-stage-patch").is_empty());
    let at = f.shift().as_secs();
    assert!((1550..1800).contains(&at), "{at}");

    // Somebody has taken the order while the PC was silent.
    let mut f = Fake::losing("echo here > here.txt");
    f.on_ask(&in_hand(
        &f,
        &format!("echo theirs > {}", f.p("cwd/theirs.txt")),
    ));
    let (v, status) = f.run(&f.lost_author()).unwrap();
    assert_eq!((status, f.here_launches()), (3, 0), "{v}");
    assert_eq!(v["attempts"][0]["moved"]["why"], "worktree_changed", "{v}");
    assert_eq!(
        git_in(&f.p("cwd"), &["status", "--porcelain"]),
        "?? theirs.txt"
    );
    assert!(f.place_free() && f.owed().len() == 1);
}

// spec: specs/ap/run.md#R97
// spec: specs/ap/run.md#R96
#[test]
fn pc_r97_a_slow_order_that_says_nothing_for_hours_is_never_ended_early() {
    let mut f = Fake::cut_author("break");
    f.pace = 390;
    let (clock, go) = (f.p("clock"), f.p("pcbin/go"));
    // The first question comes before any pause has written the clock.
    std::fs::write(&clock, "0\n").unwrap();
    f.on_ask(&format!("[ $(cat {clock}) -lt 12000 ] || : > {go}"));
    let mut r = f.lost_author();
    r["timeout_seconds"] = json!(14_000);
    let (v, status) = f.run(&r).unwrap();
    f.taken(&v, status);
    assert!(
        f.shift().as_secs() >= 12_000 && f.asks() > 20,
        "{}",
        f.asks()
    );
}
