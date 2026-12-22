"""Tests of evals/goal/read with fake docker and git binaries on PATH (no live store or transcripts)."""
from __future__ import annotations

import json
import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
READER = REPO / "evals" / "goal" / "read"

FAKE_DOCKER = """#!/usr/bin/env python3
import json, os, sys
log = os.environ.get("FAKE_DOCKER_LOG")
sql = sys.stdin.read()
if log:
    Path_data = {"argv": sys.argv[1:], "sql": sql}
    open(log, "w", encoding="utf-8").write(json.dumps(Path_data))
rc = int(os.environ.get("FAKE_DOCKER_RC", "0"))
if rc != 0:
    sys.stderr.write("docker error\\n")
    sys.exit(rc)
if os.environ.get("FAKE_DOCKER_SQL_ERROR") == "1":
    sys.stderr.write("ERROR:  canceling statement due to statement timeout\\n")
    args = sys.argv[1:]
    stop = (
        any(a in ("-vON_ERROR_STOP=1", "--set=ON_ERROR_STOP=1") for a in args)
        or any(args[i] in ("-v", "--set") and args[i + 1] == "ON_ERROR_STOP=1" for i in range(len(args) - 1))
    )
    if stop:
        sys.exit(3)
out_file = os.environ.get("FAKE_DOCKER_OUT")
if out_file:
    sys.stdout.write(open(out_file, encoding="utf-8").read())
"""

FAKE_GIT = """#!/usr/bin/env python3
import json, os, sys
log = os.environ.get("FAKE_GIT_LOG")
if log:
    open(log, "w", encoding="utf-8").write(json.dumps({"argv": sys.argv[1:]}))
rc = int(os.environ.get("FAKE_GIT_RC", "0"))
if rc != 0:
    sys.exit(rc)
out_file = os.environ.get("FAKE_GIT_OUT")
if out_file:
    sys.stdout.write(open(out_file, encoding="utf-8").read())
"""


class GoalReadTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for name, body in (("docker", FAKE_DOCKER), ("git", FAKE_GIT)):
            path = self.bin / name
            path.write_text(body, encoding="utf-8")
            path.chmod(stat.S_IRWXU)

    def tearDown(self):
        self.tmp.cleanup()

    def run_reader(self, *args, rows="", git_numstat="", docker_rc=0, git_rc=0, sql_error=False):
        out_file = self.root / "docker.out"
        out_file.write_text(rows, encoding="utf-8")
        git_file = self.root / "git.out"
        git_file.write_text(git_numstat, encoding="utf-8")
        log_file = self.root / "docker.log"
        git_log_file = self.root / "git.log"
        env = {
            "PATH": f"{self.bin}:{os.environ.get('PATH', '/usr/bin:/bin')}",
            "FAKE_DOCKER_OUT": str(out_file),
            "FAKE_DOCKER_RC": str(docker_rc),
            "FAKE_DOCKER_SQL_ERROR": "1" if sql_error else "0",
            "FAKE_DOCKER_LOG": str(log_file),
            "FAKE_GIT_OUT": str(git_file),
            "FAKE_GIT_RC": str(git_rc),
            "FAKE_GIT_LOG": str(git_log_file),
        }
        proc = subprocess.run(
            ["python3", "-I", "-B", str(READER), *args],
            capture_output=True,
            text=True,
            env=env,
        )
        logged = json.loads(log_file.read_text(encoding="utf-8")) if log_file.exists() else None
        if logged is not None and git_log_file.exists():
            logged["git_argv"] = json.loads(git_log_file.read_text(encoding="utf-8"))["argv"]
        return proc, logged

    def test_weights_shares_by_runtime_and_command_flags(self):
        rows = "\n".join([
            "run|claude|lead|1000000|20000000|500000|200000|12500000",
            "run|agy|lead|2000000|0|0|0|5000000",
            "landings|2",
            "done",
        ]) + "\n"
        proc, logged = self.run_reader("--days", "7", "--until", "2026-12-22T00:00:00Z", rows=rows)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        data = json.loads(proc.stdout)
        # Verify sorted keys in serialized output.
        self.assertEqual(proc.stdout.strip(), json.dumps(data, sort_keys=True))
        # claude weighted: 1M + 0.05*20M(=1M) + 2*0.5M(=1M) + 5*0.2M(=1M) = 4M; agy: 2M; total = 6M.
        tok = data["tokens"]
        self.assertEqual(tok["weighted_millions"], 6.0)
        self.assertEqual(tok["raw_millions"], 23.7)
        self.assertEqual(tok["list_usd"], 17.5)
        self.assertEqual(tok["landings"], 2)
        self.assertEqual(tok["runs"], 2)
        self.assertEqual(tok["unpriced_runs"], 0)
        self.assertEqual(tok["weighted_millions_per_landing"], 3.0)
        self.assertEqual(
            tok["shares"],
            {"input": 0.5, "output": 0.1667, "read": 0.1667, "write": 0.1667},
        )
        self.assertEqual(tok["by_runtime"]["claude"]["weighted_millions"], 4.0)
        self.assertEqual(tok["by_runtime"]["claude"]["list_usd"], 12.5)
        self.assertEqual(tok["by_runtime"]["agy"]["weighted_millions"], 2.0)
        self.assertEqual(data["pane_workers"], "not counted")
        self.assertEqual(data["window"], {"days": 7, "since": "2026-12-15T00:00:00Z", "until": "2026-12-22T00:00:00Z"})
        # Verify exact read-only docker exec psql invocation with ON_ERROR_STOP=1.
        self.assertEqual(
            logged["argv"],
            [
                "exec", "-i", "--user", "postgres",
                "-e", "PGOPTIONS=-c default_transaction_read_only=on -c statement_timeout=30000",
                "ap-pg", "psql", "-X", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", "corpus", "-At", "-F", "|",
            ],
        )
        self.assertIn("coalesce(role, '') <> 'lesson'", logged["sql"])
        self.assertIn("started_at >= '2026-12-15T00:00:00Z' AND started_at < '2026-12-22T00:00:00Z'", logged["sql"])
        self.assertIn("outcome = 'landed' AND repository LIKE '%/lifecycle-%'", logged["sql"])
        self.assertIn("SELECT 'done';", logged["sql"])

    def test_nulls_unpriced_and_runtimes_without_tokens(self):
        rows = "\n".join([
            "run|claude|lead|||||0",
            "run|claude|lead|0|0|0|0|0",
            "run|agy|worker|1000000||||1000000",
            "run|agy|worker|500000||||0",
            "run|codex|implementer|||||0",
            "run|batch-claude|batch|||||2000000",
            "run|batch-vertex|batch|100000||||0",
            "landings|1",
            "done",
        ]) + "\n"
        proc, _ = self.run_reader("--days", "7", "--until", "2026-12-22T00:00:00Z", rows=rows)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        tok = json.loads(proc.stdout)["tokens"]
        self.assertEqual(tok["weighted_millions"], 1.5)
        self.assertEqual(tok["raw_millions"], 1.5)
        self.assertEqual(tok["runs"], 5)
        self.assertEqual(tok["unpriced_runs"], 1)
        self.assertEqual(tok["runs_without_tokens"], {"batch-claude": 1, "claude": 2, "codex": 1})
        self.assertEqual(tok["by_runtime"]["claude"]["runs_without_tokens"], 2)
        self.assertEqual(tok["by_runtime"]["codex"]["runs_without_tokens"], 1)
        self.assertEqual(tok["batch"]["runs_without_tokens"], 1)

    def test_batch_kept_apart_and_lesson_excluded(self):
        rows = "\n".join([
            "run|claude|lead|1000000|0|0|0|4000000",
            "run|claude|lesson|99000000|0|0|0|99000000",
            "run|batch-vertex|batch|4000000|0|0|1000000|15000000",
            "landings|2",
            "done",
        ]) + "\n"
        proc, _ = self.run_reader("--days", "7", "--until", "2026-12-22T00:00:00Z", rows=rows)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        tok = json.loads(proc.stdout)["tokens"]
        self.assertEqual(tok["weighted_millions"], 1.0)
        self.assertEqual(tok["weighted_millions_per_landing"], 0.5)
        self.assertEqual(tok["list_usd"], 4.0)
        self.assertNotIn("batch-vertex", tok["by_runtime"])
        self.assertEqual(tok["batch"]["weighted_millions"], 9.0)
        self.assertEqual(tok["batch"]["raw_millions"], 5.0)
        self.assertEqual(tok["batch"]["list_usd"], 15.0)
        self.assertEqual(tok["batch"]["runs"], 1)

    def test_wait_median_and_p90_linear_interpolation(self):
        # Minutes: 10, 20, 30, 40 -> median = 25.0, p90 = 30 + 0.7*(40-30) = 37.0.
        rows = "\n".join([
            "landings|4",
            "wait|2026-12-20T00:10:00Z|2026-12-20T00:00:00Z",
            "wait|2026-12-20T00:20:00Z|2026-12-20T00:00:00Z",
            "wait|2026-12-20T00:30:00Z|2026-12-20T00:00:00Z",
            "wait|2026-12-20T00:40:00Z|2026-12-20T00:00:00Z",
            "done",
        ]) + "\n"
        proc, logged = self.run_reader("--days", "7", "--until", "2026-12-22T00:00:00Z", rows=rows)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        wait = json.loads(proc.stdout)["wait"]
        self.assertEqual(wait, {"median": 25.0, "n": 4, "p90": 37.0})
        sql = logged["sql"]
        self.assertIn("min(r.closed_at)", sql)
        self.assertIn("r.verdict = 'accept' AND r.status = 'closed'", sql)
        self.assertIn("m.outcome = 'landed' AND m.repository LIKE '%/lifecycle-platform'", sql)
        self.assertIn("m.closed_at >= '2026-12-15T00:00:00Z' AND m.closed_at < '2026-12-22T00:00:00Z'", sql)

    def test_decisions_due_late_and_successor(self):
        rows = "\n".join([
            "landings|1",
            # d1: due before until, judged exactly at +48h (not late), held.
            "decision|d1|2026-12-10T00:00:00Z|2026-12-15T00:00:00Z|1|held|2026-12-17T00:00:00Z|initial",
            # d2: due before until, judged at +48h01s (late), failed, has later successor d4.
            "decision|d2|2026-12-11T00:00:00Z|2026-12-15T00:00:00Z|1|failed|2026-12-17T00:00:01Z|initial",
            # d3: due before until, failed, only mentioned by earlier d0 -> no successor.
            "decision|d0|2026-12-09T00:00:00Z||0|||mentions d3 before d3 existed",
            "decision|d3|2026-12-12T00:00:00Z|2026-12-16T00:00:00Z|1|failed|2026-12-16T01:00:00Z|initial",
            # d4: due after until, not yet judged, supersedes d2 in basis.
            "decision|d4|2026-12-18T00:00:00Z|2026-12-25T00:00:00Z|1|||supersedes d2 after failure",
            # d5: judged without due_at -> counted in judged and judged_untimed, not judged_late.
            "decision|d5|2026-12-19T00:00:00Z||0|held|2026-12-20T00:00:00Z|no due date",
            # d6: failed before until, later d7 mentions d60 (prefix collision) -> NOT a successor.
            "decision|d6|2026-12-12T00:00:00Z|2026-12-16T00:00:00Z|1|failed|2026-12-16T02:00:00Z|initial",
            "decision|d7|2026-12-20T00:00:00Z||0|||supersedes d60 and my_d6 and d6-next",
            # d8: created before until, judged AFTER until -> counted in total/expected/due, not judged/failed.
            "decision|d8|2026-12-15T00:00:00Z|2026-12-20T00:00:00Z|1|failed|2026-12-22T05:00:00Z|judged after until",
            # d9: created AFTER until, judged AFTER until, and cites d3 -> excluded completely as of until.
            "decision|d9|2026-12-22T05:08:00Z|2026-12-22T12:00:00Z|1|failed|2026-12-22T11:06:00Z|supersedes d3 after until",
            "done",
        ]) + "\n"
        proc, logged = self.run_reader("--days", "7", "--until", "2026-12-22T00:00:00Z", rows=rows)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        dec = json.loads(proc.stdout)["decisions"]
        self.assertEqual(
            dec,
            {
                "due": 5,
                "failed": 3,
                "failed_with_successor": 1,
                "in_window": 4,
                "in_window_with_corpus": 0,
                "judged": 5,
                "judged_late": 1,
                "judged_untimed": 1,
                "total": 9,
                "with_expected": 6,
            },
        )
        self.assertIn("FROM work.object_decision d", logged["sql"])
        self.assertIn("translate(coalesce(d.basis, ''), E'\\r\\n|', '   ')", logged["sql"])

    def test_decisions_in_window_corpus_citations(self):
        items = [("old", "2026-12-14T23:59:59Z", "palantir/docs/a.md:1-2"), ("w1", "2026-12-15T00:00:00Z", "palantir/talks/devcon7/t.md:97-105"),
                 ("w2", "2026-12-21T10:00:00Z", "local palantir/docs/b.md:20"), ("w3", "2026-12-21T11:00:00Z", "corpus silent: foo"), ("end", "2026-12-22T00:00:00Z", "palantir/docs/a.md:1")]
        rows = "landings|1\n" + "\n".join(f"decision|{k}|{t}||0|||x|{c}" for k, t, c in items) + "\ndone\n"
        proc, _ = self.run_reader("--days", "7", "--until", "2026-12-22T00:00:00Z", rows=rows)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        dec = json.loads(proc.stdout)["decisions"]
        self.assertEqual((dec["in_window"], dec["in_window_with_corpus"]), (3, 2))

    def test_zero_landings_and_empty_store_no_division_error(self):
        proc, _ = self.run_reader("--days", "7", "--until", "2026-12-22T00:00:00Z", rows="landings|0\ndone\n")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        data = json.loads(proc.stdout)
        self.assertEqual(data["tokens"]["landings"], 0)
        self.assertIsNone(data["tokens"]["weighted_millions_per_landing"])
        self.assertEqual(data["tokens"]["shares"], {"input": None, "output": None, "read": None, "write": None})
        self.assertEqual(data["wait"], {"median": None, "n": 0, "p90": None})

    def test_net_source_lines_filters_extensions_and_tests(self):
        numstat = "\n".join([
            "100\t20\tcrates/ap/src/measure.rs",
            "50\t10\tcrates/ap/tests/measure.rs",
            "30\t5\tci/check-size.py",
            "40\t0\tci/test_goal_read.py",
            "15\t5\tscripts/install-ap.sh",
            "10\t2\tontology/query.sql",
            "200\t0\tREADME.md",
            "-\t-\tassets/logo.png",
            "12\t4\tcrates/ap/src/{old.rs => new.rs}",
            "9\t1\tcrates/ap/src/tests/helper.rs",
        ]) + "\n"
        proc, logged = self.run_reader(
            "--days", "7", "--until", "2026-12-22T00:00:00Z",
            rows="landings|0\ndone\n",
            git_numstat=numstat,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        # Counted: (100-20) + (30-5) + (15-5) + (10-2) + (12-4) = 80 + 25 + 10 + 8 + 8 = 131.
        self.assertEqual(json.loads(proc.stdout)["net_source_lines"], 131)
        self.assertEqual(
            logged["git_argv"],
            [
                "-C", str(REPO), "log", "origin/main", "--first-parent", "-m",
                "--since=2026-12-15T00:00:00Z", "--until=2026-12-22T00:00:00Z",
                "--numstat", "--format=",
            ],
        )

    def test_store_down_gives_exit_3_and_no_partial_figure(self):
        proc, _ = self.run_reader("--days", "7", "--until", "2026-12-22T00:00:00Z", docker_rc=1)
        self.assertEqual(proc.returncode, 3)
        self.assertEqual(json.loads(proc.stdout), {"status": "failed", "code": "store_unavailable"})

    def test_sql_error_stops_psql_and_exits_3(self):
        proc, _ = self.run_reader(
            "--days", "7", "--until", "2026-12-22T00:00:00Z",
            rows="landings|274\ndone\n",
            sql_error=True,
        )
        self.assertEqual(proc.returncode, 3, proc.stdout)
        self.assertEqual(json.loads(proc.stdout), {"status": "failed", "code": "store_unavailable"})

    def test_truncated_store_output_without_done_exits_3(self):
        proc, _ = self.run_reader(
            "--days", "7", "--until", "2026-12-22T00:00:00Z",
            rows="landings|274\n",
        )
        self.assertEqual(proc.returncode, 3, proc.stdout)
        self.assertEqual(json.loads(proc.stdout), {"status": "failed", "code": "store_unavailable"})

    def test_git_failure_returns_null_net_source_lines(self):
        proc, _ = self.run_reader(
            "--days", "7", "--until", "2026-12-22T00:00:00Z",
            rows="landings|0\ndone\n",
            git_rc=1,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIsNone(json.loads(proc.stdout)["net_source_lines"])

    def test_bad_arguments_exit_2(self):
        for bad in (
            ("--days", "0"),
            ("--days", "-3"),
            ("--days", "abc"),
            ("--until", "not-a-date"),
            ("--until", "2026-12-22T00:00:00"),
            ("--unknown",),
            ("extra",),
        ):
            proc, logged = self.run_reader(*bad)
            self.assertEqual(proc.returncode, 2, f"{bad}: rc={proc.returncode} out={proc.stdout}")
            self.assertIsNone(logged, f"{bad} should not call docker")


if __name__ == "__main__":
    unittest.main()
