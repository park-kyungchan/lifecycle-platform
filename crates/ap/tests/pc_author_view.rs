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
    let second = tar_of(&extra, &["egress.py"], &t.p("payload/second.tar"));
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
    // 1. An implementer and a fixer: their own CARGO_HOME under the scratch, the stage account's own
    //    registry and Git cache read-only in it (the login environment's CARGO_HOME, else
    //    `~/.cargo`), cargo offline, and no credentials file or config.
    for (role, given) in [
        ("implementer", true),
        ("fixer", true),
        ("implementer", false),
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
        // The scratch stays the one writable bind it was: no new writable path.
        let writable: Vec<&str> = words
            .windows(3)
            .filter(|x| x[0] == "--bind")
            .map(|x| x[2].as_str())
            .collect();
        assert_eq!(
            writable,
            [
                t.p("cwd"),
                scratch.clone(),
                t.p(&format!("work/homes/{SESSION}"))
            ],
            "{role}: {words:?}"
        );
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

    // 2. A reviewer's and a writer's view are unchanged: none of it, the request's CARGO_HOME.
    for role in ["reviewer", "writer"] {
        let t = T::new(role);
        let home = own_home(&t, "account/cargo");
        let (code, err, words) = stage(&t, role, Some(&home));
        assert_eq!(code, 0, "{role}: {err}");
        assert!(!words.is_empty(), "{role}: the sandbox ran: {err}");
        assert!(!err.contains("cargo:"), "{role}: {err}");
        assert!(
            !words.iter().any(|w| w.starts_with(&home)),
            "{role}: {words:?}"
        );
        let cargo = format!("{}/cargo", t.p("scratch"));
        assert!(
            !words.iter().any(|w| w.starts_with(&cargo)),
            "{role}: {words:?}"
        );
        assert_eq!(env(&words, "CARGO_NET_OFFLINE"), None, "{role}");
        assert_eq!(env(&words, "CARGO_HOME"), Some("/given/cargo"), "{role}");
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
