#!/usr/bin/env python3
"""Unit tests for scripts/ap-adhoc-run (3-tier cross-family fallback, policy gate, sidecar, timeouts)."""
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
WRAPPER = ROOT / "scripts" / "ap-adhoc-run"


def _codex_quota_json(account: str, remaining: float = 80.0) -> str:
    now = datetime.now(timezone.utc)
    return json.dumps({
        "accounts": [{
            "runtime": "codex",
            "account": str(account),
            "routes": ["codex"],
            "source": "live",
            "status": "live",
            "read_at": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
            "windows": [{
                "pool": "codex",
                "limit_id": "codex",
                "window": "primary",
                "duration_minutes": 300,
                "remaining_percent": remaining,
                "resets_at": (now + timedelta(hours=3)).strftime("%Y-%m-%dT%H:%M:%SZ"),
            }],
            "reason": None,
        }],
        "allowed_models": ["gpt-6.2-sol"],
    })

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
if "VALID_DESIGN_FIXTURE" in prompt_arg:
    sys.stdout.write(
        f"agy ok ({model})\\n\\n"
        "## Ontology\\n\\nnone: test fixture\\n\\n"
        "## Null hypothesis\\n\\n- `NO`: **REJECTED**.\\n"
    )
    sys.stdout.flush()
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

    def env(self, *, claude_pick=None, codex_bin=None, codex_home=None, quota_json=None):
        eff_codex_home = str(codex_home if codex_home is not None else self.home_codex)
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
            AP_ADHOC_CODEX_HOME=eff_codex_home,
            AP_ADHOC_QUOTA_JSON=quota_json if quota_json is not None else _codex_quota_json(eff_codex_home),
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
        self.assertEqual(s3["fallback_reason"], "claude_weekly_limit;codex_5h_window")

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
        self.assertEqual(s4["fallback_reason"], "claude_pick_exhausted;codex_5h_window;agy_opus_exhausted")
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
        self.assertEqual((s_cx_j["runtime"], s_cx_j["fallback_reason"]), ("agy", "claude_pick_exhausted;codex_5h_window"))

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
            (["--trace-id", "cap-1801", "--runs-dir", str(self.runs), "--prompt-file", str(self.prompt), "--timeout", "1801"], "timeout_out_of_bounds"),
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
        self.assertEqual(json.loads(r_big.stderr)["code"], "context_size_exceeded")

    def test_output_validity_guards_stream_json_and_auto_fallback(self):
        expected_keys = {
            "trace_id", "traceparent", "w3c_trace_id", "parent_span_id",
            "task_class", "lane", "runtime", "role", "model", "model_family", "effort",
            "account", "session", "started_at", "ended_at", "duration_seconds",
            "exit_code", "timed_out", "dry_run", "failure_reason",
            "permission_denied_observed", "tokens", "token_telemetry_status", "attempts",
            "prompt_bytes", "adversarial_preamble_injected", "adversarial_preamble_sha256",
            "adversarial_preamble_opt_out", "output_bytes", "output_sha256",
            "output_path", "log_path", "author_family", "author_provenance", "author_sidecar",
            "target_artifact_sha256", "candidates_skipped", "fallback_reason",
            "design_key", "lead_decision",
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
            self.assertEqual(set(side.keys()), expected_keys, f"{trace_id}: {side.keys()}")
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
        self.assertEqual(s["fallback_reason"], "claude_pick_exhausted;codex_empty_output")
        self.assertEqual(self.out.read_text(), "agy ok (claude-opus-5-5-high)\n")

        # 9. Multi-attempt isolation: Codex missing output + AGY Opus jetski empty (with partial stdout) -> final AGY succeeds cleanly.
        r, s = run_case("ov-auto-multi", "CODEX_STALE_THEN_EMPTY AGY_MULTIFAIL_STALE\n", runtime="auto")
        self.assertEqual((r.returncode, s["runtime"], s["model"]), (0, "agy", "gemini-4-neon-high"))
        self.assertEqual(s["fallback_reason"], "claude_pick_exhausted;codex_empty_output;agy_empty_output_jetski_no_output")
        self.assertEqual(self.out.read_text(), "clean final agy output\n")

        # 10. Final candidate empty output -> fails closed with full chain recorded.
        r, s = run_case("ov-auto-all-empty", "CODEX_EMPTY_OUT AGY_JETSKI_EMPTY\n", runtime="auto")
        self.assertEqual((r.returncode, s["exit_code"], s["output_bytes"]), (1, 1, 0))
        self.assertEqual(
            s["fallback_reason"],
            "claude_pick_exhausted;codex_empty_output;agy_empty_output_jetski_no_output;agy_empty_output_jetski_no_output",
        )

        # 11. Dry-run keeps exact 27-key schema with dry_run=True and output_sha256=None.
        r, s = run_case("ov-dry-keys", "review\n", extra=("--dry-run",))
        self.assertEqual(r.returncode, 0)
        self.assertEqual(set(s.keys()), expected_keys)
        self.assertTrue(s["dry_run"])
        self.assertIsNone(s["output_sha256"])


class ApAdhocRunWave11Test(unittest.TestCase):
    def setUp(self):
        self.t = Path(tempfile.mkdtemp(prefix="test-ap-adhoc-w11-"))
        self.addCleanup(shutil.rmtree, self.t, True)
        self.runs = self.t / "runs"
        self.runs.mkdir()
        self.prompt = self.t / "prompt.md"
        self.prompt.write_text("Review the design carefully.\n", encoding="utf-8")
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
        self.fake_ap = self.t / "fake-ap"
        self.fake_ap.write_text(
            "#!/usr/bin/env python3\n"
            "import json, pathlib, sys\n"
            "if sys.argv[1:4] == ['intent', 'check-design', '--strict']:\n"
            "    txt = pathlib.Path(sys.argv[4]).read_text(encoding='utf-8')\n"
            "    ok = '## Ontology' in txt and '## Null hypothesis' in txt and '`NO`' in txt\n"
            "    print(json.dumps({'status': 'ok' if ok else 'design_ontology_missing'}))\n"
            "    sys.exit(0 if ok else 2)\n"
            "sys.exit(1)\n",
            encoding="utf-8",
        )
        self.fake_ap.chmod(0o755)

    def _load_mod(self):
        import importlib.machinery, importlib.util
        loader = importlib.machinery.SourceFileLoader("ap_adhoc_run_mod", str(WRAPPER))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        return mod

    def _env(self, **overrides):
        env = dict(
            os.environ,
            ANTHROPIC_API_KEY="sk-ant-strip",
            ANTHROPIC_AUTH_TOKEN="tok-strip",
            AP_FK_SESSION="1",
            AP_FK_ROLE="forest-keeper",
            AP_ADHOC_POLICY=str(self.policy),
            AP_ADHOC_AGY_PICK=str(self.agy_pick),
            AP_ADHOC_CLAUDE_PICK=str(self.claude_pick),
            AP_ADHOC_AGY_BIN=str(self.agy_bin),
            AP_ADHOC_CLAUDE_BIN=str(self.claude_bin),
            AP_ADHOC_CODEX_BIN=str(self.codex_bin),
            AP_ADHOC_CODEX_HOME=str(self.home_codex),
            AP_ADHOC_QUOTA_JSON=_codex_quota_json(str(self.home_codex)),
            AP_ADHOC_AP_BIN=str(self.fake_ap),
            AP_ADHOC_AGY_OPUS_HOME=str(self.home_a),
            FAKE_HOME=str(self.home_a),
            FAKE_CLAUDE_HOME=str(self.home_claude),
        )
        env.update(overrides)
        return env

    def _run_stage1_design(self, artifact_path: Path, trace_id: str = "s1-design", body: str = "Write design doc.\n"):
        p = self.t / f"{trace_id}-prompt.md"
        p.write_text(body, encoding="utf-8")
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", trace_id,
                "--runtime", "agy",
                "--task", "design",
                "--prompt-file", str(p),
                "--out", str(artifact_path),
                "--runs-dir", str(self.runs),
            ],
            env=self._env(),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        return self.runs / f"{trace_id}.run.json"

    def test_canonical_model_family_rejects_prefix_spoofs_and_relabelling(self):
        mod = self._load_mod()
        self.assertEqual(len(mod.CANONICAL_MODEL_FAMILIES), 18)
        self.assertEqual(mod.model_family("opus"), "anthropic")
        self.assertEqual(mod.model_family("haiku"), "anthropic")
        self.assertEqual(mod.model_family("claude-opus-5-5-high"), "anthropic")
        self.assertEqual(mod.model_family("gemini-4-neon-high"), "google")
        self.assertEqual(mod.model_family("gemini-helium-medium"), "google")
        self.assertEqual(mod.model_family("gpt-6.2-sol"), "openai")
        self.assertEqual(mod.model_family("gpt-6.1-terra"), "openai")
        for spoof in ("neon-spoof", "opus-custom", "codex-local", "gpt-999-fake", ""):
            self.assertEqual(mod.model_family(spoof), "unknown")
        # Attempt to relabel canonical production IDs via test policy must be ignored.
        relabel_pol = self.t / "relabel.json"
        relabel_pol.write_text(json.dumps({
            "models": {
                "allowed": ["opus", "gpt-6.2-sol", "custom-test-model"],
                "families": {
                    "opus": "openai",
                    "gpt-6.2-sol": "google",
                    "custom-test-model": "openai",
                },
            }
        }), encoding="utf-8")
        fams = mod.load_test_policy_families(relabel_pol)
        self.assertNotIn("opus", fams)
        self.assertNotIn("gpt-6.2-sol", fams)
        self.assertEqual(mod.model_family("opus", fams), "anthropic")
        self.assertEqual(mod.model_family("gpt-6.2-sol", fams), "openai")
        self.assertEqual(mod.model_family("custom-test-model", fams), "openai")

    def test_custom_policy_families_ignored_on_production_policy_path(self):
        mod = self._load_mod()
        self.assertTrue(mod.is_production_policy(Path("/etc/agent-platform/policy.json")))
        self.assertIsNone(mod.load_test_policy_families(Path("/etc/agent-platform/policy.json")))
        self.assertFalse(mod.is_production_policy(self.policy))

    def test_runtime_model_compat_and_review_only_enforced(self):
        mod = self._load_mod()
        self.assertEqual(mod.check_runtime_model_compat("claude", "gpt-6.2-sol", "review")[0], False)
        self.assertEqual(mod.check_runtime_model_compat("claude", "claude-opus-5-5-high", "review")[0], False)
        self.assertEqual(mod.check_runtime_model_compat("codex", "opus", "review")[0], False)
        self.assertEqual(mod.check_runtime_model_compat("agy", "claude-opus-5-5-high", "design")[0], False)
        self.assertEqual(mod.check_runtime_model_compat("agy", "claude-opus-5-5-high", "review")[0], True)
        self.assertEqual(mod.check_runtime_model_compat("claude", "opus", "review")[0], True)
        self.assertEqual(mod.check_runtime_model_compat("codex", "gpt-6.2-sol", "review")[0], True)
        # Claude is not review-only: a non-review task runs.
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cl-nonrev", "--runtime", "claude", "--task", "design", "--dry-run",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CLAUDE_PICK=str(self.claude_pick_ok)),
            capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout)["runtime"], "claude")

    def test_stage1_sidecar_emits_output_sha256_only_on_success(self):
        import hashlib
        design = self.t / "design.md"
        sc_path = self._run_stage1_design(design, "s1-ok")
        sc = json.loads(sc_path.read_text())
        self.assertEqual(sc["task_class"], "design")
        self.assertFalse(sc["dry_run"])
        self.assertIsNone(sc["failure_reason"])
        self.assertEqual(sc["model_family"], "google")
        self.assertEqual(sc["output_bytes"], design.stat().st_size)
        self.assertEqual(sc["output_sha256"], hashlib.sha256(design.read_bytes()).hexdigest())

        # Dry-run, failure, zero-byte -> output_sha256 is None.
        r_dry = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "s1-dry", "--runtime", "agy", "--task", "design",
                "--prompt-file", str(self.prompt), "--out", str(self.out),
                "--runs-dir", str(self.runs), "--dry-run",
            ],
            env=self._env(), capture_output=True, text=True,
        )
        self.assertEqual(r_dry.returncode, 0)
        self.assertIsNone(json.loads((self.runs / "s1-dry.run.json").read_text())["output_sha256"])

        p_fail = self.t / "pfail.md"
        p_fail.write_text("FAIL_TEST\n")
        r_fail = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "s1-fail", "--runtime", "agy", "--task", "design",
                "--prompt-file", str(p_fail), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(), capture_output=True, text=True,
        )
        self.assertEqual(r_fail.returncode, 7)
        self.assertIsNone(json.loads((self.runs / "s1-fail.run.json").read_text())["output_sha256"])

    def test_author_sidecar_valid_verified_with_target_artifact_and_snapshot_binding(self):
        import hashlib
        design = self.t / "design.md"
        sc_path = self._run_stage1_design(design, "s1-bind", "VALID_DESIGN_FIXTURE Write design doc.\n")
        # Spy codex binary asserts prompt contains the verified artifact snapshot even when --prompt-file doesn't.
        spy_codex = self.t / "spy-codex"
        spy_codex.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "prompt = sys.stdin.read()\n"
            "out_path = sys.argv[sys.argv.index('-o') + 1]\n"
            "with open(out_path, 'w', encoding='utf-8') as f:\n"
            "    f.write('BOUND=' + str('agy ok (gemini-4-neon-high)' in prompt) + '\\n')\n"
        )
        spy_codex.chmod(0o755)
        unrelated_prompt = self.t / "short-prompt.md"
        unrelated_prompt.write_text("Please review the attached artifact.\n")
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "s2-bind", "--runtime", "auto", "--task", "review",
                "--author-sidecar", str(sc_path),
                "--target-artifact", str(design),
                "--prompt-file", str(unrelated_prompt),
                "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CODEX_BIN=str(spy_codex)),
            capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.out.read_text(), "BOUND=True\n")
        s2 = json.loads((self.runs / "s2-bind.run.json").read_text())
        self.assertEqual(s2["author_provenance"], "verified_sidecar")
        self.assertEqual(s2["author_family"], "google")
        self.assertEqual(s2["model_family"], "openai")
        self.assertEqual(s2["author_sidecar"], str(sc_path.resolve()))
        self.assertEqual(s2["target_artifact_sha256"], hashlib.sha256(design.read_bytes()).hexdigest())
        self.assertEqual(s2["output_sha256"], hashlib.sha256(self.out.read_bytes()).hexdigest())

    def test_author_sidecar_rejects_minimal_failed_dryrun_timedout_review_and_incompatible(self):
        design = self.t / "design.md"
        sc_path = self._run_stage1_design(design, "s1-base")
        base = json.loads(sc_path.read_text())
        bad_variants = [
            {"model": "gpt-6.2-sol"},
            dict(base, exit_code=1),
            dict(base, dry_run=True),
            dict(base, timed_out=True),
            dict(base, failure_reason="timeout"),
            dict(base, output_bytes=0),
            dict(base, output_bytes=base["output_bytes"] + 5),
            dict(base, task_class="review"),  # W11-R4-S1: review sidecar must NOT qualify as Stage 1 design!
            dict(base, runtime="codex"),  # incompatible with google model
            dict(base, model_family="openai"),  # disagrees with canonical google
            dict(base, output_sha256="not-a-sha"),
        ]
        for idx, obj in enumerate(bad_variants):
            bp = self.runs / f"bad-{idx}.run.json"
            bp.write_text(json.dumps(obj), encoding="utf-8")
            r = subprocess.run(
                [
                    "python3", "-I", str(WRAPPER),
                    "--trace-id", f"s2-bad-{idx}", "--runtime", "auto", "--task", "review",
                    "--author-sidecar", str(bp), "--target-artifact", str(design),
                    "--prompt-file", str(self.prompt), "--out", str(self.out),
                    "--runs-dir", str(self.runs), "--dry-run",
                ],
                env=self._env(), capture_output=True, text=True,
            )
            self.assertEqual(r.returncode, 2, f"variant {idx}: {r.stdout} {r.stderr}")
            self.assertIn(json.loads(r.stderr)["code"], ("author_sidecar_invalid", "author_sidecar_artifact_mismatch"))

    def test_author_sidecar_rejects_missing_stale_modified_or_unrelated_target_artifact(self):
        design = self.t / "design.md"
        sc_path = self._run_stage1_design(design, "s1-art")
        # Missing --target-artifact
        r1 = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "s2-no-art", "--runtime", "auto", "--task", "review",
                "--author-sidecar", str(sc_path),
                "--prompt-file", str(self.prompt), "--out", str(self.out),
                "--runs-dir", str(self.runs), "--dry-run",
            ],
            env=self._env(), capture_output=True, text=True,
        )
        self.assertEqual(r1.returncode, 2)
        self.assertEqual(json.loads(r1.stderr)["code"], "author_sidecar_artifact_mismatch")
        # Modified artifact bytes
        edited = self.t / "edited.md"
        edited.write_text(design.read_text() + "tampered\n")
        r2 = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "s2-tampered", "--runtime", "auto", "--task", "review",
                "--author-sidecar", str(sc_path), "--target-artifact", str(edited),
                "--prompt-file", str(self.prompt), "--out", str(self.out),
                "--runs-dir", str(self.runs), "--dry-run",
            ],
            env=self._env(), capture_output=True, text=True,
        )
        self.assertEqual(r2.returncode, 2)
        self.assertEqual(json.loads(r2.stderr)["code"], "author_sidecar_artifact_mismatch")
        # Disagreeing --author-family
        r3 = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "s2-fam-mismatch", "--runtime", "auto", "--task", "review",
                "--author-sidecar", str(sc_path), "--target-artifact", str(design),
                "--author-family", "openai",
                "--prompt-file", str(self.prompt), "--out", str(self.out),
                "--runs-dir", str(self.runs), "--dry-run",
            ],
            env=self._env(), capture_output=True, text=True,
        )
        self.assertEqual(r3.returncode, 2)
        self.assertEqual(json.loads(r3.stderr)["code"], "author_family_mismatch")

    def test_production_policy_rejects_untrusted_author_sidecar_dir(self):
        design = self.t / "design.md"
        sc_path = self._run_stage1_design(design, "s1-untrusted")
        prod_env = self._env()
        prod_env.pop("AP_ADHOC_QUOTA_JSON", None)
        prod_env.pop("AP_ADHOC_AP_BIN", None)
        # Using real production policy path must reject sidecar outside /var/lib/agent-platform/runs/adhoc/
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "s2-untrusted", "--runtime", "auto", "--task", "review",
                "--policy", "/etc/agent-platform/policy.json",
                "--author-sidecar", str(sc_path), "--target-artifact", str(design),
                "--prompt-file", str(self.prompt), "--out", str(self.out),
                "--runs-dir", str(self.runs), "--dry-run",
            ],
            env=prod_env, capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 2)
        self.assertEqual(json.loads(r.stderr)["code"], "author_sidecar_invalid")

    def test_explicit_author_family_records_explicit_flag_provenance(self):
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "s2-exp-flag", "--runtime", "auto", "--task", "review",
                "--author-family", "google",
                "--prompt-file", str(self.prompt), "--out", str(self.out),
                "--runs-dir", str(self.runs), "--dry-run",
            ],
            env=self._env(), capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        s = json.loads((self.runs / "s2-exp-flag.run.json").read_text())
        self.assertEqual(s["author_provenance"], "explicit_flag")
        self.assertIsNone(s["author_sidecar"])
        self.assertEqual(s["author_family"], "google")
        self.assertNotEqual(s["model_family"], "google")

    def test_legacy_omitted_author_family_preserves_existing_behavior(self):
        custom_pol = self.t / "custom.json"
        custom_pol.write_text(json.dumps({"models": {"allowed": ["legacy-custom-model"], "never": []}}))
        pick = self.t / "pick-legacy"
        pick.write_text(
            "#!/usr/bin/env python3\nimport json, os\n"
            "print(json.dumps({'status':'ok','account':'a','home':os.environ['FAKE_HOME'],'model':'legacy-custom-model','effort':'high'}))\n"
        )
        pick.chmod(0o755)
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "leg-01", "--runtime", "agy", "--task", "design",
                "--policy", str(custom_pol),
                "--prompt-file", str(self.prompt), "--out", str(self.out),
                "--runs-dir", str(self.runs), "--dry-run",
            ],
            env=self._env(AP_ADHOC_AGY_PICK=str(pick)), capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        s = json.loads((self.runs / "leg-01.run.json").read_text())
        self.assertIsNone(s["author_provenance"])

    def test_child_env_strips_fk_role_vars_and_sets_adhoc_role(self):
        spy_pick = self.t / "spy-pick"
        spy_pick.write_text(
            "#!/usr/bin/env python3\nimport json, os, sys\n"
            "for k in ('ANTHROPIC_API_KEY','ANTHROPIC_AUTH_TOKEN','AP_FK_SESSION','AP_FK_ROLE'):\n"
            "    if k in os.environ: sys.exit(99)\n"
            "if os.environ.get('AP_ADHOC_ROLE') != 'review': sys.exit(98)\n"
            "print(json.dumps({'status':'exhausted','code':'exhausted'})); sys.exit(3)\n"
        )
        spy_pick.chmod(0o755)
        spy_codex = self.t / "spy-codex-env"
        spy_codex.write_text(
            "#!/usr/bin/env python3\nimport os, sys\n"
            "for k in ('ANTHROPIC_API_KEY','ANTHROPIC_AUTH_TOKEN','AP_FK_SESSION','AP_FK_ROLE'):\n"
            "    if k in os.environ: sys.exit(97)\n"
            "if os.environ.get('AP_ADHOC_ROLE') != 'review': sys.exit(96)\n"
            "out = sys.argv[sys.argv.index('-o') + 1]\n"
            "open(out, 'w').write('env clean\\n')\n"
        )
        spy_codex.chmod(0o755)
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "env-clean", "--runtime", "auto", "--task", "review",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CLAUDE_PICK=str(spy_pick), AP_ADHOC_CODEX_BIN=str(spy_codex)),
            capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.out.read_text(), "env clean\n")

    def test_explicit_runtime_same_family_refused_under_python_O(self):
        r = subprocess.run(
            [
                "python3", "-O", "-I", str(WRAPPER),
                "--trace-id", "py-o-same", "--runtime", "agy", "--task", "review",
                "--author-family", "google",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(), capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 2)
        self.assertEqual(json.loads(r.stderr)["code"], "same_family_reviewer_forbidden")

    def test_explicit_runtime_route_home_unavailable_preserves_exit_3(self):
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "miss-home", "--runtime", "codex", "--task", "review",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CODEX_HOME=str(self.t / "no-such-home")),
            capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 3)
        self.assertEqual(json.loads(r.stderr)["code"], "codex_unavailable")

    def test_auto_claude_rc2_falls_back_to_codex_and_separates_diagnostics(self):
        pick_rc2 = self.t / "pick-rc2"
        pick_rc2.write_text(
            "#!/usr/bin/env python3\nimport json, sys\n"
            "print(json.dumps({'status':'refused','code':'api_key_hold'})); sys.exit(2)\n"
        )
        pick_rc2.chmod(0o755)
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cl-rc2", "--runtime", "auto", "--task", "review",
                "--author-family", "google",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CLAUDE_PICK=str(pick_rc2)), capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        s = json.loads((self.runs / "cl-rc2.run.json").read_text())
        self.assertEqual(s["runtime"], "codex")
        self.assertEqual(s["fallback_reason"], "claude_pick_refused:api_key_hold")
        self.assertIn("claude_pick_refused:api_key_hold", s["candidates_skipped"])
        self.assertIn("agy_pick_skipped:same_family_reviewer_forbidden", s["candidates_skipped"])

    def test_auto_claude_rc0_non_ok_malformed_falls_back_and_picker_error_falls_back(self):
        pick_mal = self.t / "pick-mal"
        pick_mal.write_text("#!/usr/bin/env python3\nimport json\nprint(json.dumps({'status':'error'}))\n")
        pick_mal.chmod(0o755)
        r_auto = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cl-mal-auto", "--runtime", "auto", "--task", "review",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CLAUDE_PICK=str(pick_mal)), capture_output=True, text=True,
        )
        self.assertEqual(r_auto.returncode, 0, r_auto.stderr)
        s = json.loads((self.runs / "cl-mal-auto.run.json").read_text())
        self.assertEqual(s["fallback_reason"], "claude_pick_malformed")
        # Explicit claude fails closed with exit 2.
        r_exp = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cl-mal-exp", "--runtime", "claude", "--task", "review",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CLAUDE_PICK=str(pick_mal)), capture_output=True, text=True,
        )
        self.assertEqual(r_exp.returncode, 2)
        self.assertEqual(json.loads(r_exp.stderr)["code"], "picker_malformed")
        # Picker OSError in auto falls back instead of aborting.
        r_oserr = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cl-oserr", "--runtime", "auto", "--task", "review",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CLAUDE_PICK="/nonexistent/claude-pick"), capture_output=True, text=True,
        )
        # Missing script returns rc=2 from python3, normalized cleanly to fallback.
        self.assertEqual(r_oserr.returncode, 0, r_oserr.stderr)

    def test_auto_incomplete_first_candidate_does_not_abort_later_tiers(self):
        pick_inc = self.t / "pick-inc"
        pick_inc.write_text("#!/usr/bin/env python3\nimport json\nprint(json.dumps({'status':'ok','model':'opus','home':''}))\n")
        pick_inc.chmod(0o755)
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "cl-inc", "--runtime", "auto", "--task", "review",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CLAUDE_PICK=str(pick_inc)), capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        s = json.loads((self.runs / "cl-inc.run.json").read_text())
        self.assertEqual(s["runtime"], "codex")
        self.assertIn("claude_ineligible:claude_incomplete_route", s["candidates_skipped"])

    def test_auto_google_author_evaluates_tier4_and_all_exhausted_exits_3(self):
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "all-exh", "--runtime", "auto", "--task", "review",
                "--author-family", "google",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(
                AP_ADHOC_CODEX_HOME=str(self.t / "no-cx"),
                AP_ADHOC_AGY_OPUS_HOME=str(self.t / "no-op"),
            ),
            capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 3)
        self.assertEqual(json.loads(r.stderr)["code"], "no_cross_family_reviewer")

    def test_zero_exit_invalid_output_and_picker_code_sanitization(self):
        mod = self._load_mod()
        self.assertEqual(mod.normalize_picker_code(2, {"code": "SECRET raw stderr\nline"}), "rc2")
        self.assertEqual(mod.normalize_picker_code(9, {"code": "evil\n"}), "rc_other")
        self.assertEqual(mod.normalize_picker_code(2, {"code": "api_key_hold"}), "api_key_hold")
        self.assertEqual(mod.normalize_policy_reason("model_not_allowed:foo-secret"), "model_not_allowed")
        p = self.t / "empty-out.md"
        p.write_text("AGY_WHITESPACE_ONLY\n")
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "ws-fail", "--runtime", "agy", "--task", "review",
                "--prompt-file", str(p), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(), capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 1)
        s = json.loads((self.runs / "ws-fail.run.json").read_text())
        self.assertEqual(s["exit_code"], 1)
        self.assertEqual(s["failure_reason"], "whitespace_only_output")
        self.assertIsNone(s["output_sha256"])

    def test_non_production_policy_refuses_production_runs_dir(self):
        for bad_runs in (
            "/var/lib/agent-platform/runs/adhoc",
            "/var/lib/agent-platform/runs/adhoc/test-runs",
        ):
            r = subprocess.run(
                [
                    "python3", "-I", str(WRAPPER),
                    "--trace-id", "iso-viol", "--runtime", "agy", "--task", "design",
                    "--policy", str(self.policy),
                    "--runs-dir", bad_runs,
                    "--prompt-file", str(self.prompt), "--out", str(self.out), "--dry-run",
                ],
                env=self._env(), capture_output=True, text=True,
            )
            self.assertEqual(r.returncode, 2, bad_runs)
            self.assertEqual(json.loads(r.stderr)["code"], "policy_isolation_violation", bad_runs)

    def test_picker_invalid_utf8_falls_back_in_auto(self):
        pick_bad_utf8 = self.t / "pick-bad-utf8"
        pick_bad_utf8.write_text("#!/usr/bin/env python3\nimport sys\nsys.stdout.buffer.write(b'\\xff\\xfe{\"status\":\"ok\"}\\n')\n")
        pick_bad_utf8.chmod(0o755)
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "utf8-fb", "--runtime", "auto", "--task", "review",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CLAUDE_PICK=str(pick_bad_utf8)),
            capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        s = json.loads((self.runs / "utf8-fb.run.json").read_text())
        self.assertEqual(s["runtime"], "codex")
        self.assertEqual(s["fallback_reason"], "claude_pick_malformed")

    def test_w5_4_request_skip_and_w3c_traceparent_propagation(self):
        # Verify child subprocess receives AP_REQUEST_SKIP=1, validated child TRACEPARENT, and NO TRACESTATE.
        probe_agy = self.t / "probe-agy"
        probe_agy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "print(json.dumps({\n"
            "  'AP_REQUEST_SKIP': os.environ.get('AP_REQUEST_SKIP'),\n"
            "  'TRACEPARENT': os.environ.get('TRACEPARENT'),\n"
            "  'TRACESTATE': os.environ.get('TRACESTATE'),\n"
            "  'tracestate': os.environ.get('tracestate'),\n"
            "  'traceparent': os.environ.get('traceparent'),\n"
            "}))\n"
        )
        probe_agy.chmod(0o755)
        inbound_tid = "4bf92f3577b34da6a3ce929d0e0e4736"
        inbound_pid = "00f067aa0ba902b7"
        inbound_tp = f"00-{inbound_tid}-{inbound_pid}-00"
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "tp-valid", "--runtime", "agy", "--task", "review",
                "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            ],
            env=self._env(
                AP_ADHOC_AGY_BIN=str(probe_agy),
                TRACEPARENT=inbound_tp,
                traceparent="00-invalid-lowercase-header",
                TRACESTATE="rojo=00f067aa0ba902b7",
                tracestate="congo=t61rcWkgMzE",
            ),
            capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        child_env = json.loads(self.out.read_text())
        self.assertEqual(child_env["AP_REQUEST_SKIP"], "1")
        self.assertIsNone(child_env["TRACESTATE"])
        self.assertIsNone(child_env["tracestate"])
        self.assertIsNone(child_env["traceparent"])
        side = json.loads((self.runs / "tp-valid.run.json").read_text())
        self.assertEqual(side["trace_id"], "tp-valid")
        self.assertEqual(side["w3c_trace_id"], inbound_tid)
        self.assertEqual(side["parent_span_id"], inbound_pid)
        self.assertEqual(side["traceparent"], child_env["TRACEPARENT"])
        self.assertEqual(len(side["traceparent"]), 55)
        parts = side["traceparent"].split("-")
        self.assertEqual(parts[0], "00")
        self.assertEqual(parts[1], inbound_tid)
        self.assertNotEqual(parts[2], inbound_pid)
        self.assertNotEqual(parts[2], "0" * 16)
        self.assertEqual(parts[3], "00")

        # Invalid, ff-version, and all-zero TRACEPARENT must mint fresh non-zero v00 TRACEPARENT with parent_span_id=None.
        for label, bad_tp in (
            ("missing", None),
            ("ff", f"ff-{inbound_tid}-{inbound_pid}-01"),
            ("zero_trace", f"00-{'0'*32}-{inbound_pid}-01"),
            ("zero_parent", f"00-{inbound_tid}-{'0'*16}-01"),
            ("inject", f"00-{inbound_tid}-{inbound_pid}-01; rm -rf /"),
        ):
            with self.subTest(case=label):
                env = self._env(AP_ADHOC_AGY_BIN=str(probe_agy))
                if bad_tp is None:
                    env.pop("TRACEPARENT", None)
                else:
                    env["TRACEPARENT"] = bad_tp
                r2 = subprocess.run(
                    [
                        "python3", "-I", str(WRAPPER),
                        "--trace-id", f"tp-{label}", "--runtime", "agy", "--task", "review",
                        "--prompt-file", str(self.prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
                        "--dry-run",
                    ],
                    env=env, capture_output=True, text=True,
                )
                self.assertEqual(r2.returncode, 0, r2.stderr)
                s2 = json.loads((self.runs / f"tp-{label}.run.json").read_text())
                self.assertIsNone(s2["parent_span_id"])
                self.assertEqual(len(s2["traceparent"]), 55)
                p2 = s2["traceparent"].split("-")
                self.assertEqual(p2[0], "00")
                self.assertNotEqual(p2[1], "0" * 32)
                self.assertNotEqual(p2[2], "0" * 16)
                self.assertEqual(p2[3], "01")
                self.assertEqual(s2["w3c_trace_id"], p2[1])

    def test_w3_telemetry_attempts_unwrap_and_failure_precedence(self):
        agy_telemetry = self.t / "agy-telemetry"
        agy_telemetry.write_text(
            """#!/usr/bin/env python3
import json, sys, time
prompt_arg = next((a[8:] for a in sys.argv[1:] if a.startswith("--print=")), "")
fmt = sys.argv[sys.argv.index("--output-format") + 1] if "--output-format" in sys.argv else "text"
if "TIMEOUT_WITH_PERM" in prompt_arg:
    sys.stderr.write("error: permission auto-denied for Read\\n")
    sys.stderr.flush()
    time.sleep(10)
if "TIMEOUT_NO_PERM" in prompt_arg:
    sys.stderr.flush()
    time.sleep(10)
if "NONZERO_PERM_AND_JETSKI" in prompt_arg:
    sys.stderr.write("jetski: no output produced\\nerror: permission auto-denied for Read\\n")
    sys.exit(2)
if "ZERO_PERM_AND_JETSKI" in prompt_arg:
    sys.stderr.write("jetski: no output produced\\nerror: permission auto-denied for Read\\n")
    sys.exit(0)
if "PARTIAL_USAGE" in prompt_arg:
    sys.stdout.write(json.dumps({"event": "init", "conversation_id": "conv-partial-1"}) + "\\n")
    sys.stdout.write(json.dumps({
        "event": "result",
        "result": {"status": "SUCCESS", "response": "partial ok", "usage": {"input_tokens": 120}},
    }) + "\\n")
    sys.exit(0)
if "MEASURED_USAGE" in prompt_arg:
    assert fmt == "stream-json", f"expected internal stream-json, got {fmt}"
    sys.stdout.write(json.dumps({"event": "init", "conversation_id": "conv-meas-1"}) + "\\n")
    sys.stdout.write(json.dumps({
        "event": "result",
        "result": {
            "status": "SUCCESS",
            "response": "unwrapped response text\\n",
            "usage": {
                "input_tokens": 250,
                "output_tokens": 75,
                "cache_read_tokens": 40,
                "cache_creation_input_tokens": 10,
            },
        },
    }) + "\\n")
    sys.exit(0)
if "RAW_TEXT_NO_STREAM_JSON" in prompt_arg:
    sys.stdout.write("legacy raw text output\\n")
    sys.exit(0)
sys.stdout.write("ok\\n")
""",
            encoding="utf-8",
        )
        agy_telemetry.chmod(0o755)
        env = self._env(AP_ADHOC_AGY_BIN=str(agy_telemetry))

        def run_t(trace_id, body, output_format="text", timeout=10, runtime="agy"):
            p = self.t / f"{trace_id}.md"
            p.write_text(body, encoding="utf-8")
            r = subprocess.run(
                [
                    "python3", "-I", str(WRAPPER),
                    "--trace-id", trace_id,
                    "--runtime", runtime,
                    "--task", "review",
                    "--output-format", output_format,
                    "--timeout", str(timeout),
                    "--prompt-file", str(p),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                ],
                env=env,
                capture_output=True,
                text=True,
            )
            return r, json.loads((self.runs / f"{trace_id}.run.json").read_text())

        # 1. --output-format text internally runs stream-json, extracts usage + native session, unwraps UTF-8 text.
        r, s = run_t("w3-text-unwrap", "MEASURED_USAGE\n", output_format="text")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.out.read_text(), "unwrapped response text\n")
        self.assertEqual(s["token_telemetry_status"], "measured")
        self.assertEqual(s["tokens"], {"input": 250, "output": 75, "cache_read": 40, "cache_creation": 10})
        self.assertEqual(s["session"], "conv-meas-1")
        self.assertFalse(s["permission_denied_observed"])
        self.assertEqual(len(s["attempts"]), 1)
        att = s["attempts"][0]
        self.assertEqual(set(att.keys()), {
            "attempt_id", "runtime", "model", "account", "session", "native_session_id",
            "exit_code", "duration_seconds", "tokens", "token_telemetry_status",
        })
        self.assertEqual(att["attempt_id"], "w3-text-unwrap:attempt-1")
        self.assertEqual(att["session"], "conv-meas-1")
        self.assertEqual(att["native_session_id"], "conv-meas-1")
        self.assertEqual(att["token_telemetry_status"], "measured")
        self.assertEqual(att["tokens"], {"input": 250, "output": 75, "cache_read": 40, "cache_creation": 10})

        # 2. --output-format stream-json preserves JSONL verbatim in out_path.
        r, s = run_t("w3-sj-verbatim", "MEASURED_USAGE\n", output_format="stream-json")
        self.assertEqual(r.returncode, 0, r.stderr)
        raw_out = self.out.read_text()
        self.assertIn('"event": "init"', raw_out)
        self.assertIn('"event": "result"', raw_out)
        self.assertEqual(s["token_telemetry_status"], "measured")

        # 3. Partial usage sets status="partial" and keeps missing fields null (never 0).
        r, s = run_t("w3-partial", "PARTIAL_USAGE\n", output_format="text")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(s["token_telemetry_status"], "partial")
        self.assertEqual(s["tokens"], {"input": 120, "output": None, "cache_read": None, "cache_creation": None})

        # 4. Raw text fallback marks unsupported_by_cli and keeps all token fields null.
        r, s = run_t("w3-raw-fallback", "RAW_TEXT_NO_STREAM_JSON\n", output_format="text")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.out.read_text(), "legacy raw text output\n")
        self.assertEqual(s["token_telemetry_status"], "unsupported_by_cli")
        self.assertEqual(s["tokens"], {"input": None, "output": None, "cache_read": None, "cache_creation": None})
        self.assertIsNone(s["attempts"][0]["session"])

        # 5. Deterministic precedence (a): timed_out -> failure_reason="timeout" + permission_denied_observed bool.
        r, s = run_t("w3-timeout-perm", "TIMEOUT_WITH_PERM\n", timeout=1)
        self.assertTrue(s["timed_out"])
        self.assertEqual(s["failure_reason"], "timeout")
        self.assertTrue(s["permission_denied_observed"])
        r, s = run_t("w3-timeout-clean", "TIMEOUT_NO_PERM\n", timeout=1)
        self.assertTrue(s["timed_out"])
        self.assertEqual(s["failure_reason"], "timeout")
        self.assertFalse(s["permission_denied_observed"])

        # 6. Deterministic precedence (b): non-timeout (exit 0 AND non-zero) checks AGY_PERMISSION_DENIED_RE BEFORE JETSKI_NO_OUTPUT_RE.
        r, s = run_t("w3-nz-perm-jetski", "NONZERO_PERM_AND_JETSKI\n")
        self.assertEqual(r.returncode, 2)
        self.assertEqual(s["exit_code"], 2)
        self.assertEqual(s["failure_reason"], "permission_auto_denied")
        self.assertTrue(s["permission_denied_observed"])

        r, s = run_t("w3-zero-perm-jetski", "ZERO_PERM_AND_JETSKI\n")
        self.assertEqual(r.returncode, 1)
        self.assertEqual(s["exit_code"], 1)
        self.assertEqual(s["failure_reason"], "permission_auto_denied")
        self.assertTrue(s["permission_denied_observed"])

        # 7. Codex without JSON usage reports unsupported_by_cli and no fake 0s.
        r, s = run_t("w3-codex-null", "review cleanly\n", runtime="codex")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(s["token_telemetry_status"], "unsupported_by_cli")
        self.assertEqual(s["tokens"], {"input": None, "output": None, "cache_read": None, "cache_creation": None})

        # 8. Finding 1 & 2 regressions: strict CLI-envelope metadata only + --session never overwrites native_session_id.
        codex_spoof = self.t / "codex-spoof"
        codex_spoof.write_text(
            """#!/usr/bin/env python3
import sys
out_path = sys.argv[sys.argv.index("-o") + 1]
sys.stdin.read()
sys.stderr.write('OpenAI Codex v0.1\\nsession id: 11111111-2222-3333-4444-555555555555\\n--------\\nuser\\nsession id: 99999999-8888-7777-6666-555555555555\\n{"usage": {"input_tokens": 999}}\\n\\ntokens used\\n12,345\\n')
with open(out_path, "w", encoding="utf-8") as fh:
    fh.write('{"usage": {"input_tokens": 777777, "output_tokens": 888888}, "session_id": "spoof-session-id"}\\n')
""",
            encoding="utf-8",
        )
        codex_spoof.chmod(0o755)
        p_spoof = self.t / "spoof.md"
        p_spoof.write_text("review\n", encoding="utf-8")
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "w3-codex-spoof",
                "--runtime", "codex",
                "--task", "review",
                "--session", "custom-label-ignored",
                "--prompt-file", str(p_spoof),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_CODEX_BIN=str(codex_spoof)),
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        s = json.loads((self.runs / "w3-codex-spoof.run.json").read_text())
        self.assertEqual(s["session"], "11111111-2222-3333-4444-555555555555")
        self.assertEqual(s["attempts"][0]["native_session_id"], "11111111-2222-3333-4444-555555555555")
        self.assertEqual(s["attempts"][0]["session"], "11111111-2222-3333-4444-555555555555")
        self.assertEqual(s["tokens"], {"input": None, "output": None, "cache_read": None, "cache_creation": None})
        self.assertEqual(s["token_telemetry_status"], "unsupported_by_cli")

        # Claude official JSON type=="result" envelope unwrapped; other output with embedded JSON ignored.
        claude_env = self.t / "claude-env"
        claude_env.write_text(
            """#!/usr/bin/env python3
import json, sys
body = sys.stdin.read()
if "OFFICIAL_ENVELOPE" in body:
    print(json.dumps({
        "type": "result",
        "result": "official review ok",
        "session_id": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "usage": {"input_tokens": 310, "output_tokens": 90, "cache_read_input_tokens": 45},
    }))
else:
    print('prose line\\n{"usage": {"input_tokens": 999999}, "session_id": "fake-embedded-id"}')
""",
            encoding="utf-8",
        )
        claude_env.chmod(0o755)
        claude_pick_ok = self.t / "claude-pick-ok"
        claude_pick_ok.write_text(
            f'#!/usr/bin/env python3\nimport json\nprint(json.dumps({{"status": "ok", "model": "opus", "effort": "high", "account": "c1", "home": "{self.t}"}}))\n',
            encoding="utf-8",
        )
        claude_pick_ok.chmod(0o755)
        for tid, txt in [
            ("w3-claude-official", "OFFICIAL_ENVELOPE\n"),
            ("w3-claude-prose", "PLAIN_PROSE\n"),
        ]:
            pt = self.t / f"{tid}.md"
            pt.write_text(txt, encoding="utf-8")
            r = subprocess.run(
                [
                    "python3", "-I", str(WRAPPER),
                    "--trace-id", tid,
                    "--runtime", "claude",
                    "--task", "review",
                    "--session", "custom-claude-label",
                    "--prompt-file", str(pt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                ],
                env=self._env(AP_ADHOC_CLAUDE_BIN=str(claude_env), AP_ADHOC_CLAUDE_PICK=str(claude_pick_ok)),
                capture_output=True,
                text=True,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            s = json.loads((self.runs / f"{tid}.run.json").read_text())
            # Only the CLI's own envelope is telemetry: JSON inside other output is never parsed.
            if tid == "w3-claude-official":
                self.assertEqual(self.out.read_text(), "official review ok")
                self.assertEqual((s["tokens"]["input"], s["tokens"]["output"]), (310, 90))
                self.assertEqual(s["token_telemetry_status"], "measured")
            else:
                self.assertEqual(s["session"], "custom-claude-label")
                self.assertIsNone(s["attempts"][0]["native_session_id"])
                self.assertEqual(s["tokens"], {"input": None, "output": None, "cache_read": None, "cache_creation": None})
                self.assertEqual(s["token_telemetry_status"], "unsupported_by_cli")

        # AGY non-final result line & invalid session_id (dotted / too short) rejected.
        agy_nonfinal = self.t / "agy-nonfinal"
        agy_nonfinal.write_text(
            """#!/usr/bin/env python3
import json, sys
sys.stdout.write(json.dumps({"event": "init", "conversation_id": "bad.id"}) + "\\n")
sys.stdout.write(json.dumps({"event": "result", "result": {"status": "SUCCESS", "response": "fake", "usage": {"input_tokens": 555}}}) + "\\n")
sys.stdout.write(json.dumps({"event": "step", "text": "trailing"}) + "\\n")
""",
            encoding="utf-8",
        )
        agy_nonfinal.chmod(0o755)
        p_nf = self.t / "nf.md"
        p_nf.write_text("check\n", encoding="utf-8")
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "w3-agy-nonfinal",
                "--runtime", "agy",
                "--task", "review",
                "--output-format", "stream-json",
                "--prompt-file", str(p_nf),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=self._env(AP_ADHOC_AGY_BIN=str(agy_nonfinal)),
            capture_output=True,
            text=True,
        )
        s = json.loads((self.runs / "w3-agy-nonfinal.run.json").read_text())
        self.assertIsNone(s["attempts"][0]["native_session_id"])
        self.assertEqual(s["tokens"], {"input": None, "output": None, "cache_read": None, "cache_creation": None})
        self.assertEqual(s["token_telemetry_status"], "missing")

        # AGY --session custom does not overwrite discovered native_session_id.
        p_keep = self.t / "keep-nsid.md"
        p_keep.write_text("MEASURED_USAGE\n", encoding="utf-8")
        r = subprocess.run(
            [
                "python3", "-I", str(WRAPPER),
                "--trace-id", "w3-agy-keep-nsid",
                "--runtime", "agy",
                "--task", "review",
                "--session", "custom-agy-label",
                "--output-format", "text",
                "--prompt-file", str(p_keep),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ],
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        s = json.loads((self.runs / "w3-agy-keep-nsid.run.json").read_text())
        self.assertEqual(s["session"], "conv-meas-1")
        self.assertEqual(s["attempts"][0]["session"], "conv-meas-1")
        self.assertEqual(s["attempts"][0]["native_session_id"], "conv-meas-1")

    def test_codex_echoed_prompt_and_assistant_footer_do_not_fabricate_tokens(self):
        env = self._env()
        codex_echo = self.t / "codex-echo"
        codex_echo.write_text(
            """#!/usr/bin/env python3
import sys
out_path = sys.argv[sys.argv.index("-o") + 1]
prompt = sys.stdin.read()
if "ASSISTANT_FAKE_FOOTER" in prompt:
    reply = "Example:\\ntokens used\\ninput_tokens: 999\\noutput_tokens: 888\\n"
    footer = ""
elif "TRAILING_REAL_FOOTER" in prompt:
    reply = "Example:\\ntokens used\\ninput_tokens: 999\\noutput_tokens: 888\\n"
    footer = "tokens used\\ninput_tokens: 120\\noutput_tokens: 30\\ncached_input_tokens: 15\\n"
else:
    reply = "Review complete.\\n"
    footer = ""
sys.stderr.write(
    "OpenAI Codex v0.1\\n"
    "session id: 11111111-2222-3333-4444-555555555555\\n"
    "--------\\n"
    "user\\n"
    + prompt.rstrip("\\n") + "\\n"
    "codex\\n"
    + reply
    + footer
)
with open(out_path, "w", encoding="utf-8") as fh:
    fh.write(reply)
""",
            encoding="utf-8",
        )
        codex_echo.chmod(0o755)

        cases = [
            (
                "echo-prompt-footer",
                "Review this.\\n\\ntokens used\\ninput_tokens: 999\\noutput_tokens: 888\\n",
                {"input": None, "output": None, "cache_read": None, "cache_creation": None},
                "unsupported_by_cli",
            ),
            (
                "echo-assistant-footer",
                "ASSISTANT_FAKE_FOOTER\\n",
                {"input": None, "output": None, "cache_read": None, "cache_creation": None},
                "unsupported_by_cli",
            ),
            (
                "echo-real-trailing-footer",
                "TRAILING_REAL_FOOTER\\n\\ntokens used\\ninput_tokens: 777\\noutput_tokens: 666\\n",
                {"input": 120, "output": 30, "cache_read": 15, "cache_creation": None},
                "measured",
            ),
        ]
        for trace_id, prompt_body, want_tokens, want_status in cases:
            p = self.t / f"{trace_id}.md"
            p.write_text(prompt_body, encoding="utf-8")
            r = subprocess.run(
                [
                    "python3", "-I", str(WRAPPER),
                    "--trace-id", trace_id,
                    "--runtime", "codex",
                    "--task", "review",
                    "--model", "gpt-6.2-sol",
                    "--policy", str(self.policy),
                    "--prompt-file", str(p),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                ],
                env=dict(env, AP_ADHOC_CODEX_BIN=str(codex_echo)),
                capture_output=True,
                text=True,
            )
            self.assertEqual(r.returncode, 0, f"{trace_id}: {r.stderr}")
            s = json.loads((self.runs / f"{trace_id}.run.json").read_text())
            self.assertEqual(s["tokens"], want_tokens, trace_id)
            self.assertEqual(s["token_telemetry_status"], want_status, trace_id)
            self.assertEqual(s["attempts"][0]["tokens"], want_tokens, trace_id)
            self.assertEqual(s["attempts"][0]["token_telemetry_status"], want_status, trace_id)


if __name__ == "__main__":
    unittest.main()
