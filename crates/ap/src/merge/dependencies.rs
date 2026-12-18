//! The dependency changes of a Dependabot pull request (`specs/ap/review.md` R9, `specs/ap/merge.md` R24).
//!
//! `compute` reads git at the base and at the head of the pull request, never the pull request's
//! text, and writes `dependency-changes.md`: for each changed lock file, manifest and workflow,
//! each package or action with its old and new version (or pin), marked `NEW` when the base's lock
//! files (or workflows) hold no package (action) of that name. `new_names` reads the marks back.
use crate::host::Failure;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The name of the file written beside the review's prompt.
pub(crate) const FILE: &str = "dependency-changes.md";
/// The heading of the section of the review's prompt that names the file (`Path:` and `SHA-256:` lines).
pub(crate) const SECTION: &str = "\n## Dependency changes\n";
/// The mark of a package or action the base does not hold.
const NEW: &str = "NEW";

type Versions = BTreeMap<String, BTreeSet<String>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    CargoLock,
    CargoToml,
    BunLock,
    PackageLock,
    PackageJson,
    Workflow,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Ecosystem {
    Cargo,
    Npm,
    Actions,
}

impl Kind {
    fn of(path: &str) -> Option<Kind> {
        let name = path.rsplit('/').next().unwrap_or(path);
        match name {
            "Cargo.lock" => Some(Kind::CargoLock),
            "Cargo.toml" => Some(Kind::CargoToml),
            "bun.lock" => Some(Kind::BunLock),
            "package-lock.json" => Some(Kind::PackageLock),
            "package.json" => Some(Kind::PackageJson),
            _ => {
                let rest = path.strip_prefix(".github/workflows/")?;
                (!rest.contains('/') && (rest.ends_with(".yml") || rest.ends_with(".yaml")))
                    .then_some(Kind::Workflow)
            }
        }
    }
    fn is_lock(self) -> bool {
        matches!(self, Kind::CargoLock | Kind::BunLock | Kind::PackageLock)
    }
    fn ecosystem(self) -> Ecosystem {
        match self {
            Kind::CargoLock | Kind::CargoToml => Ecosystem::Cargo,
            Kind::BunLock | Kind::PackageLock | Kind::PackageJson => Ecosystem::Npm,
            Kind::Workflow => Ecosystem::Actions,
        }
    }
    fn parse(self, text: &str) -> Versions {
        match self {
            Kind::CargoLock => cargo_lock(text),
            Kind::CargoToml => cargo_toml(text),
            Kind::BunLock => bun_lock(text),
            Kind::PackageLock => package_lock(text),
            Kind::PackageJson => package_json(text),
            Kind::Workflow => workflow(text),
        }
    }
}

fn put(out: &mut Versions, name: &str, version: &str) {
    if !name.is_empty() && !version.is_empty() {
        out.entry(name.to_owned())
            .or_default()
            .insert(version.to_owned());
    }
}

/// The quoted string value of `key = "value"` (or `key: "value"`) at the start of `line`.
fn quoted<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.trim().strip_prefix(key)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start().strip_prefix('"')?;
    rest.split_once('"').map(|(v, _)| v)
}

fn cargo_lock(text: &str) -> Versions {
    let mut out = Versions::new();
    let mut open = false;
    let (mut name, mut version) = (String::new(), String::new());
    for line in text.lines().chain(["[["]) {
        if line.starts_with('[') {
            if open {
                put(&mut out, &name, &version);
            }
            open = line.trim() == "[[package]]";
            name.clear();
            version.clear();
        } else if open {
            if let Some(v) = quoted(line, "name") {
                name = v.to_owned();
            } else if let Some(v) = quoted(line, "version") {
                version = v.to_owned();
            }
        }
    }
    out
}

/// The dependency a header of a manifest names (`[dependencies.name]`), or whether it holds a table of them.
enum Section {
    Other,
    Table,
    One(String),
}

fn cargo_section(header: &str) -> Section {
    const KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let h = header.trim().trim_start_matches('[').trim_end_matches(']');
    if KINDS
        .iter()
        .any(|k| h == *k || h.ends_with(&format!(".{k}")))
    {
        return Section::Table;
    }
    for k in KINDS {
        let at = if let Some(rest) = h.strip_prefix(&format!("{k}.")) {
            Some(rest)
        } else {
            h.split_once(&format!(".{k}.")).map(|(_, rest)| rest)
        };
        if let Some(name) = at {
            return Section::One(name.trim_matches(['"', '\'']).to_owned());
        }
    }
    Section::Other
}

fn cargo_toml(text: &str) -> Versions {
    let mut out = Versions::new();
    let mut section = Section::Other;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            section = cargo_section(line);
            continue;
        }
        match &section {
            Section::Other => {}
            Section::One(name) => {
                if let Some(v) = quoted(line, "version") {
                    put(&mut out, name, v);
                }
            }
            Section::Table => {
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                let name = key.trim().trim_matches(['"', '\'']);
                let value = value.trim();
                if let Some(v) = value.strip_prefix('"') {
                    if let Some((v, _)) = v.split_once('"') {
                        put(&mut out, name, v);
                    }
                } else if let Some(at) = value.find("version") {
                    let rest = value[at..].trim_start_matches("version").trim_start();
                    if let Some(rest) = rest.strip_prefix('=')
                        && let Some(rest) = rest.trim_start().strip_prefix('"')
                        && let Some((v, _)) = rest.split_once('"')
                    {
                        put(&mut out, name, v);
                    }
                }
            }
        }
    }
    out
}

/// `name@version` split at its last `@` that is not the first byte.
fn split_at_version(spec: &str) -> Option<(&str, &str)> {
    let at = spec.rfind('@').filter(|i| *i > 0)?;
    Some((&spec[..at], &spec[at + 1..]))
}

fn bun_lock(text: &str) -> Versions {
    let mut out = Versions::new();
    let mut in_packages = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("\"packages\"") {
            in_packages = true;
            continue;
        }
        if !in_packages || !line.starts_with('"') {
            continue;
        }
        // `"key": ["name@version", ...]`
        let Some((_, rest)) = line[1..].split_once("\": [\"") else {
            continue;
        };
        if let Some((spec, _)) = rest.split_once('"')
            && let Some((name, version)) = split_at_version(spec)
        {
            put(&mut out, name, version);
        }
    }
    out
}

fn package_lock(text: &str) -> Versions {
    let mut out = Versions::new();
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return out;
    };
    if let Some(packages) = v["packages"].as_object() {
        for (path, p) in packages {
            let Some((_, name)) = path.rsplit_once("node_modules/") else {
                continue;
            };
            if let Some(version) = p["version"].as_str() {
                put(&mut out, name, version);
            }
        }
    } else if let Some(deps) = v["dependencies"].as_object() {
        for (name, p) in deps {
            if let Some(version) = p["version"].as_str() {
                put(&mut out, name, version);
            }
        }
    }
    out
}

fn package_json(text: &str) -> Versions {
    let mut out = Versions::new();
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return out;
    };
    for table in [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ] {
        for (name, range) in v[table].as_object().into_iter().flatten() {
            if let Some(range) = range.as_str() {
                put(&mut out, name, range);
            }
        }
    }
    out
}

fn workflow(text: &str) -> Versions {
    let mut out = Versions::new();
    for line in text.lines() {
        let line = line.trim().trim_start_matches("- ").trim_start();
        let Some(value) = line.strip_prefix("uses:") else {
            continue;
        };
        let (value, comment) = match value.split_once('#') {
            Some((v, c)) => (v, c.trim()),
            None => (value, ""),
        };
        let value = value.trim().trim_matches(['"', '\'']);
        if value.starts_with("./") || value.starts_with("docker://") {
            continue;
        }
        let Some((name, pin)) = value.split_once('@') else {
            continue;
        };
        let pin = if comment.is_empty() {
            pin.to_owned()
        } else {
            format!("{pin} # {comment}")
        };
        put(&mut out, name, &pin);
    }
    out
}

fn show(set: &BTreeSet<String>) -> String {
    if set.is_empty() {
        "(none)".to_owned()
    } else {
        set.iter().cloned().collect::<Vec<_>>().join(", ")
    }
}

/// The text of `dependency-changes.md` for the pull request whose merge base with its trunk is `base`
/// and whose head is `head`, read with `git` (one call of the closure is one Git command's words).
pub(crate) fn compute(
    git: &mut dyn FnMut(&[&str]) -> Result<String, Failure>,
    base: &str,
    head: &str,
) -> Result<String, Failure> {
    let listing = |git: &mut dyn FnMut(&[&str]) -> Result<String, Failure>, rev: &str| {
        let out = git(&["ls-tree", "-r", "--name-only", "-z", rev])?;
        Ok::<BTreeSet<String>, Failure>(
            out.split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect(),
        )
    };
    let at_base = listing(git, base)?;
    let at_head = listing(git, head)?;
    let changed = git(&[
        "diff",
        "--no-renames",
        "--ignore-submodules=none",
        "--name-only",
        "-z",
        base,
        head,
    ])?;
    let files: BTreeMap<&str, Kind> = changed
        .split('\0')
        .filter_map(|p| Kind::of(p).map(|k| (p, k)))
        .collect();

    // What the base holds: every name of every lock file (every workflow's actions) of an ecosystem.
    let mut held: BTreeMap<Ecosystem, BTreeSet<String>> = BTreeMap::new();
    let read = |git: &mut dyn FnMut(&[&str]) -> Result<String, Failure>,
                rev: &str,
                listed: &BTreeSet<String>,
                path: &str| {
        if listed.contains(path) {
            git(&["show", &format!("{rev}:{path}")])
        } else {
            Ok(String::new())
        }
    };
    for path in &at_base {
        let Some(kind) = Kind::of(path) else { continue };
        if kind.is_lock() || kind == Kind::Workflow {
            let text = read(git, base, &at_base, path)?;
            held.entry(kind.ecosystem())
                .or_default()
                .extend(kind.parse(&text).into_keys());
        }
    }

    let mut out = format!("# Dependency changes\n\nbase: {base}\nhead: {head}\n");
    let mut any = false;
    for (path, kind) in files {
        let old = kind.parse(&read(git, base, &at_base, path)?);
        let new = kind.parse(&read(git, head, &at_head, path)?);
        let known = held.get(&kind.ecosystem());
        let mut lines = vec![];
        for name in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
            let (o, n) = (old.get(name), new.get(name));
            if o == n {
                continue;
            }
            let (o, n) = (
                o.cloned().unwrap_or_default(),
                n.cloned().unwrap_or_default(),
            );
            let mark = if !n.is_empty() && !known.is_some_and(|k| k.contains(name)) {
                format!(" {NEW}")
            } else {
                String::new()
            };
            lines.push(format!("- {name}: {} -> {}{mark}", show(&o), show(&n)));
        }
        if lines.is_empty() {
            continue;
        }
        any = true;
        out.push_str(&format!("\n## {path}\n\n{}\n", lines.join("\n")));
    }
    if !any {
        out.push_str("\nNo package or action changed.\n");
    }
    Ok(out)
}

/// The names marked `NEW` in the text of `dependency-changes.md`, each once.
pub(crate) fn new_names(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|l| {
            let l = l.strip_prefix("- ")?.strip_suffix(&format!(" {NEW}"))?;
            l.split_once(": ").map(|(name, _)| name.to_owned())
        })
        .collect()
}

/// Whether `reason` names `name`: the name stands between bytes that cannot belong to a name.
pub(crate) fn names(reason: &str, name: &str) -> bool {
    let name_byte = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '@');
    reason.match_indices(name).any(|(at, _)| {
        let before = reason[..at].chars().next_back();
        let after = reason[at + name.len()..].chars().next();
        !before.is_some_and(|c| name_byte(c) || c == '.')
            && !after.is_some_and(&name_byte)
            && !(after == Some('.')
                && reason[at + name.len() + 1..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphanumeric))
    })
}

/// The path and the SHA-256 the last dependency section of the review's prompt records.
pub(crate) fn recorded(prompt: &str) -> Option<(String, String)> {
    let section = &prompt[prompt.rfind(SECTION)? + SECTION.len()..];
    let line = |key: &str| {
        section
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    Some((line("Path: ")?, line("SHA-256: ")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `compute` over two trees given as `(path, text)` lists, with a fake `git`.
    fn changes(base: &[(&str, &str)], head: &[(&str, &str)]) -> String {
        let tree = |rev: &str| if rev == "base" { base } else { head };
        let mut git = |args: &[&str]| -> Result<String, Failure> {
            Ok(match args[0] {
                "ls-tree" => tree(args[args.len() - 1])
                    .iter()
                    .map(|(p, _)| format!("{p}\0"))
                    .collect(),
                "diff" => {
                    let (b, h) = (tree("base"), tree("head"));
                    let mut paths: BTreeSet<&str> = BTreeSet::new();
                    fn at<'a>(s: &[(&'a str, &'a str)], p: &str) -> Option<&'a str> {
                        s.iter().find(|(q, _)| *q == p).map(|x| x.1)
                    }
                    for (p, _) in b.iter().chain(h) {
                        if at(b, p) != at(h, p) {
                            paths.insert(p);
                        }
                    }
                    paths.into_iter().map(|p| format!("{p}\0")).collect()
                }
                "show" => {
                    let (rev, path) = args[1].split_once(':').unwrap();
                    tree(rev)
                        .iter()
                        .find(|(p, _)| *p == path)
                        .map(|x| x.1.to_owned())
                        .unwrap()
                }
                other => panic!("{other}"),
            })
        };
        compute(&mut git, "base", "head").unwrap_or_else(|_| panic!("compute"))
    }

    fn line_of<'a>(out: &'a str, name: &str) -> &'a str {
        out.lines()
            .find(|l| l.starts_with(&format!("- {name}: ")))
            .unwrap_or_else(|| panic!("no line for {name} in {out}"))
    }

    /// A bumped package carries no mark, a new one carries NEW, and an untouched one is absent.
    fn assert_bump_and_new(out: &str, bumped: (&str, &str), new: &str) {
        let l = line_of(out, bumped.0);
        assert!(l.contains(bumped.1) && !l.ends_with(" NEW"), "{l}");
        assert!(line_of(out, new).ends_with(" NEW"), "{out}");
        assert_eq!(new_names(out), BTreeSet::from([new.to_owned()]), "{out}");
    }

    #[test]
    fn cargo_lock_marks_a_new_package_and_not_a_bump() {
        let old = "[[package]]\nname = \"serde\"\nversion = \"1.0.1\"\n\n[[package]]\nname = \"same\"\nversion = \"2.0.0\"\n";
        let new = "[[package]]\nname = \"serde\"\nversion = \"1.0.2\"\n\n[[package]]\nname = \"same\"\nversion = \"2.0.0\"\n\n[[package]]\nname = \"fresh\"\nversion = \"0.1.0\"\n";
        let out = changes(&[("Cargo.lock", old)], &[("Cargo.lock", new)]);
        assert_bump_and_new(&out, ("serde", "1.0.1 -> 1.0.2"), "fresh");
        assert!(!out.contains("same"));
    }

    #[test]
    fn cargo_toml_workspace_and_target_dependencies() {
        let old = "[workspace.dependencies]\nserde = \"1.0.1\"\n\n[target.'cfg(unix)'.dependencies]\nlibc = { version = \"0.2.1\", features = [\"x\"] }\n";
        let new = "[workspace.dependencies]\nserde = \"1.0.2\"\nnewdep = \"0.3.0\"\n\n[target.'cfg(unix)'.dependencies]\nlibc = { version = \"0.2.2\", features = [\"x\"] }\n";
        // The lock file of the base holds serde and libc, so the bumps are unmarked.
        let lock = "[[package]]\nname = \"serde\"\nversion = \"1.0.1\"\n\n[[package]]\nname = \"libc\"\nversion = \"0.2.1\"\n";
        let out = changes(
            &[("Cargo.toml", old), ("Cargo.lock", lock)],
            &[("Cargo.toml", new), ("Cargo.lock", lock)],
        );
        assert_bump_and_new(&out, ("serde", "1.0.1 -> 1.0.2"), "newdep");
        let l = line_of(&out, "libc");
        assert!(l.contains("0.2.1 -> 0.2.2") && !l.ends_with(" NEW"), "{l}");
        // A new package of a target table is marked too.
        let new2 = format!("{new}\n[target.'cfg(windows)'.dependencies]\nwinapi = \"0.3.9\"\n");
        let out = changes(
            &[("Cargo.toml", old), ("Cargo.lock", lock)],
            &[("Cargo.toml", &new2), ("Cargo.lock", lock)],
        );
        assert!(line_of(&out, "winapi").ends_with(" NEW"), "{out}");
    }

    #[test]
    fn bun_lock_marks_a_new_package_and_not_a_bump() {
        let old = "{\n  \"lockfileVersion\": 1,\n  \"packages\": {\n    \"left-pad\": [\"left-pad@1.0.0\", \"\", {}, \"sha512-a\"],\n  }\n}\n";
        let new = "{\n  \"lockfileVersion\": 1,\n  \"packages\": {\n    \"left-pad\": [\"left-pad@1.1.0\", \"\", {}, \"sha512-b\"],\n    \"@scope/fresh\": [\"@scope/fresh@2.0.0\", \"\", {}, \"sha512-c\"],\n  }\n}\n";
        let out = changes(&[("bun.lock", old)], &[("bun.lock", new)]);
        assert_bump_and_new(&out, ("left-pad", "1.0.0 -> 1.1.0"), "@scope/fresh");
    }

    #[test]
    fn package_lock_marks_a_new_package_and_not_a_bump() {
        let old = r#"{"packages":{"":{"name":"app"},"node_modules/chalk":{"version":"4.0.0"}}}"#;
        let new = r#"{"packages":{"":{"name":"app"},"node_modules/chalk":{"version":"4.1.0"},"node_modules/chalk/node_modules/fresh":{"version":"1.0.0"}}}"#;
        let out = changes(&[("package-lock.json", old)], &[("package-lock.json", new)]);
        assert_bump_and_new(&out, ("chalk", "4.0.0 -> 4.1.0"), "fresh");
    }

    #[test]
    fn package_json_marks_a_new_package_and_not_a_bump() {
        let old = r#"{"dependencies":{"chalk":"^4.0.0"},"devDependencies":{"jest":"^29.0.0"}}"#;
        let new = r#"{"dependencies":{"chalk":"^4.1.0"},"devDependencies":{"jest":"^29.0.0","fresh":"^1.0.0"}}"#;
        // The lock file of the base holds chalk, so the bump is not new.
        let lock = r#"{"packages":{"node_modules/chalk":{"version":"4.0.0"}}}"#;
        let out = changes(
            &[("package.json", old), ("package-lock.json", lock)],
            &[("package.json", new), ("package-lock.json", lock)],
        );
        assert_bump_and_new(&out, ("chalk", "^4.0.0 -> ^4.1.0"), "fresh");
        assert!(!out.contains("jest"));
    }

    #[test]
    fn workflow_marks_a_new_action_and_not_a_repin() {
        let old = "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@111 # v3\n";
        let new = "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@222 # v4\n      - uses: actions/cache@abc # v4\n      - uses: ./local\n";
        let out = changes(
            &[(".github/workflows/ci.yml", old)],
            &[(".github/workflows/ci.yml", new)],
        );
        assert_bump_and_new(
            &out,
            ("actions/checkout", "111 # v3 -> 222 # v4"),
            "actions/cache",
        );
    }

    #[test]
    fn recorded_reads_the_last_section_of_a_prompt() {
        let prompt = format!("text\n{SECTION}\nPath: /a/b.md\nSHA-256: abc\n");
        assert_eq!(
            recorded(&prompt),
            Some(("/a/b.md".to_owned(), "abc".to_owned()))
        );
        assert_eq!(recorded("text\n"), None);
        assert_eq!(recorded(&format!("{SECTION}\nPath: /a\n")), None);
    }
}
