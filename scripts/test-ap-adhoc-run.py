#!/usr/bin/env python3
"""Unit tests for scripts/ap-adhoc-run (3-tier cross-family fallback, policy gate, sidecar, timeouts)."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
WRAPPER = ROOT / "scripts" / "ap-adhoc-run"

POLICY_JSON = {
    "models": {
        "allowed": ["opus", "gpt-6.2-sol", "claude-opus-5-5-high", "claude-opus-5-6-high", "gemini-4-neon-high"],
        "never": ["*-xhigh", "*-contributor"],
    }
}

FAKE_AGY_PICK = """#!/usr/bin/env python3
import json, os, sys
assert "ANTHROPIC_API_KEY" not in os.environ, "ANTHROPIC_API_KEY leaked to picker"
assert "ANTHROPIC_AUTH_TOKEN" not in os.environ, "ANTHROPIC_AUTH_TOKEN leaked to picker"
if "--account" in sys.argv:
    acct = sys.argv[sys.argv.index("--account") + 1]
    if acct == ".claude":
        print(json.dumps({"status": "refused", "code": "account_unknown"}))
        sys.exit(2)
print(json.dumps({
    "status": "ok",
    "account": "a",
    "home": os.environ.get("FAKE_HOME", "/tmp/fake-a"),
    "model": "gemini-4-neon-high",
    "effort": "high",
}, indent=2))
"""

FAKE_CLAUDE_PICK_EXHAUSTED = """#!/usr/bin/env python3
import json, os, sys
assert "ANTHROPIC_API_KEY" not in os.environ, "ANTHROPIC_API_KEY leaked to picker"
assert "ANTHROPIC_AUTH_TOKEN" not in os.environ, "ANTHROPIC_AUTH_TOKEN leaked to picker"
print(json.dumps({"status": "exhausted", "code": "exhausted"}))
sys.exit(3)
"""

FAKE_CLAUDE_PICK_OK = """#!/usr/bin/env python3
import json, os
assert "ANTHROPIC_API_KEY" not in os.environ, "ANTHROPIC_API_KEY leaked to picker"
assert "ANTHROPIC_AUTH_TOKEN" not in os.environ, "ANTHROPIC_AUTH_TOKEN leaked to picker"
print(json.dumps({
    "status": "ok",
    "account": ".claude",
    "home": os.environ.get("FAKE_CLAUDE_HOME", "/tmp/fake-claude"),
    "model": "opus",
    "effort": "high",
}))
"""

FAKE_AGY_BIN = """#!/usr/bin/env python3
import os, sys, time
assert "ANTHROPIC_API_KEY" not in os.environ, "ANTHROPIC_API_KEY leaked"
prompt_arg = next((a[8:] for a in sys.argv[1:] if a.startswith("--print=")), "")
model = sys.argv[sys.argv.index("--model") + 1]
if "HANG_TEST" in prompt_arg:
    time.sleep(10)
if "FAIL_TEST" in prompt_arg:
    sys.stderr.write("boom\\n")
    sys.exit(7)
if model == "claude-opus-5-5-high" and "OPUS_EXHAUSTED" in prompt_arg:
    sys.stderr.write("quota exhausted\\n")
    sys.exit(1)
if "AGY_JETSKI_EMPTY" in prompt_arg:
    sys.stderr.write("jetski: no output produced\\n")
    sys.exit(0)
if "AGY_WHITESPACE_ONLY" in prompt_arg:
    sys.stdout.write("   \\n\\t\\n")
    sys.exit(0)
if "AGY_PERM_DENIED" in prompt_arg:
    sys.stderr.write("error: permission auto-denied for Read\\n")
    sys.exit(0)
if "AGY_STREAM_PARTIAL" in prompt_arg:
    sys.stdout.write('{"event":"init","conversation_id":"c1"}\\n')
    sys.stdout.write('{"event":"step_update","step_update":{"step_type":"agent_response","step_index":1,"text_delta":"half"}}\\n')
    sys.exit(0)
if "AGY_STREAM_FAILED" in prompt_arg:
    sys.stdout.write('{"event":"init","conversation_id":"c2"}\\n')
    sys.stdout.write('{"event":"result","result":{"status":"FAILED","error":"boom"}}\\n')
    sys.exit(0)
if "AGY_STREAM_EMPTY_RESP" in prompt_arg:
    sys.stdout.write('{"event":"init","conversation_id":"c3"}\\n')
    sys.stdout.write('{"event":"result","result":{"status":"SUCCESS","response":"   "}}\\n')
    sys.exit(0)
if "AGY_STREAM_OK" in prompt_arg:
    sys.stdout.write('{"event":"init","conversation_id":"c4"}\\n')
    sys.stdout.write('{"event":"step_update","step_update":{"step_type":"agent_response","step_index":1,"text_delta":"ok"}}\\n')
    sys.stdout.write('{"event":"result","result":{"status":"SUCCESS","response":"stream review ok"}}\\n')
    sys.exit(0)
if "AGY_STREAM_TRAILING_EVENT" in prompt_arg:
    sys.stdout.write('{"event":"result","result":{"status":"SUCCESS","response":"ok"}}\\n')
    sys.stdout.write('{"event":"step_update","step_update":{"step_type":"agent_response","step_index":2,"text_delta":"extra"}}\\n')
    sys.exit(0)
if "AGY_STREAM_TRUNCATED_JSON" in prompt_arg:
    sys.stdout.write('{"event":"result","result":{"status":"SUCCESS","response":"ok"}}\\n')
    sys.stdout.write('{"event":"step_update",\\n')
    sys.exit(0)
if "AGY_STREAM_BAD_UTF8" in prompt_arg:
    sys.stdout.buffer.write(b'{"event":"result","result":{"status":"SUCCESS","response":"ok' + b"\\xff" + b'"}}\\n')
    sys.stdout.buffer.flush()
    sys.exit(0)
if "AGY_STREAM_NAN" in prompt_arg:
    sys.stdout.write('{"event":"result","result":{"status":"SUCCESS","response":"ok","cost":NaN}}\\n')
    sys.exit(0)
if "AGY_STREAM_U2028" in prompt_arg:
    sys.stdout.write('{"event":"result","result":{"status":"SUCCESS","response":"review\\u2028ok"}}\\n')
    sys.exit(0)
if "AGY_STREAM_PERM_DENIED_NONEMPTY" in prompt_arg:
    sys.stdout.write('{"event":"result","result":{"status":"SUCCESS","response":"partial answer"}}\\n')
    sys.stderr.write("error: permission auto-denied for Read\\n")
    sys.exit(0)
if "AGY_MULTIFAIL_STALE" in prompt_arg and model == "claude-opus-5-5-high":
    sys.stdout.write("stale partial\\n")
    sys.stderr.write("jetski: no output produced\\n")
    sys.exit(0)
if "AGY_MULTIFAIL_STALE" in prompt_arg:
    sys.stdout.write("clean final agy output\\n")
    sys.exit(0)
data = sys.stdin.read()
assert data == "", f"expected empty DEVNULL stdin, got {data!r}"
sys.stdout.write(f"agy ok ({model})\\n")
sys.stdout.flush()
"""

FAKE_CLAUDE_BIN = """#!/usr/bin/env python3
import os, sys
assert "ANTHROPIC_API_KEY" not in os.environ, "ANTHROPIC_API_KEY leaked"
prompt = sys.stdin.read()
if "CLAUDE_BENIGN_USAGE_LIMIT_STDOUT" in prompt:
    sys.stdout.write("Checking usage limit validation tests.\\n")
    sys.exit(7)
if "CLAUDE_WEEKLY_LIMIT_STDOUT" in prompt:
    sys.stdout.write("You've hit your weekly limit · resets later\\n")
    sys.exit(1)
if "CLAUDE_WEEKLY_LIMIT" in prompt:
    sys.stderr.write("You've hit your weekly limit · resets later\\n")
    sys.exit(1)
assert "CLAUDE_PROMPT" in prompt, f"unexpected stdin: {prompt!r}"
assert os.environ.get("CLAUDE_CONFIG_DIR", "").endswith("home-claude")
assert "Read,Glob,Grep" in sys.argv, f"expected scoped read-only tools, got {sys.argv!r}"
assert "Bash" not in " ".join(sys.argv), f"unexpected Bash tool: {sys.argv!r}"
if "CLAUDE_PERM_DENIED_NONEMPTY" in prompt:
    sys.stdout.write("partial review text\\n")
    sys.stderr.write("permission auto-denied for Bash\\n")
    sys.exit(0)
sys.stdout.write("claude review ok\\n")
sys.stdout.flush()
"""

FAKE_CODEX_BIN = """#!/usr/bin/env python3
import os, sys
assert "ANTHROPIC_API_KEY" not in os.environ, "ANTHROPIC_API_KEY leaked"
assert "--ignore-user-config" in sys.argv
assert "read-only" in sys.argv
assert 'approval_policy="never"' in sys.argv
prompt = sys.stdin.read()
out_path = sys.argv[sys.argv.index("-o") + 1]
if "CODEX_LIMIT" in prompt:
    sys.stderr.write("You've hit your usage limit. Try again at 19:57Z.\\n")
    sys.exit(1)
if "CODEX_JSON_LIMIT" in prompt:
    sys.stderr.write('{"type":"error","error":{"code":"insufficient_quota"}}\\n')
    sys.exit(1)
if "CODEX_STDOUT_QUOTA_NONLIMIT" in prompt:
    sys.stdout.write("reviewing prompt mentioning quota exhaustion handling\\n")
    sys.stderr.write('review quota exceeded handling\\ntry again at next stage\\nReview fixture contains "code": "insufficient_quota".\\n')
    sys.exit(7)
if "CODEX_EMPTY_OUT" in prompt:
    sys.stderr.write("codex exited 0 with empty file\\n")
    sys.exit(0)
if "CODEX_STALE_THEN_EMPTY" in prompt:
    # Do not write out_path at all.
    sys.exit(0)
if "CODEX_PROMPT_QUOTES_JETSKI" in prompt:
    # Codex echoes prompt lines containing "jetski: no output produced" to stderr.
    sys.stderr.write('+    jetski_no_output = "jetski: no output produced" in diag_low\\n')
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write("codex review ok despite quoted marker\\n")
    sys.exit(0)
if "CODEX_PROMPT_ECHO_PERM_DENIED" in prompt:
    sys.stderr.write(
        "OpenAI Codex v0.178.0\\n"
        "--------\\n"
        "user\\n"
        + prompt.rstrip("\\n") + "\\n"
        "exec\\n"
        "succeeded in 1ms\\n"
        "codex\\n"
        "review ok\\n"
        "tokens used\\n"
        "42\\n"
    )
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write("codex review ok despite echoed prompt\\n")
    sys.exit(0)
if "CODEX_NO_TOKENS_USED_PERM" in prompt:
    sys.stderr.write(
        "OpenAI Codex v0.178.0\\n"
        "--------\\n"
        "user\\n"
        + prompt.rstrip("\\n") + "\\n"
        "codex\\n"
        "error: permission auto-denied for read\\n"
    )
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write("partial codex output\\n")
    sys.exit(0)
if "CODEX_EXEC_PERM_DENIED_WITH_ECHO" in prompt:
    sys.stderr.write(
        "OpenAI Codex v0.178.0\\n"
        "--------\\n"
        "user\\n"
        + prompt.rstrip("\\n") + "\\n"
        "exec\\n"
        "error: permission auto-denied for read\\n"
        "codex\\n"
        "partial answer\\n"
        "tokens used\\n"
        "42\\n"
    )
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write("partial codex output\\n")
    sys.exit(0)
if "CODEX_PERM_DENIED_NONEMPTY" in prompt:
    sys.stderr.write("error: permission auto-denied for read\\n")
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write("partial codex output\\n")
    sys.exit(0)
with open(out_path, "w", encoding="utf-8") as fh:
    fh.write("codex review ok\\n")
"""


class ApAdhocRunTest(unittest.TestCase):
    def setUp(self):
        self.t = Path(tempfile.mkdtemp(prefix="test-ap-adhoc-"))
        self.addCleanup(shutil.rmtree, self.t, True)
        self.runs = self.t / "runs"
        self.prompt = self.t / "prompt.md"
        self.prompt.write_text("--- a/file\nReview the diff cleanly.\n", encoding="utf-8")
        self.out = self.t / "out.md"
        self.policy = self.t / "policy.json"
        self.policy.write_text(json.dumps(POLICY_JSON), encoding="utf-8")
        self.home_a = self.t / "home-a"
        self.home_a.mkdir()
        self.home_claude = self.t / "home-claude"
        self.home_claude.mkdir()
        self.home_codex = self.t / "home-codex"
        self.home_codex.mkdir()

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
        self.codex_bin = self.t / "codex"
        self.codex_bin.write_text(FAKE_CODEX_BIN)
        self.codex_bin.chmod(0o755)

    def env(self, *, claude_pick=None, codex_bin=None, codex_home=None):
        return dict(
            os.environ,
            ANTHROPIC_API_KEY="sk-ant-should-be-stripped",
            ANTHROPIC_AUTH_TOKEN="tok-should-be-stripped",
            AP_ADHOC_POLICY=str(self.policy),
            AP_ADHOC_AGY_PICK=str(self.agy_pick),
            AP_ADHOC_CLAUDE_PICK=str(claude_pick or self.claude_pick),
            AP_ADHOC_AGY_BIN=str(self.agy_bin),
            AP_ADHOC_CLAUDE_BIN=str(self.claude_bin),
            AP_ADHOC_CODEX_BIN=str(codex_bin if codex_bin is not None else self.codex_bin),
            AP_ADHOC_CODEX_HOME=str(codex_home if codex_home is not None else self.home_codex),
            AP_ADHOC_AGY_OPUS_HOME=str(self.home_a),
            FAKE_HOME=str(self.home_a),
            FAKE_CLAUDE_HOME=str(self.home_claude),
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

    def test_three_tier_cross_family_fallback_chain(self):
        # Tier 1 exhausted at picker -> Tier 2 codex succeeds.
        r_t2 = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "fb-t2",
                "--runtime", "auto",
                "--task", "review",
                "--account", ".claude",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_t2.returncode, 0, r_t2.stderr)
        self.assertEqual(self.out.read_text(), "codex review ok\n")
        s2 = json.loads((self.runs / "fb-t2.run.json").read_text())
        self.assertEqual((s2["runtime"], s2["model"], s2["fallback_reason"]), ("codex", "gpt-6.2-sol", "claude_pick_exhausted"))

        # Tier 1 runtime weekly limit -> Tier 2 codex hits usage limit -> Tier 3 agy claude-opus-5-5-high succeeds.
        p_chain = self.t / "chain.md"
        p_chain.write_text("CLAUDE_WEEKLY_LIMIT CODEX_LIMIT review this\n", encoding="utf-8")
        r_t3 = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "fb-t3",
                "--runtime", "auto",
                "--task", "review",
                "--prompt-file", str(p_chain),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(claude_pick=self.claude_pick_ok),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_t3.returncode, 0, r_t3.stderr)
        self.assertEqual(self.out.read_text(), "agy ok (claude-opus-5-5-high)\n")
        s3 = json.loads((self.runs / "fb-t3.run.json").read_text())
        self.assertEqual(s3["runtime"], "agy")
        self.assertEqual(s3["model"], "claude-opus-5-5-high")
        self.assertEqual(s3["fallback_reason"], "claude_weekly_limit->codex_5h_window")

        # Tier 1-3 all exhausted -> Tier 4 same-family agy-pick succeeds (and drops Claude --account).
        p_t4 = self.t / "t4.md"
        p_t4.write_text("CODEX_LIMIT OPUS_EXHAUSTED\n", encoding="utf-8")
        r_t4 = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "fb-t4",
                "--runtime", "auto",
                "--task", "review",
                "--account", ".claude",
                "--prompt-file", str(p_t4),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_t4.returncode, 0, r_t4.stderr)
        self.assertEqual(self.out.read_text(), "agy ok (gemini-4-neon-high)\n")
        s4 = json.loads((self.runs / "fb-t4.run.json").read_text())
        self.assertEqual(s4["model"], "gemini-4-neon-high")
        self.assertEqual(s4["fallback_reason"], "claude_pick_exhausted->codex_5h_window->agy_opus_exhausted")
        self.assertEqual(self.runs.stat().st_mode & 0o777, 0o750)
        # Ensure earlier tier logs were preserved (appended).
        err_log = (self.runs / "fb-t4.err").read_text()
        self.assertIn("runtime=codex", err_log)
        self.assertIn("runtime=agy model=claude-opus-5-5-high", err_log)
        self.assertIn("runtime=agy model=gemini-4-neon-high", err_log)

        # Tier 3 sidecar must record .agy-accounts/a, never caller's --account .claude.
        p_t3_acct = self.t / "t3-acct.md"
        p_t3_acct.write_text("CODEX_LIMIT review\n", encoding="utf-8")
        r_t3a = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "fb-t3a",
                "--runtime", "auto",
                "--task", "review",
                "--account", ".claude",
                "--prompt-file", str(p_t3_acct),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            input="MUST_NOT_REACH_CHILD\n",
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_t3a.returncode, 0, r_t3a.stderr)
        s3a = json.loads((self.runs / "fb-t3a.run.json").read_text())
        self.assertEqual((s3a["model"], s3a["account"]), ("claude-opus-5-5-high", ".agy-accounts/a"))

    def test_explicit_runtimes_policy_check_and_review_only(self):
        # Explicit claude exhausted exits 3 without switching.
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

        # Explicit claude ok path (plan mode, Read,Glob,Grep, CLAUDE_CONFIG_DIR).
        cl_prompt = self.t / "cl-ok.md"
        cl_prompt.write_text("CLAUDE_PROMPT review this\n", encoding="utf-8")
        r_cl_ok = subprocess.run(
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
        self.assertEqual(r_cl_ok.returncode, 0, r_cl_ok.stderr)
        self.assertEqual(self.out.read_text(), "claude review ok\n")

        # Explicit codex ok (read-only), refuses non-review task and unavailable binary.
        r_cx = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cx-ok",
                "--runtime", "codex",
                "--task", "review",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_cx.returncode, 0, r_cx.stderr)
        self.assertEqual(self.out.read_text(), "codex review ok\n")

        r_cx_bad = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cx-bad",
                "--runtime", "codex",
                "--task", "implement",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_cx_bad.returncode, 2)
        self.assertEqual(json.loads(r_cx_bad.stderr)["code"], "codex_review_only")

        r_cx_unavail = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cx-miss",
                "--runtime", "codex",
                "--task", "review",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(codex_bin="/nonexistent/codex"),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_cx_unavail.returncode, 3)

        # Explicit agy --family opus works cleanly for review, refuses non-review.
        r_op_bad = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "op-bad",
                "--runtime", "agy",
                "--family", "opus",
                "--task", "implement",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_op_bad.returncode, 2)
        self.assertEqual(json.loads(r_op_bad.stderr)["code"], "opus_review_only")

        r_op = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "op-ok",
                "--runtime", "agy",
                "--family", "opus",
                "--task", "review",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_op.returncode, 0, r_op.stderr)
        self.assertEqual(self.out.read_text(), "agy ok (claude-opus-5-5-high)\n")

        # Policy refusal for disallowed model.
        r_pol = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "pol-bad",
                "--runtime", "codex",
                "--model", "gpt-6.2-xhigh",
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
        self.assertEqual(r_pol.returncode, 2)
        self.assertEqual(json.loads(r_pol.stderr)["code"], "model_not_allowed")

        # claude-opus-* prefix gate: refuses non-review and pins .agy-accounts/a for review.
        r_op_pref_bad = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "op-pref-bad",
                "--runtime", "agy",
                "--model", "claude-opus-5-6-high",
                "--task", "implement",
                "--prompt-file", str(self.prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_op_pref_bad.returncode, 2)
        self.assertEqual(json.loads(r_op_pref_bad.stderr)["code"], "opus_review_only")

        r_op_pref_ok = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "op-pref-ok",
                "--runtime", "agy",
                "--model", "claude-opus-5-6-high",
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
        self.assertEqual(r_op_pref_ok.returncode, 0, r_op_pref_ok.stderr)
        s_op_pref = json.loads((self.runs / "op-pref-ok.run.json").read_text())
        self.assertEqual((s_op_pref["model"], s_op_pref["account"]), ("claude-opus-5-6-high", ".agy-accounts/a"))

        # Claude weekly limit written to stdout (real claude -p behavior) must also trigger fallback.
        p_cl_out = self.t / "cl-stdout-limit.md"
        p_cl_out.write_text("CLAUDE_WEEKLY_LIMIT_STDOUT review\n", encoding="utf-8")
        r_cl_out = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cl-stdout-lim",
                "--runtime", "auto",
                "--task", "review",
                "--prompt-file", str(p_cl_out),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(claude_pick=self.claude_pick_ok),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_cl_out.returncode, 0, r_cl_out.stderr)
        s_cl_out = json.loads((self.runs / "cl-stdout-lim.run.json").read_text())
        self.assertEqual((s_cl_out["runtime"], s_cl_out["fallback_reason"]), ("codex", "claude_weekly_limit"))

        # Claude benign stdout mentioning "usage limit" must NOT trigger false-positive fallback.
        p_cl_benign = self.t / "cl-benign-out.md"
        p_cl_benign.write_text("CLAUDE_BENIGN_USAGE_LIMIT_STDOUT\n", encoding="utf-8")
        r_cl_benign = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cl-benign-out",
                "--runtime", "auto",
                "--task", "review",
                "--prompt-file", str(p_cl_benign),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(claude_pick=self.claude_pick_ok),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_cl_benign.returncode, 7)
        s_cl_b = json.loads((self.runs / "cl-benign-out.run.json").read_text())
        self.assertEqual((s_cl_b["runtime"], s_cl_b["fallback_reason"]), ("claude", None))

        # Codex structured JSON error line MUST trigger fallback.
        p_cx_json = self.t / "cx-json-limit.md"
        p_cx_json.write_text("CODEX_JSON_LIMIT\n", encoding="utf-8")
        r_cx_j = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cx-json-lim",
                "--runtime", "auto",
                "--task", "review",
                "--prompt-file", str(p_cx_json),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_cx_j.returncode, 0, r_cx_j.stderr)
        s_cx_j = json.loads((self.runs / "cx-json-lim.run.json").read_text())
        self.assertEqual((s_cx_j["runtime"], s_cx_j["fallback_reason"]), ("agy", "claude_pick_exhausted->codex_5h_window"))

        # Codex stdout AND benign stderr mentioning "quota exceeded" / "try again at" / prose JSON key must NOT trigger fallback.
        p_cx_stdout = self.t / "cx-stdout-quota.md"
        p_cx_stdout.write_text("CODEX_STDOUT_QUOTA_NONLIMIT\n", encoding="utf-8")
        r_cx_q = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cx-stdout-q",
                "--runtime", "auto",
                "--task", "review",
                "--prompt-file", str(p_cx_stdout),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self.env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_cx_q.returncode, 7)
        s_cx_q = json.loads((self.runs / "cx-stdout-q.run.json").read_text())
        self.assertEqual((s_cx_q["runtime"], s_cx_q["model"]), ("codex", "gpt-6.2-sol"))
        cx_log = (self.runs / "cx-stdout-q.err").read_text()
        self.assertIn("quota exhaustion handling", cx_log)
        self.assertIn("review quota exceeded handling", cx_log)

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

    def test_output_validity_guards_stream_json_and_auto_fallback(self):
        expected_keys = {
            "trace_id", "task_class", "lane", "runtime", "role", "model", "effort",
            "account", "session", "started_at", "ended_at", "duration_seconds",
            "exit_code", "timed_out", "output_bytes", "output_path", "log_path",
            "fallback_reason",
        }

        def run_case(trace_id, prompt_text, *, runtime="agy", output_format="text", claude_pick=None, extra=()):
            p = self.t / f"{trace_id}.md"
            p.write_text(prompt_text, encoding="utf-8")
            cmd = [
                "python3", "-I", str(WRAPPER),
                "--trace-id", trace_id,
                "--runtime", runtime,
                "--task", "review",
                "--output-format", output_format,
                "--prompt-file", str(p),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
                *extra,
            ]
            r = subprocess.run(cmd, env=self.env(claude_pick=claude_pick), capture_output=True, text=True)
            side = json.loads((self.runs / f"{trace_id}.run.json").read_text())
            want = expected_keys | {"dry_run"} if "--dry-run" in extra else expected_keys
            self.assertEqual(set(side.keys()), want, f"{trace_id}: {side.keys()}")
            return r, side

        # 1. Fixed AGY 0-byte + jetski: no output produced -> fails closed (no fallback).
        r, s = run_case("ov-jetski", "AGY_JETSKI_EMPTY\n")
        self.assertEqual((r.returncode, s["exit_code"], s["output_bytes"]), (1, 1, 0))
        self.assertEqual(s["fallback_reason"], "agy_empty_output_jetski_no_output")

        # 2. Fixed AGY whitespace-only text -> fails closed.
        r, s = run_case("ov-ws", "AGY_WHITESPACE_ONLY\n")
        self.assertEqual((r.returncode, s["exit_code"]), (1, 1))
        self.assertEqual(s["fallback_reason"], "agy_whitespace_only_output")

        # 3. Fixed AGY permission auto-denied -> fails closed.
        r, s = run_case("ov-perm", "AGY_PERM_DENIED\n")
        self.assertEqual((r.returncode, s["exit_code"]), (1, 1))
        self.assertEqual(s["fallback_reason"], "agy_permission_auto_denied")

        # 4. AGY stream-json partial step_update only (no terminal result) -> fails closed.
        r, s = run_case("ov-sj-partial", "AGY_STREAM_PARTIAL\n", output_format="stream-json")
        self.assertEqual((r.returncode, s["exit_code"]), (1, 1))
        self.assertEqual(s["fallback_reason"], "agy_incomplete_stream_json")

        # 5. AGY stream-json terminal FAILED -> fails closed.
        r, s = run_case("ov-sj-failed", "AGY_STREAM_FAILED\n", output_format="stream-json")
        self.assertEqual((r.returncode, s["exit_code"]), (1, 1))
        self.assertEqual(s["fallback_reason"], "agy_stream_json_result_failed")

        # 6. AGY stream-json terminal SUCCESS with whitespace-only response -> fails closed.
        r, s = run_case("ov-sj-empty", "AGY_STREAM_EMPTY_RESP\n", output_format="stream-json")
        self.assertEqual((r.returncode, s["exit_code"]), (1, 1))
        self.assertEqual(s["fallback_reason"], "agy_empty_output")

        # 7. AGY stream-json valid SUCCESS -> passes.
        r, s = run_case("ov-sj-ok", "AGY_STREAM_OK\n", output_format="stream-json")
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (0, 0, None))

        # 7b. AGY stream-json trailing event after SUCCESS -> fails closed.
        r, s = run_case("ov-sj-trail", "AGY_STREAM_TRAILING_EVENT\n", output_format="stream-json")
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (1, 1, "agy_incomplete_stream_json"))

        # 7c. AGY stream-json truncated JSON after SUCCESS -> fails closed.
        r, s = run_case("ov-sj-trunc", "AGY_STREAM_TRUNCATED_JSON\n", output_format="stream-json")
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (1, 1, "agy_incomplete_stream_json"))

        # 7d. Permission auto-denied with non-empty output fails closed on AGY stream-json, Claude, and Codex.
        r, s = run_case("ov-sj-perm-nonempty", "AGY_STREAM_PERM_DENIED_NONEMPTY\n", output_format="stream-json")
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (1, 1, "agy_permission_auto_denied"))
        r, s = run_case("ov-cl-perm-nonempty", "CLAUDE_PROMPT CLAUDE_PERM_DENIED_NONEMPTY\n", runtime="claude", claude_pick=self.claude_pick_ok)
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (1, 1, "claude_permission_auto_denied"))
        r, s = run_case("ov-cx-perm-nonempty", "CODEX_PERM_DENIED_NONEMPTY\n", runtime="codex")
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (1, 1, "codex_permission_auto_denied"))

        # 7f. Strict UTF-8, reject NaN, and preserve U+2028 inside valid JSONL strings.
        r, s = run_case("ov-sj-badutf8", "AGY_STREAM_BAD_UTF8\n", output_format="stream-json")
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (1, 1, "agy_incomplete_stream_json"))
        r, s = run_case("ov-sj-nan", "AGY_STREAM_NAN\n", output_format="stream-json")
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (1, 1, "agy_incomplete_stream_json"))
        r, s = run_case("ov-sj-u2028", "AGY_STREAM_U2028\n", output_format="stream-json")
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (0, 0, None))

        # 7g. Codex echoing `error: permission auto-denied for Read` inside its prompt echo MUST NOT false-positive,
        # while a genuine permission error emitted during execution (after the prompt echo) MUST fail closed.
        r, s = run_case(
            "ov-cx-echo-perm",
            "CODEX_PROMPT_ECHO_PERM_DENIED\nerror: permission auto-denied for Read\n",
            runtime="codex",
        )
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (0, 0, None))
        self.assertEqual(self.out.read_text(), "codex review ok despite echoed prompt\n")
        r, s = run_case(
            "ov-cx-exec-perm",
            "CODEX_EXEC_PERM_DENIED_WITH_ECHO\n",
            runtime="codex",
        )
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (1, 1, "codex_permission_auto_denied"))
        r, s = run_case(
            "ov-cx-no-tokens-perm",
            "CODEX_NO_TOKENS_USED_PERM\n",
            runtime="codex",
        )
        self.assertEqual((r.returncode, s["exit_code"], s["fallback_reason"]), (1, 1, "codex_permission_auto_denied"))

        # 8. --runtime auto fallback when Codex produces empty output -> advances to AGY Opus and succeeds.
        r, s = run_case("ov-auto-cx", "CODEX_EMPTY_OUT\n", runtime="auto")
        self.assertEqual((r.returncode, s["runtime"], s["model"]), (0, "agy", "claude-opus-5-5-high"))
        self.assertEqual(s["fallback_reason"], "claude_pick_exhausted->codex_empty_output")
        self.assertEqual(self.out.read_text(), "agy ok (claude-opus-5-5-high)\n")

        # 9. Multi-attempt isolation: Codex missing output + AGY Opus jetski empty (with partial stdout) -> final AGY succeeds cleanly.
        r, s = run_case("ov-auto-multi", "CODEX_STALE_THEN_EMPTY AGY_MULTIFAIL_STALE\n", runtime="auto")
        self.assertEqual((r.returncode, s["runtime"], s["model"]), (0, "agy", "gemini-4-neon-high"))
        self.assertEqual(s["fallback_reason"], "claude_pick_exhausted->codex_empty_output->agy_empty_output_jetski_no_output")
        self.assertEqual(self.out.read_text(), "clean final agy output\n")

        # 10. Final candidate empty output -> fails closed with full chain recorded.
        r, s = run_case("ov-auto-all-empty", "CODEX_EMPTY_OUT AGY_JETSKI_EMPTY\n", runtime="auto")
        self.assertEqual((r.returncode, s["exit_code"], s["output_bytes"]), (1, 1, 0))
        self.assertEqual(
            s["fallback_reason"],
            "claude_pick_exhausted->codex_empty_output->agy_empty_output_jetski_no_output->agy_empty_output_jetski_no_output",
        )

        # 11. Dry-run keeps exact 19 keys (18 base + dry_run) — verify key count delta is strictly dry_run.
        r, s = run_case("ov-dry-keys", "review\n", extra=("--dry-run",))
        self.assertEqual(r.returncode, 0)
        self.assertEqual(set(s.keys()), expected_keys | {"dry_run"})
        self.assertTrue(s["dry_run"])


if __name__ == "__main__":
    unittest.main()
