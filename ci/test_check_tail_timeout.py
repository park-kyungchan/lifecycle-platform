"""Tests of tail_step timeouts in ./check (specs/ap/ci.md R14).

Run: python3 -I -B -m unittest discover -s ci -p 'test_check_tail_timeout.py'
"""
import re
import subprocess
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
CHECK = REPO / "check"


def extract_tail_step_fn(check_text):
    """Extract the `tail_step() { ... }` function definition from `check`."""
    m = re.search(r"^tail_step\(\) \{\n.*?\n\}", check_text, re.MULTILINE | re.DOTALL)
    if not m:
        raise AssertionError("missing tail_step() function in check")
    return m.group(0)


def extract_tail_branch(check_text):
    """Return the logical lines of `check` covering the tail shard steps (including test-install-ap.sh)."""
    lines = check_text.splitlines()
    start = next(
        i for i, ln in enumerate(lines)
        if "test-install-ap.sh" in ln
    )
    end = next(
        i for i in range(start, len(lines))
        if "work_directory_exists@check" in lines[i]
    )
    joined = []
    buf = ""
    for ln in lines[start:end]:
        stripped = ln.rstrip()
        if stripped.endswith("\\"):
            buf += stripped[:-1] + " "
        else:
            joined.append((buf + stripped).strip())
            buf = ""
    if buf:
        joined.append(buf.strip())
    return joined


class CheckTailTimeoutStaticTest(unittest.TestCase):
    """Every tail-branch command in ./check goes through tail_step."""

    # spec: specs/ap/ci.md#R14
    def test_every_tail_branch_step_uses_tail_step(self):
        text = CHECK.read_text(encoding="utf-8")
        tail_lines = extract_tail_branch(text)
        active = [ln.strip() for ln in tail_lines if ln.strip() and not ln.strip().startswith("#")]

        expected = [
            ("test_install_ap", "bash scripts/test-install-ap.sh", 1),
            ("ap_lib_bins", "cargo test --locked -p ap --lib --bins", 1),
            ("ap_doc", "cargo test --locked -p ap --doc", 1),
            ("host_run_scope", "bash ci/host-run-scope.sh", 1),
            ("rehearsal", "bash ontology/rehearsal.sh", 2),
            ("engine_route_tests_build", "cargo test --locked -p ap --test run --test measure --no-run --message-format=json", 1),
            ("engine_route_tests", "--ignored --test-threads=1 --quiet", 2),
            ("test_lesson_replay", "test_lesson_replay.py", 2),
            ("test_intake_suite", "test_intake_suite.py", 2),
            ("test_interview_settle", "test_interview_settle.py", 2),
            ("test_question_set", "test_question_set.py", 2),
            ("test_deliver", "bash scripts/test-deliver.sh", 1),
        ]
        for step_name, needle, expected_count in expected:
            with self.subTest(step=step_name):
                matches = [ln for ln in active if needle in ln]
                self.assertEqual(len(matches), expected_count, (step_name, matches))
                for ln in matches:
                    self.assertIn(f"tail_step {step_name} ", ln, ln)

        # Every sudo env line in the tail branch must also be wrapped by tail_step.
        sudo_lines = [ln for ln in active if "sudo env " in ln]
        self.assertGreaterEqual(len(sudo_lines), 4, sudo_lines)
        for ln in sudo_lines:
            self.assertRegex(ln, r"^tail_step \S+ \d+ -- sudo env ", ln)

        # Unsharded workspace cargo test stays unwrapped.
        ws_lines = [ln for ln in active if "cargo test --workspace --locked" in ln]
        self.assertEqual(len(ws_lines), 1, ws_lines)
        self.assertNotIn("tail_step", ws_lines[0], ws_lines[0])


class CheckTailTimeoutDynamicTest(unittest.TestCase):
    """Behavior of tail_step extracted directly from ./check."""

    def setUp(self):
        self.fn = extract_tail_step_fn(CHECK.read_text(encoding="utf-8"))

    def run_tail_step(self, args_shell):
        script = f"set -euo pipefail\n{self.fn}\n{args_shell}\n"
        return subprocess.run(
            ["bash", "-c", script],
            capture_output=True,
            text=True,
            timeout=30,
        )

    # spec: specs/ap/ci.md#R14
    def test_timeout_exits_1_and_prints_single_marker_line(self):
        res = self.run_tail_step("tail_step slow_step 1 -- sleep 10")
        self.assertEqual(res.returncode, 1, (res.stdout, res.stderr))
        self.assertEqual(res.stderr.strip(), "step_timeout@check: slow_step 1s")

    # spec: specs/ap/ci.md#R14
    def test_success_exits_0(self):
        res = self.run_tail_step("tail_step ok_step 5 -- true")
        self.assertEqual(res.returncode, 0, (res.stdout, res.stderr))
        self.assertEqual(res.stderr, "")

    # spec: specs/ap/ci.md#R14
    def test_non_timeout_failure_preserves_exit_code(self):
        res = self.run_tail_step("tail_step fail_step 5 -- bash -c 'exit 3'")
        self.assertEqual(res.returncode, 3, (res.stdout, res.stderr))
        self.assertEqual(res.stderr, "")


if __name__ == "__main__":
    unittest.main()
