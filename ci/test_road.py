"""Tests of content/skills/lead/scripts/road using fake gh, ap, ont, and lead-review."""
import json
import os
import signal
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ROAD = REPO / "content/skills/lead/scripts/road"
HEAD = "a" * 40
HEAD2 = "b" * 40
COMMIT = "c" * 40
OWNER_REPO = "park-kyungchan/lifecycle-platform"

FAKE_CLI = r"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

cmd = os.path.basename(sys.argv[0])
argv = sys.argv[1:]
st_path = Path(os.environ["FAKE_STATE"])
log_path = Path(os.environ["FAKE_LOG"])
S = json.loads(st_path.read_text(encoding="utf-8"))
body = sys.stdin.read() if cmd in ("ap", "ont") else None

def log_call(extra=None):
    row = {"cmd": cmd, "argv": argv}
    if extra is not None:
        row["extra"] = extra
    with log_path.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(row) + "\n")

def bump(key):
    cnt = S.setdefault("counts", {})
    n = cnt.get(key, 0)
    cnt[key] = n + 1
    st_path.write_text(json.dumps(S), encoding="utf-8")
    return n

def write_atomic(path, text):
    p = Path(path)
    tmp = p.with_name(f".{p.name}.{os.getpid()}.tmp")
    tmp.write_text(text, encoding="utf-8")
    os.replace(tmp, p)

if cmd == "gh":
    log_call()
    if argv[:2] == ["pr", "view"]:
        n = bump("pr_view")
        if n in S.get("pr_view_fail_at", []):
            print("gh boom", file=sys.stderr)
            sys.exit(1)
        seq = S.get("pr_seq") or []
        head = seq[min(n, len(seq) - 1)] if seq else S["head"]
        print(json.dumps({
            "headRefOid": head,
            "headRefName": S.get("branch", "feat/x"),
            "state": S.get("pr_state", "OPEN"),
            "baseRefName": "main",
        }))
        sys.exit(0)
    if argv[:1] == ["api"]:
        path = argv[1]
        if "/actions/runs?" in path:
            n = bump("runs")
            if n in S.get("runs_fail_at", []):
                print("api error", file=sys.stderr)
                sys.exit(1)
            seq = S.get("runs_seq")
            if seq is not None:
                entry = seq[min(n, len(seq) - 1)]
                print(json.dumps({"total_count": len(entry), "workflow_runs": entry}))
            else:
                runs = S.get("runs", [])
                print(json.dumps({"total_count": len(runs), "workflow_runs": runs}))
            sys.exit(0)
        if "/jobs" in path:
            n = bump("jobs")
            if n in S.get("jobs_fail_at", []):
                print("jobs error", file=sys.stderr)
                sys.exit(1)
            seq = S.get("jobs_seq")
            jobs = seq[min(n, len(seq) - 1)] if seq is not None else S.get("jobs", [])
            print(json.dumps({"total_count": len(jobs), "jobs": jobs}))
            sys.exit(0)
    print(f"unexpected gh {argv}", file=sys.stderr)
    sys.exit(1)

if cmd == "ont":
    log_call(body)
    if argv != ["search"]:
        print(json.dumps({"status": "refused", "code": "invalid_argument"}), file=sys.stderr)
        sys.exit(2)
    try:
        q = json.loads(body) if body else None
    except ValueError:
        q = None
    if not isinstance(q, dict):
        print(json.dumps({"status": "refused", "code": "invalid_argument"}), file=sys.stderr)
        sys.exit(2)
    ot = q.get("object_type")
    n = bump(f"search_{ot}")
    if n in S.get(f"search_{ot}_fail_at", []):
        print("ont down", file=sys.stderr)
        sys.exit(1)
    if ot == "merge" and S.get("merge_seq") is not None:
        rows = S["merge_seq"][min(n, len(S["merge_seq"]) - 1)]
    elif ot == "review" and S.get("review_seq") is not None:
        rows = S["review_seq"][min(n, len(S["review_seq"]) - 1)]
    else:
        rows = S.get(f"{ot}s", [])
    objs = []
    where = q.get("where") or {}
    clauses = where.get("all") if "all" in where else ([where] if where else [])
    for r in rows:
        ok = True
        for c in clauses:
            if "eq" in c and r.get(c["eq"][0]) != c["eq"][1]:
                ok = False
        if ok:
            objs.append({
                "id": {
                    "namespace": {"account": "root", "instance": "vps://palantirkc"},
                    "native_key": r["key"],
                    "object_type": ot,
                },
                "head": {"fields": {k: {"value": v} for k, v in r.items() if k != "key"}},
            })
    print(json.dumps({"result": {"objects": objs}}))
    sys.exit(0)

if cmd == "ap":
    log_call(body)
    if argv[:2] == ["merge", "request"]:
        bump("merge_request")
        req = json.loads(body or "{}")
        if S.get("merge_req_refusal"):
            err = S["merge_req_refusal"]
            print(json.dumps({"error": err}), file=sys.stderr)
            sys.exit(err.get("rc", 10))
        mkey = S.get("queued_merge_key", "m-1")
        if S.get("on_merge_req_add"):
            S.setdefault("merges", []).append({
                "key": mkey,
                "repository": req.get("repository", ""),
                "pull_request": req.get("pull_request"),
                "head": req.get("head"),
                "status": "queued",
                "outcome": "pending",
                "queued_at": "2026-12-26T16:00:00Z",
            })
            st_path.write_text(json.dumps(S), encoding="utf-8")
        if S.get("merge_wait_marker"):
            write_atomic(S["merge_wait_marker"], "waiting")
        print(json.dumps({"merge": mkey, "status": "queued", "position": 1, "intent": req.get("intent")}))
        sys.exit(0)
    sys.exit(1)

if cmd == "lead-review":
    log_call()
    bump("lead_review")
    sys.exit(2)
"""


def run_entry(run_id=1, head=HEAD, branch="feat/x", repo=OWNER_REPO,
              created="2026-12-26T16:00:00Z", attempt=1):
    return {
        "id": run_id,
        "head_sha": head,
        "path": ".github/workflows/rust.yml",
        "event": "pull_request",
        "head_branch": branch,
        "head_repository": {"full_name": repo},
        "created_at": created,
        "run_attempt": attempt,
    }


def job_entry(name="rust", status="completed", conclusion="success", job_id=10, attempt=1):
    return {
        "id": job_id,
        "name": name,
        "status": status,
        "conclusion": conclusion,
        "run_attempt": attempt,
    }


def accept_review(repo=OWNER_REPO, head=HEAD, key="rev-1", closed_at="2026-12-26T16:01:00Z"):
    return {
        "key": key,
        "kind": "packet",
        "repository": repo,
        "head": head,
        "status": "closed",
        "verdict": "accept",
        "report": "",
        "closed_at": closed_at,
    }


class RoadTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.bin = self.root / "bin"
        self.dir = self.root / "task"
        self.bin.mkdir()
        self.dir.mkdir()
        self.goal = self.dir / "goal.md"
        self.goal.write_text("Land the change.\n", encoding="utf-8")
        self.last_json = self.root / "last.json"
        self.state = self.root / "state.json"
        self.log = self.root / "calls.jsonl"
        self.fake = self.bin / "_fake"
        self.fake.write_text(FAKE_CLI, encoding="utf-8")
        self.fake.chmod(self.fake.stat().st_mode | stat.S_IEXEC)
        for name in ("gh", "ap", "ont", "lead-review"):
            (self.bin / name).symlink_to(self.fake)
        self.cfg = {
            "head": HEAD,
            "repo": OWNER_REPO,
            "branch": "feat/x",
            "runs": [run_entry()],
            "jobs": [job_entry()],
            "reviews": [accept_review()],
            "merges": [],
            "suppressions": [],
            "on_merge_req_add": True,
        }
        self._save()

    def tearDown(self):
        self.tmp.cleanup()

    def _save(self):
        self.state.write_text(json.dumps(self.cfg), encoding="utf-8")

    def _calls(self, cmd=None):
        if not self.log.exists():
            return []
        rows = [json.loads(ln) for ln in self.log.read_text(encoding="utf-8").splitlines() if ln.strip()]
        return [r for r in rows if cmd is None or r["cmd"] == cmd]

    def _env(self, env_extra=None):
        return {
            **os.environ,
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "FAKE_STATE": str(self.state),
            "FAKE_LOG": str(self.log),
            "ROAD_WAIT_SCALE": "0",
            "ROAD_LAST_JSON": str(self.last_json),
            **(env_extra or {}),
        }

    def _run(self, repo=OWNER_REPO, extra=(), env_extra=None, include_intent=True, target_dir=None):
        argv = [
            sys.executable, "-I", "-B", str(ROAD),
            "42",
            "--repo", repo,
            *(("--intent", "i-road") if include_intent else ()),
            "--session", "sess-1",
            "--agent", "lead-1",
            "--dir", str(target_dir if target_dir is not None else self.dir),
            *extra,
        ]
        p = subprocess.run(argv, cwd=self.dir, env=self._env(env_extra), text=True, capture_output=True, timeout=20)
        return p, (json.loads(p.stdout) if p.stdout.strip() else None)

    def _record_path(self, repo=OWNER_REPO, pr=42, head=HEAD, base_dir=None):
        d = base_dir if base_dir is not None else self.dir
        return d / f"road-{repo.split('/')[-1]}-{pr}-{head[:8]}.json"

    # spec: specs/ap/road.md#R1
    # spec: specs/ap/road.md#R2
    # spec: specs/ap/road.md#R3
    # spec: specs/ap/road.md#R4
    # spec: specs/ap/road.md#R5
    def test_01_all_green_installed_once(self):
        self.cfg["merge_seq"] = [
            [],
            [],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "queued", "outcome": "pending", "queued_at": "2026-12-26T16:02:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "queued_at": "2026-12-26T16:02:00Z", "closed_at": "2026-12-26T16:03:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "queued_at": "2026-12-26T16:02:00Z", "closed_at": "2026-12-26T16:03:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "queued_at": "2026-12-26T16:02:00Z", "closed_at": "2026-12-26T16:03:00Z", "installed_at": "2026-12-26T16:05:00Z"}],
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stderr + p.stdout)
        self.assertEqual(out["end"], "installed")
        self.assertEqual(out["installed_at"], "2026-12-26T16:05:00Z")
        self.assertEqual(len(self._calls("lead-review")), 0)
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)
        self.assertTrue(all(c["argv"] == ["search"] for c in self._calls("ont")))

    # spec: specs/ap/road.md#R2
    def test_02_check_red_stops_without_review(self):
        self.cfg["jobs"] = [
            job_entry(name="rust", conclusion="failure", job_id=11),
            job_entry(name="lint", conclusion="failure", job_id=12),
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 1, p.stdout)
        self.assertEqual((out["end"], out["at_step"]), ("stopped", "check"))
        self.assertIn("lint", out["why"])
        self.assertIn("gh run view 1 --log-failed", out["next"])
        self.assertEqual(len(self._calls("lead-review")), 0)
        self.assertEqual(len(self._calls("ap")), 0)

    # spec: specs/ap/road.md#R2
    def test_03_check_pending_three_times_then_passes(self):
        self.cfg["jobs_seq"] = [
            [job_entry(status="in_progress", conclusion=None)],
            [job_entry(status="in_progress", conclusion=None)],
            [job_entry(status="queued", conclusion=None)],
            [job_entry(status="completed", conclusion="success")],
        ]
        self.cfg["merge_seq"] = [
            [],
            [],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stderr + p.stdout)
        calls = self._calls()
        job_idxs = [i for i, c in enumerate(calls) if c["cmd"] == "gh" and "/jobs" in c["argv"][1]]
        req_idxs = [i for i, c in enumerate(calls) if c["cmd"] == "ap" and c["argv"][:2] == ["merge", "request"]]
        self.assertEqual(len(job_idxs), 4)
        self.assertEqual(len(req_idxs), 1)
        self.assertGreater(req_idxs[0], job_idxs[-1])

    # spec: specs/ap/road.md#R3
    def test_04_review_repair_stops_without_lead_review(self):
        rep = self.dir / "rep.md"
        rep.write_text(f"Verdict: repair\n{HEAD}\n\n## Blocking\n- src/app.py:42: broken return value\n", encoding="utf-8")
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "repair", "report": str(rep), "closed_at": "2026-12-26T16:01:00Z"}]
        self._save()
        p1, o1 = self._run()
        self.assertEqual(p1.returncode, 1, p1.stdout)
        self.assertEqual((o1["end"], o1["at_step"], o1["code"]), ("stopped", "review", "repair"))
        self.assertIn("src/app.py:42", o1["why"])
        self.assertEqual(o1["review"]["file"], str(rep))
        self.assertEqual(len(self._calls("ap")), 0)
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 1, p2.stdout)
        self.assertEqual(o2["code"], "repair")
        self.assertEqual(len(self._calls("lead-review")), 0)
        self.assertEqual(len(self._calls("ap")), 0)

    # spec: specs/ap/road.md#R8
    def test_06_merge_refused_cached_again_and_retry(self):
        self.cfg["merge_req_refusal"] = {"code": "check_not_passed", "field": "head", "detail": "pending", "rc": 10}
        self._save()
        p1, o1 = self._run()
        self.assertEqual(p1.returncode, 1, p1.stdout)
        self.assertEqual((o1["end"], o1["at_step"], o1["code"]), ("stopped", "merge", "check_not_passed"))
        self.assertIn("--retry", o1["next"])
        before = len(self._calls())
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 1, p2.stdout)
        self.assertTrue(o2.get("again"))
        self.assertEqual(o2["code"], "check_not_passed")
        self.assertIn("--retry", o2["next"])
        after_calls = self._calls()[before:]
        self.assertEqual(len([c for c in after_calls if c["cmd"] in ("lead-review", "ap")]), 0)
        p3, o3 = self._run(extra=("--retry",))
        self.assertEqual(p3.returncode, 1, p3.stdout)
        self.assertFalse(o3.get("again", False))
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 2)

    # spec: specs/ap/road.md#R4
    def test_07_merge_closed_outcomes_stop(self):
        for outcome in ("conflict", "check_failed", "needs_approval"):
            with self.subTest(outcome=outcome):
                self.log.unlink(missing_ok=True)
                self._record_path().unlink(missing_ok=True)
                self.cfg["counts"] = {}
                self.cfg["merges"] = [{"key": "m-9", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": outcome, "closed_at": "2026-12-26T16:02:00Z"}]
                self._save()
                p, out = self._run()
                self.assertEqual(p.returncode, 1, p.stdout)
                self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "merge", outcome))
                self.assertIn("--retry", out["next"])
                self.assertEqual(len(self._calls("ap")), 0)

    # spec: specs/ap/road.md#R5
    def test_08_delivery_red_stops_at_install(self):
        self.cfg["merges"] = [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}]
        self.last_json.write_text(json.dumps({"end": "failed", "code": "schema_install_failed", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"}), encoding="utf-8")
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 1, p.stdout)
        self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "install", "schema_install_failed"))

    # spec: specs/ap/road.md#R10
    def test_09_restart_after_each_step_keeps_one_request(self):
        # 1) Stop before merge (after check and accepting review)
        p, out = self._run(extra=("--stop-before", "merge"))
        self.assertEqual(p.returncode, 0, p.stdout)
        self.assertEqual(out["at_step"], "merge")
        self.assertEqual(len(self._calls("lead-review")), 0)
        self.assertEqual(len(self._calls("ap")), 0)
        # 2) Timeout during merge waiting
        self.cfg = json.loads(self.state.read_text(encoding="utf-8"))
        self.cfg["counts"] = {}
        self.cfg["merge_seq"] = [
            [],
            [],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "queued", "outcome": "pending", "queued_at": "2026-12-26T16:02:00Z"}],
        ]
        self._save()
        p, out = self._run(extra=("--timeout", "30"))
        self.assertEqual(out["code"], "timeout")
        # 3) Restart from landed merge without installed_at, then installed
        self.cfg = json.loads(self.state.read_text(encoding="utf-8"))
        self.cfg["counts"] = {}
        self.cfg["merge_seq"] = [
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:06:00Z"}],
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stderr + p.stdout)
        self.assertEqual(out["end"], "installed")
        self.assertEqual(len(self._calls("lead-review")), 0)
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)

    # spec: specs/ap/road.md#R6
    def test_10_held_by_window_then_installed(self):
        self.cfg["merges"] = [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}]
        self.last_json.write_text(json.dumps({"end": "refused", "code": "held_by_window", "detail": {"suppression": "sup-1", "until_at": "2026-12-26T18:00:00Z"}, "tip": COMMIT}), encoding="utf-8")
        self._save()
        p1, o1 = self._run()
        self.assertEqual(p1.returncode, 3, p1.stdout)
        self.assertEqual((o1["end"], o1["at_step"], o1["code"]), ("stopped", "install", "held_by_window"))
        self.assertIn("2026-12-26T18:00:00Z", o1["why"] + o1["next"])
        sup_calls = [c for c in self._calls("ont") if json.loads(c["extra"]).get("object_type") == "suppression"]
        self.assertEqual(sup_calls, [])
        self.last_json.write_text(json.dumps({"end": "installed", "code": None, "tip": COMMIT}), encoding="utf-8")
        self.cfg["merges"][0]["installed_at"] = "2026-12-26T18:05:00Z"
        self._save()
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 0, p2.stdout)
        self.assertEqual(o2["end"], "installed")

    # spec: specs/ap/road.md#R7
    def test_12_head_moves_before_merge(self):
        self.cfg["pr_seq"] = [HEAD, HEAD2]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 1, p.stdout)
        self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "merge", "head_moved"))
        self.assertEqual(len(self._calls("ap")), 0)

    # spec: specs/ap/road.md#R1
    def test_13_long_texts_clamped_to_1500_valid_json(self):
        rep = self.dir / "rep.md"
        rep.write_text(f"Verdict: repair\n{HEAD}\n\n- src/big.py:1: " + ("x" * 20000) + "\n", encoding="utf-8")
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "repair", "report": str(rep), "closed_at": "2026-12-26T16:01:00Z"}]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 1)
        self.assertLessEqual(len(p.stdout.strip()), 1500)
        self.assertEqual(out["code"], "repair")
        self.assertEqual(out["end"], "stopped")

    # spec: specs/ap/road.md#R2
    def test_14_already_landed_skips_check_review_and_merge_request(self):
        self.cfg["jobs"] = [job_entry(conclusion="failure")]
        self.cfg["reviews"] = []
        self.cfg["merges"] = [{"key": "m-7", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:10:00Z"}]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stdout)
        self.assertEqual(out["end"], "installed")
        self.assertEqual(len(self._calls("lead-review")), 0)
        self.assertEqual(len(self._calls("ap")), 0)

    # spec: specs/ap/road.md#R5
    def test_15_other_repo_academy_platform_ends_landed(self):
        acad = "park-kyungchan/academy-platform"
        self.cfg["repo"] = acad
        self.cfg["runs"] = [run_entry(repo=acad)]
        self.cfg["reviews"] = [accept_review(repo=acad)]
        self.cfg["merges"] = [{"key": "m-2", "repository": acad, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:02:00Z"}]
        self._save()
        p, out = self._run(repo=acad)
        self.assertEqual(p.returncode, 0, p.stdout)
        self.assertEqual(out["end"], "landed")
        self.assertIn("by hand", out["next"].lower())

    # spec: specs/ap/road.md#R9
    def test_16_read_fails_once_continues_three_times_unread(self):
        self.cfg["runs_fail_at"] = [0]
        self.cfg["merge_seq"] = [
            [],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:10:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:10:00Z"}],
        ]
        self._save()
        p1, o1 = self._run()
        self.assertEqual(p1.returncode, 0, p1.stdout)
        self.assertEqual(o1["end"], "installed")

        self.log.unlink(missing_ok=True)
        self._record_path().unlink(missing_ok=True)
        self.cfg["counts"] = {}
        self.cfg["merges"] = []
        self.cfg["merge_seq"] = None
        self.cfg["runs_fail_at"] = [0, 1, 2]
        self._save()
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 1, p2.stdout)
        self.assertEqual((o2["end"], o2["code"]), ("stopped", "unread"))
        self.assertIn("actions/runs", o2["why"])

    # spec: specs/ap/road.md#R1
    def test_17_invalid_args_exit_2(self):
        for bad in (("--timeout", "0"), ("--gate-word", "ow-123"), ("--round", "1"), ("--stop-before", "review")):
            with self.subTest(bad=bad):
                p, out = self._run(extra=bad)
                self.assertEqual(p.returncode, 2, p.stdout + p.stderr)
                self.assertIsInstance(out, dict)
                self.assertEqual(out["code"], "invalid_args")

    # spec: specs/ap/road.md#R5
    def test_19_install_uses_search_by_head_and_matches_key(self):
        self.cfg["merge_seq"] = [
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
            [{"key": "m-other", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:06:00Z"}],
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stderr + p.stdout)
        self.assertEqual(out["end"], "installed")
        self.assertEqual(out["merge"]["key"], "m-1")
        self.assertEqual(out["installed_at"], "2026-12-26T16:06:00Z")
        self.assertTrue(all(c["argv"] == ["search"] for c in self._calls("ont")))

    # spec: specs/ap/road.md#R9
    def test_20_failed_read_near_deadline_is_unread_and_waits_60(self):
        self.cfg["pr_view_fail_at"] = [0]
        self._save()
        p1, o1 = self._run(extra=("--timeout", "30"))
        self.assertEqual(p1.returncode, 1, p1.stdout)
        self.assertEqual((o1["end"], o1["code"]), ("stopped", "unread"))
        self.assertIn("gh boom", o1["why"])

        self.log.unlink(missing_ok=True)
        self._record_path().unlink(missing_ok=True)
        self.cfg = {
            "head": HEAD,
            "repo": OWNER_REPO,
            "branch": "feat/x",
            "runs": [run_entry()],
            "jobs": [job_entry()],
            "reviews": [],
            "merges": [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
            "search_merge_fail_at": [1, 2],
        }
        self._save()
        p2, o2 = self._run(extra=("--timeout", "90"))
        self.assertEqual(p2.returncode, 1, p2.stdout)
        self.assertEqual((o2["end"], o2["at_step"], o2["code"]), ("stopped", "install", "unread"))
        self.assertEqual(o2["seconds"]["install"], 60)
        self.assertIn("ont down", o2["why"])

    # spec: specs/ap/road.md#R5
    def test_21_passing_delivery_refusals_keep_waiting(self):
        passing = [
            {"end": "refused", "code": "busy", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
            {"end": "refused", "code": "build_busy", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
            {"end": "refused", "code": "disk_low", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
            {"end": "refused", "code": "install_running", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
            {"end": "refused", "code": "attempt_running", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
            {"end": "refused", "code": "store_refused", "detail": {"store": "install_running"}, "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
            {"end": "refused", "code": "deliver_ci_pending", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
        ]
        for rec in passing:
            with self.subTest(rec=rec):
                self.log.unlink(missing_ok=True)
                self._record_path().unlink(missing_ok=True)
                self.cfg["counts"] = {}
                self.cfg["merge_seq"] = [
                    [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
                    [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
                    [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:06:00Z"}],
                ]
                self.last_json.write_text(json.dumps(rec), encoding="utf-8")
                self._save()
                p, out = self._run()
                self.assertEqual(p.returncode, 0, f"{rec}: {p.stdout} {p.stderr}")
                self.assertEqual(out["end"], "installed")

        for rec, want_code in [
            ({"end": "refused", "code": "store_refused", "detail": {"store": "other_rule"}, "tip": COMMIT, "at": "2026-12-26T16:04:00Z"}, "store_refused"),
            ({"end": "refused", "code": "deliver_ci_failed", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"}, "deliver_ci_failed"),
        ]:
            with self.subTest(stop=want_code):
                self.log.unlink(missing_ok=True)
                self._record_path().unlink(missing_ok=True)
                self.cfg["counts"] = {}
                self.cfg["merge_seq"] = [
                    [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
                    [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
                ]
                self.last_json.write_text(json.dumps(rec), encoding="utf-8")
                self._save()
                p, out = self._run()
                self.assertEqual(p.returncode, 1, p.stdout)
                self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "install", want_code))

    # spec: specs/ap/road.md#R6
    def test_22_held_by_window_reads_detail_until_at_only(self):
        self.cfg["merges"] = [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}]
        self.cfg["suppressions"] = [{"key": "sup-9", "status": "active", "until_at": "2026-12-26T23:00:00Z"}]
        self.last_json.write_text(json.dumps({"end": "refused", "code": "held_by_window", "until_at": "2026-12-26T22:00:00Z", "tip": COMMIT}), encoding="utf-8")
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 3, p.stdout)
        self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "install", "held_by_window"))
        self.assertNotIn("22:00:00Z", out["why"] + out["next"])
        self.assertNotIn("23:00:00Z", out["why"] + out["next"])
        sup_calls = [c for c in self._calls("ont") if json.loads(c["extra"]).get("object_type") == "suppression"]
        self.assertEqual(sup_calls, [])

    # spec: specs/ap/road.md#R4
    def test_24_retry_after_closed_non_landed_merge(self):
        self.cfg["merges"] = [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "base_moved", "closed_at": "2026-12-26T16:02:00Z"}]
        self._save()
        p1, o1 = self._run()
        self.assertEqual(p1.returncode, 1, p1.stdout)
        self.assertEqual((o1["end"], o1["at_step"], o1["code"]), ("stopped", "merge", "base_moved"))
        self.assertEqual(len(self._calls("ap")), 0)

        m1 = {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "base_moved", "closed_at": "2026-12-26T16:02:00Z"}
        m2q = {"key": "m-2", "repository": OWNER_REPO, "head": HEAD, "status": "queued", "outcome": "pending", "queued_at": "2026-12-26T16:03:00Z"}
        m2l = {"key": "m-2", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "queued_at": "2026-12-26T16:03:00Z", "closed_at": "2026-12-26T16:04:00Z", "installed_at": "2026-12-26T16:06:00Z"}
        self.cfg["counts"] = {}
        self.cfg["on_merge_req_add"] = False
        self.cfg["queued_merge_key"] = "m-2"
        self.cfg["merge_seq"] = [[m1], [m1], [m1], [m1, m2q], [m1, m2l], [m1, m2l]]
        self._save()
        p2, o2 = self._run(extra=("--retry",))
        self.assertEqual(p2.returncode, 0, p2.stdout + p2.stderr)
        self.assertEqual(o2["end"], "installed")
        self.assertEqual(o2["merge"]["key"], "m-2")
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)

        self.log.unlink(missing_ok=True)
        m2c = {"key": "m-2", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "conflict", "queued_at": "2026-12-26T16:03:00Z", "closed_at": "2026-12-26T16:04:00Z"}
        self.cfg["counts"] = {}
        self.cfg["merge_seq"] = [[m1], [m1], [m1, m2c]]
        self._save()
        p3, o3 = self._run(extra=("--retry",))
        self.assertEqual(p3.returncode, 1, p3.stdout)
        self.assertEqual((o3["end"], o3["at_step"], o3["code"]), ("stopped", "merge", "conflict"))
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)

    def _run_with_merge_req_timeout(self):
        harness = (
            "import importlib.machinery, importlib.util, subprocess\n"
            f"loader = importlib.machinery.SourceFileLoader('road_mod', {str(ROAD)!r})\n"
            "spec = importlib.util.spec_from_loader(loader.name, loader)\n"
            "mod = importlib.util.module_from_spec(spec)\n"
            "loader.exec_module(mod)\n"
            "orig_run = subprocess.run\n"
            "def patched(argv, *a, **kw):\n"
            "    if list(argv)[:3] == ['ap', 'merge', 'request']:\n"
            "        raise subprocess.TimeoutExpired(argv, kw.get('timeout', 60))\n"
            "    return orig_run(argv, *a, **kw)\n"
            "subprocess.run = patched\n"
            "mod.subprocess.run = patched\n"
            "mod.main()\n"
        )
        argv = [
            sys.executable, "-I", "-B", "-c", harness,
            "42", "--repo", OWNER_REPO, "--intent", "i-road",
            "--session", "sess-1", "--agent", "lead-1", "--dir", str(self.dir),
        ]
        p = subprocess.run(argv, cwd=self.dir, env=self._env(), text=True, capture_output=True, timeout=20)
        return p, (json.loads(p.stdout) if p.stdout.strip() else None)

    # spec: specs/ap/road.md#R3
    def test_25_weakened_gate_repair_answers_same_twice_without_lead_review(self):
        rep_w = self.dir / "rep_weak.md"
        rep_w.write_text(
            f"Verdict: repair\n{HEAD}\n\n## Weakened gate files\n- ci/gate-files.json:1: gate weakened: ci/check.py\n",
            encoding="utf-8",
        )
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "repair", "report": str(rep_w), "closed_at": "2026-12-26T16:01:00Z"}]
        self._save()
        for _ in range(2):
            p, o = self._run()
            self.assertEqual(p.returncode, 3, p.stdout)
            self.assertEqual((o["end"], o["at_step"], o["code"]), ("stopped", "review", "gate_weakened"))
            self.assertFalse(o.get("again", False))
            self.assertIn(f"{OWNER_REPO}#42@{HEAD}:weakened_gate", o["why"])
            self.assertIn("bypass_merge", o["why"])
            self.assertIn("other blocking findings, repair them and push instead", o["next"].lower())
            self.assertIn("owner word", o["next"].lower())
            self.assertIn("--round 2", o["next"])
            self.assertIn("--gate-word <key>", o["next"])
            self.assertIn("rerun road", o["next"].lower())
            rec = json.loads(self._record_path().read_text(encoding="utf-8"))
            self.assertFalse(rec.get("refusal"))
        self.assertEqual(len(self._calls("lead-review")), 0)

    # spec: specs/ap/road.md#R5
    def test_26_old_or_missing_delivery_record_passed_over(self):
        cases = [
            ({"end": "failed", "code": "old_fail"}, "2026-12-26T16:00:00Z"),
            ({"end": "failed", "code": "tz_old", "at": "2026-12-26T16:59:00+01:00"}, "2026-12-26T16:00:00Z"),
            ({"end": "refused", "code": "no_closed_at", "at": "2026-12-26T17:00:00Z"}, None),
        ]
        for rec, closed_at in cases:
            with self.subTest(rec=rec, closed_at=closed_at):
                self.log.unlink(missing_ok=True)
                self._record_path().unlink(missing_ok=True)
                m = {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT}
                if closed_at:
                    m["closed_at"] = closed_at
                mi = dict(m, installed_at="2026-12-26T16:05:00Z")
                self.cfg["counts"] = {}
                self.cfg["merge_seq"] = [[m], [m], [mi]]
                self.last_json.write_text(json.dumps(rec), encoding="utf-8")
                self._save()
                p, out = self._run()
                self.assertEqual(p.returncode, 0, f"{rec}: {p.stdout} {p.stderr}")
                self.assertEqual(out["end"], "installed")

        self.log.unlink(missing_ok=True)
        self._record_path().unlink(missing_ok=True)
        m = {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:00:00Z"}
        self.cfg["counts"] = {}
        self.cfg["merge_seq"] = [[m], [m]]
        self.last_json.write_text(json.dumps({"end": "failed", "code": "same_time_fail", "at": "2026-12-26T17:00:00+01:00"}), encoding="utf-8")
        self._save()
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 1, p2.stdout)
        self.assertEqual((o2["end"], o2["at_step"], o2["code"]), ("stopped", "install", "same_time_fail"))

    # spec: specs/ap/road.md#R3
    def test_27b_running_review_waits_before_closed_repair(self):
        rep_w = self.dir / "rep_weak.md"
        rep_w.write_text(f"Verdict: repair\n{HEAD}\n\n## Weakened gate files\n- ci/check.py:1: weakened\n", encoding="utf-8")
        r_closed_rep = {"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "repair", "report": str(rep_w), "closed_at": "2026-12-26T16:01:00Z"}
        r_running = {"key": "rev-2", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "running", "started_at": "2026-12-26T16:02:00Z"}
        r_closed_acc = {"key": "rev-2", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "accept", "report": "", "closed_at": "2026-12-26T16:03:00Z"}
        self.cfg["review_seq"] = [[r_closed_rep, r_running], [r_closed_rep, r_closed_acc]]
        self.cfg["merge_seq"] = [
            [],
            [],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertEqual(out["end"], "installed")
        self.assertEqual(out["review"]["key"], "rev-2")
        self.assertEqual(len(self._calls("lead-review")), 0)

    # spec: specs/ap/road.md#R4
    # spec: specs/ap/road.md#R8
    def test_28_merge_request_timeout_reads_store_then_unanswered(self):
        m_q = {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "queued", "outcome": "pending", "queued_at": "2026-12-26T16:02:00Z"}
        m_l = {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}
        self.cfg["merge_seq"] = [[], [], [], [m_q], [m_l], [m_l]]
        self._save()
        p1, o1 = self._run_with_merge_req_timeout()
        self.assertEqual(p1.returncode, 0, p1.stdout + p1.stderr)
        self.assertEqual(o1["end"], "installed")

        self.log.unlink(missing_ok=True)
        self._record_path().unlink(missing_ok=True)
        self.cfg["counts"] = {}
        self.cfg["merge_seq"] = [[], [], [], [], []]
        self._save()
        p2, o2 = self._run_with_merge_req_timeout()
        self.assertEqual(p2.returncode, 1, p2.stdout + p2.stderr)
        self.assertEqual((o2["end"], o2["at_step"], o2["code"]), ("stopped", "merge", "request_unanswered"))
        self.assertIn("rerun road", o2["next"].lower())
        rec = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertFalse(rec.get("refusal"))
        self.assertEqual(o2["seconds"]["merge"], 120)

    # spec: specs/ap/road.md#R3
    def test_30_no_review_missing_round_1(self):
        self.cfg["reviews"] = []
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 1, p.stdout)
        self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "review", "review_missing"))
        self.assertIn(f"lead-review 42 --repo {OWNER_REPO}", out["next"])
        self.assertIn("--round 1", out["next"])
        self.assertIn("rerun road", out["next"].lower())
        self.assertEqual(len(self._calls("lead-review")), 0)
        self.assertEqual(len(self._calls("ap")), 0)
        rec = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertFalse(rec.get("refusal"))

    # spec: specs/ap/road.md#R3
    def test_31_one_abandoned_review_round_2(self):
        self.cfg["reviews"] = [
            {"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "abandoned", "report": ""},
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 1, p.stdout)
        self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "review", "review_missing"))
        self.assertIn("--round 2", out["next"])
        self.assertEqual(len(self._calls("lead-review")), 0)

    # spec: specs/ap/road.md#R3
    def test_32_two_closed_weakened_repairs_round_3(self):
        rep_w = self.dir / "rep_weak.md"
        rep_w.write_text(f"Verdict: repair\n{HEAD}\n\n## Weakened gate files\n- ci/check.py:1: weakened\n", encoding="utf-8")
        self.cfg["reviews"] = [
            {"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "repair", "report": str(rep_w), "closed_at": "2026-12-26T16:01:00Z"},
            {"key": "rev-2", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "repair", "report": str(rep_w), "closed_at": "2026-12-26T16:02:00Z"},
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 3, p.stdout)
        self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "review", "gate_weakened"))
        self.assertIn("--round 3", out["next"])
        self.assertIn("--gate-word <key>", out["next"])
        self.assertIn("other blocking findings, repair them and push instead", out["next"].lower())
        self.assertIn("rerun road", out["next"].lower())
        self.assertEqual(len(self._calls("lead-review")), 0)

    # spec: specs/ap/road.md#R3
    def test_33_running_review_waited_then_accept_installed(self):
        self.cfg["review_seq"] = [
            [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "running", "started_at": "2026-12-26T16:01:00Z"}],
            [accept_review()],
        ]
        self.cfg["merge_seq"] = [
            [],
            [],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stderr + p.stdout)
        self.assertEqual(out["end"], "installed")
        self.assertEqual(out["review"]["key"], "rev-1")
        self.assertEqual(len(self._calls("lead-review")), 0)

    # spec: specs/ap/road.md#R10
    def test_34_sigterm_during_merge_wait_then_restart_one_request(self):
        wait_marker = self.dir / "merge_waiting"
        self.cfg["merge_wait_marker"] = str(wait_marker)
        self._save()
        argv = [
            sys.executable, "-I", "-B", str(ROAD),
            "42", "--repo", OWNER_REPO, "--intent", "i-road",
            "--session", "sess-1", "--agent", "lead-1", "--dir", str(self.dir),
        ]
        proc = subprocess.Popen(
            argv, cwd=self.dir, env=self._env({"ROAD_WAIT_SCALE": "1"}),
            text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        try:
            deadline = time.monotonic() + 10.0
            while time.monotonic() < deadline and not wait_marker.exists():
                self.assertIsNone(proc.poll(), "road exited before waiting on merge")
                time.sleep(0.02)
            self.assertTrue(wait_marker.exists(), "road never reached queued merge wait")
            proc.send_signal(signal.SIGTERM)
            out_s, _ = proc.communicate(timeout=5)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.communicate(timeout=5)
        self.assertEqual(proc.returncode, 128 + signal.SIGTERM)
        out1 = json.loads(out_s)
        self.assertEqual((out1["at_step"], out1["code"]), ("merge", "interrupted"))
        self.assertTrue(self._record_path().exists())
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)

        # Restart road after the queued merge lands and installs.
        self.cfg = json.loads(self.state.read_text(encoding="utf-8"))
        self.cfg.pop("merge_wait_marker", None)
        self.cfg["counts"] = {}
        self.cfg["merges"] = [
            {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:06:00Z"},
        ]
        self._save()
        p2, out2 = self._run()
        self.assertEqual(p2.returncode, 0, p2.stderr + p2.stdout)
        self.assertEqual(out2["end"], "installed")
        self.assertEqual(len(self._calls("lead-review")), 0)
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)

    # spec: specs/ap/road.md#R1
    def test_35_nonexistent_dir_created_and_file_dir_invalid_args(self):
        nested = self.root / "new" / "sub" / "dir"
        self.cfg["reviews"] = []
        self._save()
        p1, o1 = self._run(target_dir=nested)
        self.assertEqual(p1.returncode, 1, p1.stdout + p1.stderr)
        self.assertEqual(o1["code"], "review_missing")
        self.assertTrue(nested.is_dir())
        self.assertTrue(self._record_path(base_dir=nested).is_file())

        blocker = self.root / "not_a_dir"
        blocker.write_text("file", encoding="utf-8")
        p2, o2 = self._run(target_dir=blocker)
        self.assertEqual(p2.returncode, 2, p2.stdout + p2.stderr)
        self.assertIsInstance(o2, dict)
        self.assertEqual(o2["code"], "invalid_args")

    # spec: specs/ap/road.md#R1
    def test_36_intent_optional(self):
        self.cfg["merge_seq"] = [
            [],
            [],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
        ]
        self._save()
        p, out = self._run(include_intent=False)
        self.assertEqual(p.returncode, 0, p.stderr + p.stdout)
        self.assertEqual(out["end"], "installed")
        reqs = [json.loads(c["extra"]) for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]
        self.assertEqual(len(reqs), 1)
        self.assertNotIn("intent", reqs[0])

    # spec: specs/ap/road.md#R4
    # spec: specs/ap/road.md#R8
    def test_37_merge_open_reads_store_then_stops_without_refusal(self):
        self.cfg["merge_req_refusal"] = {"code": "merge_open", "field": "pull_request", "detail": "merge open", "rc": 10}
        m_q = {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "queued", "outcome": "pending", "queued_at": "2026-12-26T16:02:00Z"}
        m_l = {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}
        self.cfg["merge_seq"] = [[], [], [], [m_q], [m_l], [m_l]]
        self._save()
        p1, o1 = self._run()
        self.assertEqual(p1.returncode, 0, p1.stdout + p1.stderr)
        self.assertEqual(o1["end"], "installed")
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)
        rec1 = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertFalse(rec1.get("refusal"))

        self.log.unlink(missing_ok=True)
        self._record_path().unlink(missing_ok=True)
        self.cfg["counts"] = {}
        self.cfg["merge_seq"] = [[], [], [], [], []]
        self._save()
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 1, p2.stdout + p2.stderr)
        self.assertEqual((o2["end"], o2["at_step"], o2["code"]), ("stopped", "merge", "merge_open"))
        self.assertEqual(o2["seconds"]["merge"], 120)
        self.assertIn("ap merge status --text", o2["next"])
        self.assertIn("rerun road", o2["next"].lower())
        rec2 = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertFalse(rec2.get("refusal"))
        merge_reads = [c for c in self._calls("ont") if json.loads(c["extra"]).get("object_type") == "merge"]
        self.assertEqual(len(merge_reads), 5)

        p3, o3 = self._run()
        self.assertEqual(p3.returncode, 1, p3.stdout + p3.stderr)
        self.assertFalse(o3.get("again", False))
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 2)


if __name__ == "__main__":
    unittest.main()
