#!/usr/bin/env python3
"""Unit tests for scripts/ap-adhoc-run (stdin=DEVNULL, timeout -k, atomic sidecar, fallback, claude path)."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
WRAPPER = ROOT / "scripts" / "ap-adhoc-run"

FAKE_AGY_PICK = """#!/usr/bin/env python3
import json, os, sys
if "--account" in sys.argv:
    acct = sys.argv[sys.argv.index("--account") + 1]
    if acct == ".claude":
        print(json.dumps({"status": "refused", "code": "account_unknown"}))
        sys.exit(2)
# Pretty-printed multi-line JSON to test multi-line picker parsing.
print(json.dumps({
    "status": "ok",
    "account": "a",
    "home": os.environ.get("FAKE_HOME", "/tmp/fake-a"),
    "model": "gemini-4-neon-high",
    "effort": "high",
}, indent=2))
"""

FAKE_CLAUDE_PICK_EXHAUSTED = """#!/usr/bin/env python3
import json, sys
print(json.dumps({"status": "exhausted", "code": "exhausted"}))
sys.exit(3)
"""

FAKE_CLAUDE_PICK_OK = """#!/usr/bin/env python3
import json, os
print(json.dumps({
    "status": "ok",
    "account": ".claude",
    "home": os.environ.get("FAKE_CLAUDE_HOME", "/tmp/fake-claude"),
    "model": "opus",
    "effort": "high",
}))
"""

FAKE_AGY_BIN = """#!/usr/bin/env python3
import sys, time
prompt_arg = next((a[8:] for a in sys.argv[1:] if a.startswith("--print=")), "")
if "HANG_TEST" in prompt_arg:
    time.sleep(10)
if "FAIL_TEST" in prompt_arg:
    sys.stderr.write("boom\\n")
    sys.exit(7)
data = sys.stdin.read()
assert data == "", f"expected empty DEVNULL stdin, got {data!r}"
sys.stdout.write("review ok\\n")
sys.stdout.flush()
"""

FAKE_CLAUDE_BIN = """#!/usr/bin/env python3
import os, sys
prompt = sys.stdin.read()
assert "CLAUDE_PROMPT" in prompt, f"unexpected stdin: {prompt!r}"
assert os.environ.get("CLAUDE_CONFIG_DIR", "").endswith("home-claude")
assert "Read,Glob,Grep" in sys.argv, f"expected scoped read-only tools, got {sys.argv!r}"
assert "Bash" not in " ".join(sys.argv), f"unexpected Bash tool: {sys.argv!r}"
sys.stdout.write("claude review ok\\n")
sys.stdout.flush()
"""


class ApAdhocRunTest(unittest.TestCase):
    def setUp(self):
        self.t = Path(tempfile.mkdtemp(prefix="test-ap-adhoc-"))
        self.addCleanup(shutil.rmtree, self.t, True)
        self.runs = self.t / "runs"
        self.prompt = self.t / "prompt.md"
        self.prompt.write_text("--- a/file\nReview the diff cleanly.\n", encoding="utf-8")
        self.out = self.t / "out.md"
        self.agy_pick = self.t / "agy-pick"
        self.agy_pick.write_text(FAKE_AGY_PICK)
        self.agy_pick.chmod(0o755)
        self.claude_pick = self.t / "claude-pick"
        self.claude_pick.write_text(FAKE_CLAUDE_PICK_EXHAUSTED)
        self.claude_pick.chmod(0o755)
        self.claude_pick_ok = self.t / "claude-pick-ok"
        self.claude_pick_ok.write_text(FAKE_CLAUDE_PICK_OK)
        self.claude_pick_ok.chmod(0o755)
        self.agy_bin = self.t / "agy"
        self.agy_bin.write_text(FAKE_AGY_BIN)
        self.agy_bin.chmod(0o755)
        self.claude_bin = self.t / "claude"
        self.claude_bin.write_text(FAKE_CLAUDE_BIN)
        self.claude_bin.chmod(0o755)

    def env(self, *, claude_pick=None):
        return dict(
            os.environ,
            AP_ADHOC_AGY_PICK=str(self.agy_pick),
            AP_ADHOC_CLAUDE_PICK=str(claude_pick or self.claude_pick),
            AP_ADHOC_AGY_BIN=str(self.agy_bin),
            AP_ADHOC_CLAUDE_BIN=str(self.claude_bin),
            FAKE_HOME=str(self.t / "home-a"),
            FAKE_CLAUDE_HOME=str(self.t / "home-claude"),
        )

    def test_dry_run_sidecar_schema_and_existing_dir_mode_preserved(self):
        existing_dir = self.t / "shared"
        existing_dir.mkdir(mode=0o755)
        os.chmod(existing_dir, 0o755)
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "dry-001",
                "--runtime", "agy",
                "--task", "review",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(existing_dir),
                "--dry-run",
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        # Existing dir permissions must NOT be clobbered.
        self.assertEqual(existing_dir.stat().st_mode & 0o777, 0o755)
        side = json.loads((existing_dir / "dry-001.run.json").read_text())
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

    def test_stdin_devnull_and_auto_fallback_drops_claude_account(self):
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "run-002",
                "--runtime", "auto",
                "--task", "review",
                "--account", ".claude",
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
        self.assertEqual(self.runs.stat().st_mode & 0o777, 0o750)

    def test_explicit_claude_exhausted_exits_3_and_claude_ok_runs_read_only(self):
        r_ex = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cl-ex",
                "--runtime", "claude",
                "--task", "review",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_ex.returncode, 3, r_ex.stderr)

        cl_prompt = self.t / "cl-prompt.md"
        cl_prompt.write_text("CLAUDE_PROMPT review this\n", encoding="utf-8")
        r_ok = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cl-ok",
                "--runtime", "claude",
                "--task", "review",
                "--prompt-file", str(cl_prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(claude_pick=self.claude_pick_ok),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
        self.assertEqual(self.out.read_text(), "claude review ok\n")
        side = json.loads((self.runs / "cl-ok.run.json").read_text())
        self.assertEqual((side["runtime"], side["model"], side["fallback_reason"]), ("claude", "opus", None))

    def test_timeout_non_timeout_failure_and_refusals(self):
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

        fail_prompt = self.t / "fail.md"
        fail_prompt.write_text("FAIL_TEST\n", encoding="utf-8")
        r_fail = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "fail-004",
                "--runtime", "agy",
                "--task", "review",
                "--prompt-file", str(fail_prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_fail.returncode, 7)
        side_f = json.loads((self.runs / "fail-004.run.json").read_text())
        self.assertFalse(side_f["timed_out"])
        self.assertIn("boom", (self.runs / "fail-004.err").read_text())

        for extra, expected_code in [
            (["--trace-id", "../escape", "--runs-dir", str(self.runs), "--prompt-file", str(self.prompt)], "invalid_trace_id"),
            (["--trace-id", "cap-0", "--runs-dir", str(self.runs), "--prompt-file", str(self.prompt), "--timeout", "0"], "timeout_out_of_bounds"),
            (["--trace-id", "cap-901", "--runs-dir", str(self.runs), "--prompt-file", str(self.prompt), "--timeout", "901"], "timeout_out_of_bounds"),
            (["--trace-id", "miss", "--runs-dir", str(self.runs), "--prompt-file", str(self.t / "nope.md")], "prompt_file_missing"),
            (["--trace-id", "bad-dir", "--runs-dir", "/root/workspace/work/ws-work-consolidation/scratch/bad", "--prompt-file", str(self.prompt)], "forbidden_runs_dir"),
        ]:
            res = subprocess.run(
                ["python3", "-I", str(WRAPPER), "--runtime", "agy", "--task", "review", "--out", str(self.out), "--dry-run", *extra],
                env=self.env(),
                capture_output=True,
                text=True,
            )
            self.assertEqual(res.returncode, 2, extra)
            self.assertEqual(json.loads(res.stderr)["code"], expected_code, extra)

        # Oversized agy prompt (>120 KiB) refused cleanly instead of E2BIG.
        big_prompt = self.t / "big.md"
        big_prompt.write_bytes(b"x" * (121 * 1024))
        r_big = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "big-005",
                "--runtime", "agy",
                "--task", "review",
                "--prompt-file", str(big_prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
                "--dry-run",
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_big.returncode, 2)
        self.assertEqual(json.loads(r_big.stderr)["code"], "prompt_too_large")


if __name__ == "__main__":
    unittest.main()
