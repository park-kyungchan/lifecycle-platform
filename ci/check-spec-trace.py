#!/usr/bin/env python3
"""The trace between the requirements of specs/ap/ and the tests that cite them.

Usage: check-spec-trace.py [<repository root>]   (default: the current directory)

A requirement is a line of a tracked specs/ap/**/*.md file that begins with a dash, a space,
R and digits, an optional ' [draft]' tag, and a colon; its id is the file's path, '#' and
R<digits>. A citation is the word 'spec:', a space and such an id, in a tracked file that is
not Markdown. A draft requirement (`- R<n> [draft]:`) reserves a contract clause in a pure
spec-first PR: its id is validated for uniqueness and may be cited, and it is never untested
until `[draft]` is removed. A retired requirement is one whose whole text is one sentence
that begins 'Retired with' (its number is kept, never reused): no test cites it, and it is
never untested.

A reference is a path 'specs/<chars>.md' (chars of A-Za-z0-9_./-, not preceded by one of
them) in a line of a tracked specs/**/*.md file, optionally followed directly by '#R<n>',
then an optional backtick, then an optional list ' R<n>' joined by ',', ', and', ', or',
' and', ' or' or ' to' (each followed by ' R<n>'). Its target is the path, with 'engine/'
before it when the text before the path ends with 'engine ' or 'engine `'. A path holding
'*' or '<' is no reference. A target that is not a tracked file is reference_missing with
the target; otherwise each number written (both ends of a 'to', not those between) that is
not a requirement of the target (draft and retired ones count) is reference_missing with
the target, '#' and R<n>. References are not counted as citations.

A change of a guarded path (GUARDED: the work schema, the engine's code, the policy file) may not
bring its own rules: an active requirement of a specification that the change touches, engine/specs/
included, is rule_not_accepted when the base holds neither its number in that file, in any form, nor
its text in a specification that the change touches. Such a rule lands first, alone, as a draft. The
base is HEAD^1 of a merge commit in GitHub Actions, else the merge base of HEAD with
refs/remotes/origin/main; without a base nothing is compared.

Faults, one line each, sorted: requirement_untested, citation_missing, citation_retired,
requirement_duplicate, reference_missing, rule_not_accepted. The last line counts requirements, citations and
errors; exit 1 on a fault, 0 without one, 2 when the files cannot be listed or the argument
is bad. Reads only the tracked files; writes nothing. Every path under engine/ is skipped as
a source of requirements, citations and references: the Ontology engine's citations name
the engine's own specifications. A tracked engine/ file is still a target of a reference.
"""
import os
import re
import stat
import subprocess
import sys
from pathlib import Path

REQ_RE = re.compile(r"^- R([0-9]+)( \[draft\])?:")
# A retired requirement: its number and one sentence, "Retired with <what retired it>."
RETIRED_RE = re.compile(r"^- R[0-9]+: Retired with [^.]+\.$")
CITE_RE = re.compile(r"spec: (specs/[^\s#]+\.md)#R([0-9]+)")
# A reference in a specification: a path, an optional '#R<n>', an optional backtick, an optional list of R<n>.
REF_RE = re.compile(
    r"(?<![A-Za-z0-9_./-])(specs/[A-Za-z0-9_./-]*\.md)(?:#R([0-9]+))?`?"
    r"((?: R[0-9]+)(?:(?:,|, and|, or| and| or| to) R[0-9]+)*)?"
)
REF_NUM_RE = re.compile(r"R([0-9]+)")
# The Ontology engine's tree, with specifications and citations of its own.
SKIPPED = "engine/"
# Paths whose change is hard to undo: their rules are accepted before their code (specs/ap/ci.md R19).
GUARDED = ("ontology/work.schema.json", "engine/", "host/etc/agent-platform/policy.json")
RULE_RE = re.compile(r"^- (R[0-9]+)( \[draft\])?:(.*)$")


def unreadable(reason):
    print(f"spec_trace_unreadable {reason}")
    return 2


def tracked_files(root):
    try:
        out = subprocess.run(
            ["git", "-C", str(root), "-c", "core.quotePath=false", "ls-files", "-z"],
            capture_output=True,
            check=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return None
    return sorted(p.decode("utf-8", "surrogateescape") for p in out.split(b"\0") if p)


def read_lines(root, rel):
    path = root / rel
    try:
        st = os.lstat(path)
    except OSError:
        return None
    if not stat.S_ISREG(st.st_mode):
        return None
    try:
        data = path.read_bytes()
    except OSError:
        return None
    return data.decode("utf-8", "replace").split("\n")


def is_spec(rel):
    return rel.startswith("specs/") and rel.endswith(".md")


def requirements_of(root, rel, cache):
    """The requirement numbers of a tracked file, draft and retired ones among them."""
    if rel not in cache:
        lines = read_lines(root, rel) or []
        cache[rel] = {m.group(1) for m in map(REQ_RE.match, lines) if m}
    return cache[rel]


def reference_faults(root, tracked, targets):
    """reference_missing for each reference of a specification whose file or requirement does not exist."""
    faults = []
    cache = {}
    for rel in tracked:
        if not is_spec(rel):
            continue
        lines = read_lines(root, rel)
        if lines is None:
            continue
        for no, line in enumerate(lines, 1):
            for m in REF_RE.finditer(line):
                path = m.group(1)
                if "*" in path or "<" in path:
                    continue
                before = line[: m.start()]
                target = f"engine/{path}" if before.endswith(("engine ", "engine `")) else path
                if target not in targets:
                    faults.append(f"reference_missing@{rel}:{no} {target}")
                    continue
                numbers = [m.group(2)] if m.group(2) else []
                numbers += REF_NUM_RE.findall(m.group(3) or "")
                have = requirements_of(root, target, cache)
                for n in numbers:
                    if n not in have:
                        faults.append(f"reference_missing@{rel}:{no} {target}#R{n}")
    return faults


def git_text(root, *words):
    p = subprocess.run(["git", "-C", str(root), "-c", "core.quotePath=false", *words], capture_output=True)
    return p.stdout.decode("utf-8", "surrogateescape") if p.returncode == 0 else None


def base_commit(root):
    if os.environ.get("GITHUB_ACTIONS") == "true":
        merged = git_text(root, "rev-parse", "--verify", "--quiet", "HEAD^2^{commit}")
        base = git_text(root, "rev-parse", "--verify", "--quiet", "HEAD^1^{commit}") if merged else None
    else:
        base = git_text(root, "merge-base", "refs/remotes/origin/main", "HEAD")
    return base.strip() if base else None


def rules_of(text):
    return [m.groups() for m in map(RULE_RE.match, (text or "").splitlines()) if m]


def acceptance_faults(root):
    """rule_not_accepted for each new active rule that comes in one change with guarded code."""
    base = base_commit(root)
    listed = git_text(root, "diff", "--no-renames", "--name-only", "-z", base) if base else None
    changed = [p for p in (listed or "").split("\0") if p]
    if not any(p.startswith(GUARDED) and not p.endswith(".md") for p in changed):
        return []
    specs = [p for p in changed if p.endswith(".md") and p.startswith(("specs/", "engine/specs/"))]
    before = {p: rules_of(git_text(root, "show", f"{base}:{p}")) for p in specs}
    texts = {text for rules in before.values() for _, _, text in rules}
    faults = []
    for p in specs:
        held = {number for number, _, _ in before[p]}
        for number, draft, text in rules_of("\n".join(read_lines(root, p) or [])):
            if not draft and number not in held and text not in texts:
                faults.append(f"rule_not_accepted@{p}#{number}")
    return faults


def main(argv):
    args = argv[1:]
    if len(args) > 1:
        return unreadable("usage: check-spec-trace.py [<repository root>]")
    root = Path(args[0]) if args else Path.cwd()
    if not root.is_dir():
        return unreadable(f"root is not a directory: {root}")
    listed = tracked_files(root)
    if listed is None:
        return unreadable("git ls-files failed")
    # Every tracked path is a target of a reference; only those outside engine/ are read as sources.
    targets = set(listed)
    tracked = [f for f in listed if not f.startswith(SKIPPED)]

    # Every id a tracked specs/**/*.md file holds; the traced ones are those of specs/ap/.
    ids = set()
    retired = set()
    draft = set()
    traced = []
    faults = []
    for rel in tracked:
        if not is_spec(rel):
            continue
        lines = read_lines(root, rel)
        if lines is None:
            continue
        seen = set()
        for line in lines:
            m = REQ_RE.match(line)
            if not m:
                continue
            rid = f"{rel}#R{m.group(1)}"
            if rid in seen:
                if rel.startswith("specs/ap/"):
                    faults.append(f"requirement_duplicate@{rid}")
                continue
            seen.add(rid)
            ids.add(rid)
            if rel.startswith("specs/ap/"):
                traced.append(rid)
                if m.group(2):
                    draft.add(rid)
                elif RETIRED_RE.match(line):
                    retired.add(rid)

    cited = set()
    citations = 0
    for rel in tracked:
        if rel.endswith(".md"):
            continue
        lines = read_lines(root, rel)
        if lines is None:
            continue
        for no, line in enumerate(lines, 1):
            for m in CITE_RE.finditer(line):
                citations += 1
                rid = f"{m.group(1)}#R{m.group(2)}"
                cited.add(rid)
                if rid not in ids:
                    faults.append(f"citation_missing@{rel}:{no} {rid}")
                elif rid in retired:
                    faults.append(f"citation_retired@{rel}:{no} {rid}")

    for rid in traced:
        if rid not in cited and rid not in retired and rid not in draft:
            faults.append(f"requirement_untested@{rid}")

    faults.extend(reference_faults(root, tracked, targets))
    faults.extend(acceptance_faults(root))

    for f in sorted(set(faults)):
        print(f)
    errors = len(set(faults))
    print(f"spec-trace: {len(traced)} requirements, {citations} citations, {errors} errors")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
