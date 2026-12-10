//! The pinned merge-tree acceptance test (`specs/ap/deliver.md` R75), shared by `ap deliver`,
//! `ap deliver accepts`, and the merge train (`specs/ap/merge.md` R5, R10).
//!
//! Commit and parent resolution runs in the caller's clone with `--no-replace-objects`; `merge-base`
//! and `merge-tree --write-tree` run in a hand-made temporary bare repository whose
//! `objects/info/alternates` names the clone's absolute object directory, invoked through
//! `/usr/bin/env -i` so no caller `GIT_*` variable, local clone configuration, `info/attributes`,
//! `/etc/gitattributes`, replace ref, or working-tree `.gitattributes` can change the answer.
//! This module reads no store, makes no network call, takes no lock and installs nothing.
use crate::host::{Answer, System};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const ENV_BIN: &str = "/usr/bin/env";
const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const DEFAULT_HOME: &str = "/nonexistent";

const PINNED_CONFIG: [&str; 18] = [
    "-c",
    "merge.renames=true",
    "-c",
    "merge.renameLimit=0",
    "-c",
    "diff.renameLimit=0",
    "-c",
    "merge.directoryRenames=false",
    "-c",
    "merge.renormalize=false",
    "-c",
    "core.autocrlf=false",
    "-c",
    "diff.algorithm=myers",
    "-c",
    "merge.default=text",
    "-c",
    "core.attributesFile=/dev/null",
];

/// Verdict of the pinned tree test for one commit of a clone (`specs/ap/deliver.md` R75).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tree {
    /// Two parents, the first parent is an ancestor of the second, and the commit's tree equals
    /// the second parent's tree.
    SecondParent,
    /// Two parents, the first parent is not an ancestor of the second, and the commit's tree
    /// equals the pinned `git merge-tree --write-tree` of the two parents.
    MachineMerge,
    /// Two parents, but the commit's tree differs from the pinned merge-tree, the merge-tree
    /// conflicts (exit 1), or the two parents have no merge base (unrelated histories).
    Differs,
    /// The commit exists and is readable, but does not have exactly two parents.
    NotAMerge,
    /// The clone, the commit, or a required Git object could not be read.
    Unreadable,
}

impl Tree {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SecondParent => "second_parent",
            Self::MachineMerge => "machine_merge",
            Self::Differs => "differs",
            Self::NotAMerge => "not_a_merge",
            Self::Unreadable => "unreadable",
        }
    }
}

/// Output of the pinned `git merge-tree --write-tree` of two parent commits (`specs/ap/deliver.md`
/// R75, `specs/ap/merge.md` R5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeTree {
    /// Clean merge producing this 40-hex tree id.
    Tree(String),
    /// Merge conflict (exit 1) or unrelated histories (no merge base).
    Conflict,
    /// The clone or a required Git object could not be read.
    Unreadable,
}

enum Base {
    Ancestor(String),
    None,
    Unreadable,
}

/// A hand-made bare Git repository (no `git init`, so no template `info/attributes`) whose
/// `objects/info/alternates` points at the caller clone's object directory. Removed on drop.
struct TempBare(PathBuf);

impl TempBare {
    fn create(objects_dir: &str) -> std::io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let base = std::env::temp_dir();
        let mut created = None;
        for _ in 0..64 {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("ap-accept-{pid}-{n}"));
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {
                    created = Some(Self(dir));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        let repo = created.ok_or_else(|| std::io::Error::other("temp dir exhausted"))?;
        std::fs::create_dir_all(repo.0.join("objects/info"))?;
        std::fs::create_dir_all(repo.0.join("refs"))?;
        std::fs::write(repo.0.join("HEAD"), b"ref: refs/heads/main\n")?;
        std::fs::write(
            repo.0.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
        )?;
        std::fs::write(
            repo.0.join("objects/info/alternates"),
            format!("{objects_dir}\n").as_bytes(),
        )?;
        Ok(repo)
    }

    fn path(&self) -> Option<&str> {
        self.0.to_str()
    }
}

impl Drop for TempBare {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn hex40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn env_git(
    s: &mut impl System,
    git_dir: Option<&str>,
    object_dir: Option<&str>,
    cwd: &str,
    words: &[&str],
) -> Answer {
    let env = s.environment();
    let path = env
        .iter()
        .rev()
        .find(|(k, v)| k == "PATH" && !v.is_empty())
        .map_or(DEFAULT_PATH, |(_, v)| v.as_str());
    let home = env
        .iter()
        .rev()
        .find(|(k, v)| k == "HOME" && !v.is_empty())
        .map_or(DEFAULT_HOME, |(_, v)| v.as_str());
    let mut argv = Vec::with_capacity(words.len() + 13);
    argv.push("-i".to_owned());
    argv.push(format!("PATH={path}"));
    argv.push(format!("HOME={home}"));
    if let Some(dir) = git_dir {
        argv.push(format!("GIT_DIR={dir}"));
    }
    if let Some(dir) = object_dir {
        argv.push(format!("GIT_OBJECT_DIRECTORY={dir}"));
    }
    argv.push("GIT_CONFIG_GLOBAL=/dev/null".to_owned());
    argv.push("GIT_CONFIG_SYSTEM=/dev/null".to_owned());
    argv.push("GIT_CONFIG_NOSYSTEM=1".to_owned());
    argv.push("GIT_ATTR_NOSYSTEM=1".to_owned());
    argv.push("git".to_owned());
    argv.push("-C".to_owned());
    argv.push(cwd.to_owned());
    argv.push("--no-replace-objects".to_owned());
    argv.extend(words.iter().map(|w| (*w).to_owned()));
    s.call(ENV_BIN, &argv, &Value::Null, 60_000)
}

fn git_clone(s: &mut impl System, clone: &str, words: &[&str]) -> Answer {
    env_git(s, None, None, clone, words)
}

fn git_temp(s: &mut impl System, temp: &str, object_dir: Option<&str>, words: &[&str]) -> Answer {
    env_git(s, Some(temp), object_dir, temp, words)
}

fn objects_dir(s: &mut impl System, clone: &str) -> Option<String> {
    let reply = git_clone(s, clone, &["rev-parse", "--git-path", "objects"]).ok()?;
    if !reply.success {
        return None;
    }
    let out = std::str::from_utf8(&reply.stdout).ok()?.trim();
    if out.is_empty() || out.contains(['\n', '\r', '\0']) {
        return None;
    }
    let raw = Path::new(out);
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        let clone_path = Path::new(clone);
        if clone_path.is_absolute() {
            clone_path.join(raw)
        } else {
            s.cwd().ok()?.join(clone_path).join(raw)
        }
    };
    let abs = std::fs::canonicalize(&abs).unwrap_or(abs);
    let abs_str = abs.to_str()?;
    if abs_str.is_empty()
        || abs_str.contains(['\n', '\r', '\0'])
        || !Path::new(abs_str).is_absolute()
    {
        return None;
    }
    Some(abs_str.to_owned())
}

fn merge_base(s: &mut impl System, temp: &str, first: &str, second: &str) -> Base {
    let Ok(reply) = git_temp(s, temp, None, &["merge-base", first, second]) else {
        return Base::Unreadable;
    };
    if reply.success {
        let Ok(out) = std::str::from_utf8(&reply.stdout) else {
            return Base::Unreadable;
        };
        let id = out.trim();
        if hex40(id) {
            Base::Ancestor(id.to_owned())
        } else {
            Base::Unreadable
        }
    } else if reply.exit == Some(1) && reply.stdout.iter().all(u8::is_ascii_whitespace) {
        Base::None
    } else {
        Base::Unreadable
    }
}

fn pinned_merge_tree(
    s: &mut impl System,
    temp: &str,
    object_dir: Option<&str>,
    first: &str,
    second: &str,
) -> MergeTree {
    let mut words: Vec<&str> = Vec::with_capacity(PINNED_CONFIG.len() + 4);
    words.extend_from_slice(&PINNED_CONFIG);
    words.extend_from_slice(&["merge-tree", "--write-tree", first, second]);
    let Ok(reply) = git_temp(s, temp, object_dir, &words) else {
        return MergeTree::Unreadable;
    };
    if reply.success {
        let Ok(out) = std::str::from_utf8(&reply.stdout) else {
            return MergeTree::Unreadable;
        };
        let tree = out.lines().next().map(str::trim).unwrap_or_default();
        if hex40(tree) {
            MergeTree::Tree(tree.to_owned())
        } else {
            MergeTree::Unreadable
        }
    } else if reply.exit == Some(1) {
        MergeTree::Conflict
    } else {
        MergeTree::Unreadable
    }
}

fn merge_tree_inner(
    s: &mut impl System,
    clone: &str,
    first: &str,
    second: &str,
    keep_in_clone: bool,
) -> MergeTree {
    if clone.is_empty() || !hex40(first) || !hex40(second) {
        return MergeTree::Unreadable;
    }
    let Some(objects) = objects_dir(s, clone) else {
        return MergeTree::Unreadable;
    };
    let Ok(temp) = TempBare::create(&objects) else {
        return MergeTree::Unreadable;
    };
    let Some(temp_path) = temp.path() else {
        return MergeTree::Unreadable;
    };
    let object_dir = keep_in_clone.then_some(objects.as_str());
    match merge_base(s, temp_path, first, second) {
        Base::Ancestor(_) => pinned_merge_tree(s, temp_path, object_dir, first, second),
        Base::None => MergeTree::Conflict,
        Base::Unreadable => MergeTree::Unreadable,
    }
}

/// Computes the pinned `git merge-tree --write-tree` tree id of `first` and `second` over the
/// objects of `clone` (`specs/ap/deliver.md` R75, `specs/ap/merge.md` R5). Checks `git merge-base`
/// first in a temporary bare repository so unrelated histories answer `MergeTree::Conflict`
/// instead of failing with exit 128.
pub fn merge_tree(s: &mut impl System, clone: &str, first: &str, second: &str) -> MergeTree {
    merge_tree_inner(s, clone, first, second, false)
}

/// Like [`merge_tree`], with `GIT_OBJECT_DIRECTORY` set to `clone`'s own absolute object directory
/// so the written tree and blobs stay in `clone` for `git commit-tree` while configuration and
/// attributes are still read only from the temporary bare repository (`specs/ap/deliver.md` R75,
/// `specs/ap/merge.md` R5). Called by the merge train only.
pub fn merge_tree_kept(s: &mut impl System, clone: &str, first: &str, second: &str) -> MergeTree {
    merge_tree_inner(s, clone, first, second, true)
}

/// Runs the pinned tree test for `commit` in `clone` (`specs/ap/deliver.md` R75), returning both
/// the resolved 40-hex commit id (when readable) and its `Tree` verdict.
pub fn check(s: &mut impl System, clone: &str, commit: &str) -> (Option<String>, Tree) {
    if clone.is_empty()
        || commit.is_empty()
        || commit.starts_with('-')
        || commit.chars().any(char::is_control)
    {
        return (None, Tree::Unreadable);
    }
    let oid = if hex40(commit) {
        commit.to_owned()
    } else {
        let spec = format!("{commit}^{{commit}}");
        let Ok(reply) = git_clone(
            s,
            clone,
            &["rev-parse", "--verify", "--end-of-options", &spec],
        ) else {
            return (None, Tree::Unreadable);
        };
        if !reply.success {
            return (None, Tree::Unreadable);
        }
        let Ok(out) = std::str::from_utf8(&reply.stdout) else {
            return (None, Tree::Unreadable);
        };
        let id = out.trim();
        if !hex40(id) {
            return (None, Tree::Unreadable);
        }
        id.to_owned()
    };
    let spec = format!("{oid}^{{commit}}");
    let Ok(reply) = git_clone(s, clone, &["rev-list", "--parents", "-n", "1", &spec]) else {
        return (None, Tree::Unreadable);
    };
    if !reply.success {
        return (None, Tree::Unreadable);
    }
    let Ok(out) = std::str::from_utf8(&reply.stdout) else {
        return (None, Tree::Unreadable);
    };
    let words: Vec<&str> = out.split_whitespace().collect();
    if words.first().copied() != Some(oid.as_str()) || !words.iter().all(|w| hex40(w)) {
        return (None, Tree::Unreadable);
    }
    if words.len() != 3 {
        return (Some(oid), Tree::NotAMerge);
    }
    let (first, second) = (words[1], words[2]);
    let trees = [format!("{oid}^{{tree}}"), format!("{second}^{{tree}}")];
    let Ok(reply) = git_clone(s, clone, &["rev-parse", &trees[0], &trees[1]]) else {
        return (Some(oid), Tree::Unreadable);
    };
    if !reply.success {
        return (Some(oid), Tree::Unreadable);
    }
    let Ok(out) = std::str::from_utf8(&reply.stdout) else {
        return (Some(oid), Tree::Unreadable);
    };
    let trees: Vec<&str> = out.split_whitespace().collect();
    if trees.len() != 2 || !hex40(trees[0]) || !hex40(trees[1]) {
        return (Some(oid), Tree::Unreadable);
    }
    let (commit_tree, second_tree) = (trees[0], trees[1]);
    let Some(objects) = objects_dir(s, clone) else {
        return (Some(oid), Tree::Unreadable);
    };
    let Ok(temp) = TempBare::create(&objects) else {
        return (Some(oid), Tree::Unreadable);
    };
    let Some(temp_path) = temp.path() else {
        return (Some(oid), Tree::Unreadable);
    };
    let verdict = match merge_base(s, temp_path, first, second) {
        Base::Ancestor(base) if base == first => {
            if commit_tree == second_tree {
                Tree::SecondParent
            } else {
                Tree::Differs
            }
        }
        Base::Ancestor(_) => match pinned_merge_tree(s, temp_path, None, first, second) {
            MergeTree::Tree(merged) if merged == commit_tree => Tree::MachineMerge,
            MergeTree::Tree(_) | MergeTree::Conflict => Tree::Differs,
            MergeTree::Unreadable => Tree::Unreadable,
        },
        Base::None => Tree::Differs,
        Base::Unreadable => Tree::Unreadable,
    };
    (Some(oid), verdict)
}

/// Runs the pinned tree test for `commit` in `clone` (`specs/ap/deliver.md` R75).
pub fn tree(s: &mut impl System, clone: &str, commit: &str) -> Tree {
    check(s, clone, commit).1
}
