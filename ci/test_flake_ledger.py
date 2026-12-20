"""Tests of ci/flake-ledger.py (specs/ap/ci.md R12): a temporary checks log and a fake gh on PATH.

Run: python3 -I -B -m unittest discover -s ci -p test_flake_ledger.py
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "ci" / "flake-ledger.py"
NOW = "2026-12-17T12:00:00Z"
R = "park-kyungchan/lifecycle-platform"

FAKE_GH = r"""#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

root = Path(os.environ["FAKE_GH_DIR"])
args = sys.argv[1:]
with open(root / "calls.log", "a", encoding="utf-8") as f:
    f.write(json.dumps(args) + "\n")
if args[:2] == ["run", "list"]:
    status = args[args.index("--status") + 1]
    if (root / "list-fails").exists():
        sys.exit(1)
    sys.stdout.write((root / f"list-{status}.json").read_text(encoding="utf-8"))
    sys.exit(0)
if args[:2] == ["run", "view"] and "--log-failed" in args:
    attempt = args[args.index("--attempt") + 1] if "--attempt" in args else None
    name = f"log-{args[2]}" + (f"-{attempt}" if attempt else "") + ".txt"
    if not (root / name).exists():
        sys.exit(1)
    sys.stdout.buffer.write((root / name).read_bytes())
    sys.exit(0)
sys.exit(3)
"""


def line(head, exit_code, end, tests=None, command=("./check", "test"), repository=R, absent=False, dirty=False, scope="full", reason=None, head_reported=None):
    obj = {"repository": repository, "head": head, "command": list(command), "exit": exit_code, "end": end}
    if dirty is not None:
        obj["dirty"] = dirty
    if scope is not None:
        obj["scope"] = scope
    if reason is not None:
        obj["reason"] = reason
    if head_reported is not None:
        obj["head_reported"] = head_reported
    if not absent:
        obj["failed_tests"] = tests
    return obj


class Ledger(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="flake-ledger."))
        self.addCleanup(shutil.rmtree, self.root, True)
        self.gh = self.root / "gh-state"
        self.gh.mkdir()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        (self.bin / "gh").write_text(FAKE_GH, encoding="utf-8")
        (self.bin / "gh").chmod(0o755)
        self.log = self.root / "checks.jsonl"
        self.set_runs([], [])

    def write_log(self, lines, raw=()):
        text = "".join(json.dumps(x) + "\n" for x in lines) + "".join(r + "\n" for r in raw)
        self.log.write_text(text, encoding="utf-8")

    def set_runs(self, failed, success):
        # A successful run's newest attempt ends when it was last updated; a fixture without updatedAt ended when created.
        success = [{**r, "updatedAt": r["createdAt"]} if isinstance(r, dict) and "createdAt" in r and "updatedAt" not in r
                   else r for r in success]
        (self.gh / "list-failure.json").write_text(json.dumps(failed), encoding="utf-8")
        (self.gh / "list-success.json").write_text(json.dumps(success), encoding="utf-8")

    def run_ledger(self, *words, expect=0):
        env = {"PATH": f"{self.bin}:{os.environ.get('PATH', '/usr/bin:/bin')}", "FAKE_GH_DIR": str(self.gh), "HOME": str(self.root)}
        done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *words], capture_output=True, text=True, timeout=60,
                              cwd=self.root, env=env)
        self.assertEqual(done.returncode, expect, done.stdout + done.stderr)
        return json.loads(done.stdout) if expect == 0 else done

    def rows_of(self, out):
        return {(t["test"], t["repository"]): t for t in out["tests"]}

    # spec: specs/ap/ci.md#R12
    def test_a_failure_with_a_later_pass_of_the_same_head_and_command_is_a_chance_failure(self):
        self.write_log([
            line("h1", 1, "2026-12-15T10:00:00Z", ["t_flaky", "t_broken"]),
            line("h1", 0, "2026-12-15T10:20:00Z"),
            line("h2", 1, "2026-12-16T10:00:00Z", ["t_flaky"]),
            line("h2", 0, "2026-12-16T10:30:00Z"),
            line("h3", 1, "2026-12-16T11:00:00Z", ["t_broken"]),
            line("h3", 1, "2026-12-16T11:30:00Z", ["t_broken"]),
        ])
        out = self.run_ledger(str(self.log), "--now", NOW)
        self.assertEqual(out["window"]["days"], 7)
        by = self.rows_of(out)
        flaky = by[("t_flaky", R)]
        self.assertEqual((flaky["host_failures"], flaky["ci_failures"], flaky["chance_failures"]), (2, 0, 2))
        self.assertEqual(flaky["heads"], ["h1", "h2"])
        self.assertTrue(flaky["quarantine_candidate"])
        broken = by[("t_broken", R)]
        self.assertEqual((broken["host_failures"], broken["chance_failures"], broken["heads"]), (3, 1, ["h1"]))
        self.assertFalse(broken["quarantine_candidate"])
        self.assertEqual([t["test"] for t in out["tests"]], ["t_flaky", "t_broken"])

    # spec: specs/ap/ci.md#R12
    def test_a_pass_must_be_later_and_of_the_same_repository_head_and_command(self):
        self.write_log([
            line("h1", 0, "2026-12-15T09:00:00Z"),
            line("h1", 1, "2026-12-15T10:00:00Z", ["t_a"]),
            line("h2", 1, "2026-12-15T10:00:00Z", ["t_b"], command=("./check", "test")),
            line("h2", 0, "2026-12-15T11:00:00Z", command=("./check", "python")),
            line("h3", 1, "2026-12-15T10:00:00Z", ["t_c"]),
            line("h3", 0, "2026-12-15T11:00:00Z", repository="other/repo"),
            line("h4", 1, "2026-12-15T10:00:00Z", ["t_d"]),
            line("h4", 0, "2026-12-15T11:00:00Z"),
        ])
        by = self.rows_of(self.run_ledger(str(self.log), "--now", NOW))
        self.assertEqual({k[0]: v["chance_failures"] for k, v in by.items()}, {"t_a": 0, "t_b": 0, "t_c": 0, "t_d": 1})

    # spec: specs/ap/ci.md#R12
    def test_the_window_old_lines_and_lines_without_failed_tests_are_left_out(self):
        self.write_log([
            line("h1", 1, "2026-12-01T10:00:00Z", ["t_old"]),
            line("h1", 0, "2026-12-01T10:20:00Z"),
            line("h2", 1, "2026-12-15T10:00:00Z", None),
            line("h3", 1, "2026-12-15T10:00:00Z", absent=True),
            line("h4", 1, "2026-12-15T10:00:00Z", ["t_in"]),
            line("h4", 0, "2026-12-15T10:10:00Z"),
        ], raw=["not json at all", '{"end": "2026-12-15T10:00:00Z"}'])
        out = self.run_ledger(str(self.log), "--now", NOW)
        self.assertEqual([t["test"] for t in out["tests"]], ["t_in"])
        self.assertEqual(out["window"]["host_unreadable"], 2)
        wide = self.run_ledger(str(self.log), "--now", NOW, "--days", "30")
        self.assertEqual({t["test"] for t in wide["tests"]}, {"t_in", "t_old"})
        self.assertNotIn("ci", out["window"])

    # spec: specs/ap/ci.md#R12
    def test_ci_failed_runs_count_by_head_and_a_later_successful_attempt_of_a_run(self):
        self.write_log([])
        self.set_runs(
            failed=[
                {"databaseId": 11, "headSha": "c1", "createdAt": "2026-12-15T10:00:00Z", "event": "pull_request"},
                {"databaseId": 12, "headSha": "c2", "createdAt": "2026-12-16T10:00:00Z", "event": "push"},
                {"databaseId": 13, "headSha": "c3", "createdAt": "2026-12-16T10:00:00Z", "event": "push"},
                {"databaseId": 14, "headSha": "c4", "createdAt": "2026-11-01T10:00:00Z", "event": "push"},
            ],
            success=[
                {"databaseId": 21, "headSha": "c1", "createdAt": "2026-12-15T11:00:00Z", "event": "pull_request", "attempt": 1},
                {"databaseId": 22, "headSha": "c5", "createdAt": "2026-12-16T09:00:00Z", "event": "push", "attempt": 2},
            ],
        )
        logs = {
            "log-11.txt": "rust\ttest\t2026-12-15T10:05:00.123Z test r13_flaky ... FAILED\n"
                          "rust\ttest\t2026-12-15T10:05:00Z test result: FAILED. 1 passed; 1 failed\n",
            "log-12.txt": "rust\tpython\t2026-12-16T10:05:00Z FAIL: test_shape (test_mod.Shape.test_shape)\n"
                          "rust\tpython\t2026-12-16T10:05:01Z ERROR: test_boom (test_mod.Shape.test_boom)\n",
            "log-13.txt": "rust\ttest\t2026-12-16T10:05:00Z \x1b[31mtest r13_flaky ... FAILED\x1b[0m\n",
            "log-14.txt": "test t_ancient ... FAILED\n",
            "log-22-1.txt": "rust\ttest\t2026-12-16T09:05:00Z test r13_flaky ... FAILED\n",
        }
        for name, text in logs.items():
            (self.gh / name).write_text(text, encoding="utf-8")
        out = self.run_ledger(str(self.log), "--ci", "--now", NOW)
        by = self.rows_of(out)
        flaky = by[("r13_flaky", R)]
        self.assertEqual((flaky["host_failures"], flaky["ci_failures"], flaky["chance_failures"]), (0, 3, 2))
        self.assertEqual(flaky["heads"], ["c1", "c5"])
        self.assertTrue(flaky["quarantine_candidate"])
        shape = by[("test_shape (test_mod.Shape.test_shape)", R)]
        self.assertEqual((shape["ci_failures"], shape["chance_failures"]), (1, 0))
        self.assertIn(("test_boom (test_mod.Shape.test_boom)", R), by)
        self.assertNotIn(("t_ancient", R), by)
        self.assertNotIn(("result: FAILED. 1 passed; 1 failed", R), by)
        self.assertEqual(out["window"]["ci"], {"runs_failed": 3, "runs_retried": 1, "unreadable": 0, "truncated": False})
        calls = [json.loads(x) for x in (self.gh / "calls.log").read_text(encoding="utf-8").splitlines()]
        self.assertEqual(calls[0], ["run", "list", "--repo", R, "--status", "failure",
                                    "--created", ">=2026-12-10",
                                    "--json", "databaseId,headSha,createdAt,event", "--limit", "1000"])
        self.assertTrue(all(c[0] == "run" and c[1] in ("list", "view") for c in calls), calls)

    # spec: specs/ap/ci.md#R12
    def test_host_and_ci_failures_of_one_test_add_up_in_one_row(self):
        self.write_log([line("h1", 1, "2026-12-15T10:00:00Z", ["r13_flaky"]), line("h1", 0, "2026-12-15T10:20:00Z")])
        self.set_runs([{"databaseId": 11, "headSha": "c1", "createdAt": "2026-12-15T10:00:00Z", "event": "push"}],
                      [{"databaseId": 21, "headSha": "c1", "createdAt": "2026-12-15T11:00:00Z", "event": "push", "attempt": 1}])
        (self.gh / "log-11.txt").write_text("test r13_flaky ... FAILED\n", encoding="utf-8")
        out = self.run_ledger(str(self.log), "--ci", "--now", NOW, "--repo", R)
        self.assertEqual(len(out["tests"]), 1)
        row = out["tests"][0]
        self.assertEqual((row["host_failures"], row["ci_failures"], row["chance_failures"], row["quarantine_candidate"]),
                         (1, 1, 2, True))
        self.assertEqual(sorted(row["heads"]), ["c1", "h1"])

    # spec: specs/ap/ci.md#R12
    def test_an_unreadable_run_log_is_counted_and_a_failed_listing_is_an_error(self):
        self.write_log([])
        self.set_runs([{"databaseId": 11, "headSha": "c1", "createdAt": "2026-12-15T10:00:00Z", "event": "push"}], [])
        out = self.run_ledger(str(self.log), "--ci", "--now", NOW)
        self.assertEqual(out["tests"], [])
        self.assertEqual(out["window"]["ci"], {"runs_failed": 1, "runs_retried": 0, "unreadable": 1, "truncated": False})
        (self.gh / "list-fails").write_text("", encoding="utf-8")
        done = self.run_ledger(str(self.log), "--ci", "--now", NOW, expect=1)
        self.assertEqual(done.stdout, "")
        self.assertTrue(done.stderr.startswith("gh_failed@flake-ledger:"), done.stderr)

    # spec: specs/ap/ci.md#R12
    def test_a_unittest_failure_with_a_subtest_suffix_counts_under_the_tests_name(self):
        self.write_log([])
        self.set_runs([{"databaseId": 11, "headSha": "c1", "createdAt": "2026-12-15T10:00:00Z", "event": "push"}], [])
        (self.gh / "log-11.txt").write_text(
            "py\tunit\t2026-12-15T10:05:00Z FAIL: test_x (mod.Class.test_x) (case=1)\n"
            "py\tunit\t2026-12-15T10:05:01Z FAIL: test_x (mod.Class.test_x) (case=2)\n"
            "py\tunit\t2026-12-15T10:05:02Z ERROR: test_y (mod.Class.test_y) (i=3, j='a b')\n", encoding="utf-8")
        by = self.rows_of(self.run_ledger(str(self.log), "--ci", "--now", NOW))
        self.assertEqual(sorted(k[0] for k in by), ["test_x (mod.Class.test_x)", "test_y (mod.Class.test_y)"])
        self.assertEqual(by[("test_x (mod.Class.test_x)", R)]["ci_failures"], 1)

    # spec: specs/ap/ci.md#R12
    def test_a_timeout_or_any_error_reading_one_run_counts_it_unreadable_and_goes_on(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location("flake_ledger", SCRIPT)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        runs = [{"databaseId": i, "headSha": f"c{i}", "createdAt": "2026-12-15T10:00:00Z", "event": "push"} for i in (11, 12, 13, 14)]
        done = lambda out: subprocess.CompletedProcess([], 0, out.encode("utf-8"), b"")

        def fake_run(argv, **kwargs):
            if argv[1:3] == ["run", "list"]:
                return done(json.dumps(runs if "failure" in argv else []))
            run_id = argv[3]
            if run_id == "11":
                raise subprocess.TimeoutExpired(argv, 300)
            if run_id == "12":
                raise OSError("no gh")
            if run_id == "13":
                raise UnicodeDecodeError("utf-8", b"\xff", 0, 1, "bad")
            return done("test t_ok ... FAILED\n")

        ledger = mod.Ledger()
        start, end = mod.parse_time("2026-12-10T00:00:00Z"), mod.parse_time(NOW)
        original = mod.subprocess.run
        mod.subprocess.run = fake_run
        try:
            counts = mod.read_ci(R, start, end, ledger)
        finally:
            mod.subprocess.run = original
        self.assertEqual(counts, {"runs_failed": 4, "runs_retried": 0, "unreadable": 3, "truncated": False})
        self.assertEqual([t["test"] for t in ledger.tests()], ["t_ok"])

    # spec: specs/ap/ci.md#R12
    def test_a_listing_that_hits_the_cap_is_marked_truncated_and_the_window_filter_is_asked_for(self):
        self.write_log([])
        old = {"databaseId": 1, "headSha": "c0", "createdAt": "2026-11-01T10:00:00Z", "event": "push"}
        self.set_runs([old] * 1000, [])
        out = self.run_ledger(str(self.log), "--ci", "--now", NOW)
        self.assertEqual(out["window"]["ci"], {"runs_failed": 0, "runs_retried": 0, "unreadable": 0, "truncated": True})
        self.set_runs([old] * 999, [])
        out = self.run_ledger(str(self.log), "--ci", "--now", NOW)
        self.assertFalse(out["window"]["ci"]["truncated"])
        self.set_runs([], [{**old, "attempt": 1}] * 1000)
        self.assertTrue(self.run_ledger(str(self.log), "--ci", "--now", NOW)["window"]["ci"]["truncated"])
        calls = [json.loads(x) for x in (self.gh / "calls.log").read_text(encoding="utf-8").splitlines()]
        self.assertTrue(all("--created" in c and c[c.index("--created") + 1] == ">=2026-12-10" for c in calls if c[1] == "list"), calls)

    # spec: specs/ap/ci.md#R12
    def test_a_run_without_an_integer_id_is_counted_unreadable_and_not_asked_for_its_log(self):
        self.write_log([])
        self.set_runs([{"databaseId": "11\n--x", "headSha": "c1", "createdAt": "2026-12-15T10:00:00Z", "event": "push"},
                       {"databaseId": True, "headSha": "c1", "createdAt": "2026-12-15T10:00:00Z", "event": "push"},
                       {"databaseId": 11.0, "headSha": "c1", "createdAt": "2026-12-15T10:00:00Z", "event": "push"},
                       {"databaseId": 12, "createdAt": "2026-12-15T10:00:00Z", "event": "push"},
                       {"databaseId": 13, "headSha": "c1", "event": "push"},
                       {"databaseId": "x", "headSha": "c1", "createdAt": "2026-11-01T10:00:00Z", "event": "push"}],
                      [{"databaseId": "21", "headSha": "c2", "createdAt": "2026-12-15T10:00:00Z", "event": "push", "attempt": 2},
                       {"databaseId": 22, "headSha": "c2", "createdAt": "2026-12-15T10:00:00Z", "event": "push", "attempt": "2"}])
        out = self.run_ledger(str(self.log), "--ci", "--now", NOW)
        ci = out["window"]["ci"]
        # five failed runs of the window or of no readable time (the run of November is outside it), two retried successes
        self.assertEqual((ci["runs_failed"], ci["runs_retried"], ci["unreadable"]), (5, 2, 7))
        self.assertEqual(out["tests"], [])
        calls = [json.loads(x) for x in (self.gh / "calls.log").read_text(encoding="utf-8").splitlines()]
        self.assertTrue(all(c[1] == "list" for c in calls), calls)

    # spec: specs/ap/ci.md#R12
    def test_a_pass_after_the_window_never_makes_a_chance_failure(self):
        self.write_log([
            line("h1", 1, "2026-12-15T10:00:00Z", ["t_host"]),
            line("h1", 0, "2026-12-17T13:00:00Z"),
        ])
        self.set_runs([{"databaseId": 11, "headSha": "c1", "createdAt": "2026-12-15T10:00:00Z", "event": "push"}],
                      [{"databaseId": 31, "headSha": "c1", "createdAt": "2026-12-17T13:00:00Z", "event": "push", "attempt": 1}])
        (self.gh / "log-11.txt").write_text("test t_ci ... FAILED\n", encoding="utf-8")
        by = self.rows_of(self.run_ledger(str(self.log), "--ci", "--now", NOW))
        self.assertEqual({k[0]: (v["host_failures"] + v["ci_failures"], v["chance_failures"]) for k, v in by.items()},
                         {"t_host": (1, 0), "t_ci": (1, 0)})
        later = self.rows_of(self.run_ledger(str(self.log), "--ci", "--now", "2026-12-17T14:00:00Z"))
        self.assertEqual({k[0]: v["chance_failures"] for k, v in later.items()}, {"t_host": 1, "t_ci": 1})

    # spec: specs/ap/ci.md#R12
    def test_a_rerun_that_ended_after_the_window_is_no_pass(self):
        self.write_log([])
        self.set_runs([{"databaseId": 11, "headSha": "c1", "createdAt": "2026-12-15T10:00:00Z", "event": "push"}],
                      [{"databaseId": 21, "headSha": "c2", "createdAt": "2026-12-17T11:00:00Z", "updatedAt": "2026-12-17T13:00:00Z",
                        "event": "push", "attempt": 2},
                       {"databaseId": 22, "headSha": "c1", "createdAt": "2026-12-17T11:00:00Z", "updatedAt": "2026-12-17T13:00:00Z",
                        "event": "push", "attempt": 1},
                       {"databaseId": 23, "headSha": "c3", "createdAt": "2026-12-16T11:00:00Z", "event": "push", "attempt": 2,
                        "updatedAt": None},
                       {"databaseId": 24, "headSha": "c1", "createdAt": "2026-12-16T11:00:00Z", "event": "push", "attempt": 2,
                        "updatedAt": "2026-12-10T11:59:59Z"}])
        (self.gh / "log-24-1.txt").write_text("test t_d ... FAILED\n", encoding="utf-8")
        (self.gh / "log-11.txt").write_text("test t_a ... FAILED\n", encoding="utf-8")
        (self.gh / "log-21-1.txt").write_text("test t_b ... FAILED\n", encoding="utf-8")
        out = self.run_ledger(str(self.log), "--ci", "--now", NOW)
        by = self.rows_of(out)
        self.assertEqual({k[0]: (v["ci_failures"], v["chance_failures"]) for k, v in by.items()}, {"t_a": (1, 0)})
        # run 23 has no updatedAt and run 24 one before its creation (and before the window): both unreadable, no pass
        self.assertEqual((out["window"]["ci"]["runs_retried"], out["window"]["ci"]["unreadable"]), (2, 2))
        later = self.rows_of(self.run_ledger(str(self.log), "--ci", "--now", "2026-12-17T14:00:00Z"))
        self.assertEqual({k[0]: v["chance_failures"] for k, v in later.items()}, {"t_a": 1, "t_b": 1})

    # spec: specs/ap/ci.md#R12
    def test_a_pass_in_the_same_second_further_down_counts_and_names_count_once_a_line(self):
        self.write_log([
            line("h1", 1, "2026-12-15T10:00:00Z", ["t_a", "t_a", "t_b"]),
            line("h1", 0, "2026-12-15T10:00:00Z"),
            line("h2", 0, "2026-12-15T10:00:00Z"),
            line("h2", 1, "2026-12-15T10:00:00Z", ["t_c"]),
        ])
        by = self.rows_of(self.run_ledger(str(self.log), "--now", NOW))
        self.assertEqual({k[0]: (v["host_failures"], v["chance_failures"], v["quarantine_candidate"]) for k, v in by.items()},
                         {"t_a": (1, 1, False), "t_b": (1, 1, False), "t_c": (1, 0, False)})

    # spec: specs/ap/ci.md#R12
    def test_a_blank_line_is_counted_unreadable(self):
        self.write_log([line("h1", 1, "2026-12-15T10:00:00Z", ["t_a"])], raw=["", "   ", "\t"])
        out = self.run_ledger(str(self.log), "--now", NOW)
        self.assertEqual((out["window"]["host_lines"], out["window"]["host_unreadable"]), (1, 3))

    # spec: specs/ap/ci.md#R12
    def test_a_host_line_without_a_command_list_is_counted_unreadable(self):
        no_command = line("h1", 1, "2026-12-15T10:00:00Z", ["t_a"])
        del no_command["command"]
        no_command_pass = line("h1", 0, "2026-12-15T10:10:00Z")
        del no_command_pass["command"]
        self.write_log([no_command, no_command_pass,
                        line("h2", 1, "2026-12-15T10:00:00Z", ["t_b"], command=()),
                        line("h2", 0, "2026-12-15T10:10:00Z", command=()),
                        {**line("h3", 1, "2026-12-15T10:00:00Z", ["t_c"]), "command": "./check test"},
                        {**line("h3", 0, "2026-12-15T10:10:00Z"), "command": ["./check", 1]}])
        out = self.run_ledger(str(self.log), "--now", NOW)
        self.assertEqual((out["tests"], out["window"]["host_unreadable"], out["window"]["host_lines"]), ([], 6, 0))

    # spec: specs/ap/ci.md#R12
    def test_a_log_that_is_not_valid_utf8_counts_the_run_unreadable(self):
        self.write_log([])
        self.set_runs([{"databaseId": 11, "headSha": "c1", "createdAt": "2026-12-15T10:00:00Z", "event": "push"},
                       {"databaseId": 12, "headSha": "c2", "createdAt": "2026-12-15T10:00:00Z", "event": "push"}], [])
        (self.gh / "log-11.txt").write_bytes(b"test t_bad ... FAILED\n\xff\xfe\n")
        (self.gh / "log-12.txt").write_bytes(b"test t_good ... FAILED\n")
        out = self.run_ledger(str(self.log), "--ci", "--now", NOW)
        self.assertEqual([t["test"] for t in out["tests"]], ["t_good"])
        self.assertEqual(out["window"]["ci"]["unreadable"], 1)

    # spec: specs/ap/ci.md#R12
    def test_a_host_line_that_is_not_utf8_or_has_a_bad_failed_tests_member_is_counted_unreadable(self):
        self.write_log([line("h1", 1, "2026-12-15T10:00:00Z", "t_a"), line("h1", 1, "2026-12-15T10:00:00Z", ["t_a", 3])])
        with open(self.log, "ab") as f:
            f.write(b'{"repository": "r", "head": "h", "exit": 1, "end": "2026-12-15T10:00:00Z", "failed_tests": ["\xff"]}\n')
        out = self.run_ledger(str(self.log), "--now", NOW)
        self.assertEqual((out["tests"], out["window"]["host_unreadable"], out["window"]["host_lines"]), ([], 3, 0))

    # spec: specs/ap/ci.md#R12
    def test_every_bad_option_value_exits_2_with_one_usage_line_and_no_traceback(self):
        self.write_log([])
        bad = [["--days", "0"], ["--days", "366"], ["--days", "x"], ["--days", "1.5"], ["--days", "-1"], ["--days", " 3"],
               ["--days", "\u0663"], ["--days", "0007"], ["--days"], ["--now", "soon"], ["--now", "0001-01-01T00:00:00+05:00"],
               ["--now", "0001-01-02T00:00:00Z"], ["--now", "2026-12-17"], ["--now", "2026-12-17T12:00:00"],
               ["--now", "2026-12-17 12:00:00Z"], ["--now", "20261217T120000Z"], ["--now", "2026-12-17T12:00Z"],
               ["--now", "2026-12-17T12:00:00+0900"], ["--now", "2026-12-17T12:00:00+00:60"],
               ["--now", "2026-12-17T12:00:00+24:00"], ["--now", "2026-12-17T12:00:00-99:00"], ["-x"], ["-"],
               ["second.jsonl"], ["--repo", "no-slash"], ["--repo", "a b/c"], ["--repo", "a/b\nc"],
               ["--repo"], ["--nope"], ["--"], [""]]
        for words in bad:
            with self.subTest(words=words):
                done = self.run_ledger(str(self.log), *words, expect=2)
                self.assertEqual(done.stdout, "")
                self.assertEqual(done.stderr.count("\n"), 1, done.stderr)
                self.assertTrue(done.stderr.startswith("usage@flake-ledger: "), done.stderr)
        for words in (["--days", "365"], ["--days", "1"], ["--repo", "o.w-n_1/n.a-m_e"], ["--now", "2026-12-17T12:00:00+09:00"],
                      ["--now", "2026-12-17t12:00:00.5z"]):
            with self.subTest(words=words):
                self.run_ledger(str(self.log), *words)

    # spec: specs/ap/ci.md#R12
    def test_it_writes_nothing_prints_only_the_object_and_names_a_missing_log(self):
        self.write_log([line("h1", 1, "2026-12-15T10:00:00Z", ["t_a"]), line("h1", 0, "2026-12-15T10:20:00Z")])
        before = {p: p.read_bytes() for p in self.root.rglob("*") if p.is_file()}
        done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), str(self.log), "--now", NOW], capture_output=True,
                              text=True, cwd=self.root)
        self.assertEqual(done.stderr, "")
        self.assertEqual(set(json.loads(done.stdout)), {"window", "tests"})
        self.assertEqual({p: p.read_bytes() for p in self.root.rglob("*") if p.is_file()}, before)
        missing = self.run_ledger(str(self.root / "absent.jsonl"), "--now", NOW, expect=1)
        self.assertEqual(missing.stdout, "")
        self.assertEqual(missing.stderr.count("\n"), 1)
        for bad in (["--days", "0"], ["--days", "x"], ["--now", "soon"], ["--nope"]):
            self.assertEqual(self.run_ledger(str(self.log), *bad, expect=2).stdout, "", bad)

    def test_unreadable_by_reason_and_provenance_exclusions(self):
        # All structured unreadable buckets + legacy missing_provenance (never treated as clean).
        rows = [
            "not json",
            {"end": "2026-12-15T10:00:00Z", "exit": 1, "command": ["./check"]},
            {"repository": R, "end": "2026-12-15T10:00:00Z", "exit": 1, "command": ["./check"]},
            {"head": "h1", "end": "2026-12-15T10:00:00Z", "exit": 1, "command": ["./check"]},
            {"repository": R, "head": "h1", "end": "2026-12-15T10:00:00Z", "exit": None, "command": ["./check"]},
            {"repository": R, "head": "h1", "end": "not-a-time", "exit": 1, "command": ["./check"]},
            {"repository": R, "head": "h1", "end": "2026-12-15T10:00:00Z", "exit": 1, "command": "bad"},
            {"repository": R, "head": "h1", "end": "2026-12-15T10:00:00Z", "exit": 1, "command": ["./check"], "failed_tests": "t"},
            # Legacy row lacking `dirty` -> missing_provenance, never chance_failures / quarantine_candidate
            line("h_leg", 1, "2026-12-15T10:00:00Z", ["t_leg"], dirty=None),
            line("h_leg", 0, "2026-12-15T10:05:00Z", dirty=None),
            # 1) dirty == True excluded
            line("h_dirty", 1, "2026-12-15T10:00:00Z", ["t_dirty"], dirty=True),
            line("h_dirty", 0, "2026-12-15T10:05:00Z", dirty=False),
            # 2) interrupted/cancelled/lock_busy excluded
            line("h_lock", 75, "2026-12-15T10:00:00Z", ["t_lock"], reason="lock_busy"),
            line("h_lock", 0, "2026-12-15T10:05:00Z"),
            line("h_cancel", 1, "2026-12-15T10:00:00Z", ["t_cancel"], reason="cancelled"),
            line("h_cancel", 0, "2026-12-15T10:05:00Z"),
            # 3) filtered scope excluded
            line("h_filt", 1, "2026-12-15T10:00:00Z", ["t_filt"], scope="filtered"),
            line("h_filt", 0, "2026-12-15T10:05:00Z", scope="filtered"),
            # 4) head_reported mismatch excluded
            line("h_mis", 1, "2026-12-15T10:00:00Z", ["t_mis"], head_reported="h_other"),
            line("h_mis", 0, "2026-12-15T10:05:00Z"),
            # Valid clean full failure + later clean pass counts as chance failure
            line("h_ok", 1, "2026-12-15T10:00:00Z", ["t_ok"]),
            line("h_ok", 0, "2026-12-15T10:05:00Z"),
        ]
        self.write_log(rows)
        out = self.run_ledger(str(self.log), "--now", NOW)
        by_reason = out["window"]["unreadable_by_reason"]
        self.assertEqual(by_reason, {
            "malformed_json": 1,
            "missing_head_and_repository": 1,
            "missing_head": 1,
            "missing_repository": 1,
            "null_exit": 1,
            "bad_end_time": 1,
            "command_not_array": 1,
            "failed_tests_not_array": 1,
            "missing_provenance": 2,
        })
        by_test = {r["test"]: r for r in out["tests"]}
        self.assertNotIn("t_leg", by_test)
        for excluded in ("t_dirty", "t_lock", "t_cancel", "t_filt", "t_mis"):
            self.assertEqual(by_test[excluded]["chance_failures"], 0, excluded)
            self.assertFalse(by_test[excluded]["quarantine_candidate"], excluded)
        self.assertEqual(by_test["t_ok"]["chance_failures"], 1)


if __name__ == "__main__":
    unittest.main()
