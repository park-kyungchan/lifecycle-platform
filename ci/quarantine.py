#!/usr/bin/env python3
"""The quarantine of chance-failing Rust tests (specs/ap/check.md R37): reads ci/quarantine.json for ./check.

Usage:
  quarantine.py select --targets <all | name,name,... | ''> [--file <path>] [--today YYYY-MM-DD]
  quarantine.py check [--file <path>]

`select` validates the file, then prints one line per active entry whose target is named, each
`<target>TAB<test>TAB<until>TAB<finding>`: an entry is active when its `until` is today (UTC) or later.
An entry whose `until` has passed is left out, so that its test runs in the main run as any other.
`check` only validates. A file that cannot be read or breaks a rule of R37 prints one line,
`quarantine_invalid@check: <file>: <reason>`, and exits 2. Standard library only; writes nothing.
"""
import datetime
import json
import re
import sys
from pathlib import Path

MEMBERS = ("test", "target", "entered", "until", "finding")
MAX_ENTRIES = 5
MAX_DAYS = 14
DATE_RE = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}")
TEST_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(::[A-Za-z_][A-Za-z0-9_]*)*")
TARGET_RE = re.compile(r"[a-z0-9_]+")
FINDING_RE = re.compile(r"\S+")
DEFAULT_FILE = "ci/quarantine.json"


def safe(text):
    """The text on one line: every character that is not printable (control characters of any kind, line and paragraph
    separators, unassigned code points) as its escape, so that no diagnostic holds a raw newline."""
    return "".join(c if c.isprintable() else c.encode("unicode_escape").decode("ascii") for c in str(text))


def printable(value):
    """A string member holds printable text only: no control character (category Cc, C1 included), no separator but
    the space (which the patterns below refuse) and nothing else `str.isprintable` refuses."""
    return isinstance(value, str) and value.isprintable()


def parse_date(value):
    if not isinstance(value, str) or not DATE_RE.fullmatch(value):
        return None
    try:
        return datetime.date.fromisoformat(value)
    except ValueError:
        return None


def defined_elsewhere(test, target, tests_dir, sources):
    """The Rust files under crates/ other than the target's own that define a function of the test's last name.

    libtest's `--skip <name> --exact` of the main cargo run applies to every test binary of the run, while the retry
    names one binary: a name that two binaries share would be excused in both and retried in one."""
    last = test.rsplit("::", 1)[-1]
    pattern = re.compile(r"\bfn\s+" + re.escape(last) + r"\s*[(<]")
    own = tests_dir / f"{target}.rs"
    return [path for path, text in sources if path != own and pattern.search(text)]


def read_sources(tests_dir):
    """Every (path, text) of the Rust files under the crates/ directory that holds the tests' crate, strictly decoded,
    and the files that could not be read or decoded."""
    out, unreadable = [], []
    for path in sorted(tests_dir.parent.parent.rglob("*.rs")):
        try:
            out.append((path, path.read_text(encoding="utf-8")))
        except (OSError, UnicodeDecodeError):
            unreadable.append(path)
    return out, unreadable


def errors(entries, tests_dir):
    """Every broken rule of the file, one text each; [] when the file holds."""
    if not isinstance(entries, list):
        return ["the file is not a JSON array"]
    found = []
    if len(entries) > MAX_ENTRIES:
        found.append(f"{len(entries)} quarantined tests, at most {MAX_ENTRIES} (trip M9: fix tests, do not quarantine more)")
    seen = set()
    sources = None
    for i, entry in enumerate(entries):
        label = f"entry {i}"
        if not isinstance(entry, dict):
            found.append(f"{label} is not an object")
            continue
        missing = [m for m in MEMBERS if m not in entry]
        extra = sorted(str(k) for k in entry if k not in MEMBERS)
        if missing:
            found.append(f"{label} lacks {', '.join(missing)}")
        if extra:
            found.append(f"{label} has other members: {', '.join(safe(repr(k)) for k in extra)}")
        if missing:
            continue
        test, target, finding = entry["test"], entry["target"], entry["finding"]
        for member in MEMBERS:
            if not printable(entry[member]):
                found.append(f"{label} {member} is not printable text")
        if not printable(test) or not TEST_RE.fullmatch(test):
            found.append(f"{label} test is not a Rust test name")
        elif test in seen:
            found.append(f"{label} test {test} is named twice")
        else:
            seen.add(test)
        if not printable(target) or not TARGET_RE.fullmatch(target):
            found.append(f"{label} target is not a test binary name")
        elif not (tests_dir / f"{target}.rs").is_file():
            found.append(f"{label} target {target} names no file crates/ap/tests/{target}.rs")
        elif printable(test) and TEST_RE.fullmatch(test):
            if sources is None:
                sources, unreadable = read_sources(tests_dir)
                for path in unreadable:
                    found.append(f"{safe(path)} cannot be read as UTF-8 text, so that no name can be checked against it")
            others = defined_elsewhere(test, target, tests_dir, sources)
            for other in others[:3]:
                found.append(f"{label} test {test} is also defined in {safe(other.relative_to(tests_dir.parent.parent.parent))}: "
                             "a skip of its name would excuse that test too; rename one of them")
            if len(others) > 3:
                found.append(f"{label} test {test} is also defined in {len(others) - 3} more files")
        if not printable(finding) or not FINDING_RE.fullmatch(finding):
            found.append(f"{label} finding is not a store key")
        entered, until = parse_date(entry["entered"]), parse_date(entry["until"])
        if entered is None:
            found.append(f"{label} entered is not a date YYYY-MM-DD")
        if until is None:
            found.append(f"{label} until is not a date YYYY-MM-DD")
        if entered is not None and until is not None:
            if until <= entered:
                found.append(f"{label} until is not after entered")
            elif (until - entered).days > MAX_DAYS:
                found.append(f"{label} until is more than {MAX_DAYS} days after entered")
    return found


def load(path, tests_dir):
    """The entries of the file; raises ValueError with the reason when it cannot be read or breaks a rule."""
    try:
        entries = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError) as exc:
        raise ValueError(f"cannot be read ({type(exc).__name__})")
    except json.JSONDecodeError as exc:
        raise ValueError(f"is not JSON ({safe(exc.msg)} at line {exc.lineno})")
    except RecursionError:
        raise ValueError("is not JSON that this check reads (nested too deep)")
    found = errors(entries, tests_dir)
    if found:
        raise ValueError(safe("; ".join(found)))
    return entries


def active(entries, today, targets):
    """The entries whose until is `today` or later and whose target is in `targets` (None: every target)."""
    return [
        e for e in entries
        if parse_date(e["until"]) >= today and (targets is None or e["target"] in targets)
    ]


def main(argv):
    if len(argv) < 2 or argv[1] not in ("select", "check"):
        print("usage: quarantine.py select --targets <all|a,b|''> [--file F] [--today D] | check [--file F]", file=sys.stderr)
        return 2
    opts = {"--file": DEFAULT_FILE, "--targets": None, "--today": None}
    rest = argv[2:]
    while rest:
        if rest[0] not in opts or len(rest) < 2:
            print(f"quarantine_usage@check: {safe(rest[0])}", file=sys.stderr)
            return 2
        opts[rest[0]], rest = rest[1], rest[2:]
    path = opts["--file"]
    tests_dir = Path("crates/ap/tests")
    try:
        entries = load(path, tests_dir)
    except ValueError as exc:
        print(f"quarantine_invalid@check: {safe(path)}: {safe(exc)}", file=sys.stderr)
        return 2
    if argv[1] == "check":
        return 0
    if opts["--targets"] is None:
        print("quarantine_usage@check: select needs --targets", file=sys.stderr)
        return 2
    today = datetime.datetime.now(datetime.timezone.utc).date()
    if opts["--today"] is not None:
        today = parse_date(opts["--today"])
        if today is None:
            print("quarantine_usage@check: --today is not a date", file=sys.stderr)
            return 2
    if opts["--targets"] != "all" and not all(TARGET_RE.fullmatch(t) for t in opts["--targets"].split(",") if t) \
            or "\n" in opts["--targets"]:
        print("quarantine_usage@check: --targets is all or a comma list of test binary names", file=sys.stderr)
        return 2
    targets = None if opts["--targets"] == "all" else {t for t in opts["--targets"].split(",") if t}
    for e in active(entries, today, targets):
        print("\t".join((e["target"], e["test"], e["until"], e["finding"])))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
