#!/usr/bin/env python3
"""The scoped run (specs/ap/scope.md): the tests a diff needs, taken from map.json, and no more.

Run in a worktree, no argument: python3 -I -B crates/ap/src/check/scoped.py
Exit 0, the first non-zero exit of a command, 2 (scope_no_base), 3 (scope_unmapped) or 4 (scope_skipped).
The script writes nothing in the worktree, reads no network and never runs a whole suite.
"""
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile

BASE_REF = "origin/main"
CONTENT_ROOTS = ("content/", "docs/", "specs/")
ENGINE_ROOT = "engine/"


def git(*args):
    env = dict(os.environ, GIT_OPTIONAL_LOCKS="0")
    return subprocess.run(
        ["git", "--no-optional-locks", "-c", "core.quotePath=false", *args],
        capture_output=True,
        env=env,
    )


def split_z(data):
    return [p.decode("utf-8", "surrogateescape") for p in data.split(b"\0") if p]


def no_base(why):
    sys.stderr.write(f"scope_no_base {why}\n")
    return 2


def diff_paths():
    """(base, paths) or (None, message): the working tree and the untracked files against the merge base."""
    if git("rev-parse", "--verify", "--quiet", f"{BASE_REF}^{{commit}}").returncode != 0:
        return None, f"no {BASE_REF}"
    mb = git("merge-base", BASE_REF, "HEAD")
    base = mb.stdout.decode().strip()
    if mb.returncode != 0 or not base:
        return None, f"no merge base of {BASE_REF} and HEAD"
    # Without rename detection a rename is its two paths, one deleted and one added.
    tracked = git("diff", "--no-renames", "--name-only", "-z", base, "--")
    if tracked.returncode != 0:
        return None, "git diff failed"
    untracked = git("ls-files", "-z", "--others", "--exclude-standard")
    if untracked.returncode != 0:
        return None, "git ls-files failed"
    seen = []
    for p in split_z(tracked.stdout) + split_z(untracked.stdout):
        if p not in seen:
            seen.append(p)
    return base, seen


def meets(entry, path):
    return path == entry or (entry.endswith("/") and path.startswith(entry))


def component_of(components, path):
    """The most specific component: the longest entry of paths the path is or lies under; a tie goes to the first."""
    best = None
    for comp in components:
        for entry in comp.get("paths", []):
            if meets(entry, path) and (best is None or len(entry) > best[0]):
                best = (len(entry), comp)
    return best[1] if best else None


def crate_package(crate_dir):
    try:
        text = open(os.path.join(crate_dir, "Cargo.toml"), encoding="utf-8").read()
    except OSError:
        return os.path.basename(crate_dir)
    section = None
    for line in text.splitlines():
        m = re.match(r"\s*\[([^\]]+)\]\s*$", line)
        if m:
            section = m.group(1).strip()
            continue
        m = re.match(r'\s*name\s*=\s*"([^"]+)"', line)
        if m and section == "package":
            return m.group(1)
    return os.path.basename(crate_dir)


def classify(test):
    """How one entry of a component's tests runs: (kind, data) or None when the script cannot run it."""
    m = re.fullmatch(r"(crates/[^/]+)/tests/([^/]+)\.rs", test)
    if m:
        return "cargo-test", (m.group(1), m.group(2))
    m = re.fullmatch(r"(crates/[^/]+)/src/(.+)\.rs", test)
    if m:
        module = m.group(2)
        if module.endswith("/mod"):
            module = module[: -len("/mod")]
        return "cargo-lib", (m.group(1), module.replace("/", "::"))
    if test.endswith(".py") and not test.startswith(ENGINE_ROOT + "crates/"):
        return "python", test
    return None


def runnable(test):
    return os.path.isfile(test) and classify(test) is not None


def citing_tests(components, spec_file):
    pattern = re.compile(r"spec: " + re.escape(spec_file) + r"#R[0-9]+")
    out = []
    for comp in components:
        for test in comp.get("tests", []):
            if test in out or not runnable(test):
                continue
            try:
                text = open(test, encoding="utf-8", errors="replace").read()
            except OSError:
                continue
            if pattern.search(text):
                out.append(test)
    return out


def commands_for(tests):
    """The commands of the test entries: one cargo call a crate with every --test, then one for the in-source
    tests of a crate, then one a Python test file."""
    cargo, lib, python = {}, {}, []
    for test in tests:
        kind, data = classify(test)
        if kind == "cargo-test":
            cargo.setdefault(data[0], []).append(data[1])
        elif kind == "cargo-lib":
            lib.setdefault(data[0], []).append(data[1])
        else:
            python.append(data)
    commands = []
    for crate_dir, names in cargo.items():
        argv = ["cargo", "test", "--locked", "-p", crate_package(crate_dir)]
        for name in names:
            argv += ["--test", name]
        commands.append(argv)
    for crate_dir, modules in lib.items():
        argv = ["cargo", "test", "--locked", "-p", crate_package(crate_dir), "--lib", "--", *modules]
        commands.append(argv)
    for test in python:
        # `-m unittest <module>` cannot import a file of a directory without a package under -I (which ignores
        # PYTHONPATH and the current directory): discover with the file's directory is the form ./check uses.
        directory, base = os.path.split(test)
        commands.append(["python3", "-I", "-B", "-m", "unittest", "discover", "-s", directory or ".", "-p", base])
    return commands


def plan(components, paths):
    """(unmapped paths, commands, not-run test files)."""
    selected, unmapped, not_run = [], [], []
    content = engine = False
    for path in paths:
        comp = component_of(components, path)
        has_tests = False
        if comp is not None:
            for test in comp.get("tests", []):
                if runnable(test):
                    has_tests = True
                elif os.path.isfile(test) and test not in not_run and not test.startswith(ENGINE_ROOT):
                    not_run.append(test)
            if has_tests and comp not in selected:
                selected.append(comp)
        by_command = False
        if path.startswith(CONTENT_ROOTS):
            content = by_command = True
        if path.startswith(ENGINE_ROOT):
            engine = by_command = True
        if not has_tests and not by_command:
            unmapped.append(path)
    tests = []
    for comp in components:
        if comp in selected:
            for test in comp.get("tests", []):
                if runnable(test) and test not in tests:
                    tests.append(test)
    for path in paths:
        if path.startswith("specs/") and path.endswith(".md"):
            for test in citing_tests(components, path):
                if test not in tests:
                    tests.append(test)
    commands = commands_for(tests)
    if content:
        commands.append(["./check", "content"])
    if engine:
        commands.append(["./check", "engine"])
    return sorted(unmapped), commands, not_run


def run_command(argv):
    """Run one command with a CHECK_SKIPS file of its own, as ./check makes one (check:47-60); return its exit and
    the ids it noted. The file is read through a descriptor opened before the run, so that a command which removes
    its directory (./check does, at its exit) still leaves its ids to read."""
    skips_dir = tempfile.mkdtemp(prefix="check-skips.")
    fd, skips_file = tempfile.mkstemp(prefix="ids.", dir=skips_dir)
    os.close(fd)
    reader = open(skips_file, "rb")
    env = dict(os.environ, CHECK_SKIPS=skips_file)
    env.pop("CHECK_SKIPS_KEEP", None)
    if argv[0] == "./check":
        env["CHECK_SKIPS_KEEP"] = skips_file
    try:
        try:
            code = subprocess.run(argv, env=env).returncode
        except OSError as e:
            sys.stderr.write(f"scope: cannot run {argv[0]}: {e.strerror}\n")
            code = 127
        ids = [w.decode("utf-8", "replace").strip() for w in reader.read().splitlines()]
    finally:
        reader.close()
        shutil.rmtree(skips_dir, ignore_errors=True)
    return code, [i for i in ids if i]


def main():
    base, paths = diff_paths()
    if base is None:
        return no_base(paths)
    try:
        components = json.load(open("map.json", encoding="utf-8"))["components"]
    except (OSError, ValueError, KeyError, TypeError) as e:
        sys.stderr.write(f"scope_no_map map.json: {e}\n")
        return 2
    unmapped, commands, not_run = plan(components, paths)
    if unmapped:
        sys.stderr.write("scope_unmapped\n")
        for path in unmapped:
            sys.stderr.write(path + "\n")
        sys.stderr.flush()
        return 3
    for test in not_run:
        sys.stderr.write(f"scope_not_run {test}\n")
    first = 0
    noted = []
    for argv in commands:
        sys.stdout.write("scope: " + " ".join(shlex.quote(w) for w in argv) + "\n")
        sys.stdout.flush()
        code, ids = run_command(argv)
        if code != 0 and first == 0:
            first = code
        for i in ids:
            if i not in noted:
                noted.append(i)
    if noted:
        sys.stderr.write("scope_skipped " + " ".join(noted) + "\n")
    if first != 0:
        return first
    return 4 if noted else 0


if __name__ == "__main__":
    sys.exit(main())
