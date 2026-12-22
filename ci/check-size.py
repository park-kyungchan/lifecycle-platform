#!/usr/bin/env python3
"""The size ratchet (specs/ap/check.md R44): source lines of an area may not grow unseen.

Usage: check-size.py [--write] [<repository root>]   (default: the current directory)

ci/size.json holds each area's source and test lines and one line that says why a number last rose. --write
lowers source numbers and records test lines; only an edit of the file raises a number.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

AREAS = ("crates/ap", "engine", "ci", "scripts")
# Room for a repair, counted from the record and not from the last merge, so it cannot add up.
SLACK = 200
CODE = (".rs", ".py", ".sh", ".sql", ".js", ".ts")
TEST_PATH = re.compile(r"(^|/)(tests/|fixtures/|test[-_][^/]*$|tests\.rs$)")
TEST_MODULE = re.compile(rb"(pub(\(crate\))? )?mod \w+ \{$")


def count(path, name):
    """(source lines, test lines) of one file; (0, 0) for a file that is no program."""
    data = path.read_bytes()
    if path.suffix not in CODE and not (not path.suffix and data.startswith(b"#!")):
        return 0, 0
    lines = data.split(b"\n")[:-1]
    if TEST_PATH.search(name):
        return 0, len(lines)
    tests, inside, marked = 0, False, False
    for line in lines:
        if inside:  # a test module of a Rust source ends at the brace in the first column
            tests, inside = tests + 1, line != b"}"
        elif path.suffix == ".rs" and line == b"#[cfg(test)]":
            marked = True
        elif marked and not line.startswith(b"#["):
            marked, inside = False, bool(TEST_MODULE.match(line))
            tests += 2 if inside else 0
    return len(lines) - tests, tests


def measure(root):
    listed = subprocess.run(["git", "-C", str(root), "ls-files", "-z", "--", *AREAS], capture_output=True, check=True)
    source, tests = dict.fromkeys(AREAS, 0), dict.fromkeys(AREAS, 0)
    for name in listed.stdout.decode().split("\0"):
        path = root / name
        if name and path.is_file() and not path.is_symlink():
            area = next(a for a in AREAS if name.startswith(a + "/"))
            added = count(path, name)
            source[area] += added[0]
            tests[area] += added[1]
    return source, tests


def main(args):
    write = "--write" in args
    rest = [a for a in args if a != "--write"]
    root = Path(rest[0] if rest else ".")
    file = root / "ci" / "size.json"
    source, tests = measure(root)
    if write:
        old = json.loads(file.read_text()) if file.exists() else {"reason": "The first record.", "source": source}
        new = {"reason": old["reason"], "source": {a: min(source[a], old["source"][a]) for a in AREAS}, "tests": tests}
        file.write_text(json.dumps(new, indent=2) + "\n")
    recorded = json.loads(file.read_text())
    faults = [f"size_over@check-size: {a}: {source[a]} source lines, {recorded['source'][a]} recorded, {SLACK} of room"
              for a in AREAS if source[a] > recorded["source"][a] + SLACK]
    if not str(recorded.get("reason", "")).strip() or "\n" in recorded["reason"]:
        faults.append("size_reason@check-size: ci/size.json needs a reason of one line")
    if faults:
        sys.exit("\n".join([*faults, "Delete lines, or raise the number in ci/size.json and say why in its reason."]))
    print("check-size: " + ", ".join(f"{a} {source[a]}+{tests[a]}" for a in AREAS) + " (source+test lines)")


if __name__ == "__main__":
    main(sys.argv[1:])
