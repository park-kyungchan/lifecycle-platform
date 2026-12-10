//! The pinned merge-tree acceptance test (`specs/ap/deliver.md` R75), shared by `ap deliver`,
//! `ap deliver accepts`, and the merge train (`specs/ap/merge.md` R5, R10).
//!
//! All Git calls run in the caller's clone through `System::call_env` with `--no-replace-objects`
//! and `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_CONFIG_SYSTEM=/dev/null`, and `merge-tree --write-tree`
//! pins every configuration option that can change its output. This module reads no store, makes
//! no network call, takes no lock and installs nothing.
use crate::host::{Answer, System};
use serde_json::Value;

const GIT_ENV: [(&str, &str); 2] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_SYSTEM", "/dev/null"),
];

const PINNED_CONFIG: [&str; 14] = [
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

fn hex40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn git(s: &mut impl System, clone: &str, words: &[&str]) -> Answer {
    let mut argv = Vec::with_capacity(words.len() + 3);
    argv.push("-C".to_owned());
    argv.push(clone.to_owned());
    argv.push("--no-replace-objects".to_owned());
    argv.extend(words.iter().map(|w| (*w).to_owned()));
    s.call_env("git", &argv, &Value::Null, 60_000, &GIT_ENV)
}

fn merge_base(s: &mut impl System, clone: &str, first: &str, second: &str) -> Base {
    let Ok(reply) = git(s, clone, &["merge-base", first, second]) else {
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

fn pinned_merge_tree(s: &mut impl System, clone: &str, first: &str, second: &str) -> MergeTree {
    let mut words: Vec<&str> = Vec::with_capacity(PINNED_CONFIG.len() + 4);
    words.extend_from_slice(&PINNED_CONFIG);
    words.extend_from_slice(&["merge-tree", "--write-tree", first, second]);
    let Ok(reply) = git(s, clone, &words) else {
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

/// Computes the pinned `git merge-tree --write-tree` tree id of `first` and `second` in `clone`
/// (`specs/ap/deliver.md` R75, `specs/ap/merge.md` R5). Checks `git merge-base` first so unrelated
/// histories answer `MergeTree::Conflict` instead of failing with exit 128.
pub fn merge_tree(s: &mut impl System, clone: &str, first: &str, second: &str) -> MergeTree {
    if clone.is_empty() || !hex40(first) || !hex40(second) {
        return MergeTree::Unreadable;
    }
    match merge_base(s, clone, first, second) {
        Base::Ancestor(_) => pinned_merge_tree(s, clone, first, second),
        Base::None => MergeTree::Conflict,
        Base::Unreadable => MergeTree::Unreadable,
    }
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
        let Ok(reply) = git(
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
    let Ok(reply) = git(s, clone, &["rev-list", "--parents", "-n", "1", &spec]) else {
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
    let Ok(reply) = git(s, clone, &["rev-parse", &trees[0], &trees[1]]) else {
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
    let verdict = match merge_base(s, clone, first, second) {
        Base::Ancestor(base) if base == first => {
            if commit_tree == second_tree {
                Tree::SecondParent
            } else {
                Tree::Differs
            }
        }
        Base::Ancestor(_) => match pinned_merge_tree(s, clone, first, second) {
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
