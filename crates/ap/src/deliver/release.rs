//! The release of a train landing (`specs/ap/deliver.md` R87 to R89): the binaries that hosted CI built for exactly
//! the commit to install. They are taken only when GitHub, the manifest and the binaries themselves all name it.
use super::{Call, No, Step, checked_merge, digest, git, hex64, run, scratch_file};
use crate::host::{System, args};
use crate::policy::same_repository;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// The workflow whose runs build a release for a train candidate (`specs/ap/ci.md` R17).
const TRAIN_WORKFLOW: &str = ".github/workflows/rust.yml";
/// The workflow whose runs build a release for an up-to-date landing on `main` (`specs/ap/ci.md` R17).
const MAIN_WORKFLOW: &str = ".github/workflows/release.yml";
/// The artifact's name, and the directory under `<state>` that holds its files during a call.
pub(super) const ARTIFACT: &str = "release";
const MANIFEST: &str = "manifest.json";
const FILES: [&str; 3] = ["ap", "ont", "ont-pg-corpus"];
/// The most bytes of an artifact; the three binaries are about 40 MB.
const MOST: u64 = 134_217_728;
/// A train run ends a moment after its last job, on which the landing waited.
const READS: u32 = 6;
/// A release run on `main` starts when the merge lands and finishes in about four minutes.
const MAIN_READS: u32 = 36;
/// Polls while GitHub has not yet listed the push run on `main`.
const MAIN_APPEAR_READS: u32 = 4;

/// The verified files of a release, in a private directory that goes with the value. `file` is all another
/// host needs of it: a path, and the SHA-256 its bytes have.
pub(crate) struct Release {
    dir: PathBuf,
    sha256: BTreeMap<&'static str, String>,
}
impl Release {
    pub(crate) fn file(&self, name: &str) -> Option<(String, &str)> {
        let sha256 = self.sha256.get(name)?;
        Some((self.dir.join(name).to_str()?.to_owned(), sha256))
    }
}
impl Drop for Release {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Why no release is taken.
enum Not {
    /// There is none, or it cannot be read: this host builds.
    Local(&'static str),
    /// There is one and it is another than it must be: nothing is installed.
    Differs(&'static str),
}
use Not::{Differs, Local};

/// Takes the release of the train run that tested `tip`, whose engine is the tree `engine`, into the call; says in
/// the record where the binaries come from. Without the policy's switch it does nothing.
pub(super) fn take(s: &mut impl System, c: &mut Call, tip: &str, engine: &str) -> Step<()> {
    let policy = super::policy_of(s);
    let on = |policy: &Value| crate::policy::train_release(policy).unwrap_or(false);
    // A merge that turns the switch off takes effect with its own delivery, also when a release is refused.
    if !on(&policy) || !on(&policy_at(s, c, tip)) {
        return Ok(());
    }
    let repository = c.r["repository"].as_str().unwrap_or_default();
    let merge = checked_merge(s, c, repository, tip)?;
    let mut seen =
        json!({"source": "build", "why": null, "run": null, "artifact": null, "digest": null});
    let taken = match merge.as_ref().and_then(run_spec) {
        Some(spec) => fetch(s, c, &policy, &spec, tip, engine, &mut seen)
            .map(|release| (spec.source, release)),
        None => Err(Local("no_train_run")),
    };
    let result = match taken {
        Ok((source, release)) => {
            seen["source"] = json!(source);
            c.release = Some(release);
            Ok(())
        }
        Err(Local(why)) => {
            seen["why"] = json!(why);
            Ok(())
        }
        Err(Differs(why)) => {
            (seen["source"], seen["why"]) = (Value::Null, json!(why));
            Err(No("release_differs", seen.clone()))
        }
    };
    c.rec["release"] = seen;
    result
}

/// The raw text of the host's policy as `tip` has it, or `None` when absent or unreadable.
pub(super) fn policy_text(s: &mut impl System, c: &Call, tip: &str) -> Option<String> {
    let source = crate::policy::POLICY_SOURCE;
    git(s, c, &["show", &format!("{tip}:{source}")])
}

/// The host's policy as `tip` has it; null when it has none that can be read.
fn policy_at(s: &mut impl System, c: &Call, tip: &str) -> Value {
    policy_text(s, c, tip)
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// The GitHub workflow run that built the release of a landed `merge` (`specs/ap/deliver.md` R87).
struct RunSpec {
    source: &'static str,
    workflow: &'static str,
    branch: String,
    reads: u32,
    appear_reads: u32,
    pause: Duration,
}

/// The workflow run to read for `merge`: `rust.yml` on `train/<key>` for a machine merge, or `release.yml` on
/// `main` for an up-to-date landing (`specs/ap/deliver.md` R87).
fn run_spec(merge: &Value) -> Option<RunSpec> {
    match super::field(merge, "mode").as_str() {
        Some("machine_merge") => {
            let key = merge["id"]["native_key"].as_str()?;
            let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
            (!key.is_empty() && key.bytes().all(plain)).then(|| RunSpec {
                source: "train",
                workflow: TRAIN_WORKFLOW,
                branch: format!("train/{key}"),
                reads: READS,
                appear_reads: 1,
                pause: Duration::from_secs(5),
            })
        }
        Some("up_to_date") => Some(RunSpec {
            source: "main",
            workflow: MAIN_WORKFLOW,
            branch: "main".to_owned(),
            reads: MAIN_READS,
            appear_reads: MAIN_APPEAR_READS,
            pause: Duration::from_secs(10),
        }),
        _ => None,
    }
}

fn fetch(
    s: &mut impl System,
    c: &Call,
    policy: &Value,
    spec: &RunSpec,
    tip: &str,
    engine: &str,
    seen: &mut Value,
) -> Result<Release, Not> {
    let repository = c.r["repository"].as_str().unwrap_or_default();
    let file = spec.workflow.rsplit('/').next().unwrap_or_default();
    let runs = format!(
        "repos/{repository}/actions/workflows/{file}/runs?branch={}&event=push&head_sha={tip}&per_page=20",
        spec.branch
    );
    // GitHub was asked for these runs only: an answer that names another one is refused, not passed over.
    let own = |v: &Value| {
        let name = v["full_name"].as_str();
        name.is_some_and(|n| same_repository(n, repository))
    };
    let mut left = spec.reads;
    let mut appear_left = spec.appear_reads;
    let run = loop {
        let runs = newest(&read(s, policy, repository, &runs, "workflow_runs")?, |r| {
            let home = pos_id(&r["repository"]["id"]);
            r["path"] == spec.workflow
                && r["event"] == "push"
                && r["head_branch"] == spec.branch
                && r["head_sha"] == tip
                && own(&r["repository"])
                && own(&r["head_repository"])
                && home.is_some()
                && pos_id(&r["head_repository"]["id"]) == home
        });
        let Some(run) = runs.ok_or(Differs("run"))? else {
            appear_left -= 1;
            if appear_left == 0 {
                return Err(Local("no_run"));
            }
            s.pause(spec.pause);
            continue;
        };
        left -= 1;
        if run["status"] == "completed" {
            break run;
        }
        if left == 0 {
            return Err(Local("run_not_completed"));
        }
        s.pause(spec.pause);
    };
    let run_id = pos_id(&run["id"]).ok_or(Differs("run"))?;
    let home = pos_id(&run["repository"]["id"]).ok_or(Differs("run"))?;
    seen["run"] = json!(run_id);
    if run["conclusion"] != "success" {
        return Err(Local("run_not_successful"));
    }
    let path = format!("repos/{repository}/actions/runs/{run_id}/artifacts?per_page=100");
    let mut artifacts = read(s, policy, repository, &path, "artifacts")?;
    artifacts.retain(|a| a["name"] == ARTIFACT);
    let artifact = newest(&artifacts, |a| {
        let of = &a["workflow_run"];
        pos_id(&of["id"]) == Some(run_id)
            && of["head_branch"] == spec.branch
            && of["head_sha"] == tip
            && pos_id(&of["repository_id"]) == Some(home)
            && pos_id(&of["head_repository_id"]) == Some(home)
    });
    let artifact = artifact
        .ok_or(Differs("artifact"))?
        .ok_or(Local("no_artifact"))?;
    let artifact_id = pos_id(&artifact["id"]).ok_or(Differs("artifact"))?;
    (seen["artifact"], seen["digest"]) = (json!(artifact_id), artifact["digest"].clone());
    if artifact["expired"] != false {
        return Err(Local("artifact_expired"));
    }
    if artifact["size_in_bytes"].as_u64().is_none_or(|n| n > MOST) {
        return Err(Local("artifact_too_large"));
    }
    let stated = artifact["digest"].as_str().unwrap_or_default();
    let stated = stated.strip_prefix("sha256:").filter(|d| hex64(d));
    let stated = stated.ok_or(Local("artifact_without_digest"))?;
    let path = format!("repos/{repository}/actions/artifacts/{artifact_id}/zip");
    let archive = download(s, c, policy, repository, &path).ok_or(Local("download_failed"))?;
    if digest(&archive) != stated {
        return Err(Differs("digest"));
    }
    let files = unpack(&archive)?;
    let manifest: Value = serde_json::from_slice(files[MANIFEST]).unwrap_or_default();
    let sha256: BTreeMap<&'static str, String> =
        FILES.iter().map(|n| (*n, digest(files[n]))).collect();
    let says = manifest["commit"] == tip
        && manifest["engine_tree"] == engine
        && pos_id(&manifest["run_id"]) == Some(run_id)
        && manifest["files"] == json!(sha256);
    if !says {
        return Err(Differs("manifest"));
    }
    let release = Release {
        dir: Path::new(&c.state).join(ARTIFACT),
        sha256,
    };
    let schema = git(s, c, &["show", &format!("{tip}:{}", super::SCHEMA)]);
    let schema = schema.ok_or(Local("not_written"))?;
    let written = place(&release.dir, &files, schema.as_bytes());
    written.map_err(|_| Local("not_written"))?;
    try_out(s, c, &release, tip, engine)?;
    Ok(release)
}

/// A positive integer GitHub id; None for missing, null, zero or another type.
fn pos_id(v: &Value) -> Option<u64> {
    v.as_u64().filter(|&n| n > 0)
}

/// The newest of `all`, once every one of them has a positive id and is `right`: None when one is not.
fn newest(all: &[Value], right: impl Fn(&Value) -> bool) -> Option<Option<Value>> {
    let ok = all.iter().all(|v| pos_id(&v["id"]).is_some() && right(v));
    ok.then(|| all.iter().max_by_key(|v| pos_id(&v["id"])).cloned())
}

/// The list `member` of an answer of GitHub; paged or truncated answers are not read.
fn read(
    s: &mut impl System,
    policy: &Value,
    repository: &str,
    path: &str,
    member: &str,
) -> Result<Vec<Value>, Not> {
    let argv = args(&["api", path]);
    let reply = crate::gate::call_gh(s, policy, Some(repository), &argv, &Value::Null, 15_000);
    let body: Option<Value> = reply
        .ok()
        .filter(|r| r.success)
        .and_then(|r| serde_json::from_slice(&r.stdout).ok());
    let list = body.and_then(|b| {
        let total = b["total_count"].as_u64()?;
        let items = b[member].as_array()?;
        (total == items.len() as u64).then(|| items.clone())
    });
    list.ok_or(Local("github_unreadable"))
}

/// The bytes of a download that ended well within two minutes and `MOST` bytes; the kernel holds it to both.
fn download(
    s: &mut impl System,
    c: &Call,
    policy: &Value,
    repository: &str,
    path: &str,
) -> Option<Vec<u8>> {
    let mut env = c.env.clone();
    if let Some(token) = crate::gate::stage_token(s, policy, repository).ok()? {
        env.retain(|(k, _)| k != "GH_TOKEN");
        env.push(("GH_TOKEN".into(), token));
    }
    let most = format!("--fsize={MOST}");
    let argv = args(&[
        "prlimit",
        &most,
        "timeout",
        "--kill-after=5",
        "120",
        "gh",
        "api",
        path,
    ]);
    let mut out = scratch_file(Path::new(&c.state))?;
    let null = || {
        std::fs::File::options()
            .read(true)
            .write(true)
            .open("/dev/null")
    };
    let files = [null().ok()?, out.try_clone().ok()?, null().ok()?];
    let child = {
        let _launching = crate::host::LAUNCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.launch(&argv, &env, &c.state, files)
    };
    if !child.ok()?.wait().ok()?.success() {
        return None;
    }
    let mut bytes = vec![];
    out.rewind().ok()?;
    out.take(MOST).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// The files of the archive, by name: exactly the manifest and `FILES`, each once and each a plain file. Nothing is
/// extracted here and `place` writes under these names only, so no entry can name another place. The workflow
/// stores the files without compression; another method is not read.
fn unpack(archive: &[u8]) -> Result<BTreeMap<&str, &[u8]>, Not> {
    let entries = entries(archive).ok_or(Local("archive_unreadable"))?;
    let mut files = BTreeMap::new();
    for (name, mode, method, data) in entries {
        let known = name == MANIFEST || FILES.contains(&name);
        let plain = matches!(mode & 0o170_000, 0 | 0o100_000);
        if !known || !plain || files.insert(name, data).is_some() {
            return Err(Differs("archive"));
        }
        if method != 0 {
            return Err(Local("archive_unreadable"));
        }
    }
    if files.len() == FILES.len() + 1 {
        Ok(files)
    } else {
        Err(Differs("archive"))
    }
}

/// An entry of a ZIP file: its name, its Unix mode, its method and its bytes as they are stored.
type Entry<'a> = (&'a str, u32, usize, &'a [u8]);
/// The entries the directory at the end of a ZIP file without a comment lists; None when it cannot be read.
fn entries(b: &[u8]) -> Option<Vec<Entry<'_>>> {
    let number = |at: usize, n: usize| {
        let field = b.get(at..at.checked_add(n)?)?;
        Some(field.iter().rev().fold(0, |v, x| v << 8 | usize::from(*x)))
    };
    let end = b.len().checked_sub(22)?;
    let mut at = number(end + 16, 4)?;
    let mut all = vec![];
    if number(end, 4)? != 0x0605_4b50 {
        return None;
    }
    for _ in 0..number(end + 10, 2)? {
        if number(at, 4)? != 0x0201_4b50 {
            return None;
        }
        let (name, extra, comment) = (
            number(at + 28, 2)?,
            number(at + 30, 2)?,
            number(at + 32, 2)?,
        );
        let local = number(at + 42, 4)?;
        let data = local + 30 + number(local + 26, 2)? + number(local + 28, 2)?;
        all.push((
            std::str::from_utf8(b.get(at + 46..at + 46 + name)?).ok()?,
            u32::try_from(number(at + 38, 4)? >> 16).ok()?,
            number(at + 10, 2)?,
            b.get(data..data.checked_add(number(at + 20, 4)?)?)?,
        ));
        at += 46 + name + extra + comment;
    }
    Some(all)
}

/// Writes the binaries and the schema of the commit to a new directory that only this account can enter. What a
/// killed call left there is removed first.
fn place(dir: &Path, files: &BTreeMap<&str, &[u8]>, schema: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if dir.symlink_metadata().is_ok() {
        std::fs::remove_dir_all(dir)?;
    }
    std::fs::DirBuilder::new().mode(0o700).create(dir)?;
    let binaries = FILES.iter().map(|n| (*n, files[n]));
    for (name, bytes) in binaries.chain([("work.schema.json", schema)]) {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(dir.join(name))?
            .write_all(bytes)?;
    }
    Ok(())
}

/// The binaries themselves: each names what it was built from, and does one thing that reads no store and writes
/// nothing: `ap` checks this host's delivery request, `ont` reads the schema of the commit, the corpus program
/// prints its help.
fn try_out(
    s: &mut impl System,
    c: &Call,
    release: &Release,
    tip: &str,
    engine: &str,
) -> Result<(), Not> {
    let at = |name: &str| format!("{}/{name}", release.dir.display());
    for (name, wanted) in [("ap", tip), ("ont", engine)] {
        let said = run(s, &at(name), args(&["--version"]), 10_000);
        let said = said.ok_or(Local("does_not_run"))?;
        let words: Vec<&str> = said.split_whitespace().collect();
        if words.len() != 3 || words[0] != name || words[2] != wanted {
            return Err(Differs("version"));
        }
    }
    let schema = at("work.schema.json");
    let tests: [(&str, &[&str], &Value); 3] = [
        ("ap", &["deliver", "check"], c.r),
        ("ont", &["schema", "gen", &schema], &Value::Null),
        ("ont-pg-corpus", &["help"], &Value::Null),
    ];
    for (name, words, input) in tests {
        let reply = s.call(&at(name), &args(words), input, 30_000);
        if !reply.is_ok_and(|r| r.success) {
            return Err(Local("self_test_failed"));
        }
    }
    Ok(())
}
