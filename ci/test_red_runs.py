"""Tests of ci/red-runs.py: the class of a red head by its logs (specs/ap/ci.md R21). No network."""
import contextlib
import importlib.util
import io
import unittest
from pathlib import Path
from unittest import mock

SPEC = importlib.util.spec_from_file_location("red_runs", Path(__file__).with_name("red-runs.py"))
red_runs = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(red_runs)

AT = "2026-12-30T04:15:07.1234567Z "
WRAP = "FAIL: test_the_repository_passes (x.Y)\nAssertionError: 1 != 0 : not_wrapped@specs/ap/a.md:3 python3 --wrap"
RULE = "FAIL: test_the_repository_passes (x.Y)\nAssertionError: 1 != 0 : rule_not_accepted@specs/ap/a.md#R3 land it first"
GATE = "FAIL: test_gate_files_list_is_valid_and_whole (x.Y)\nAssertionError: Lists differ"
BEHAVIOUR = "test r2_a_thing_happens ... FAILED\nerror: test failed, to rerun pass `-p ap --test run`"
COMPILE = "error[E0425]: cannot find function `severe` in this scope\nerror: could not compile `ap` (lib) due to 2 previous errors"


def run_entry(run_id, head_sha, workflow_id, created_at, conclusion, attempt=1):
    return {
        "id": run_id,
        "head_sha": head_sha,
        "workflow_id": workflow_id,
        "created_at": created_at,
        "run_attempt": attempt,
        "conclusion": conclusion,
    }


class RedRunsTest(unittest.TestCase):
    # spec: specs/ap/ci.md#R21
    def test_the_class_is_the_one_that_stays_after_the_lighter_findings_are_mended(self):
        for want, *logs in [
            ("form", WRAP), ("form", "Diff in /w/src/a.rs:3:"), ("list", RULE), ("list", GATE), ("list", GATE, WRAP),
            ("list", "python_step_failed@check: python3 -I -B ci/check-host.py"),
            ("list", "test every_apply_of_ap_claims_its_role ... FAILED"),
            ("test", BEHAVIOUR), ("test", GATE, BEHAVIOUR), ("uncompiled", COMPILE), ("uncompiled", COMPILE, BEHAVIOUR),
            ("uncompiled", "error: warnings are denied by `build.warnings` configuration"),
            ("other", "The runner has received a shutdown signal."), ("other", ""),
        ]:
            with self.subTest(logs=logs):
                self.assertEqual(red_runs.classify("".join(AT + x + "\n" for log in logs for x in log.split("\n"))), want)

    def run_main(self, runs, attempts=None, jobs=None, logs=None):
        attempts, jobs, logs = attempts or {}, jobs or {}, logs or {}

        def fake_gh(path, raw=False):
            if "/actions/runs?" in path:
                return {"total_count": len(runs), "workflow_runs": runs}
            for run_id, data in attempts.items():
                if path.endswith(f"/runs/{run_id}/attempts/1"):
                    return data
            for run_id, data in jobs.items():
                if f"/runs/{run_id}/attempts/1/jobs?" in path:
                    return {"jobs": data}
            for job_id, data in logs.items():
                if path.endswith(f"/jobs/{job_id}/logs"):
                    return data
            raise AssertionError(f"unexpected gh path: {path}")

        buf = io.StringIO()
        with mock.patch.object(red_runs, "gh", side_effect=fake_gh), \
                mock.patch("sys.argv", ["red-runs.py"]), \
                contextlib.redirect_stdout(buf):
            self.assertEqual(red_runs.main(), 0)
        return buf.getvalue().strip()

    # spec: specs/ap/ci.md#R21
    def test_one_head_with_red_then_green_runs_is_counted_once_as_flaky(self):
        runs = [
            run_entry(2, "aaa111", 1, "2026-12-30T02:00:00Z", "success"),
            run_entry(1, "aaa111", 1, "2026-12-30T01:00:00Z", "failure"),
        ]
        out = self.run_main(runs)
        self.assertIn("1 of 1 heads red at the first run, 100 %: flaky 1", out)

    # spec: specs/ap/ci.md#R21
    def test_two_workflows_on_one_head_are_counted_as_one_head(self):
        runs = [
            run_entry(10, "bbb222", 1, "2026-12-30T01:00:00Z", "failure"),
            run_entry(11, "bbb222", 2, "2026-12-30T01:05:00Z", "success"),
        ]
        out = self.run_main(
            runs,
            jobs={10: [{"id": 100, "conclusion": "failure", "steps": [{"name": "test"}]}]},
            logs={100: f"{AT}{BEHAVIOUR}\n"},
        )
        self.assertIn("1 of 1 heads red at the first run, 100 %: test 1", out)

    # spec: specs/ap/ci.md#R21
    def test_rerun_attempt_and_two_red_workflows_on_one_head(self):
        runs = [
            run_entry(20, "ccc333", 1, "2026-12-30T01:00:00Z", "success", attempt=2),
            run_entry(30, "ddd444", 1, "2026-12-30T01:00:00Z", "failure"),
            run_entry(31, "ddd444", 2, "2026-12-30T01:05:00Z", "failure"),
        ]
        out = self.run_main(
            runs,
            attempts={20: {"conclusion": "failure"}},
            jobs={
                30: [{"id": 300, "conclusion": "failure", "steps": [{"name": "list"}]}],
                31: [{"id": 310, "conclusion": "failure", "steps": [{"name": "build"}]}],
            },
            logs={
                300: f"{AT}{GATE}\n",
                310: f"{AT}{COMPILE}\n",
            },
        )
        self.assertIn("2 of 2 heads red at the first run, 100 %: ", out)
        self.assertIn("uncompiled 1", out)
        self.assertIn("flaky 1", out)


if __name__ == "__main__":
    unittest.main()
