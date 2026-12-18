//! The scoped run (`specs/ap/scope.md`): `crates/ap/src/check/scoped.py` in scratch repositories, with fakes
//! for `cargo`, `python3` and `./check` that log their words, and the map of this repository.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::unit::drive::scoped_run_line;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const SCOPED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/check/scoped.py");
const TMP: &str = env!("CARGO_TARGET_TMPDIR");

static COUNT: AtomicUsize = AtomicUsize::new(0);

struct Run {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Run {
    /// The commands the script printed, without their `scope: ` prefix.
    fn commands(&self) -> Vec<&str> {
        self.out
            .lines()
            .filter_map(|l| l.strip_prefix("scope: "))
            .collect()
    }
}

/// A scratch directory holding a repository (`repo`), the fakes (`bin`) and a temporary directory (`tmp`).
struct Sandbox {
    root: PathBuf,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn fake_script(name: &str, exit: i32, notes: &[&str], removes_its_directory: bool) -> String {
    let mut s = format!("#!/bin/sh\nprintf '%s\\n' \"{name} $*\" >> \"$SCOPE_LOG\"\n");
    s += "printf '%s|%s|%s\\n' \"$CHECK_SKIPS\" \"$(wc -c < \"$CHECK_SKIPS\" | tr -d ' ')\" \"${CHECK_SKIPS_KEEP:-unset}\" >> \"$SCOPE_LOG.env\"\n";
    for id in notes {
        s += &format!("echo {id} >> \"$CHECK_SKIPS\"\n");
    }
    if removes_its_directory {
        s += "rm -rf \"$(dirname \"$CHECK_SKIPS\")\"\n";
    }
    s + &format!("exit {exit}\n")
}

/// A test file that cites a spec clause; the word is split so that the trace of this file does not read it.
fn cite(spec: &str) -> String {
    format!("// {}: {spec}#R1\n#[test]\nfn t() {{}}\n", "spec")
}

fn path_of(name: &str) -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':')
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("no {name} on PATH"))
        .to_str()
        .unwrap()
        .to_owned()
}

impl Sandbox {
    fn new() -> Sandbox {
        let n = COUNT.fetch_add(1, Ordering::SeqCst);
        let root = Path::new(TMP).join(format!("scope-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for d in ["repo", "bin", "tmp"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let s = Sandbox { root };
        for tool in ["cargo", "python3"] {
            s.fake(tool, 0, &[]);
        }
        s
    }
    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }
    fn write(&self, rel: &str, text: &str) {
        let p = self.repo().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    fn fake(&self, name: &str, exit: i32, notes: &[&str]) {
        use std::os::unix::fs::PermissionsExt;
        let p = self.root.join("bin").join(name);
        fs::write(&p, fake_script(name, exit, notes, false)).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    /// The script `./check` of the repository: it must be written before `init`.
    fn fake_check(&self, exit: i32, notes: &[&str], removes_its_directory: bool) {
        use std::os::unix::fs::PermissionsExt;
        let p = self.repo().join("check");
        fs::write(&p, fake_script("check", exit, notes, removes_its_directory)).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn map(&self, components: Value) {
        self.write(
            "map.json",
            &serde_json::to_string_pretty(&json!({ "components": components })).unwrap(),
        );
    }
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "-c", "core.fsmonitor=false"])
            .args(args)
            .current_dir(self.repo())
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Invented")
            .env("GIT_AUTHOR_EMAIL", "invented@example.invalid")
            .env("GIT_COMMITTER_NAME", "Invented")
            .env("GIT_COMMITTER_EMAIL", "invented@example.invalid")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
    /// Commit what is written, and make that commit `origin/main` when `origin` says so.
    fn init(&self, origin: bool) {
        self.git(&["init", "-q", "-b", "work"]);
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "base"]);
        if origin {
            self.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        }
    }
    fn run(&self) -> Run {
        let bin = self.root.join("bin");
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = Command::new(path_of("python3"))
            .args(["-I", "-B", SCOPED])
            .current_dir(self.repo())
            .env_clear()
            .env("PATH", path)
            .env("HOME", &self.root)
            .env("TMPDIR", self.root.join("tmp"))
            .env("SCOPE_LOG", self.root.join("log"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(
            fs::read_dir(self.root.join("tmp"))
                .unwrap()
                .next()
                .is_none(),
            "the script left a file in its temporary directory"
        );
        Run {
            code: out.status.code(),
            out: String::from_utf8(out.stdout).unwrap(),
            err: String::from_utf8(out.stderr).unwrap(),
        }
    }
    /// What the fakes were called with, one line each.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
    /// For each call, the `CHECK_SKIPS` file, its size at the start and `CHECK_SKIPS_KEEP`.
    fn envs(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.root.join("log.env"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.split('|').map(str::to_owned).collect())
            .collect()
    }
}

/// A scratch repository of one crate `xcrate` whose components are `a` (the crate's sources, tests `one` and
/// `two`), `b` (one file of them, test `three`), `nt` (a file, no test) and `specs`.
fn crate_world() -> Sandbox {
    let w = Sandbox::new();
    w.write("crates/x/Cargo.toml", "[package]\nname = \"xcrate\"\n");
    for f in ["a.rs", "b.rs", "c.rs", "n.rs"] {
        w.write(&format!("crates/x/src/{f}"), "fn f() {}\n");
    }
    for t in ["one", "two", "three"] {
        w.write(&format!("crates/x/tests/{t}.rs"), "#[test]\nfn t() {}\n");
    }
    w.map(json!([
        {"name": "a", "paths": ["crates/x/src/"], "tests": ["crates/x/tests/one.rs", "crates/x/tests/two.rs"]},
        {"name": "b", "paths": ["crates/x/src/b.rs"], "tests": ["crates/x/tests/three.rs"]},
        {"name": "nt", "paths": ["crates/x/src/n.rs"], "tests": []},
        {"name": "specs", "paths": ["specs/"], "tests": []}
    ]));
    w
}

// spec: specs/ap/scope.md#R2
// spec: specs/ap/scope.md#R4
#[test]
fn scope_runs_one_cargo_call_a_crate_with_every_test() {
    let w = crate_world();
    w.init(true);
    // Three paths of two components, one of them the more specific: one call, each test once.
    w.write("crates/x/src/a.rs", "fn f() { 1; }\n");
    w.write("crates/x/src/c.rs", "fn f() { 2; }\n");
    w.write("crates/x/src/b.rs", "fn f() { 3; }\n");
    let r = w.run();
    assert_eq!(r.code, Some(0), "{}{}", r.out, r.err);
    let want = "cargo test --locked -p xcrate --test one --test two --test three";
    assert_eq!(r.commands(), [want], "{}", r.out);
    assert_eq!(w.calls(), [want]);
    // Only the more specific component's test for the path it holds alone.
    let w = crate_world();
    w.init(true);
    w.write("crates/x/src/b.rs", "fn f() { 3; }\n");
    let r = w.run();
    assert_eq!(r.commands(), ["cargo test --locked -p xcrate --test three"]);
    // A diff with no changed path runs nothing and passes.
    let w = crate_world();
    w.init(true);
    let r = w.run();
    assert_eq!((r.code, r.out.as_str(), w.calls().len()), (Some(0), "", 0));
}

// spec: specs/ap/scope.md#R3
#[test]
fn scope_an_unmapped_path_is_exit_3() {
    let w = crate_world();
    w.init(true);
    w.write("z.txt", "z\n");
    w.write("notes.txt", "n\n");
    w.write("crates/x/src/n.rs", "fn f() { 1; }\n");
    w.write("crates/x/src/a.rs", "fn f() { 1; }\n");
    let r = w.run();
    // Every unmapped path, sorted, one a line, and not one command, even for the path that is mapped.
    assert_eq!(r.code, Some(3), "{}{}", r.out, r.err);
    assert_eq!(
        r.err,
        "scope_unmapped\ncrates/x/src/n.rs\nnotes.txt\nz.txt\n"
    );
    assert_eq!(r.out, "");
    assert!(w.calls().is_empty(), "{:?}", w.calls());
}

// spec: specs/ap/scope.md#R1
#[test]
fn scope_untracked_files_count_and_no_base_is_exit_2() {
    let w = crate_world();
    w.init(true);
    // An untracked file, a rename (both paths) and a deleted file are changed paths.
    w.write("crates/x/src/new.rs", "fn f() {}\n");
    w.git(&["mv", "crates/x/src/b.rs", "crates/x/src/b2.rs"]);
    let r = w.run();
    assert_eq!(r.code, Some(0), "{}{}", r.out, r.err);
    // The old path of the rename meets `b`, the new one and the untracked file meet `a`: three tests.
    assert_eq!(
        r.commands(),
        ["cargo test --locked -p xcrate --test one --test two --test three"]
    );
    // A commit after the merge base counts as well, and a path changed twice is one path.
    let w = crate_world();
    w.init(true);
    w.write("crates/x/src/c.rs", "fn f() { 1; }\n");
    w.git(&["commit", "-q", "-a", "-m", "next"]);
    w.write("crates/x/src/c.rs", "fn f() { 2; }\n");
    let r = w.run();
    assert_eq!(
        r.commands(),
        ["cargo test --locked -p xcrate --test one --test two"]
    );
    // No `origin/main`: exit 2, the code first, and nothing runs, never an empty diff in its place.
    let w = crate_world();
    w.init(false);
    w.write("crates/x/src/c.rs", "fn f() { 1; }\n");
    let r = w.run();
    assert_eq!(r.code, Some(2), "{}{}", r.out, r.err);
    assert!(r.err.starts_with("scope_no_base"), "{}", r.err);
    assert_eq!((r.out.as_str(), w.calls().len()), ("", 0));
    // `origin/main` that shares no commit with HEAD has no merge base.
    let w = crate_world();
    w.init(false);
    w.git(&["checkout", "-q", "--orphan", "other"]);
    w.git(&["commit", "-q", "--allow-empty", "-m", "other"]);
    w.git(&["update-ref", "refs/remotes/origin/main", "work"]);
    w.write("crates/x/src/c.rs", "fn f() { 1; }\n");
    let r = w.run();
    assert_eq!(r.code, Some(2), "{}{}", r.out, r.err);
    assert!(r.err.starts_with("scope_no_base"), "{}", r.err);
}

// spec: specs/ap/scope.md#R1
#[test]
fn scope_writes_nothing_in_the_worktree() {
    let w = crate_world();
    w.init(true);
    w.write("crates/x/src/c.rs", "fn f() { 1; }\n");
    w.write("crates/x/src/new.rs", "fn f() {}\n");
    // One plain status first settles the index; the snapshots then read without touching it.
    w.git(&["status", "--porcelain"]);
    let snap = || {
        (
            w.git(&["--no-optional-locks", "status", "--porcelain"]),
            fs::read(w.repo().join(".git/index")).unwrap(),
        )
    };
    let before = snap();
    let r = w.run();
    assert_eq!(r.code, Some(0), "{}{}", r.out, r.err);
    let after = snap();
    assert_eq!(before, after);
}

// spec: specs/ap/scope.md#R2
// spec: specs/ap/scope.md#R3
#[test]
fn scope_python_in_source_and_shell_tests_and_the_citing_tests() {
    let w = Sandbox::new();
    w.write("crates/x/Cargo.toml", "[package]\nname = \"xcrate\"\n");
    w.write("crates/x/src/q/m.rs", "fn f() {}\n");
    w.write("crates/x/src/q/mod.rs", "fn f() {}\n");
    w.write("crates/x/src/s.rs", "fn f() {}\n");
    w.write("ci/test_p.py", "x = 1\n");
    w.write("ci/run.sh", "echo\n");
    w.write("specs/s.md", "- R1: x\n");
    w.write("crates/x/tests/cite.rs", &cite("specs/s.md"));
    w.write("crates/x/tests/other.rs", &cite("specs/t.md"));
    w.map(json!([
        {"name": "q", "paths": ["crates/x/src/q/"], "tests": ["crates/x/src/q/m.rs", "ci/test_p.py"]},
        {"name": "mq", "paths": ["crates/x/src/q/mod.rs"], "tests": ["crates/x/src/q/mod.rs"]},
        {"name": "sh", "paths": ["crates/x/src/s.rs"], "tests": ["ci/run.sh"]},
        {"name": "cite", "paths": ["crates/x/tests/cite.rs"], "tests": ["crates/x/tests/cite.rs", "crates/x/tests/other.rs"]},
        {"name": "specs", "paths": ["specs/"], "tests": []}
    ]));
    w.init(true);
    w.write("crates/x/src/q/m.rs", "fn f() { 1; }\n");
    w.write("crates/x/src/q/mod.rs", "fn f() { 1; }\n");
    let r = w.run();
    assert_eq!(r.code, Some(0), "{}{}", r.out, r.err);
    assert_eq!(
        r.commands(),
        [
            "cargo test --locked -p xcrate --lib -- q::m q",
            "python3 -I -B -m unittest discover -s ci -p test_p.py"
        ]
    );
    // A shell test needs arguments: it is not run, and a component with nothing else is unmapped.
    let w2 = Sandbox::new();
    w2.write("ci/run.sh", "echo\n");
    w2.write("s.rs", "x\n");
    w2.map(json!([{"name": "sh", "paths": ["s.rs"], "tests": ["ci/run.sh"]}]));
    w2.init(true);
    w2.write("s.rs", "y\n");
    let r = w2.run();
    assert_eq!(r.code, Some(3), "{}{}", r.out, r.err);
    assert_eq!(r.err, "scope_unmapped\ns.rs\n");
    // A changed spec file also runs the tests that cite it (and not the others), then `./check content` once.
    let w3 = Sandbox::new();
    w3.write("crates/x/Cargo.toml", "[package]\nname = \"xcrate\"\n");
    w3.write("specs/s.md", "- R1: x\n");
    w3.write("specs/u.md", "- R1: x\n");
    w3.write("crates/x/tests/cite.rs", &cite("specs/s.md"));
    w3.write("crates/x/tests/other.rs", &cite("specs/t.md"));
    w3.map(json!([
        {"name": "cite", "paths": ["crates/x/tests/cite.rs"], "tests": ["crates/x/tests/cite.rs", "crates/x/tests/other.rs"]},
        {"name": "specs", "paths": ["specs/"], "tests": []}
    ]));
    w3.fake_check(0, &[], false);
    w3.init(true);
    w3.write("specs/s.md", "- R1: y\n");
    w3.write("specs/u.md", "- R1: y\n");
    let r = w3.run();
    assert_eq!(r.code, Some(0), "{}{}", r.out, r.err);
    assert_eq!(
        r.commands(),
        [
            "cargo test --locked -p xcrate --test cite",
            "./check content"
        ]
    );
}

// spec: specs/ap/scope.md#R3
#[test]
fn scope_content_docs_specs_and_engine_run_their_check_once() {
    let w = Sandbox::new();
    w.write("content/c.md", "c\n");
    w.write("docs/d.md", "d\n");
    w.write("specs/s.md", "s\n");
    w.write("engine/crates/e/src/lib.rs", "e\n");
    w.write("engine/specs/e.md", "e\n");
    w.map(json!([
        {"name": "engine", "paths": ["engine/"], "tests": ["engine/crates/e/tests/t.rs"]},
        {"name": "content", "paths": ["content/"], "tests": []}
    ]));
    w.fake_check(0, &[], false);
    w.init(true);
    for p in [
        "content/c.md",
        "docs/d.md",
        "specs/s.md",
        "engine/specs/e.md",
        "engine/crates/e/src/lib.rs",
    ] {
        w.write(p, "changed\n");
    }
    let r = w.run();
    assert_eq!(r.code, Some(0), "{}{}", r.out, r.err);
    // Never the whole `./check`, and a Rust test of the separate engine workspace is the engine check's.
    assert_eq!(r.commands(), ["./check content", "./check engine"]);
    assert_eq!(w.calls(), ["check content", "check engine"]);
}

// spec: specs/ap/scope.md#R4
#[test]
fn scope_the_exit_is_the_first_non_zero_one_and_the_rest_still_run() {
    let w = Sandbox::new();
    w.write("crates/x/Cargo.toml", "[package]\nname = \"xcrate\"\n");
    w.write("crates/x/src/a.rs", "a\n");
    w.write("crates/x/tests/one.rs", "t\n");
    w.write("ci/test_p.py", "x = 1\n");
    w.write("docs/d.md", "d\n");
    w.map(json!([
        {"name": "a", "paths": ["crates/x/src/a.rs"], "tests": ["crates/x/tests/one.rs", "ci/test_p.py"]}
    ]));
    w.fake_check(9, &[], false);
    w.init(true);
    w.fake("cargo", 5, &[]);
    w.fake("python3", 7, &[]);
    w.write("crates/x/src/a.rs", "b\n");
    w.write("docs/d.md", "e\n");
    let r = w.run();
    assert_eq!(r.code, Some(5), "{}{}", r.out, r.err);
    assert_eq!(
        r.commands(),
        [
            "cargo test --locked -p xcrate --test one",
            "python3 -I -B -m unittest discover -s ci -p test_p.py",
            "./check content"
        ]
    );
    assert_eq!(w.calls().len(), 3);
}

// spec: specs/ap/scope.md#R6
#[test]
fn scope_each_command_has_a_check_skips_file_of_its_own_and_noted_ids_end_exit_4() {
    let w = Sandbox::new();
    w.write("crates/x/Cargo.toml", "[package]\nname = \"xcrate\"\n");
    w.write("crates/x/src/a.rs", "a\n");
    w.write("crates/x/tests/one.rs", "t\n");
    w.write("ci/test_p.py", "x = 1\n");
    w.write("docs/d.md", "d\n");
    w.map(json!([
        {"name": "a", "paths": ["crates/x/src/a.rs"], "tests": ["crates/x/tests/one.rs", "ci/test_p.py"]}
    ]));
    // `./check` removes its directory at its exit, and its ids are read all the same.
    w.fake_check(0, &["check-id"], true);
    w.init(true);
    w.fake("cargo", 0, &["door-pc", "run-systemd"]);
    w.fake("python3", 0, &["door-pc"]);
    w.write("crates/x/src/a.rs", "b\n");
    w.write("docs/d.md", "e\n");
    let r = w.run();
    // Not a pass and not a stop: every command ran, each id once in the order of its first note.
    assert_eq!(r.code, Some(4), "{}{}", r.out, r.err);
    assert_eq!(r.commands().len(), 3);
    assert_eq!(r.err, "scope_skipped door-pc run-systemd check-id\n");
    let envs = w.envs();
    assert_eq!(envs.len(), 3);
    let files: std::collections::BTreeSet<&str> = envs.iter().map(|e| e[0].as_str()).collect();
    assert_eq!(files.len(), 3, "a file of its own each: {envs:?}");
    for e in &envs {
        let name = Path::new(&e[0]);
        assert!(
            name.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("ids."),
            "{e:?}"
        );
        assert!(
            name.parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("check-skips."),
            "{e:?}"
        );
        assert!(!name.exists(), "removed after the command: {e:?}");
        assert_eq!(e[1], "0", "empty at the start: {e:?}");
    }
    // Only `./check` is told to keep the file, as it keeps one it is given.
    assert_eq!(envs.iter().filter(|e| e[2] != "unset").count(), 1);
    assert_eq!(envs[2][2], envs[2][0]);
    // A failure comes first, and the line is still written.
    w.fake("cargo", 5, &["door-pc"]);
    let r = w.run();
    assert_eq!(r.code, Some(5), "{}{}", r.out, r.err);
    assert!(r.err.starts_with("scope_skipped door-pc"), "{}", r.err);
    // No id noted: a pass, and no line.
    let w = crate_world();
    w.init(true);
    w.write("crates/x/src/c.rs", "fn f() { 1; }\n");
    let r = w.run();
    assert_eq!((r.code, r.err.as_str()), (Some(0), ""));
}

// spec: specs/ap/scope.md#R2
#[test]
fn map_every_ap_source_meets_a_component_with_existing_tests() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let map: Value =
        serde_json::from_str(&fs::read_to_string(root.join("map.json")).unwrap()).unwrap();
    let components = map["components"].as_array().unwrap();
    let strings = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_owned())
            .collect()
    };
    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                out.push(p.strip_prefix(root).unwrap().to_str().unwrap().to_owned());
            }
        }
    }
    let mut files = vec![];
    walk(&root.join("crates/ap/src"), &root, &mut files);
    files.sort();
    assert!(files.len() > 70, "{}", files.len());
    let mut faults = vec![];
    for f in &files {
        // The most specific component: the longest entry of `paths`; a tie goes to the first.
        let mut best: Option<(usize, &Value)> = None;
        for c in components {
            for p in strings(&c["paths"]) {
                let meets = f == &p || (p.ends_with('/') && f.starts_with(&p));
                if meets && best.is_none_or(|(n, _)| p.len() > n) {
                    best = Some((p.len(), c));
                }
            }
        }
        let Some((_, c)) = best else {
            faults.push(format!("{f}: no component"));
            continue;
        };
        let name = c["name"].as_str().unwrap();
        let tests = strings(&c["tests"]);
        let runs = |t: &String| {
            root.join(t).is_file()
                && (t.ends_with(".py") || t.ends_with(".rs"))
                && !t.starts_with("engine/")
        };
        if name == "ap" || name == "crates" {
            faults.push(format!("{f}: falls to {name}"));
        } else if !tests.iter().any(runs) {
            faults.push(format!("{f}: component {name} has no test that runs"));
        }
    }
    assert!(faults.is_empty(), "{faults:#?}");
    // The component `ap` keeps only what no other names: no source file of the crate is a `ap` path of its own.
    let ap = components.iter().find(|c| c["name"] == "ap").unwrap();
    assert_eq!(strings(&ap["paths"]), ["crates/ap/"]);
}

/// The lines of `text` that print a skip with no `skipped(CHECK_SKIPS, "<id>")` of a declared row beside them
/// (three lines before or after the end of the statement).
fn unnoted_skip_prints(text: &str, rows: &[String]) -> Vec<usize> {
    let lines: Vec<&str> = text.lines().collect();
    let site = |l: &str| {
        let rest = l.trim().strip_prefix("skipped(CHECK_SKIPS, \"")?;
        let id = rest.strip_suffix("\");")?;
        rows.iter().any(|r| r == id).then_some(())
    };
    let mut bad = vec![];
    for (i, line) in lines.iter().enumerate() {
        if !["eprintln!", "println!", "writeln!"]
            .iter()
            .any(|m| line.contains(m))
        {
            continue;
        }
        let end = (i..lines.len().min(i + 6))
            .find(|&j| lines[j].contains(';'))
            .unwrap_or(i);
        let statement = lines[i..=end].join(" ").to_lowercase();
        if !statement.contains("skipped") {
            continue;
        }
        let (lo, hi) = (i.saturating_sub(3), (end + 4).min(lines.len()));
        if !lines[lo..hi].iter().any(|l| site(l).is_some()) {
            bad.push(i + 1);
        }
    }
    bad
}

// spec: specs/ap/check.md#R22
#[test]
fn skip_a_test_that_prints_a_skip_notes_the_id_of_a_declared_row() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let table: Value =
        serde_json::from_str(&fs::read_to_string(root.join("ci/skips.json")).unwrap()).unwrap();
    let rows: Vec<String> = table["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    // The scan sees what it must: a print with no call, a call of an id that is no row, and the two good forms.
    let bad =
        "fn t() {\n    if x {\n        eprintln!(\"skipped: no x\");\n        return;\n    }\n}\n";
    assert_eq!(unnoted_skip_prints(bad, &rows), [3]);
    let unknown = "    eprintln!(\"skipped: no x\");\n    skipped(CHECK_SKIPS, \"no-such-row\");\n";
    assert_eq!(unnoted_skip_prints(unknown, &rows), [1]);
    let good = "    eprintln!(\"skipped: no x\");\n    skipped(CHECK_SKIPS, \"door-pc\");\n";
    assert!(unnoted_skip_prints(good, &rows).is_empty());
    let split = "    let _ = writeln!(\n        std::io::stderr(),\n        \"door: Skipped (pc)\"\n    );\n    skipped(CHECK_SKIPS, \"door-pc\");\n";
    assert!(unnoted_skip_prints(split, &rows).is_empty());
    let mut files: Vec<PathBuf> = fs::read_dir(root.join("crates/ap/tests"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs") && !p.ends_with("scope.rs"))
        .collect();
    files.sort();
    assert!(files.len() > 20);
    let mut faults = vec![];
    for f in files {
        let text = fs::read_to_string(&f).unwrap();
        for n in unnoted_skip_prints(&text, &rows) {
            faults.push(format!("{}:{n}", f.file_name().unwrap().to_str().unwrap()));
        }
    }
    assert!(
        faults.is_empty(),
        "a skip is printed and no row's id is noted: {faults:?}"
    );
}

// spec: specs/ap/scope.md#R5
#[test]
fn packet_names_a_changed_scoped_run_or_a_removed_test() {
    let map = |tests: &[&str]| {
        json!({"components": [
            {"name": "a", "tests": tests},
            {"name": "b", "tests": ["t/b.rs"]}
        ]})
        .to_string()
    };
    let (two, one) = (map(&["t/a1.rs", "t/a2.rs"]), map(&["t/a1.rs"]));
    // Nothing weaker: no line.
    assert_eq!(scoped_run_line(&["crates/ap/src/run.rs"], None, None), None);
    assert_eq!(scoped_run_line(&["map.json"], Some(&two), Some(&two)), None);
    // A test added, a map not read, a path of another name: no line.
    assert_eq!(scoped_run_line(&["map.json"], Some(&one), Some(&two)), None);
    assert_eq!(scoped_run_line(&["map.json"], None, Some(&one)), None);
    assert_eq!(
        scoped_run_line(&["crates/ap/src/check/scoped.pyc"], None, None),
        None
    );
    // The script changed.
    let line = scoped_run_line(&["a.rs", "crates/ap/src/check/scoped.py"], None, None).unwrap();
    assert_eq!(
        line,
        "scoped run weakened: crates/ap/src/check/scoped.py changed"
    );
    // A test removed from a component, named with the component.
    let line = scoped_run_line(&["map.json"], Some(&two), Some(&one)).unwrap();
    assert_eq!(line, "scoped run weakened: component a lost t/a2.rs");
    // A component dropped loses its tests; both facts in one line.
    let head = json!({"components": [{"name": "a", "tests": ["t/a1.rs", "t/a2.rs"]}]}).to_string();
    let line = scoped_run_line(
        &["map.json", "crates/ap/src/check/scoped.py"],
        Some(&two),
        Some(&head),
    )
    .unwrap();
    assert_eq!(
        line,
        "scoped run weakened: crates/ap/src/check/scoped.py changed; component b lost t/b.rs"
    );
}
