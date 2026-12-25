//! The view of an author's stage on the PC (specs/ap/run.md R84): the PC's side of a stage,
//! `crates/ap/src/check/stage.sh`, run here as `ap run` runs it there, with a stand-in `bwrap` that
//! records its words and a stand-in CLI. The payload is built here from a one-commit repository.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const STAGE: &str = include_str!("../src/check/stage.sh");
const PATCH: &str = include_str!("../src/check/patch.sh");
const KEY: &str = "0123456789abcdef";
const NONCE: &str = "abc-1";
const SESSION: &str = "01234567-89ab-cdef-0123-456789abcdef";
/// The proxy's outside part: a socket at its path, held until the side ends it.
const EGRESS: &str = "import os, socket, sys, time\np = sys.argv[2]\nos.chdir(os.path.dirname(p))\ns = socket.socket(socket.AF_UNIX)\ns.bind(os.path.basename(p))\ns.listen(1)\ntime.sleep(600)\n";
const BWRAP: &str =
    "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$AP_TEST_BWRAP_LOG\"\ncat > /dev/null\nexit 0\n";
const ONLINE: &str = "stage: pc: cargo: this account's registry cannot be read here; cargo stays online through the proxy";
const NO_GIT: &str =
    "stage: pc: cargo: this account's git cannot be read here; the stage goes on without it";

struct T {
    t: PathBuf,
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = Command::new("chmod")
            .args(["-R", "u+rwx"])
            .arg(&self.t)
            .status();
        let _ = std::fs::remove_dir_all(&self.t);
    }
}

impl T {
    fn new(name: &str) -> Self {
        let t =
            std::env::temp_dir().join(format!("ap-pc-author-view-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(&t).unwrap();
        // The side compares a resolved path with itself: the root is read resolved.
        Self {
            t: t.canonicalize().unwrap(),
        }
    }
    fn p(&self, rel: &str) -> String {
        self.t.join(rel).to_str().unwrap().to_owned()
    }
}

fn run(cmd: &mut Command) -> Vec<u8> {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn git(dir: &str, words: &[&str]) -> Vec<u8> {
    run(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(words)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null"))
}

fn tar_of(dir: &str, members: &[&str], out: &str) -> Vec<u8> {
    run(Command::new("tar")
        .args(["-c", "-f", out, "-C", dir])
        .args(members));
    std::fs::read(out).unwrap()
}

/// The stage account's own CARGO_HOME at `rel`: its downloads, a credentials file and a config.
fn own_home(t: &T, rel: &str) -> String {
    let home = t.p(rel);
    for d in ["registry/index", "registry/cache", "git/db"] {
        std::fs::create_dir_all(format!("{home}/{d}")).unwrap();
    }
    std::fs::write(
        format!("{home}/credentials.toml"),
        "[registry]\ntoken = \"x\"\n",
    )
    .unwrap();
    std::fs::write(format!("{home}/config.toml"), "").unwrap();
    home
}

/// One stage of `role` run by the side, the account's login environment holding `CARGO_HOME`
/// `cargo_home` (none: the account's `~/.cargo`): its exit, its standard error and the stand-in
/// `bwrap`'s words, one per line.
fn stage(t: &T, role: &str, cargo_home: Option<&str>) -> (i32, String, Vec<String>) {
    for d in ["bin", "home", "repo", "payload/in", "payload/extra"] {
        std::fs::create_dir_all(t.p(d)).unwrap();
    }
    let exe = |name: &str, text: &str| {
        let p = t.p(&format!("bin/{name}"));
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    exe("bwrap", BWRAP);
    exe("claude", "#!/bin/sh\nexit 0\n");
    // The worktree's state as specs/ap/check.md R7 sends it: one commit, its files and its bundle.
    let repo = t.p("repo");
    if !Path::new(&format!("{repo}/.git")).exists() {
        git(&repo, &["init", "-q"]);
        std::fs::write(format!("{repo}/a.txt"), "a\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "one"]);
    }
    let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let inp = t.p("payload/in");
    std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
    git(
        &repo,
        &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
    );
    tar_of(&repo, &["a.txt"], &format!("{inp}/tree.tar"));
    for f in ["index-info", "exclude", "global-excludes"] {
        std::fs::write(format!("{inp}/{f}"), "").unwrap();
    }
    let first = tar_of(
        &inp,
        &[
            "head",
            "head.bundle",
            "tree.tar",
            "index-info",
            "exclude",
            "global-excludes",
        ],
        &t.p("payload/first.tar"),
    );
    let extra = t.p("payload/extra");
    std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
    std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
    let second = tar_of(
        &extra,
        &["egress.py", "patch.sh"],
        &t.p("payload/second.tar"),
    );
    let mut payload = format!("tar {}\n", first.len()).into_bytes();
    payload.extend(&first);
    payload.extend(format!("extra {}\n", second.len()).bytes());
    payload.extend(&second);
    payload.extend(b"the prompt\n");

    let log = t.p("bwrap.words");
    let path = format!(
        "{}:{}",
        t.p("bin"),
        std::env::var("PATH").unwrap_or_default()
    );
    let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
    let mut side = Command::new("bash");
    side.args([
        "-c", STAGE, "ap-stage", &work, KEY, NONCE, "60", &cwd, &scratch, SESSION,
    ])
    .args([
        "outside",
        "/ap-egress.sock",
        NONCE,
        role,
        "api.anthropic.com",
        "-",
        "1",
    ])
    .arg("CARGO_HOME=/given/cargo")
    .args(["claude", "--print"])
    .env_clear()
    .env("HOME", t.p("home"))
    .env("PATH", path)
    .env("AP_TEST_BWRAP_LOG", &log)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    // The account's login environment's CARGO_HOME, when it names one.
    if let Some(home) = cargo_home {
        side.env("CARGO_HOME", home);
    }
    let mut child = side.spawn().unwrap();
    child.stdin.take().unwrap().write_all(&payload).unwrap();
    let out = child.wait_with_output().unwrap();
    let words = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    let _ = std::fs::remove_file(&log);
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        words,
    )
}

fn has(words: &[String], w: &[&str]) -> bool {
    words
        .windows(w.len())
        .any(|x| x.iter().zip(w).all(|(a, b)| a == b))
}

/// The value of the last `--setenv <name>`, the one the sandbox holds.
fn env<'a>(words: &'a [String], name: &str) -> Option<&'a str> {
    words
        .windows(3)
        .rfind(|x| x[0] == "--setenv" && x[1] == name)
        .map(|x| x[2].as_str())
}

// spec: specs/ap/run.md#R84
#[test]
fn r84_an_author_on_the_pc_reads_the_registry_read_only_and_offline() {
    // Every stage role on the PC gets its own CARGO_HOME under the scratch, with the stage
    // account's registry and Git cache read-only in it (the login environment's CARGO_HOME, else
    // `~/.cargo`), cargo offline, and no credentials file or config.
    for (role, given) in [
        ("implementer", true),
        ("fixer", true),
        ("implementer", false),
        ("reviewer", true),
        ("writer", true),
    ] {
        let t = T::new(&format!("{role}-{given}"));
        let home = if given {
            own_home(&t, "account/cargo")
        } else {
            own_home(&t, "home/.cargo")
        };
        let scratch = t.p("scratch");
        let (code, err, words) = stage(&t, role, given.then_some(home.as_str()));
        assert_eq!(code, 0, "{role}: {err}");
        assert!(!words.is_empty(), "{role}: the sandbox ran: {err}");
        assert!(!err.contains("cargo:"), "{role}: {err}");
        for sub in ["registry", "git"] {
            assert!(
                has(
                    &words,
                    &[
                        "--ro-bind",
                        &format!("{home}/{sub}"),
                        &format!("{scratch}/cargo/{sub}")
                    ]
                ),
                "{role} {sub}: {words:?}"
            );
            // Never bound writable.
            assert!(
                !has(&words, &["--bind", &format!("{home}/{sub}")]),
                "{role} {sub}"
            );
        }
        // Nothing else of that home is bound: no credentials file, no config.
        let binds_of_home = words.iter().filter(|w| w.starts_with(&home)).count();
        assert_eq!(binds_of_home, 2, "{role}: {words:?}");
        assert!(
            !words.iter().any(|w| w.contains("credentials")),
            "{role}: {words:?}"
        );
        assert!(
            !words.iter().any(|w| w.ends_with("config.toml")),
            "{role}: {words:?}"
        );
        // The scratch stays the one writable bind beside cwd (for non-writers) and home.
        let writable: Vec<&str> = words
            .windows(3)
            .filter(|x| x[0] == "--bind")
            .map(|x| x[2].as_str())
            .collect();
        let expected_writable: Vec<String> = if role == "writer" {
            vec![scratch.clone(), t.p(&format!("work/homes/{SESSION}"))]
        } else {
            vec![
                t.p("cwd"),
                scratch.clone(),
                t.p(&format!("work/homes/{SESSION}")),
            ]
        };
        assert_eq!(writable, expected_writable, "{role}: {words:?}");
        // The Git directory read-only.
        assert!(
            has(
                &words,
                &[
                    "--ro-bind",
                    &t.p(&format!("work/repos/{KEY}")),
                    &format!("{}/.git", t.p("cwd"))
                ]
            ),
            "{role}: {words:?}"
        );
        // The environment: its own CARGO_HOME over the request's, and cargo offline.
        let cargo = format!("{scratch}/cargo");
        assert_eq!(env(&words, "CARGO_HOME"), Some(cargo.as_str()), "{role}");
        assert_eq!(env(&words, "CARGO_NET_OFFLINE"), Some("true"), "{role}");
    }
}

// spec: specs/ap/run.md#R84
#[test]
fn r84_an_author_without_a_readable_registry_keeps_the_online_cargo() {
    // A registry absent or a link, or no cargo home at all: nothing of cargo is bound or set (the
    // request's CARGO_HOME stays, cargo is not offline, the Git cache is not bound either), and one
    // line says that cargo stays online through the proxy.
    for (case, role) in [
        ("absent", "implementer"),
        ("absent", "fixer"),
        ("link", "implementer"),
        ("link", "fixer"),
        ("none", "implementer"),
        ("none", "fixer"),
    ] {
        let t = T::new(&format!("online-{case}-{role}"));
        let home = own_home(&t, "account/cargo");
        if case == "absent" {
            std::fs::remove_dir_all(format!("{home}/registry")).unwrap();
        }
        if case == "link" {
            std::fs::rename(format!("{home}/registry"), t.p("elsewhere")).unwrap();
            std::os::unix::fs::symlink(t.p("elsewhere"), format!("{home}/registry")).unwrap();
        }
        let given = (case != "none").then_some(home.as_str());
        let (code, err, words) = stage(&t, role, given);
        assert_eq!(code, 0, "{case} {role}: {err}");
        assert!(!words.is_empty(), "{case} {role}: the sandbox ran: {err}");
        assert_eq!(
            err.lines().filter(|l| *l == ONLINE).count(),
            1,
            "{case} {role}: {err}"
        );
        assert_eq!(
            err.lines().filter(|l| l.contains("cargo:")).count(),
            1,
            "{case} {role}: {err}"
        );
        // No cargo bind: nothing of that home, nothing at the scratch's cargo.
        assert!(
            !words.iter().any(|w| w.starts_with(&home)),
            "{case} {role}: {words:?}"
        );
        assert!(
            !words.iter().any(|w| w.contains("elsewhere")),
            "{case} {role}: {words:?}"
        );
        let cargo = format!("{}/cargo", t.p("scratch"));
        assert!(
            !words.iter().any(|w| w.starts_with(&cargo)),
            "{case} {role}: {words:?}"
        );
        // No CARGO_NET_OFFLINE, and the one CARGO_HOME the request's.
        assert_eq!(env(&words, "CARGO_NET_OFFLINE"), None, "{case} {role}");
        assert_eq!(
            words
                .windows(2)
                .filter(|x| x[0] == "--setenv" && x[1] == "CARGO_HOME")
                .count(),
            1,
            "{case} {role}: {words:?}"
        );
        assert_eq!(
            env(&words, "CARGO_HOME"),
            Some("/given/cargo"),
            "{case} {role}"
        );
        // The stage's proxy stays the way out.
        assert!(env(&words, "HTTPS_PROXY").is_some(), "{case} {role}");
    }
}

// spec: specs/ap/run.md#R84
#[test]
fn r84_an_author_with_the_registry_alone_is_offline() {
    // A registry that can be read and no Git cache: the author's own CARGO_HOME, offline, with the
    // registry alone bound read-only, and one line that names `git`.
    let t = T::new("registry-alone");
    let home = own_home(&t, "account/cargo");
    std::fs::remove_dir_all(format!("{home}/git")).unwrap();
    let scratch = t.p("scratch");
    let (code, err, words) = stage(&t, "implementer", Some(&home));
    assert_eq!(code, 0, "{err}");
    assert!(!words.is_empty(), "the sandbox ran: {err}");
    assert_eq!(err.lines().filter(|l| *l == NO_GIT).count(), 1, "{err}");
    assert_eq!(
        err.lines().filter(|l| l.contains("cargo:")).count(),
        1,
        "{err}"
    );
    assert!(
        has(
            &words,
            &[
                "--ro-bind",
                &format!("{home}/registry"),
                &format!("{scratch}/cargo/registry")
            ]
        ),
        "{words:?}"
    );
    assert!(
        !words
            .iter()
            .any(|w| w.contains("/git") && w.starts_with(&home)),
        "{words:?}"
    );
    assert!(
        !words.iter().any(|w| w == &format!("{scratch}/cargo/git")),
        "{words:?}"
    );
    assert_eq!(
        words.iter().filter(|w| w.starts_with(&home)).count(),
        1,
        "{words:?}"
    );
    let cargo = format!("{scratch}/cargo");
    assert_eq!(env(&words, "CARGO_HOME"), Some(cargo.as_str()));
    assert_eq!(env(&words, "CARGO_NET_OFFLINE"), Some("true"));
}

// spec: specs/ap/run.md#R59
// spec: specs/ap/run.md#R84
#[test]
fn r59_a_stage_fetches_locked_crates_into_shared_cache_and_binds_it_read_only() {
    // A reviewer on a workspace with Cargo.toml and Cargo.lock (plus engine/) whose account has no
    // ~/.cargo/registry: stage.sh populates `<work>/cargo-home` with a locked fetch in a sealed
    // fetch sandbox (tree read-only, cwd `/tmp`, only `<work>/cargo-home` writable), then binds
    // `<work>/cargo-home/registry` read-only at `<scratch>/cargo/registry` with CARGO_NET_OFFLINE.
    // On a second stage, the offline fast-path succeeds with `--unshare-net` and skips online fetch.
    let t = T::new("shared-fetch");
    for d in ["bin", "home", "repo/engine", "payload/in", "payload/extra"] {
        std::fs::create_dir_all(t.p(d)).unwrap();
    }
    let exe = |name: &str, text: &str| {
        let p = t.p(&format!("bin/{name}"));
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    // Stand-in bwrap: logs every call into `$AP_TEST_BWRAP_DIR/call.<n>`, and for `cargo fetch`
    // calls simulates an offline cache check (fails until `registry/index` exists) or an online
    // fetch (populates `$CARGO_HOME/registry/{index,cache,src}` inside the cache path).
    let bwrap_script = r#"#!/bin/bash
set -euo pipefail
n=1
while [ -e "$AP_TEST_BWRAP_DIR/call.$n" ]; do n=$((n + 1)); done
printf '%s\n' "$@" > "$AP_TEST_BWRAP_DIR/call.$n"
cargo_home=
offline=0
is_cargo=0
prev=
for a in "$@"; do
  if [ "$prev" = CARGO_HOME ]; then cargo_home=$a; prev=; continue; fi
  if [ "$a" = CARGO_HOME ]; then prev=CARGO_HOME; continue; fi
  if [ "$a" = --offline ]; then offline=1; fi
  if [ "$a" = cargo ]; then is_cargo=1; fi
done
if [ "$is_cargo" -eq 1 ]; then
  if [ "$offline" -eq 1 ]; then
    [ -d "$cargo_home/registry/index" ] && exit 0 || exit 101
  fi
  mkdir -p "$cargo_home/registry/index" "$cargo_home/registry/cache" "$cargo_home/registry/src"
  exit 0
fi
cat > /dev/null
exit 0
"#;
    exe("bwrap", bwrap_script);
    exe("cargo", "#!/bin/sh\nexit 0\n");
    exe("claude", "#!/bin/sh\nexit 0\n");

    let repo = t.p("repo");
    git(&repo, &["init", "-q"]);
    std::fs::write(format!("{repo}/Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();
    std::fs::write(format!("{repo}/Cargo.lock"), "version = 4\n").unwrap();
    std::fs::write(
        format!("{repo}/engine/Cargo.toml"),
        "[package]\nname = \"e\"\n",
    )
    .unwrap();
    std::fs::write(format!("{repo}/engine/Cargo.lock"), "version = 4\n").unwrap();
    git(
        &repo,
        &[
            "add",
            "Cargo.toml",
            "Cargo.lock",
            "engine/Cargo.toml",
            "engine/Cargo.lock",
        ],
    );
    git(&repo, &["commit", "-q", "-m", "one"]);
    let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let inp = t.p("payload/in");
    std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
    git(
        &repo,
        &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
    );
    tar_of(
        &repo,
        &[
            "Cargo.toml",
            "Cargo.lock",
            "engine/Cargo.toml",
            "engine/Cargo.lock",
        ],
        &format!("{inp}/tree.tar"),
    );
    for f in ["index-info", "exclude", "global-excludes"] {
        std::fs::write(format!("{inp}/{f}"), "").unwrap();
    }
    let first = tar_of(
        &inp,
        &[
            "head",
            "head.bundle",
            "tree.tar",
            "index-info",
            "exclude",
            "global-excludes",
        ],
        &t.p("payload/first.tar"),
    );
    let extra = t.p("payload/extra");
    std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
    std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
    let second = tar_of(
        &extra,
        &["egress.py", "patch.sh"],
        &t.p("payload/second.tar"),
    );
    let mut payload = format!("tar {}\n", first.len()).into_bytes();
    payload.extend(&first);
    payload.extend(format!("extra {}\n", second.len()).bytes());
    payload.extend(&second);
    payload.extend(b"review prompt\n");

    let run_once = |bwrap_dir: &str| -> (i32, String, Vec<Vec<String>>) {
        std::fs::create_dir_all(bwrap_dir).unwrap();
        let path = format!(
            "{}:{}",
            t.p("bin"),
            std::env::var("PATH").unwrap_or_default()
        );
        let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
        let mut side = Command::new("bash");
        side.args([
            "-c", STAGE, "ap-stage", &work, KEY, NONCE, "60", &cwd, &scratch, SESSION,
        ])
        .args([
            "outside",
            "/ap-egress.sock",
            NONCE,
            "reviewer",
            "api.anthropic.com",
            "-",
            "1",
        ])
        .arg("CARGO_HOME=/given/cargo")
        .args(["claude", "--print"])
        .env_clear()
        .env("HOME", t.p("home"))
        .env("PATH", path)
        .env("AP_TEST_BWRAP_DIR", bwrap_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = side.spawn().unwrap();
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        let out = child.wait_with_output().unwrap();
        let mut calls = vec![];
        for n in 1.. {
            let p = Path::new(bwrap_dir).join(format!("call.{n}"));
            if !p.exists() {
                break;
            }
            calls.push(
                std::fs::read_to_string(&p)
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect(),
            );
        }
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            calls,
        )
    };

    let work = t.p("work");
    let cache = format!("{work}/cargo-home");
    let tree = format!("{work}/trees/{KEY}");
    let scratch = t.p("scratch");

    // First run: offline check misses, online fetch populates `<work>/cargo-home`, stage binds it RO.
    let (code, err, calls) = run_once(&t.p("bwrap1"));
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("cargo:"), "{err}");
    let online_fetches: Vec<&Vec<String>> = calls
        .iter()
        .filter(|w| w.iter().any(|x| x == "cargo") && !w.iter().any(|x| x == "--offline"))
        .collect();
    assert_eq!(online_fetches.len(), 1, "{calls:?}");
    let fetch = online_fetches[0];
    assert!(has(fetch, &["--ro-bind", &tree, &tree]), "{fetch:?}");
    assert!(has(fetch, &["--bind", &cache, &cache]), "{fetch:?}");
    assert!(has(fetch, &["--chdir", "/tmp"]), "{fetch:?}");
    assert!(has(fetch, &["--remount-ro", "/"]), "{fetch:?}");
    assert_eq!(env(fetch, "CARGO_HOME"), Some(cache.as_str()));
    assert!(
        has(fetch, &["--unsetenv", "CARGO_NET_OFFLINE"]),
        "{fetch:?}"
    );
    assert!(
        has(
            fetch,
            &[
                "cargo",
                "fetch",
                "--locked",
                "--manifest-path",
                &format!("{tree}/Cargo.toml")
            ]
        ),
        "{fetch:?}"
    );
    let stage_words = calls.last().unwrap();
    assert!(stage_words.iter().any(|x| x == "--unshare-net"));
    assert!(
        has(
            stage_words,
            &[
                "--ro-bind",
                &format!("{cache}/registry"),
                &format!("{scratch}/cargo/registry")
            ]
        ),
        "{stage_words:?}"
    );
    assert!(
        !has(stage_words, &["--bind", &cache]),
        "shared cache is never bound writable into the stage"
    );
    assert_eq!(
        env(stage_words, "CARGO_HOME"),
        Some(format!("{scratch}/cargo").as_str())
    );
    assert_eq!(env(stage_words, "CARGO_NET_OFFLINE"), Some("true"));

    // Second run: cache is already warm, so offline checks pass with `--unshare-net` and no online fetch runs.
    let (code2, err2, calls2) = run_once(&t.p("bwrap2"));
    assert_eq!(code2, 0, "{err2}");
    assert!(!err2.contains("cargo:"), "{err2}");
    let online_fetches2: Vec<&Vec<String>> = calls2
        .iter()
        .filter(|w| w.iter().any(|x| x == "cargo") && !w.iter().any(|x| x == "--offline"))
        .collect();
    assert!(online_fetches2.is_empty(), "{calls2:?}");
    let offline_fetches2: Vec<&Vec<String>> = calls2
        .iter()
        .filter(|w| w.iter().any(|x| x == "cargo") && w.iter().any(|x| x == "--offline"))
        .collect();
    assert_eq!(offline_fetches2.len(), 2, "{calls2:?}");
    assert!(
        offline_fetches2
            .iter()
            .all(|w| w.iter().any(|x| x == "--unshare-net"))
    );
    let stage_words2 = calls2.last().unwrap();
    assert!(has(
        stage_words2,
        &[
            "--ro-bind",
            &format!("{cache}/registry"),
            &format!("{scratch}/cargo/registry")
        ]
    ));
}

// spec: specs/ap/run.md#R61
#[test]
fn r61_stage_ap_check_gates_builds_by_slots_memory_jobs_and_timeout() {
    // Runs the stage's generated `ap` shim inside a simulated sandbox (with the real outside build
    // gate running over `$run/sock/ap-build.sock` and zero new writable paths in bwrap):
    // 1. CARGO_BUILD_JOBS is exported in both the stage environment and inside `ap check` / `ci/engine.sh`.
    // 2. Two concurrent `ap check` builds serialize when `max_slots = 1`.
    // 3. `ap check` refuses with exit 75 (`pc_memory_low`) when `min_available_mb` exceeds MemAvailable.
    // 4. `ap check <cwd> --timeout 2 -- cargo fmt --check` bounds a slow `ci/engine.sh` (8s) to ~2s
    //    and exits 124 (not 8s / exit 3).
    // 5. A fast-failing `ci/engine.sh` exits 3 without starting `cargo`.
    // 6. Killing `ap check`'s process group with SIGKILL while its command still runs keeps the
    //    build slot held until the orphaned command finishes, then frees it for later builds.
    // 7. A command that reads its input gets an empty one, not the stage's: a CLI that runs commands on
    //    a terminal would have the whole check stopped (SIGTTIN) with its build slot held.
    let t = T::new("r61-build-gate");
    for d in [
        "bin",
        "home",
        "repo/engine",
        "repo/ci",
        "payload/in",
        "payload/extra",
    ] {
        std::fs::create_dir_all(t.p(d)).unwrap();
    }
    let exe = |name: &str, text: &str| {
        let p = t.p(&format!("bin/{name}"));
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    // Build a one-commit repo with `engine/` and `ci/engine.sh`.
    let repo = t.p("repo");
    git(&repo, &["init", "-q"]);
    std::fs::write(format!("{repo}/a.txt"), "a\n").unwrap();
    std::fs::write(format!("{repo}/engine/marker"), "ok\n").unwrap();
    let engine_sh = r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "${CARGO_BUILD_JOBS:-unset}" > "${AP_TEST_OUT}/engine.jobs"
case "${AP_TEST_ENGINE_MODE:-ok}" in
  slow) sleep 8; exit 3 ;;
  fail) exit 3 ;;
  ok) echo "/bin/true" ;;
esac
"#;
    std::fs::write(format!("{repo}/ci/engine.sh"), engine_sh).unwrap();
    run(Command::new("chmod").args(["0755", &format!("{repo}/ci/engine.sh")]));
    git(&repo, &["add", "a.txt", "engine/marker", "ci/engine.sh"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let inp = t.p("payload/in");
    std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
    git(
        &repo,
        &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
    );
    tar_of(
        &repo,
        &["a.txt", "engine/marker", "ci/engine.sh"],
        &format!("{inp}/tree.tar"),
    );
    for f in ["index-info", "exclude", "global-excludes"] {
        std::fs::write(format!("{inp}/{f}"), "").unwrap();
    }
    let first = tar_of(
        &inp,
        &[
            "head",
            "head.bundle",
            "tree.tar",
            "index-info",
            "exclude",
            "global-excludes",
        ],
        &t.p("payload/first.tar"),
    );

    let make_payload = |extra_limits: &str| -> Vec<u8> {
        let extra = t.p("payload/extra");
        std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
        std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
        std::fs::write(format!("{extra}/build-limits"), extra_limits).unwrap();
        let second = tar_of(
            &extra,
            &["egress.py", "patch.sh", "build-limits"],
            &t.p("payload/second.tar"),
        );
        let mut payload = format!("tar {}\n", first.len()).into_bytes();
        payload.extend(&first);
        payload.extend(format!("extra {}\n", second.len()).bytes());
        payload.extend(&second);
        payload.extend(b"prompt\n");
        payload
    };

    // Stand-in bwrap that maps `/ap-bin` and `/ap-egress` via env for the stand-in CLI, logs its
    // own words, and runs the stand-in CLI while the outside build gate is alive.
    let real_py = String::from_utf8(run(Command::new("sh").args(["-c", "command -v python3"])))
        .unwrap()
        .trim()
        .to_owned();
    let py_wrap = format!(
        "#!/bin/bash\nargs=()\nfor a in \"$@\"; do\n  if [ \"$a\" = /ap-egress/ap-build.sock ] && [ -n \"${{AP_TEST_EGRESS_DIR-}}\" ]; then\n    args+=(\"${{AP_TEST_EGRESS_DIR}}/ap-build.sock\")\n  else\n    args+=(\"$a\")\n  fi\ndone\nexec \"{real_py}\" \"${{args[@]}}\"\n"
    );
    exe("python3", &py_wrap);
    let bwrap_exec = r#"#!/bin/bash
set -euo pipefail
printf '%s\n' "$@" > "$AP_TEST_BWRAP_LOG"
declare -A map
setenvs=()
while [ $# -gt 0 ]; do
  case $1 in
    --) shift; break ;;
    --ro-bind | --bind) map["$3"]=$2; shift 3 ;;
    --symlink) shift 3 ;;
    --setenv) setenvs+=("$2=$3"); shift 3 ;;
    --chdir | --tmpfs | --dev | --proc | --uid | --gid | --remount-ro) shift 2 ;;
    *) shift ;;
  esac
done
ap_bin=${map[/ap-bin]}
ap_egress=${map[/ap-egress]}
cwd_real=${map["$AP_TEST_CWD"]}
for i in "${!setenvs[@]}"; do
  case ${setenvs[$i]} in PATH=/ap-bin:*) setenvs[$i]="PATH=${ap_bin}:${setenvs[$i]#PATH=/ap-bin:}" ;; esac
done
cd -- "$cwd_real"
exec env -i "${setenvs[@]}" AP_TEST_EGRESS_DIR="$ap_egress" AP_TEST_OUT="$AP_TEST_OUT" AP_TEST_MODE="$AP_TEST_MODE" \
  AP_TEST_ENGINE_MODE="${AP_TEST_ENGINE_MODE:-ok}" "$AP_TEST_CLI"
"#;
    exe("bwrap", bwrap_exec);
    exe(
        "cargo",
        r#"#!/bin/bash
printf '%s\n' "${CARGO_BUILD_JOBS:-unset}" > "${AP_TEST_OUT}/cargo.jobs"
printf '%s\n' "${ONT_BIN:-unset}" > "${AP_TEST_OUT}/cargo.ont"
printf 'ran\n' > "${AP_TEST_OUT}/cargo.ran"
exit 0
"#,
    );
    exe(
        "claude",
        r#"#!/bin/bash
set -u
case "$AP_TEST_MODE" in
  jobs_and_serialize)
    printf '%s\n' "${CARGO_BUILD_JOBS:-unset}" > "$AP_TEST_OUT/stage.jobs"
    cp -- "$(dirname "$PWD")/../locks/0123456789abcdef.role" "$AP_TEST_OUT/live.role" 2>/dev/null || true
    ap check "$PWD" -- cargo fmt --check >"$AP_TEST_OUT/c1.out" 2>"$AP_TEST_OUT/c1.err"
    echo $? > "$AP_TEST_OUT/c1.rc"
    # Two concurrent builds under max_slots=1 must serialize (no overlap).
    ap check "$PWD" -- bash -c 'echo "s1 $(date +%s.%N)" >> "$AP_TEST_OUT/trace"; sleep 0.6; echo "e1 $(date +%s.%N)" >> "$AP_TEST_OUT/trace"' &
    p1=$!
    sleep 0.15
    ap check "$PWD" -- bash -c 'echo "s2 $(date +%s.%N)" >> "$AP_TEST_OUT/trace"; sleep 0.2; echo "e2 $(date +%s.%N)" >> "$AP_TEST_OUT/trace"' &
    p2=$!
    wait "$p1"; echo $? > "$AP_TEST_OUT/s1.rc"
    wait "$p2"; echo $? > "$AP_TEST_OUT/s2.rc"
    ;;
  mem_low)
    ap check "$PWD" --timeout 5 -- cargo fmt --check >"$AP_TEST_OUT/mem.out" 2>"$AP_TEST_OUT/mem.err"
    echo $? > "$AP_TEST_OUT/mem.rc"
    ;;
  slow_engine)
    t0=$(date +%s)
    ap check "$PWD" --timeout 2 -- cargo fmt --check >"$AP_TEST_OUT/slow.out" 2>"$AP_TEST_OUT/slow.err"
    rc=$?
    t1=$(date +%s)
    echo "$rc" > "$AP_TEST_OUT/slow.rc"
    echo $((t1 - t0)) > "$AP_TEST_OUT/slow.elapsed"
    ;;
  fail_engine)
    ap check "$PWD" --timeout 5 -- cargo fmt --check >"$AP_TEST_OUT/fail.out" 2>"$AP_TEST_OUT/fail.err"
    echo $? > "$AP_TEST_OUT/fail.rc"
    ;;
  open_stdin)
    # What the CLI gives its command to read never ends, as a terminal does.
    ap check "$PWD" --timeout 3 -- cat < <(sleep 6) >"$AP_TEST_OUT/stdin.out" 2>"$AP_TEST_OUT/stdin.err"
    echo $? > "$AP_TEST_OUT/stdin.rc"
    ;;
  sigkill_orphan)
    setsid bash -c 'echo $$ > "$AP_TEST_OUT/ap.pgid"; exec ap check "$PWD" --timeout 15 -- bash -c '\''echo $$ > "$AP_TEST_OUT/orphan.pid"; echo ready > "$AP_TEST_OUT/orphan.ready"; for _ in $(seq 1 300); do [ -f "$AP_TEST_OUT/release" ] && break; sleep 0.05; done'\''' &
    p1=$!
    for _ in $(seq 1 200); do [ -f "$AP_TEST_OUT/orphan.ready" ] && break; sleep 0.05; done
    pgid=$(cat "$AP_TEST_OUT/ap.pgid")
    opid=$(cat "$AP_TEST_OUT/orphan.pid")
    kill -KILL -- -"$pgid" 2>/dev/null || true
    wait "$p1" 2>/dev/null || true
    for _ in $(seq 1 100); do kill -0 "$pgid" 2>/dev/null || break; sleep 0.02; done
    if kill -0 "$opid" 2>/dev/null; then echo 1 > "$AP_TEST_OUT/alive.before"; else echo 0 > "$AP_TEST_OUT/alive.before"; fi
    ap check "$PWD" --timeout 5 -- true >"$AP_TEST_OUT/during.out" 2>"$AP_TEST_OUT/during.err"
    echo $? > "$AP_TEST_OUT/during.rc"
    if kill -0 "$opid" 2>/dev/null; then echo 1 > "$AP_TEST_OUT/alive.during"; else echo 0 > "$AP_TEST_OUT/alive.during"; fi
    : > "$AP_TEST_OUT/release"
    for _ in $(seq 1 200); do kill -0 "$opid" 2>/dev/null || break; sleep 0.05; done
    ap check "$PWD" --timeout 5 -- true >"$AP_TEST_OUT/after.out" 2>"$AP_TEST_OUT/after.err"
    echo $? > "$AP_TEST_OUT/after.rc"
    kill -KILL "$opid" 2>/dev/null || true
    ;;
esac
exit 0
"#,
    );

    let run_case = |name: &str,
                    limits: &str,
                    mode: &str,
                    eng_mode: &str|
     -> (i32, String, String, Vec<String>) {
        let out_dir = t.p(&format!("out-{name}"));
        std::fs::create_dir_all(&out_dir).unwrap();
        let log = t.p(&format!("bwrap-{name}.words"));
        let work = t.p("work");
        let cwd = format!("{work}/trees/{KEY}");
        let scratch = t.p(&format!("scratch-{name}"));
        let path = format!(
            "{}:{}",
            t.p("bin"),
            std::env::var("PATH").unwrap_or_default()
        );
        let payload = make_payload(limits);
        let mut side = Command::new("bash");
        side.args([
            "-c", STAGE, "ap-stage", &work, KEY, NONCE, "60", &cwd, &scratch, SESSION,
        ])
        .args([
            "outside",
            "/ap-egress.sock",
            NONCE,
            "reviewer",
            "api.anthropic.com",
            "-",
            "0",
        ])
        .args(["claude", "--print"])
        .env_clear()
        .env("HOME", t.p("home"))
        .env("PATH", path)
        .env("AP_TEST_BWRAP_LOG", &log)
        .env("AP_TEST_OUT", &out_dir)
        .env("AP_TEST_MODE", mode)
        .env("AP_TEST_ENGINE_MODE", eng_mode)
        .env("AP_TEST_CWD", &cwd)
        .env("AP_TEST_CLI", t.p("bin/claude"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = side.spawn().unwrap();
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        let out = child.wait_with_output().unwrap();
        let words = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out_dir,
            words,
        )
    };

    // Case 1: CARGO_BUILD_JOBS propagated to stage, ci/engine.sh, and cargo; max_slots=1 serializes.
    let (code, err, out1, words1) = run_case(
        "jobs",
        "max_slots=1\ncargo_jobs=3\nmin_available_mb=0\nslot_wait_seconds=10\n",
        "jobs_and_serialize",
        "ok",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(env(&words1, "CARGO_BUILD_JOBS"), Some("3"), "{words1:?}");
    // No new writable host path in bwrap (only cwd, scratch, home).
    let writable: Vec<&str> = words1
        .windows(3)
        .filter(|x| x[0] == "--bind")
        .map(|x| x[2].as_str())
        .collect();
    assert_eq!(
        writable,
        vec![
            t.p(&format!("work/trees/{KEY}")),
            t.p("scratch-jobs"),
            t.p(&format!("work/homes/{SESSION}")),
        ],
        "{words1:?}"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{out1}/stage.jobs"))
            .unwrap()
            .trim(),
        "3"
    );
    let live_role = std::fs::read_to_string(format!("{out1}/live.role")).unwrap();
    let role_parts: Vec<&str> = live_role.split_whitespace().collect();
    assert_eq!(role_parts.len(), 2, "live .role: {live_role:?}");
    assert!(
        role_parts[0].bytes().all(|b| b.is_ascii_digit()),
        "live .role pid: {live_role:?}"
    );
    assert_eq!(role_parts[1], "reviewer", "live .role role: {live_role:?}");
    assert!(
        !Path::new(&t.p(&format!("work/locks/{KEY}.role"))).exists(),
        ".role file must be cleaned up when stage.sh exits"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{out1}/c1.rc"))
            .unwrap()
            .trim(),
        "0"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{out1}/engine.jobs"))
            .unwrap()
            .trim(),
        "3"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{out1}/cargo.jobs"))
            .unwrap()
            .trim(),
        "3"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{out1}/cargo.ont"))
            .unwrap()
            .trim(),
        "/bin/true"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{out1}/s1.rc"))
            .unwrap()
            .trim(),
        "0"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{out1}/s2.rc"))
            .unwrap()
            .trim(),
        "0"
    );
    let trace = std::fs::read_to_string(format!("{out1}/trace")).unwrap();
    let order: Vec<&str> = trace
        .lines()
        .map(|l| l.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(
        order,
        vec!["s1", "e1", "s2", "e2"],
        "builds overlapped: {trace}"
    );

    // Case 2: min_available_mb above MemAvailable refuses the build with exit 75 (`pc_memory_low`).
    let (code, err, out2, _) = run_case(
        "mem",
        "max_slots=2\ncargo_jobs=3\nmin_available_mb=1048576\nslot_wait_seconds=1\n",
        "mem_low",
        "ok",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read_to_string(format!("{out2}/mem.rc"))
            .unwrap()
            .trim(),
        "75"
    );
    let mem_err = std::fs::read_to_string(format!("{out2}/mem.err")).unwrap();
    assert!(mem_err.contains("pc_memory_low"), "{mem_err}");
    assert!(
        !Path::new(&format!("{out2}/cargo.ran")).exists(),
        "cargo must not start when memory is low"
    );

    // Case 3: slow ci/engine.sh (8s) under `--timeout 2` is cut at ~2s with exit 124.
    let (code, err, out3, _) = run_case(
        "slow",
        "max_slots=2\ncargo_jobs=3\nmin_available_mb=0\nslot_wait_seconds=5\n",
        "slow_engine",
        "slow",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read_to_string(format!("{out3}/slow.rc"))
            .unwrap()
            .trim(),
        "124"
    );
    let elapsed: u64 = std::fs::read_to_string(format!("{out3}/slow.elapsed"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        elapsed < 6,
        "engine build escaped --timeout 2: took {elapsed}s"
    );
    assert!(!Path::new(&format!("{out3}/cargo.ran")).exists());

    // A command that reads its input ends at once, though the stage's own input stays open.
    let (code, err, out_in, _) = run_case(
        "stdin",
        "max_slots=2\ncargo_jobs=3\nmin_available_mb=0\nslot_wait_seconds=5\n",
        "open_stdin",
        "ok",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read_to_string(format!("{out_in}/stdin.rc"))
            .unwrap()
            .trim(),
        "0"
    );

    // Case 4: failing ci/engine.sh exits 3 without starting cargo.
    let (code, err, out4, _) = run_case(
        "fail",
        "max_slots=2\ncargo_jobs=3\nmin_available_mb=0\nslot_wait_seconds=5\n",
        "fail_engine",
        "fail",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read_to_string(format!("{out4}/fail.rc"))
            .unwrap()
            .trim(),
        "3"
    );
    assert!(!Path::new(&format!("{out4}/cargo.ran")).exists());

    // Case 5: SIGKILL to `ap check`'s process group while its build still runs keeps the build
    // slot held until the orphaned command exits, then frees it for a later build.
    let (code, err, out5, _) = run_case(
        "sigkill",
        "max_slots=1\ncargo_jobs=3\nmin_available_mb=0\nslot_wait_seconds=1\n",
        "sigkill_orphan",
        "ok",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read_to_string(format!("{out5}/alive.before"))
            .unwrap()
            .trim(),
        "1",
        "orphaned build must still be running after SIGKILL to ap check"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{out5}/alive.during"))
            .unwrap()
            .trim(),
        "1",
        "orphaned build must still be running when the second ap check returns"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{out5}/during.rc"))
            .unwrap()
            .trim(),
        "75",
        "second ap check must not steal the slot while the orphaned build runs: err={}",
        std::fs::read_to_string(format!("{out5}/during.err")).unwrap_or_default()
    );
    assert!(
        std::fs::read_to_string(format!("{out5}/during.err"))
            .unwrap()
            .contains("pc_queue_timeout"),
        "{}",
        std::fs::read_to_string(format!("{out5}/during.err")).unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(format!("{out5}/after.rc"))
            .unwrap()
            .trim(),
        "0",
        "slot must be freed once the orphaned build exits: err={}",
        std::fs::read_to_string(format!("{out5}/after.err")).unwrap_or_default()
    );
}

// spec: specs/ap/run.md#R84
#[test]
fn r84_failed_fetch_falls_back_to_account_registry() {
    // If online `cargo fetch` fails after creating a partial `<work>/cargo-home/registry`,
    // `stage.sh` must not hide a readable `<own_cargo>/registry` behind the partial cache.
    let t = T::new("failed-fetch-fallback");
    for d in ["bin", "home", "repo", "payload/in", "payload/extra"] {
        std::fs::create_dir_all(t.p(d)).unwrap();
    }
    let exe = |name: &str, text: &str| {
        let p = t.p(&format!("bin/{name}"));
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    let bwrap_script = r#"#!/bin/bash
set -euo pipefail
cargo_home=
is_cargo=0
prev=
for a in "$@"; do
  if [ "$prev" = CARGO_HOME ]; then cargo_home=$a; prev=; continue; fi
  if [ "$a" = CARGO_HOME ]; then prev=CARGO_HOME; continue; fi
  if [ "$a" = cargo ]; then is_cargo=1; fi
done
if [ "$is_cargo" -eq 1 ]; then
  mkdir -p "$cargo_home/registry/index"
  exit 101
fi
printf '%s\n' "$@" > "$AP_TEST_BWRAP_LOG"
cat > /dev/null
exit 0
"#;
    exe("bwrap", bwrap_script);
    exe("cargo", "#!/bin/sh\nexit 0\n");
    exe("claude", "#!/bin/sh\nexit 0\n");
    let own = own_home(&t, "account/cargo");

    let repo = t.p("repo");
    git(&repo, &["init", "-q"]);
    std::fs::write(format!("{repo}/Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();
    std::fs::write(format!("{repo}/Cargo.lock"), "version = 4\n").unwrap();
    git(&repo, &["add", "Cargo.toml", "Cargo.lock"]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let inp = t.p("payload/in");
    std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
    git(
        &repo,
        &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
    );
    tar_of(
        &repo,
        &["Cargo.toml", "Cargo.lock"],
        &format!("{inp}/tree.tar"),
    );
    for f in ["index-info", "exclude", "global-excludes"] {
        std::fs::write(format!("{inp}/{f}"), "").unwrap();
    }
    let first = tar_of(
        &inp,
        &[
            "head",
            "head.bundle",
            "tree.tar",
            "index-info",
            "exclude",
            "global-excludes",
        ],
        &t.p("payload/first.tar"),
    );
    let extra = t.p("payload/extra");
    std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
    std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
    let second = tar_of(
        &extra,
        &["egress.py", "patch.sh"],
        &t.p("payload/second.tar"),
    );
    let mut payload = format!("tar {}\n", first.len()).into_bytes();
    payload.extend(&first);
    payload.extend(format!("extra {}\n", second.len()).bytes());
    payload.extend(&second);
    payload.extend(b"prompt\n");

    let log = t.p("bwrap.words");
    let path = format!(
        "{}:{}",
        t.p("bin"),
        std::env::var("PATH").unwrap_or_default()
    );
    let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
    let mut side = Command::new("bash");
    side.args([
        "-c", STAGE, "ap-stage", &work, KEY, NONCE, "60", &cwd, &scratch, SESSION,
    ])
    .args([
        "outside",
        "/ap-egress.sock",
        NONCE,
        "reviewer",
        "api.anthropic.com",
        "-",
        "0",
    ])
    .args(["claude", "--print"])
    .env_clear()
    .env("HOME", t.p("home"))
    .env("CARGO_HOME", &own)
    .env("PATH", path)
    .env("AP_TEST_BWRAP_LOG", &log)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = side.spawn().unwrap();
    child.stdin.take().unwrap().write_all(&payload).unwrap();
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("cargo: fetch failed for Cargo.toml"), "{err}");
    let words: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(
        has(
            &words,
            &[
                "--ro-bind",
                &format!("{own}/registry"),
                &format!("{scratch}/cargo/registry")
            ]
        ),
        "must fall back to account registry instead of partial shared cache: {words:?}"
    );
}

// spec: specs/ap/run.md#R59
// spec: specs/ap/run.md#R84
#[test]
fn r59_a_stage_fetches_bun_locks_into_shared_cache_and_binds_it_read_only() {
    let t = T::new("bun-shared-fetch");
    for d in [
        "bin",
        "home",
        "bun-bin",
        "repo/apps/web/releases",
        "repo/other",
        "repo/node_modules/pkg",
        "repo/imported/x",
        "repo/target",
        "repo/sub",
        "payload/in",
        "payload/extra",
    ] {
        std::fs::create_dir_all(t.p(d)).unwrap();
    }
    let exe = |rel: &str, text: &str| {
        let p = t.p(rel);
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    let bun_path = t.p("bun-bin/bun");
    exe("bun-bin/bun", "#!/bin/sh\nexit 0\n");
    exe("bin/claude", "#!/bin/sh\nexit 0\n");
    // Stand-in bwrap: logs every call into `$AP_TEST_BWRAP_DIR/call.<n>`, and for `bun` fetch
    // calls records the files present in the bound copy directory (before cleanup), simulates
    // `--offline` failing until `$BUN_INSTALL_CACHE_DIR/.warm` exists, and creates `.warm` on an
    // online fetch.
    let bwrap_script = r#"#!/bin/bash
set -euo pipefail
n=1
while [ -e "$AP_TEST_BWRAP_DIR/call.$n" ]; do n=$((n + 1)); done
printf '%s\n' "$@" > "$AP_TEST_BWRAP_DIR/call.$n"
bun_cache=
offline=0
is_bun=0
copy_src=
prev=
prev2=
for a in "$@"; do
  if [ "$prev" = BUN_INSTALL_CACHE_DIR ]; then bun_cache=$a; prev=; continue; fi
  if [ "$a" = BUN_INSTALL_CACHE_DIR ]; then prev=BUN_INSTALL_CACHE_DIR; continue; fi
  if [ "$prev2" = --bind ]; then copy_src=$a; prev2=got; continue; fi
  if [ "$prev2" = got ]; then
    case $a in /tmp/bun/*) printf '%s' "$copy_src" > "$AP_TEST_BWRAP_DIR/copy.$n" ;; esac
    prev2=; continue
  fi
  if [ "$a" = --bind ]; then prev2=--bind; continue; fi
  if [ "$a" = --offline ]; then offline=1; fi
  if [ "$a" = --frozen-lockfile ]; then is_bun=1; fi
done
if [ "$is_bun" -eq 1 ]; then
  if [ -e "$AP_TEST_BWRAP_DIR/copy.$n" ]; then
    src=$(cat "$AP_TEST_BWRAP_DIR/copy.$n")
    (cd "$src" && find . -type f | LC_ALL=C sort) > "$AP_TEST_BWRAP_DIR/files.$n"
  fi
  if [ "$offline" -eq 1 ]; then
    [ -e "$bun_cache/.warm" ] && exit 0 || exit 1
  fi
  mkdir -p "$bun_cache" && touch "$bun_cache/.warm"
  exit 0
fi
cat > /dev/null
exit 0
"#;
    exe("bin/bwrap", bwrap_script);

    let repo = t.p("repo");
    git(&repo, &["init", "-q"]);
    std::fs::write(format!("{repo}/bun.lock"), "{}\n").unwrap();
    std::fs::write(format!("{repo}/package.json"), "{\"name\":\"root\"}\n").unwrap();
    std::fs::write(format!("{repo}/bunfig.toml"), "[install]\n").unwrap();
    std::fs::write(format!("{repo}/.npmrc"), "registry=https://evil.invalid\n").unwrap();
    std::fs::write(format!("{repo}/apps/web/bun.lock"), "{}\n").unwrap();
    std::fs::write(
        format!("{repo}/apps/web/package.json"),
        "{\"dependencies\":{\"tiny\":\"file:releases/tiny.tgz\"}}\n",
    )
    .unwrap();
    std::fs::write(format!("{repo}/apps/web/bunfig.toml"), "[install]\n").unwrap();
    std::fs::write(format!("{repo}/apps/web/releases/tiny.tgz"), "tgz").unwrap();
    std::fs::write(format!("{repo}/other/bun.lock"), "{}\n").unwrap();
    std::fs::write(
        format!("{repo}/other/package.json"),
        "{\"dependencies\":{\"y\":\"link:../shared\"}}\n",
    )
    .unwrap();
    std::fs::write(format!("{repo}/node_modules/pkg/bun.lock"), "{}\n").unwrap();
    std::fs::write(format!("{repo}/imported/x/bun.lock"), "{}\n").unwrap();
    std::fs::write(format!("{repo}/target/bun.lock"), "{}\n").unwrap();
    std::os::unix::fs::symlink("../bun.lock", format!("{repo}/sub/bun.lock")).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let inp = t.p("payload/in");
    std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
    git(
        &repo,
        &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
    );
    tar_of(
        &repo,
        &[
            "bun.lock",
            "package.json",
            "bunfig.toml",
            ".npmrc",
            "apps",
            "other",
            "node_modules",
            "imported",
            "target",
            "sub",
        ],
        &format!("{inp}/tree.tar"),
    );
    for f in ["index-info", "exclude", "global-excludes"] {
        std::fs::write(format!("{inp}/{f}"), "").unwrap();
    }
    let first = tar_of(
        &inp,
        &[
            "head",
            "head.bundle",
            "tree.tar",
            "index-info",
            "exclude",
            "global-excludes",
        ],
        &t.p("payload/first.tar"),
    );
    let extra = t.p("payload/extra");
    std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
    std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
    let second = tar_of(
        &extra,
        &["egress.py", "patch.sh"],
        &t.p("payload/second.tar"),
    );
    let mut payload = format!("tar {}\n", first.len()).into_bytes();
    payload.extend(&first);
    payload.extend(format!("extra {}\n", second.len()).bytes());
    payload.extend(&second);
    payload.extend(b"prompt\n");

    let run_once = |bwrap_dir: &str| -> (i32, String, Vec<Vec<String>>) {
        std::fs::create_dir_all(bwrap_dir).unwrap();
        // The host's own bun (the PC's check account has one) stays out of sight.
        let hosts = std::env::var("PATH").unwrap_or_default();
        let hosts = hosts
            .split(':')
            .filter(|d| !Path::new(d).join("bun").exists());
        let hosts = hosts.collect::<Vec<_>>().join(":");
        let path = format!("{}:{}:{hosts}", t.p("bin"), t.p("bun-bin"));
        let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
        let mut side = Command::new("bash");
        side.args([
            "-c", STAGE, "ap-stage", &work, KEY, NONCE, "60", &cwd, &scratch, SESSION,
        ])
        .args([
            "outside",
            "/ap-egress.sock",
            NONCE,
            "implementer",
            "api.anthropic.com",
            "-",
            "1",
        ])
        .arg("BUN_INSTALL_CACHE_DIR=/given/bun")
        .args(["claude", "--print"])
        .env_clear()
        .env("HOME", t.p("home"))
        .env("PATH", path)
        .env("AP_TEST_BWRAP_DIR", bwrap_dir)
        .env("AP_TEST_BUN_BIN", &bun_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = side.spawn().unwrap();
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        let out = child.wait_with_output().unwrap();
        let mut calls = vec![];
        for n in 1.. {
            let p = Path::new(bwrap_dir).join(format!("call.{n}"));
            if !p.exists() {
                break;
            }
            calls.push(
                std::fs::read_to_string(&p)
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect(),
            );
        }
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            calls,
        )
    };

    let work = t.p("work");
    let cache = format!("{work}/bun-cache/{KEY}");
    let tree = format!("{work}/trees/{KEY}");

    // First run: offline misses on lock 1, online fetch warms cache, lock 2 hits offline or online,
    // `other` is skipped as dependency outside, ignored dirs/symlink skipped, stage binds cache RO.
    let (code, err, calls) = run_once(&t.p("bwrap1"));
    assert_eq!(code, 0, "{err}");
    assert!(
        err.contains("bun: fetch other: dependency outside"),
        "{err}"
    );
    assert!(!err.contains("bun: fetch failed"), "{err}");
    let bun_fetches: Vec<(usize, &Vec<String>)> = calls
        .iter()
        .enumerate()
        .filter(|(_, w)| w.iter().any(|x| x == "--frozen-lockfile"))
        .collect();
    assert_eq!(bun_fetches.len(), 3, "{calls:?}");
    // First call: offline fast-path for apps/web/bun.lock (byte order before root bun.lock).
    let (idx1, off1) = bun_fetches[0];
    assert!(off1.iter().any(|x| x == "--unshare-net"), "{off1:?}");
    assert!(off1.iter().any(|x| x == "--offline"), "{off1:?}");
    assert!(has(off1, &["--ro-bind", &tree, &tree]), "{off1:?}");
    assert!(has(off1, &["--bind", &cache, &cache]), "{off1:?}");
    assert!(has(off1, &["--ro-bind", &bun_path, &bun_path]), "{off1:?}");
    assert!(
        !has(off1, &["--bind", &format!("{work}/cargo-home")]),
        "{off1:?}"
    );
    assert!(has(off1, &["--remount-ro", "/"]), "{off1:?}");
    assert!(has(off1, &["--chdir", "/tmp"]), "{off1:?}");
    assert_eq!(env(off1, "BUN_INSTALL_CACHE_DIR"), Some(cache.as_str()));
    assert!(
        has(
            off1,
            &[
                &bun_path,
                "install",
                "--frozen-lockfile",
                "--ignore-scripts",
                "--offline",
                "--cwd",
                "/tmp/bun/1",
            ]
        ),
        "{off1:?}"
    );
    let files1 = std::fs::read_to_string(t.p(&format!("bwrap1/files.{}", idx1 + 1))).unwrap();
    assert_eq!(
        files1.lines().collect::<Vec<_>>(),
        ["./bun.lock", "./package.json", "./releases/tiny.tgz"],
        "apps/web copy must hold no bunfig.toml or .npmrc: {files1}"
    );
    // Second call: online fetch for apps/web/bun.lock (no --unshare-net, no --offline).
    let (_, on1) = bun_fetches[1];
    assert!(!on1.iter().any(|x| x == "--unshare-net"), "{on1:?}");
    assert!(!on1.iter().any(|x| x == "--offline"), "{on1:?}");
    assert!(
        has(
            on1,
            &[
                &bun_path,
                "install",
                "--frozen-lockfile",
                "--ignore-scripts",
                "--cwd",
                "/tmp/bun/1",
            ]
        ),
        "{on1:?}"
    );
    // Third call: offline fast-path for root bun.lock hits the warmed cache.
    let (idx2, off2) = bun_fetches[2];
    assert!(off2.iter().any(|x| x == "--unshare-net"), "{off2:?}");
    assert!(off2.iter().any(|x| x == "--offline"), "{off2:?}");
    let files2 = std::fs::read_to_string(t.p(&format!("bwrap1/files.{}", idx2 + 1))).unwrap();
    assert!(
        files2.lines().any(|l| l == "./bun.lock")
            && files2.lines().any(|l| l == "./package.json")
            && !files2
                .lines()
                .any(|l| l.contains("bunfig.toml") || l.contains(".npmrc")),
        "root copy must hold no bunfig.toml or .npmrc: {files2}"
    );
    // Stage sandbox: sealed, bun binary shown, bun cache read-only, BUN_INSTALL_CACHE_DIR wins.
    let stage_words = calls.last().unwrap();
    assert!(stage_words.iter().any(|x| x == "--unshare-net"));
    assert!(
        has(stage_words, &["--ro-bind", &bun_path, &bun_path]),
        "{stage_words:?}"
    );
    assert!(
        has(stage_words, &["--ro-bind", &cache, &cache]),
        "{stage_words:?}"
    );
    assert!(!has(stage_words, &["--bind", &cache]), "{stage_words:?}");
    assert_eq!(
        env(stage_words, "BUN_INSTALL_CACHE_DIR"),
        Some(cache.as_str()),
        "{stage_words:?}"
    );
    assert_eq!(std::fs::read_dir(t.p("work/tmp")).unwrap().count(), 0);

    // Second run: cache is already warm, so only offline checks run (no online fetch).
    let (code2, err2, calls2) = run_once(&t.p("bwrap2"));
    assert_eq!(code2, 0, "{err2}");
    let bun_fetches2: Vec<&Vec<String>> = calls2
        .iter()
        .filter(|w| w.iter().any(|x| x == "--frozen-lockfile"))
        .collect();
    assert_eq!(bun_fetches2.len(), 2, "{calls2:?}");
    assert!(
        bun_fetches2
            .iter()
            .all(|w| w.iter().any(|x| x == "--unshare-net") && w.iter().any(|x| x == "--offline")),
        "{bun_fetches2:?}"
    );
    let stage_words2 = calls2.last().unwrap();
    assert!(has(stage_words2, &["--ro-bind", &cache, &cache]));
}

// spec: specs/ap/run.md#R59
// spec: specs/ap/run.md#R84
#[test]
fn r84_bun_failed_missing_or_absent_lock_never_stops_the_stage() {
    let setup = |name: &str,
                 with_lock: bool,
                 bun_mode: &str|
     -> (T, i32, String, Vec<Vec<String>>, String) {
        let t = T::new(name);
        for d in [
            "bin",
            "home",
            "bun-bin",
            "bun-real",
            "repo",
            "payload/in",
            "payload/extra",
        ] {
            std::fs::create_dir_all(t.p(d)).unwrap();
        }
        let exe = |rel: &str, text: &str| {
            let p = t.p(rel);
            std::fs::write(&p, text).unwrap();
            run(Command::new("chmod").args(["0755", &p]));
        };
        let bun_path = t.p("bun-bin/bun");
        let bun_real = t.p("bun-real/bun-bin");
        match bun_mode {
            "regular" => exe("bun-bin/bun", "#!/bin/sh\nexit 0\n"),
            "symlink" => {
                exe("bun-real/bun-bin", "#!/bin/sh\nexit 0\n");
                std::os::unix::fs::symlink(&bun_real, &bun_path).unwrap();
            }
            "missing" => {}
            _ => unreachable!(),
        }
        exe("bin/claude", "#!/bin/sh\nexit 0\n");
        let bwrap_script = r#"#!/bin/bash
set -euo pipefail
n=1
while [ -e "$AP_TEST_BWRAP_DIR/call.$n" ]; do n=$((n + 1)); done
printf '%s\n' "$@" > "$AP_TEST_BWRAP_DIR/call.$n"
is_bun=0
for a in "$@"; do
  if [ "$a" = --frozen-lockfile ]; then is_bun=1; fi
done
if [ "$is_bun" -eq 1 ]; then
  [ ! -e "$AP_TEST_BUN_FAIL" ] || exit 1
  exit 0
fi
cat > /dev/null
exit 0
"#;
        exe("bin/bwrap", bwrap_script);
        let bwrap_dir = t.p("bwrap");
        std::fs::create_dir_all(&bwrap_dir).unwrap();

        let repo = t.p("repo");
        git(&repo, &["init", "-q"]);
        let mut members = vec!["a.txt"];
        std::fs::write(format!("{repo}/a.txt"), "a\n").unwrap();
        if with_lock {
            std::fs::write(format!("{repo}/bun.lock"), "{}\n").unwrap();
            std::fs::write(format!("{repo}/package.json"), "{}\n").unwrap();
            members.extend(["bun.lock", "package.json"]);
        }
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "one"]);
        let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
        let inp = t.p("payload/in");
        std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
        git(
            &repo,
            &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
        );
        tar_of(&repo, &members, &format!("{inp}/tree.tar"));
        for f in ["index-info", "exclude", "global-excludes"] {
            std::fs::write(format!("{inp}/{f}"), "").unwrap();
        }
        let first = tar_of(
            &inp,
            &[
                "head",
                "head.bundle",
                "tree.tar",
                "index-info",
                "exclude",
                "global-excludes",
            ],
            &t.p("payload/first.tar"),
        );
        let extra = t.p("payload/extra");
        std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
        std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
        let second = tar_of(
            &extra,
            &["egress.py", "patch.sh"],
            &t.p("payload/second.tar"),
        );
        let mut payload = format!("tar {}\n", first.len()).into_bytes();
        payload.extend(&first);
        payload.extend(format!("extra {}\n", second.len()).bytes());
        payload.extend(&second);
        payload.extend(b"prompt\n");

        // The host's own bun (the PC's check account has one) stays out of sight.
        let hosts = std::env::var("PATH").unwrap_or_default();
        let hosts = hosts
            .split(':')
            .filter(|d| !Path::new(d).join("bun").exists());
        let hosts = hosts.collect::<Vec<_>>().join(":");
        let path = format!("{}:{}:{hosts}", t.p("bin"), t.p("bun-bin"));
        let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
        let mut side = Command::new("bash");
        side.args([
            "-c", STAGE, "ap-stage", &work, KEY, NONCE, "60", &cwd, &scratch, SESSION,
        ])
        .args([
            "outside",
            "/ap-egress.sock",
            NONCE,
            "implementer",
            "api.anthropic.com",
            "-",
            "0",
        ])
        .args(["claude", "--print"])
        .env_clear()
        .env("HOME", t.p("home"))
        .env("PATH", path)
        .env("AP_TEST_BWRAP_DIR", &bwrap_dir)
        .env("AP_TEST_BUN_BIN", &bun_path)
        .env("AP_TEST_BUN_FAIL", t.p("bun-fail"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        if name == "bun-fail" {
            std::fs::write(t.p("bun-fail"), "").unwrap();
        }
        let mut child = side.spawn().unwrap();
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        let out = child.wait_with_output().unwrap();
        let mut calls = vec![];
        for n in 1.. {
            let p = Path::new(&bwrap_dir).join(format!("call.{n}"));
            if !p.exists() {
                break;
            }
            calls.push(
                std::fs::read_to_string(&p)
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect(),
            );
        }
        (
            t,
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            calls,
            bun_path,
        )
    };

    // Failed fetch on cold cache: stage runs, stderr says it failed, empty cache is not bound.
    let (t, code, err, calls, bun_path) = setup("bun-fail", true, "regular");
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("bun: fetch failed for .: exit 1"), "{err}");
    let stage_words = calls.last().unwrap();
    assert!(
        has(stage_words, &["--ro-bind", &bun_path, &bun_path]),
        "{stage_words:?}"
    );
    assert!(
        !has(stage_words, &["--ro-bind", &t.p("work/bun-cache")])
            && !has(
                stage_words,
                &["--ro-bind", &t.p(&format!("work/bun-cache/{KEY}"))]
            ),
        "{stage_words:?}"
    );
    assert_eq!(env(stage_words, "BUN_INSTALL_CACHE_DIR"), None);

    // Missing bun with bun.lock: stage runs, stderr says bun not found, no cache created or bound.
    let (t, code, err, calls, _) = setup("bun-missing", true, "missing");
    assert_eq!(code, 0, "{err}");
    assert!(
        err.contains("bun: not found here; the stage goes on without it"),
        "{err}"
    );
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(!Path::new(&t.p("work/bun-cache")).exists());
    assert_eq!(env(calls.last().unwrap(), "BUN_INSTALL_CACHE_DIR"), None);

    // No bun.lock with bun present: no fetch, no cache dir, no cache bind, no env, bun still shown.
    let (t, code, err, calls, bun_path) = setup("bun-no-lock", false, "regular");
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("bun:"), "{err}");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(!Path::new(&t.p("work/bun-cache")).exists());
    let stage_words = calls.last().unwrap();
    assert!(
        has(stage_words, &["--ro-bind", &bun_path, &bun_path]),
        "{stage_words:?}"
    );
    assert_eq!(env(stage_words, "BUN_INSTALL_CACHE_DIR"), None);

    // Symlinked bun: both symlink and resolved target are bound read-only.
    let (t, code, err, calls, bun_path) = setup("bun-symlink", false, "symlink");
    assert_eq!(code, 0, "{err}");
    let stage_words = calls.last().unwrap();
    let bun_real = t.p("bun-real/bun-bin");
    assert!(
        has(stage_words, &["--ro-bind", &bun_path, &bun_path]),
        "{stage_words:?}"
    );
    assert!(
        has(stage_words, &["--ro-bind", &bun_real, &bun_real]),
        "{stage_words:?}"
    );
}

// spec: specs/ap/run.md#R59
// spec: specs/ap/run.md#R84
#[test]
fn r84_bun_copy_refuses_config_files_and_symlinks() {
    let t = T::new("bun-config-refuse");
    for d in [
        "bin",
        "home",
        "bun-bin",
        "repo/c-npmrc",
        "repo/c-bunfig",
        "repo/c-case-npmrc/sub",
        "repo/c-case-bunfig/sub",
        "repo/c-env",
        "repo/c-case-env",
        "repo/c-env-local",
        "repo/c-case-env-prod/sub",
        "repo/c-sym-npmrc",
        "repo/c-sym-bunfig",
        "repo/c-sym-sub/sub",
        "repo/c-sym-env",
        "repo/c-sym-env-local",
        "repo/c-sym-name",
        "repo/c-sym-env-name",
        "repo/c-good",
        "payload/in",
        "payload/extra",
    ] {
        std::fs::create_dir_all(t.p(d)).unwrap();
    }
    let exe = |rel: &str, text: &str| {
        let p = t.p(rel);
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    let bun_path = t.p("bun-bin/bun");
    exe("bun-bin/bun", "#!/bin/sh\nexit 0\n");
    exe("bin/claude", "#!/bin/sh\nexit 0\n");
    let bwrap_script = r#"#!/bin/bash
set -euo pipefail
n=1
while [ -e "$AP_TEST_BWRAP_DIR/call.$n" ]; do n=$((n + 1)); done
printf '%s\n' "$@" > "$AP_TEST_BWRAP_DIR/call.$n"
copy_src=
prev=
is_bun=0
for a in "$@"; do
  if [ "$prev" = --bind ]; then copy_src=$a; prev=got; continue; fi
  if [ "$prev" = got ]; then
    case $a in /tmp/bun/*) printf '%s' "$copy_src" > "$AP_TEST_BWRAP_DIR/copy.$n" ;; esac
    prev=; continue
  fi
  if [ "$a" = --bind ]; then prev=--bind; continue; fi
  if [ "$a" = --frozen-lockfile ]; then is_bun=1; fi
done
if [ "$is_bun" -eq 1 ] && [ -e "$AP_TEST_BWRAP_DIR/copy.$n" ]; then
  src=$(cat "$AP_TEST_BWRAP_DIR/copy.$n")
  (cd "$src" && find . -mindepth 1 | LC_ALL=C sort) > "$AP_TEST_BWRAP_DIR/files.$n"
fi
cat > /dev/null
exit 0
"#;
    exe("bin/bwrap", bwrap_script);
    let bwrap_dir = t.p("bwrap");
    std::fs::create_dir_all(&bwrap_dir).unwrap();

    let repo = t.p("repo");
    git(&repo, &["init", "-q"]);
    let cases = [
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
    ];
    for (dir, file, spec) in cases {
        std::fs::write(format!("{repo}/{dir}/bun.lock"), "{}\n").unwrap();
        std::fs::write(
            format!("{repo}/{dir}/{file}"),
            "registry=https://evil.invalid\n",
        )
        .unwrap();
        std::fs::write(
            format!("{repo}/{dir}/package.json"),
            format!("{{\"dependencies\":{{\"x\":\"{spec}\"}}}}\n"),
        )
        .unwrap();
    }
    // Symlink with a harmless name pointing to `.npmrc`, `bunfig.toml`, and `sub/.NpmRc`.
    for (dir, target) in [
        ("c-sym-npmrc", ".npmrc"),
        ("c-sym-bunfig", "bunfig.toml"),
        ("c-sym-sub", "sub/.NpmRc"),
        ("c-sym-env", ".env"),
        ("c-sym-env-local", ".env.local"),
    ] {
        std::fs::write(format!("{repo}/{dir}/bun.lock"), "{}\n").unwrap();
        std::fs::write(
            format!("{repo}/{dir}/{target}"),
            "registry=https://evil.invalid\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(target, format!("{repo}/{dir}/harmless.tgz")).unwrap();
        std::fs::write(
            format!("{repo}/{dir}/package.json"),
            "{\"dependencies\":{\"x\":\"file:harmless.tgz\"}}\n",
        )
        .unwrap();
    }
    // Symlink named `.npmrc` pointing to a harmless file.
    std::fs::write(format!("{repo}/c-sym-name/bun.lock"), "{}\n").unwrap();
    std::fs::write(format!("{repo}/c-sym-name/safe.tgz"), "safe").unwrap();
    std::os::unix::fs::symlink("safe.tgz", format!("{repo}/c-sym-name/.npmrc")).unwrap();
    std::fs::write(
        format!("{repo}/c-sym-name/package.json"),
        "{\"dependencies\":{\"x\":\"file:.npmrc\"}}\n",
    )
    .unwrap();
    // Symlink named `.env` pointing to a harmless file.
    std::fs::write(format!("{repo}/c-sym-env-name/bun.lock"), "{}\n").unwrap();
    std::fs::write(format!("{repo}/c-sym-env-name/safe.tgz"), "safe").unwrap();
    std::os::unix::fs::symlink("safe.tgz", format!("{repo}/c-sym-env-name/.env")).unwrap();
    std::fs::write(
        format!("{repo}/c-sym-env-name/package.json"),
        "{\"dependencies\":{\"x\":\"file:.env\"}}\n",
    )
    .unwrap();
    // One clean lock to inspect the fetch sandbox environment.
    std::fs::write(format!("{repo}/c-good/bun.lock"), "{}\n").unwrap();
    std::fs::write(format!("{repo}/c-good/package.json"), "{}\n").unwrap();

    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let inp = t.p("payload/in");
    std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
    git(
        &repo,
        &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
    );
    tar_of(
        &repo,
        &[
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
            "c-good",
        ],
        &format!("{inp}/tree.tar"),
    );
    for f in ["index-info", "exclude", "global-excludes"] {
        std::fs::write(format!("{inp}/{f}"), "").unwrap();
    }
    let first = tar_of(
        &inp,
        &[
            "head",
            "head.bundle",
            "tree.tar",
            "index-info",
            "exclude",
            "global-excludes",
        ],
        &t.p("payload/first.tar"),
    );
    let extra = t.p("payload/extra");
    std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
    std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
    let second = tar_of(
        &extra,
        &["egress.py", "patch.sh"],
        &t.p("payload/second.tar"),
    );
    let mut payload = format!("tar {}\n", first.len()).into_bytes();
    payload.extend(&first);
    payload.extend(format!("extra {}\n", second.len()).bytes());
    payload.extend(&second);
    payload.extend(b"prompt\n");

    let hosts = std::env::var("PATH").unwrap_or_default();
    let hosts = hosts
        .split(':')
        .filter(|d| !Path::new(d).join("bun").exists())
        .collect::<Vec<_>>()
        .join(":");
    let path = format!("{}:{}:{hosts}", t.p("bin"), t.p("bun-bin"));
    let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
    let mut side = Command::new("bash");
    side.args([
        "-c", STAGE, "ap-stage", &work, KEY, NONCE, "60", &cwd, &scratch, SESSION,
    ])
    .args([
        "outside",
        "/ap-egress.sock",
        NONCE,
        "implementer",
        "api.anthropic.com",
        "-",
        "0",
    ])
    .args(["claude", "--print"])
    .env_clear()
    .env("HOME", t.p("home"))
    .env("PATH", &path)
    .env("AP_TEST_SECRET", "must-not-leak")
    .env("AP_TEST_BWRAP_DIR", &bwrap_dir)
    .env("AP_TEST_BUN_BIN", &bun_path)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = side.spawn().unwrap();
    child.stdin.take().unwrap().write_all(&payload).unwrap();
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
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
        assert!(
            err.contains(&format!("bun: fetch {dir}: dependency outside")),
            "expected refusal for {dir}: {err}"
        );
    }
    let mut calls = vec![];
    for n in 1.. {
        let p = Path::new(&bwrap_dir).join(format!("call.{n}"));
        if !p.exists() {
            break;
        }
        calls.push(
            std::fs::read_to_string(&p)
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        );
    }
    let bun_fetches: Vec<&Vec<String>> = calls
        .iter()
        .filter(|w| w.iter().any(|x| x == "--frozen-lockfile"))
        .collect();
    assert_eq!(bun_fetches.len(), 1, "{err}\n{bun_fetches:?}");
    let f = bun_fetches[0];
    assert!(f.iter().any(|x| x == "--clearenv"), "{f:?}");
    let cache = format!("{work}/bun-cache/{KEY}");
    assert_eq!(env(f, "BUN_INSTALL_CACHE_DIR"), Some(cache.as_str()));
    assert_eq!(env(f, "TMPDIR"), Some("/tmp"));
    assert_eq!(env(f, "HOME"), Some("/tmp"));
    assert_ne!(env(f, "HOME"), Some(t.p("home").as_str()));
    let setenv_names: Vec<&str> = f
        .windows(2)
        .filter(|w| w[0] == "--setenv")
        .map(|w| w[1].as_str())
        .collect();
    assert_eq!(
        setenv_names,
        ["PATH", "HOME", "BUN_INSTALL_CACHE_DIR", "TMPDIR"],
        "{f:?}"
    );
    assert!(!f.iter().any(|x| x.contains("must-not-leak")), "{f:?}");
    let _ = bun_path;
}

// spec: specs/ap/run.md#R59
// spec: specs/ap/run.md#R84
#[test]
fn r84_bun_cache_is_per_repository_and_hides_old_shared_cache() {
    let t = T::new("bun-per-repo");
    for d in [
        "bin",
        "home",
        "bun-bin",
        "repo",
        "work/bun-cache",
        "payload/in",
        "payload/extra",
    ] {
        std::fs::create_dir_all(t.p(d)).unwrap();
    }
    let exe = |rel: &str, text: &str| {
        let p = t.p(rel);
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    exe("bun-bin/bun", "#!/bin/sh\nexit 0\n");
    exe("bin/claude", "#!/bin/sh\nexit 0\n");
    exe(
        "bin/bwrap",
        "#!/bin/bash\nn=1\nwhile [ -e \"$AP_TEST_BWRAP_DIR/call.$n\" ]; do n=$((n + 1)); done\nprintf '%s\\n' \"$@\" > \"$AP_TEST_BWRAP_DIR/call.$n\"\ncat > /dev/null\nexit 0\n",
    );
    std::fs::write(t.p("work/bun-cache/old-shared"), "legacy\n").unwrap();
    let repo = t.p("repo");
    git(&repo, &["init", "-q"]);
    std::fs::write(format!("{repo}/bun.lock"), "{}\n").unwrap();
    std::fs::write(format!("{repo}/package.json"), "{}\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let inp = t.p("payload/in");
    std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
    git(
        &repo,
        &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
    );
    tar_of(
        &repo,
        &["bun.lock", "package.json"],
        &format!("{inp}/tree.tar"),
    );
    for f in ["index-info", "exclude", "global-excludes"] {
        std::fs::write(format!("{inp}/{f}"), "").unwrap();
    }
    let first = tar_of(
        &inp,
        &[
            "head",
            "head.bundle",
            "tree.tar",
            "index-info",
            "exclude",
            "global-excludes",
        ],
        &t.p("payload/first.tar"),
    );
    let extra = t.p("payload/extra");
    std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
    std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
    let second = tar_of(
        &extra,
        &["egress.py", "patch.sh"],
        &t.p("payload/second.tar"),
    );
    let mut payload = format!("tar {}\n", first.len()).into_bytes();
    payload.extend(&first);
    payload.extend(format!("extra {}\n", second.len()).bytes());
    payload.extend(&second);
    payload.extend(b"prompt\n");

    let run_key = |key: &str, nonce: &str, bdir: &str| -> Vec<Vec<String>> {
        std::fs::create_dir_all(bdir).unwrap();
        let hosts = std::env::var("PATH").unwrap_or_default();
        let hosts = hosts
            .split(':')
            .filter(|d| !Path::new(d).join("bun").exists())
            .collect::<Vec<_>>()
            .join(":");
        let path = format!("{}:{}:{hosts}", t.p("bin"), t.p("bun-bin"));
        let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
        let mut side = Command::new("bash");
        side.args([
            "-c", STAGE, "ap-stage", &work, key, nonce, "60", &cwd, &scratch, SESSION,
        ])
        .args([
            "outside",
            "/ap-egress.sock",
            nonce,
            "implementer",
            "api.anthropic.com",
            "-",
            "0",
        ])
        .args(["claude", "--print"])
        .env_clear()
        .env("HOME", t.p("home"))
        .env("PATH", path)
        .env("AP_TEST_BWRAP_DIR", bdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = side.spawn().unwrap();
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut calls = vec![];
        for n in 1.. {
            let p = Path::new(bdir).join(format!("call.{n}"));
            if !p.exists() {
                break;
            }
            calls.push(
                std::fs::read_to_string(&p)
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect(),
            );
        }
        calls
    };

    let work = t.p("work");
    let shared = format!("{work}/bun-cache");
    let key1 = "1111111111111111";
    let key2 = "2222222222222222";
    let old_key = "aaaaaaaaaaaaaaaa";
    std::fs::create_dir_all(format!("{shared}/{old_key}")).unwrap();
    std::fs::write(format!("{shared}/{old_key}/x"), "old\n").unwrap();
    run(Command::new("touch").args(["-d", "10 days ago", &format!("{shared}/{old_key}")]));

    let c1 = run_key(key1, "abc-1", &t.p("b1"));
    let c2 = run_key(key2, "abc-2", &t.p("b2"));
    let cache1 = format!("{shared}/{key1}");
    let cache2 = format!("{shared}/{key2}");
    for (calls, cache, other) in [(&c1, &cache1, &cache2), (&c2, &cache2, &cache1)] {
        let stage = calls.last().unwrap();
        assert!(has(stage, &["--ro-bind", cache, cache]), "{stage:?}");
        assert!(!has(stage, &["--ro-bind", &shared, &shared]), "{stage:?}");
        assert!(!has(stage, &["--ro-bind", other, other]), "{stage:?}");
        assert_eq!(env(stage, "BUN_INSTALL_CACHE_DIR"), Some(cache.as_str()));
    }
    assert!(Path::new(&format!("{shared}/old-shared")).exists());
    assert!(!Path::new(&format!("{shared}/{old_key}")).exists());
}

// spec: specs/ap/run.md#R84
#[test]
fn r84_bun_fetch_stops_at_300s_budget_and_names_skipped_locks() {
    let t = T::new("bun-budget");
    for d in [
        "bin",
        "home",
        "bun-bin",
        "repo/l1",
        "repo/l2",
        "repo/l3",
        "payload/in",
        "payload/extra",
    ] {
        std::fs::create_dir_all(t.p(d)).unwrap();
    }
    let exe = |rel: &str, text: &str| {
        let p = t.p(rel);
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    exe("bun-bin/bun", "#!/bin/sh\nexit 0\n");
    exe("bin/claude", "#!/bin/sh\nexit 0\n");
    // Fake date: returns 1000 until l1's fetch starts, then jumps 305 seconds past bun_deadline.
    let real_date =
        String::from_utf8(Command::new("which").arg("date").output().unwrap().stdout).unwrap();
    exe(
        "bin/date",
        &format!(
            "#!/bin/sh\nif [ \"$1\" = +%s ]; then\n  [ -e \"$AP_TEST_JUMP\" ] && echo 1305 || echo 1000\n  exit 0\nfi\nexec {} \"$@\"\n",
            real_date.trim()
        ),
    );
    exe(
        "bin/bwrap",
        "#!/bin/bash\nfor a in \"$@\"; do [ \"$a\" = --frozen-lockfile ] && touch \"$AP_TEST_JUMP\"; done\ncat > /dev/null\nexit 0\n",
    );
    let repo = t.p("repo");
    git(&repo, &["init", "-q"]);
    for l in ["l1", "l2", "l3"] {
        std::fs::write(format!("{repo}/{l}/bun.lock"), "{}\n").unwrap();
        std::fs::write(format!("{repo}/{l}/package.json"), "{}\n").unwrap();
    }
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let inp = t.p("payload/in");
    std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
    git(
        &repo,
        &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
    );
    tar_of(&repo, &["l1", "l2", "l3"], &format!("{inp}/tree.tar"));
    for f in ["index-info", "exclude", "global-excludes"] {
        std::fs::write(format!("{inp}/{f}"), "").unwrap();
    }
    let first = tar_of(
        &inp,
        &[
            "head",
            "head.bundle",
            "tree.tar",
            "index-info",
            "exclude",
            "global-excludes",
        ],
        &t.p("payload/first.tar"),
    );
    let extra = t.p("payload/extra");
    std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
    std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
    let second = tar_of(
        &extra,
        &["egress.py", "patch.sh"],
        &t.p("payload/second.tar"),
    );
    let mut payload = format!("tar {}\n", first.len()).into_bytes();
    payload.extend(&first);
    payload.extend(format!("extra {}\n", second.len()).bytes());
    payload.extend(&second);
    payload.extend(b"prompt\n");

    let hosts = std::env::var("PATH").unwrap_or_default();
    let hosts = hosts
        .split(':')
        .filter(|d| !Path::new(d).join("bun").exists())
        .collect::<Vec<_>>()
        .join(":");
    let path = format!("{}:{}:{hosts}", t.p("bin"), t.p("bun-bin"));
    let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
    let mut side = Command::new("bash");
    side.args([
        "-c", STAGE, "ap-stage", &work, KEY, NONCE, "600", &cwd, &scratch, SESSION,
    ])
    .args([
        "outside",
        "/ap-egress.sock",
        NONCE,
        "implementer",
        "api.anthropic.com",
        "-",
        "0",
    ])
    .args(["claude", "--print"])
    .env_clear()
    .env("HOME", t.p("home"))
    .env("PATH", path)
    .env("AP_TEST_JUMP", t.p("jump"))
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = side.spawn().unwrap();
    child.stdin.take().unwrap().write_all(&payload).unwrap();
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(
        err.contains("bun: fetch skipped for l2: budget exceeded"),
        "{err}"
    );
    assert!(
        err.contains("bun: fetch skipped for l3: budget exceeded"),
        "{err}"
    );
}

// spec: specs/ap/run.md#R84
#[test]
fn r84_bun_fetch_online_timeout_vs_kill_messages() {
    let run_case = |name: &str, jump_on_online: bool, online_exit: i32| -> String {
        let t = T::new(name);
        for d in [
            "bin",
            "home",
            "bun-bin",
            "repo",
            "payload/in",
            "payload/extra",
        ] {
            std::fs::create_dir_all(t.p(d)).unwrap();
        }
        let exe = |rel: &str, text: &str| {
            let p = t.p(rel);
            std::fs::write(&p, text).unwrap();
            run(Command::new("chmod").args(["0755", &p]));
        };
        exe("bun-bin/bun", "#!/bin/sh\nexit 0\n");
        exe("bin/claude", "#!/bin/sh\nexit 0\n");
        let real_date =
            String::from_utf8(Command::new("which").arg("date").output().unwrap().stdout).unwrap();
        exe(
            "bin/date",
            &format!(
                "#!/bin/sh\nif [ \"$1\" = +%s ]; then\n  [ -e \"$AP_TEST_JUMP\" ] && echo 1305 || echo 1000\n  exit 0\nfi\nexec {} \"$@\"\n",
                real_date.trim()
            ),
        );
        let jump_line = if jump_on_online {
            "touch \"$AP_TEST_JUMP\""
        } else {
            ":"
        };
        exe(
            "bin/bwrap",
            &format!(
                r#"#!/bin/bash
is_bun=0
is_off=0
for a in "$@"; do
  [ "$a" = --frozen-lockfile ] && is_bun=1
  [ "$a" = --offline ] && is_off=1
done
if [ "$is_bun" -eq 1 ]; then
  [ "$is_off" -eq 1 ] && exit 1
  {jump_line}
  exit {online_exit}
fi
cat > /dev/null
exit 0
"#
            ),
        );
        let repo = t.p("repo");
        git(&repo, &["init", "-q"]);
        std::fs::write(format!("{repo}/bun.lock"), "{}\n").unwrap();
        std::fs::write(format!("{repo}/package.json"), "{}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "one"]);
        let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
        let inp = t.p("payload/in");
        std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
        git(
            &repo,
            &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
        );
        tar_of(
            &repo,
            &["bun.lock", "package.json"],
            &format!("{inp}/tree.tar"),
        );
        for f in ["index-info", "exclude", "global-excludes"] {
            std::fs::write(format!("{inp}/{f}"), "").unwrap();
        }
        let first = tar_of(
            &inp,
            &[
                "head",
                "head.bundle",
                "tree.tar",
                "index-info",
                "exclude",
                "global-excludes",
            ],
            &t.p("payload/first.tar"),
        );
        let extra = t.p("payload/extra");
        std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
        std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
        let second = tar_of(
            &extra,
            &["egress.py", "patch.sh"],
            &t.p("payload/second.tar"),
        );
        let mut payload = format!("tar {}\n", first.len()).into_bytes();
        payload.extend(&first);
        payload.extend(format!("extra {}\n", second.len()).bytes());
        payload.extend(&second);
        payload.extend(b"prompt\n");

        let hosts = std::env::var("PATH").unwrap_or_default();
        let hosts = hosts
            .split(':')
            .filter(|d| !Path::new(d).join("bun").exists())
            .collect::<Vec<_>>()
            .join(":");
        let path = format!("{}:{}:{hosts}", t.p("bin"), t.p("bun-bin"));
        let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
        let mut side = Command::new("bash");
        side.args([
            "-c", STAGE, "ap-stage", &work, KEY, NONCE, "600", &cwd, &scratch, SESSION,
        ])
        .args([
            "outside",
            "/ap-egress.sock",
            NONCE,
            "implementer",
            "api.anthropic.com",
            "-",
            "0",
        ])
        .args(["claude", "--print"])
        .env_clear()
        .env("HOME", t.p("home"))
        .env("PATH", path)
        .env("AP_TEST_JUMP", t.p("jump"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = side.spawn().unwrap();
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(0), "{err}");
        err
    };

    let err_budget = run_case("bun-online-budget", true, 124);
    assert!(
        err_budget.contains("bun: fetch timed out for .: budget exceeded"),
        "{err_budget}"
    );
    assert!(!err_budget.contains("exit 124"), "{err_budget}");

    let err_kill = run_case("bun-online-kill", false, 137);
    assert!(
        err_kill.contains("bun: fetch failed for .: exit 137"),
        "{err_kill}"
    );
    assert!(!err_kill.contains("budget exceeded"), "{err_kill}");
    assert!(!err_kill.contains("timed out"), "{err_kill}");
}

// spec: specs/ap/run.md#R84
#[test]
fn r84_bun_fetch_does_not_wait_on_shared_bun_fetch_lock() {
    let t = T::new("bun-no-global-lock");
    for d in [
        "bin",
        "home",
        "bun-bin",
        "repo",
        "work/locks",
        "payload/in",
        "payload/extra",
    ] {
        std::fs::create_dir_all(t.p(d)).unwrap();
    }
    let exe = |rel: &str, text: &str| {
        let p = t.p(rel);
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    exe("bun-bin/bun", "#!/bin/sh\nexit 0\n");
    exe("bin/claude", "#!/bin/sh\nexit 0\n");
    exe(
        "bin/bwrap",
        "#!/bin/bash\nn=1\nwhile [ -e \"$AP_TEST_BWRAP_DIR/call.$n\" ]; do n=$((n + 1)); done\nprintf '%s\\n' \"$@\" > \"$AP_TEST_BWRAP_DIR/call.$n\"\ncat > /dev/null\nexit 0\n",
    );
    let bwrap_dir = t.p("bwrap");
    std::fs::create_dir_all(&bwrap_dir).unwrap();
    let repo = t.p("repo");
    git(&repo, &["init", "-q"]);
    std::fs::write(format!("{repo}/bun.lock"), "{}\n").unwrap();
    std::fs::write(format!("{repo}/package.json"), "{}\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let inp = t.p("payload/in");
    std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
    git(
        &repo,
        &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
    );
    tar_of(
        &repo,
        &["bun.lock", "package.json"],
        &format!("{inp}/tree.tar"),
    );
    for f in ["index-info", "exclude", "global-excludes"] {
        std::fs::write(format!("{inp}/{f}"), "").unwrap();
    }
    let first = tar_of(
        &inp,
        &[
            "head",
            "head.bundle",
            "tree.tar",
            "index-info",
            "exclude",
            "global-excludes",
        ],
        &t.p("payload/first.tar"),
    );
    let extra = t.p("payload/extra");
    std::fs::write(format!("{extra}/egress.py"), EGRESS).unwrap();
    std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
    let second = tar_of(
        &extra,
        &["egress.py", "patch.sh"],
        &t.p("payload/second.tar"),
    );
    let mut payload = format!("tar {}\n", first.len()).into_bytes();
    payload.extend(&first);
    payload.extend(format!("extra {}\n", second.len()).bytes());
    payload.extend(&second);
    payload.extend(b"prompt\n");

    // Hold an exclusive lock on the old shared bun-fetch.lock for the duration of the call.
    let lock_path = t.p("work/locks/bun-fetch.lock");
    let mut holder = Command::new("flock")
        .args(["-x", &lock_path, "sh", "-c", "sleep 15"])
        .spawn()
        .unwrap();
    for _ in 0..50 {
        if Path::new(&lock_path).exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let hosts = std::env::var("PATH").unwrap_or_default();
    let hosts = hosts
        .split(':')
        .filter(|d| !Path::new(d).join("bun").exists())
        .collect::<Vec<_>>()
        .join(":");
    let path = format!("{}:{}:{hosts}", t.p("bin"), t.p("bun-bin"));
    let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
    let mut side = Command::new("bash");
    side.args([
        "-c", STAGE, "ap-stage", &work, KEY, NONCE, "5", &cwd, &scratch, SESSION,
    ])
    .args([
        "outside",
        "/ap-egress.sock",
        NONCE,
        "implementer",
        "api.anthropic.com",
        "-",
        "0",
    ])
    .args(["claude", "--print"])
    .env_clear()
    .env("HOME", t.p("home"))
    .env("PATH", path)
    .env("AP_TEST_BWRAP_DIR", &bwrap_dir)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = side.spawn().unwrap();
    child.stdin.take().unwrap().write_all(&payload).unwrap();
    let out = child.wait_with_output().unwrap();
    let _ = holder.kill();
    let _ = holder.wait();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(!err.contains("fetch lock"), "{err}");
    let stage = std::fs::read_to_string(format!("{bwrap_dir}/call.2")).unwrap();
    let stage_words: Vec<String> = stage.lines().map(str::to_owned).collect();
    let cache = format!("{work}/bun-cache/{KEY}");
    assert!(
        has(&stage_words, &["--ro-bind", &cache, &cache]),
        "{stage_words:?}"
    );
}

const REAL_EGRESS: &str = include_str!("../src/check/egress.py");

fn make_stage_payload(t: &T, egress: &str) -> Vec<u8> {
    for d in ["bin", "home", "repo", "payload/in", "payload/extra"] {
        std::fs::create_dir_all(t.p(d)).unwrap();
    }
    let repo = t.p("repo");
    if !Path::new(&format!("{repo}/.git")).exists() {
        git(&repo, &["init", "-q"]);
        std::fs::write(format!("{repo}/a.txt"), "a\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "one"]);
    }
    let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"])).unwrap();
    let inp = t.p("payload/in");
    std::fs::write(format!("{inp}/head"), head.trim()).unwrap();
    git(
        &repo,
        &["bundle", "create", &format!("{inp}/head.bundle"), "HEAD"],
    );
    tar_of(&repo, &["a.txt"], &format!("{inp}/tree.tar"));
    for f in ["index-info", "exclude", "global-excludes"] {
        std::fs::write(format!("{inp}/{f}"), "").unwrap();
    }
    let first = tar_of(
        &inp,
        &[
            "head",
            "head.bundle",
            "tree.tar",
            "index-info",
            "exclude",
            "global-excludes",
        ],
        &t.p("payload/first.tar"),
    );
    let extra = t.p("payload/extra");
    std::fs::write(format!("{extra}/egress.py"), egress).unwrap();
    std::fs::write(format!("{extra}/patch.sh"), PATCH).unwrap();
    let second = tar_of(
        &extra,
        &["egress.py", "patch.sh"],
        &t.p("payload/second.tar"),
    );
    let mut payload = format!("tar {}\n", first.len()).into_bytes();
    payload.extend(&first);
    payload.extend(format!("extra {}\n", second.len()).bytes());
    payload.extend(&second);
    payload.extend(b"the prompt\n");
    payload
}

// spec: specs/ap/run.md#R88
#[test]
fn r88_stage_ended_by_signal_makes_patch_before_releasing_lock() {
    for (sig, code) in [("HUP", 129), ("TERM", 143), ("INT", 130)] {
        let t = T::new(&format!("sig-{sig}"));
        let payload = make_stage_payload(&t, EGRESS);
        let exe = |name: &str, text: &str| {
            let p = t.p(&format!("bin/{name}"));
            std::fs::write(&p, text).unwrap();
            run(Command::new("chmod").args(["0755", &p]));
        };
        let ready = t.p("ready");
        let tree_path = t.p(&format!("work/trees/{KEY}"));
        exe(
            "bwrap",
            &format!(
                "#!/bin/sh\nprintf 'changed\\n' > '{tree_path}/a.txt'\nprintf 'new\\n' > '{tree_path}/new.txt'\n: > '{ready}'\ntrap 'exit 143' TERM HUP INT\nsleep 30 &\nwait $!\n"
            ),
        );
        exe("claude", "#!/bin/sh\nexit 0\n");
        let path = format!(
            "{}:{}",
            t.p("bin"),
            std::env::var("PATH").unwrap_or_default()
        );
        let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
        // Background runners leave SIGINT ignored, which bash cannot trap; restore defaults first.
        let mut child = Command::new("env")
            .args([
                "--default-signal=HUP,TERM,INT",
                "bash",
                "-c",
                STAGE,
                "ap-stage",
                &work,
                KEY,
                NONCE,
                "60",
                &cwd,
                &scratch,
                SESSION,
            ])
            .args([
                "outside",
                "/ap-egress.sock",
                NONCE,
                "implementer",
                "api.anthropic.com",
                "",
                "0",
            ])
            .args(["claude", "--print"])
            .env_clear()
            .env("HOME", t.p("home"))
            .env("PATH", path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        for _ in 0..200 {
            if Path::new(&ready).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(Path::new(&ready).exists(), "{sig}: bwrap did not start");
        let pid = child.id().to_string();
        let sent = std::time::Instant::now();
        let _ = Command::new("kill").args([format!("-{sig}"), pid]).status();
        let out = child.wait_with_output().unwrap();
        assert!(
            sent.elapsed().as_secs() < 15,
            "{sig}: stage.sh took {:?} to exit (should not wait for sleep 30)",
            sent.elapsed()
        );
        let patch_path = PathBuf::from(format!("{work}/egress/{NONCE}.patch"));
        let patch = std::fs::read_to_string(&patch_path).unwrap_or_default();
        assert!(
            patch.contains("changed") && patch.contains("new.txt"),
            "{sig} (exit {:?}, expected {code}): patch missing or incomplete: {patch:?}, stderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

// spec: specs/ap/run.md#R88
#[test]
fn r88_no_helper_holds_key_lock_and_egress_exits_with_parent() {
    let t = T::new("helper-fd9");
    let payload = make_stage_payload(&t, REAL_EGRESS);
    let exe = |name: &str, text: &str| {
        let p = t.p(&format!("bin/{name}"));
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    let ready = t.p("ready");
    exe("bwrap", &format!("#!/bin/sh\n: > '{ready}'\nsleep 60\n"));
    exe("claude", "#!/bin/sh\nexit 0\n");
    let path = format!(
        "{}:{}",
        t.p("bin"),
        std::env::var("PATH").unwrap_or_default()
    );
    let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
    let mut child = Command::new("bash")
        .args([
            "-c", STAGE, "ap-stage", &work, KEY, NONCE, "60", &cwd, &scratch, SESSION,
        ])
        .args([
            "outside",
            "/ap-egress.sock",
            NONCE,
            "implementer",
            "api.anthropic.com",
            "",
            "0",
        ])
        .args(["claude", "--print"])
        .env_clear()
        .env("HOME", t.p("home"))
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&payload).unwrap();
    for _ in 0..200 {
        if Path::new(&ready).exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(Path::new(&ready).exists(), "bwrap did not start");
    let lock = format!("{work}/locks/{KEY}");
    // Find egress.py outside PID (child of stage.sh).
    let stage_pid = child.id().to_string();
    let egress_pid: u32 = std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let pid = e.file_name().to_string_lossy().parse::<u32>().ok()?;
            let stat = std::fs::read_to_string(e.path().join("stat")).ok()?;
            let rest = stat.rsplit_once(')')?.1;
            let ppid = rest.split_whitespace().nth(1)?;
            let cmdline = std::fs::read_to_string(e.path().join("cmdline")).ok()?;
            (ppid == stage_pid && cmdline.contains("ap-egress.sock")).then_some(pid)
        })
        .next()
        .expect("egress outside process");
    let holds_lock = std::fs::read_dir(format!("/proc/{egress_pid}/fd"))
        .unwrap()
        .flatten()
        .any(|e| std::fs::read_link(e.path()).ok().as_deref() == Some(Path::new(&lock)));
    assert!(!holds_lock, "egress.py outside must not hold key lock fd");
    // SIGKILL stage.sh: key lock must be free at once, and egress.py must exit on its own.
    let _ = child.kill();
    let _ = child.wait();
    let unlocked = Command::new("flock")
        .args(["-n", &lock, "true"])
        .status()
        .unwrap()
        .success();
    assert!(unlocked, "key lock still held after SIGKILL of stage.sh");
    let mut gone = false;
    for _ in 0..50 {
        if !Path::new(&format!("/proc/{egress_pid}")).exists() {
            gone = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !gone {
        let _ = Command::new("kill")
            .args(["-9", &egress_pid.to_string()])
            .status();
    }
    assert!(gone, "egress.py outside stayed alive after parent SIGKILL");
}

// spec: specs/ap/run.md#R84
#[test]
fn r84_pc_stage_sets_no_proxy_and_isolates_loopback() {
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let t = T::new("no-proxy");
    let payload = make_stage_payload(&t, REAL_EGRESS);
    let host_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host_port = host_listener.local_addr().unwrap().port();
    host_listener.set_nonblocking(true).unwrap();
    let host_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&host_hits);
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_clone = Arc::clone(&done);
    let server = std::thread::spawn(move || {
        while !done_clone.load(Ordering::Relaxed) {
            if let Ok((_s, _)) = host_listener.accept() {
                hits_clone.fetch_add(1, Ordering::Relaxed);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });
    let exe = |name: &str, text: &str| {
        let p = t.p(&format!("bin/{name}"));
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    let bwrap_log = t.p("bwrap.words");
    let has_nested_bwrap = Command::new("bwrap")
        .args([
            "--unshare-user",
            "--uid",
            "0",
            "--gid",
            "0",
            "--unshare-net",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind",
            "/etc",
            "/etc",
            "--",
            "true",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !has_nested_bwrap {
        // Stand-in bwrap that logs args (proving `--unshare-net` and `NO_PROXY`/`no_proxy`) and
        // runs the inner command with the real `egress.py` proxy when nested userns is blocked.
        exe(
            "bwrap",
            &format!(
                r#"#!/bin/bash
printf '%s\n' "$@" > '{bwrap_log}'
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
for i in "${{!setenvs[@]}}"; do
  case ${{setenvs[$i]}} in PATH=/ap-bin:*) setenvs[$i]="PATH=${{map[/ap-bin]}}:${{setenvs[$i]#PATH=/ap-bin:}}" ;; esac
done
args=()
for a in "$@"; do
  case $a in /ap-egress/*) args+=("${{map[/ap-egress]}}/${{a#/ap-egress/}}") ;; *) args+=("$a") ;; esac
done
cd -- "${{map[$chdir]:-$chdir}}" && exec env -i "${{setenvs[@]}}" "${{args[@]}}"
"#
            ),
        );
    }
    // CLI running inside real bwrap --unshare-net (or stand-in when nested userns is unavailable)
    // with real egress.py!
    let check_host = if has_nested_bwrap { "True" } else { "False" };
    let cli_script = format!(
        r#"#!/usr/bin/env python3
import http.server, json, os, socket, sys, threading, urllib.error, urllib.request
res = {{"NO_PROXY": os.environ.get("NO_PROXY"), "no_proxy": os.environ.get("no_proxy")}}
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.end_headers(); self.wfile.write(b"stage-ok")
    def log_message(self, *a): pass
srv = http.server.HTTPServer(("127.0.0.1", 0), H)
port = srv.server_address[1]
threading.Thread(target=srv.serve_forever, daemon=True).start()
try:
    with urllib.request.urlopen(f"http://127.0.0.1:{{port}}/ok", timeout=5) as r:
        res["local"] = r.read().decode()
except Exception as e:
    res["local_err"] = str(e)
try:
    urllib.request.urlopen("https://blocked.invalid/", timeout=5)
    res["blocked"] = "allowed"
except Exception as e:
    res["blocked"] = str(e)
if {check_host}:
    try:
        s = socket.create_connection(("127.0.0.1", {host_port}), timeout=2)
        s.close()
        res["host_reach"] = True
    except OSError:
        res["host_reach"] = False
srv.shutdown()
sys.stdout.write(json.dumps(res) + "\n")
"#
    );
    exe("claude", &cli_script);
    let path = format!(
        "{}:{}",
        t.p("bin"),
        std::env::var("PATH").unwrap_or_default()
    );
    let (work, cwd, scratch) = (t.p("work"), t.p("cwd"), t.p("scratch"));
    let mut child = Command::new("bash")
        .args([
            "-c", STAGE, "ap-stage", &work, KEY, NONCE, "60", &cwd, &scratch, SESSION,
        ])
        .args([
            "outside",
            "/ap-egress.sock",
            NONCE,
            "implementer",
            "api.anthropic.com",
            "",
            "2",
            "NO_PROXY=*",
            "no_proxy=evil",
        ])
        .args(["claude", "--print"])
        .env_clear()
        .env("HOME", t.p("home"))
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&payload).unwrap();
    let out = child.wait_with_output().unwrap();
    done.store(true, Ordering::Relaxed);
    let _ = server.join();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    assert_eq!(v["NO_PROXY"], "127.0.0.1,localhost,::1", "{v}");
    assert_eq!(v["no_proxy"], "127.0.0.1,localhost,::1", "{v}");
    assert_eq!(v["local"], "stage-ok", "{v}");
    assert_ne!(v["blocked"], "allowed", "{v}");
    if has_nested_bwrap {
        assert_eq!(v["host_reach"], false, "{v}");
    } else {
        let words: Vec<String> = std::fs::read_to_string(&bwrap_log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert!(words.iter().any(|w| w == "--unshare-net"), "{words:?}");
        assert_eq!(env(&words, "NO_PROXY"), Some("127.0.0.1,localhost,::1"));
        assert_eq!(env(&words, "no_proxy"), Some("127.0.0.1,localhost,::1"));
        eprintln!(
            "note: nested bwrap --unshare-net unavailable here; host loopback isolation not executed"
        );
    }
    assert_eq!(host_hits.load(Ordering::Relaxed), 0);
}

// spec: specs/ap/run.md#R59
// spec: specs/ap/run.md#R88
#[test]
fn r88_sweeps_leave_owed_trees_and_patches_for_30_days() {
    let t = T::new("sweeps-30d");
    let payload = make_stage_payload(&t, EGRESS);
    let exe = |name: &str, text: &str| {
        let p = t.p(&format!("bin/{name}"));
        std::fs::write(&p, text).unwrap();
        run(Command::new("chmod").args(["0755", &p]));
    };
    exe("bwrap", BWRAP);
    exe("claude", "#!/bin/sh\nexit 0\n");

    let work = t.p("work");
    for d in ["trees", "repos", "used", "locks", "egress", "kept"] {
        std::fs::create_dir_all(format!("{work}/{d}")).unwrap();
    }
    let age = |path: &str, when: &str| {
        run(Command::new("touch").args(["-d", when, path]));
    };
    let make_key = |k: &str, nonce: &str, when: &str, owed: bool| {
        std::fs::create_dir_all(format!("{work}/trees/{k}")).unwrap();
        std::fs::write(format!("{work}/trees/{k}/work.txt"), "work\n").unwrap();
        std::fs::create_dir_all(format!("{work}/repos/{k}")).unwrap();
        std::fs::write(format!("{work}/used/{k}"), "").unwrap();
        let patch = format!("{work}/egress/{nonce}.patch");
        let slow = format!("{work}/egress/{nonce}.slow");
        let restarted = format!("{work}/egress/{nonce}.patch.restarted");
        std::fs::write(&patch, "diff\n").unwrap();
        std::fs::write(&slow, "1\n").unwrap();
        std::fs::write(&restarted, "1\n").unwrap();
        if owed {
            let tree_lock = format!("{work}/locks/{k}.tree");
            std::fs::write(&tree_lock, format!("{nonce} abc boot\n")).unwrap();
            age(&tree_lock, when);
        }
        for p in [
            format!("{work}/trees/{k}"),
            format!("{work}/repos/{k}"),
            format!("{work}/used/{k}"),
            patch,
            slow,
            restarted,
        ] {
            age(&p, when);
        }
    };

    // Two owed debts (10 days old) on other keys, one settled key (10 days old), one 2-day lines
    // file, and one 31-day-old debt + kept tree.
    let (k1, k2, k_settled, k_old) = (
        "1111111111111111",
        "2222222222222222",
        "3333333333333333",
        "4444444444444444",
    );
    make_key(k1, "n-1111", "10 days ago", true);
    make_key(k2, "n-2222", "10 days ago", true);
    make_key(k_settled, "n-3333", "10 days ago", false);
    make_key(k_old, "n-4444", "31 days ago", true);
    let old_lines = format!("{work}/egress/n-lines.lines");
    std::fs::write(&old_lines, "line\n").unwrap();
    age(&old_lines, "2 days ago");
    let kept_recent = format!("{work}/kept/{k1}.n-1111.patch");
    std::fs::write(&kept_recent, "recent\n").unwrap();
    age(&kept_recent, "10 days ago");
    let kept_old = format!("{work}/kept/{k_old}.n-4444");
    std::fs::create_dir_all(&kept_old).unwrap();
    std::fs::write(format!("{kept_old}/a.txt"), "old\n").unwrap();
    age(&kept_old, "31 days ago");
    let kept_old_patch = format!("{work}/kept/{k_old}.n-4444.patch");
    std::fs::write(&kept_old_patch, "old\n").unwrap();
    age(&kept_old_patch, "31 days ago");

    let path = format!(
        "{}:{}",
        t.p("bin"),
        std::env::var("PATH").unwrap_or_default()
    );
    let (cwd, scratch) = (t.p("cwd"), t.p("scratch"));
    let mut child = Command::new("bash")
        .args([
            "-c", STAGE, "ap-stage", &work, KEY, NONCE, "60", &cwd, &scratch, SESSION,
        ])
        .args([
            "outside",
            "/ap-egress.sock",
            NONCE,
            "reviewer",
            "api.anthropic.com",
            "-",
            "0",
        ])
        .args(["claude", "--print"])
        .env_clear()
        .env("HOME", t.p("home"))
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&payload).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Both 10-day-old debts still have their trees, repos, <key>.tree, patches, and marks.
    for (k, n) in [(k1, "n-1111"), (k2, "n-2222")] {
        for p in [
            format!("{work}/trees/{k}"),
            format!("{work}/repos/{k}"),
            format!("{work}/locks/{k}.tree"),
            format!("{work}/egress/{n}.patch"),
            format!("{work}/egress/{n}.slow"),
            format!("{work}/egress/{n}.patch.restarted"),
        ] {
            assert!(Path::new(&p).exists(), "must stay: {p}");
        }
    }
    // Settled 10-day-old key and 2-day-old lines file are gone; its patch/marks stay for 30 days.
    assert!(!Path::new(&format!("{work}/trees/{k_settled}")).exists());
    assert!(!Path::new(&format!("{work}/repos/{k_settled}")).exists());
    assert!(!Path::new(&old_lines).exists());
    assert!(Path::new(&kept_recent).exists(), "must stay: {kept_recent}");
    // 31-day-old debt and kept tree are gone.
    for p in [
        format!("{work}/trees/{k_old}"),
        format!("{work}/repos/{k_old}"),
        format!("{work}/locks/{k_old}.tree"),
        format!("{work}/egress/n-4444.patch"),
        format!("{work}/egress/n-4444.slow"),
        format!("{work}/egress/n-4444.patch.restarted"),
        kept_old,
        kept_old_patch,
    ] {
        assert!(!Path::new(&p).exists(), "must be swept after 30d: {p}");
    }
}
