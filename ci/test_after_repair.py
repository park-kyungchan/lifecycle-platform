"""Tests of after-repair and its invocation from lead-review."""
import ast
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
REVIEW = REPO / "content/skills/lead/scripts/lead-review"
AFTER_REPAIR = REPO / "content/skills/lead/scripts/after-repair"
ADVICE = "Mend the named finding and its test, nothing else. If that needs over 150 lines, have the whole read once before the next review."

HEAD = "a" * 40
OLD = "b" * 40
BASE = "c" * 40

FAKE_CLI = r"""#!/usr/bin/env python3
import fcntl, json, os, subprocess, sys, time
cmd = os.path.basename(sys.argv[0])
argv = sys.argv[1:]
state = json.loads(open(os.environ["FAKE_STATE"], encoding="utf-8").read())
body = sys.stdin.read() if cmd in ("ap", "ont") else None
log_path = os.environ["FAKE_LOG"]
with open(log_path, "a+", encoding="utf-8") as fh:
    fcntl.flock(fh.fileno(), fcntl.LOCK_EX)
    fh.seek(0)
    prev = fh.read()
    fh.write(json.dumps({"cmd": cmd, "argv": argv, "extra": body, "ts": time.monotonic()}) + "\n")
    fh.flush()
    fcntl.flock(fh.fileno(), fcntl.LOCK_UN)

if cmd == "gh":
    if state.get("gh_rc"):
        sys.exit(state["gh_rc"])
    dflt = {
        "state": "OPEN",
        "headRefOid": state["head"],
        "mergeable": "MERGEABLE",
        "isDraft": False,
        "statusCheckRollup": [{"name": "rust", "conclusion": "SUCCESS"}],
        "title": "T",
        "body": "B",
        "additions": 1,
        "deletions": 0,
        "changedFiles": 1,
        "headRefName": "b",
    }
    print(json.dumps(dflt))
elif cmd == "ap":
    if argv[:2] == ["review", "start"]:
        print(json.dumps({"review": {"object_type": "review", "native_key": "rev-1"}}))
    elif argv[:2] == ["review", "gate"]:
        print(json.dumps({"files": []}))
    elif argv[:2] == ["review", "close"]:
        print(json.dumps({"closed": True}))
elif cmd == "ont":
    if state.get("ont_spawn_file"):
        p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
        with open(state["ont_spawn_file"], "w", encoding="utf-8") as fh:
            fh.write(str(p.pid))
        time.sleep(60)
    if state.get("ont_sleep"):
        time.sleep(state["ont_sleep"])
    if state.get("ont_rc"):
        sys.stderr.write(state.get("ont_stderr", "refused\n"))
        sys.exit(state["ont_rc"])
    if state.get("ont_raw") is not None:
        sys.stdout.write(state["ont_raw"])
        sys.exit(0)
    q = json.loads(body or "{}")
    if state.get("ont_pages"):
        cont = q.get("continuation")
        page = state["ont_pages"].get(cont or "__first__", {"objects": [], "continuation": None})
        print(json.dumps({"status": "ok", "result": {"objects": page["objects"], "continuation": page.get("continuation"), "basis": {"qualified": True}}}))
    else:
        rows = state.get("reviews", [])
        objs = [
            {
                "id": {"object_type": "review", "native_key": r["key"]},
                "head": {"fields": {k: {"value": v} for k, v in r.items()}},
            }
            for r in rows
        ]
        print(json.dumps({"status": "ok", "result": {"objects": objs, "continuation": None, "basis": {"qualified": True}}}))
elif cmd == "git":
    if "fetch" in argv:
        sys.exit(0)
    elif "archive" in argv:
        import io, tarfile
        buf = io.BytesIO(); tarfile.open(fileobj=buf, mode="w").close(); sys.stdout.buffer.write(buf.getvalue())
    elif "ls-tree" in argv:
        sys.exit(0)
    elif "rev-parse" in argv:
        print(state["head"])
    elif "merge-base" in argv and "--is-ancestor" not in argv:
        print(state["base"])
    elif "--raw" in argv:
        print(f":100644 100644 {state['base']} {state['head']} M\0x.py\0", end="")
    elif ("diff" in argv or "log" in argv) and "--numstat" in argv:
        slow_after = state.get("git_slow_after")
        if slow_after is not None:
            calls = sum(1 for ln in prev.splitlines() if '"cmd": "git"' in ln and '"--numstat"' in ln)
            if calls >= slow_after:
                time.sleep(state.get("git_sleep", 10))
        real_git = state.get("real_git")
        if real_git:
            os.execv(real_git, [real_git] + argv)
        sys.exit(128)
    elif "diff" in argv:
        print(state["diff"], end="")
    elif "show" in argv:
        print("Review policy")
    else:
        real_git = state.get("real_git")
        if real_git:
            os.execv(real_git, [real_git] + argv)
elif cmd == "ap-adhoc-run":
    out = argv[argv.index("--out") + 1]
    with open(out, "w", encoding="utf-8") as fh:
        fh.write(state["adhoc_out"])
    sys.exit(0)
"""


def iso(dt):
    return dt.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def review_obj(key, repo, pr, head, verdict, started, closed=None, status="closed", kind="packet"):
    return {
        "id": {"object_type": "review", "native_key": key},
        "head": {
            "fields": {
                "kind": {"value": kind},
                "status": {"value": status},
                "repository": {"value": repo},
                "pull_request": {"value": pr},
                "head": {"value": head},
                "verdict": {"value": verdict},
                "started_at": {"value": started},
                "closed_at": {"value": closed or started},
            }
        },
    }


def row(key, repo, pr, head, verdict, started, closed=None, status="closed", kind="packet"):
    return {
        "key": key,
        "kind": kind,
        "status": status,
        "repository": repo,
        "pull_request": pr,
        "head": head,
        "verdict": verdict,
        "started_at": started,
        "closed_at": closed or started,
    }


def make_commit_repo(root, name="gitrepo"):
    real_git = shutil.which("git")
    repo = root / name
    repo.mkdir()

    def g(*args):
        return subprocess.run(
            [real_git, "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
            check=True,
            text=True,
            capture_output=True,
        ).stdout.strip()

    g("init", "-q")
    (repo / "f.txt").write_text("base\n", encoding="utf-8")
    g("add", ".")
    g("commit", "-qm", "base")

    def add_lines(n, tag):
        (repo / f"{tag}.txt").write_text("".join(f"line {i}\n" for i in range(n)), encoding="utf-8")
        g("add", ".")
        g("commit", "-qm", tag)
        return g("rev-parse", "HEAD")

    return repo, real_git, add_lines


def pid_alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    try:
        stat_txt = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
        if ") Z " in stat_txt:
            return False
    except OSError:
        return False
    return True


class AfterRepairTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.bin = self.root / "bin"
        self.task = self.root / "task"
        self.bin.mkdir()
        (self.task / "reviews").mkdir(parents=True)
        self.log = self.root / "calls.jsonl"
        self.state = self.root / "fake.json"
        self.memo = self.root / "after-repair.json"
        self.shown_log = self.root / "after-repair-shown.jsonl"
        self.goal = self.task / "goal.md"
        self.goal.write_text("Goal.", encoding="utf-8")
        self.cfg = {
            "head": HEAD,
            "base": BASE,
            "diff": "diff --git a/x.py b/x.py\n+ok\n",
            "adhoc_out": f"Verdict: repair\n{HEAD}\n\nx.py:1: fix me\n",
            "reviews": [],
        }
        self._save()
        disp = self.bin / "_fake.py"
        disp.write_text(FAKE_CLI, encoding="utf-8")
        disp.chmod(disp.stat().st_mode | stat.S_IEXEC)
        for name in ("gh", "ap", "ont", "git", "ap-adhoc-run"):
            (self.bin / name).symlink_to(disp)

    def tearDown(self):
        self.tmp.cleanup()

    def _save(self):
        self.state.write_text(json.dumps(self.cfg), encoding="utf-8")

    def _env(self, extra=None, drop_ont=False):
        path = str(self.bin)
        if drop_ont:
            no_ont = self.root / "bin_no_ont"
            no_ont.mkdir(exist_ok=True)
            for name in ("gh", "ap", "git", "ap-adhoc-run"):
                dst = no_ont / name
                if not dst.exists():
                    dst.symlink_to(self.bin / "_fake.py")
            path = str(no_ont)
        env = {
            "PATH": f"{path}:/usr/bin:/bin",
            "HOME": os.environ.get("HOME", str(self.root)),
            "FAKE_STATE": str(self.state),
            "FAKE_LOG": str(self.log),
            "LEAD_SESSION": "sess-1",
            "ONT_ROLE": "lead",
            "AFTER_REPAIR_MEMO": str(self.memo),
            "LEAD_AFTER_REPAIR_LOG": str(self.shown_log),
            "AP_POLICY_FILE": str(self.root / "no-policy.json"),
        }
        if extra:
            env.update(extra)
        return env

    def _calls(self, cmd=None):
        if not self.log.exists():
            return []
        rows = [json.loads(ln) for ln in self.log.read_text(encoding="utf-8").splitlines() if ln.strip()]
        return [r for r in rows if cmd is None or r["cmd"] == cmd]

    def _run_review(self, extra=None, drop_ont=False, clone=None):
        args = [
            "10",
            "--intent", "i1",
            "--goal-file", str(self.goal),
            "--author-model", "gemini-helium-high",
            "--runtime", "claude",
            "--model", "opus",
            "--repo", "o/r",
            "--clone", str(clone or self.task),
            "--dir", str(self.task),
        ]
        return subprocess.run(
            [sys.executable, str(REVIEW), *args],
            cwd=self.task,
            env=self._env(extra=extra, drop_ont=drop_ont),
            text=True,
            capture_output=True,
            timeout=15,
        )

    def _quick_review_time(self):
        with tempfile.TemporaryDirectory() as qdir:
            qroot = Path(qdir)
            qstate = qroot / "fake.json"
            qlog = qroot / "calls.jsonl"
            qmemo = qroot / "after-repair.json"
            qshown = qroot / "after-repair-shown.jsonl"
            qcfg = {
                **self.cfg,
                "reviews": [],
                "ont_rc": 0,
                "ont_raw": None,
                "ont_sleep": 0,
                "ont_spawn_file": None,
                "ont_pages": None,
                "git_slow_after": None,
            }
            qstate.write_text(json.dumps(qcfg), encoding="utf-8")
            t0 = time.monotonic()
            r = self._run_review(extra={
                "FAKE_STATE": str(qstate),
                "FAKE_LOG": str(qlog),
                "AFTER_REPAIR_MEMO": str(qmemo),
                "LEAD_AFTER_REPAIR_LOG": str(qshown),
            })
            elapsed = time.monotonic() - t0
        self.assertEqual(r.returncode, 1, ("quick", r.stderr))
        self.assertIn(ADVICE, r.stdout, ("quick", r.stdout))
        return elapsed

    def _run_review_timed(self, drop_ont=False):
        before = self._quick_review_time()
        t0 = time.monotonic()
        r = self._run_review(drop_ont=drop_ont)
        elapsed = time.monotonic() - t0
        slow = before
        if elapsed > 6.5:
            slow = max(before, self._quick_review_time())
        bound = 6.5 + 2.0 * max(0.0, slow - 1.0)
        return r, elapsed, bound

    def _run_after(self, args, extra=None, drop_ont=False):
        return subprocess.run(
            [sys.executable, str(AFTER_REPAIR), *args],
            cwd=self.task,
            env=self._env(extra=extra, drop_ont=drop_ont),
            text=True,
            capture_output=True,
            timeout=15,
        )

    def test_01_repair_verdict_prints_lines_after_report_and_stores_first(self):
        h1, h2, h3, h4 = "1" * 40, "2" * 40, "3" * 40, "4" * 40
        self.cfg["reviews"] = [
            row("r1", "o/r", 1, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
            row("r2", "o/r", 1, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
            row("r3", "o/r", 2, h3, "repair", "2026-12-16T09:50:00Z", "2026-12-16T10:00:00Z"),
            row("r4", "o/r", 2, h4, "repair", "2026-12-16T11:00:00Z", "2026-12-16T11:05:00Z"),
            row("r5", "o/r", 10, HEAD, "repair", "2026-12-17T10:00:00Z", "2026-12-17T10:05:00Z"),
        ]
        self._save()
        self.memo.write_text(json.dumps({f"{h1}..{h2}": 20, f"{h3}..{h4}": 200}), encoding="utf-8")
        r = self._run_review()
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("x.py:1: fix me", r.stdout)
        tail = r.stdout.split("x.py:1: fix me", 1)[1].strip().splitlines()
        self.assertEqual(tail, [
            "after a repair (r#10, repair 1): 2 past mends since 12-14",
            "  mend of up to 50 lines: accepted at the next look 1 of 1 (100 %), median 60 min",
            "  mend of over 150: accepted at the next look 0 of 1 (0 %), median 60 min",
            ADVICE,
        ], r.stdout)
        calls = self._calls()
        close_idx = next(i for i, c in enumerate(calls) if c["cmd"] == "ap" and c["argv"][:2] == ["review", "close"])
        ont_idx = next(i for i, c in enumerate(calls) if c["cmd"] == "ont")
        self.assertLess(close_idx, ont_idx)

    def test_02_accept_verdict_prints_nothing_and_skips_ont(self):
        self.cfg["adhoc_out"] = f"Verdict: accept\n{HEAD}\n\nFine.\n"
        self._save()
        r = self._run_review()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn(ADVICE, r.stdout)
        self.assertEqual(self._calls("ont"), [])

    def test_03_ont_missing_refusal_bad_json_and_hang(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        for label, patch, drop_ont in [
            ("missing", {}, True),
            ("refusal", {"ont_rc": 3}, False),
            ("bad_json", {"ont_raw": "not json{"}, False),
            ("hang", {"ont_sleep": 15}, False),
        ]:
            self.log.unlink(missing_ok=True)
            self.cfg.update({"ont_rc": 0, "ont_raw": None, "ont_sleep": 0, **patch})
            self._save()
            r, elapsed, bound = self._run_review_timed(drop_ont=drop_ont)
            self.assertEqual(r.returncode, 1, (label, r.stderr))
            self.assertLess(elapsed, bound, (label, elapsed, bound))
            self.assertNotIn(ADVICE, r.stdout, label)
            closes = [c for c in self._calls("ap") if c["argv"][:2] == ["review", "close"]]
            self.assertTrue(closes, label)
            self.assertEqual(r.stdout.strip(), f"Verdict: repair\n{HEAD}\n\nx.py:1: fix me", label)

    def test_04_no_child_processes_left_when_bound_reached(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        tree = ast.parse(REVIEW.read_text(encoding="utf-8"), filename=str(REVIEW))
        funcs = [
            node for node in ast.walk(tree)
            if isinstance(node, ast.FunctionDef) and node.name == "show_after_repair"
        ]
        self.assertEqual(len(funcs), 1, "expected one show_after_repair function")
        all_calls = [node for node in ast.walk(funcs[0]) if isinstance(node, ast.Call)]

        def call_name(node):
            if isinstance(node.func, ast.Attribute):
                return node.func.attr
            if isinstance(node.func, ast.Name):
                return node.func.id
            return None

        sleep_calls = [node for node in all_calls if call_name(node) == "sleep"]
        self.assertEqual(sleep_calls, [], "unexpected sleep call in show_after_repair")
        timed_or_wait = [
            node for node in all_calls
            if any(kw.arg == "timeout" for kw in node.keywords)
            or call_name(node) == "communicate"
            or (call_name(node) is not None and "wait" in call_name(node).lower())
        ]
        self.assertEqual(len(timed_or_wait), 2, "expected only communicate and wait calls in show_after_repair")
        comm_calls = [
            node for node in timed_or_wait
            if isinstance(node.func, ast.Attribute) and node.func.attr == "communicate"
        ]
        wait_calls = [
            node for node in timed_or_wait
            if isinstance(node.func, ast.Attribute) and node.func.attr == "wait"
        ]
        self.assertEqual(len(comm_calls), 1, "expected one communicate call in show_after_repair")
        self.assertEqual(len(wait_calls), 1, "expected one wait call in show_after_repair")
        self.assertEqual(comm_calls[0].args, [], "unexpected positional args on communicate call")
        self.assertEqual([kw.arg for kw in comm_calls[0].keywords], ["timeout"], "expected only timeout keyword on communicate call")
        comm_to = comm_calls[0].keywords[0].value
        self.assertIsInstance(comm_to, ast.Constant)
        self.assertIs(type(comm_to.value), int)
        self.assertEqual(comm_to.value, 5)
        self.assertEqual(wait_calls[0].args, [], "unexpected positional args on wait call")
        self.assertEqual([kw.arg for kw in wait_calls[0].keywords], ["timeout"], "expected only timeout keyword on wait call")
        wait_to = wait_calls[0].keywords[0].value
        self.assertIsInstance(wait_to, ast.Constant)
        self.assertIs(type(wait_to.value), float)
        self.assertEqual(wait_to.value, 1.0)
        pid_file = self.root / "child.pid"
        self.cfg["ont_spawn_file"] = str(pid_file)
        self._save()
        r, elapsed, bound = self._run_review_timed()
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertLess(elapsed, bound, (elapsed, bound))
        closes = [c for c in self._calls("ap") if c["argv"][:2] == ["review", "close"]]
        self.assertTrue(closes)
        self.assertTrue(pid_file.is_file(), "fake ont did not spawn child")
        child_pid = int(pid_file.read_text(encoding="utf-8").strip())
        deadline = time.monotonic() + 1.0
        while pid_alive(child_pid) and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertFalse(pid_alive(child_pid), f"child process {child_pid} still running")

    def test_05_memo_missing_corrupt_and_unwritable(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        repo, real_git, add_lines = make_commit_repo(self.root)
        h1, h2 = add_lines(1, "a"), add_lines(10, "b")
        self.cfg.update({
            "real_git": real_git,
            "reviews": [
                row("r1", "o/r", 1, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
                row("r2", "o/r", 1, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
            ],
        })
        self._save()
        r1 = self._run_after(["o/r", "1"], extra={"LEAD_CLONE": str(repo)})
        self.assertEqual((r1.returncode, r1.stderr), (0, ""), r1.stderr)
        self.assertIn(ADVICE, r1.stdout)
        self.assertEqual(json.loads(self.memo.read_text(encoding="utf-8")).get(f"{h1}..{h2}"), 10)
        self.memo.write_text("{broken json", encoding="utf-8")
        r2 = self._run_after(["o/r", "1"], extra={"LEAD_CLONE": str(repo)})
        self.assertEqual((r2.returncode, r2.stderr), (0, ""), r2.stderr)
        self.assertIn(ADVICE, r2.stdout)
        self.assertEqual(json.loads(self.memo.read_text(encoding="utf-8")).get(f"{h1}..{h2}"), 10)
        unwritable = self.root / "memo_is_dir"
        unwritable.mkdir()
        r3 = self._run_after(["o/r", "1"], extra={"LEAD_CLONE": str(repo), "AFTER_REPAIR_MEMO": str(unwritable)})
        self.assertEqual((r3.returncode, r3.stderr), (0, ""), r3.stderr)
        self.assertIn(ADVICE, r3.stdout)

    def test_06_fewer_than_90_percent_prints_nothing_and_grows_memo(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        repo, real_git, add_lines = make_commit_repo(self.root)
        commits = [add_lines(5, f"c{i}") for i in range(11)]
        reviews = []
        for i in range(10):
            reviews.append(row(f"r{i}a", "o/r", 100 + i, commits[i], "repair", f"2026-12-15T09:{i:02d}:00Z", f"2026-12-15T10:{i:02d}:00Z"))
            reviews.append(row(f"r{i}b", "o/r", 100 + i, commits[i + 1], "accept", f"2026-12-15T11:{i:02d}:00Z", f"2026-12-15T11:{i:02d}:30Z"))
        self.memo.write_text(json.dumps({f"{commits[i]}..{commits[i + 1]}": 5 for i in range(5)}), encoding="utf-8")
        self.cfg.update({"real_git": real_git, "reviews": reviews, "git_slow_after": 1, "git_sleep": 10})
        self._save()
        r = self._run_after(["o/r", "100"], extra={"LEAD_CLONE": str(repo)})
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""), (r.stdout, r.stderr))
        self.assertGreater(len(json.loads(self.memo.read_text(encoding="utf-8"))), 5)

    def test_07_missing_git_head_counts_toward_90_percent(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        repo, real_git, add_lines = make_commit_repo(self.root)
        commits = [add_lines(5, f"c{i}") for i in range(12)]
        gone = "f" * 40
        self.cfg.update({
            "real_git": real_git,
            "reviews": [
                row("r1", "o/r", 1, commits[0], "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
                row("r2", "o/r", 1, commits[1], "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
                row("r3", "o/r", 2, gone, "repair", "2026-12-16T09:50:00Z", "2026-12-16T10:00:00Z"),
                row("r4", "o/r", 2, commits[1], "accept", "2026-12-16T11:00:00Z", "2026-12-16T11:05:00Z"),
            ],
        })
        self._save()
        r = self._run_after(["o/r", "1"], extra={"LEAD_CLONE": str(repo)})
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""), (r.stdout, r.stderr))

        reviews = [
            row("m1", "o/r", 99, gone, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
            row("m2", "o/r", 99, commits[1], "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
        ]
        memo = {}
        for i in range(10):
            reviews.append(row(f"p{i}a", "o/r", 10 + i, commits[i], "repair", f"2026-12-16T09:{i:02d}:00Z", f"2026-12-16T10:{i:02d}:00Z"))
            reviews.append(row(f"p{i}b", "o/r", 10 + i, commits[i + 1], "accept", f"2026-12-16T11:{i:02d}:00Z", f"2026-12-16T11:{i:02d}:30Z"))
            memo[f"{commits[i]}..{commits[i + 1]}"] = 5
        self.memo.write_text(json.dumps(memo), encoding="utf-8")
        self.cfg["reviews"] = reviews
        self._save()
        r2 = self._run_after(["o/r", "10"], extra={"LEAD_CLONE": str(repo)})
        self.assertEqual((r2.returncode, r2.stderr), (0, ""), r2.stderr)
        self.assertIn("10 past mends", r2.stdout)
        self.assertIn(ADVICE, r2.stdout)

    def test_08_zero_mends_and_empty_size_bucket(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        self.cfg["reviews"] = []
        self._save()
        r0 = self._run_after(["o/r", "10"], extra={"LEAD_CLONE": str(self.task)})
        self.assertEqual((r0.returncode, r0.stderr), (0, ""), r0.stderr)
        self.assertEqual(r0.stdout.strip().splitlines(), [
            "after a repair (r#10, repair 0): 0 past mends since 12-14",
            ADVICE,
        ])
        h1, h2, h3, h4 = "1" * 40, "2" * 40, "3" * 40, "4" * 40
        self.cfg["reviews"] = [
            row("r1", "o/r", 1, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
            row("r2", "o/r", 1, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
            row("r3", "o/r", 2, h3, "repair", "2026-12-16T09:50:00Z", "2026-12-16T10:00:00Z"),
            row("r4", "o/r", 2, h4, "repair", "2026-12-16T11:00:00Z", "2026-12-16T11:05:00Z"),
        ]
        self._save()
        self.memo.write_text(json.dumps({f"{h1}..{h2}": 15, f"{h3}..{h4}": 300}), encoding="utf-8")
        r1 = self._run_after(["o/r", "2"], extra={"LEAD_CLONE": str(self.task)})
        self.assertEqual((r1.returncode, r1.stderr), (0, ""), r1.stderr)
        lines = r1.stdout.strip().splitlines()
        self.assertEqual(len(lines), 4, r1.stdout)
        self.assertFalse(any("51 to 150" in ln for ln in lines), r1.stdout)

    def test_09_duplicate_repairs_on_same_head_count_as_one(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        h1, h2 = "1" * 40, "2" * 40
        self.cfg["reviews"] = [
            row("r1a", "o/r", 5, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
            row("r1b", "o/r", 5, h1, "repair", "2026-12-15T10:02:00Z", "2026-12-15T10:05:00Z"),
            row("r2", "o/r", 5, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
        ]
        self._save()
        self.memo.write_text(json.dumps({f"{h1}..{h2}": 10}), encoding="utf-8")
        r = self._run_after(["o/r", "5"], extra={"LEAD_CLONE": str(self.task)})
        self.assertEqual((r.returncode, r.stderr), (0, ""), r.stderr)
        self.assertIn("repair 1", r.stdout)
        self.assertIn("1 past mends", r.stdout)

    def test_10_second_repair_of_same_pr_counts_itself_and_first_pair_once(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        h1, h2 = "1" * 40, "2" * 40
        self.cfg["reviews"] = [
            row("r1", "o/r", 7, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
            row("r2", "o/r", 7, h2, "repair", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
        ]
        self._save()
        self.memo.write_text(json.dumps({f"{h1}..{h2}": 40}), encoding="utf-8")
        r = self._run_after(["o/r", "7"], extra={"LEAD_CLONE": str(self.task)})
        self.assertEqual((r.returncode, r.stderr), (0, ""), r.stderr)
        self.assertIn("repair 2", r.stdout)
        self.assertIn("1 past mends", r.stdout)

    def test_11_multiple_store_pages_are_all_read(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        h1, h2, h3, h4 = "1" * 40, "2" * 40, "3" * 40, "4" * 40
        self.cfg["ont_pages"] = {
            "__first__": {
                "objects": [
                    review_obj("r1", "o/r", 1, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
                    review_obj("r2", "o/r", 1, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
                ],
                "continuation": "c1:page2",
            },
            "c1:page2": {
                "objects": [
                    review_obj("r3", "o/r", 2, h3, "repair", "2026-12-16T09:50:00Z", "2026-12-16T10:00:00Z"),
                    review_obj("r4", "o/r", 2, h4, "accept", "2026-12-16T11:00:00Z", "2026-12-16T11:05:00Z"),
                ],
                "continuation": None,
            },
        }
        self._save()
        self.memo.write_text(json.dumps({f"{h1}..{h2}": 10, f"{h3}..{h4}": 100}), encoding="utf-8")
        r = self._run_after(["o/r", "2"], extra={"LEAD_CLONE": str(self.task)})
        self.assertEqual((r.returncode, r.stderr), (0, ""), r.stderr)
        self.assertIn("2 past mends", r.stdout)
        self.assertEqual(len(self._calls("ont")), 2)

    def test_12_invalid_args_exit_2_without_asking(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        for args in (
            ["o/r", "abc"],
            ["o/r", "0"],
            ["o/r", "-5"],
            ["o/r", "12x"],
            ["bad repo", "10"],
            ["a/b/c", "10"],
            ["../r", "10"],
            ["o/r;id", "10"],
        ):
            self.log.unlink(missing_ok=True)
            r = self._run_after(args)
            self.assertEqual(r.returncode, 2, (args, r.stdout, r.stderr))
            self.assertEqual(self._calls(), [], (args, self._calls()))

    def test_13_fill_computes_all_and_prints_nothing(self):
        self.assertTrue(AFTER_REPAIR.is_file(), "after-repair script missing")
        repo, real_git, add_lines = make_commit_repo(self.root)
        h1, h2 = add_lines(1, "a"), add_lines(25, "b")
        self.cfg.update({
            "real_git": real_git,
            "reviews": [
                row("r1", "o/r", 1, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
                row("r2", "o/r", 1, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
            ],
        })
        self._save()
        r = self._run_after(["--fill", "o/r", "1"], extra={"LEAD_CLONE": str(repo)})
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""), (r.stdout, r.stderr))
        self.assertEqual(json.loads(self.memo.read_text(encoding="utf-8")).get(f"{h1}..{h2}"), 25)

    def test_14_ont_query_has_select_and_since_date(self):
        self.cfg["reviews"] = []
        self._save()
        r = self._run_after(["o/r", "1"], extra={"LEAD_CLONE": str(self.task)})
        self.assertEqual((r.returncode, r.stderr), (0, ""), r.stderr)
        ont_calls = self._calls("ont")
        self.assertEqual(len(ont_calls), 1)
        q = json.loads(ont_calls[0]["extra"])
        self.assertEqual(q["object_type"], "review")
        self.assertEqual(q["where"], {"all": [{"ge": ["started_at", "2026-12-14T00:00:00Z"]}, {"eq": ["kind", "packet"]}]})
        self.assertEqual(q["select"], ["repository", "pull_request", "head", "verdict", "started_at", "closed_at", "status"])
        self.assertEqual(q["limit"], 1000)

    def test_15_two_repositories_both_counted_and_uncloned_left_out(self):
        repo_a, real_git, add_a = make_commit_repo(self.root, "alpha")
        repo_b, _, add_b = make_commit_repo(self.root, "beta")
        a1, a2 = add_a(1, "a1"), add_a(10, "a2")
        b1, b2 = add_b(1, "b1"), add_b(80, "b2")
        pol = self.root / "policy.json"
        pol.write_text(json.dumps({
            "repositories": {
                "o/alpha": {"clone": str(repo_a)},
                "o/beta": {"clone": str(repo_b)},
            }
        }), encoding="utf-8")
        self.cfg.update({
            "real_git": real_git,
            "reviews": [
                row("r1", "o/alpha", 1, a1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
                row("r2", "o/alpha", 1, a2, "accept", "2026-12-15T10:10:00Z", "2026-12-15T10:15:00Z"),
                row("r3", "o/beta", 2, b1, "repair", "2026-12-16T09:50:00Z", "2026-12-16T10:00:00Z"),
                row("r4", "o/beta", 2, b2, "accept", "2026-12-16T10:20:00Z", "2026-12-16T10:25:00Z"),
                row("r5", "o/noclone", 3, "d" * 40, "repair", "2026-12-17T09:50:00Z", "2026-12-17T10:00:00Z"),
                row("r6", "o/noclone", 3, "e" * 40, "accept", "2026-12-17T10:20:00Z", "2026-12-17T10:25:00Z"),
            ],
        })
        self._save()
        r = self._run_after(["o/alpha", "1"], extra={"AP_POLICY_FILE": str(pol), "LEAD_CLONE": str(repo_a)})
        self.assertEqual((r.returncode, r.stderr), (0, ""), r.stderr)
        self.assertEqual(r.stdout.splitlines(), [
            "after a repair (alpha#1, repair 1): 2 past mends since 12-14",
            "  mend of up to 50 lines: accepted at the next look 1 of 1 (100 %), median 10 min",
            "  mend of 51 to 150: accepted at the next look 1 of 1 (100 %), median 20 min",
            ADVICE,
        ])
        memo = json.loads(self.memo.read_text(encoding="utf-8"))
        self.assertEqual(memo.get(f"{a1}..{a2}"), 10)
        self.assertEqual(memo.get(f"{b1}..{b2}"), 80)
        self.assertNotIn(f"{'d' * 40}..{'e' * 40}", memo)

    def test_16_accept_after_repair_on_same_head_stays_repair(self):
        h1, h2 = "1" * 40, "2" * 40
        self.cfg["reviews"] = [
            row("r1", "o/r", 9, h1, "repair", "2026-12-15T09:00:00Z", "2026-12-15T09:10:00Z"),
            row("r2", "o/r", 9, h1, "accept", "2026-12-15T09:20:00Z", "2026-12-15T09:30:00Z"),
            row("r3", "o/r", 9, h2, "accept", "2026-12-15T09:40:00Z", "2026-12-15T09:50:00Z"),
        ]
        self._save()
        self.memo.write_text(json.dumps({f"{h1}..{h2}": 12}), encoding="utf-8")
        r = self._run_after(["o/r", "9"], extra={"LEAD_CLONE": str(self.task)})
        self.assertEqual((r.returncode, r.stderr), (0, ""), r.stderr)
        self.assertEqual(r.stdout.splitlines(), [
            "after a repair (r#9, repair 1): 1 past mends since 12-14",
            "  mend of up to 50 lines: accepted at the next look 1 of 1 (100 %), median 30 min",
            ADVICE,
        ])

    def test_17_exact_output_lines_letter_by_letter(self):
        pairs = [
            ("1", "2", 10, "accept", 4),
            ("3", "4", 50, "accept", 6),
            ("5", "6", 40, "repair", 2),
            ("7", "8", 51, "accept", 12),
            ("9", "a", 150, "repair", 18),
            ("b", "c", 151, "repair", 30),
        ]
        reviews, memo = [], {}
        for idx, (c1, c2, lines, next_v, mins) in enumerate(pairs, 1):
            h1, h2 = c1 * 40, c2 * 40
            closed = datetime(2026, 12, 15, 10, 0, tzinfo=timezone.utc) + timedelta(hours=idx)
            reviews.append(row(f"p{idx}a", "o/r", idx, h1, "repair", iso(closed - timedelta(minutes=5)), iso(closed)))
            reviews.append(row(f"p{idx}b", "o/r", idx, h2, next_v, iso(closed + timedelta(minutes=mins)), iso(closed + timedelta(minutes=mins + 1))))
            memo[f"{h1}..{h2}"] = lines
        self.cfg["reviews"] = reviews
        self._save()
        self.memo.write_text(json.dumps(memo), encoding="utf-8")
        r = self._run_after(["o/r", "1"], extra={"LEAD_CLONE": str(self.task)})
        self.assertEqual((r.returncode, r.stderr), (0, ""), r.stderr)
        expected = "\n".join([
            "after a repair (r#1, repair 1): 6 past mends since 12-14",
            "  mend of up to 50 lines: accepted at the next look 2 of 3 (66 %), median 4 min",
            "  mend of 51 to 150: accepted at the next look 1 of 2 (50 %), median 15 min",
            "  mend of over 150: accepted at the next look 0 of 1 (0 %), median 30 min",
            ADVICE,
        ]) + "\n"
        self.assertEqual(r.stdout, expected)

    def test_18_missing_head_is_never_stored(self):
        repo, real_git, add_lines = make_commit_repo(self.root)
        h1, h2 = add_lines(1, "a"), add_lines(10, "b")
        gone_new, gone_old, pre_null = "d" * 40, "e" * 40, "f" * 40
        now = datetime.now(timezone.utc)
        recent = now - timedelta(hours=2)
        old = now - timedelta(days=3)
        self.memo.write_text(json.dumps({f"{pre_null}..{h2}": None}), encoding="utf-8")
        self.cfg.update({
            "real_git": real_git,
            "reviews": [
                row("r1", "o/r", 1, h1, "repair", iso(old - timedelta(minutes=10)), iso(old - timedelta(minutes=5))),
                row("r2", "o/r", 1, h2, "accept", iso(old), iso(old + timedelta(minutes=5))),
                row("r3", "o/r", 2, gone_new, "repair", iso(recent - timedelta(minutes=10)), iso(recent - timedelta(minutes=5))),
                row("r4", "o/r", 2, h2, "accept", iso(recent), iso(recent + timedelta(minutes=5))),
                row("r5", "o/r", 3, gone_old, "repair", iso(old - timedelta(minutes=10)), iso(old - timedelta(minutes=5))),
                row("r6", "o/r", 3, h2, "accept", iso(old), iso(old + timedelta(minutes=5))),
                row("r7", "o/r", 4, pre_null, "repair", iso(old - timedelta(minutes=10)), iso(old - timedelta(minutes=5))),
                row("r8", "o/r", 4, h2, "accept", iso(old), iso(old + timedelta(minutes=5))),
            ],
        })
        self._save()
        r1 = self._run_after(["o/r", "1"], extra={"LEAD_CLONE": str(repo)})
        self.assertEqual((r1.returncode, r1.stderr), (0, ""), r1.stderr)
        memo = json.loads(self.memo.read_text(encoding="utf-8"))
        self.assertEqual(memo.get(f"{h1}..{h2}"), 10)
        self.assertNotIn(f"{gone_new}..{h2}", memo)
        self.assertNotIn(f"{gone_old}..{h2}", memo)
        self.assertNotIn(f"{pre_null}..{h2}", memo)

        self.log.unlink(missing_ok=True)
        r2 = self._run_after(["o/r", "1"], extra={"LEAD_CLONE": str(repo)})
        self.assertEqual((r2.returncode, r2.stderr), (0, ""), r2.stderr)
        git_calls = [c["argv"] for c in self._calls("git") if "--is-ancestor" in c["argv"]]
        self.assertTrue(any(gone_new in argv for argv in git_calls), git_calls)
        self.assertTrue(any(gone_old in argv for argv in git_calls), git_calls)
        self.assertTrue(any(pre_null in argv for argv in git_calls), git_calls)

    def test_19_merge_of_main_not_counted_in_mend_size(self):
        repo, real_git, add_lines = make_commit_repo(self.root)

        def g(*args):
            return subprocess.run(
                [real_git, "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
                check=True,
                text=True,
                capture_output=True,
            ).stdout.strip()

        base = g("rev-parse", "HEAD")
        g("checkout", "-qb", "feat", base)
        h1 = add_lines(1, "start")
        g("checkout", "-q", "-")
        m1 = add_lines(300, "main_bulk")
        g("checkout", "-q", "feat")
        g("merge", "--no-ff", "-qm", "merge main", m1)
        h2 = add_lines(5, "own_fix")
        self.cfg.update({
            "real_git": real_git,
            "reviews": [
                row("r1", "o/r", 1, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
                row("r2", "o/r", 1, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
            ],
        })
        self._save()
        r = self._run_after(["o/r", "1"], extra={"LEAD_CLONE": str(repo)})
        self.assertEqual((r.returncode, r.stderr), (0, ""), r.stderr)
        self.assertIn("mend of up to 50 lines: accepted at the next look 1 of 1", r.stdout)
        self.assertEqual(json.loads(self.memo.read_text(encoding="utf-8")).get(f"{h1}..{h2}"), 5)

    def test_20_non_ancestor_head_is_not_sized(self):
        repo, real_git, add_lines = make_commit_repo(self.root)

        def g(*args):
            return subprocess.run(
                [real_git, "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
                check=True,
                text=True,
                capture_output=True,
            ).stdout.strip()

        base = g("rev-parse", "HEAD")
        g("checkout", "-qb", "a", base)
        h1 = add_lines(3, "a")
        g("checkout", "-qb", "b", base)
        h2 = add_lines(7, "b")
        self.cfg.update({
            "real_git": real_git,
            "reviews": [
                row("r1", "o/r", 1, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
                row("r2", "o/r", 1, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
            ],
        })
        self._save()
        r = self._run_after(["o/r", "1"], extra={"LEAD_CLONE": str(repo)})
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""), (r.stdout, r.stderr))
        self.assertFalse(self.memo.exists() and json.loads(self.memo.read_text(encoding="utf-8")))

    def test_21_revoked_accept_is_not_counted(self):
        h1, h2, h3, h4 = "1" * 40, "2" * 40, "3" * 40, "4" * 40
        self.cfg["reviews"] = [
            row("r1", "o/r", 1, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
            row("r2", "o/r", 1, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z", status="revoked"),
            row("r3", "o/r", 2, h3, "repair", "2026-12-16T09:50:00Z", "2026-12-16T10:00:00Z"),
            row("r4", "o/r", 2, h4, "repair", "2026-12-16T11:00:00Z", "2026-12-16T11:05:00Z"),
        ]
        self._save()
        self.memo.write_text(json.dumps({f"{h1}..{h2}": 10, f"{h3}..{h4}": 20}), encoding="utf-8")
        r = self._run_after(["o/r", "2"], extra={"LEAD_CLONE": str(self.task)})
        self.assertEqual((r.returncode, r.stderr), (0, ""), r.stderr)
        self.assertEqual(r.stdout.splitlines(), [
            "after a repair (r#2, repair 2): 1 past mends since 12-14",
            "  mend of up to 50 lines: accepted at the next look 0 of 1 (0 %), median 60 min",
            ADVICE,
        ])

    def test_22_show_after_repair_logs_outcomes_and_ignores_write_failure(self):
        h1, h2 = "1" * 40, "2" * 40
        self.cfg["reviews"] = [
            row("r1", "o/r", 1, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
            row("r2", "o/r", 1, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
        ]
        self.memo.write_text(json.dumps({f"{h1}..{h2}": 20}), encoding="utf-8")
        self._save()

        def read_one(path):
            self.assertTrue(path.is_file(), f"log missing: {path}")
            lines = path.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(lines), 1, lines)
            raw = lines[0]
            self.assertRegex(raw, r'"seconds":\s*\d+\.\d\b')
            rec = json.loads(raw)
            self.assertRegex(rec["at"], r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")
            self.assertEqual(rec["repository"], "o/r")
            self.assertEqual(rec["pull_request"], 10)
            self.assertNotIn("past mends", raw)
            self.assertNotIn(ADVICE, raw)
            return rec

        # shown
        shown_stdout = shown_stderr = ""
        with self.subTest("shown"):
            r = self._run_review()
            self.assertEqual(r.returncode, 1, r.stderr)
            self.assertIn(ADVICE, r.stdout)
            shown_stdout, shown_stderr = r.stdout, r.stderr
            rec = read_one(self.shown_log)
            self.assertEqual(set(rec.keys()), {"at", "repository", "pull_request", "shown", "seconds"})
            self.assertIs(rec["shown"], True)

        # empty (unmatched head in real git repo leaves <90% sized so stdout is empty)
        self.shown_log.unlink(missing_ok=True)
        repo, real_git, add_lines = make_commit_repo(self.root)
        gone = "f" * 40
        c1 = add_lines(1, "a")
        self.cfg["real_git"] = real_git
        self.cfg["reviews"] = [
            row("e1", "o/r", 2, gone, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
            row("e2", "o/r", 2, c1, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
        ]
        self._save()
        with self.subTest("empty"):
            r = self._run_review(clone=repo)
            self.assertEqual(r.returncode, 1, r.stderr)
            self.assertNotIn(ADVICE, r.stdout)
            rec = read_one(self.shown_log)
            self.assertEqual(set(rec.keys()), {"at", "repository", "pull_request", "shown", "seconds", "why"})
            self.assertIs(rec["shown"], False)
            self.assertEqual(rec["why"], "empty")

        # timeout
        self.shown_log.unlink(missing_ok=True)
        self.cfg["ont_sleep"] = 15
        self._save()
        with self.subTest("timeout"):
            r = self._run_review()
            self.assertEqual(r.returncode, 1, r.stderr)
            self.assertNotIn(ADVICE, r.stdout)
            rec = read_one(self.shown_log)
            self.assertEqual(set(rec.keys()), {"at", "repository", "pull_request", "shown", "seconds", "why"})
            self.assertIs(rec["shown"], False)
            self.assertEqual(rec["why"], "timeout")
            self.assertGreaterEqual(rec["seconds"], 4.9)
            self.assertLess(rec["seconds"], 10.0)

        # unwritable log path (existing directory)
        self.cfg["ont_sleep"] = 0
        self.cfg["reviews"] = [
            row("r1", "o/r", 1, h1, "repair", "2026-12-15T09:50:00Z", "2026-12-15T10:00:00Z"),
            row("r2", "o/r", 1, h2, "accept", "2026-12-15T11:00:00Z", "2026-12-15T11:05:00Z"),
        ]
        self._save()
        unwritable = self.root / "log_is_dir"
        unwritable.mkdir()
        with self.subTest("unwritable"):
            r = self._run_review(extra={"LEAD_AFTER_REPAIR_LOG": str(unwritable)})
            self.assertEqual((r.returncode, r.stdout, r.stderr), (1, shown_stdout, shown_stderr), r.stderr)

        # exit
        self.shown_log.unlink(missing_ok=True)
        self.cfg["ont_rc"] = 3
        self._save()
        with self.subTest("exit"):
            r = self._run_review()
            self.assertEqual(r.returncode, 1, r.stderr)
            rec = read_one(self.shown_log)
            self.assertIs(rec["shown"], False)
            self.assertEqual(rec["why"], "exit")


if __name__ == "__main__":
    unittest.main()
