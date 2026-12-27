#!/usr/bin/env python3
"""Offline tests of scripts/ap-expect against specs/ap/expect.md (R1-R7).

Fake ont and fake gh binaries on PATH stand for the store and GitHub. Every
call is logged so tests prove no writing command of ont or gh is ever invoked.
All names, repositories, runs and decisions are synthetic.
"""
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-expect"

FAKE_ONT = r"""#!/usr/bin/env python3
import json, os, sys
d = os.environ["FAKE_DIR"]
argv = sys.argv[1:]
raw = sys.stdin.read()
with open(os.path.join(d, "ont.log"), "a", encoding="utf-8") as fh:
    fh.write(json.dumps({"argv": argv, "body": raw}) + "\n")
fx = json.load(open(os.path.join(d, "ont.json"), encoding="utf-8"))
if fx.get("fail_cmds") and any(argv[:len(c)] == c for c in fx["fail_cmds"]):
    sys.stderr.write("ont simulated failure\n")
    sys.exit(1)
if fx.get("raw_on") and argv[:1] == [fx["raw_on"]]:
    sys.stdout.write("not json")
    sys.exit(0)
body = json.loads(raw) if raw else {}
if argv == ["get"]:
    key = body["id"]["native_key"]
    if "get_objects" in fx:
        objs = fx["get_objects"]
    else:
        obj = fx.get("decisions", {}).get(key)
        if obj is None:
            objs = []
        else:
            raw_fields = obj["head"]["fields"]
            decoy = {"expected": {"kind": "value", "value": "expect metric=bogus"}, "due_at": {"kind": "value", "value": "bad"}}
            obs = [
                {
                    "revision": "r0",
                    "source_revision": "s0",
                    "observed_at": 1,
                    "fresh_until": 100,
                    "change": "initial",
                    "supersedes": None,
                    "coverage": "complete",
                    "fields": decoy,
                    "lineage": {"artifact_sha256": "a" * 64, "pointer": ""},
                    "stale": False,
                    "schema": {"domain": "work", "version": 1},
                },
                {
                    "revision": "r1",
                    "source_revision": "s1",
                    "observed_at": 2,
                    "fresh_until": 200,
                    "change": "update",
                    "supersedes": "r0",
                    "coverage": "complete",
                    "fields": raw_fields,
                    "lineage": {"artifact_sha256": "b" * 64, "pointer": ""},
                    "stale": False,
                    "schema": {"domain": "work", "version": 1},
                },
            ]
            objs = [{
                "id": obj["id"],
                "scope": {"instance": "vps://palantirkc", "account": "root", "domain": "work", "labels": {}},
                "head": "r1",
                "observations": obs,
            }]
    print(json.dumps({"status": "ok", "result": {"objects": objs, "basis": {"older_omitted": 0, "oversized_excluded": 0}}}))
elif argv == ["search"]:
    ot = body.get("object_type")
    if ot == "decision":
        pages = fx.get("decision_pages")
        if pages is not None:
            cont = body.get("continuation") or "__first__"
            p = pages.get(cont, {"objects": [], "continuation": None})
            print(json.dumps({"status": "ok", "result": {"objects": p["objects"], "continuation": p.get("continuation")}}))
        else:
            objs = list(fx.get("decisions", {}).values())
            w = body.get("where") or {}
            if "eq" in w and w["eq"][0] == "intent":
                want = w["eq"][1]["native_key"]
                objs = [o for o in objs if isinstance(o, dict) and isinstance(o.get("head"), dict) and ((o["head"].get("fields", {}).get("intent") or {}).get("value") or {}).get("native_key") == want]
            print(json.dumps({"status": "ok", "result": {"objects": objs, "continuation": None}}))
    elif ot == "review":
        pages = fx.get("review_pages")
        if pages is not None:
            cont = body.get("continuation") or "__first__"
            p = pages.get(cont, {"objects": [], "continuation": None})
            print(json.dumps({"status": "ok", "result": {"objects": p["objects"], "continuation": p.get("continuation")}}))
        else:
            objs = fx.get("reviews", [])
            print(json.dumps({"status": "ok", "result": {"objects": objs, "continuation": None}}))
    else:
        sys.exit(3)
else:
    sys.stderr.write(f"unexpected ont argv: {argv}\n")
    sys.exit(9)
"""

FAKE_GH = r"""#!/usr/bin/env python3
import json, os, sys
from urllib.parse import parse_qs, urlparse
d = os.environ["FAKE_DIR"]
argv = sys.argv[1:]
with open(os.path.join(d, "gh.log"), "a", encoding="utf-8") as fh:
    fh.write(json.dumps({"argv": argv, "gh_token_set": "GH_TOKEN" in os.environ}) + "\n")
fx = json.load(open(os.path.join(d, "gh.json"), encoding="utf-8"))
path = argv[-1]
for needle in fx.get("fail_paths", []):
    if needle in path:
        sys.stderr.write("gh simulated failure\n")
        sys.exit(1)
if path in fx.get("raw_paths", []):
    sys.stdout.write("not json")
    sys.exit(0)
u = urlparse(path)
qs = parse_qs(u.query)
page = int((qs.get("page") or ["1"])[0])
parts = u.path.split("/")
# repos/<owner>/<repo>/actions/runs
if len(parts) == 5 and parts[0] == "repos" and parts[3:] == ["actions", "runs"]:
    repo = f"{parts[1]}/{parts[2]}"
    per = int((qs.get("per_page") or ["100"])[0])
    pages = fx.get("run_pages", {}).get(repo)
    if pages is not None:
        resp = pages.get(str(page), {"total_count": 0, "workflow_runs": []})
        print(json.dumps(resp))
    else:
        data = fx.get("runs", {}).get(repo, [])
        event = (qs.get("event") or [None])[0]
        if event:
            data = [r for r in data if r.get("event") == event]
        created = (qs.get("created") or [None])[0]
        if created and ".." in created:
            lo, hi = created.split("..", 1)
            def _in_win(r):
                ts = r.get("created_at")
                if not isinstance(ts, str) or len(ts) < 19 or not ts[:4].isdigit():
                    return True
                return lo <= ts[:19] + "Z" <= hi
            data = [r for r in data if _in_win(r)]
        start = (page - 1) * per
        chunk = data[start:start + per]
        tc = fx.get("total_count_override", {}).get(repo, len(data))
        print(json.dumps({"total_count": tc, "workflow_runs": chunk}))
# repos/<owner>/<repo>/actions/runs/<id>/attempts/1/jobs
elif len(parts) == 9 and parts[0] == "repos" and parts[3:5] == ["actions", "runs"] and parts[6:] == ["attempts", "1", "jobs"]:
    repo = f"{parts[1]}/{parts[2]}"
    rid = parts[5]
    jobs = fx.get("jobs", {}).get(f"{repo}:{rid}", [])
    per = int((qs.get("per_page") or ["100"])[0])
    start = (page - 1) * per
    chunk = jobs[start:start + per]
    print(json.dumps({"total_count": len(jobs), "jobs": chunk}))
else:
    sys.stderr.write(f"unexpected gh path: {path}\n")
    sys.exit(9)
"""


def write_exec(path: Path, text: str) -> None:
    path.write_text(text, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IEXEC)


def utc_day(days_ago=0):
    base = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0) - timedelta(days=days_ago)
    return lambda days=0, hours=0, minutes=0, seconds=0: (
        base + timedelta(days=days, hours=hours, minutes=minutes, seconds=seconds)
    ).strftime("%Y-%m-%dT%H:%M:%SZ")


def decision_obj(key, expected=None, due_at="2099-01-01T00:00:00Z", outcome=None, intent="ci-loop"):
    fields = {"intent": {"kind": "value", "value": {"object_type": "intent", "native_key": intent}}}
    if expected is not None:
        fields["expected"] = {"kind": "value", "value": expected}
    if due_at is not None:
        fields["due_at"] = {"kind": "value", "value": due_at}
    if outcome is not None:
        fields["outcome"] = {"kind": "value", "value": outcome}
    return {"id": {"object_type": "decision", "native_key": key}, "head": {"fields": fields}}


def review_obj(key, repo, pr, verdict, closed_at, model="m-a", status="closed", kind="packet", carried_from=None):
    fields = {
        "repository": {"kind": "value", "value": repo},
        "pull_request": {"kind": "value", "value": pr},
        "verdict": {"kind": "value", "value": verdict},
        "closed_at": {"kind": "value", "value": closed_at},
        "model": {"kind": "value", "value": model},
        "status": {"kind": "value", "value": status},
        "kind": {"kind": "value", "value": kind},
    }
    if carried_from is not None:
        fields["carried_from"] = {"kind": "value", "value": carried_from}
    return {"id": {"object_type": "review", "native_key": key}, "head": {"fields": fields}}


def ci_run(rid, created_at, status="completed", conclusion="success", attempt=1, name="CI", event="pull_request"):
    return {
        "id": rid,
        "name": name,
        "event": event,
        "status": status,
        "conclusion": conclusion,
        "run_attempt": attempt,
        "created_at": created_at,
    }


def job(name, started_at, completed_at, status="completed", conclusion="success"):
    return {
        "name": name,
        "status": status,
        "conclusion": conclusion,
        "started_at": started_at,
        "completed_at": completed_at,
    }


class ExpectTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="ap-expect-test.")
        self.dir = Path(self.tmp.name)
        self.bin = self.dir / "bin"
        self.bin.mkdir()
        write_exec(self.bin / "ont", FAKE_ONT)
        write_exec(self.bin / "gh", FAKE_GH)
        self.set_ont({})
        self.set_gh({})

    def tearDown(self):
        self.tmp.cleanup()

    def set_ont(self, data):
        (self.dir / "ont.json").write_text(json.dumps(data), encoding="utf-8")

    def set_gh(self, data):
        (self.dir / "gh.json").write_text(json.dumps(data), encoding="utf-8")

    def run_cli(self, *args):
        env = {
            "PATH": str(self.bin) + os.pathsep + os.environ.get("PATH", ""),
            "FAKE_DIR": str(self.dir),
        }
        return subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), *args],
            env=env,
            capture_output=True,
            text=True,
            timeout=20,
        )

    def ont_log(self):
        p = self.dir / "ont.log"
        return [json.loads(ln) for ln in p.read_text(encoding="utf-8").splitlines()] if p.exists() else []

    def gh_log(self):
        p = self.dir / "gh.log"
        return [json.loads(ln) for ln in p.read_text(encoding="utf-8").splitlines()] if p.exists() else []

    def assert_read_only(self):
        for c in self.ont_log():
            self.assertIn(c["argv"], (["search"], ["get"]), f"unexpected ont call: {c['argv']}")
        for c in self.gh_log():
            argv = c["argv"]
            self.assertEqual(argv[:2], ["api", "-H"], f"unexpected gh call: {argv}")
            self.assertFalse(any(x in argv for x in ("-X", "--method", "-f", "-F", "--input", "--raw-field")), argv)
            self.assertFalse(c["gh_token_set"])

    # spec: specs/ap/expect.md#R1
    # spec: specs/ap/expect.md#R2
    # spec: specs/ap/expect.md#R5
    def test_ci_run_wall_held_missed_and_first_n_not_newest(self):
        repo = "org/r1"
        at = utc_day(days_ago=1)
        after = at()
        # Runs given newest-first like GitHub API returns; first 2 qualifying are 101 (100s) and 102 (200s) -> median 150s.
        # Run 103 (900s) is newer and MUST NOT be included in the first 2.
        runs = [
            ci_run(103, at(hours=3)),
            ci_run(102, at(hours=2)),
            ci_run(101, at(hours=1)),
            ci_run(100, at(seconds=-1)),  # before after
        ]
        jobs = {
            f"{repo}:101": [
                job("scope", at(hours=1), at(hours=1, seconds=10)),
                job("engine-tree", at(hours=1, seconds=10), at(hours=1, seconds=30)),
                job("test (run)", at(hours=1, seconds=30), at(hours=1, minutes=1, seconds=40)),
                job("engine", at(hours=1, seconds=10), at(hours=1, seconds=10), conclusion="skipped"),
            ],
            f"{repo}:102": [
                job("scope", at(hours=2), at(hours=2, seconds=20)),
                job("test (run)", at(hours=2, seconds=20), at(hours=2, minutes=3, seconds=20)),
                job("engine", at(hours=2, seconds=20), at(hours=2, seconds=20), conclusion="skipped"),
            ],
            f"{repo}:103": [
                job("test (run)", at(hours=3), at(hours=3, minutes=15)),
            ],
        }
        self.set_ont({
            "decisions": {
                "d-held": decision_obj(
                    "d-held",
                    f"expect metric=ci_run_wall repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=2 stat=median max=160s baseline=300s. Extra prose.",
                    due_at="2099-02-01T00:00:00Z",
                ),
                "d-miss": decision_obj(
                    "d-miss",
                    f"expect metric=ci_run_wall repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=2 stat=median max=140s",
                    due_at="2099-01-01T00:00:00Z",
                ),
            }
        })
        self.set_gh({"runs": {repo: runs}, "jobs": jobs})

        r = self.run_cli()
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = r.stdout.splitlines()
        # Oldest due_at first: d-miss before d-held.
        self.assertIn("d-miss  missed", lines[0])
        self.assertIn("median 150 s", lines[0])
        self.assertEqual(lines[1].strip(), "ont action list judge_decision")
        self.assertIn("d-held  held", lines[2])
        self.assertIn("baseline 300 s", lines[2])
        self.assertEqual(lines[3].strip(), "ont action list judge_decision")
        # Run 103 jobs must never have been fetched, and runs list fetched only once.
        paths = [c["argv"][-1] for c in self.gh_log()]
        self.assertEqual(sum("/actions/runs?" in p for p in paths), 1)
        self.assertFalse(any("/runs/103/" in p for p in paths))
        self.assert_read_only()

        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 0)
        data = json.loads(rj.stdout)
        self.assertEqual([x["decision"] for x in data], ["d-miss", "d-held"])
        self.assertEqual(data[0]["sample"], [101, 102])
        self.assertEqual(data[0]["value"], 150.0)
        self.assertEqual(data[0]["judge_hint"], "ont action list judge_decision")

    # spec: specs/ap/expect.md#R3
    def test_ci_run_filters_rerun_engine_without_rust_and_running_blocker(self):
        repo = "org/r2"
        at = utc_day(days_ago=1)
        after = at()
        runs = [
            ci_run(201, at(hours=1), attempt=2, conclusion="success"),  # attempt 1 failed -> not clean
            ci_run(202, at(hours=2)),  # engine ran -> neither
            ci_run(203, at(hours=3)),  # without-rust -> qualifies for without-rust only
            ci_run(204, at(hours=4)),  # with-rust (120s)
            ci_run(205, at(hours=5), status="in_progress", conclusion=None),  # blocks 206
            ci_run(206, at(hours=6)),  # must NOT be counted
        ]
        jobs = {
            f"{repo}:201": [
                job("test (run)", at(hours=1), at(hours=1, minutes=1), conclusion="failure"),
            ],
            f"{repo}:202": [
                job("engine", at(hours=2), at(hours=2, minutes=1), conclusion="success"),
                job("test (run)", at(hours=2), at(hours=2, minutes=1, seconds=30), conclusion="success"),
            ],
            f"{repo}:203": [
                job("scope", at(hours=3), at(hours=3, seconds=10)),
                job("lint", at(hours=3, seconds=10), at(hours=3, minutes=1)),
                job("test (run)", at(hours=3, seconds=10), at(hours=3, seconds=10), conclusion="skipped"),
                job("engine", at(hours=3, seconds=10), at(hours=3, seconds=10), conclusion="skipped"),
                job("rust", at(hours=3, minutes=1), at(hours=3, minutes=1, seconds=5)),
            ],
            f"{repo}:204": [
                job("scope", at(hours=4), at(hours=4, seconds=10)),
                job("test (run)", at(hours=4, seconds=10), at(hours=4, minutes=2)),
                job("engine", at(hours=4, seconds=10), at(hours=4, seconds=10), conclusion="skipped"),
            ],
            f"{repo}:206": [
                job("test (run)", at(hours=6), at(hours=6, minutes=1)),
            ],
        }
        self.set_ont({
            "decisions": {
                "d-with": decision_obj(
                    "d-with",
                    f"expect metric=ci_run_wall repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=2 stat=median max=200s",
                ),
                "d-without": decision_obj(
                    "d-without",
                    f"expect metric=ci_run_wall repo={repo} runs=clean-first-attempt,without-rust,pull_request after={after} n=1 stat=median max=90s",
                ),
            }
        })
        self.set_gh({"runs": {repo: runs}, "jobs": jobs})

        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 0, rj.stderr)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-with"]["state"], "waiting")
        self.assertEqual(by_key["d-with"]["sample"], [204])
        self.assertIn("1 of 2, median so far 120 s, max 200 s", by_key["d-with"]["reading"])
        self.assertEqual(by_key["d-without"]["state"], "held")
        self.assertEqual(by_key["d-without"]["sample"], [203])
        self.assertEqual(by_key["d-without"]["value"], 65.0)
        paths = [c["argv"][-1] for c in self.gh_log()]
        self.assertFalse(any("/runs/206/" in p for p in paths))
        self.assert_read_only()

    # spec: specs/ap/expect.md#R2
    # spec: specs/ap/expect.md#R3
    def test_ci_job_held_missed_and_waiting(self):
        repo = "org/r3"
        at = utc_day(days_ago=1)
        after = at()
        runs = [ci_run(301, at(hours=1)), ci_run(302, at(hours=2))]
        jobs = {
            f"{repo}:301": [
                job("test (run)", at(hours=1, seconds=10), at(hours=1, minutes=1)),  # 50s
            ],
            f"{repo}:302": [
                job("test (run)", at(hours=2, seconds=10), at(hours=2, minutes=1, seconds=20)),  # 70s
            ],
        }
        self.set_ont({
            "decisions": {
                "dj-held": decision_obj("dj-held", f"expect metric=ci_job repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=2 stat=median max=60s job=test_(run)"),
                "dj-miss": decision_obj("dj-miss", f"expect metric=ci_job repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=2 stat=median max=55s job=test_(run)"),
                "dj-wait": decision_obj("dj-wait", f"expect metric=ci_job repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=3 stat=median max=60s job=test_(run)"),
            }
        })
        self.set_gh({"runs": {repo: runs}, "jobs": jobs})
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 0, rj.stderr)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["dj-held"]["state"], "held")
        self.assertEqual(by_key["dj-held"]["value"], 60.0)
        self.assertEqual(by_key["dj-miss"]["state"], "missed")
        self.assertEqual(by_key["dj-wait"]["state"], "waiting")
        self.assertIn("2 of 3, median so far 60 s, max 60 s", by_key["dj-wait"]["reading"])
        self.assert_read_only()

    # spec: specs/ap/expect.md#R4
    def test_first_look_repair_held_missed_waiting_and_paging(self):
        # PR 1 in org/a had an earlier review BEFORE after (accept), then a second review AFTER after (repair) -> excluded!
        # PR 2 in org/a first closed AFTER after (repair, m-a).
        # PR 3 in org/b first closed AFTER after (accept, m-a).
        # PR 4 in org/a first closed AFTER after (repair, m-b).
        # PR 5 in org/a first closed AFTER after (accept, m-a), newer (must not be used when n=2).
        at = utc_day(days_ago=1)
        after = at()
        page1 = [
            review_obj("rev-1a", "org/a", 1, "accept", at(hours=-14), "m-a"),
            review_obj("rev-1b", "org/a", 1, "repair", at(hours=1), "m-a"),
            review_obj("rev-2", "org/a", 2, "repair", at(hours=2), "m-a"),
            review_obj("rev-rev", "org/a", 9, "repair", at(hours=2, minutes=30), "m-a", status="revoked"),
        ]
        # A packet review of a diff without a pull request (they stand in the store up to 2026-12-10) is passed over.
        page1.append(review_obj("rev-no-pr", "org/a", 7, "repair", at(hours=1, minutes=30), "m-a"))
        del page1[-1]["head"]["fields"]["pull_request"]
        page2 = [
            review_obj("rev-3", "org/b", 3, "accept", at(hours=3), "m-a"),
            review_obj("rev-4", "org/a", 4, "repair", at(hours=4), "m-b"),
            review_obj("rev-5", "org/a", 5, "accept", at(hours=5), "m-a"),
        ]
        self.set_ont({
            "decisions": {
                "fl-held": decision_obj("fl-held", f"expect metric=first_look_repair repo=org/a,org/b after={after} n=2 max=50% model=m-a"),
                "fl-miss": decision_obj("fl-miss", f"expect metric=first_look_repair repo=org/a,org/b after={after} n=2 max=40% model=m-a"),
                "fl-wait": decision_obj("fl-wait", f"expect metric=first_look_repair repo=org/a,org/b after={after} n=4 max=50% model=m-a"),
            },
            "review_pages": {
                "__first__": {"objects": page1, "continuation": "tok-2"},
                "tok-2": {"objects": page2, "continuation": None},
            },
        })
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 0, rj.stderr)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["fl-held"]["state"], "held")
        self.assertEqual(by_key["fl-held"]["sample"], ["org/a#2", "org/b#3"])
        self.assertEqual(by_key["fl-held"]["value"], 50.0)
        self.assertEqual(by_key["fl-miss"]["state"], "missed")
        self.assertEqual(by_key["fl-wait"]["state"], "waiting")
        self.assertEqual(by_key["fl-wait"]["sample"], ["org/a#2", "org/b#3", "org/a#5"])
        self.assert_read_only()

    # spec: specs/ap/expect.md#R1
    def test_malformed_cases_name_offending_word_and_exit_1(self):
        cases = {
            "m-no-metric": ("expect repo=org/a", "metric"),
            "m-bad-metric": ("expect metric=bogus repo=org/a", "bogus"),
            "m-unknown-key": ("expect metric=first_look_repair repo=org/a after=2026-12-01T00:00:00Z n=1 max=10% extra=1", "extra"),
            "m-dup-key": ("expect metric=first_look_repair repo=org/a repo=org/b after=2026-12-01T00:00:00Z n=1 max=10%", "repo"),
            "m-missing-key": ("expect metric=first_look_repair repo=org/a after=2026-12-01T00:00:00Z n=1", "max"),
            "m-bad-runs": ("expect metric=ci_run_wall repo=org/a runs=dirty after=2026-12-01T00:00:00Z n=1 stat=median max=10s", "dirty"),
            "m-bad-stat": ("expect metric=ci_run_wall repo=org/a runs=clean-first-attempt,with-rust,pull_request after=2026-12-01T00:00:00Z n=1 stat=mean max=10s", "mean"),
            "m-bad-max": ("expect metric=ci_run_wall repo=org/a runs=clean-first-attempt,with-rust,pull_request after=2026-12-01T00:00:00Z n=1 stat=median max=10m", "10m"),
            "m-huge-max": ("expect metric=ci_run_wall repo=org/a runs=clean-first-attempt,with-rust,pull_request after=2026-12-01T00:00:00Z n=1 stat=median max=" + "9" * 400 + "s", "999"),
            "m-bad-pct": ("expect metric=first_look_repair repo=org/a after=2026-12-01T00:00:00Z n=1 max=120%", "120%"),
            "m-bad-n": ("expect metric=first_look_repair repo=org/a after=2026-12-01T00:00:00Z n=0 max=10%", "0"),
            "m-no-eq": ("expect metric=first_look_repair oops", "oops"),
            "m-bad-after": ("expect metric=first_look_repair repo=org/a after=2026-12-01 n=1 max=10%", "2026-12-01"),
        }
        self.set_ont({"decisions": {k: decision_obj(k, v[0]) for k, v in cases.items()}})
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 1)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        for k, (_txt, needle) in cases.items():
            self.assertEqual(by_key[k]["state"], "malformed", k)
            self.assertIn(needle, by_key[k]["reading"], k)
        self.assert_read_only()

    # spec: specs/ap/expect.md#R5
    # spec: specs/ap/expect.md#R6
    def test_failed_gh_for_one_decision_does_not_hide_another_and_overdue(self):
        at = utc_day()
        bad_after = at(days=-1)
        over_after = at(days=-30)
        over_due = at(days=-1)
        self.set_ont({
            "decisions": {
                "d-bad": decision_obj("d-bad", f"expect metric=ci_run_wall repo=org/fail runs=clean-first-attempt,with-rust,pull_request after={bad_after} n=1 stat=median max=10s", due_at="2099-01-01T00:00:00Z"),
                "d-over": decision_obj("d-over", f"expect metric=ci_run_wall repo=org/empty runs=clean-first-attempt,with-rust,pull_request after={over_after} n=5 stat=median max=10s", due_at=over_due),
            }
        })
        self.set_gh({"runs": {"org/empty": []}, "fail_paths": ["repos/org/fail/"]})
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 1)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-bad"]["state"], "unreadable")
        self.assertIn("gh api", by_key["d-bad"]["reading"])
        self.assertEqual(by_key["d-over"]["state"], "overdue")
        self.assertIn("0 of 5", by_key["d-over"]["reading"])
        self.assert_read_only()

    # spec: specs/ap/expect.md#R7
    def test_cli_filters_free_text_no_expectation_and_usage_errors(self):
        self.set_ont({
            "decisions": {
                "d-free": decision_obj("d-free", "plain sentence promise", intent="i1"),
                "d-none": decision_obj("d-none", None, intent="i1"),
                "d-judged": decision_obj("d-judged", "already judged", outcome="held", intent="i1"),
            }
        })
        # Default: skips judged, suppresses free text and no expectation into closing line.
        r0 = self.run_cli()
        self.assertEqual(r0.returncode, 0, r0.stderr)
        self.assertNotIn("d-free", r0.stdout)
        self.assertNotIn("d-none", r0.stdout)
        self.assertNotIn("d-judged", r0.stdout)
        self.assertIn("1 free text", r0.stdout)
        self.assertIn("1 no expectation", r0.stdout)

        # --intent shows free text and no expectation lines.
        r1 = self.run_cli("--intent", "i1")
        self.assertEqual(r1.returncode, 0, r1.stderr)
        self.assertIn("d-free  free text", r1.stdout)
        self.assertIn("d-none  no expectation", r1.stdout)

        # --decision reads that decision with ont get.
        r2 = self.run_cli("--decision", "d-free")
        self.assertEqual(r2.returncode, 0, r2.stderr)
        self.assertIn("d-free  free text", r2.stdout)

        # Unknown arg -> exit 2.
        r3 = self.run_cli("--bogus")
        self.assertEqual(r3.returncode, 2)
        self.assert_read_only()

    # spec: specs/ap/expect.md#R3
    def test_runs_windowed_stops_when_n_reached_and_caches(self):
        repo = "org/win"
        base = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0) - timedelta(days=5)
        after = base.strftime("%Y-%m-%dT%H:%M:%SZ")
        w1 = (base + timedelta(hours=10)).strftime("%Y-%m-%dT%H:%M:%SZ")
        w2 = (base + timedelta(days=1, hours=10)).strftime("%Y-%m-%dT%H:%M:%SZ")
        w3 = (base + timedelta(days=2, hours=10)).strftime("%Y-%m-%dT%H:%M:%SZ")
        runs = [ci_run(13, w3), ci_run(12, w2), ci_run(11, w1)]
        jobs = {
            f"{repo}:11": [job("test (run)", w1, (base + timedelta(hours=10, seconds=60)).strftime("%Y-%m-%dT%H:%M:%SZ"))],
            f"{repo}:12": [job("test (run)", w2, (base + timedelta(days=1, hours=10, seconds=120)).strftime("%Y-%m-%dT%H:%M:%SZ"))],
            f"{repo}:13": [job("test (run)", w3, (base + timedelta(days=2, hours=10, seconds=900)).strftime("%Y-%m-%dT%H:%M:%SZ"))],
        }
        self.set_ont({
            "decisions": {
                "dw-1": decision_obj("dw-1", f"expect metric=ci_run_wall repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=2 stat=median max=100s"),
                "dw-2": decision_obj("dw-2", f"expect metric=ci_run_wall repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=2 stat=median max=80s"),
            }
        })
        self.set_gh({"runs": {repo: runs}, "jobs": jobs})
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 0, rj.stderr)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["dw-1"]["sample"], [11, 12])
        self.assertEqual(by_key["dw-1"]["value"], 90.0)
        self.assertEqual(by_key["dw-2"]["state"], "missed")
        paths = [c["argv"][-1] for c in self.gh_log() if "/actions/runs?" in c["argv"][-1]]
        self.assertEqual(len(paths), 2, paths)
        self.assertIn(f"event=pull_request", paths[0])
        d1_end = (base + timedelta(seconds=86399)).strftime("%Y-%m-%dT%H:%M:%SZ")
        d2_start = (base + timedelta(seconds=86400)).strftime("%Y-%m-%dT%H:%M:%SZ")
        d2_end = (base + timedelta(seconds=86400 + 86399)).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.assertIn(f"created={after}..{d1_end}", paths[0])
        self.assertIn(f"created={d2_start}..{d2_end}", paths[1])
        d3_start = (base + timedelta(seconds=2 * 86400)).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.assertFalse(any(d3_start in p for p in paths), paths)
        self.assert_read_only()

    # spec: specs/ap/expect.md#R3
    def test_runs_incomplete_total_count_and_window_limit(self):
        repo = "org/short"
        base = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0) - timedelta(days=2)
        after = base.strftime("%Y-%m-%dT%H:%M:%SZ")
        old_after = (datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0) - timedelta(days=125)).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.set_ont({
            "decisions": {
                "d-short": decision_obj("d-short", f"expect metric=ci_run_wall repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=2 stat=median max=100s"),
                "d-many": decision_obj("d-many", f"expect metric=ci_run_wall repo=org/many runs=clean-first-attempt,with-rust,pull_request after={old_after} n=2 stat=median max=100s"),
            }
        })
        self.set_gh({
            "runs": {repo: [ci_run(1, (base + timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%SZ"))], "org/many": []},
            "total_count_override": {repo: 5},
        })
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 1)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-short"]["state"], "unreadable")
        self.assertIn("gh api", by_key["d-short"]["reading"])
        self.assertIn(repo, by_key["d-short"]["reading"])
        self.assertEqual(by_key["d-many"]["state"], "unreadable")
        self.assertIn("120", by_key["d-many"]["reading"])
        self.assert_read_only()

    # spec: specs/ap/expect.md#R3
    def test_old_after_held_when_sample_full_in_first_window(self):
        repo = "org/old"
        at = utc_day(days_ago=200)
        after = at()
        runs = [ci_run(901, at(hours=1)), ci_run(902, at(hours=2))]
        jobs = {
            f"{repo}:901": [job("test (run)", at(hours=1), at(hours=1, seconds=40))],
            f"{repo}:902": [job("test (run)", at(hours=2), at(hours=2, seconds=60))],
        }
        self.set_ont({
            "decisions": {
                "d-old-held": decision_obj(
                    "d-old-held",
                    f"expect metric=ci_run_wall repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=2 stat=median max=60s",
                ),
            }
        })
        self.set_gh({"runs": {repo: runs}, "jobs": jobs})
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 0, rj.stderr)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-old-held"]["state"], "held")
        self.assertEqual(by_key["d-old-held"]["sample"], [901, 902])
        self.assertEqual(by_key["d-old-held"]["value"], 50.0)
        paths = [c["argv"][-1] for c in self.gh_log() if "/actions/runs?" in c["argv"][-1]]
        self.assertEqual(len(paths), 1, paths)
        self.assert_read_only()

    # spec: specs/ap/expect.md#R3
    def test_runs_duplicate_id_across_pages_counted_once(self):
        repo = "org/dup"
        base = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0)
        after = base.strftime("%Y-%m-%dT%H:%M:%SZ")
        t1 = (base + timedelta(seconds=10)).strftime("%Y-%m-%dT%H:%M:%SZ")
        t2 = (base + timedelta(seconds=20)).strftime("%Y-%m-%dT%H:%M:%SZ")
        filler = [ci_run(1000 + i, (base + timedelta(seconds=100 + i)).strftime("%Y-%m-%dT%H:%M:%SZ"), event="push") for i in range(99)]
        r501, r502 = ci_run(501, t1), ci_run(502, t2)
        self.set_ont({
            "decisions": {
                "d-dup": decision_obj("d-dup", f"expect metric=ci_run_wall repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=2 stat=median max=100s"),
            }
        })
        self.set_gh({
            "run_pages": {
                repo: {
                    "1": {"total_count": 101, "workflow_runs": filler + [r501]},
                    "2": {"total_count": 102, "workflow_runs": [r501, r502]},
                }
            },
            "jobs": {
                f"{repo}:501": [job("test (run)", t1, (base + timedelta(seconds=50)).strftime("%Y-%m-%dT%H:%M:%SZ"))],
                f"{repo}:502": [job("test (run)", t2, (base + timedelta(seconds=80)).strftime("%Y-%m-%dT%H:%M:%SZ"))],
            },
        })
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 0, rj.stderr)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-dup"]["state"], "held")
        self.assertEqual(by_key["d-dup"]["sample"], [501, 502])
        self.assertEqual(by_key["d-dup"]["value"], 50.0)
        self.assert_read_only()

    # spec: specs/ap/expect.md#R3
    # spec: specs/ap/expect.md#R4
    def test_unreadable_fields_in_qualifying_records(self):
        base = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0)
        after = base.strftime("%Y-%m-%dT%H:%M:%SZ")
        ts = (base + timedelta(seconds=10)).strftime("%Y-%m-%dT%H:%M:%SZ")
        bad_run_ts = {**ci_run(1, "not-a-time"), "secret": "LEAK-RUN-TS"}
        bad_run_id = {**ci_run("abc", ts), "secret": "LEAK-RUN-ID"}
        self.set_ont({
            "decisions": {
                "d-rts": decision_obj("d-rts", f"expect metric=ci_run_wall repo=org/rts runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=10s"),
                "d-rid": decision_obj("d-rid", f"expect metric=ci_run_wall repo=org/rid runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=10s"),
                "d-rv-ca": decision_obj("d-rv-ca", f"expect metric=first_look_repair repo=org/bad-ca after={after} n=1 max=50%"),
                "d-rv-pr": decision_obj("d-rv-pr", f"expect metric=first_look_repair repo=org/bad-pr after={after} n=1 max=50%"),
                "d-rv-ok": decision_obj("d-rv-ok", f"expect metric=first_look_repair repo=org/good after={after} n=1 max=50%"),
            },
            "reviews": [
                review_obj("rev-bad-ca", "org/bad-ca", 7, "accept", "not-a-date"),
                review_obj("rev-bad-pr", "org/bad-pr", "seven", "repair", ts),
                # Noise reviews that must be passed over even with unreadable fields:
                review_obj("rev-other-repo", "org/other", "bad", "accept", "bad"),
                review_obj("rev-other-kind", "org/good", "bad", "accept", "bad", kind="note"),
                review_obj("rev-other-verdict", "org/good", "bad", "comment", "bad"),
                review_obj("rev-carried", "org/good", "bad", "accept", "bad", carried_from="rev-0"),
                review_obj("rev-ok", "org/good", 1, "accept", ts),
            ],
        })
        self.set_gh({
            "runs": {
                "org/rts": [bad_run_ts],
                "org/rid": [bad_run_id],
            },
        })
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 1)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-rts"]["state"], "unreadable")
        self.assertIn("gh api", by_key["d-rts"]["reading"])
        self.assertIn("created_at", by_key["d-rts"]["reading"])
        self.assertNotIn("LEAK-RUN-TS", by_key["d-rts"]["reading"])
        self.assertEqual(by_key["d-rid"]["state"], "unreadable")
        self.assertIn("gh api", by_key["d-rid"]["reading"])
        self.assertIn("id", by_key["d-rid"]["reading"])
        self.assertNotIn("LEAK-RUN-ID", by_key["d-rid"]["reading"])
        self.assertEqual(by_key["d-rv-ca"]["state"], "unreadable")
        self.assertIn("ont search", by_key["d-rv-ca"]["reading"])
        self.assertIn("closed_at", by_key["d-rv-ca"]["reading"])
        self.assertNotIn("not-a-date", by_key["d-rv-ca"]["reading"])
        self.assertEqual(by_key["d-rv-pr"]["state"], "unreadable")
        self.assertIn("ont search", by_key["d-rv-pr"]["reading"])
        self.assertIn("pull_request", by_key["d-rv-pr"]["reading"])
        self.assertNotIn("seven", by_key["d-rv-pr"]["reading"])
        self.assertEqual(by_key["d-rv-ok"]["state"], "held")
        self.assertEqual(by_key["d-rv-ok"]["sample"], ["org/good#1"])
        self.assert_read_only()

    # spec: specs/ap/expect.md#R1
    # spec: specs/ap/expect.md#R2
    # spec: specs/ap/expect.md#R4
    # spec: specs/ap/expect.md#R5
    def test_fractional_offset_times_strict_after_and_malformed_due_at(self):
        repo = "org/t4"
        base = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0)
        after = base.strftime("%Y-%m-%dT%H:%M:%SZ")
        t_start = base.strftime("%Y-%m-%dT%H:%M:%S.250+00:00")
        t_end = (base + timedelta(seconds=10)).strftime("%Y-%m-%dT%H:%M:%S.750Z")
        t_rev = (base + timedelta(seconds=5)).strftime("%Y-%m-%dT%H:%M:%S.123456+00:00")
        self.set_ont({
            "decisions": {
                "d-ci-ok": decision_obj("d-ci-ok", f"expect metric=ci_run_wall repo={repo} runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=20s", due_at="2099-01-01T00:00:00.5+00:00"),
                "d-fl-ok": decision_obj("d-fl-ok", f"expect metric=first_look_repair repo={repo} after={after} n=1 max=50%", due_at="2099-01-02T00:00:00+00:00"),
                "d-after-frac": decision_obj("d-after-frac", f"expect metric=first_look_repair repo={repo} after=2026-12-01T00:00:00.000Z n=1 max=50%"),
                "d-after-off": decision_obj("d-after-off", f"expect metric=first_look_repair repo={repo} after=2026-12-01T00:00:00+00:00 n=1 max=50%"),
                "d-bad-due": decision_obj("d-bad-due", f"expect metric=first_look_repair repo={repo} after={after} n=1 max=50%", due_at="not-a-due"),
            },
            "reviews": [review_obj("rev-1", repo, 1, "accept", t_rev)],
        })
        self.set_gh({
            "runs": {repo: [ci_run(41, t_start)]},
            "jobs": {f"{repo}:41": [job("test (run)", t_start, t_end)]},
        })
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 1)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-ci-ok"]["state"], "held")
        self.assertAlmostEqual(by_key["d-ci-ok"]["value"], 10.5, places=3)
        self.assertEqual(by_key["d-fl-ok"]["state"], "held")
        self.assertEqual(by_key["d-after-frac"]["state"], "malformed")
        self.assertIn("after", by_key["d-after-frac"]["reading"])
        self.assertEqual(by_key["d-after-off"]["state"], "malformed")
        self.assertIn("after", by_key["d-after-off"]["reading"])
        self.assertEqual(by_key["d-bad-due"]["state"], "malformed")
        self.assertIn("due_at", by_key["d-bad-due"]["reading"])
        self.assert_read_only()

    # spec: specs/ap/expect.md#R2
    # spec: specs/ap/expect.md#R3
    def test_ci_job_matching_missing_job_times_and_wall_missing_completed(self):
        base = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0)
        after = base.strftime("%Y-%m-%dT%H:%M:%SZ")
        t0 = base.strftime("%Y-%m-%dT%H:%M:%SZ")
        t1 = (base + timedelta(seconds=10)).strftime("%Y-%m-%dT%H:%M:%SZ")
        t2 = (base + timedelta(seconds=40)).strftime("%Y-%m-%dT%H:%M:%SZ")
        t3 = (base + timedelta(seconds=100)).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.set_ont({
            "decisions": {
                "d-exact": decision_obj("d-exact", f"expect metric=ci_job repo=org/exact runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=50s job=build_step"),
                "d-space": decision_obj("d-space", f"expect metric=ci_job repo=org/space runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=50s job=build_step"),
                "d-nojob": decision_obj("d-nojob", f"expect metric=ci_job repo=org/nojob runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=50s job=test_(run)"),
                "d-notime": decision_obj("d-notime", f"expect metric=ci_job repo=org/notime runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=50s job=test_(run)"),
                "d-skip": decision_obj("d-skip", f"expect metric=ci_job repo=org/skip runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=50s job=engine-tree"),
                "d-wall-nc": decision_obj("d-wall-nc", f"expect metric=ci_run_wall repo=org/wallnc runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=50s"),
            }
        })
        self.set_gh({
            "runs": {
                "org/exact": [ci_run(51, t0)],
                "org/space": [ci_run(52, t0)],
                "org/nojob": [ci_run(53, t0)],
                "org/notime": [ci_run(54, t0)],
                "org/skip": [ci_run(55, t0), ci_run(56, t1)],
                "org/wallnc": [ci_run(57, t0)],
            },
            "jobs": {
                "org/exact:51": [job("test", t0, t1), job("build_step", t1, t2), job("build step", t0, t3)],
                "org/space:52": [job("test", t0, t1), job("build step", t1, t2)],
                "org/nojob:53": [job("test", t0, t1)],
                "org/notime:54": [job("test (run)", None, t2)],
                "org/skip:55": [job("test (run)", t0, t1), job("engine-tree", t0, t1, conclusion="skipped")],
                "org/skip:56": [job("test (run)", t1, t2), job("engine-tree", t1, t2)],
                "org/wallnc:57": [job("test (run)", t0, None)],
            },
        })
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 1)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-exact"]["state"], "held")
        self.assertEqual(by_key["d-exact"]["value"], 30.0)
        self.assertEqual(by_key["d-space"]["state"], "held")
        self.assertEqual(by_key["d-space"]["value"], 30.0)
        self.assertEqual(by_key["d-nojob"]["state"], "unreadable")
        self.assertIn("test_(run)", by_key["d-nojob"]["reading"])
        self.assertIn("53", by_key["d-nojob"]["reading"])
        self.assertEqual(by_key["d-notime"]["state"], "unreadable")
        self.assertIn("test_(run)", by_key["d-notime"]["reading"])
        self.assertIn("54", by_key["d-notime"]["reading"])
        self.assertEqual(by_key["d-skip"]["state"], "held")
        self.assertEqual(by_key["d-skip"]["sample"], [56])
        self.assertEqual(by_key["d-wall-nc"]["state"], "unreadable")
        self.assertIn("57", by_key["d-wall-nc"]["reading"])
        self.assert_read_only()

    # spec: specs/ap/expect.md#R1
    def test_expected_newline_after_closing_dot(self):
        repo = "org/nl"
        after = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.set_ont({
            "decisions": {
                "d-lf": decision_obj("d-lf", f"expect metric=first_look_repair repo={repo} after={after} n=1 max=50%.\nSecond line prose."),
                "d-crlf": decision_obj("d-crlf", f"expect metric=first_look_repair repo={repo} after={after} n=1 max=50%.\r\nMore prose."),
            },
            "reviews": [review_obj("rev-nl", repo, 1, "accept", after)],
        })
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 0, rj.stderr)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-lf"]["state"], "held")
        self.assertEqual(by_key["d-crlf"]["state"], "held")
        self.assert_read_only()

    # spec: specs/ap/expect.md#R5
    # spec: specs/ap/expect.md#R7
    def test_ont_get_observation_head_form(self):
        repo = "org/get"
        after = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.set_ont({
            "decisions": {
                "d-get": decision_obj("d-get", f"expect metric=first_look_repair repo={repo} after={after} n=1 max=50%", intent="i-get"),
            },
            "reviews": [review_obj("rev-g", repo, 1, "accept", after)],
        })
        rj = self.run_cli("--decision", "d-get", "--intent", "i-get", "--json")
        self.assertEqual(rj.returncode, 0, rj.stderr)
        data = json.loads(rj.stdout)
        self.assertEqual(len(data), 1)
        self.assertEqual(data[0]["decision"], "d-get")
        self.assertEqual(data[0]["state"], "held")
        self.assertEqual(data[0]["due_at"], "2099-01-01T00:00:00Z")
        self.assertNotIn("Traceback", rj.stderr)

        # Missing matching observation for head revision, non-list observations, invalid head type.
        for label, bad_obj in (
            ("no-match", {"id": {"object_type": "decision", "native_key": "d-bad"}, "head": "r9", "observations": [{"revision": "r0", "fields": {}}]}),
            ("obs-str", {"id": {"object_type": "decision", "native_key": "d-bad"}, "head": "r1", "observations": "oops"}),
            ("head-int", {"id": {"object_type": "decision", "native_key": "d-bad"}, "head": 42, "observations": []}),
            ("obs-no-fields", {"id": {"object_type": "decision", "native_key": "d-bad"}, "head": "r1", "observations": [{"revision": "r1", "fields": "nope"}]}),
        ):
            self.set_ont({"get_objects": [bad_obj]})
            rb = self.run_cli("--decision", "d-bad", "--json")
            self.assertEqual(rb.returncode, 1, label)
            self.assertNotIn("Traceback", rb.stderr, label)
            rows = json.loads(rb.stdout)
            self.assertEqual(rows[0]["state"], "unreadable", label)
        self.assert_read_only()

    # spec: specs/ap/expect.md#R4
    # spec: specs/ap/expect.md#R5
    def test_knowledge_kinds_and_unknown_field_forms(self):
        after = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0).strftime("%Y-%m-%dT%H:%M:%SZ")
        good_exp = f"expect metric=first_look_repair repo=org/ok after={after} n=1 max=50%"

        def raw_dec(key, **fields):
            base = {"intent": {"kind": "value", "value": {"object_type": "intent", "native_key": "i1"}}, "due_at": {"kind": "value", "value": "2099-01-01T00:00:00Z"}}
            base.update(fields)
            return {"id": {"object_type": "decision", "native_key": key}, "head": {"fields": base}}

        decisions = {
            "d-exp-missing": raw_dec("d-exp-missing", expected={"kind": "missing"}),
            "d-due-missing": raw_dec("d-due-missing", expected={"kind": "value", "value": good_exp}, due_at={"kind": "missing"}),
            "d-out-missing": raw_dec("d-out-missing", expected={"kind": "value", "value": good_exp}, outcome={"kind": "missing"}),
            "d-exp-unknown": raw_dec("d-exp-unknown", expected={"kind": "unknown"}),
            "d-exp-null": raw_dec("d-exp-null", expected={"kind": "null"}),
            "d-exp-blank": raw_dec("d-exp-blank", expected={"kind": "blank"}),
            "d-exp-np": raw_dec("d-exp-np", expected={"kind": "not_performed"}),
            "d-exp-nokind": raw_dec("d-exp-nokind", expected={"value": good_exp}),
            "d-exp-badkind": raw_dec("d-exp-badkind", expected={"kind": "weird"}),
            "d-exp-extra": raw_dec("d-exp-extra", expected={"kind": "missing", "value": "x"}),
            "d-exp-noval": raw_dec("d-exp-noval", expected={"kind": "value"}),
            "d-exp-valnull": raw_dec("d-exp-valnull", expected={"kind": "value", "value": None}),
            "d-exp-str": raw_dec("d-exp-str", expected="bare"),
            "d-due-unknown": raw_dec("d-due-unknown", expected={"kind": "value", "value": good_exp}, due_at={"kind": "unknown"}),
            "d-out-unknown": raw_dec("d-out-unknown", expected={"kind": "value", "value": good_exp}, outcome={"kind": "unknown"}),
            "d-out-nokind": raw_dec("d-out-nokind", expected={"kind": "value", "value": good_exp}, outcome={"value": "held"}),
        }
        self.set_ont({"decisions": decisions, "reviews": [review_obj("rev-ok", "org/ok", 1, "accept", after)]})
        rj = self.run_cli("--intent", "i1", "--json")
        self.assertEqual(rj.returncode, 1)
        self.assertNotIn("Traceback", rj.stderr)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-exp-missing"]["state"], "no expectation")
        self.assertEqual(by_key["d-due-missing"]["state"], "held")
        self.assertIsNone(by_key["d-due-missing"]["due_at"])
        self.assertEqual(by_key["d-out-missing"]["state"], "held")
        for k in ("d-exp-unknown", "d-exp-null", "d-exp-blank", "d-exp-np", "d-exp-nokind", "d-exp-badkind", "d-exp-extra", "d-exp-noval", "d-exp-valnull", "d-exp-str"):
            self.assertEqual(by_key[k]["state"], "unreadable", k)
            self.assertIn("expected", by_key[k]["reading"], k)
        self.assertEqual(by_key["d-due-unknown"]["state"], "unreadable")
        self.assertIn("due_at", by_key["d-due-unknown"]["reading"])
        for k in ("d-out-unknown", "d-out-nokind"):
            self.assertEqual(by_key[k]["state"], "unreadable", k)
            self.assertIn("outcome", by_key[k]["reading"], k)

        # Review deciding fields: status, kind, carried_from, repository, pull_request, verdict, closed_at, and model when asked.
        for field in ("status", "kind", "carried_from", "repository", "pull_request", "verdict", "closed_at", "model"):
            rv = review_obj("rev-x", "org/rv", 1, "accept", after)
            rv["head"]["fields"][field] = {"kind": "unknown"}
            self.set_ont({
                "decisions": {
                    "d-no-model": decision_obj("d-no-model", f"expect metric=first_look_repair repo=org/rv after={after} n=1 max=50%"),
                    "d-with-model": decision_obj("d-with-model", f"expect metric=first_look_repair repo=org/rv after={after} n=1 max=50% model=m-a"),
                },
                "reviews": [rv],
            })
            rr = self.run_cli("--json")
            self.assertEqual(rr.returncode, 1, field)
            self.assertNotIn("Traceback", rr.stderr, field)
            rby = {x["decision"]: x for x in json.loads(rr.stdout)}
            self.assertEqual(rby["d-with-model"]["state"], "unreadable", field)
            self.assertIn(field, rby["d-with-model"]["reading"], field)
            if field == "model":
                self.assertEqual(rby["d-no-model"]["state"], "held", field)
            else:
                self.assertEqual(rby["d-no-model"]["state"], "unreadable", field)
                self.assertIn(field, rby["d-no-model"]["reading"], field)
        self.assert_read_only()

    # spec: specs/ap/expect.md#R5
    def test_malformed_ont_and_gh_shapes_no_traceback(self):
        after = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0).strftime("%Y-%m-%dT%H:%M:%SZ")
        good = decision_obj("d-good", f"expect metric=first_look_repair repo=org/sh after={after} n=1 max=50%")
        bad_objs = [
            "not-a-dict",
            123,
            None,
            {"id": "not-a-dict", "head": {"fields": {}}},
            {"id": {"object_type": "decision"}, "head": {"fields": {}}},
            {"id": {"object_type": "decision", "native_key": ""}, "head": {"fields": {}}},
            {"id": {"object_type": "decision", "native_key": 7}, "head": {"fields": {}}},
            {"id": {"object_type": "decision", "native_key": "d-bad-head"}, "head": None},
        ]
        self.set_ont({
            "decision_pages": {"__first__": {"objects": bad_objs + [good], "continuation": None}},
            "reviews": [review_obj("rev-sh", "org/sh", 1, "accept", after)],
        })
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 1)
        self.assertNotIn("Traceback", rj.stderr)
        rows = json.loads(rj.stdout)
        good_rows = [x for x in rows if x["decision"] == "d-good"]
        bad_rows = [x for x in rows if x["decision"] != "d-good"]
        self.assertEqual(len(good_rows), 1)
        self.assertEqual(good_rows[0]["state"], "held")
        self.assertEqual(len(bad_rows), len(bad_objs))
        self.assertTrue(all(x["state"] == "unreadable" for x in bad_rows))

        # Invalid continuations: empty string, False, 0, [], {}.
        for cont in ("", False, 0, [], {}):
            self.set_ont({"decision_pages": {"__first__": {"objects": [good], "continuation": cont}}})
            rc = self.run_cli("--json")
            self.assertEqual(rc.returncode, 1, repr(cont))
            self.assertNotIn("Traceback", rc.stderr, repr(cont))
            crows = json.loads(rc.stdout)
            self.assertEqual(crows[0]["state"], "unreadable", repr(cont))
            self.assertIn("continuation", crows[0]["reading"], repr(cont))

        # Unhashable conclusion from gh must not raise TypeError.
        self.set_ont({"decisions": {"d-gh": decision_obj("d-gh", f"expect metric=ci_run_wall repo=org/uh runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=10s")}})
        self.set_gh({
            "runs": {"org/uh": [ci_run(701, after)]},
            "jobs": {"org/uh:701": [job("test (run)", after, after, conclusion={"bad": 1})]},
        })
        rg = self.run_cli("--json")
        self.assertNotIn("Traceback", rg.stderr)
        self.assert_read_only()

    # spec: specs/ap/expect.md#R1
    # spec: specs/ap/expect.md#R2
    # spec: specs/ap/expect.md#R4
    def test_trailing_newline_rejected_by_patterns(self):
        after = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.set_ont({
            "decisions": {
                "d-due-nl": decision_obj("d-due-nl", f"expect metric=first_look_repair repo=org/nl1 after={after} n=1 max=50%", due_at="2099-01-01T00:00:00Z\n"),
                "d-rv-nl": decision_obj("d-rv-nl", f"expect metric=first_look_repair repo=org/nl2 after={after} n=1 max=50%"),
                "d-ci-nl": decision_obj("d-ci-nl", f"expect metric=ci_run_wall repo=org/nl3 runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=10s"),
                "d-job-nl": decision_obj("d-job-nl", f"expect metric=ci_job repo=org/nl4 runs=clean-first-attempt,with-rust,pull_request after={after} n=1 stat=median max=10s job=test"),
            },
            "reviews": [review_obj("rev-nl-bad", "org/nl2", 1, "accept", after + "\n")],
        })
        self.set_gh({
            "runs": {
                "org/nl3": [ci_run(801, after + "\n")],
                "org/nl4": [ci_run(802, after)],
            },
            "jobs": {
                "org/nl4:802": [job("test", after + "\n", after)],
            },
        })
        rj = self.run_cli("--json")
        self.assertEqual(rj.returncode, 1)
        by_key = {x["decision"]: x for x in json.loads(rj.stdout)}
        self.assertEqual(by_key["d-due-nl"]["state"], "malformed")
        self.assertIn("due_at", by_key["d-due-nl"]["reading"])
        self.assertEqual(by_key["d-rv-nl"]["state"], "unreadable")
        self.assertIn("closed_at", by_key["d-rv-nl"]["reading"])
        self.assertEqual(by_key["d-ci-nl"]["state"], "unreadable")
        self.assertIn("created_at", by_key["d-ci-nl"]["reading"])
        self.assertEqual(by_key["d-job-nl"]["state"], "unreadable")
        self.assertIn("started_at", by_key["d-job-nl"]["reading"])

        probe = subprocess.run(
            [sys.executable, "-I", "-B", "-c",
             "import importlib.machinery, importlib.util, sys; "
             "ldr = importlib.machinery.SourceFileLoader('ap_expect', sys.argv[1]); "
             "spec = importlib.util.spec_from_loader('ap_expect', ldr); "
             "m = importlib.util.module_from_spec(spec); ldr.exec_module(m); "
             "cases = [('REPO_RE', 'org/a\\n'), ('UTC_RE', '2026-12-01T00:00:00Z\\n'), ('TIME_RE', '2026-12-01T00:00:00Z\\n'), "
             "('INT_RE', '1\\n'), ('SEC_RE', '10s\\n'), ('PCT_RE', '50%\\n'), ('SAFE_RE', 'abc\\n')]; "
             "bad = [n for n, s in cases if getattr(m, n).match(s) is not None]; "
             "assert not bad, bad",
             str(SCRIPT)],
            capture_output=True, text=True, timeout=10,
        )
        self.assertEqual(probe.returncode, 0, probe.stderr)
        self.assert_read_only()


if __name__ == "__main__":
    unittest.main()
