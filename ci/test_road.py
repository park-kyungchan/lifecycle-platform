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

def write_atomic(path, text):
    p = Path(path)
    tmp = p.with_name(f".{p.name}.{os.getpid()}.tmp")
    tmp.write_text(text, encoding="utf-8")
    os.replace(tmp, p)

if cmd == "lead-review":
    done_path = S.get("review_done")
    try:
        log_call()
        n = bump("lead_review")
        if S.get("review_pid"):
            write_atomic(S["review_pid"], str(os.getpid()))
        sf = argv[argv.index("--status-file") + 1] if "--status-file" in argv else None
        rel_path = S.get("review_release")
        if rel_path:
            rel = Path(rel_path)
            end = time.monotonic() + 20.0
            while not rel.exists() and time.monotonic() < end:
                time.sleep(0.02)
        else:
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
            if S.get("review_stderr"):
                print(S["review_stderr"], file=sys.stderr, end="" if S["review_stderr"].endswith("\n") else "\n")
            if sf:
                Path(sf).write_text(json.dumps({"verdict": "repair"}), encoding="utf-8")
            sys.exit(1)
        if act == "fail":
            code = S.get("review_code", "no_room")
            detail = S.get("review_detail", "quota exhausted")
            if sf:
                Path(sf).write_text(json.dumps({"detail": detail[:300]} if code == "" else {"code": code, "detail": detail[:300]}), encoding="utf-8")
            print(detail if code == "" else f"{code}: {detail}", file=sys.stderr)
            sys.exit(2)
        sys.exit(2)
    finally:
        if done_path:
            write_atomic(done_path, "done")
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

    @staticmethod
    def _pid_alive(pid):
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return False
        except PermissionError:
            return True
        try:
            stat_txt = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
            rp = stat_txt.rfind(")")
            if rp != -1 and stat_txt[rp + 2 : rp + 3] == "Z":
                return False
        except OSError:
            return False
        return True

    def _wait_fake_done(self, done, pid_file, timeout=25.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline and not done.exists():
            time.sleep(0.02)
        if not done.exists():
            return False
        if pid_file.exists():
            try:
                pid = int(pid_file.read_text(encoding="utf-8").strip())
            except (OSError, ValueError):
                return False
            while time.monotonic() < deadline and self._pid_alive(pid):
                time.sleep(0.02)
            return not self._pid_alive(pid)
        return True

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
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "queued_at": "2026-12-26T16:02:00Z", "closed_at": "2026-12-26T16:03:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "queued_at": "2026-12-26T16:02:00Z", "closed_at": "2026-12-26T16:03:00Z", "installed_at": "2026-12-26T16:05:00Z"}],
        ]
        self._save()
        p, out = self._run()
        self.assertEqual(p.returncode, 0, p.stderr + p.stdout)
        self.assertEqual(out["end"], "installed")
        self.assertEqual(out["installed_at"], "2026-12-26T16:05:00Z")
        self.assertEqual(len(self._calls("lead-review")), 1)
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
            [],  # already-landed check
            [],  # merge step before request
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
        self.cfg["counts"] = {}
        self.cfg["merge_seq"] = [
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "closed_at": "2026-12-26T16:03:00Z"}],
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
        p, out = self._run(extra=("--round", "0"))
        self.assertEqual(p.returncode, 2)
        self.assertIsInstance(out, dict)
        self.assertEqual(out["code"], "invalid_args")

    # spec: specs/ap/road.md#R12
    def test_18_sigterm_writes_record_without_killing_review(self):
        marker = self.dir / "review_alive"
        release = self.dir / "review_release"
        done = self.dir / "review_done"
        pid_file = self.dir / "review_pid"
        self.cfg["review_release"] = str(release)
        self.cfg["review_done"] = str(done)
        self.cfg["review_pid"] = str(pid_file)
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
        finished = False
        try:
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline and not (self._calls("lead-review") and pid_file.exists()):
                time.sleep(0.05)
            self.assertTrue(self._calls("lead-review"), "lead-review did not start")
            self.assertTrue(pid_file.exists(), "lead-review did not record pid")
            proc.send_signal(signal.SIGTERM)
            out_s, _ = proc.communicate(timeout=5)
            self.assertTrue(self._record_path().exists())
            out = json.loads(out_s)
            self.assertEqual(out["code"], "interrupted")
            self.assertFalse(marker.exists(), "lead-review exited before release")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.communicate(timeout=5)
            release.write_text("go", encoding="utf-8")
            if self._calls("lead-review") or pid_file.exists():
                finished = self._wait_fake_done(done, pid_file)
        self.assertTrue(finished, "running lead-review did not finish")
        self.assertTrue(marker.exists(), "running lead-review should not have been killed")

    # spec: specs/ap/road.md#R7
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

    # spec: specs/ap/road.md#R11
    def test_20_failed_read_near_deadline_is_unread_and_waits_60(self):
        # Case 1: gh pr view fails once with timeout shorter than 60s wait -> unread, not timeout.
        self.cfg["pr_view_fail_at"] = [0]
        self._save()
        p1, o1 = self._run(extra=("--timeout", "30"))
        self.assertEqual(p1.returncode, 1, p1.stdout)
        self.assertEqual((o1["end"], o1["code"]), ("stopped", "unread"))
        self.assertIn("gh boom", o1["why"])

        # Case 2: install read fails twice with timeout=90 -> waits 60s (not 120s), then stops unread at 60s.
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

    # spec: specs/ap/road.md#R7
    def test_21_passing_delivery_refusals_keep_waiting(self):
        passing = [
            {"end": "refused", "code": "busy", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
            {"end": "refused", "code": "build_busy", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
            {"end": "refused", "code": "disk_low", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
            {"end": "refused", "code": "install_running", "tip": COMMIT, "at": "2026-12-26T16:04:00Z"},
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

        # Non-passing refusals still stop immediately.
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

    # spec: specs/ap/road.md#R8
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
    # spec: specs/ap/road.md#R10
    def test_23_review_timeout_exit_3_no_refusal(self):
        release = self.dir / "review_release"
        done = self.dir / "review_done"
        pid_file = self.dir / "review_pid"
        self.cfg["review_release"] = str(release)
        self.cfg["review_done"] = str(done)
        self.cfg["review_pid"] = str(pid_file)
        self.cfg["review_action"] = "accept"
        self._save()
        o1 = None
        finished = False
        try:
            p1, o1 = self._run(extra=("--timeout", "2"))
        finally:
            release.write_text("go", encoding="utf-8")
            if self._calls("lead-review") or pid_file.exists() or (
                isinstance(o1, dict)
                and o1.get("at_step") == "review"
                and o1.get("why", "").startswith("lead-review exceeded")
            ):
                finished = self._wait_fake_done(done, pid_file)
        self.assertTrue(finished, "first fake lead-review did not finish")
        self.assertEqual(p1.returncode, 3, p1.stdout)
        self.assertEqual((o1["end"], o1["at_step"], o1["code"]), ("stopped", "review", "timeout"))
        rec = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertFalse(rec.get("refusal"))

        # Second call without --retry does not replay refusal and tries review again.
        self.cfg = json.loads(self.state.read_text(encoding="utf-8"))
        for k in ("review_release", "review_done", "review_pid"):
            self.cfg.pop(k, None)
        self.cfg["reviews"] = []
        self.cfg["merge_seq"] = [
            [],
            [],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
            [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}],
        ]
        self._save()
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 0, p2.stdout + p2.stderr)
        self.assertFalse(o2.get("again", False))
        self.assertEqual(o2["end"], "installed")
        self.assertEqual(len(self._calls("lead-review")), 2)

    # spec: specs/ap/road.md#R6
    def test_24_retry_after_closed_non_landed_merge(self):
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "accept", "report": "", "closed_at": "2026-12-26T16:01:00Z"}]
        self.cfg["merges"] = [{"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "base_moved", "closed_at": "2026-12-26T16:02:00Z"}]
        self._save()

        # Without --retry: stops as before, no request.
        p1, o1 = self._run()
        self.assertEqual(p1.returncode, 1, p1.stdout)
        self.assertEqual((o1["end"], o1["at_step"], o1["code"]), ("stopped", "merge", "base_moved"))
        self.assertEqual(len(self._calls("ap")), 0)

        # With --retry: one new request; survives stale poll showing only m-1, lands on m-2.
        m1 = {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "base_moved", "closed_at": "2026-12-26T16:02:00Z"}
        m2q = {"key": "m-2", "repository": OWNER_REPO, "head": HEAD, "status": "queued", "outcome": "pending", "queued_at": "2026-12-26T16:03:00Z"}
        m2l = {"key": "m-2", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "queued_at": "2026-12-26T16:03:00Z", "closed_at": "2026-12-26T16:04:00Z", "installed_at": "2026-12-26T16:06:00Z"}
        self.cfg["counts"] = {}
        self.cfg["on_merge_req_add"] = False
        self.cfg["queued_merge_key"] = "m-2"
        self.cfg["merge_seq"] = [
            [m1],       # already-landed check
            [m1],       # merge step before request
            [m1],       # stale poll after request (m-2 not yet visible)
            [m1, m2q],  # m-2 queued
            [m1, m2l],  # m-2 landed
            [m1, m2l],  # install poll
        ]
        self._save()
        p2, o2 = self._run(extra=("--retry",))
        self.assertEqual(p2.returncode, 0, p2.stdout + p2.stderr)
        self.assertEqual(o2["end"], "installed")
        self.assertEqual(o2["merge"]["key"], "m-2")
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)

        # With --retry, if the new request also closes without landing, stops with new outcome (no 2nd request).
        self.log.unlink(missing_ok=True)
        m2c = {"key": "m-2", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "conflict", "queued_at": "2026-12-26T16:03:00Z", "closed_at": "2026-12-26T16:04:00Z"}
        self.cfg["counts"] = {}
        self.cfg["merge_seq"] = [
            [m1],
            [m1],
            [m1, m2c],
        ]
        self._save()
        p3, o3 = self._run(extra=("--retry",))
        self.assertEqual(p3.returncode, 1, p3.stdout)
        self.assertEqual((o3["end"], o3["at_step"], o3["code"]), ("stopped", "merge", "conflict"))
        self.assertEqual(len([c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]), 1)

    def _run_with_merge_req_timeout(self, extra=()):
        harness = (
            "import importlib.machinery, importlib.util, subprocess, sys\n"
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
            "42",
            "--repo", OWNER_REPO,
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
        }
        p = subprocess.run(argv, cwd=self.dir, env=env, text=True, capture_output=True, timeout=20)
        return p, (json.loads(p.stdout) if p.stdout.strip() else None)

    # spec: specs/ap/road.md#R3
    def test_25_weakened_gate_repair_answers_same_twice_without_lead_review(self):
        rep_w = self.dir / "rep_weak.md"
        rep_w.write_text(
            f"Verdict: repair\n{HEAD}\n\n## Weakened gate files\n- ci/gate-files.json:1: gate weakened: ci/check.py (see Gate answer below)\n",
            encoding="utf-8",
        )
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "repair", "report": str(rep_w), "closed_at": "2026-12-26T16:01:00Z"}]
        self._save()

        # Answers gate_weakened, exit 3, not recorded as refusal, twice, never calls lead-review.
        for _ in range(2):
            p, o = self._run()
            self.assertEqual(p.returncode, 3, p.stdout)
            self.assertEqual((o["end"], o["at_step"], o["code"]), ("stopped", "review", "gate_weakened"))
            self.assertFalse(o.get("again", False))
            self.assertIn(f"{OWNER_REPO}#42@{HEAD}:weakened_gate", o["why"])
            self.assertIn("bypass_merge", o["why"])
            self.assertIn(str(rep_w), o["next"])
            self.assertIn("--round 2", o["next"])
            self.assertIn("--gate-word <key>", o["next"])
            self.assertIn("by hand", o["next"])
            rec = json.loads(self._record_path().read_text(encoding="utf-8"))
            self.assertFalse(rec.get("refusal"))
        self.assertEqual(len(self._calls("lead-review")), 0)

    # spec: specs/ap/road.md#R1
    def test_25b_gate_word_option_unknown_exit_2(self):
        p, out = self._run(extra=("--gate-word", "ow-123"))
        self.assertEqual(p.returncode, 2, p.stdout + p.stderr)
        self.assertIsInstance(out, dict)
        self.assertEqual(out["code"], "invalid_args")

    # spec: specs/ap/road.md#R3
    def test_25c_weakened_gate_next_round_number(self):
        rep_w = self.dir / "rep_weak.md"
        rep_w.write_text(f"Verdict: repair\n{HEAD}\n\n## Weakened gate files\n- ci/check.py:1: weakened\n", encoding="utf-8")
        # 1) No store round, --round 3 -> --round 4
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "repair", "report": str(rep_w), "closed_at": "2026-12-26T16:01:00Z"}]
        self._save()
        p1, o1 = self._run(extra=("--round", "3"))
        self.assertEqual(p1.returncode, 3, p1.stdout)
        self.assertIn("--round 4", o1["next"])
        # 2) Store round 4, --round 2 -> store wins -> --round 5
        self._record_path().unlink(missing_ok=True)
        self.cfg["reviews"][0]["round"] = 4
        self._save()
        p2, o2 = self._run(extra=("--round", "2"))
        self.assertEqual(p2.returncode, 3, p2.stdout)
        self.assertIn("--round 5", o2["next"])
        self.assertEqual(len(self._calls("lead-review")), 0)

    # spec: specs/ap/road.md#R7
    def test_26_old_or_missing_delivery_record_passed_over(self):
        # 1) No tip, no at -> ignored.
        # 2) No tip, at before closed_at as time (15:59Z < 16:00Z) though after as text (16:59+01:00 > 16:00Z) -> ignored.
        # 3) No tip, closed_at missing -> ignored.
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

        # 4) No tip, at equals closed_at as times (17:00+01:00 == 16:00Z) -> stops!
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

    # spec: specs/ap/road.md#R4
    def test_27_duplicate_running_review_waits_without_refusal(self):
        # Real store_refused form, including >300 chars before detail.codes so status file cuts it off.
        real_detail = json.dumps({"error": {"code": "store_refused", "field": "apply", "detail": {"pad": "x" * 320, "codes": ["duplicate_running_review"]}}})
        self.cfg["review_action"] = "fail"
        self.cfg["review_code"] = "store_refused"
        self.cfg["review_detail"] = real_detail
        self.cfg["review_seq"] = [
            [],
            [{"key": "rev-9", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "running"}],
            [{"key": "rev-9", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "accept", "report": "", "closed_at": "2026-12-26T16:02:00Z"}],
        ]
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
        self.assertEqual(len(self._calls("lead-review")), 1)
        rec = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertFalse(rec.get("refusal"))

        # Other store_refused code stops as a refusal.
        self.log.unlink(missing_ok=True)
        self._record_path().unlink(missing_ok=True)
        self.cfg["counts"] = {}
        self.cfg["review_seq"] = [[]]
        self.cfg["review_detail"] = json.dumps({"error": {"code": "store_refused", "field": "apply", "detail": {"codes": ["other_rule"]}}})
        self._save()
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 1, p2.stdout)
        self.assertEqual((o2["end"], o2["at_step"], o2["code"]), ("stopped", "review", "store_refused"))
        rec2 = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertTrue(rec2.get("refusal"))

    # spec: specs/ap/road.md#R3
    def test_27b_running_review_waits_before_closed_repair(self):
        rep_w = self.dir / "rep_weak.md"
        rep_w.write_text(f"Verdict: repair\n{HEAD}\n\n## Weakened gate files\n- ci/check.py:1: weakened\n", encoding="utf-8")
        r_closed_rep = {"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "repair", "report": str(rep_w), "closed_at": "2026-12-26T16:01:00Z"}
        r_running = {"key": "rev-2", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "running", "started_at": "2026-12-26T16:02:00Z"}
        r_closed_acc = {"key": "rev-2", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "accept", "report": "", "closed_at": "2026-12-26T16:03:00Z"}
        self.cfg["review_seq"] = [
            [r_closed_rep, r_running],
            [r_closed_rep, r_closed_acc],
        ]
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

    # spec: specs/ap/road.md#R6
    # spec: specs/ap/road.md#R10
    def test_28_merge_request_timeout_reads_store_then_unanswered(self):
        self.cfg["reviews"] = [{"key": "rev-1", "kind": "packet", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "verdict": "accept", "report": "", "closed_at": "2026-12-26T16:01:00Z"}]
        # Case A: merge shows up on read 2 after timeout -> continues to installed.
        m_q = {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "queued", "outcome": "pending", "queued_at": "2026-12-26T16:02:00Z"}
        m_l = {"key": "m-1", "repository": OWNER_REPO, "head": HEAD, "status": "closed", "outcome": "landed", "merged_commit": COMMIT, "installed_at": "2026-12-26T16:05:00Z"}
        self.cfg["merge_seq"] = [
            [],    # already-landed check
            [],    # merge step before request
            [],    # post-timeout read 1
            [m_q], # post-timeout read 2 (found!)
            [m_l], # outer loop sees landed
            [m_l], # install poll
        ]
        self._save()
        p1, o1 = self._run_with_merge_req_timeout()
        self.assertEqual(p1.returncode, 0, p1.stdout + p1.stderr)
        self.assertEqual(o1["end"], "installed")

        # Case B: 3 reads show none -> stops request_unanswered, exit 1, not recorded as refusal.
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

    # spec: specs/ap/road.md#R4
    # spec: specs/ap/road.md#R5
    def test_29_known_code_wins_over_free_text_no_room(self):
        # A) WORD_CODES code with quota in detail -> WORD_CODES wins.
        self.cfg["review_action"] = "fail"
        self.cfg["review_code"] = "review_same_family"
        self.cfg["review_detail"] = "no room text inside detail"
        self._save()
        p1, o1 = self._run()
        self.assertEqual(p1.returncode, 3, p1.stdout)
        self.assertEqual(o1["code"], "review_same_family")
        rec1 = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertTrue(rec1.get("refusal"))

        # B) Unknown/other code with rate limit in detail -> that code wins.
        self.log.unlink(missing_ok=True)
        self._record_path().unlink(missing_ok=True)
        self.cfg["counts"] = {}
        self.cfg["review_code"] = "invalid_input"
        self.cfg["review_detail"] = "rate limit mentioned in message"
        self._save()
        p2, o2 = self._run()
        self.assertEqual(p2.returncode, 1, p2.stdout)
        self.assertEqual(o2["code"], "invalid_input")
        rec2 = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertTrue(rec2.get("refusal"))

        # C) No code, free text matches NO_ROOM_RE -> no_room, exit 3, not recorded as refusal.
        self.log.unlink(missing_ok=True)
        self._record_path().unlink(missing_ok=True)
        self.cfg["counts"] = {}
        self.cfg["review_code"] = ""
        self.cfg["review_detail"] = "out of quota"
        self._save()
        p3, o3 = self._run()
        self.assertEqual(p3.returncode, 3, p3.stdout)
        self.assertEqual(o3["code"], "no_room")
        rec3 = json.loads(self._record_path().read_text(encoding="utf-8"))
        self.assertFalse(rec3.get("refusal"))


if __name__ == "__main__":
    unittest.main()
