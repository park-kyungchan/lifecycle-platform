#!/usr/bin/env python3
"""Unit tests for scripts/ap-adhoc-run (stdin=DEVNULL, timeout -k, atomic sidecar, fallback)."""
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
WRAPPER = ROOT / "scripts" / "ap-adhoc-run"

FAKE_AGY_PICK = """#!/usr/bin/env python3
import json, os, sys
print(json.dumps({
    "status": "ok",
    "account": "a",
    "home": os.environ.get("FAKE_HOME", "/tmp/fake-a"),
    "model": "gemini-4-neon-high",
    "effort": "high",
}))
"""

FAKE_CLAUDE_PICK_EXHAUSTED = """#!/usr/bin/env python3
import json, sys
print(json.dumps({"status": "exhausted", "code": "exhausted"}))
sys.exit(3)
"""

FAKE_AGY_BIN = """#!/usr/bin/env python3
import os, select, sys, time
if "--hang" in open(sys.argv[sys.argv.index("-p") + 1]).read() if os.path.isfile(sys.argv[sys.argv.index("-p") + 1]) else "HANG_TEST" in sys.argv[sys.argv.index("-p") + 1]:
    time.sleep(10)
# Verify stdin is DEVNULL (immediately EOF with 0 bytes).
data = sys.stdin.read()
assert data == "", f"expected empty DEVNULL stdin, got {data!r}"
sys.stdout.write("review ok\\n")
sys.stdout.flush()
"""


class ApAdhocRunTest(unittest.TestCase):
    def setUp(self):
        self.t = Path(tempfile.mkdtemp(prefix="test-ap-adhoc-"))
        self.addCleanup(shutil.rmtree, self.t, True)
        self.runs = self.t / "runs"
        self.prompt = self.t / "prompt.md"
        self.prompt.write_text("Review the diff cleanly.\n", encoding="utf-8")
        self.out = self.t / "out.md"
        self.agy_pick = self.t / "agy-pick"
        self.agy_pick.write_text(FAKE_AGY_PICK)
        self.agy_pick.chmod(0o755)
        self.claude_pick = self.t / "claude-pick"
        self.claude_pick.write_text(FAKE_CLAUDE_PICK_EXHAUSTED)
        self.claude_pick.chmod(0o755)
        self.agy_bin = self.t / "agy"
        self.agy_bin.write_text(FAKE_AGY_BIN)
        self.agy_bin.chmod(0o755)

    def env(self):
        return dict(
            os.environ,
            AP_ADHOC_AGY_PICK=str(self.agy_pick),
            AP_ADHOC_CLAUDE_PICK=str(self.claude_pick),
            AP_ADHOC_AGY_BIN=str(self.agy_bin),
            FAKE_HOME=str(self.t / "home-a"),
        )

    def test_dry_run_and_sidecar_schema(self):
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "dry-001",
                "--runtime", "agy",
                "--task", "review",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
                "--dry-run",
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        side_path = self.runs / "dry-001.run.json"
        self.assertTrue(side_path.is_file())
        side = json.loads(side_path.read_text())
        for key in (
            "trace_id", "task_class", "lane", "runtime", "role", "model", "effort",
            "account", "session", "started_at", "ended_at", "duration_seconds",
            "exit_code", "timed_out", "output_bytes", "output_path", "log_path",
            "fallback_reason", "dry_run",
        ):
            self.assertIn(key, side)
        self.assertEqual(side["runtime"], "agy")
        self.assertEqual(side["model"], "gemini-4-neon-high")
        self.assertTrue(side["dry_run"])

    def test_stdin_devnull_and_claude_exhausted_fallback(self):
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "run-002",
                "--runtime", "auto",
                "--task", "review",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            input="MUST_NOT_REACH_CHILD\n",
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.out.read_text(), "review ok\n")
        side = json.loads((self.runs / "run-002.run.json").read_text())
        self.assertEqual(side["runtime"], "agy")
        self.assertEqual(side["fallback_reason"], "claude_pick_exhausted")
        self.assertEqual(side["exit_code"], 0)
        self.assertFalse(side["timed_out"])
        self.assertEqual(side["output_bytes"], len("review ok\n"))

    def test_timeout_counted_as_failure_and_cap_enforced(self):
        hang_prompt = self.t / "hang.md"
        hang_prompt.write_text("HANG_TEST\n", encoding="utf-8")
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "to-003",
                "--runtime", "agy",
                "--task", "review",
                "--prompt-file", str(hang_prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
                "--timeout", "1",
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertIn(r.returncode, (124, 137))
        side = json.loads((self.runs / "to-003.run.json").read_text())
        self.assertTrue(side["timed_out"])
        self.assertEqual(side["exit_code"], r.returncode)

        # Refuse inflated timeout above protected cap (900s) and forbidden runs dir.
        r_cap = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cap-004",
                "--runtime", "agy",
                "--task", "review",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
                "--timeout", "901",
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_cap.returncode, 2)
        self.assertEqual(json.loads(r_cap.stderr)["code"], "timeout_out_of_bounds")

        r_dir = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "dir-005",
                "--runtime", "agy",
                "--task", "review",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", "/root/workspace/work/ws-work-consolidation/scratch/bad",
                "--dry-run",
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_dir.returncode, 2)
        self.assertEqual(json.loads(r_dir.stderr)["code"], "forbidden_runs_dir")


if __name__ == "__main__":
    unittest.main()
