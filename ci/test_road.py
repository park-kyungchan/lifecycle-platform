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
import json, os, sys, time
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
            if seq is not None:
                jobs = seq[min(n, len(seq) - 1)]
            else:
                jobs = S.get("jobs", [])
            print(json.dumps({"total_count": len(jobs), "jobs": jobs}))
            sys.exit(0)
    print(f"unexpected gh {argv}", file=sys.stderr)
    sys.exit(1)

if cmd == "ont":
    log_call(body)
    q = json.loads(body) if body else {}
    if argv[:1] == ["search"]:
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
                    "id": {"object_type": ot, "native_key": r["key"]},
                    "head": {"fields": {k: {"value": v} for k, v in r.items() if k != "key"}},
                })
        print(json.dumps({"result": {"objects": objs}}))
        sys.exit(0)
    if argv[:2] == ["get", "merge"]:
        key = argv[2]
        n = bump("get_merge")
        if n in S.get("get_merge_fail_at", []):
            print("ont get failed", file=sys.stderr)
            sys.exit(1)
        if S.get("get_merge_seq") is not None:
            rows = S["get_merge_seq"][min(n, len(S["get_merge_seq"]) - 1)]
        else:
            rows = S.get("merges", [])
        for r in rows:
            if r["key"] == key:
                print(json.dumps({"result": {"object": {
                    "id": {"object_type": "merge", "native_key": r["key"]},
                    "head": {"fields": {k: {"value": v} for k, v in r.items() if k != "key"}},
                }}}))
                sys.exit(0)
        sys.exit(1)
    sys.exit(1)

if cmd == "ap":
    log_call(body)
    if argv[:2] == ["merge", "request"]:
        n = bump("merge_request")
        req = json.loads(body or "{}")
        if S.get("kill_on") == "merge_request":
            os.kill(os.getppid(), signal.SIGTERM) if hasattr(os, "kill") else None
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
        print(json.dumps({"merge": mkey, "status": "queued", "position": 1, "intent": req.get("intent")}))
        sys.exit(0)
    sys.exit(1)

if cmd == "lead-review":
    log_call()
    n = bump("lead_review")
    sf = argv[argv.index("--status-file") + 1] if "--status-file" in argv else None
    sleep_s = S.get("review_sleep", 0)
    if sleep_s:
        time.sleep(sleep_s)
    if S.get("review_marker"):
        Path(S["review_marker"]).write_text("alive", encoding="utf-8")
    orig_head = S["head"]
    if S.get("review_move_head_to"):
        S["head"] = S["review_move_head_to"]
        st_path.write_text(json.dumps(S), encoding="utf-8")
    act = S.get("review_action", "accept")
    rep = S.get("review_report", "")
    if act == "accept":
        S.setdefault("reviews", []).append({
            "key": S.get("review_key", "rev-1"),
            "kind": "packet",
            "repository": S.get("repo", "park-kyungchan/lifecycle-platform"),
            "head": orig_head,
            "status": "closed",
            "verdict": "accept",
            "report": rep,
            "closed_at": "2026-12-26T16:01:00Z",
        })
        st_path.write_text(json.dumps(S), encoding="utf-8")
        if sf:
            Path(sf).write_text(json.dumps({"verdict": "accept"}), encoding="utf-8")
        sys.exit(0)
    if act == "repair":
        S.setdefault("reviews", []).append({
            "key": S.get("review_key", "rev-1"),
            "kind": "packet",
            "repository": S.get("repo", "park-kyungchan/lifecycle-platform"),
            "head": S["head"],
            "status": "closed",
            "verdict": "repair",
            "report": rep,
            "closed_at": "2026-12-26T16:01:00Z",
        })
        st_path.write_text(json.dumps(S), encoding="utf-8")
        if sf:
            Path(sf).write_text(json.dumps({"verdict": "repair"}), encoding="utf-8")
        sys.exit(1)
    if act == "fail":
        code = S.get("review_code", "no_room")
        detail = S.get("review_detail", "quota exhausted")
        if sf:
            Path(sf).write_text(json.dumps({"code": code, "detail": detail}), encoding="utf-8")
        print(f"{code}: {detail}", file=sys.stderr)
        sys.exit(2)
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
            "reviews": [],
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

    def _run(self, repo=OWNER_REPO, extra=(), env_extra=None):
        argv = [
            sys.executable, "-I", "-B", str(ROAD),
            "42",
            "--repo", repo,
            "--intent", "i-road",
            "--goal-file", str(self.goal),
            "--author-model", "gemini-helium-high",
            "--session", "sess-1",
            "--agent", "lead-1",
            "--dir", str(self.dir),
            *extra,
        ]
        env = {
            **os.environ,
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "FAKE_STATE": str(self.state),
            "FAKE_LOG": str(self.log),
            "ROAD_WAIT_SCALE": "0",
            "ROAD_LAST_JSON": str(self.last_json),
            "ROAD_LEAD_REVIEW": str(self.bin / "lead-review"),
            **(env_extra or {}),
        }
        p = subprocess.run(argv, cwd=self.dir, env=env, text=True, capture_output=True, timeout=20)
        return p, (json.loads(p.stdout) if p.stdout.strip() else None)

    def _record_path(self, repo=OWNER_REPO, pr=42, head=HEAD):
        return self.dir / f"road-{repo.split('/')[-1]}-{pr}-{head[:8]}.json"

    # spec: specs/ap/road.md#R1
    # spec: specs/ap/road.md#R2
    # spec: specs/ap/road.md#R3
    # spec: specs/ap/road.md#R6
    # spec: specs/ap/road.md#R7
    def test_01_all_green_installed_once(self):
        self.cfg["merge_seq"] = [
            [],  # already-landed check
            [],  # merge step before request
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "queued", "outcome": "pending", "queued_at": "2026-12-26T16:02:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "queued_at": "2026-12-26T16:02:00Z", "closed_at": "2026-12-26T16:03:00Z"}],
        ]
        self.cfg["get_merge_seq"] = [
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z", "installed_at": "2026-12-26T16:05:00Z"}],
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stderr + p.stdout)
        self.assertEqual(out["end"], "installed")
        self.assertEqual(out["installed_at"], "2026-12-26T16:05:00Z")
        self.assertEqual(len(self._calls("lead-review")), 1)
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)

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
        self.cfg["get_merge_seq"] = [
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
        ]
        self.cfg["merge_seq"] = [
            [],  # already-landed check
            [],  # merge step before request
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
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
    def test_04_review_repair_stops_and_never_starts_second_review(self):
        rep = self.dir / "rep.md"
        rep.write_text(f"Verdict: repair\n{HEAD}\n\n## Blocking\n- src/app.py:42: broken return value\n", encoding="utf-8")
        self.cfg["review_action"] = "repair"
        self.cfg["review_report"] = str(rep)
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
        self.assertEqual(len(self._calls("lead-review")), 1)
        self.assertEqual(len(self._calls("ap")), 0)

    # spec: specs/ap/road.md#R4
    def test_05_no_room_exit_3_single_call(self):
        self.cfg["review_action"] = "fail"
        self.cfg["review_code"] = "cross_family_unavailable"
        self.cfg["review_detail"] = "no quota remaining"
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 3, p.stdout)
        self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "review", "no_room"))
        self.assertEqual(len(self._calls("lead-review")), 1)
        rec = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertFalse(rec.get("refusal"))

    # spec: specs/ap/road.md#R10
    def test_06_merge_refused_cached_again_and_retry(self):
        self.cfg["merge_req_refusal"] = {"code": "check_not_passed", "field": "head", "detail": "pending", "rc": 10}
        self._save()
        p1, o1 = self._run()
        self.assertEqual(p1.returncode, 1, p1.stdout)
        self.assertEqual((o1["end"], o1["at_step"], o1["code"]), ("stopped", "merge", "check_not_passed"))
        before = len(self._calls())
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 1, p2.stdout)
        self.assertTrue(o2.get("again"))
        self.assertEqual(o2["code"], "check_not_passed")
        after_calls = self._calls()[before:]
        self.assertEqual(len([c for c in after_calls if c["cmd"] in ("lead-review", "ap")]), 0)
        p3, o3 = self._run(extra=("--retry",))
        self.assertEqual(p3.returncode, 1, p3.stdout)
        self.assertFalse(o3.get("again", False))
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 2)

    # spec: specs/ap/road.md#R6
    def test_07_merge_closed_outcomes_stop(self):
        for outcome in ("conflict", "check_failed", "needs_approval"):
            with self.subTest(outcome=outcome):
                self.log.unlink(missing_ok=True)
                self._record_path().unlink(missing_ok=True)
                self.cfg["counts"] = {}
                self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "accept", "report": "", "closed_at": "2026-12-26T16:01:00Z"}]
                self.cfg["merges"] = [{"key": "m-9", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": outcome, "closed_at": "2026-12-26T16:02:00Z"}]
                self._save()
                p, out = self._run()
                self.assertEqual(p.returncode, 1, p.stdout)
                self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "merge", outcome))
                self.assertEqual(len(self._calls("ap")), 0)

    # spec: specs/ap/road.md#R7
    def test_08_delivery_red_stops_at_install(self):
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "accept", "report": "", "closed_at": "2026-12-26T16:01:00Z"}]
        self.cfg["merges"] = [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}]
        self.last_json.write_text(json.dumps({"end": "failed", "code": "schema_install_failed", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"}), encoding="utf-8")
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 1, p.stdout)
        self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "install", "schema_install_failed"))

    # spec: specs/ap/road.md#R12
    def test_09_restart_after_each_step_keeps_one_review_one_request(self):
        # 1) Stop before review (after check)
        p, out = self._run(extra=("--stop-before", "review"))
        self.assertEqual(out["at_step"], "review")
        self.assertEqual(len(self._calls("lead-review")), 0)
        # 2) Stop before merge (runs review once)
        p, out = self._run(extra=("--stop-before", "merge"))
        self.assertEqual(out["at_step"], "merge")
        self.assertEqual(len(self._calls("lead-review")), 1)
        self.assertEqual(len(self._calls("ap")), 0)
        # 3) Kill during merge waiting (timeout=30 < 60s wait) -> keep review written by fake lead-review
        self.cfg = json.loads(self.state.read_text(encoding="utf-8"))
        self.cfg["counts"] = {}
        self.cfg["merge_seq"] = [
            [],  # already-landed check
            [],  # merge step before request
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "queued", "outcome": "pending", "queued_at": "2026-12-26T16:02:00Z"}],
        ]
        self._save()
        p, out = self._run(extra=("--timeout", "30"))
        self.assertEqual(out["code"], "timeout")
        # 4) Restart from landed merge without installed_at, then installed
        self.cfg = json.loads(self.state.read_text(encoding="utf-8"))
        self.cfg["merge_seq"] = None
        self.cfg["merges"] = [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}]
        self.cfg["get_merge_seq"] = [
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:06:00Z"}],
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stderr + p.stdout)
        self.assertEqual(out["end"], "installed")
        self.assertEqual(len(self._calls("lead-review")), 1)
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)

    # spec: specs/ap/road.md#R8
    def test_10_held_by_window_then_installed(self):
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "accept", "report": "", "closed_at": "2026-12-26T16:01:00Z"}]
        self.cfg["merges"] = [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}]
        self.last_json.write_text(json.dumps({"end": "refused", "code": "held_by_window", "until_at": "2026-12-26T18:00:00Z", "tip": COMMIT}), encoding="utf-8")
        self._save()
        p1, o1 = self._run()
        self.assertEqual(p1.returncode, 3, p1.stdout)
        self.assertEqual((o1["end"], o1["at_step"], o1["code"]), ("stopped", "install", "held_by_window"))
        self.assertIn("2026-12-26T18:00:00Z", o1["why"] + o1["next"])
        self.last_json.write_text(json.dumps({"end": "installed", "code": None, "tip": COMMIT}), encoding="utf-8")
        self.cfg["merges"][0]["installed_at"] = "2026-12-26T18:05:00Z"
        self._save()
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 0, p2.stdout)
        self.assertEqual(o2["end"], "installed")

    # spec: specs/ap/road.md#R5
    def test_11_guarded_change_without_word_no_key_in_output(self):
        self.cfg["review_action"] = "fail"
        self.cfg["review_code"] = "review_same_family"
        self.cfg["review_detail"] = f"opus wrote a guarded change on {OWNER_REPO}#42; pass --owner-word <key> (target {OWNER_REPO}#42:same_family_review, class bypass_merge)"
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 3, p.stdout)
        self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "review", "review_same_family"))
        self.assertIn(f"{OWNER_REPO}#42:same_family_review", out["why"] + out["next"])
        self.assertNotIn("<key>", p.stdout)
        self.assertNotIn("ow-", p.stdout)
        self.assertEqual(len(self._calls("ap")), 0)

    # spec: specs/ap/road.md#R9
    def test_12_head_moves_during_review(self):
        self.cfg["review_move_head_to"] = HEAD2
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 1, p.stdout)
        self.assertEqual((out["end"], out["at_step"], out["code"]), ("stopped", "merge", "head_moved"))
        self.assertEqual(len(self._calls("ap")), 0)

    # spec: specs/ap/road.md#R1
    def test_13_long_texts_clamped_to_1500_valid_json(self):
        rep = self.dir / "rep.md"
        rep.write_text(f"Verdict: repair\n{HEAD}\n\n- src/big.py:1: " + ("x" * 20000) + "\n", encoding="utf-8")
        self.cfg["review_action"] = "repair"
        self.cfg["review_report"] = str(rep)
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 1)
        self.assertLessEqual(len(p.stdout.strip()), 1500)
        self.assertEqual(out["code"], "repair")
        self.assertEqual(out["end"], "stopped")

    # spec: specs/ap/road.md#R2
    def test_14_already_landed_skips_check_review_and_merge_request(self):
        self.cfg["jobs"] = [job_entry(conclusion="failure")]
        self.cfg["merges"] = [{"key": "m-7", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:10:00Z"}]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stdout)
        self.assertEqual(out["end"], "installed")
        self.assertEqual(len(self._calls("lead-review")), 0)
        self.assertEqual(len(self._calls("ap")), 0)

    # spec: specs/ap/road.md#R7
    def test_15_other_repo_academy_platform_ends_landed(self):
        acad = "park-kyungchan/academy-platform"
        self.cfg["repo"] = acad
        self.cfg["runs"] = [run_entry(repo=acad)]
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": acad, "head": HEAD, "status": "closed", "verdict": "accept", "report": "", "closed_at": "2026-12-26T16:01:00Z"}]
        self.cfg["merges"] = [{"key": "m-2", "repository": acad, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:02:00Z"}]
        self._save()
        p, out = self._run(repo=acad)
        self.assertEqual(p.returncode, 0, p.stdout)
        self.assertEqual(out["end"], "landed")
        self.assertIn("by hand", out["next"].lower())

    # spec: specs/ap/road.md#R11
    def test_16_read_fails_once_continues_three_times_unread(self):
        self.cfg["runs_fail_at"] = [0]
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "accept", "report": "", "closed_at": "2026-12-26T16:01:00Z"}]
        self.cfg["merges"] = []
        self.cfg["merge_seq"] = [[], [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:10:00Z"}]]
        self.cfg["get_merge_seq"] = [[{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:10:00Z"}]]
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
        p, out = self._run(extra=("--round", "0"))
        self.assertEqual(p.returncode, 2)
        self.assertIsInstance(out, dict)
        self.assertEqual(out["code"], "invalid_args")

    # spec: specs/ap/road.md#R12
    def test_18_sigterm_writes_record_without_killing_review(self):
        marker = self.dir / "review_alive"
        self.cfg["review_sleep"] = 1.5
        self.cfg["review_marker"] = str(marker)
        self._save()
        env = {
            **os.environ,
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "FAKE_STATE": str(self.state),
            "FAKE_LOG": str(self.log),
            "ROAD_WAIT_SCALE": "0",
            "ROAD_LAST_JSON": str(self.last_json),
            "ROAD_LEAD_REVIEW": str(self.bin / "lead-review"),
        }
        proc = subprocess.Popen(
            [sys.executable, "-I", "-B", str(ROAD), "42", "--repo", OWNER_REPO, "--intent", "i-road",
             "--goal-file", str(self.goal), "--author-model", "gemini-helium-high",
             "--session", "sess-1", "--agent", "lead-1", "--dir", str(self.dir)],
            cwd=self.dir, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and not self._calls("lead-review"):
            time.sleep(0.05)
        self.assertTrue(self._calls("lead-review"), "lead-review did not start")
        proc.send_signal(signal.SIGTERM)
        out_s, _ = proc.communicate(timeout=5)
        self.assertTrue(self._record_path().exists())
        out = json.loads(out_s)
        self.assertEqual(out["code"], "interrupted")
        # Wait for detached/surviving fake lead-review to finish writing marker.
        deadline = time.monotonic() + 4
        while time.monotonic() < deadline and not marker.exists():
            time.sleep(0.05)
        self.assertTrue(marker.exists(), "running lead-review should not have been killed")


if __name__ == "__main__":
    unittest.main()
