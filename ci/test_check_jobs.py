"""Tests of `./check [all|content|python] --jobs <N>` (specs/ap/check.md R42, specs/ap/ci.md R13) on scratch trees.

The scratch tree holds a copy of ./check and stand-ins of the Python steps, each of which logs its start and end and
prints two lines. Run: python3 -I -B -m unittest discover -s ci -p test_check_jobs.py
"""
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
CHECK = REPO / "check"
ENV = {k: v for k, v in os.environ.items() if k not in ("CHECK_SKIPS", "CHECK_SKIPS_KEEP", "AP_CHECK_HOST")}

RUN = '''
import os, sys, time
def run(name):
    fd = os.open(os.environ["JOBS_LOG"], os.O_WRONLY | os.O_APPEND | os.O_CREAT)
    os.write(fd, ("start " + name + "\\n").encode())
    delays = dict(x.split("=") for x in os.environ.get("JOBS_DELAY", "").split(",") if x)
    print(name + ": begin", flush=True)
    time.sleep(float(delays.get(name, "0.15")))
    print(name + ": end", flush=True)
    print("note on stderr of " + name, file=sys.stderr, flush=True)
    os.write(fd, ("end " + name + "\\n").encode())
    os.close(fd)
    return name in os.environ.get("JOBS_FAIL", "").split(",")
'''
SCRIPT = RUN + "sys.exit(1 if run(%r) else 0)\n"
UNIT = RUN + (
    "import unittest\n"
    "class T(unittest.TestCase):\n"
    "    def test_it(self):\n"
    "        self.assertFalse(run(%r))\n"
)
# The steps of ./check's list in their order, as the stand-ins name them.
# Note: Wave 15 auto-discovers tests/test_*.py in LC_ALL=C sorted order.
TEST_FILES_SORTED = sorted([
    "tests/test_ap_archive_wave12.py",
    "tests/test_ap_archive_wave14.py",
    "tests/test_ap_disk_archive_hook.py",
    "tests/test_ap_pg_dump_lock.py",
    "tests/test_ap_storage_check.py",
    "tests/test_dashboard_sanitizer.py",
    "tests/test_fk_compact_hook.py",
])
RUN_PART = REPO / "ci" / "run_part.py"
SHELL_ORDER = [
    "test-install-content.sh", "test-pc-pull.sh", "test-backup-store.sh", "test-ap-archive.sh",
    "test-git-config.sh", "test-install-etc.sh",
]
SPLIT_PARTS = [f"ci/test_ap_academy_move.py:{k}" for k in range(4)]
ORDER = ["check-content", "github/test_gh.py", "check-host", "check-policy-model-lists", "check-map", "check-spec-trace",
         "check-citations", "check-schema-use", "skips",
         "scripts/test-ap-adhoc-run.py",
         *TEST_FILES_SORTED,
         "ci/test_a.py", *SPLIT_PARTS, "ci/test_b.py"]
ACADEMY_MOVE = RUN + (
    "import unittest\n"
    "class MoveT(unittest.TestCase):\n"
    "    def test_0(self): self.assertFalse(run('ci/test_ap_academy_move.py:0'))\n"
    "    def test_1(self): self.assertFalse(run('ci/test_ap_academy_move.py:1'))\n"
    "    def test_2(self): self.assertFalse(run('ci/test_ap_academy_move.py:2'))\n"
    "    def test_3(self): self.assertFalse(run('ci/test_ap_academy_move.py:3'))\n"
)
SCRIPTS = ["check-content", "check-host", "check-policy-model-lists", "check-map", "check-spec-trace", "check-citations",
           "check-schema-use", "skips"]


class CheckJobs(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="check-jobs-test."))
        self.addCleanup(shutil.rmtree, self.root, True)
        self.tmp = self.root / "tmp"
        self.tmp.mkdir()
        self.log = self.root / "steps.log"
        repo = self.repo = self.root / "repo"
        for d in ("ci", "scripts", "tests", "github", "host/scripts"):
            (repo / d).mkdir(parents=True)
        shutil.copy2(CHECK, repo / "check")
        shutil.copy2(RUN_PART, repo / "ci" / "run_part.py")
        for name in SCRIPTS:
            (repo / "ci" / f"{name}.py").write_text(SCRIPT % name)
        for rel in ("github/test_gh.py", "tests/test_dashboard_sanitizer.py", "tests/test_fk_compact_hook.py", "tests/test_kcpalantir_feed.py",
                    "tests/test_ap_archive_wave12.py", "tests/test_ap_archive_wave14.py", "tests/test_ap_pg_dump_lock.py", "tests/test_ap_disk_archive_hook.py",
                    "tests/test_ap_storage_check.py",
                    "ci/test_a.py", "ci/test_b.py"):
            (repo / rel).write_text(UNIT % rel)
        (repo / "ci" / "test_ap_academy_move.py").write_text(ACADEMY_MOVE)
        (repo / "scripts" / "test-ap-adhoc-run.py").write_text(SCRIPT % "scripts/test-ap-adhoc-run.py")
        # The tests that have a step of their own after the build are no step of the Python list.
        (repo / "ci" / "test_question_set.py").write_text("raise SystemExit('not a Python step')\n")
        for name in ("test-install-content.sh", "test-pc-pull.sh", "test-backup-store.sh", "test-ap-archive.sh"):
            (repo / "scripts" / name).write_text(f'echo "shell {name}" >> "$JOBS_LOG"\n')
        for name in ("test-git-config.sh", "test-install-etc.sh"):
            (repo / "host" / "scripts" / name).write_text(f'echo "shell {name}" >> "$JOBS_LOG"\n')

    def run_check(self, *args, extra=None):
        env = dict(ENV, TMPDIR=str(self.tmp), JOBS_LOG=str(self.log), **(extra or {}))
        self.log.write_text("")
        done = subprocess.run(["bash", str(self.repo / "check"), *args], cwd=self.repo, capture_output=True, text=True,
                              timeout=120, env=env)
        events = [line.split(" ", 1) for line in self.log.read_text().splitlines()]
        return done.returncode, done.stdout.splitlines(), done.stderr.splitlines(), events

    def names(self, events, word):
        return [n for w, n in events if w == word]

    def nth_start(self, events, k):
        seen = -1
        for i, (word, _) in enumerate(events):
            if word == "start":
                seen += 1
                if seen == k:
                    return i
        raise IndexError(k)

    def max_running(self, events):
        running = peak = 0
        for word, _ in events:
            if word == "start":
                running += 1
                peak = max(peak, running)
            elif word == "end":
                running -= 1
        return peak

    # spec: specs/ap/check.md#R42
    def test_usage_errors_exit_2_and_name_the_option(self):
        for args in [
            ("--jobs",), ("python", "--jobs"), ("python", "--jobs", "0"), ("python", "--jobs", "17"), ("python", "--jobs", "-1"),
            ("python", "--jobs", ""), ("python", "--jobs", "4x"), ("python", "--jobs", "04"), ("python", "--jobs", "٤"),
            ("python", "--jobs", "4", "extra"), ("python", "--jobs", "4", "--jobs", "4"), ("python", "extra", "4"),
            ("--jobs", "4", "python"), ("lint", "--jobs", "2"), ("test", "--jobs", "2"), ("engine", "--jobs", "2"),
            ("test", "--shard", "run", "--jobs", "2"), ("test", "--jobs", "2", "--shard", "run"), ("all", "--jobs", "x"),
        ]:
            with self.subTest(args=args):
                code, out, err, events = self.run_check(*args)
                self.assertEqual(code, 2, (out, err))
                self.assertEqual(len(err), 1, err)
                self.assertTrue(err[0].startswith("usage: ./check"), err)
                self.assertIn("--jobs <N>", err[0])
                self.assertEqual(events, [])

    # spec: specs/ap/check.md#R42
    def test_serial_without_jobs_and_with_one_run_the_same_steps_in_order(self):
        base = None
        for args in [("content",), ("python", "--jobs", "1")]:
            with self.subTest(args=args):
                code, out, err, events = self.run_check(*args)
                self.assertEqual(code, 0, (out, err))
                expected_ok = "check: ok (content)" if args == ("content",) else "check: ok (python)"
                self.assertEqual(out[-1], expected_ok)
                self.assertEqual(self.max_running(events), 1)
                started = [n for n in self.names(events, "start") if not n.startswith("shell ")]
                self.assertEqual(started, ORDER)
                self.assertEqual(out[0], "check-content: begin")
                if base is None:
                    base = [line for line in out if line.startswith(("check-", "ci/", "github/", "tests/", "scripts/"))]
                else:
                    self.assertEqual([line for line in out if line.startswith(("check-", "ci/", "github/", "tests/", "scripts/"))], base)

    # spec: specs/ap/check.md#R42
    def test_serial_stops_at_the_first_failing_step(self):
        for args in [("content",), ("python", "--jobs", "1")]:
            with self.subTest(args=args):
                code, out, err, events = self.run_check(*args, extra={"JOBS_FAIL": "check-host"})
                self.assertEqual(code, 1, (out, err))
                self.assertNotIn("check: ok (python)", out)
                self.assertNotIn("check: ok (content)", out)
                self.assertEqual(self.names(events, "start"), ORDER[:3])
                self.assertFalse(any(line.startswith("python_step_failed@check") for line in err), err)

    # spec: specs/ap/check.md#R42
    def test_parallel_runs_the_same_steps_with_the_same_output_in_base_order(self):
        _, serial_out, _, serial_events = self.run_check("python", "--jobs", "1")
        # The first step is the slowest and the last one the quickest: the output still comes in the steps' order.
        delays = "check-content=0.6,ci/test_b.py=0.0"
        for n in (2, 4, 16):
            with self.subTest(jobs=n):
                code, out, err, events = self.run_check("python", "--jobs", str(n), extra={"JOBS_DELAY": delays})
                self.assertEqual(code, 0, (out, err))
                self.assertEqual(out[-1], "check: ok (python)")
                # Step output (standard output and standard error together) is printed to standard output, each whole.
                # Strip the unittest `-v` test-id prefix that merges onto stdout in parallel mode (`2>&1`).
                prefixes = ("check-", "ci/", "github/", "tests/", "scripts/")
                clean = [re.sub(r"^test_it \([^)]+\) \.\.\. ", "", line) for line in out]
                stdout_steps = [line for line in clean if line.startswith(prefixes)]
                self.assertEqual(stdout_steps, [line for line in serial_out if line.startswith(prefixes)])
                started = self.names(events, "start")
                self.assertEqual(sorted(started), sorted(ORDER))
                # Started in the steps' order, as far as the stand-ins' own logs show it: each logs its start after
                # ./check launched it, so the order of the log may differ a little under load, but a step launched
                # late cannot be among the first N logged: it waits for at least len(ORDER) - N earlier steps to end.
                if n < len(ORDER) // 2:
                    self.assertNotIn(ORDER[-1], started[:n])
                    for k in range(n, len(started)):
                        ended_before = sum(1 for w, _ in events[:self.nth_start(events, k)] if w == "end")
                        self.assertGreaterEqual(ended_before, k - n + 1)
                self.assertLessEqual(self.max_running(events), n)
                self.assertEqual(err, [])
        # With 2 at a time and a slow first step, two run at once.
        code, out, err, events = self.run_check("python", "--jobs", "2", extra={"JOBS_DELAY": delays})
        self.assertEqual(self.max_running(events), 2)

    # spec: specs/ap/check.md#R42
    def test_parallel_output_is_printed_whole_and_in_order(self):
        code, out, err, events = self.run_check("python", "--jobs", "4", extra={"JOBS_DELAY": "check-content=0.5"})
        self.assertEqual(code, 0, (out, err))
        # begin, end of a step, then the note it wrote on standard error, are adjacent; the steps follow each other in order.
        order = [re.search(r"(\S+): begin$", line).group(1) for line in out if line.endswith(": begin")]
        self.assertEqual(order[0], "check-content")
        for i, line in enumerate(out):
            if line.endswith(": begin"):
                name = re.search(r"(\S+): begin$", line).group(1)
                self.assertEqual(out[i + 1], f"{name}: end")
                self.assertEqual(out[i + 2], f"note on stderr of {name}")

    # spec: specs/ap/check.md#R42
    def test_parallel_failures_run_every_step_then_name_each_failed_step_and_stop(self):
        for mode in ("python", "content", "all"):
            with self.subTest(mode=mode):
                args = (mode, "--jobs", "3") if mode != "all" else ("--jobs", "3")
                code, out, err, events = self.run_check(*args, extra={"JOBS_FAIL": "check-host,ci/test_a.py,check-content"})
                self.assertEqual(code, 1, (out, err))
                self.assertEqual(len(self.names(events, "start")), len(ORDER))
                self.assertEqual(len(self.names(events, "end")), len(ORDER))
                self.assertEqual(err[-3:], [
                    "python_step_failed@check: python3 -I -B ci/check-content.py",
                    "python_step_failed@check: python3 -I -B ci/check-host.py",
                    "python_step_failed@check: python3 -I -B -m unittest discover -s ci -p test_a.py",
                ])
                self.assertFalse(any(line.startswith("check: ") for line in out), out)
                if mode == "content":
                    self.assertEqual(sorted(n for w, n in events if w == "shell"), sorted(SHELL_ORDER))
                else:
                    self.assertFalse(any(w == "shell" for w, _ in events), "no later step of the mode runs")
                # The failed-test line of unittest stays on a line of its own.
                self.assertIn("FAIL: test_it (test_a.T.test_it)", out)

    # spec: specs/ap/check.md#R46
    def test_on_the_pc_the_python_steps_take_half_of_the_processors_at_most_eight(self):
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        nproc = bin_dir / "nproc"
        cases = [
            # (AP_CHECK_HOST, processors, words, the peak of running steps)
            ("pc", 22, ("content",), 8), ("pc", 6, ("content",), 3), ("pc", 2, ("content",), 1),
            ("pc", 22, ("python",), 8), ("pc", 2, ("python",), 4), ("pc", 22, ("content", "--jobs", "2"), 2),
            ("", 22, ("content",), 1), ("local", 22, ("content",), 1),
        ]
        for host, cpus, args, peak in cases:
            with self.subTest(host=host, cpus=cpus, args=args):
                nproc.write_text(f"#!/bin/sh\necho {cpus}\n")
                nproc.chmod(0o755)
                extra = {"PATH": f"{bin_dir}:{ENV['PATH']}", "AP_CHECK_HOST": host}
                # The first steps in start order (divided parts first), as many as the bound, wait for each other on a slow host too; the rest do not wait.
                start_seq = [*SPLIT_PARTS, *(n for n in ORDER if n not in SPLIT_PARTS)]
                extra["JOBS_DELAY"] = ",".join(
                    f"{name}={3 if peak > 1 and i < peak else 0}" for i, name in enumerate(start_seq))
                code, out, err, events = self.run_check(*args, extra=extra)
                self.assertEqual(code, 0, (out, err))
                self.assertEqual(self.max_running(events), peak)
                # A step's `unittest -v` writes its test id before the line when both outputs are one.
                self.assertEqual([line.split(" ... ")[-1] for line in out if line.endswith(": begin")],
                                 [f"{n}: begin" for n in ORDER if n != "check-policy-model-lists"])  # its output is discarded

    # spec: specs/ap/check.md#R42
    def test_parallel_success_goes_on_with_the_shell_steps_and_the_skips_line(self):
        code, out, err, events = self.run_check("content", "--jobs", "4")
        self.assertEqual(code, 0, (out, err))
        self.assertEqual(out[-1], "check: ok (content)")
        self.assertEqual(sorted(n for w, n in events if w == "shell"), sorted([
            "test-install-content.sh", "test-pc-pull.sh", "test-backup-store.sh", "test-ap-archive.sh",
            "test-git-config.sh", "test-install-etc.sh"]))
        self.assertEqual(self.list_leftovers(), [])

    def list_leftovers(self):
        return list(self.tmp.iterdir())

    # spec: specs/ap/check.md#R42
    def test_declared_skips_of_parallel_steps_are_named_once_in_order_of_first_line(self):
        (self.repo / "ci" / "check-content.py").write_text(
            "import os\nwith open(os.environ['CHECK_SKIPS'], 'a') as f: f.write('one\\ntwo\\none\\n')\n")
        (self.repo / "ci" / "check-host.py").write_text(
            "import os\nwith open(os.environ['CHECK_SKIPS'], 'a') as f: f.write('three\\n')\n")
        code, out, err, _ = self.run_check("python", "--jobs", "4")
        self.assertEqual(code, 0, (out, err))
        self.assertEqual(out[-2], "check: skipped one two three")

    # spec: specs/ap/check.md#R42
    def test_the_policy_model_lists_step_runs_only_with_its_file(self):
        (self.repo / "ci" / "check-policy-model-lists.py").unlink()
        for args in [("python",), ("python", "--jobs", "4")]:
            code, out, err, events = self.run_check(*args)
            self.assertEqual(code, 0, (out, err))
            self.assertNotIn("check-policy-model-lists", self.names(events, "start"))
            self.assertEqual(len(events), 2 * (len(ORDER) - 1))

    # spec: specs/ap/check.md#R42
    def test_the_python_steps_are_one_list_in_check(self):
        text = CHECK.read_text(encoding="utf-8")
        for step in ("ci/check-content.py", "ci/check-host.py", "ci/check-map.py", "ci/check-spec-trace.py",
                     "ci/check-citations.py", "ci/check-schema-use.py", "ci/skips.py declared", "-s github -p",
                     "scripts/test-ap-adhoc-run.py"):
            self.assertEqual(len(re.findall(r"^python3 -I -B .*" + re.escape(step), text, re.M)), 1, step)
        self.assertEqual(len(re.findall(r"^python_step_list\(\)", text, re.M)), 1)
        self.assertRegex(text, r'(?m)^after_build="')
        # Wave 15 auto-discovery: no hardcoded tests/test_*.py entries; uses TESTS_EXCLUDE and dynamic loop.
        self.assertRegex(text, r'(?m)^TESTS_EXCLUDE=\(')
        self.assertEqual(len(re.findall(r"^python3 -I -B -m unittest discover -s tests -p test_", text, re.M)), 0)
        # Every tracked tests/test_*.py appears in dynamic discovery output unless listed in TESTS_EXCLUDE.
        tracked_py = sorted(p.name for p in (REPO / "tests").glob("test_*.py"))
        self.assertGreater(len(tracked_py), 0)
        m_ex = re.search(r"(?ms)^TESTS_EXCLUDE=\((.*?)\)", text)
        excluded_names = {Path(p).name for p in re.findall(r'"([^"]+)"', m_ex.group(1))} if m_ex else set()
        out = subprocess.check_output(
            ["bash", "-c", "source <(sed -n '/^TESTS_EXCLUDE=/,/^}/p' check); python_step_list"],
            cwd=REPO,
            text=True,
        )
        discovered = re.findall(r"-s tests -p (test_\S+\.py)", out)
        self.assertEqual(discovered, sorted(discovered))
        self.assertEqual(discovered, [n for n in tracked_py if n not in excluded_names])

    # Wave 15: TESTS_EXCLUDE contract (every entry exists on disk and has a documented reason).
    def test_tests_exclude_entries_exist_and_have_reasons(self):
        text = CHECK.read_text(encoding="utf-8")
        m_ex = re.search(r"(?ms)^TESTS_EXCLUDE=\((.*?)\)", text)
        m_rs = re.search(r"(?ms)^TESTS_EXCLUDE_REASONS=\((.*?)\)", text)
        self.assertIsNotNone(m_ex, "TESTS_EXCLUDE array missing from check")
        self.assertIsNotNone(m_rs, "TESTS_EXCLUDE_REASONS array missing from check")
        excludes = re.findall(r'"([^"]+)"', m_ex.group(1))
        reasons_raw = re.findall(r'"([^"]+)"', m_rs.group(1))
        reasons = {}
        for item in reasons_raw:
            path, _, why = item.partition(":")
            reasons[path] = why.strip()
        for entry in excludes:
            self.assertTrue((REPO / entry).is_file(), f"stale TESTS_EXCLUDE entry: {entry}")
            self.assertTrue(reasons.get(entry), f"missing reason for TESTS_EXCLUDE entry: {entry}")
        self.assertIn("discovered 0 tests/test_*.py", text)

    # Wave 15 / F-3: empty tests/ negative test using git ls-files minimal copy (never cp -a .).
    def test_empty_tests_dir_fails_closed(self):
        with tempfile.TemporaryDirectory(prefix="check-empty-tests.") as td:
            tmp_repo = Path(td)
            tracked = subprocess.check_output(["git", "ls-files", "-z"], cwd=REPO)
            for raw in tracked.split(b"\0"):
                if not raw:
                    continue
                rel = raw.decode("utf-8", "surrogateescape")
                if rel.startswith("tests/test_") and rel.endswith(".py"):
                    continue
                if rel.startswith(("ci/", "tests/", "scripts/", "github/")) or rel == "check":
                    src = REPO / rel
                    if not src.is_file():
                        continue
                    dst = tmp_repo / rel
                    dst.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(src, dst)
            (tmp_repo / "tests").mkdir(exist_ok=True)
            for jobs in ("1", "4"):
                with self.subTest(jobs=jobs):
                    cp = subprocess.run(
                        ["bash", str(tmp_repo / "check"), "python", "--jobs", jobs],
                        cwd=tmp_repo,
                        capture_output=True,
                        text=True,
                        timeout=30,
                        env=ENV,
                    )
                    self.assertNotEqual(cp.returncode, 0, cp.stdout + cp.stderr)
                    self.assertIn("discovered 0 tests/test_*.py", cp.stderr)
                    self.assertNotIn("Ran ", cp.stdout + cp.stderr)
                    self.assertNotIn("check: ok", cp.stdout)

    # spec: specs/ap/check.md#R42
    def test_real_academy_move_parts_are_disjoint_and_cover_every_test(self):
        probe = r"""
import importlib.util, json, sys, unittest
from pathlib import Path
from unittest import mock

spec = importlib.util.spec_from_file_location("run_part", "ci/run_part.py")
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
loader = unittest.TestLoader()
suite = loader.discover("ci", pattern="test_ap_academy_move.py")
assert not loader.errors, loader.errors
all_ids = [t.id() for t in sorted(mod.iter_tests(suite), key=lambda t: t.id())]

parts = []
for k in range(4):
    seen = []
    class FakeResult:
        def __init__(self, n): self.testsRun = n
        def wasSuccessful(self): return True
    class FakeRunner:
        def run(self, s):
            seen.extend(t.id() for t in mod.iter_tests(s))
            return FakeResult(len(seen))
    with mock.patch.object(unittest, "TextTestRunner", FakeRunner):
        rc = mod.main(["ci/run_part.py", "test_ap_academy_move.py", f"{k}/4"])
    assert rc == 0, (k, rc)
    parts.append(seen)
print(json.dumps({"all": all_ids, "parts": parts}))
"""
        cp = subprocess.run(["python3", "-I", "-B", "-c", probe], cwd=REPO, capture_output=True, text=True, timeout=30)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        data = json.loads(cp.stdout)
        all_ids = data["all"]
        parts = data["parts"]
        self.assertGreater(len(all_ids), 0)
        self.assertEqual(len(all_ids), len(set(all_ids)))
        combined = []
        for p in parts:
            self.assertGreater(len(p), 0)
            combined.extend(p)
        self.assertEqual(len(combined), len(set(combined)), "parts must be disjoint")
        self.assertEqual(set(combined), set(all_ids), "parts must cover every test")
        for k, p in enumerate(parts):
            self.assertIn(f"run_part: test_ap_academy_move.py {k}/4 ({len(p)}/{len(all_ids)} tests)", cp.stderr)

    # spec: specs/ap/check.md#R42
    def test_run_part_includes_a_class_added_later(self):
        with tempfile.TemporaryDirectory(prefix="run-part-added.") as td:
            root = Path(td)
            (root / "ci").mkdir()
            shutil.copy2(RUN_PART, root / "ci" / "run_part.py")
            sample = root / "ci" / "test_sample.py"
            sample.write_text(
                "import unittest\n"
                "class A(unittest.TestCase):\n"
                "    def test_1(self): pass\n"
                "    def test_2(self): pass\n"
                "class B(unittest.TestCase):\n"
                "    def test_3(self): pass\n"
                "    def test_4(self): pass\n"
                "class AddedLater(unittest.TestCase):\n"
                "    def test_extra(self): pass\n",
                encoding="utf-8",
            )
            found = []
            for k in range(4):
                cp = subprocess.run(
                    ["python3", "-I", "-B", "ci/run_part.py", "test_sample.py", f"{k}/4"],
                    cwd=root, capture_output=True, text=True, timeout=30,
                )
                self.assertEqual(cp.returncode, 0, cp.stderr)
                self.assertIn(f"run_part: test_sample.py {k}/4 (", cp.stderr)
                self.assertIn("/5 tests)", cp.stderr)
                if "test_extra" in cp.stdout or "AddedLater" in cp.stderr:
                    found.append(k)
            # Re-check exact membership using verbose probe on run_part.main.
            cp = subprocess.run(
                ["python3", "-I", "-B", "-c",
                 "import importlib.util, json, unittest\n"
                 "from unittest import mock\n"
                 "spec = importlib.util.spec_from_file_location('rp', 'ci/run_part.py')\n"
                 "m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)\n"
                 "hits = []\n"
                 "for k in range(4):\n"
                 "    got = []\n"
                 "    class R:\n"
                 "        def run(self, s):\n"
                 "            got.extend(t.id() for t in m.iter_tests(s))\n"
                 "            return type('X', (), {'testsRun': len(got), 'wasSuccessful': lambda _: True})()\n"
                 "    with mock.patch.object(unittest, 'TextTestRunner', R):\n"
                 "        assert m.main(['rp', 'test_sample.py', f'{k}/4']) == 0\n"
                 "    if 'test_sample.AddedLater.test_extra' in got: hits.append(k)\n"
                 "print(json.dumps(hits))\n"],
                cwd=root, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(cp.returncode, 0, cp.stderr)
            self.assertEqual(len(json.loads(cp.stdout)), 1)

    # spec: specs/ap/check.md#R42
    def test_empty_failing_parts_and_shell_failures_fail_every_mode(self):
        # Empty parts (only 2 tests for 4 parts) fail content --jobs 4 and name the empty parts.
        (self.repo / "ci" / "test_ap_academy_move.py").write_text(
            RUN + "import unittest\nclass MoveT(unittest.TestCase):\n"
            "    def test_0(self): self.assertFalse(run('ci/test_ap_academy_move.py:0'))\n"
            "    def test_1(self): self.assertFalse(run('ci/test_ap_academy_move.py:1'))\n",
            encoding="utf-8",
        )
        code, out, err, _ = self.run_check("content", "--jobs", "4")
        self.assertEqual(code, 1, (out, err))
        self.assertIn("python_step_failed@check: python3 -I -B ci/run_part.py test_ap_academy_move.py 2/4", err)
        self.assertIn("python_step_failed@check: python3 -I -B ci/run_part.py test_ap_academy_move.py 3/4", err)

        # Missing file listed in CI_SPLIT_TESTS fails closed.
        (self.repo / "ci" / "test_ap_academy_move.py").unlink()
        for args in [("content", "--jobs", "4"), ("python", "--jobs", "1")]:
            with self.subTest(missing_split=args):
                code, out, err, _ = self.run_check(*args)
                self.assertEqual(code, 1, (out, err))
                self.assertIn("split_test_missing@check: ci/test_ap_academy_move.py", err)

        # Restore 4 tests; failing part fails content --jobs 4, python, and content --jobs 1.
        (self.repo / "ci" / "test_ap_academy_move.py").write_text(ACADEMY_MOVE, encoding="utf-8")
        for args in [("content", "--jobs", "4"), ("python",), ("content", "--jobs", "1")]:
            with self.subTest(failing_part=args):
                code, out, err, _ = self.run_check(*args, extra={"JOBS_FAIL": "ci/test_ap_academy_move.py:1"})
                self.assertEqual(code, 1, (out, err))
                self.assertFalse(any(line.startswith("check: ok") for line in out), out)
                if args != ("content", "--jobs", "1"):
                    self.assertIn("python_step_failed@check: python3 -I -B ci/run_part.py test_ap_academy_move.py 1/4", err)

        # Failing shell script fails content --jobs 4 (named on stderr), content --jobs 1, all, and lint.
        (self.repo / "scripts" / "test-pc-pull.sh").write_text('echo "shell test-pc-pull.sh" >> "$JOBS_LOG"\nexit 1\n')
        fake_bin = self.root / "fake-cargo-bin"
        fake_bin.mkdir(exist_ok=True)
        fake_cargo = fake_bin / "cargo"
        fake_cargo.write_text("#!/bin/sh\nexit 0\n")
        fake_cargo.chmod(0o755)
        for args in [("content", "--jobs", "4"), ("content", "--jobs", "1"), ("all",), ("lint",)]:
            with self.subTest(failing_shell=args):
                extra = {"PATH": f"{fake_bin}:{ENV['PATH']}"} if args == ("lint",) else ({"ONT_ROLE": ""} if args == ("all",) else None)
                code, out, err, _ = self.run_check(*args, extra=extra)
                self.assertEqual(code, 1, (out, err))
                self.assertFalse(any(line.startswith("check: ok") for line in out), out)
                if args == ("content", "--jobs", "4"):
                    self.assertIn("python_step_failed@check: bash scripts/test-pc-pull.sh", err)

        # Shell script killed by a signal fails content --jobs 4 and is named on stderr.
        (self.repo / "scripts" / "test-pc-pull.sh").write_text('echo "shell test-pc-pull.sh" >> "$JOBS_LOG"\n')
        (self.repo / "scripts" / "test-backup-store.sh").write_text('echo "shell test-backup-store.sh" >> "$JOBS_LOG"\nkill -9 $$\n')
        code, out, err, _ = self.run_check("content", "--jobs", "4")
        self.assertEqual(code, 1, (out, err))
        self.assertIn("python_step_failed@check: bash scripts/test-backup-store.sh", err)

    # spec: specs/ap/check.md#R42
    def test_one_job_keeps_order_and_content_parallel_starts_long_steps_first(self):
        for args in [("content",), ("content", "--jobs", "1")]:
            with self.subTest(args=args):
                code, out, err, events = self.run_check(*args)
                self.assertEqual(code, 0, (out, err))
                py_idx = [i for i, (w, n) in enumerate(events) if w == "start" and not n.startswith("shell ")]
                sh_idx = [i for i, (w, _) in enumerate(events) if w == "shell"]
                self.assertEqual([events[i][1] for i in sh_idx], SHELL_ORDER)
                self.assertLess(max(py_idx), min(sh_idx), "all Python steps run before shell steps with 1 job")

        # In content --jobs 4, the 4 split parts and test-ap-archive.sh start before the other steps.
        (self.repo / "scripts" / "test-ap-archive.sh").write_text(
            'echo "start shell:test-ap-archive.sh" >> "$JOBS_LOG"\n'
            'sleep 0.25\n'
            'echo "end shell:test-ap-archive.sh" >> "$JOBS_LOG"\n'
        )
        delays = ",".join(f"{name}=0.25" for name in SPLIT_PARTS)
        code, out, err, events = self.run_check("content", "--jobs", "4", extra={"JOBS_DELAY": delays})
        self.assertEqual(code, 0, (out, err))
        started = self.names(events, "start")
        self.assertEqual(
            sorted(started[:5]),
            sorted([*SPLIT_PARTS, "shell:test-ap-archive.sh"]),
            started[:8],
        )


if __name__ == "__main__":
    unittest.main()
