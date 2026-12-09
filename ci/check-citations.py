#!/usr/bin/env python3
"""Check Palantir corpus citations in design records and specifications.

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
ABS_PREFIX = "/root/workspace/external/reference-docs/"
ALLOWED_PREFIXES = ("palantir/docs/", "palantir/writing/", "palantir/talks/")
PIN_FILE = "ci/corpus-pin.txt"

PIN_RE = re.compile(r"^[0-9a-f]{40}$")
FENCE_OPEN_RE = re.compile(r"^[ \t]*(`{3,}|~{3,})")
LIST_ITEM_RE = re.compile(r"^[ \t]*(?:[-*] |[0-9]+\. )")

# Combined left-to-right token regex for a single non-fenced line.
TOKEN_RE = re.compile(
    r"(?P<full>(?<![A-Za-z0-9_./-])(?:/root/workspace/external/reference-docs/)?"
    r"(?P<fpath>palantir/[A-Za-z0-9_./-]+\.md):(?P<fa>[0-9]+)(?:-(?P<fb>[0-9]+))?(?![0-9A-Za-z_:-]))"
    r"|(?P<other>(?<![A-Za-z0-9_./-])(?:/root/workspace/external/reference-docs/)?"
    r"(?:anthropic|youtube|official)/[A-Za-z0-9_./-]+\.md:[0-9]+(?:-[0-9]+)?(?![0-9A-Za-z_:-]))"
    r"|(?P<rparen>\))"
    r"|(?P<bt_cont>(?:^|(?<=[, \t]))`:(?P<ba>[0-9]+)(?:-(?P<bb>[0-9]+))?(?![0-9A-Za-z_:-]))"
    r"|(?P<cont>(?:^|(?<=[, \t])):(?P<ca>[0-9]+)(?:-(?P<cb>[0-9]+))?(?![0-9A-Za-z_:-]))"
)
COMMA_CONT_RE = re.compile(r",(?P<a>[0-9]+)(?:-(?P<b>[0-9]+))?(?![0-9A-Za-z_:-])")


def parse_args(argv):
    corpus = DEFAULT_CORPUS
    corpus_set = False
    paths = []
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--corpus":
            if corpus_set or i + 1 >= len(argv):
                return None, None, "usage: check-citations.py [--corpus DIR] [PATH...]"
            corpus = argv[i + 1]
            corpus_set = True
            i += 2
        elif arg.startswith("--corpus="):
            if corpus_set:
                return None, None, "usage: check-citations.py [--corpus DIR] [PATH...]"
            corpus = arg.split("=", 1)[1]
            if not corpus:
                return None, None, "usage: check-citations.py [--corpus DIR] [PATH...]"
            corpus_set = True
            i += 1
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
    """Return sorted list of (display_name, Path) or (None, error_message)."""
    explicit = bool(paths)
    roots = paths if explicit else list(DEFAULT_PATHS)
    cwd = Path.cwd()
    found = []
    seen = set()

    def add(p):
        resolved = p.resolve()
        if resolved in seen:
            return
        seen.add(resolved)
        try:
            disp = p.resolve().relative_to(cwd.resolve()).as_posix()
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
        else:
            if explicit:
                return None, f"usage: not a file or directory: {raw}"
    found.sort(key=lambda item: item[0])
    return found, None


def corpus_is_git(corpus):
    p = Path(corpus)
    if not p.is_dir():
        return False
    try:
        res = subprocess.run(
            ["git", "-C", str(p), "rev-parse", "--git-dir"],
            capture_output=True,
            timeout=30,
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return res.returncode == 0


def read_pin():
    p = Path(PIN_FILE)
    if not p.is_file():
        alt = Path(__file__).resolve().with_name("corpus-pin.txt")
        if alt.is_file():
            p = alt
        else:
            return None, f"usage: pin file not found: {PIN_FILE}"
    try:
        lines = p.read_text(encoding="utf-8").splitlines()
    except OSError as e:
        return None, f"usage: cannot read {PIN_FILE}: {e}"
    if len(lines) != 1 or not PIN_RE.fullmatch(lines[0]):
        return None, f"usage: invalid pin in {PIN_FILE}"
    return lines[0], None


def pin_exists(corpus, pin):
    try:
        res = subprocess.run(
            ["git", "-C", str(corpus), "cat-file", "-t", pin],
            capture_output=True,
            text=True,
            timeout=30,
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return res.returncode == 0 and res.stdout.strip() == "commit"


def line_count_at_pin(corpus, pin, rel_path, cache):
    if rel_path in cache:
        return cache[rel_path]
    try:
        res = subprocess.run(
            ["git", "-C", str(corpus), "show", f"{pin}:{rel_path}"],
            capture_output=True,
            timeout=30,
        )
    except (OSError, subprocess.SubprocessError):
        cache[rel_path] = None
        return None
    if res.returncode != 0:
        cache[rel_path] = None
        return None
    data = res.stdout
    if not data:
        count = 0
    else:
        count = data.count(b"\n") + (0 if data.endswith(b"\n") else 1)
    cache[rel_path] = count
    return count


def check_one(corpus, pin, cache, rel_path, a, b):
    """Return miss reason string or None when the citation resolves."""
    if not rel_path.startswith(ALLOWED_PREFIXES) or ".." in rel_path.split("/"):
        return "not_a_copy"
    lc = line_count_at_pin(corpus, pin, rel_path, cache)
    if lc is None:
        return "no_file"
    if a < 1 or b < a or b > lc:
        return "range"
    return None


def fmt_token(rel_path, a_str, b_str):
    return f"{rel_path}:{a_str}-{b_str}" if b_str is not None else f"{rel_path}:{a_str}"


def scan_file(disp, path, corpus, pin, cache):
    """Scan one file and return (citation_count, misses)."""
    try:
        text = path.read_bytes().decode("utf-8", "replace")
    except OSError:
        return 0, []
    citations = 0
    misses = []
    fence_char = None
    fence_len = 0
    current_path = None

    for line_no, line in enumerate(text.splitlines(), 1):
        if fence_char is not None:
            stripped = line.lstrip(" \t")
            if stripped.startswith(fence_char * fence_len) and stripped.strip(fence_char + " \t") == "":
                fence_char = None
                fence_len = 0
            continue

        fm = FENCE_OPEN_RE.match(line)
        if fm:
            marker = fm.group(1)
            fence_char = marker[0]
            fence_len = len(marker)
            current_path = None
            continue

        if line.strip() == "":
            current_path = None
            continue

        is_table = line.lstrip(" \t").startswith("|")
        if is_table or LIST_ITEM_RE.match(line):
            current_path = None

        pos = 0
        n = len(line)
        while pos < n:
            m = TOKEN_RE.search(line, pos)
            if not m:
                break
            pos = m.end()

            if m.group("rparen"):
                current_path = None
                continue

            if m.group("other"):
                current_path = None
                continue

            if m.group("full"):
                rel_path = m.group("fpath")
                a_str = m.group("fa")
                b_str = m.group("fb")
                a = int(a_str)
                b = int(b_str) if b_str is not None else a
                current_path = rel_path
                citations += 1
                reason = check_one(corpus, pin, cache, rel_path, a, b)
                if reason is not None:
                    misses.append(f"citation: {disp}:{line_no}: {m.group('full')}: {reason}")
                # Direct `,<a>` or `,<a>-<b>` continuations immediately after the citation.
                while pos < n:
                    cm = COMMA_CONT_RE.match(line, pos)
                    if not cm:
                        break
                    pos = cm.end()
                    ca_str = cm.group("a")
                    cb_str = cm.group("b")
                    ca = int(ca_str)
                    cb = int(cb_str) if cb_str is not None else ca
                    citations += 1
                    creason = check_one(corpus, pin, cache, rel_path, ca, cb)
                    if creason is not None:
                        misses.append(
                            f"citation: {disp}:{line_no}: {fmt_token(rel_path, ca_str, cb_str)}: {creason}"
                        )
                continue

            if m.group("bt_cont") or m.group("cont"):
                if current_path is None:
                    continue
                if m.group("bt_cont"):
                    a_str = m.group("ba")
                    b_str = m.group("bb")
                else:
                    a_str = m.group("ca")
                    b_str = m.group("cb")
                a = int(a_str)
                b = int(b_str) if b_str is not None else a
                citations += 1
                reason = check_one(corpus, pin, cache, current_path, a, b)
                if reason is not None:
                    misses.append(
                        f"citation: {disp}:{line_no}: {fmt_token(current_path, a_str, b_str)}: {reason}"
                    )
                # Direct `,<a>` or `,<a>-<b>` continuations after a `:<a>` continuation too.
                while pos < n:
                    cm = COMMA_CONT_RE.match(line, pos)
                    if not cm:
                        break
                    pos = cm.end()
                    ca_str = cm.group("a")
                    cb_str = cm.group("b")
                    ca = int(ca_str)
                    cb = int(cb_str) if cb_str is not None else ca
                    citations += 1
                    creason = check_one(corpus, pin, cache, current_path, ca, cb)
                    if creason is not None:
                        misses.append(
                            f"citation: {disp}:{line_no}: {fmt_token(current_path, ca_str, cb_str)}: {creason}"
                        )

        if is_table:
            current_path = None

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

    if not corpus_is_git(corpus):
        with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as f: f.write("citations-corpus\n")
        return 0

    pin, err = read_pin()
    if err is not None:
        print(err, file=sys.stderr)
        return 2

    if not pin_exists(corpus, pin):
        print(f"citation: {PIN_FILE}:1: {pin}: pin_unknown")
        return 1

    cache = {}
    total_citations = 0
    all_misses = []
    for disp, path in files:
        count, misses = scan_file(disp, path, corpus, pin, cache)
        total_citations += count
        all_misses.extend(misses)

    if all_misses:
        for line in all_misses:
            print(line)
        return 1

    print(f"check-citations: ok ({total_citations} citations, {len(files)} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
