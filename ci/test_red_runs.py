"""Tests of ci/red-runs.py: the class of a red head by its logs (specs/ap/ci.md R21). No network."""
import importlib.util
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("red_runs", Path(__file__).with_name("red-runs.py"))
red_runs = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(red_runs)

AT = "2026-12-30T04:15:07.1234567Z "
WRAP = "FAIL: test_the_repository_passes (x.Y)\nAssertionError: 1 != 0 : not_wrapped@specs/ap/a.md:3 python3 --wrap"
RULE = "FAIL: test_the_repository_passes (x.Y)\nAssertionError: 1 != 0 : rule_not_accepted@specs/ap/a.md#R3 land it first"
GATE = "FAIL: test_gate_files_list_is_valid_and_whole (x.Y)\nAssertionError: Lists differ"
BEHAVIOUR = "test r2_a_thing_happens ... FAILED\nerror: test failed, to rerun pass `-p ap --test run`"
COMPILE = "error[E0425]: cannot find function `severe` in this scope\nerror: could not compile `ap` (lib) due to 2 previous errors"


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


if __name__ == "__main__":
    unittest.main()
