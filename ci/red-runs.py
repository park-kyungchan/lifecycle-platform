#!/usr/bin/env python3
"""Which share of the pull request heads is red at the first run, and why (specs/ap/ci.md R21).

    python3 ci/red-runs.py [--days <n>] [--repo <name>]...     (default: 7 days, lifecycle-platform)

Reads the runs, the jobs and the logs of the failed jobs with `gh api`; writes nothing. One line for each repository.
"""
import argparse
import collections
import concurrent.futures
import datetime
import json
import re
import subprocess
import sys

OWNER = "park-kyungchan"
UNCOMPILED = re.compile(r"^error(\[E\d+\])?: .*(could not compile|warnings are denied)|^error\[E\d+\]|error TS\d+", re.M)
FAILED = re.compile(r"^ *(?:(?:FAIL|ERROR): (\w+) \(|test (\S+) \.\.\. FAILED|(?:FAIL|not ok) +(\S+))", re.M)
# The tests that hold a list or a text whole, and no behaviour; test_the_repository_* runs a static check on the tree.
LISTS = re.compile(r"^test_the_repository_|_list_is_valid_and_whole$|^test_shards_cover_|_in_the_no_test_set$"
                   r"|^every_apply_of_ap_claims_its_role$|^map_every_ap_source_")
STATIC = re.compile(r"python_step_failed@check: .*\bci/(check-|skips)|^(rule_|requirement_|citation_|reference_)\w+@|ontology-pr", re.M)
FORM = re.compile(r"^(?:AssertionError: .*)?not_wrapped@|: not_wrapped@|^Diff in ", re.M)


def classify(log):
    """The class of one red head by the joined logs of its failed jobs."""
    log = re.sub(r"(?m)^\ufeff?\d{4}-\d\d-\d\dT[\d:.]+Z ", "", log)
    if UNCOMPILED.search(log):
        return "uncompiled"
    names = {a or b or c for a, b, c in FAILED.findall(log)}
    form = bool(FORM.search(log))
    if any(not LISTS.search(n) for n in names):
        return "test"
    if form and names <= {"test_the_repository_passes"} and not re.search(r"\b(rule|requirement|citation|reference)_\w+@", log):
        return "form"
    return "list" if names or STATIC.search(log) else "form" if form else "other"


def gh(path, raw=False):
    p = subprocess.run(["gh", "api", *(["--allow-escape-sequences"] if raw else []), path], capture_output=True)
    if p.returncode:
        raise OSError(f"gh api {path.split('?')[0]}: exit {p.returncode}")
    return p.stdout.decode("utf-8", "replace") if raw else json.loads(p.stdout)


def first_result(repo, run):
    """The class of the first run of a head; "green", or None when it was cancelled or skipped."""
    base = f"repos/{OWNER}/{repo}/actions"
    first = run if run["run_attempt"] == 1 else gh(f"{base}/runs/{run['id']}/attempts/1")
    if first["conclusion"] == "success":
        return "green"
    if first["conclusion"] not in ("failure", "timed_out", "startup_failure"):
        return None
    if run["conclusion"] == "success":
        return "flaky"
    jobs = [j for j in gh(f"{base}/runs/{run['id']}/attempts/1/jobs?per_page=100")["jobs"]
            if j["conclusion"] in ("failure", "timed_out")]
    begun = [j for j in jobs if j["steps"]]
    # The last job only collects the others' results; its log names no cause.
    return classify("\n".join(gh(f"{base}/jobs/{j['id']}/logs", raw=True) for j in begun)) if begun else "not_started"


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--days", type=int, default=7)
    parser.add_argument("--repo", action="append")
    args = parser.parse_args()
    since = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=args.days)).strftime("%Y-%m-%dT%H:%M:%SZ")
    for repo in args.repo or ["lifecycle-platform"]:
        runs, page = [], 1
        while True:
            got = gh(f"repos/{OWNER}/{repo}/actions/runs?event=pull_request&status=completed&created=%3E{since}&per_page=100&page={page}")
            runs += got["workflow_runs"]
            if not got["workflow_runs"] or len(runs) >= got["total_count"]:
                break
            page += 1
        with concurrent.futures.ThreadPoolExecutor(8) as pool:
            seen = collections.Counter(filter(None, pool.map(lambda r: first_result(repo, r), runs)))
        green, red = seen.pop("green", 0), sum(seen.values())
        share = f"{100 * red / (green + red):.0f} %" if green + red else "-"
        # GitHub hands out at most 1,000 runs of a search.
        cut = " (cut at 1000 runs)" if len(runs) < got["total_count"] else ""
        print(f"{repo} since {since}: {red} of {green + red} heads red at the first run, {share}{cut}:",
              ", ".join(f"{k} {n}" for k, n in seen.most_common()) or "none")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, KeyError, ValueError) as exc:
        print(f"red_runs_unreadable: {exc}", file=sys.stderr)
        sys.exit(1)
