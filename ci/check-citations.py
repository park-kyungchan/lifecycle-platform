#!/usr/bin/env python3
"""Check corpus citations in Markdown files: every cited file exists and line numbers lie within it.

Usage:
  python3 -I -B ci/check-citations.py [--corpus DIR] [PATH...]

Default corpus: /root/workspace/external/reference-docs (a Git checkout of lifecycle-corpus).
Default paths: docs/designs and specs (every *.md below them).
Every cited file is read from the commit pinned in ci/corpus-pin.txt via `git -C <corpus> show <pin>:<path>`.
When the corpus directory is absent or not a Git checkout, prints nothing, appends `citations-corpus`
to $CHECK_SKIPS and exits 0 (specs/ap/check.md R28-R32).
"""
import os
import re
import subprocess
import sys
from pathlib import Path

DEFAULT_CORPUS = "/root/workspace/external/reference-docs"
DEFAULT_PATHS = ("docs/designs", "specs")
PIN_FILE = "ci/corpus-pin.txt"
PIN_RE = re.compile(r"^[0-9a-f]{40}$")
FENCE_OPEN_RE = re.compile(r"^[ \t]*(`{3,}|~{3,})")
CITE_RE = re.compile(
    r"(?<![A-Za-z0-9_./*-])(?:/root/workspace/external/reference-docs/)?"
    r"(?P<fpath>(?:palantir|anthropic|youtube|official)/[A-Za-z0-9_./-]+\.md)"
    r":(?P<a>[0-9]+)(?:-(?P<b>[0-9]+))?(?![0-9A-Za-z_:-])"
)


def parse_args(argv):
    corpus, corpus_set, paths, i = DEFAULT_CORPUS, False, [], 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--corpus":
            if corpus_set or i + 1 >= len(argv):
                return None, None, "usage: check-citations.py [--corpus DIR] [PATH...]"
            corpus, corpus_set, i = argv[i + 1], True, i + 2
        elif arg.startswith("--corpus="):
            if corpus_set or not arg.split("=", 1)[1]:
                return None, None, "usage: check-citations.py [--corpus DIR] [PATH...]"
            corpus, corpus_set, i = arg.split("=", 1)[1], True, i + 1
        elif arg == "--":
            paths.extend(argv[i + 1 :])
            break
        elif arg.startswith("-"):
            return None, None, f"usage: unknown option {arg}"
        else:
            paths.append(arg)
            i += 1
    return corpus, paths, None


def collect_files(paths):
    explicit = bool(paths)
    roots = paths if explicit else list(DEFAULT_PATHS)
    cwd, found, seen = Path.cwd().resolve(), [], set()

    def add(p):
        resolved = p.resolve()
        if resolved in seen:
            return
        seen.add(resolved)
        try:
            disp = resolved.relative_to(cwd).as_posix()
        except ValueError:
            disp = p.as_posix()
        found.append((disp, p))

    for raw in roots:
        p = Path(raw)
        if not p.exists():
            if explicit:
                return None, f"usage: path not found: {raw}"
            continue
        if p.is_file():
            add(p)
        elif p.is_dir():
            for md in sorted(p.rglob("*.md")):
                if md.is_file():
                    add(md)
        elif explicit:
            return None, f"usage: not a file or directory: {raw}"
    found.sort(key=lambda item: item[0])
    return found, None


def git_run(corpus, *args, text=False):
    try:
        return subprocess.run(["git", "-C", str(corpus), *args], capture_output=True, text=text, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None


def read_pin():
    p = Path(PIN_FILE)
    if not p.is_file():
        p = Path(__file__).resolve().with_name("corpus-pin.txt")
    if not p.is_file():
        return None, f"usage: pin file not found: {PIN_FILE}"
    try:
        lines = p.read_text(encoding="utf-8").splitlines()
    except OSError as e:
        return None, f"usage: cannot read {PIN_FILE}: {e}"
    if len(lines) != 1 or not PIN_RE.fullmatch(lines[0]):
        return None, f"usage: invalid pin in {PIN_FILE}"
    return lines[0], None


def line_count_at_pin(corpus, pin, rel_path, cache):
    if rel_path in cache:
        return cache[rel_path]
    if ".." in rel_path.split("/"):
        cache[rel_path] = None
        return None
    res = git_run(corpus, "show", f"{pin}:{rel_path}")
    if res is None or res.returncode != 0:
        cache[rel_path] = None
        return None
    data = res.stdout
    cache[rel_path] = 0 if not data else data.count(b"\n") + (0 if data.endswith(b"\n") else 1)
    return cache[rel_path]


def scan_file(disp, path, corpus, pin, cache):
    try:
        text = path.read_bytes().decode("utf-8", "replace")
    except OSError:
        return 0, []
    citations, misses, fence = 0, [], None
    for line_no, line in enumerate(text.splitlines(), 1):
        if fence is not None:
            stripped = line.lstrip(" \t")
            if stripped.startswith(fence[0] * fence[1]) and stripped.strip(fence[0] + " \t") == "":
                fence = None
            continue
        fm = FENCE_OPEN_RE.match(line)
        if fm:
            fence = (fm.group(1)[0], len(fm.group(1)))
            continue
        for m in CITE_RE.finditer(line):
            rel_path = m.group("fpath")
            a = int(m.group("a"))
            b = int(m.group("b")) if m.group("b") is not None else a
            citations += 1
            lc = line_count_at_pin(corpus, pin, rel_path, cache)
            if lc is None:
                misses.append(f"citation: {disp}:{line_no}: {m.group(0)}: no_file")
            elif a < 1 or b < a or b > lc:
                misses.append(f"citation: {disp}:{line_no}: {m.group(0)}: range")
    return citations, misses


def main(argv):
    corpus, paths, err = parse_args(argv[1:])
    if err is not None:
        print(err, file=sys.stderr)
        return 2
    files, err = collect_files(paths)
    if err is not None:
        print(err, file=sys.stderr)
        return 2
    probe = git_run(corpus, "rev-parse", "--git-dir") if Path(corpus).is_dir() else None
    if probe is None or probe.returncode != 0:
        with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as f: f.write("citations-corpus\n")
        return 0
    pin, err = read_pin()
    if err is not None:
        print(err, file=sys.stderr)
        return 2
    kind = git_run(corpus, "cat-file", "-t", pin, text=True)
    if kind is None or kind.returncode != 0 or kind.stdout.strip() != "commit":
        print(f"citation: {PIN_FILE}:1: {pin}: pin_unknown")
        return 1
    cache, total, misses = {}, 0, []
    for disp, path in files:
        count, file_misses = scan_file(disp, path, corpus, pin, cache)
        total += count
        misses.extend(file_misses)
    if misses:
        print("\n".join(misses))
        return 1
    print(f"check-citations: ok ({total} citations, {len(files)} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
