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
never untested. Faults, one line each, sorted: requirement_untested, citation_missing,
citation_retired, requirement_duplicate. The last line counts requirements, citations and
errors; exit 1 on a fault, 0 without one, 2 when the files cannot be listed or the argument
is bad. Reads only the tracked files; writes nothing. Every path under engine/ is skipped:
the Ontology engine's citations name the engine's own specifications.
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
# The Ontology engine's tree, with specifications and citations of its own.
SKIPPED = "engine/"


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
    files = (p.decode("utf-8", "surrogateescape") for p in out.split(b"\0") if p)
    return sorted(f for f in files if not f.startswith(SKIPPED))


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


def main(argv):
    args = argv[1:]
    if len(args) > 1:
        return unreadable("usage: check-spec-trace.py [<repository root>]")
    root = Path(args[0]) if args else Path.cwd()
    if not root.is_dir():
        return unreadable(f"root is not a directory: {root}")
    tracked = tracked_files(root)
    if tracked is None:
        return unreadable("git ls-files failed")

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

    for f in sorted(set(faults)):
        print(f)
    errors = len(set(faults))
    print(f"spec-trace: {len(traced)} requirements, {citations} citations, {errors} errors")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
