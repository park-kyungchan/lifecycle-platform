#!/usr/bin/env python3
"""The ledger of chance failures by test name (specs/ap/ci.md R12). Read-only; standard library only.

Usage: flake-ledger.py [<checks log>] [--days N] [--ci] [--repo <owner>/<name>] [--now <RFC 3339>]

Reads the host's checks log (default /var/lib/agent-platform/checks.jsonl; one JSON object a line with repository,
head, command, exit, end and, on newer lines, failed_tests, an array of test names; null or absent on older lines) and,
with --ci, the failed GitHub Actions runs of --repo (default park-kyungchan/lifecycle-platform) through `gh`, over the
last N days (1 to 365, default 7) up to now (each listing asks for at most 1000 runs from the window's first day on;
one that reaches the cap sets window.ci.truncated). Everything is decoded strictly as UTF-8. Prints one JSON object
  {"window": {...}, "tests": [{"test", "repository", "host_failures", "ci_failures", "chance_failures", "heads",
                               "quarantine_candidate"}]}
A failure of a test on a head is a chance failure when the same head also has a passing run of a command that runs the
test: on the host a later line of the same repository, head and command with exit 0; in CI a successful run of the
same head, or a later successful attempt of the same run. quarantine_candidate is chance_failures >= 2. It writes
nothing and prints no log text but test names; a line or run it cannot read is counted in the window, not shown; a bad
option is exit 2 with one usage line.
"""
import datetime
import json
import re
import subprocess
import sys

DEFAULT_LOG = "/var/lib/agent-platform/checks.jsonl"
DEFAULT_REPO = "park-kyungchan/lifecycle-platform"
ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
CARGO_RE = re.compile(r"(?:^|\s)test (\S+) \.\.\. FAILED\s*$")
UNITTEST_RE = re.compile(r"(?:^|\s)(?:FAIL|ERROR): (test\w*\s+\(\S+\))(?:\s.*)?$")
LIMIT = 1000
MAX_ATTEMPTS = 100
MAX_DAYS = 365
USAGE = "usage@flake-ledger: flake-ledger.py [<checks log>] [--days 1..365] [--ci] [--repo <owner>/<name>] [--now <RFC 3339 time>]"
REPO_RE = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+")
DAYS_RE = re.compile(r"[0-9]{1,3}")
RFC3339_RE = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}[Tt][0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?(?:[Zz]|[+-]([0-9]{2}):([0-9]{2}))")


def parse_rfc3339(value):
    """An RFC 3339 date-time with a time zone (the form of --now; an offset's hour 00-23, minute 00-59), or None."""
    match = RFC3339_RE.fullmatch(value) if isinstance(value, str) else None
    if match is None or (match.group(1) is not None and (int(match.group(1)) > 23 or int(match.group(2)) > 59)):
        return None
    return parse_time(value.replace("z", "Z").replace("t", "T"))


def parse_time(value):
    if not isinstance(value, str):
        return None
    try:
        when = datetime.datetime.fromisoformat(value)
        if when.tzinfo is None:
            when = when.replace(tzinfo=datetime.timezone.utc)
        return when.astimezone(datetime.timezone.utc)
    except (ValueError, OverflowError):
        return None


def failed_names(text):
    """The names of the failed-test lines of an output: Cargo's `test <name> ... FAILED` and unittest's `FAIL: ` / `ERROR: `."""
    names = []
    for raw in text.splitlines():
        line = ANSI_RE.sub("", raw).rstrip()
        match = CARGO_RE.search(line) or UNITTEST_RE.search(line)
        if match and match.group(1) not in names:
            names.append(match.group(1))
    return names


class Ledger:
    def __init__(self):
        self.rows = {}

    def row(self, test, repository):
        return self.rows.setdefault((test, repository), {"host": 0, "ci": 0, "chance": 0, "heads": set()})

    def add(self, test, repository, side, head, chance):
        row = self.row(test, repository)
        row[side] += 1
        if chance:
            row["chance"] += 1
            row["heads"].add(head)

    def tests(self):
        out = [
            {
                "test": test,
                "repository": repository,
                "host_failures": row["host"],
                "ci_failures": row["ci"],
                "chance_failures": row["chance"],
                "heads": sorted(row["heads"]),
                "quarantine_candidate": row["chance"] >= 2,
            }
            for (test, repository), row in self.rows.items()
        ]
        out.sort(key=lambda r: (-r["chance_failures"], -(r["host_failures"] + r["ci_failures"]), r["test"], r["repository"]))
        return out


EXCLUDED_REASONS = frozenset({"interrupted", "cancelled", "lock_busy", "lock_timeout"})
INTERRUPTED_EXITS = frozenset({75, 130, 143})


def read_host(path, start, end, ledger):
    """Add the host's failures of the window; returns (lines read, lines not read, unreadable_by_reason)."""
    lines, unread = [], 0
    by_reason = {}

    def bump(reason):
        nonlocal unread
        unread += 1
        by_reason[reason] = by_reason.get(reason, 0) + 1

    with open(path, "rb") as handle:
        for raw in handle:
            try:
                obj = json.loads(raw.decode("utf-8"))
            except (ValueError, RecursionError):
                bump("malformed_json")
                continue
            if not isinstance(obj, dict):
                bump("malformed_json")
                continue
            has_repo = isinstance(obj.get("repository"), str)
            has_head = isinstance(obj.get("head"), str)
            if not has_repo and not has_head:
                bump("missing_head_and_repository")
                continue
            if not has_head:
                bump("missing_head")
                continue
            if not has_repo:
                bump("missing_repository")
                continue
            when = parse_time(obj.get("end"))
            if when is None:
                bump("bad_end_time")
                continue
            code = obj.get("exit")
            if code is None:
                bump("null_exit")
                continue
            if not isinstance(code, int) or isinstance(code, bool):
                bump("null_exit")
                continue
            command = obj.get("command")
            if not isinstance(command, list) or not command or not all(isinstance(c, str) for c in command):
                bump("command_not_array")
                continue
            tests = obj.get("failed_tests")
            if tests is None:
                tests = []
            elif not isinstance(tests, list) or not all(isinstance(t, str) and t for t in tests):
                bump("failed_tests_not_array")
                continue
            # N5(a)(b): require explicit boolean `dirty` and valid `scope`; legacy rows go to missing_provenance.
            dirty = obj.get("dirty")
            scope = obj.get("scope")
            if not isinstance(dirty, bool) or scope not in ("full", "resolved", "filtered"):
                bump("missing_provenance")
                continue
            reason = obj.get("reason")
            head_reported = obj.get("head_reported")
            head_ok = head_reported is None or (isinstance(head_reported, str) and head_reported == obj["head"])
            eligible = (
                dirty is False
                and code >= 0
                and code not in INTERRUPTED_EXITS
                and (not isinstance(reason, str) or reason not in EXCLUDED_REASONS)
                and scope in ("full", "resolved")
                and head_ok
            )
            key = json.dumps(command)
            lines.append((when, obj["repository"], obj["head"], key, code, list(dict.fromkeys(tests)), eligible))
    # The log is appended to in order: a later line is one further down the file (two lines can share a second).
    passes = {}
    for index, (when, repository, head, key, code, _, eligible) in enumerate(lines):
        if eligible and code == 0 and start <= when <= end:
            passes.setdefault((repository, head, key), []).append(index)
    for index, (when, repository, head, key, code, tests, eligible) in enumerate(lines):
        if code == 0 or not tests or not (start <= when <= end):
            continue
        later = eligible and any(p > index for p in passes.get((repository, head, key), ()))
        for test in tests:
            ledger.add(test, repository, "host", head, later)
    return len(lines), unread, by_reason


def gh_json(args):
    """A listing of `gh` as a JSON array; raises RuntimeError with a fixed text when it is none."""
    try:
        done = subprocess.run(["gh", *args], capture_output=True, timeout=300)
        data = json.loads(done.stdout.decode("utf-8")) if done.returncode == 0 else None
    except subprocess.TimeoutExpired:
        raise RuntimeError("gh run list timed out")
    except (subprocess.SubprocessError, OSError, ValueError, RecursionError):
        raise RuntimeError("gh run list could not be run or read")
    if not isinstance(data, list):
        raise RuntimeError("gh run list gave no JSON array")
    return data


def gh_log(repo, run_id, attempt=None):
    args = ["run", "view", str(run_id), "--repo", repo, "--log-failed"]
    if attempt is not None:
        args[3:3] = ["--attempt", str(attempt)]
    try:
        done = subprocess.run(["gh", *args], capture_output=True, timeout=300)
        if done.returncode != 0:
            return None
        return done.stdout.decode("utf-8")
    except (subprocess.SubprocessError, OSError, ValueError):
        return None


def log_names(repo, run_id, attempt=None):
    """The failed-test names of one run's failed log, or None when that log cannot be read for any reason."""
    try:
        text = gh_log(repo, run_id, attempt)
        return None if text is None else failed_names(text)
    except Exception:
        return None


def classify(run, start, end, passed=False):
    """'out' for a run outside the window, 'bad' for one that cannot be read (no time, head or integer id), else 'ok'.
    A successful run (passed) lies in the window only when it was created and last updated (its newest attempt ended) in it."""
    when = parse_time(run.get("createdAt")) if isinstance(run, dict) else None
    if when is None:
        return "bad"
    if not start <= when <= end:
        return "out"
    if passed:
        done = parse_time(run.get("updatedAt"))
        if done is None or done < when:
            return "bad"
        if done > end:
            return "out"
    rid = run.get("databaseId")
    if not isinstance(run.get("headSha"), str) or type(rid) is not int:
        return "bad"
    return "ok"


def read_ci(repo, start, end, ledger):
    """Add the failed runs of the window and the earlier failed attempts of runs that later succeeded; returns the counts."""
    since = f">={start.strftime('%Y-%m-%d')}"
    failed = gh_json(["run", "list", "--repo", repo, "--status", "failure", "--created", since,
                      "--json", "databaseId,headSha,createdAt,event", "--limit", str(LIMIT)])
    success = gh_json(["run", "list", "--repo", repo, "--status", "success", "--created", since,
                       "--json", "databaseId,headSha,createdAt,updatedAt,event,attempt", "--limit", str(LIMIT)])
    success_heads = {r["headSha"] for r in success if classify(r, start, end, passed=True) == "ok"}
    counts = {"runs_failed": 0, "runs_retried": 0, "unreadable": 0, "truncated": len(failed) >= LIMIT or len(success) >= LIMIT}
    for run in failed:
        kind = classify(run, start, end)
        if kind == "out":
            continue
        counts["runs_failed"] += 1
        if kind == "bad":
            counts["unreadable"] += 1
            continue
        names = log_names(repo, run["databaseId"])
        if names is None:
            counts["unreadable"] += 1
            continue
        for test in names:
            ledger.add(test, repo, "ci", run["headSha"], run["headSha"] in success_heads)
    for run in success:
        kind = classify(run, start, end, passed=True)
        if kind == "out":
            continue
        attempts = run.get("attempt") if isinstance(run, dict) else None
        if kind == "ok" and type(attempts) is int and attempts < 2:
            continue
        if kind == "bad" or type(attempts) is not int or attempts > MAX_ATTEMPTS:
            counts["runs_retried"] += 1
            counts["unreadable"] += 1
            continue
        for attempt in range(1, attempts):
            counts["runs_retried"] += 1
            names = log_names(repo, run["databaseId"], attempt)
            if names is None:
                counts["unreadable"] += 1
                continue
            for test in names:
                ledger.add(test, repo, "ci", run["headSha"], True)
    return counts


def usage():
    print(USAGE, file=sys.stderr)
    return 2


def main(argv):
    log, days, ci, repo, now = DEFAULT_LOG, 7, False, DEFAULT_REPO, None
    rest = argv[1:]
    while rest:
        word = rest.pop(0)
        if word == "--ci":
            ci = True
        elif word in ("--days", "--repo", "--now") and rest:
            value = rest.pop(0)
            if word == "--days":
                if not DAYS_RE.fullmatch(value) or not 1 <= int(value) <= MAX_DAYS:
                    return usage()
                days = int(value)
            elif word == "--repo":
                if not REPO_RE.fullmatch(value):
                    return usage()
                repo = value
            else:
                now = parse_rfc3339(value)
                if now is None:
                    return usage()
        elif not word.startswith("-") and word != "" and log is DEFAULT_LOG:
            log = word
        else:
            return usage()
    end = now or datetime.datetime.now(datetime.timezone.utc)
    try:
        start = end - datetime.timedelta(days=days)
        window = {"from": start.strftime("%Y-%m-%dT%H:%M:%SZ"), "to": end.strftime("%Y-%m-%dT%H:%M:%SZ"), "days": days}
    except OverflowError:
        return usage()
    ledger = Ledger()
    try:
        window["host_lines"], window["host_unreadable"], window["unreadable_by_reason"] = read_host(log, start, end, ledger)
    except OSError:
        print("log_unreadable@flake-ledger: the checks log cannot be read", file=sys.stderr)
        return 1
    if ci:
        try:
            window["ci"] = read_ci(repo, start, end, ledger)
        except RuntimeError as exc:
            print(f"gh_failed@flake-ledger: {exc}", file=sys.stderr)
            return 1
    print(json.dumps({"window": window, "tests": ledger.tests()}))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
