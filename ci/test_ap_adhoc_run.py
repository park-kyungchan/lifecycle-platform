#!/usr/bin/env python3
"""Hermetic unit tests for scripts/ap-adhoc-run prompt assembly and guards."""
from __future__ import annotations

from datetime import datetime, timedelta, timezone
import hashlib
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
WRAPPER = ROOT / "scripts" / "ap-adhoc-run"

POLICY_JSON = {
    "models": {
        "allowed": ["opus", "gpt-6.2-sol", "claude-opus-5-5-high", "gemini-4-neon-high"],
        "never": ["*-xhigh", "*-contributor"],
    }
}

LEGACY_SIDECAR_KEYS = frozenset({
    "trace_id", "traceparent", "w3c_trace_id", "parent_span_id",
    "task_class", "lane", "runtime", "role", "model", "model_family", "effort",
    "account", "session", "started_at", "ended_at", "duration_seconds",
    "exit_code", "timed_out", "dry_run", "failure_reason", "output_bytes", "output_sha256",
    "output_path", "log_path", "author_family", "author_provenance", "author_sidecar",
    "target_artifact_sha256", "candidates_skipped", "fallback_reason",
})

ADDITIVE_SIDECAR_KEYS = frozenset({
    "prompt_bytes",
    "permission_denied_observed",
    "model_downgraded",
    "research_prompt_applied",
    "tokens",
    "token_telemetry_status",
    "attempts",
    "design_key",
    "lead_decision",
    "cost_usd",
})

FAKE_AGY_PICK = """#!/usr/bin/env python3
import json, os
print(json.dumps({
    "status": "ok",
    "account": "a",
    "home": os.environ["FAKE_HOME"],
    "model": "gemini-4-neon-high",
    "effort": "high",
}))
"""

FAKE_CODEX_PICK = """#!/usr/bin/env python3
import json, os
print(json.dumps({
    "status": "ok",
    "account": ".codex",
    "home": os.environ["FAKE_CODEX_HOME"],
    "model": "gpt-6.2-sol",
    "effort": "high",
}))
"""

SPY_AGY_BIN = """#!/usr/bin/env python3
import json, os, sys
prompt_arg = next((a[8:] for a in sys.argv[1:] if a.startswith("--print=")), "")
capture = os.environ.get("CAPTURE_FILE")
if capture:
    with open(capture, "w", encoding="utf-8") as fh:
        fh.write(prompt_arg)
sys.stdout.write("spy agy ok\\n")
"""

SPY_CODEX_BIN = """#!/usr/bin/env python3
import os, sys
prompt_text = sys.stdin.read()
capture = os.environ.get("CAPTURE_FILE")
if capture:
    with open(capture, "w", encoding="utf-8") as fh:
        fh.write(prompt_text)
out_path = sys.argv[sys.argv.index("-o") + 1]
with open(out_path, "w", encoding="utf-8") as fh:
    fh.write("spy codex ok\\n")
"""


SPY_JSON_CODEX_BIN = """#!/usr/bin/env python3
import json, sys
assert "--json" in sys.argv
sys.stdin.read()
with open(sys.argv[sys.argv.index("-o") + 1], "w", encoding="utf-8") as fh:
    fh.write("codex answer\\n")
print(json.dumps({"type": "thread.started", "thread_id": "0199a1b2-1111-2222-3333-444455556666"}))
print(json.dumps({"type": "turn.completed", "usage": {"input_tokens": 120, "cached_input_tokens": 20, "output_tokens": 7}}))
"""

SPY_CLAUDE_BIN = """#!/usr/bin/env python3
import json, os, sys
assert sys.argv[sys.argv.index("--output-format") + 1] == "json"
sys.stdin.read()
failed = os.environ.get("CLAUDE_FAILS") == "1"
print(json.dumps({"type": "result", "is_error": failed, "result": "claude answer",
                  "session_id": "0199a1b2-aaaa-bbbb-cccc-444455556666",
                  "usage": {"input_tokens": 31, "output_tokens": 9, "cache_read_input_tokens": 5}}))
"""

FAKE_CLAUDE_PICK = """#!/usr/bin/env python3
import json, os, sys
assert "--allow-non-review" not in sys.argv, "obsolete --allow-non-review passed"
task = sys.argv[sys.argv.index("--task") + 1]
assert task in ("review", "lookup", "check", "design", "author"), f"unknown task: {task}"
print(json.dumps({"status": "ok", "account": ".claude", "home": os.environ["FAKE_HOME"],
                  "model": "opus", "effort": "high"}))
"""


def _load_wrapper_module():
    loader = importlib.machinery.SourceFileLoader("ap_adhoc_run_mod", str(WRAPPER))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class ApAdhocRunUnitTest(unittest.TestCase):
    def setUp(self) -> None:
        self.t = Path(tempfile.mkdtemp(prefix="test-ci-adhoc-"))
        self.addCleanup(shutil.rmtree, self.t, True)
        self.runs = self.t / "runs"
        self.runs.mkdir()
        self.tmp_dir = self.t / "tmp"
        self.tmp_dir.mkdir()
        self.out = self.t / "out.md"
        self.capture = self.t / "captured-prompt.txt"
        self.policy = self.t / "policy.json"
        self.policy.write_text(json.dumps(POLICY_JSON), encoding="utf-8")
        self.home_a = self.t / "home-a"
        self.home_a.mkdir()
        self.home_codex = self.t / "home-codex"
        self.home_codex.mkdir()
        self.agy_pick = self.t / "agy-pick"
        self.agy_pick.write_text(FAKE_AGY_PICK, encoding="utf-8")
        self.agy_pick.chmod(0o755)
        self.codex_pick = self.t / "codex-pick"
        self.codex_pick.write_text(FAKE_CODEX_PICK, encoding="utf-8")
        self.codex_pick.chmod(0o755)
        self.spy_agy = self.t / "spy-agy"
        self.spy_agy.write_text(SPY_AGY_BIN, encoding="utf-8")
        self.spy_agy.chmod(0o755)
        self.spy_codex = self.t / "spy-codex"
        self.spy_codex.write_text(SPY_CODEX_BIN, encoding="utf-8")
        self.spy_codex.chmod(0o755)
        self.mod = _load_wrapper_module()

    def _quota_json(self, account: str | None = None, remaining: float = 80.0, **overrides) -> str:
        now = datetime.now(timezone.utc)
        row = {
            "runtime": "codex",
            "account": str(account if account is not None else self.home_codex),
            "routes": ["codex"],
            "source": "live",
            "status": "live",
            "read_at": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
            "windows": [
                {
                    "pool": "codex",
                    "limit_id": "codex",
                    "window": "primary",
                    "duration_minutes": 300,
                    "remaining_percent": remaining,
                    "resets_at": (now + timedelta(hours=3)).strftime("%Y-%m-%dT%H:%M:%SZ"),
                }
            ],
            "reason": None,
        }
        row.update(overrides)
        return json.dumps({"accounts": [row], "allowed_models": ["gpt-6.2-sol"]})

    def _env(self, **extra: str) -> dict[str, str]:
        env = dict(os.environ)
        env.pop("ANTHROPIC_API_KEY", None)
        env.pop("ANTHROPIC_AUTH_TOKEN", None)
        env.update({
            "TMPDIR": str(self.tmp_dir),
            "FAKE_HOME": str(self.home_a),
            "FAKE_CODEX_HOME": str(self.home_codex),
            "AP_ADHOC_POLICY": str(self.policy),
            "AP_ADHOC_AGY_PICK": str(self.agy_pick),
            "AP_ADHOC_AGY_BIN": str(self.spy_agy),
            "AP_ADHOC_CODEX_BIN": str(self.spy_codex),
            "AP_ADHOC_CODEX_HOME": str(self.home_codex),
            "AP_ADHOC_QUOTA_JSON": self._quota_json(),
            "CODEX_HOME": str(self.home_codex),
            "CAPTURE_FILE": str(self.capture),
            "AP_ADHOC_OPUS_GUIDE": str(self.t / "no-opus-guide.md"),
        })
        env.update(extra)
        return env

    def _run(
        self,
        *args: str,
        env: dict[str, str] | None = None,
        cwd: str | Path | None = None,
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["python3", "-I", "-B", str(WRAPPER), *args],
            env=self._env() if env is None else env,
            cwd=cwd,
            capture_output=True,
            text=True,
        )

    def _claude_env(self, **extra: str) -> dict[str, str]:
        for name, body in (("claude", SPY_CLAUDE_BIN), ("claude-pick", FAKE_CLAUDE_PICK)):
            (self.t / name).write_text(body, encoding="utf-8")
            (self.t / name).chmod(0o755)
        return self._env(AP_ADHOC_CLAUDE_BIN=str(self.t / "claude"),
                         AP_ADHOC_CLAUDE_PICK=str(self.t / "claude-pick"), **extra)

    def _call(self, trace: str, runtime: str, task: str, *extra: str, env=None):
        prompt = self.t / "call.md"
        if not prompt.exists():
            prompt.write_text("Answer.\n", encoding="utf-8")
        return self._run("--trace-id", trace, "--runtime", runtime, "--task", task,
                         "--prompt-file", str(prompt), "--out", str(self.out),
                         "--runs-dir", str(self.runs), *extra, env=env)

    def test_codex_and_claude_runs_record_their_tokens(self) -> None:
        self.spy_codex.write_text(SPY_JSON_CODEX_BIN, encoding="utf-8")
        r = self._call("tok-codex", "codex", "review")
        self.assertEqual(r.returncode, 0, r.stderr)
        side = json.loads(r.stdout)
        self.assertEqual((side["tokens"]["input"], side["tokens"]["output"]), (120, 7))
        self.assertEqual(side["token_telemetry_status"], "measured")

        r = self._call("tok-claude", "claude", "bounded", env=self._claude_env())
        self.assertEqual(r.returncode, 0, r.stderr)
        side = json.loads(r.stdout)
        self.assertEqual((side["tokens"]["input"], side["tokens"]["output"]), (31, 9))
        self.assertEqual(side["token_telemetry_status"], "measured")
        self.assertEqual(self.out.read_text(encoding="utf-8"), "claude answer")

        r = self._call("tok-claude-err", "claude", "review", env=self._claude_env(CLAUDE_FAILS="1"))
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertEqual(json.loads(r.stdout)["failure_reason"], "claude_result_error")

    def test_a_failed_codex_turn_is_a_failure_that_keeps_its_thread_id(self) -> None:
        failed = SPY_JSON_CODEX_BIN.replace('"type": "turn.completed", "usage"', '"type": "turn.failed", "error"')
        self.spy_codex.write_text(failed, encoding="utf-8")
        r = self._call("turn-failed", "codex", "review")
        self.assertEqual(r.returncode, 1, r.stderr)
        side = json.loads(r.stdout)
        self.assertEqual(side["failure_reason"], "codex_turn_failed")
        self.assertEqual(side["attempts"][0]["native_session_id"], "0199a1b2-1111-2222-3333-444455556666")

    def test_time_limit_reaches_5400_seconds(self) -> None:
        r = self._call("t-5400", "agy", "bounded", "--timeout", "5400", "--dry-run")
        self.assertEqual(r.returncode, 0, r.stderr)
        r_over = self._call("t-5401", "agy", "bounded", "--timeout", "5401", "--dry-run")
        self.assertEqual(r_over.returncode, 2, r_over.stdout)
        self.assertEqual(json.loads(r_over.stderr)["code"], "timeout_out_of_bounds")

    def test_timeout_and_signals_keep_record_session_and_tokens(self) -> None:
        import signal
        import time

        stream_agy = self.t / "stream-hang-agy"
        stream_agy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys, time\n"
            "prompt = next((a[8:] for a in sys.argv[1:] if a.startswith('--print=')), '')\n"
            "sid = os.environ['TEST_SID']\n"
            "sys.stdout.write(json.dumps({'event': 'init', 'conversation_id': sid}) + '\\n')\n"
            "if 'WITH_RESULT' in prompt:\n"
            "    sys.stdout.write(json.dumps({'event': 'result', 'result': {\n"
            "        'status': 'SUCCESS', 'response': 'partial answer',\n"
            "        'usage': {'input_tokens': 41, 'output_tokens': 13}\n"
            "    }}) + '\\n')\n"
            "sys.stdout.flush()\n"
            "ready = os.environ.get('READY_FILE')\n"
            "if ready:\n"
            "    with open(ready, 'w', encoding='utf-8') as fh:\n"
            "        fh.write('ready\\n')\n"
            "time.sleep(30)\n",
            encoding="utf-8",
        )
        stream_agy.chmod(0o755)

        # 1) Timeout with init + result keeps timed_out, failure_reason, session, and tokens.
        p_to = self.t / "p-to.md"
        p_to.write_text("WITH_RESULT\n", encoding="utf-8")
        r_to = self._run(
            "--trace-id", "to-keep",
            "--runtime", "agy",
            "--task", "bounded",
            "--prompt-file", str(p_to),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            "--timeout", "1",
            env=self._env(AP_ADHOC_AGY_BIN=str(stream_agy), TEST_SID="sess-timeout-001"),
        )
        self.assertIn(r_to.returncode, (124, 137), r_to.stderr)
        side_to = json.loads((self.runs / "to-keep.run.json").read_text(encoding="utf-8"))
        self.assertTrue(side_to["timed_out"])
        self.assertEqual(side_to["failure_reason"], "timeout")
        self.assertEqual(side_to["session"], "sess-timeout-001")
        self.assertEqual(side_to["attempts"][0]["native_session_id"], "sess-timeout-001")
        self.assertEqual((side_to["tokens"]["input"], side_to["tokens"]["output"]), (41, 13))
        self.assertEqual(side_to["token_telemetry_status"], "measured")

        # 2) SIGTERM and SIGHUP to ap-adhoc-run still leave the sidecar record with session and tokens.
        for sig, trace_id, sid, with_res, exp_rc, exp_reason in (
            (signal.SIGTERM, "sig-term", "sess-sigterm-001", False, 143, "signal_sigterm"),
            (signal.SIGHUP, "sig-hup", "sess-sighup-001", True, 129, "signal_sighup"),
        ):
            with self.subTest(signal=sig.name):
                ready = self.t / f"{trace_id}.ready"
                if ready.exists():
                    ready.unlink()
                prompt = self.t / f"{trace_id}.md"
                prompt.write_text("WITH_RESULT\n" if with_res else "INIT_ONLY\n", encoding="utf-8")
                proc = subprocess.Popen(
                    [
                        "python3", "-I", "-B", str(WRAPPER),
                        "--trace-id", trace_id,
                        "--runtime", "agy",
                        "--task", "bounded",
                        "--prompt-file", str(prompt),
                        "--out", str(self.out),
                        "--runs-dir", str(self.runs),
                        "--timeout", "30",
                    ],
                    env=self._env(
                        AP_ADHOC_AGY_BIN=str(stream_agy),
                        TEST_SID=sid,
                        READY_FILE=str(ready),
                    ),
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                deadline = time.monotonic() + 10
                while not ready.exists() and time.monotonic() < deadline:
                    self.assertIsNone(proc.poll(), f"{trace_id} exited before ready")
                    time.sleep(0.05)
                self.assertTrue(ready.exists(), f"{trace_id} never became ready")
                proc.send_signal(sig)
                _out, err = proc.communicate(timeout=10)
                self.assertEqual(proc.returncode, exp_rc, err)
                side_path = self.runs / f"{trace_id}.run.json"
                self.assertTrue(side_path.is_file(), f"missing sidecar for {trace_id}")
                side = json.loads(side_path.read_text(encoding="utf-8"))
                self.assertFalse(side["timed_out"])
                self.assertEqual(side["exit_code"], exp_rc)
                self.assertEqual(side["failure_reason"], exp_reason)
                self.assertEqual(side["session"], sid)
                self.assertEqual(side["attempts"][0]["native_session_id"], sid)
                if with_res:
                    self.assertEqual((side["tokens"]["input"], side["tokens"]["output"]), (41, 13))
                    self.assertEqual(side["token_telemetry_status"], "measured")

    def test_size_refusal_names_the_limit_and_the_prompt_size(self) -> None:
        size = 121 * 1024
        (self.t / "call.md").write_bytes(b"x" * size)
        r = self._call("big", "agy", "bounded", "--dry-run")
        detail = json.loads(r.stderr)["detail"]
        self.assertIn(f"prompt is {size} bytes", detail)
        self.assertIn(f"limit {self.mod.MAX_AGY_PROMPT_BYTES} bytes", detail)

    def test_third_review_of_one_design_needs_a_lead_decision(self) -> None:
        def review(trace: str, name: str, *extra: str):
            target = self.t / name
            target.write_text(f"## Ontology\n\n{name}\n", encoding="utf-8")
            return self._call(trace, "agy", "review", "--target-artifact", str(target),
                              "--role", trace, *extra,
                              env=self._env(AP_ADHOC_AP_BIN="/bin/true"))

        for trace, name in (("d1", "design-x-r1.md"), ("d2", "design-x-r2.md")):
            r = review(trace, name)
            self.assertEqual(r.returncode, 0, r.stderr)
        r = review("d3", "design-x-r3b.md")
        self.assertEqual(r.returncode, 2, r.stdout)
        self.assertEqual(json.loads(r.stderr)["code"], "design_review_limit")
        self.assertEqual(review("d4", "design-y.md").returncode, 0)
        r = review("d5", "design-x-r3.md", "--lead-decision", "act-synthetic-1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout)["lead_decision"], "act-synthetic-1")

    def test_review_and_design_pass_prompt_verbatim_without_preambles(self) -> None:
        for task in ("review", "design"):
            with self.subTest(task=task):
                prompt = self.t / f"prompt-{task}.md"
                original_text = f"\n\nEvaluate {task} target carefully.\n"
                prompt.write_text(original_text, encoding="utf-8")
                if self.capture.exists():
                    self.capture.unlink()

                r = self._run(
                    "--trace-id", f"plain-{task}",
                    "--runtime", "agy",
                    "--task", task,
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                )
                self.assertEqual(r.returncode, 0, r.stderr)
                side = json.loads((self.runs / f"plain-{task}.run.json").read_text(encoding="utf-8"))
                self.assertEqual(set(side.keys()), LEGACY_SIDECAR_KEYS | ADDITIVE_SIDECAR_KEYS)
                self.assertEqual(side["prompt_bytes"], len(original_text.encode("utf-8")))
                captured = self.capture.read_text(encoding="utf-8")
                self.assertEqual(captured, original_text)
                self.assertNotIn("AP ADVERSARIAL PREAMBLE", captured)
                self.assertNotIn("AP AGY NO-TOOLS PREAMBLE", captured)
                self.assertEqual(prompt.read_text(encoding="utf-8"), original_text)
                self.assertEqual(list(self.tmp_dir.glob(".ap-adhoc-prompt-*.md")), [])

        r_flag = self._run(
            "--trace-id", "removed-flag",
            "--runtime", "agy",
            "--task", "review",
            "--no-adversarial-preamble",
            "--prompt-file", str(self.t / "prompt-review.md"),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            "--dry-run",
        )
        self.assertEqual(r_flag.returncode, 2)

    def test_snapshot_mode_is_0600_and_unlinked_in_finally(self) -> None:
        observed_modes: list[int] = []
        orig_fchmod = os.fchmod
        orig_mkstemp = tempfile.mkstemp

        created_paths: list[str] = []

        def tracked_mkstemp(*args, **kwargs):
            fd, name = orig_mkstemp(*args, **kwargs)
            created_paths.append(name)
            return fd, name

        def tracked_fchmod(fd, mode):
            observed_modes.append(stat.S_IMODE(mode))
            return orig_fchmod(fd, mode)

        prompt = self.t / "snap.md"
        prompt.write_text("Snapshot check.\n", encoding="utf-8")
        ctx = self.t / "snap-ctx.md"
        ctx.write_text("Context snippet.\n", encoding="utf-8")
        orig_argv = [
            "--trace-id", "snap-0600",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--context-file", str(ctx),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            "--dry-run",
        ]
        saved_env = dict(os.environ)
        try:
            os.environ.update(self._env())
            os.fchmod = tracked_fchmod  # type: ignore[assignment]
            tempfile.mkstemp = tracked_mkstemp  # type: ignore[assignment]
            rc = self.mod.main(orig_argv)
        finally:
            os.fchmod = orig_fchmod  # type: ignore[assignment]
            tempfile.mkstemp = orig_mkstemp  # type: ignore[assignment]
            os.environ.clear()
            os.environ.update(saved_env)

        self.assertEqual(rc, 0)
        self.assertIn(0o600, observed_modes)
        snap_paths = [p for p in created_paths if ".ap-adhoc-prompt-" in p]
        self.assertEqual(len(snap_paths), 1)
        self.assertFalse(Path(snap_paths[0]).exists())

    def test_context_file_assembly_and_post_assembly_context_size_exceeded(self) -> None:
        prompt = self.t / "ctx-prompt.md"
        prompt.write_text("Analyze context.\n", encoding="utf-8")
        ctx1 = self.t / "ctx1.md"
        ctx1.write_text("first context snippet\n", encoding="utf-8")
        ctx2 = self.t / "ctx2.md"
        ctx2.write_text("second context snippet\n", encoding="utf-8")
        r = self._run(
            "--trace-id", "agy-ctx-ok",
            "--runtime", "agy",
            "--task", "bounded",
            "--prompt-file", str(prompt),
            "--context-file", str(ctx1),
            "--context-file", str(ctx2),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        captured = self.capture.read_text(encoding="utf-8")
        self.assertTrue(captured.startswith("Analyze context.\n"))
        self.assertNotIn("AGY NO-TOOLS PREAMBLE", captured)
        self.assertNotIn("AP ADVERSARIAL PREAMBLE", captured)
        self.assertIn("first context snippet", captured)
        self.assertIn("second context snippet", captured)
        if self.capture.exists():
            self.capture.unlink()
        r_cx = self._run(
            "--trace-id", "codex-ctx-ok",
            "--runtime", "codex",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--context-file", str(ctx1),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_cx.returncode, 0, r_cx.stderr)
        cx_captured = self.capture.read_text(encoding="utf-8")
        self.assertNotIn("AGY NO-TOOLS PREAMBLE", cx_captured)
        self.assertNotIn("AP ADVERSARIAL PREAMBLE", cx_captured)

        # Post-assembly overflow with --context-file refuses context_size_exceeded (exit 2, 0 tokens).
        big_ctx = self.t / "big-ctx.md"
        big_ctx.write_bytes(b"c" * (self.mod.MAX_AGY_PROMPT_BYTES - 100))
        r_ov = self._run(
            "--trace-id", "agy-ctx-overflow",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--context-file", str(big_ctx),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_ov.returncode, 2)
        self.assertEqual(json.loads(r_ov.stderr)["code"], "context_size_exceeded")

    def test_check_design_strict_explicit_and_auto_refuse_zero_tokens(self) -> None:
        fake_ap = self.t / "fake-ap"
        fake_ap.write_text(
            "#!/usr/bin/env python3\n"
            "import json, pathlib, sys\n"
            "if sys.argv[1:4] == ['intent', 'check-design', '--strict']:\n"
            "    path = sys.argv[4]\n"
            "    txt = pathlib.Path(path).read_text(encoding='utf-8')\n"
            "    if '## Null hypothesis' not in txt:\n"
            "        print(json.dumps({'status': 'design_null_hypothesis_missing', 'field': 'null_hypothesis', 'detail': 'missing'}))\n"
            "        sys.exit(2)\n"
            "    print(json.dumps({'status': 'ok', 'path': path}))\n"
            "    sys.exit(0)\n"
            "sys.exit(1)\n",
            encoding="utf-8",
        )
        fake_ap.chmod(0o755)
        designs_dir = self.t / "designs"
        designs_dir.mkdir()
        bad_design = designs_dir / "bad-design.md"
        bad_design.write_text("# Design\n\n## Ontology\n\n| row |\n", encoding="utf-8")
        good_design = designs_dir / "good-design.md"
        good_design.write_text("# Design\n\n## Ontology\n\n| row |\n\n## Null hypothesis\n\n`NO` REJECTED\n", encoding="utf-8")
        prompt = self.t / "rev-design.md"
        prompt.write_text("Review design.\n", encoding="utf-8")

        # Auto-enabled on design markdown review -> fails pre-LLM with design_gate_failed (exit 2).
        if self.capture.exists():
            self.capture.unlink()
        r_bad = self._run(
            "--trace-id", "dg-bad-auto",
            "--runtime", "agy",
            "--task", "review",
            "--target-artifact", str(bad_design),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AP_BIN=str(fake_ap)),
        )
        self.assertEqual(r_bad.returncode, 2)
        self.assertEqual(json.loads(r_bad.stderr)["code"], "design_gate_failed")
        self.assertFalse(self.capture.exists())

        # Good design passes gate and runs AGY cleanly.
        r_good = self._run(
            "--trace-id", "dg-good-auto",
            "--runtime", "agy",
            "--task", "review",
            "--target-artifact", str(good_design),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AP_BIN=str(fake_ap)),
        )
        self.assertEqual(r_good.returncode, 0, r_good.stderr)
        self.assertTrue(self.capture.exists())

        # Explicit --check-design-strict without --target-artifact refuses design_gate_failed.
        r_no_art = self._run(
            "--trace-id", "dg-no-art",
            "--runtime", "agy",
            "--task", "review",
            "--check-design-strict",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AP_BIN=str(fake_ap)),
        )
        self.assertEqual(r_no_art.returncode, 2)
        self.assertEqual(json.loads(r_no_art.stderr)["code"], "design_gate_failed")

    def test_strict_per_account_codex_5h_quota_floor(self) -> None:
        now = datetime.now(timezone.utc)
        fresh = now.strftime("%Y-%m-%dT%H:%M:%SZ")
        reset = (now + timedelta(hours=4)).strftime("%Y-%m-%dT%H:%M:%SZ")
        home_ok = self.t / "codex-ok"
        home_ok.mkdir()
        home_low = self.t / "codex-low"
        home_low.mkdir()
        home_unmatched = self.t / "codex-template"
        home_unmatched.mkdir()
        prompt = self.t / "cx-q.md"
        prompt.write_text("Review.\n", encoding="utf-8")

        multi_quota = json.dumps({
            "accounts": [
                {
                    "runtime": "codex",
                    "account": str(home_ok),
                    "status": "live",
                    "read_at": fresh,
                    "windows": [{"pool": "codex", "window": "primary", "duration_minutes": 300, "remaining_percent": 40.0, "resets_at": reset}],
                },
                {
                    "runtime": "codex",
                    "account": str(home_low),
                    "status": "live",
                    "read_at": fresh,
                    "windows": [{"pool": "codex", "window": "primary", "duration_minutes": 300, "remaining_percent": 10.0, "resets_at": reset}],
                },
            ]
        })

        # Account >= floor (40 >= 15) succeeds.
        r_ok = self._run(
            "--trace-id", "cx-q-ok", "--runtime", "codex", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_CODEX_HOME=str(home_ok), AP_ADHOC_QUOTA_JSON=multi_quota),
        )
        self.assertEqual(r_ok.returncode, 0, r_ok.stderr)

        # Distinct account < floor (10 < 15) refuses codex_5h_quota_below_floor (exit 3).
        r_low = self._run(
            "--trace-id", "cx-q-low", "--runtime", "codex", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_CODEX_HOME=str(home_low), AP_ADHOC_QUOTA_JSON=multi_quota),
        )
        self.assertEqual(r_low.returncode, 3)
        self.assertEqual(json.loads(r_low.stderr)["code"], "codex_5h_quota_below_floor")

        # Unmatched /root/.codex vs /root/.codex-template (no implicit alias) fails closed with codex_5h_quota_unmeasured.
        r_un = self._run(
            "--trace-id", "cx-q-unmatched", "--runtime", "codex", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_CODEX_HOME=str(home_unmatched), AP_ADHOC_QUOTA_JSON=multi_quota),
        )
        self.assertEqual(r_un.returncode, 3)
        self.assertEqual(json.loads(r_un.stderr)["code"], "codex_5h_quota_unmeasured")

        # Explicit policy account_aliases allows matching home_unmatched -> home_ok.
        alias_pol = self.t / "alias-policy.json"
        alias_pol.write_text(json.dumps({
            **POLICY_JSON,
            "account_aliases": {str(home_unmatched): str(home_ok)},
            "quota_routing": {"min_remaining_percent": 20},
        }), encoding="utf-8")
        r_alias = self._run(
            "--trace-id", "cx-q-alias", "--runtime", "codex", "--task", "review",
            "--policy", str(alias_pol),
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_CODEX_HOME=str(home_unmatched), AP_ADHOC_QUOTA_JSON=multi_quota),
        )
        self.assertEqual(r_alias.returncode, 0, r_alias.stderr)

        # Stale read_at fails closed with codex_5h_quota_unmeasured.
        stale_quota = self._quota_json(account=str(home_ok), remaining=90.0, read_at="2020-01-01T00:00:00Z")
        r_stale = self._run(
            "--trace-id", "cx-q-stale", "--runtime", "codex", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_CODEX_HOME=str(home_ok), AP_ADHOC_QUOTA_JSON=stale_quota),
        )
        self.assertEqual(r_stale.returncode, 3)
        self.assertEqual(json.loads(r_stale.stderr)["code"], "codex_5h_quota_unmeasured")

    def test_target_artifact_without_sidecar_binds_prompt_and_counts_size(self) -> None:
        art = self.t / "notes.txt"
        art_body = "Standalone target artifact payload.\n"
        art.write_text(art_body, encoding="utf-8")
        art_sha = hashlib.sha256(art.read_bytes()).hexdigest()
        prompt = self.t / "rev-no-sc.md"
        prompt.write_text("Review the target.\n", encoding="utf-8")

        if self.capture.exists():
            self.capture.unlink()
        r = self._run(
            "--trace-id", "ta-no-sc-ok",
            "--runtime", "agy",
            "--task", "review",
            "--author-family", "openai",
            "--target-artifact", str(art),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        captured = self.capture.read_text(encoding="utf-8")
        self.assertIn(f"--- TARGET ARTIFACT (sha256={art_sha}) ---", captured)
        self.assertIn(art_body, captured)
        side = json.loads((self.runs / "ta-no-sc-ok.run.json").read_text(encoding="utf-8"))
        self.assertEqual(side["author_provenance"], "explicit_flag")
        self.assertEqual(side["target_artifact_sha256"], art_sha)
        self.assertEqual(side["prompt_bytes"], len(captured.encode("utf-8")))

        # Oversized target artifact without --author-sidecar must trigger context_size_exceeded.
        big_art = self.t / "big-notes.txt"
        big_art.write_bytes(b"z" * (self.mod.MAX_AGY_PROMPT_BYTES - 50))
        r_ov = self._run(
            "--trace-id", "ta-no-sc-ov",
            "--runtime", "agy",
            "--task", "review",
            "--author-family", "openai",
            "--target-artifact", str(big_art),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_ov.returncode, 2)
        self.assertEqual(json.loads(r_ov.stderr)["code"], "context_size_exceeded")

        # Missing target artifact without sidecar refuses exit 2.
        r_miss = self._run(
            "--trace-id", "ta-no-sc-miss",
            "--runtime", "agy",
            "--task", "review",
            "--target-artifact", str(self.t / "nope.txt"),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_miss.returncode, 2)
        self.assertEqual(json.loads(r_miss.stderr)["code"], "target_artifact_missing")

    def test_auto_check_design_strict_on_sidecar_and_design_filename(self) -> None:
        fake_ap = self.t / "fake-ap-strict"
        fake_ap.write_text(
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
        fake_ap.chmod(0o755)
        prompt = self.t / "rev-auto.md"
        prompt.write_text("Review.\n", encoding="utf-8")

        # Case 1: verified design sidecar whose artifact is outside designs/, not named design*.md, and lacks ## Ontology.
        plain_art = self.t / "proposal.txt"
        plain_art.write_text("Missing ontology heading.\n", encoding="utf-8")
        plain_sha = hashlib.sha256(plain_art.read_bytes()).hexdigest()
        s1 = self.runs / "s1-plain.run.json"
        s1.write_text(json.dumps({
            "trace_id": "s1-plain",
            "task_class": "design",
            "runtime": "agy",
            "model": "gemini-4-neon-high",
            "model_family": "google",
            "exit_code": 0,
            "dry_run": False,
            "timed_out": False,
            "failure_reason": None,
            "output_bytes": len(plain_art.read_bytes()),
            "output_sha256": plain_sha,
        }), encoding="utf-8")
        if self.capture.exists():
            self.capture.unlink()
        r_sc = self._run(
            "--trace-id", "auto-sc-bad",
            "--runtime", "codex",
            "--task", "review",
            "--author-sidecar", str(s1),
            "--target-artifact", str(plain_art),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AP_BIN=str(fake_ap)),
        )
        self.assertEqual(r_sc.returncode, 2)
        self.assertEqual(json.loads(r_sc.stderr)["code"], "design_gate_failed")
        self.assertFalse(self.capture.exists())

        # Case 2: design*.md / DESIGN*.md outside designs/ without ## Ontology auto-triggers gate.
        for fname in ("design-foo.md", "DESIGN.md"):
            with self.subTest(fname=fname):
                d_art = self.t / fname
                d_art.write_text("# Draft without ontology\n", encoding="utf-8")
                r_fn = self._run(
                    "--trace-id", f"auto-fn-{fname}",
                    "--runtime", "agy",
                    "--task", "review",
                    "--target-artifact", str(d_art),
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                    env=self._env(AP_ADHOC_AP_BIN=str(fake_ap)),
                )
                self.assertEqual(r_fn.returncode, 2)
                self.assertEqual(json.loads(r_fn.stderr)["code"], "design_gate_failed")

    def test_codex_5h_window_filter_strict_and_floor_validation(self) -> None:
        now = datetime.now(timezone.utc)
        fresh = now.strftime("%Y-%m-%dT%H:%M:%SZ")
        reset = (now + timedelta(hours=4)).strftime("%Y-%m-%dT%H:%M:%SZ")
        prompt = self.t / "cx-strict.md"
        prompt.write_text("Review.\n", encoding="utf-8")

        # Fresh matched primary window with duration_minutes null or omitted is accepted.
        for label, extra_win in (
            ("null_duration", {"duration_minutes": None}),
            ("omitted_duration", {}),
        ):
            for pct, exp_rc, exp_code in ((80.0, 0, None), (10.0, 3, "codex_5h_quota_below_floor")):
                with self.subTest(case=label, pct=pct):
                    win = {"pool": "codex", "window": "primary", "remaining_percent": pct, "resets_at": reset}
                    win.update(extra_win)
                    q = json.dumps({
                        "accounts": [{
                            "runtime": "codex",
                            "account": str(self.home_codex),
                            "status": "live",
                            "read_at": fresh,
                            "windows": [win],
                        }]
                    })
                    r = self._run(
                        "--trace-id", f"cx-ok-{label}-{int(pct)}",
                        "--runtime", "codex",
                        "--task", "review",
                        "--prompt-file", str(prompt),
                        "--out", str(self.out),
                        "--runs-dir", str(self.runs),
                        env=self._env(AP_ADHOC_QUOTA_JSON=q),
                    )
                    self.assertEqual(r.returncode, exp_rc, f"{label} pct={pct}: {r.stderr}")
                    if exp_code is not None:
                        self.assertEqual(json.loads(r.stderr)["code"], exp_code, label)

        bad_windows = [
            ("wrong_duration", {"pool": "codex", "window": "primary", "duration_minutes": 10080, "remaining_percent": 90.0, "resets_at": reset}),
            ("secondary_300m", {"pool": "codex", "window": "secondary", "duration_minutes": 300, "remaining_percent": 90.0, "resets_at": reset}),
            ("wrong_pool", {"pool": "other", "window": "primary", "duration_minutes": 300, "remaining_percent": 90.0, "resets_at": reset}),
            ("bool_duration", {"pool": "codex", "window": "primary", "duration_minutes": True, "remaining_percent": 90.0, "resets_at": reset}),
            ("float_duration", {"pool": "codex", "window": "primary", "duration_minutes": 300.0, "remaining_percent": 90.0, "resets_at": reset}),
            ("nan_remaining", {"pool": "codex", "window": "primary", "duration_minutes": 300, "remaining_percent": float("nan"), "resets_at": reset}),
            ("inf_remaining", {"pool": "codex", "window": "primary", "duration_minutes": 300, "remaining_percent": float("inf"), "resets_at": reset}),
        ]
        for label, win in bad_windows:
            with self.subTest(case=label):
                q = json.dumps({
                    "accounts": [{
                        "runtime": "codex",
                        "account": str(self.home_codex),
                        "status": "live",
                        "read_at": fresh,
                        "windows": [win],
                    }]
                })
                r = self._run(
                    "--trace-id", f"cx-bad-{label}",
                    "--runtime", "codex",
                    "--task", "review",
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                    env=self._env(AP_ADHOC_QUOTA_JSON=q),
                )
                self.assertEqual(r.returncode, 3, f"{label}: {r.stderr}")
                self.assertEqual(json.loads(r.stderr)["code"], "codex_5h_quota_unmeasured", label)

        # Direct check with in-memory NaN/inf float (bypassing JSON parser).
        class _Args:
            task = "review"
            floor = None
        for bad_rem in (float("nan"), float("inf"), float("-inf")):
            with self.subTest(direct_rem=str(bad_rem)):
                payload = {
                    "accounts": [{
                        "runtime": "codex",
                        "account": str(self.home_codex),
                        "status": "live",
                        "read_at": fresh,
                        "windows": [{"pool": "codex", "window": "primary", "duration_minutes": 300, "remaining_percent": bad_rem, "resets_at": reset}],
                    }]
                }
                orig_loader = self.mod._load_quota_payload
                try:
                    self.mod._load_quota_payload = lambda task=None, _p=payload: _p
                    ok, reason = self.mod.check_codex_5h_quota(str(self.home_codex), _Args(), self.policy)
                finally:
                    self.mod._load_quota_payload = orig_loader
                self.assertEqual((ok, reason), (False, "codex_5h_quota_unmeasured"))

        # --floor validation: reject NaN, inf, -inf, < 0, > 100.
        for bad_floor in ("nan", "inf", "-inf", "-0.1", "100.1"):
            with self.subTest(bad_floor=bad_floor):
                r = self._run(
                    "--trace-id", f"floor-bad-{bad_floor.replace('.', '_')}",
                    "--runtime", "agy",
                    "--task", "review",
                    f"--floor={bad_floor}",
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                    "--dry-run",
                )
                self.assertEqual(r.returncode, 2, f"{bad_floor}: {r.stderr}")
                self.assertEqual(json.loads(r.stderr)["code"], "invalid_floor", bad_floor)

        # Boundary values 0 and 100 are accepted.
        for good_floor in ("0", "100"):
            with self.subTest(good_floor=good_floor):
                r = self._run(
                    "--trace-id", f"floor-ok-{good_floor}",
                    "--runtime", "agy",
                    "--task", "review",
                    "--floor", good_floor,
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                    "--dry-run",
                )
                self.assertEqual(r.returncode, 0, r.stderr)

    def test_production_policy_forbids_quota_and_ap_bin_overrides(self) -> None:
        prompt = self.t / "prod-ovr.md"
        prompt.write_text("Check override guard.\n", encoding="utf-8")
        for var, val in (
            ("AP_ADHOC_QUOTA_JSON", "{}"),
            ("AP_ADHOC_QUOTA_JSON", ""),
            ("AP_ADHOC_AP_BIN", "/tmp/fake-ap"),
            ("AP_ADHOC_AP_BIN", ""),
        ):
            with self.subTest(var=var, val=val):
                env = self._env()
                env.pop("AP_ADHOC_POLICY", None)
                env.pop("AP_ADHOC_QUOTA_JSON", None)
                env.pop("AP_ADHOC_AP_BIN", None)
                env[var] = val
                r = self._run(
                    "--trace-id", "prod-ovr-refuse",
                    "--runtime", "agy",
                    "--task", "review",
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                    "--dry-run",
                    env=env,
                )
                self.assertEqual(r.returncode, 2, r.stderr)
                self.assertEqual(json.loads(r.stderr)["code"], "test_override_forbidden_under_production_policy")


    def test_run_design_strict_gate_uses_0600_snapshot_bytes_and_unlinks(self) -> None:
        observed_file = self.t / "check-design-observed.json"
        fake_ap = self.t / "fake-ap-snapshot"
        fake_ap.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, pathlib, stat, sys\n"
            f"obs = pathlib.Path({str(observed_file)!r})\n"
            "if sys.argv[1:4] == ['intent', 'check-design', '--strict']:\n"
            "    p = pathlib.Path(sys.argv[4])\n"
            "    mode = stat.S_IMODE(os.stat(p).st_mode)\n"
            "    data = p.read_text(encoding='utf-8')\n"
            "    obs.write_text(json.dumps({'path': str(p), 'mode': mode, 'data': data}), encoding='utf-8')\n"
            "    ok = '## Null hypothesis' in data\n"
            "    print(json.dumps({'status': 'ok' if ok else 'design_null_hypothesis_missing'}))\n"
            "    sys.exit(0 if ok else 2)\n"
            "sys.exit(1)\n",
            encoding="utf-8",
        )
        fake_ap.chmod(0o755)

        disk_artifact = self.t / "design-toctou.md"
        # Mutated on-disk content lacks ## Null hypothesis, while snapshot bytes contain it.
        disk_artifact.write_text("# Design\n\n## Ontology\n\n| mutated |\n", encoding="utf-8")
        snapshot_bytes = b"# Design\n\n## Ontology\n\n| snap |\n\n## Null hypothesis\n\n`NO` REJECTED\n"
        orig_ap_bin = os.environ.get("AP_ADHOC_AP_BIN")
        os.environ["AP_ADHOC_AP_BIN"] = str(fake_ap)
        try:
            self.mod.run_design_strict_gate(
                str(disk_artifact),
                target_bytes=snapshot_bytes,
                task="review",
                traceparent=None,
            )
            obs_ok = json.loads(observed_file.read_text(encoding="utf-8"))
            self.assertNotEqual(obs_ok["path"], str(disk_artifact.resolve()))
            self.assertTrue(obs_ok["path"].endswith(".md"))
            self.assertEqual(obs_ok["mode"], 0o600)
            self.assertEqual(obs_ok["data"].encode("utf-8"), snapshot_bytes)
            self.assertFalse(Path(obs_ok["path"]).exists())

            # Failure path also inspects snapshot bytes (even when disk has valid content) and unlinks tmp file.
            disk_artifact.write_bytes(snapshot_bytes)
            bad_snapshot = b"# Design\n\n## Ontology\n\n| bad-snap |\n"
            with self.assertRaises(SystemExit) as cm:
                self.mod.run_design_strict_gate(
                    str(disk_artifact),
                    target_bytes=bad_snapshot,
                    task="review",
                    traceparent=None,
                )
            self.assertEqual(cm.exception.code, 2)
            obs_bad = json.loads(observed_file.read_text(encoding="utf-8"))
            self.assertNotEqual(obs_bad["path"], str(disk_artifact.resolve()))
            self.assertEqual(obs_bad["mode"], 0o600)
            self.assertEqual(obs_bad["data"].encode("utf-8"), bad_snapshot)
            self.assertFalse(Path(obs_bad["path"]).exists())
        finally:
            if orig_ap_bin is None:
                os.environ.pop("AP_ADHOC_AP_BIN", None)
            else:
                os.environ["AP_ADHOC_AP_BIN"] = orig_ap_bin

    def test_codex_quota_revalidated_before_dispatch_in_auto_fallback(self) -> None:
        home_claude = self.t / "home-claude"
        home_claude.mkdir()
        fake_claude_pick = self.t / "claude-pick"
        fake_claude_pick.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os\n"
            "print(json.dumps({'status':'ok','model':'opus','effort':'high',"
            "'account':'c1','home':os.environ['FAKE_CLAUDE_HOME']}))\n",
            encoding="utf-8",
        )
        fake_claude_pick.chmod(0o755)
        fake_claude_bin = self.t / "fake-claude"
        fake_claude_bin.write_text(
            "#!/usr/bin/env python3\nimport sys\nsys.stderr.write('exhausted\\n')\nsys.exit(3)\n",
            encoding="utf-8",
        )
        fake_claude_bin.chmod(0o755)

        codex_marker = self.t / "codex-invoked.marker"
        spy_codex = self.t / "spy-codex-marker"
        spy_codex.write_text(
            "#!/usr/bin/env python3\n"
            "import os, pathlib, sys\n"
            "pathlib.Path(os.environ['CODEX_MARKER']).write_text('called', encoding='utf-8')\n"
            "sys.stdout.write('codex output\\n')\n",
            encoding="utf-8",
        )
        spy_codex.chmod(0o755)

        prompt = self.t / "cx-toctou.md"
        prompt.write_text("Review auto fallback.\n", encoding="utf-8")

        fresh_q = self._quota_json(account=str(self.home_codex), remaining=80.0)
        stale_q = self._quota_json(account=str(self.home_codex), remaining=80.0, read_at="2020-01-01T00:00:00Z")

        for label, extra_env, exp_rc, exp_attempts, exp_failure in (
            ("codex_last_fails_closed", {"AP_ADHOC_AGY_BIN": str(self.t / "no-agy")}, 3, ["claude"], "codex_5h_quota_unmeasured"),
            ("falls_through_to_agy", {}, 0, ["claude", "agy"], None),
        ):
            with self.subTest(case=label):
                if codex_marker.exists():
                    codex_marker.unlink()
                counter = self.t / f"q-count-{label}.txt"
                fake_ap = self.t / f"fake-ap-quota-{label}"
                fake_ap.write_text(
                    "#!/usr/bin/env python3\n"
                    "import os, pathlib, sys\n"
                    "if sys.argv[1:3] == ['status', '--quota']:\n"
                    "    c = pathlib.Path(os.environ['Q_COUNTER'])\n"
                    "    n = int(c.read_text()) if c.exists() else 0\n"
                    "    c.write_text(str(n + 1))\n"
                    "    print(os.environ['FRESH_Q'] if n == 0 else os.environ['STALE_Q'])\n"
                    "    sys.exit(0)\n"
                    "sys.exit(1)\n",
                    encoding="utf-8",
                )
                fake_ap.chmod(0o755)
                env = self._env(
                    FAKE_CLAUDE_HOME=str(home_claude),
                    AP_ADHOC_CLAUDE_PICK=str(fake_claude_pick),
                    AP_ADHOC_CLAUDE_BIN=str(fake_claude_bin),
                    AP_ADHOC_CODEX_BIN=str(spy_codex),
                    AP_ADHOC_AP_BIN=str(fake_ap),
                    CODEX_MARKER=str(codex_marker),
                    Q_COUNTER=str(counter),
                    FRESH_Q=fresh_q,
                    STALE_Q=stale_q,
                    **extra_env,
                )
                env.pop("AP_ADHOC_QUOTA_JSON", None)
                trace_id = f"cx-toctou-{label}"
                r = self._run(
                    "--trace-id", trace_id,
                    "--runtime", "auto",
                    "--task", "review",
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                    env=env,
                )
                self.assertEqual(r.returncode, exp_rc, r.stderr + r.stdout)
                self.assertFalse(codex_marker.exists(), "codex must not be invoked with stale quota")
                self.assertEqual(int(counter.read_text()), 2)
                side = json.loads((self.runs / f"{trace_id}.run.json").read_text(encoding="utf-8"))
                self.assertEqual([a["runtime"] for a in side["attempts"]], exp_attempts)
                self.assertEqual(side["failure_reason"], exp_failure)
                self.assertIn("codex_skipped:codex_5h_quota_unmeasured", side["candidates_skipped"])
                self.assertIn("codex_dispatch_skipped:codex_5h_quota_unmeasured", side["fallback_reason"] or "")

    def test_codex_quota_symlink_dotdot_resolves_realpath(self) -> None:
        now = datetime.now(timezone.utc)
        fresh = now.strftime("%Y-%m-%dT%H:%M:%SZ")
        reset = (now + timedelta(hours=3)).strftime("%Y-%m-%dT%H:%M:%SZ")
        low_dir = self.t / "codex-low-real"
        low_sub = low_dir / "nested"
        low_sub.mkdir(parents=True)
        high_dir = self.t / "codex-high-lex"
        high_dir.mkdir()
        link = high_dir / "escape"
        link.symlink_to(low_sub)
        tricky = f"{link}/.."
        self.assertEqual(os.path.normpath(tricky), os.path.normpath(str(high_dir)))
        self.assertEqual(os.path.realpath(tricky), os.path.realpath(str(low_dir)))
        self.assertEqual(self.mod._norm_account_path(tricky), os.path.realpath(str(low_dir)))

        prompt = self.t / "cx-symlink.md"
        prompt.write_text("Review symlink path.\n", encoding="utf-8")

        quota_low = json.dumps({
            "accounts": [
                {
                    "runtime": "codex",
                    "account": str(high_dir),
                    "status": "live",
                    "read_at": fresh,
                    "windows": [{"pool": "codex", "window": "primary", "duration_minutes": 300, "remaining_percent": 90.0, "resets_at": reset}],
                },
                {
                    "runtime": "codex",
                    "account": str(low_dir),
                    "status": "live",
                    "read_at": fresh,
                    "windows": [{"pool": "codex", "window": "primary", "duration_minutes": 300, "remaining_percent": 1.0, "resets_at": reset}],
                },
            ]
        })
        r_low = self._run(
            "--trace-id", "cx-sym-low",
            "--runtime", "codex",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_CODEX_HOME=tricky, AP_ADHOC_QUOTA_JSON=quota_low),
        )
        self.assertEqual(r_low.returncode, 3, r_low.stderr)
        self.assertEqual(json.loads(r_low.stderr)["code"], "codex_5h_quota_below_floor")

        # When the realpath target is eligible, CODEX_HOME passed to codex is canonical realpath.
        seen_home = self.t / "seen-codex-home.txt"
        spy_home = self.t / "spy-codex-home"
        spy_home.write_text(
            "#!/usr/bin/env python3\n"
            "import os, pathlib, sys\n"
            "pathlib.Path(os.environ['SEEN_HOME']).write_text(os.environ.get('CODEX_HOME', ''), encoding='utf-8')\n"
            "args = sys.argv[1:]\n"
            "out = args[args.index('-o') + 1]\n"
            "pathlib.Path(out).write_text('ok\\n', encoding='utf-8')\n",
            encoding="utf-8",
        )
        spy_home.chmod(0o755)
        quota_ok = json.dumps({
            "accounts": [
                {
                    "runtime": "codex",
                    "account": str(low_dir),
                    "status": "live",
                    "read_at": fresh,
                    "windows": [{"pool": "codex", "window": "primary", "duration_minutes": 300, "remaining_percent": 80.0, "resets_at": reset}],
                },
            ]
        })
        r_ok = self._run(
            "--trace-id", "cx-sym-ok",
            "--runtime", "codex",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(
                AP_ADHOC_CODEX_HOME=tricky,
                AP_ADHOC_CODEX_BIN=str(spy_home),
                AP_ADHOC_QUOTA_JSON=quota_ok,
                SEEN_HOME=str(seen_home),
            ),
        )
        self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
        self.assertEqual(seen_home.read_text(encoding="utf-8"), os.path.realpath(str(low_dir)))

    def test_agy_commands_enforce_read_only_mode_and_deny_settings(self) -> None:
        argv_log = self.t / "agy-argv.jsonl"
        spy = self.t / "spy-agy-ro"
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "with open(os.environ['ARGV_LOG'], 'a', encoding='utf-8') as fh:\n"
            "    fh.write(json.dumps(sys.argv[1:]) + '\\n')\n"
            "if os.environ.get('FAIL_STREAM_JSON') == '1' and 'stream-json' in sys.argv:\n"
            "    sys.stderr.write('unknown option: --output-format stream-json\\n')\n"
            "    sys.exit(2)\n"
            "sys.stdout.write('ok\\n')\n",
            encoding="utf-8",
        )
        spy.chmod(0o755)
        prompt = self.t / "ro-prompt.md"
        prompt.write_text("Read and report.\n", encoding="utf-8")

        def assert_ro_flags(argv: list[str], expected_format: str) -> None:
            self.assertNotIn("--mode", argv)  # plan mode of agy adds an instruction of its own to the prompt
            self.assertIn("--settings", argv)
            settings = json.loads(argv[argv.index("--settings") + 1])
            self.assertIs(settings.get("allowNonWorkspaceAccess"), False)
            deny = set(settings.get("permissions", {}).get("deny", []))
            self.assertTrue(
                {"write_file(*)", "command(*)", "mcp(*)", "execute_url(*)", "download_url(*)"}.issubset(deny),
                f"missing deny rules: {deny!r}",
            )
            self.assertEqual(argv[argv.index("--output-format") + 1], expected_format)

        for task in ("review", "design", "check", "lookup", "arch", "extract", "debug", "bounded"):
            with self.subTest(task=task):
                if argv_log.exists():
                    argv_log.unlink()
                r = self._run(
                    "--trace-id", f"ro-cmd-{task}",
                    "--runtime", "agy",
                    "--task", task,
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                    env=self._env(AP_ADHOC_AGY_BIN=str(spy), ARGV_LOG=str(argv_log)),
                )
                self.assertEqual(r.returncode, 0, r.stderr)
                calls = [json.loads(line) for line in argv_log.read_text(encoding="utf-8").splitlines()]
                self.assertEqual(len(calls), 1)
                assert_ro_flags(calls[0], "stream-json")

        # Fallback text command must carry the exact same read-only flags.
        if argv_log.exists():
            argv_log.unlink()
        r_fb = self._run(
            "--trace-id", "ro-cmd-fallback",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AGY_BIN=str(spy), ARGV_LOG=str(argv_log), FAIL_STREAM_JSON="1"),
        )
        self.assertEqual(r_fb.returncode, 0, r_fb.stderr)
        calls = [json.loads(line) for line in argv_log.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(len(calls), 2)
        assert_ro_flags(calls[0], "stream-json")
        assert_ro_flags(calls[1], "text")

    def test_claude_argv_uses_tools_without_plan_mode(self) -> None:
        argv_log = self.t / "claude-argv.json"
        spy = self.t / "claude"
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "with open(os.environ['ARGV_LOG'], 'w', encoding='utf-8') as fh:\n"
            "    json.dump(sys.argv[1:], fh)\n"
            "sys.stdin.read()\n"
            "print(json.dumps({'type': 'result', 'is_error': False, 'result': 'ok',\n"
            "                  'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666',\n"
            "                  'usage': {'input_tokens': 1, 'output_tokens': 1}}))\n",
            encoding="utf-8",
        )
        spy.chmod(0o755)
        (self.t / "claude-pick").write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        (self.t / "claude-pick").chmod(0o755)
        prompt = self.t / "cl-argv.md"
        prompt.write_text("Check tools.\n", encoding="utf-8")

        r = self._run(
            "--trace-id", "cl-tools-argv",
            "--runtime", "claude",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(
                AP_ADHOC_CLAUDE_BIN=str(spy),
                AP_ADHOC_CLAUDE_PICK=str(self.t / "claude-pick"),
                ARGV_LOG=str(argv_log),
            ),
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        argv = json.loads(argv_log.read_text(encoding="utf-8"))
        self.assertNotIn("--permission-mode", argv)
        self.assertNotIn("--allowedTools", argv)
        self.assertNotIn("plan", argv)
        i = argv.index("--restricted")
        self.assertEqual(
            argv[i:],
            ["--restricted", "--strict-mcp-config", "--tools", "Read,Glob,Grep", "--output-format", "json"],
        )

    # spec: specs/ap/review.md#R14
    def test_claude_same_family_review_uses_no_resume_or_continue(self) -> None:
        log_path = self.t / "claude-fresh-invoc.json"
        caller_dir = self.t / "caller-cwd"
        caller_dir.mkdir()
        (caller_dir / "author-secret.txt").write_text("do not see\n", encoding="utf-8")
        allowed_dir = self.t / "allowed-read"
        allowed_dir.mkdir()
        spy = self.t / "claude"
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "with open(os.environ['INVOC_LOG'], 'w', encoding='utf-8') as fh:\n"
            "    json.dump({'argv': sys.argv[1:], 'cwd': os.getcwd(), 'entries': os.listdir(os.getcwd())}, fh)\n"
            "sys.stdin.read()\n"
            "print(json.dumps({'type': 'result', 'is_error': False, 'result': 'ok',\n"
            "                  'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666',\n"
            "                  'usage': {'input_tokens': 1, 'output_tokens': 1}}))\n",
            encoding="utf-8",
        )
        spy.chmod(0o755)
        (self.t / "claude-pick").write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        (self.t / "claude-pick").chmod(0o755)
        prompt = self.t / "cl-fresh.md"
        prompt.write_text("Review freshly.\n", encoding="utf-8")

        r = self._run(
            "--trace-id", "cl-fresh-review",
            "--runtime", "claude",
            "--task", "review",
            "--role", "same_family_review",
            "--session", "sess-author",
            "--read-dir", str(allowed_dir),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(
                AP_ADHOC_CLAUDE_BIN=str(spy),
                AP_ADHOC_CLAUDE_PICK=str(self.t / "claude-pick"),
                INVOC_LOG=str(log_path),
            ),
            cwd=caller_dir,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        rec = json.loads(log_path.read_text(encoding="utf-8"))
        argv = rec["argv"]
        for flag in ("--resume", "--continue", "-r", "-c", "--session-id", "--fork-session"):
            self.assertFalse(
                any(
                    t == flag
                    or t.startswith(flag + "=")
                    or (len(flag) == 2 and flag.startswith("-") and t.startswith(flag))
                    for t in argv
                ),
                (flag, argv),
            )
        self.assertNotIn("sess-author", argv)
        add_dirs = [argv[i + 1] for i, tok in enumerate(argv) if tok == "--add-dir"]
        self.assertEqual(add_dirs, [os.path.realpath(str(allowed_dir))])
        seen_cwd = os.path.realpath(rec["cwd"])
        self.assertNotEqual(seen_cwd, os.path.realpath(str(caller_dir)))
        self.assertEqual(rec["entries"], [])
        self.assertTrue(self.mod._is_allowed_read_dir(Path(seen_cwd)), seen_cwd)
        self.assertFalse(Path(seen_cwd).exists())

    def test_read_dir_passed_to_agy_and_claude_and_refused_for_codex(self) -> None:
        d1 = self.t / "extra-one"
        d2 = self.t / "extra-two"
        d1.mkdir()
        d2.mkdir()
        prompt = self.t / "rd-prompt.md"
        prompt.write_text("Read extras.\n", encoding="utf-8")

        # Claude receives repeated --add-dir after --restricted --strict-mcp-config --tools Read,Glob,Grep.
        cl_argv_log = self.t / "cl-rd-argv.json"
        cl_spy = self.t / "claude"
        cl_spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "with open(os.environ['ARGV_LOG'], 'w', encoding='utf-8') as fh:\n"
            "    json.dump(sys.argv[1:], fh)\n"
            "sys.stdin.read()\n"
            "print(json.dumps({'type': 'result', 'is_error': False, 'result': 'ok',\n"
            "                  'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666',\n"
            "                  'usage': {'input_tokens': 1, 'output_tokens': 1}}))\n",
            encoding="utf-8",
        )
        cl_spy.chmod(0o755)
        (self.t / "claude-pick").write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        (self.t / "claude-pick").chmod(0o755)
        r_cl = self._run(
            "--trace-id", "rd-claude",
            "--runtime", "claude",
            "--task", "review",
            "--read-dir", str(d1),
            "--read-dir", str(d2),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(
                AP_ADHOC_CLAUDE_BIN=str(cl_spy),
                AP_ADHOC_CLAUDE_PICK=str(self.t / "claude-pick"),
                ARGV_LOG=str(cl_argv_log),
            ),
        )
        self.assertEqual(r_cl.returncode, 0, r_cl.stderr)
        cl_argv = json.loads(cl_argv_log.read_text(encoding="utf-8"))
        self.assertNotIn("--permission-mode", cl_argv)
        self.assertNotIn("--allowedTools", cl_argv)
        self.assertNotIn("plan", cl_argv)
        cl_add_dirs = [cl_argv[i + 1] for i, tok in enumerate(cl_argv) if tok == "--add-dir"]
        self.assertEqual(cl_add_dirs, [os.path.realpath(str(d1)), os.path.realpath(str(d2))])
        i = cl_argv.index("--restricted")
        self.assertEqual(
            cl_argv[i:],
            [
                "--restricted",
                "--strict-mcp-config",
                "--tools",
                "Read,Glob,Grep",
                "--add-dir",
                os.path.realpath(str(d1)),
                "--add-dir",
                os.path.realpath(str(d2)),
                "--output-format",
                "json",
            ],
        )

        # AGY receives repeated --add-dir on both stream-json and fallback text calls, keeping read-only settings.
        agy_argv_log = self.t / "agy-rd-argv.jsonl"
        agy_spy = self.t / "spy-agy-rd"
        agy_spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "with open(os.environ['ARGV_LOG'], 'a', encoding='utf-8') as fh:\n"
            "    fh.write(json.dumps(sys.argv[1:]) + '\\n')\n"
            "if os.environ.get('FAIL_STREAM_JSON') == '1' and 'stream-json' in sys.argv:\n"
            "    sys.stderr.write('unknown option: --output-format stream-json\\n')\n"
            "    sys.exit(2)\n"
            "sys.stdout.write('ok\\n')\n",
            encoding="utf-8",
        )
        agy_spy.chmod(0o755)
        r_agy = self._run(
            "--trace-id", "rd-agy",
            "--runtime", "agy",
            "--task", "review",
            "--read-dir", str(d1),
            "--read-dir", str(d2),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AGY_BIN=str(agy_spy), ARGV_LOG=str(agy_argv_log), FAIL_STREAM_JSON="1"),
        )
        self.assertEqual(r_agy.returncode, 0, r_agy.stderr)
        agy_calls = [json.loads(line) for line in agy_argv_log.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(len(agy_calls), 2)
        for call in agy_calls:
            add_dirs = [call[i + 1] for i, tok in enumerate(call) if tok == "--add-dir"]
            self.assertEqual(add_dirs, [os.path.realpath(str(d1)), os.path.realpath(str(d2))])
            settings = json.loads(call[call.index("--settings") + 1])
            self.assertIs(settings.get("allowNonWorkspaceAccess"), False)
            deny = set(settings.get("permissions", {}).get("deny", []))
            self.assertTrue(
                {"write_file(*)", "command(*)", "mcp(*)", "execute_url(*)", "download_url(*)"}.issubset(deny)
            )

        # Codex refuses --read-dir before any run.
        codex_marker = self.t / "codex-rd-called"
        codex_spy = self.t / "spy-codex-rd"
        codex_spy.write_text(
            "#!/usr/bin/env python3\n"
            "import os, pathlib\n"
            "pathlib.Path(os.environ['MARKER']).write_text('called')\n",
            encoding="utf-8",
        )
        codex_spy.chmod(0o755)
        r_cx = self._run(
            "--trace-id", "rd-codex",
            "--runtime", "codex",
            "--task", "review",
            "--read-dir", str(d1),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_CODEX_BIN=str(codex_spy), MARKER=str(codex_marker)),
        )
        self.assertEqual(r_cx.returncode, 2, r_cx.stdout)
        self.assertEqual(json.loads(r_cx.stderr)["code"], "read_dir_unsupported")
        self.assertFalse(codex_marker.exists())

        # --runtime auto skips codex when --read-dir is set.
        r_auto = self._run(
            "--trace-id", "rd-auto",
            "--runtime", "auto",
            "--task", "review",
            "--read-dir", str(d1),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(
                AP_ADHOC_CODEX_BIN=str(codex_spy),
                AP_ADHOC_AGY_BIN=str(agy_spy),
                ARGV_LOG=str(agy_argv_log),
                MARKER=str(codex_marker),
            ),
        )
        self.assertEqual(r_auto.returncode, 0, r_auto.stderr)
        self.assertFalse(codex_marker.exists())
        side_auto = json.loads((self.runs / "rd-auto.run.json").read_text(encoding="utf-8"))
        self.assertIn("codex_skipped:read_dir_unsupported", side_auto["candidates_skipped"])

    def test_read_dir_refuses_invalid_and_forbidden_paths_and_symlinks(self) -> None:
        prompt = self.t / "rd-refuse.md"
        prompt.write_text("Refuse.\n", encoding="utf-8")
        reg_file = self.t / "plain.txt"
        reg_file.write_text("not a dir\n", encoding="utf-8")
        file_link = self.t / "link-to-file"
        file_link.symlink_to(reg_file)
        dangling_link = self.t / "dangling-link"
        dangling_link.symlink_to(self.t / "nonexistent-target")
        agy_marker = self.t / "agy-should-not-run"
        agy_spy = self.t / "spy-agy-never"
        agy_spy.write_text(
            "#!/usr/bin/env python3\n"
            "import os, pathlib\n"
            "pathlib.Path(os.environ['MARKER']).write_text('called')\n",
            encoding="utf-8",
        )
        agy_spy.chmod(0o755)
        base_env = self._env(AP_ADHOC_AGY_BIN=str(agy_spy), MARKER=str(agy_marker))

        for label, bad in (
            ("relative", "relative/dir"),
            ("missing", str(self.t / "missing-dir")),
            ("file", str(reg_file)),
            ("symlink_to_file", str(file_link)),
            ("dangling_symlink", str(dangling_link)),
        ):
            with self.subTest(case=label):
                r = self._run(
                    "--trace-id", f"rd-bad-{label}",
                    "--runtime", "agy",
                    "--task", "review",
                    "--read-dir", bad,
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                    env=base_env,
                )
                self.assertEqual(r.returncode, 2, f"{label}: {r.stdout} {r.stderr}")
                self.assertEqual(json.loads(r.stderr)["code"], "invalid_read_dir")
                self.assertFalse(agy_marker.exists())

        self.assertFalse(hasattr(self.mod, "READ_DIR_REFUSED_EXACT"))
        self.assertFalse(hasattr(self.mod, "READ_DIR_REFUSED_TREES"))

        # Allowlist: each of the three roots and a directory below it is accepted.
        for allowed_path in (
            "/root/workspace",
            "/root/workspace/sub",
            "/root/.agents",
            "/root/.agents/skills",
            "/tmp",
            "/tmp/sub",
        ):
            with self.subTest(allowed_helper=allowed_path):
                self.assertTrue(self.mod._is_allowed_read_dir(Path(allowed_path)))

        # Real CLI acceptance only below /tmp so the test is independent of host layout.
        real_allowed = [
            "/tmp",
            str(self.t),
        ]
        orig_realpath = os.path.realpath
        for root, sub in (
            ("/root/workspace", "/root/workspace/sub"),
            ("/root/.agents", "/root/.agents/skills"),
        ):
            if not Path(root).is_dir():
                with (
                    mock.patch(
                        "os.path.realpath",
                        side_effect=lambda p, strict=False, _r=root: orig_realpath(p)
                        if str(p) == _r or str(p).startswith(_r + "/")
                        else orig_realpath(p, strict=strict),
                    ),
                    mock.patch.object(
                        Path,
                        "is_dir",
                        autospec=True,
                        side_effect=lambda p, _r=root: True
                        if str(p) == _r or str(p).startswith(_r + "/")
                        else os.path.isdir(p),
                    ),
                ):
                    self.assertEqual(
                        self.mod.validate_read_dirs([root, sub]),
                        [root, sub],
                    )
            else:
                self.assertEqual(
                    self.mod.validate_read_dirs([root]),
                    [orig_realpath(root)],
                )
        for idx, ok_dir in enumerate(real_allowed):
            with self.subTest(allowed_cli=ok_dir):
                r_ok = self._run(
                    "--trace-id", f"rd-ok-{idx}",
                    "--runtime", "agy",
                    "--task", "review",
                    "--read-dir", ok_dir,
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                    "--dry-run",
                    env=base_env,
                )
                self.assertEqual(r_ok.returncode, 0, f"{ok_dir}: {r_ok.stdout} {r_ok.stderr}")

        forbidden_paths = [
            "/",
            "/root",
            "/etc",
            "/var",
            "/var/lib",
            "/root/.claude",
            "/root/.claude/projects",
            "/root/.claude-api",
            "/root/.codex",
            "/root/.codex/sessions",
            "/root/.codex-template",
            "/root/.gemini",
            "/root/.gemini/config",
            "/root/.agy-accounts",
            "/root/.agy-accounts/a",
            "/root/.config",
            "/root/.config/gh",
            "/root/.ssh",
            "/root/.ssh/sub",
            "/etc/agent-platform",
            "/etc/agent-platform/credentials",
            "/var/lib/agent-platform",
            "/var/lib/agent-platform/runs",
            "/root/workspace-other",
            "/tmp-other",
            "/root/workspace/..",
        ]
        # Explicit symlink below /tmp leading to /etc.
        tmp_sym_etc = self.t / "sym-tmp-to-etc"
        tmp_sym_etc.symlink_to("/etc")
        r_sym_etc = self._run(
            "--trace-id", "rd-forb-tmp-sym-etc",
            "--runtime", "agy",
            "--task", "review",
            "--read-dir", str(tmp_sym_etc),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=base_env,
        )
        self.assertEqual(r_sym_etc.returncode, 2, f"{tmp_sym_etc}: {r_sym_etc.stdout} {r_sym_etc.stderr}")
        self.assertEqual(json.loads(r_sym_etc.stderr)["code"], "forbidden_read_dir")
        self.assertFalse(agy_marker.exists())

        # /root/.claude-api is refused whether or not it exists on disk.
        with mock.patch.object(
            Path,
            "is_dir",
            autospec=True,
            side_effect=lambda p: True if str(p) == "/root/.claude-api" else os.path.isdir(p),
        ):
            with self.assertRaises(SystemExit) as cm:
                self.mod.validate_read_dirs(["/root/.claude-api"])
            self.assertEqual(cm.exception.code, 2)

        for idx, fpath in enumerate(forbidden_paths):
            link = self.t / f"sym-forbid-{idx}"
            link.symlink_to(fpath)
            for kind, candidate in (("direct", fpath), ("symlink", str(link))):
                with self.subTest(kind=kind, path=fpath):
                    r = self._run(
                        "--trace-id", f"rd-forb-{kind}-{idx}",
                        "--runtime", "agy",
                        "--task", "review",
                        "--read-dir", candidate,
                        "--prompt-file", str(prompt),
                        "--out", str(self.out),
                        "--runs-dir", str(self.runs),
                        env=base_env,
                    )
                    self.assertEqual(r.returncode, 2, f"{kind} {fpath}: {r.stdout} {r.stderr}")
                    self.assertEqual(json.loads(r.stderr)["code"], "forbidden_read_dir")
                    self.assertFalse(agy_marker.exists())

    def test_child_cwd_confined_for_agy_and_claude(self) -> None:
        cwd_log = self.t / "cwd-log.jsonl"
        prompt = self.t / "cwd-prompt.md"
        prompt.write_text("Check working directory.\n", encoding="utf-8")
        tmp_caller = self.t / "caller-cwd"
        tmp_caller.mkdir()

        agy_spy = self.t / "spy-agy-cwd"
        agy_spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "with open(os.environ['CWD_LOG'], 'a', encoding='utf-8') as fh:\n"
            "    fh.write(json.dumps({'cwd': os.getcwd(), 'entries': os.listdir(os.getcwd())}) + '\\n')\n"
            "if os.environ.get('FAIL_STREAM_JSON') == '1' and 'stream-json' in sys.argv:\n"
            "    sys.stderr.write('unknown option: --output-format stream-json\\n')\n"
            "    sys.exit(2)\n"
            "sys.stdout.write('ok\\n')\n",
            encoding="utf-8",
        )
        agy_spy.chmod(0o755)

        cl_spy = self.t / "spy-claude-cwd"
        cl_spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "with open(os.environ['CWD_LOG'], 'a', encoding='utf-8') as fh:\n"
            "    fh.write(json.dumps({'cwd': os.getcwd(), 'entries': os.listdir(os.getcwd())}) + '\\n')\n"
            "sys.stdin.read()\n"
            "print(json.dumps({'type': 'result', 'is_error': False, 'result': 'ok',\n"
            "                  'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666',\n"
            "                  'usage': {'input_tokens': 1, 'output_tokens': 1}}))\n",
            encoding="utf-8",
        )
        cl_spy.chmod(0o755)
        cl_pick = self.t / "claude-pick"
        cl_pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        cl_pick.chmod(0o755)

        def run_case(runtime: str, caller_cwd: str, label: str, **extra_env: str):
            if cwd_log.exists():
                cwd_log.unlink()
            env = self._env(
                AP_ADHOC_AGY_BIN=str(agy_spy),
                AP_ADHOC_CLAUDE_BIN=str(cl_spy),
                AP_ADHOC_CLAUDE_PICK=str(cl_pick),
                CWD_LOG=str(cwd_log),
                **extra_env,
            )
            return self._run(
                "--trace-id", f"cwd-{runtime}-{label}",
                "--runtime", runtime,
                "--task", "review",
                "--prompt-file", str(prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
                env=env,
                cwd=caller_cwd,
            )

        for runtime in ("agy", "claude"):
            # Caller in '/' (and agy fallback) gets a new empty allowed directory removed afterwards.
            extra = {"FAIL_STREAM_JSON": "1"} if runtime == "agy" else {}
            with self.subTest(runtime=runtime, caller="/"):
                r = run_case(runtime, "/", "root-slash", **extra)
                self.assertEqual(r.returncode, 0, r.stderr)
                records = [json.loads(line) for line in cwd_log.read_text(encoding="utf-8").splitlines()]
                self.assertEqual(len(records), 2 if runtime == "agy" else 1)
                seen_cwds = {os.path.realpath(rec["cwd"]) for rec in records}
                self.assertEqual(len(seen_cwds), 1)
                seen = next(iter(seen_cwds))
                self.assertTrue(self.mod._is_allowed_read_dir(Path(seen)), seen)
                self.assertNotEqual(seen, os.path.realpath("/"))
                for rec in records:
                    self.assertEqual(rec["entries"], [])
                self.assertFalse(Path(seen).exists())

            # Caller in '/root' (skip when it cannot be entered).
            with self.subTest(runtime=runtime, caller="/root"):
                if not (os.path.isdir("/root") and os.access("/root", os.X_OK)):
                    self.skipTest("/root cannot be entered")
                r = run_case(runtime, "/root", "root-home")
                self.assertEqual(r.returncode, 0, r.stderr)
                records = [json.loads(line) for line in cwd_log.read_text(encoding="utf-8").splitlines()]
                self.assertEqual(len(records), 1)
                seen = os.path.realpath(records[0]["cwd"])
                self.assertTrue(self.mod._is_allowed_read_dir(Path(seen)), seen)
                self.assertNotEqual(seen, os.path.realpath("/root"))
                self.assertEqual(records[0]["entries"], [])
                self.assertFalse(Path(seen).exists())

            # Caller below /tmp: agy keeps its directory; claude review always gets a new empty directory.
            with self.subTest(runtime=runtime, caller=str(tmp_caller)):
                r = run_case(runtime, str(tmp_caller), "tmp")
                self.assertEqual(r.returncode, 0, r.stderr)
                records = [json.loads(line) for line in cwd_log.read_text(encoding="utf-8").splitlines()]
                self.assertEqual(len(records), 1)
                seen = os.path.realpath(records[0]["cwd"])
                if runtime == "claude":
                    self.assertTrue(self.mod._is_allowed_read_dir(Path(seen)), seen)
                    self.assertNotEqual(seen, os.path.realpath(str(tmp_caller)))
                    self.assertEqual(records[0]["entries"], [])
                    self.assertFalse(Path(seen).exists())
                else:
                    self.assertEqual(seen, os.path.realpath(str(tmp_caller)))

            # Disallowed system temp directory refuses before running the child.
            with self.subTest(runtime=runtime, caller="/", tmpdir="/var/tmp"):
                import io
                stderr_buf = io.StringIO()
                with (
                    mock.patch("os.getcwd", return_value="/"),
                    mock.patch("tempfile.gettempdir", return_value="/var/tmp"),
                    mock.patch("sys.stderr", stderr_buf),
                    self.assertRaises(SystemExit) as cm,
                ):
                    self.mod._prepare_child_cwd(runtime)
                self.assertEqual(cm.exception.code, 2)
                self.assertEqual(json.loads(stderr_buf.getvalue())["code"], "forbidden_read_dir")

    def test_agy_refused_read_records_paths_and_prints_hint_line(self) -> None:
        prompt = self.t / "rr-prompt.md"
        prompt.write_text("Read outside cwd.\n", encoding="utf-8")
        spy = self.t / "spy-agy-refused-read"
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "mode = os.environ['RR_MODE']\n"
            "sys.stdout.write(json.dumps({'event': 'init', 'conversation_id': 'rr-conv-1'}) + '\\n')\n"
            "sys.stdout.write(json.dumps({'event': 'step_update', 'step_update': {'step_type': 'user_input', 'text': 'permission check failed for read_file \"/should/ignore\"'}}) + '\\n')\n"
            "if mode == 'single':\n"
            "    sys.stdout.write(json.dumps({'event': 'step_update', 'step_update': {'step_type': 'tool', 'tool_info': {'output': 'permission check failed for read_file \"/tmp/ext/a.md\"'}}}) + '\\n')\n"
            "    sys.stderr.write('jetski: no output produced\\n')\n"
            "elif mode == 'many':\n"
            "    for i in range(25):\n"
            "        p = f'/tmp/ext/file-{i}.md'\n"
            "        for _ in range(2):\n"
            "            sys.stdout.write(json.dumps({'event': 'step_update', 'step_update': {'step_type': 'tool', 'tool_info': {'output': f'permission check failed for read_file \"{p}\"'}}}) + '\\n')\n"
            "    sys.stderr.write('jetski: no output produced\\n')\n"
            "elif mode == 'success':\n"
            "    sys.stdout.write(json.dumps({'event': 'step_update', 'step_update': {'step_type': 'tool', 'tool_info': {'output': 'permission check failed for read_file \"/tmp/ext/a.md\"'}}}) + '\\n')\n"
            "    sys.stdout.write(json.dumps({'event': 'result', 'result': {'status': 'SUCCESS', 'response': 'answered anyway'}}) + '\\n')\n",
            encoding="utf-8",
        )
        spy.chmod(0o755)

        r1 = self._run(
            "--trace-id", "rr-single",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AGY_BIN=str(spy), RR_MODE="single"),
        )
        self.assertEqual(r1.returncode, 1, r1.stderr)
        side1 = json.loads((self.runs / "rr-single.run.json").read_text(encoding="utf-8"))
        self.assertEqual(side1["failure_reason"], "empty_output_jetski_no_output")
        self.assertEqual(side1["refused_paths"], ["/tmp/ext/a.md"])
        self.assertEqual(
            r1.stderr.splitlines(),
            ["read refused: /tmp/ext/a.md; name its directory with --read-dir"],
        )

        # Explicit stream-json mode also records refused_paths and prints one line.
        r1s = self._run(
            "--trace-id", "rr-single-sj",
            "--runtime", "agy",
            "--task", "review",
            "--output-format", "stream-json",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AGY_BIN=str(spy), RR_MODE="single"),
        )
        self.assertEqual(r1s.returncode, 1, r1s.stderr)
        side1s = json.loads((self.runs / "rr-single-sj.run.json").read_text(encoding="utf-8"))
        self.assertEqual(side1s["refused_paths"], ["/tmp/ext/a.md"])
        self.assertEqual(
            r1s.stderr.splitlines(),
            ["read refused: /tmp/ext/a.md; name its directory with --read-dir"],
        )

        # Deduplicated and capped at 20 distinct paths; stderr still gets one line.
        r2 = self._run(
            "--trace-id", "rr-many",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AGY_BIN=str(spy), RR_MODE="many"),
        )
        self.assertEqual(r2.returncode, 1, r2.stderr)
        side2 = json.loads((self.runs / "rr-many.run.json").read_text(encoding="utf-8"))
        self.assertEqual(side2["refused_paths"], [f"/tmp/ext/file-{i}.md" for i in range(20)])
        self.assertEqual(
            r2.stderr.splitlines(),
            ["read refused: /tmp/ext/file-0.md; name its directory with --read-dir"],
        )

        # A run that ends with an answer does not record refused_paths or print the hint line.
        r3 = self._run(
            "--trace-id", "rr-success",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AGY_BIN=str(spy), RR_MODE="success"),
        )
        self.assertEqual(r3.returncode, 0, r3.stderr)
        side3 = json.loads((self.runs / "rr-success.run.json").read_text(encoding="utf-8"))
        self.assertNotIn("refused_paths", side3)
        self.assertNotIn("read refused:", r3.stderr)

    def test_agy_read_dir_prompt_note_and_size_guard(self) -> None:
        d1 = self.t / "rd-one"
        d2_real = self.t / "rd-two-real"
        d2_link = self.t / "rd-two-link"
        d1.mkdir()
        d2_real.mkdir()
        d2_link.symlink_to(d2_real)
        d1_res = os.path.realpath(str(d1))
        d2_res = os.path.realpath(str(d2_real))

        prompt = self.t / "rd-note-prompt.md"
        original_text = "Review the patch carefully.\n"
        prompt.write_text(original_text, encoding="utf-8")

        # AGY with --read-dir receives one trailing paragraph separated by an empty line,
        # listing resolved directories one per line; sidecar prompt_bytes excludes that note.
        r_agy_rd = self._run(
            "--trace-id", "rd-note-agy",
            "--runtime", "agy",
            "--task", "review",
            "--read-dir", str(d1),
            "--read-dir", str(d2_link),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_agy_rd.returncode, 0, r_agy_rd.stderr)
        captured_agy = self.capture.read_text(encoding="utf-8")
        self.assertTrue(captured_agy.startswith(original_text + "\n"), repr(captured_agy))
        suffix = captured_agy[len(original_text) + 1 :]
        self.assertNotIn("\n\n", suffix.rstrip("\n"))
        suffix_lines = suffix.splitlines()
        self.assertIn(d1_res, suffix_lines)
        self.assertIn(d2_res, suffix_lines)
        self.assertNotIn(str(d2_link), suffix)
        self.assertIn("ends this run", suffix)
        self.assertIn("loses the answer", suffix)
        self.assertIn("name it in your answer", suffix)
        self.assertEqual(prompt.read_text(encoding="utf-8"), original_text)
        side_agy_rd = json.loads((self.runs / "rd-note-agy.run.json").read_text(encoding="utf-8"))
        self.assertEqual(side_agy_rd["prompt_bytes"], len(original_text.encode("utf-8")))

        # AGY without --read-dir receives the prompt unchanged.
        self.capture.unlink()
        r_agy_plain = self._run(
            "--trace-id", "rd-note-agy-plain",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_agy_plain.returncode, 0, r_agy_plain.stderr)
        self.assertEqual(self.capture.read_text(encoding="utf-8"), original_text)
        side_agy_plain = json.loads((self.runs / "rd-note-agy-plain.run.json").read_text(encoding="utf-8"))
        self.assertEqual(side_agy_plain["prompt_bytes"], len(original_text.encode("utf-8")))

        # Claude with --read-dir receives the prompt unchanged.
        self.capture.unlink()
        cl_spy = self.t / "claude-capture"
        cl_spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "with open(os.environ['CAPTURE_FILE'], 'w', encoding='utf-8') as fh:\n"
            "    fh.write(sys.stdin.read())\n"
            "print(json.dumps({'type': 'result', 'is_error': False, 'result': 'ok',\n"
            "                  'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666',\n"
            "                  'usage': {'input_tokens': 1, 'output_tokens': 1}}))\n",
            encoding="utf-8",
        )
        cl_spy.chmod(0o755)
        (self.t / "claude-pick").write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        (self.t / "claude-pick").chmod(0o755)
        r_cl = self._run(
            "--trace-id", "rd-note-claude",
            "--runtime", "claude",
            "--task", "review",
            "--read-dir", str(d1),
            "--read-dir", str(d2_link),
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(
                AP_ADHOC_CLAUDE_BIN=str(cl_spy),
                AP_ADHOC_CLAUDE_PICK=str(self.t / "claude-pick"),
            ),
        )
        self.assertEqual(r_cl.returncode, 0, r_cl.stderr)
        self.assertEqual(self.capture.read_text(encoding="utf-8"), original_text)
        side_cl = json.loads((self.runs / "rd-note-claude.run.json").read_text(encoding="utf-8"))
        self.assertEqual(side_cl["prompt_bytes"], len(original_text.encode("utf-8")))

        # A prompt just under MAX_AGY_PROMPT_BYTES that exceeds it with the paragraph is refused.
        self.capture.unlink()
        big_prompt = self.t / "rd-note-big.md"
        big_prompt.write_bytes(b"p" * (self.mod.MAX_AGY_PROMPT_BYTES - 10))
        r_big = self._run(
            "--trace-id", "rd-note-big",
            "--runtime", "agy",
            "--task", "review",
            "--read-dir", str(d1),
            "--read-dir", str(d2_link),
            "--prompt-file", str(big_prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_big.returncode, 2, r_big.stdout)
        err = json.loads(r_big.stderr)
        expected_big_len = (self.mod.MAX_AGY_PROMPT_BYTES - 10) + 2 + len(suffix.encode("utf-8"))
        self.assertEqual(err["code"], "context_size_exceeded")
        self.assertIn(f"prompt is {expected_big_len} bytes", err["detail"])
        self.assertIn(f"limit {self.mod.MAX_AGY_PROMPT_BYTES} bytes", err["detail"])
        self.assertFalse(self.capture.exists())


    def test_pick_claude_args_accepted_by_real_claude_pick(self) -> None:
        import argparse
        picker_path = ROOT / "content" / "skills" / "claude-print" / "scripts" / "claude-pick"
        loader = importlib.machinery.SourceFileLoader("real_claude_pick", str(picker_path))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        assert spec is not None
        picker = importlib.util.module_from_spec(spec)
        loader.exec_module(picker)

        for task in (*self.mod.CLAUDE_PICK_TASKS, "bounded"):
            for label, opts, expect_model in (
                ("bare", dict(effort=None, floor=None, account=None, model=None), None),
                ("opts_sonnet", dict(effort="high", floor=0.1, account="acct1", model="sonnet"), "sonnet"),
                ("opts_non_picker_model", dict(effort="high", floor=0.1, account="acct1", model="claude-opus-5-5-high"), None),
            ):
                with self.subTest(task=task, case=label):
                    captured: list[str] = []

                    def fake_run_picker(cmd: list[str], *, task: str | None = None):
                        captured.extend(cmd)
                        return 0, {"status": "ok"}

                    ns = argparse.Namespace(**opts)
                    with mock.patch.object(self.mod, "run_picker", side_effect=fake_run_picker):
                        self.mod._pick_claude(ns, task)
                    argv = captured[3:]
                    self.assertNotIn("--allow-non-review", argv)
                    try:
                        parsed = picker.parse_args(argv)
                    except SystemExit as exc:
                        self.fail(f"claude-pick parse_args rejected {argv!r} (exit={exc.code})")
                    if expect_model is not None:
                        self.assertEqual(argv[argv.index("--model") + 1], expect_model)
                        self.assertEqual(parsed[1], expect_model)
                    else:
                        self.assertNotIn("--model", argv)

    def test_pick_agy_args_accepted_by_real_agy_pick(self) -> None:
        import argparse
        picker_path = ROOT / "content" / "skills" / "agy-print" / "scripts" / "agy-pick"
        loader = importlib.machinery.SourceFileLoader("real_agy_pick", str(picker_path))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        assert spec is not None
        picker = importlib.util.module_from_spec(spec)
        loader.exec_module(picker)

        for task in (*picker.TASK_ROUTES.keys(),):
            for label, include_account, opts in (
                ("bare", False, dict(family=None, effort=None, floor=None, account=None, model=None)),
                ("opts", True, dict(family="helium", effort="high", floor=0.1, account="acct1", model="gemini-helium-high")),
                ("opus_family", False, dict(family="opus", effort="high", floor=0.1, account="acct1", model=None)),
            ):
                with self.subTest(task=task, case=label):
                    captured: list[str] = []

                    def fake_run_picker(cmd: list[str], *, task: str | None = None):
                        captured.extend(cmd)
                        return 0, {"status": "ok"}

                    ns = argparse.Namespace(**opts)
                    with mock.patch.object(self.mod, "run_picker", side_effect=fake_run_picker):
                        self.mod._pick_agy(ns, task, include_account=include_account)
                    argv = captured[3:]
                    try:
                        picker.parse_args(argv)
                    except SystemExit as exc:
                        self.fail(f"agy-pick parse_args rejected {argv!r} (exit={exc.code})")
        self.assertEqual(
            picker.parse_args(["--task", "extract", "--family", "neon"]),
            ("gemini-4-neon-low", "extract", "neon", "low", None, None, None),
        )

    def test_adhoc_run_accepts_family_neon(self) -> None:
        picker_path = ROOT / "content" / "skills" / "agy-print" / "scripts" / "agy-pick"
        loader = importlib.machinery.SourceFileLoader("real_agy_pick", str(picker_path))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        assert spec is not None
        picker = importlib.util.module_from_spec(spec)
        loader.exec_module(picker)
        for task, model, effort in (
            ("extract", "gemini-4-neon-low", "low"),
            ("bounded", "gemini-4-neon-medium", "medium"),
            ("debug", "gemini-4-neon-high", "high"),
        ):
            with self.subTest(task=task):
                self.assertEqual(
                    picker.parse_args(["--task", task, "--family", "neon"]),
                    (model, task, "neon", effort, None, None, None),
                )
        for blocked_task in ("review", "design"):
            with self.subTest(blocked_task=blocked_task):
                with self.assertRaises(SystemExit) as exc:
                    picker.parse_args(["--task", blocked_task, "--family", "neon"])
                self.assertEqual(exc.exception.code, 2)

    def test_failed_agy_and_claude_runs_leave_out_untouched_and_log_raw_stream(self) -> None:
        agy_spy = self.t / "spy-agy-fail-out"
        agy_spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys, time\n"
            "mode = os.environ['FAIL_MODE']\n"
            "init = json.dumps({'event': 'init', 'conversation_id': 'fail-conv-1'})\n"
            "if mode == 'incomplete':\n"
            "    sys.stdout.write(init + '\\n')\n"
            "    sys.stdout.write(json.dumps({'event': 'step_update', 'step_update': {'step_type': 'agent_response', 'text_delta': 'partial'}}) + '\\n')\n"
            "elif mode == 'empty_resp':\n"
            "    sys.stdout.write(init + '\\n')\n"
            "    sys.stdout.write(json.dumps({'event': 'result', 'result': {'status': 'SUCCESS', 'response': '   '}}) + '\\n')\n"
            "elif mode == 'result_failed':\n"
            "    sys.stdout.write(init + '\\n')\n"
            "    sys.stdout.write(json.dumps({'event': 'result', 'result': {'status': 'FAILED', 'error': 'boom'}}) + '\\n')\n"
            "elif mode == 'perm_after_success':\n"
            "    sys.stdout.write(init + '\\n')\n"
            "    sys.stdout.write(json.dumps({'event': 'result', 'result': {'status': 'SUCCESS', 'response': 'do not write'}}) + '\\n')\n"
            "    sys.stderr.write('error: permission auto-denied for Read\\n')\n"
            "elif mode == 'timeout_partial':\n"
            "    sys.stdout.write(init + '\\n')\n"
            "    sys.stdout.flush()\n"
            "    time.sleep(10)\n"
            "elif mode == 'stream_ok':\n"
            "    sys.stdout.write(init + '\\n')\n"
            "    sys.stdout.write(json.dumps({'event': 'result', 'result': {'status': 'SUCCESS', 'response': 'good answer'}}) + '\\n')\n",
            encoding="utf-8",
        )
        agy_spy.chmod(0o755)

        claude_spy = self.t / "spy-claude-fail-out"
        claude_spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "sys.stdin.read()\n"
            "mode = os.environ['FAIL_MODE']\n"
            "if mode == 'result_error':\n"
            "    print(json.dumps({'type': 'result', 'is_error': True, 'result': 'claude boom', 'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666'}))\n"
            "elif mode == 'nonzero':\n"
            "    sys.stdout.write('partial claude stdout\\n')\n"
            "    sys.exit(7)\n"
            "elif mode == 'perm_after_success':\n"
            "    print(json.dumps({'type': 'result', 'is_error': False, 'result': 'do not write', 'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666'}))\n"
            "    sys.stderr.write('error: permission auto-denied for Read\\n')\n"
            "elif mode == 'ws_result':\n"
            "    print(json.dumps({'type': 'result', 'is_error': False, 'result': '   ', 'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666'}))\n"
            "elif mode == 'ok':\n"
            "    print(json.dumps({'type': 'result', 'is_error': False, 'result': 'good claude answer', 'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666', 'usage': {'input_tokens': 5, 'output_tokens': 2}}))\n",
            encoding="utf-8",
        )
        claude_spy.chmod(0o755)
        claude_pick = self.t / "claude-pick"
        claude_pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        claude_pick.chmod(0o755)

        out_dir = self.t / "out-isolated"
        out_dir.mkdir()
        prompt = self.t / "fail-out.md"
        prompt.write_text("Answer.\n", encoding="utf-8")

        agy_cases = [
            ("agy-inc-fresh", "incomplete", "text", False, 1, "incomplete_stream_json", "agy_incomplete_stream_json", '{"event": "init"', 10),
            ("agy-inc-prior", "incomplete", "text", True, 1, "incomplete_stream_json", "agy_incomplete_stream_json", '{"event": "init"', 10),
            ("agy-empty-fresh", "empty_resp", "text", False, 1, "empty_output", "agy_empty_output", '"response": "   "', 10),
            ("agy-failed-fresh", "result_failed", "text", False, 1, "stream_json_result_failed", "agy_stream_json_result_failed", '"status": "FAILED"', 10),
            ("agy-perm-prior", "perm_after_success", "text", True, 1, "permission_auto_denied", "agy_permission_auto_denied", '"response": "do not write"', 10),
            ("agy-to-fresh", "timeout_partial", "text", False, None, "timeout", None, '{"event": "init"', 1),
            ("agy-sj-inc-fresh", "incomplete", "stream-json", False, 1, "incomplete_stream_json", "agy_incomplete_stream_json", '{"event": "init"', 10),
        ]
        for tid, mode, fmt, had_prior, exp_rc, exp_fail, exp_fb, needle, timeout in agy_cases:
            with self.subTest(case=tid):
                out_file = out_dir / f"{tid}.md"
                if had_prior:
                    out_file.write_text("prior answer\n", encoding="utf-8")
                elif out_file.exists():
                    out_file.unlink()
                r = self._run(
                    "--trace-id", tid,
                    "--runtime", "agy",
                    "--task", "bounded",
                    "--output-format", fmt,
                    "--timeout", str(timeout),
                    "--prompt-file", str(prompt),
                    "--out", str(out_file),
                    "--runs-dir", str(self.runs),
                    env=self._env(AP_ADHOC_AGY_BIN=str(agy_spy), FAIL_MODE=mode),
                )
                side = json.loads(r.stdout)
                if exp_rc is None:
                    self.assertIn(r.returncode, (124, 137))
                    self.assertTrue(side["timed_out"])
                else:
                    self.assertEqual(r.returncode, exp_rc, r.stderr)
                    self.assertEqual(side["exit_code"], exp_rc)
                self.assertEqual(side["failure_reason"], exp_fail)
                self.assertEqual(side["fallback_reason"], exp_fb)
                self.assertIsNone(side["output_sha256"])
                if had_prior:
                    self.assertEqual(out_file.read_text(encoding="utf-8"), "prior answer\n")
                else:
                    self.assertFalse(out_file.exists(), f"{out_file} must not exist after failed run")
                log_text = Path(side["log_path"]).read_text(encoding="utf-8")
                self.assertIn(needle, log_text)
                self.assertEqual(list(out_dir.glob(".tmp-*.out")), [])

        # Regression: explicit stream-json success still writes JSONL verbatim.
        ok_sj = out_dir / "agy-sj-ok.md"
        r_ok = self._run(
            "--trace-id", "agy-sj-ok",
            "--runtime", "agy",
            "--task", "bounded",
            "--output-format", "stream-json",
            "--prompt-file", str(prompt),
            "--out", str(ok_sj),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AGY_BIN=str(agy_spy), FAIL_MODE="stream_ok"),
        )
        self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
        self.assertIn('"response": "good answer"', ok_sj.read_text(encoding="utf-8"))

        claude_cases = [
            ("cl-err-fresh", "result_error", False, 1, "claude_result_error", '"is_error": true'),
            ("cl-err-prior", "result_error", True, 1, "claude_result_error", '"is_error": true'),
            ("cl-nz-fresh", "nonzero", False, 7, "claude_exit_7", "partial claude stdout"),
            ("cl-perm-prior", "perm_after_success", True, 1, "permission_auto_denied", '"result": "do not write"'),
            ("cl-ws-fresh", "ws_result", False, 1, "whitespace_only_output", '"result": "   "'),
        ]
        for tid, mode, had_prior, exp_rc, exp_fail, needle in claude_cases:
            with self.subTest(case=tid):
                out_file = out_dir / f"{tid}.md"
                if had_prior:
                    out_file.write_text("prior answer\n", encoding="utf-8")
                elif out_file.exists():
                    out_file.unlink()
                r = self._run(
                    "--trace-id", tid,
                    "--runtime", "claude",
                    "--task", "bounded",
                    "--prompt-file", str(prompt),
                    "--out", str(out_file),
                    "--runs-dir", str(self.runs),
                    env=self._env(
                        AP_ADHOC_CLAUDE_BIN=str(claude_spy),
                        AP_ADHOC_CLAUDE_PICK=str(claude_pick),
                        FAIL_MODE=mode,
                    ),
                )
                side = json.loads(r.stdout)
                self.assertEqual(r.returncode, exp_rc, r.stderr)
                self.assertEqual(side["exit_code"], exp_rc)
                self.assertEqual(side["failure_reason"], exp_fail)
                self.assertIsNone(side["output_sha256"])
                if had_prior:
                    self.assertEqual(out_file.read_text(encoding="utf-8"), "prior answer\n")
                else:
                    self.assertFalse(out_file.exists(), f"{out_file} must not exist after failed run")
                log_text = Path(side["log_path"]).read_text(encoding="utf-8")
                self.assertIn(needle, log_text)
                self.assertEqual(list(out_dir.glob(".tmp-*.out")), [])

        # Regression: claude success writes unwrapped result text.
        ok_cl = out_dir / "cl-ok.md"
        r_cl = self._run(
            "--trace-id", "cl-ok",
            "--runtime", "claude",
            "--task", "bounded",
            "--prompt-file", str(prompt),
            "--out", str(ok_cl),
            "--runs-dir", str(self.runs),
            env=self._env(
                AP_ADHOC_CLAUDE_BIN=str(claude_spy),
                AP_ADHOC_CLAUDE_PICK=str(claude_pick),
                FAIL_MODE="ok",
            ),
        )
        self.assertEqual(r_cl.returncode, 0, r_cl.stderr)
        self.assertEqual(ok_cl.read_text(encoding="utf-8"), "good claude answer")

    # spec: specs/ap/run.md#R92
    def test_front_end_refuses_design_and_arch_for_non_writer_only(self) -> None:
        fe_pol = self.t / "fe-policy.json"
        fe_pol.write_text(json.dumps({
            **POLICY_JSON,
            "front_end": {
                "writers": ["opus"],
                "paths": ["**/*.css", "**/*.html", "content/skills/interview/assets/**"],
            },
        }), encoding="utf-8")
        web = self.t / "web"
        web.mkdir()
        css = web / "style.css"
        css.write_text("body{}\n", encoding="utf-8")
        prompt = self.t / "fe-prompt.md"
        prompt.write_text("Look at web/style.css.\n", encoding="utf-8")

        # design with a listed context file refused for agy.
        r_des = self._run(
            "--trace-id", "fe-design-agy", "--runtime", "agy", "--task", "design",
            "--policy", str(fe_pol), "--prompt-file", str(prompt),
            "--context-file", str(css), "--out", str(self.out), "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_des.returncode, 2, r_des.stdout)
        self.assertEqual(json.loads(r_des.stderr)["code"], "front_end_not_yours")

        # arch with a listed target artifact refused for agy.
        r_arch = self._run(
            "--trace-id", "fe-arch-agy", "--runtime", "agy", "--task", "arch",
            "--policy", str(fe_pol), "--prompt-file", str(prompt),
            "--target-artifact", str(css), "--out", str(self.out), "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_arch.returncode, 2, r_arch.stdout)
        self.assertEqual(json.loads(r_arch.stderr)["code"], "front_end_not_yours")

        # extract with the same context file is NOT refused.
        r_ext = self._run(
            "--trace-id", "fe-extract-agy", "--runtime", "agy", "--task", "extract",
            "--policy", str(fe_pol), "--prompt-file", str(prompt),
            "--context-file", str(css), "--out", str(self.out), "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_ext.returncode, 0, r_ext.stderr)

        # --read-dir and prompt words are NOT searched.
        r_rd = self._run(
            "--trace-id", "fe-readdir-agy", "--runtime", "agy", "--task", "design",
            "--policy", str(fe_pol), "--prompt-file", str(prompt),
            "--read-dir", str(web), "--out", str(self.out), "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_rd.returncode, 0, r_rd.stderr)

        # opus (in writers) is NOT refused for design.
        r_opus = self._run(
            "--trace-id", "fe-design-opus", "--runtime", "claude", "--task", "design",
            "--policy", str(fe_pol), "--prompt-file", str(prompt),
            "--context-file", str(css), "--out", str(self.out), "--runs-dir", str(self.runs),
            env=self._claude_env(),
        )
        self.assertEqual(r_opus.returncode, 0, r_opus.stderr)

    # spec: specs/ap/run.md#R92
    def test_front_end_refuses_front_end_list_unread_instead_of_fallback(self) -> None:
        fe_pol = self.t / "fe-unread-policy.json"
        fe_pol.write_text(json.dumps({
            **POLICY_JSON,
            "front_end": {
                "writers": ["opus"],
                "paths": ["**/*.css"],
            },
        }), encoding="utf-8")
        repo = self.t / "fe-repo"
        repo.mkdir()
        def g(*args: str) -> None:
            subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)
        g("init", "-q", "-b", "main")
        g("config", "user.name", "t")
        g("config", "user.email", "t@e")
        (repo / "ci").mkdir()
        (repo / "target.txt").write_text("ok\n", encoding="utf-8")
        (repo / "ci" / "front-end.json").symlink_to("other.json")
        g("add", "ci/front-end.json", "target.txt")
        g("commit", "-q", "-m", "symlink list")
        prompt = self.t / "fe-unread-prompt.md"
        prompt.write_text("Check target.txt.\n", encoding="utf-8")

        # 1. Symlink ci/front-end.json -> refused front_end_list_unread.
        r_sym = self._run(
            "--trace-id", "fe-sym-agy", "--runtime", "agy", "--task", "design",
            "--policy", str(fe_pol), "--prompt-file", str(prompt),
            "--context-file", str(repo / "target.txt"), "--out", str(self.out), "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_sym.returncode, 2, r_sym.stdout)
        self.assertEqual(json.loads(r_sym.stderr)["code"], "front_end_list_unread")

        # 2. ls-tree failure -> refused front_end_list_unread.
        fake_bin = self.t / "fake-git-bin"
        fake_bin.mkdir()
        fake_git = fake_bin / "git"
        fake_git.write_text(
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = \"ls-tree\" ] && exit 128; done\nexec /usr/bin/git \"$@\"\n",
            encoding="utf-8",
        )
        fake_git.chmod(0o755)
        env_ls = self._env()
        env_ls["PATH"] = f"{fake_bin}:{env_ls.get('PATH', '')}"
        r_ls = self._run(
            "--trace-id", "fe-ls-agy", "--runtime", "agy", "--task", "design",
            "--policy", str(fe_pol), "--prompt-file", str(prompt),
            "--context-file", str(repo / "target.txt"), "--out", str(self.out), "--runs-dir", str(self.runs),
            env=env_ls,
        )
        self.assertEqual(r_ls.returncode, 2, r_ls.stdout)
        self.assertEqual(json.loads(r_ls.stderr)["code"], "front_end_list_unread")

        # 3. Timeout reading git -> refused front_end_list_unread.
        with mock.patch.object(
            self.mod.subprocess, "run",
            side_effect=subprocess.TimeoutExpired(["git"], 5),
        ):
            with self.assertRaises(SystemExit) as cm:
                self.mod._check_front_end_inputs(
                    "gemini-4-neon-high", "design", fe_pol, [str(repo / "target.txt")], None,
                )
        self.assertEqual(cm.exception.code, 2)

        # 4. Refusal message names the policy's writers, not a fixed model.
        custom_pol = self.t / "fe-writers-policy.json"
        custom_pol.write_text(json.dumps({
            **POLICY_JSON,
            "front_end": {
                "writers": ["opus", "claude-opus-5-5-high"],
                "paths": ["**/*.css"],
            },
        }), encoding="utf-8")
        css = self.t / "w.css"
        css.write_text("a{}\n", encoding="utf-8")
        r_w = self._run(
            "--trace-id", "fe-writers-agy", "--runtime", "agy", "--task", "design",
            "--policy", str(custom_pol), "--prompt-file", str(prompt),
            "--context-file", str(css), "--out", str(self.out), "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_w.returncode, 2, r_w.stdout)
        err = json.loads(r_w.stderr)
        self.assertEqual(err["code"], "front_end_not_yours")
        self.assertIn("opus, claude-opus-5-5-high", err["detail"])
        self.assertNotIn("Opus 5.6", err["detail"])

    # spec: specs/ap/run.md#R92
    def test_front_end_non_utf8_list_refuses_without_traceback(self) -> None:
        fe_pol = self.t / "fe-nonutf8-policy.json"
        fe_pol.write_text(json.dumps({
            **POLICY_JSON,
            "front_end": {
                "writers": ["opus"],
                "paths": ["**/*.css"],
            },
        }), encoding="utf-8")
        repo = self.t / "fe-nonutf8-repo"
        repo.mkdir()
        def g(*args: str) -> None:
            subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)
        g("init", "-q", "-b", "main")
        g("config", "user.name", "t")
        g("config", "user.email", "t@e")
        (repo / "ci").mkdir()
        (repo / "target.txt").write_text("ok\n", encoding="utf-8")
        (repo / "ci" / "front-end.json").write_bytes(b"\xff\xfe\x00")
        g("add", "ci/front-end.json", "target.txt")
        g("commit", "-q", "-m", "non-utf8 list")
        prompt = self.t / "fe-nonutf8-prompt.md"
        prompt.write_text("Check target.txt.\n", encoding="utf-8")

        r = self._run(
            "--trace-id", "fe-nonutf8-agy", "--runtime", "agy", "--task", "design",
            "--policy", str(fe_pol), "--prompt-file", str(prompt),
            "--context-file", str(repo / "target.txt"), "--out", str(self.out), "--runs-dir", str(self.runs),
        )
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertNotIn("Traceback", r.stderr)
        self.assertEqual(json.loads(r.stderr)["code"], "front_end_list_unread")

    def test_series_of_grouping_rules(self) -> None:
        self.assertEqual(self.mod.series_of("pr12-r1-p1-abcdef1"), "pr12")
        self.assertEqual(self.mod.series_of("pr12-r3-p2-again-abcdef12"), "pr12")
        self.assertEqual(self.mod.series_of("pr12-r3-p2-gate-abcdef1234567890"), "pr12")
        self.assertEqual(self.mod.series_of("PR12-R3-P2-GATE-ABCDEF12"), "pr12")
        self.assertNotEqual(
            self.mod.series_of("pr1-r1-p1-abcdef1"),
            self.mod.series_of("pr12-r1-p1-abcdef1"),
        )
        self.assertEqual(
            self.mod.series_of("x-plan-r2-abcdef1"),
            self.mod.series_of("x-plan-r3"),
        )
        self.assertEqual(self.mod.series_of("12345678"), "12345678")
        self.assertEqual(self.mod.series_of("-abcdef1"), "-abcdef1")

    def test_series_limit_and_series_of_cli(self) -> None:
        marker = self.t / "claude-series-called"
        spy = self.t / "claude"
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, pathlib, sys\n"
            "pathlib.Path(os.environ['CLI_MARKER']).write_text('yes', encoding='utf-8')\n"
            "sys.stdin.read()\n"
            "print(json.dumps({'type': 'result', 'is_error': False, 'result': 'ok',\n"
            "                  'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666',\n"
            "                  'total_cost_usd': 1.25,\n"
            "                  'usage': {'input_tokens': 10, 'output_tokens': 20}}))\n",
            encoding="utf-8",
        )
        spy.chmod(0o755)
        pick = self.t / "claude-pick"
        pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        pick.chmod(0o755)
        env = self._env(
            AP_ADHOC_CLAUDE_BIN=str(spy),
            AP_ADHOC_CLAUDE_PICK=str(pick),
            CLI_MARKER=str(marker),
        )

        # Write 25 records for series s-mix: 19 real claude (including failed and timed_out), 5 dry runs, 1 agy.
        mix_dir = self.t / "mix-runs"
        mix_dir.mkdir()
        for i in range(17):
            (mix_dir / f"s-mix-r{i+1}.run.json").write_text(
                json.dumps({
                    "trace_id": f"s-mix-r{i+1}-{'a'*8}",
                    "runtime": "claude",
                    "dry_run": False,
                    "exit_code": 0,
                    "timed_out": False,
                    "tokens": {"input": 100, "output": 1000},
                    "cost_usd": 2.0,
                }),
                encoding="utf-8",
            )
        # Failed and timed-out runs count too.
        (mix_dir / "s-mix-fail.run.json").write_text(
            json.dumps({
                "trace_id": "s-mix-r18",
                "runtime": "claude",
                "dry_run": False,
                "exit_code": 1,
                "timed_out": False,
                "tokens": {"input": 100, "output": 500},
                "cost_usd": 1.0,
            }),
            encoding="utf-8",
        )
        (mix_dir / "s-mix-to.run.json").write_text(
            json.dumps({
                "trace_id": "s-mix-r19",
                "runtime": "claude",
                "dry_run": False,
                "exit_code": 124,
                "timed_out": True,
                "tokens": {"input": 100, "output": 500},
            }),
            encoding="utf-8",
        )
        # 5 dry runs and 1 other runtime do not count.
        for i in range(5):
            (mix_dir / f"s-mix-dry-{i}.run.json").write_text(
                json.dumps({
                    "trace_id": f"s-mix-dry-{i}",
                    "runtime": "claude",
                    "dry_run": True,
                    "exit_code": 0,
                    "tokens": {"output": 99999},
                    "cost_usd": 99.0,
                }),
                encoding="utf-8",
            )
        (mix_dir / "s-mix-agy.run.json").write_text(
            json.dumps({
                "trace_id": "s-mix-r20",
                "runtime": "agy",
                "dry_run": False,
                "exit_code": 0,
                "tokens": {"output": 99999},
                "cost_usd": 99.0,
            }),
            encoding="utf-8",
        )
        # Unreadable sidecar and non-string trace_id do not stop the count.
        (mix_dir / "bad-json.run.json").write_text("{not json", encoding="utf-8")
        (mix_dir / "dir.run.json").mkdir()
        (mix_dir / "nonstr.run.json").write_text(
            json.dumps({"trace_id": 12345, "runtime": "claude", "dry_run": False}),
            encoding="utf-8",
        )

        # --series-of works without prompt file, picker, or model.
        r_so = self._run("--series-of", "s-mix-r99-abcdef1", "--runs-dir", str(mix_dir), env=env)
        self.assertEqual(r_so.returncode, 0, r_so.stderr)
        so = json.loads(r_so.stdout)
        self.assertEqual(so["series"], "s-mix")
        self.assertEqual(so["runs"], 19)
        self.assertEqual(so["limit"], 20)
        self.assertEqual(so["output_tokens"], 18000)
        self.assertEqual(so["cost_usd"], 35.0)
        self.assertEqual(so["costed"], 18)
        self.assertEqual(so["unreadable"], 0)

        # 19 recorded -> 20th starts and writes sidecar with cost_usd.
        marker.unlink(missing_ok=True)
        prompt = self.t / "series.md"
        prompt.write_text("Answer.\n", encoding="utf-8")
        r20 = self._run(
            "--trace-id", "s-mix-r20-abcdef1",
            "--runtime", "claude",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(mix_dir),
            env=env,
        )
        self.assertEqual(r20.returncode, 0, r20.stderr)
        self.assertTrue(marker.exists())
        side20 = json.loads(r20.stdout)
        self.assertEqual(side20["cost_usd"], 1.25)

        # 20 recorded -> 21st refused series_limit, exit 2, no sidecar, no model process.
        marker.unlink(missing_ok=True)
        r21 = self._run(
            "--trace-id", "s-mix-r21-abcdef1",
            "--runtime", "claude",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(mix_dir),
            env=env,
        )
        self.assertEqual(r21.returncode, 2, r21.stdout)
        err = json.loads(r21.stderr)
        self.assertEqual(err["code"], "series_limit")
        self.assertIn("s-mix has 20 runs", err["detail"])
        self.assertIn("18,020 output tokens", err["detail"])
        self.assertIn("$36.25 recorded for 19 of them", err["detail"])
        self.assertIn("--lead-decision <key>", err["detail"])
        self.assertNotIn("unreadable", err["detail"])
        self.assertFalse(marker.exists())
        self.assertFalse((mix_dir / "s-mix-r21-abcdef1.run.json").exists())

        # --runtime auto resolving to claude is also refused series_limit with no sidecar and no model.
        marker.unlink(missing_ok=True)
        r_auto = self._run(
            "--trace-id", "s-mix-r22-abcdef1",
            "--runtime", "auto",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(mix_dir),
            env=env,
        )
        self.assertEqual(r_auto.returncode, 2, r_auto.stdout)
        self.assertEqual(json.loads(r_auto.stderr)["code"], "series_limit")
        self.assertFalse(marker.exists())
        self.assertFalse((mix_dir / "s-mix-r22-abcdef1.run.json").exists())

        # Another runtime (agy) is never refused by series_limit.
        r_agy = self._run(
            "--trace-id", "s-mix-r23-abcdef1",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(mix_dir),
            env=env,
        )
        self.assertEqual(r_agy.returncode, 0, r_agy.stderr)

        # Same with --lead-decision starts.
        marker.unlink(missing_ok=True)
        r_ld = self._run(
            "--trace-id", "s-mix-r24-abcdef1",
            "--runtime", "claude",
            "--task", "review",
            "--lead-decision", "act-rq-x",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(mix_dir),
            env=env,
        )
        self.assertEqual(r_ld.returncode, 0, r_ld.stderr)
        self.assertTrue(marker.exists())
        self.assertEqual(json.loads(r_ld.stdout)["lead_decision"], "act-rq-x")

    def test_claude_cost_usd_extraction(self) -> None:
        spy = self.t / "claude"
        pick = self.t / "claude-pick"
        pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        pick.chmod(0o755)
        for tid, extra_json, want in (
            ("cost-ok", {"total_cost_usd": 3.45}, 3.45),
            ("cost-missing", {}, None),
            ("cost-str", {"total_cost_usd": "3.45"}, None),
        ):
            with self.subTest(tid=tid):
                body = {
                    "type": "result",
                    "is_error": False,
                    "result": "ok",
                    "session_id": "0199a1b2-aaaa-bbbb-cccc-444455556666",
                    "usage": {"input_tokens": 5, "output_tokens": 2},
                    **extra_json,
                }
                spy.write_text(
                    "#!/usr/bin/env python3\n"
                    "import json, sys\n"
                    "sys.stdin.read()\n"
                    f"print({json.dumps(json.dumps(body))})\n",
                    encoding="utf-8",
                )
                spy.chmod(0o755)
                r = self._call(
                    tid,
                    "claude",
                    "review",
                    env=self._env(
                        AP_ADHOC_CLAUDE_BIN=str(spy),
                        AP_ADHOC_CLAUDE_PICK=str(pick),
                    ),
                )
                self.assertEqual(r.returncode, 0, r.stderr)
                side = json.loads(r.stdout)
                self.assertEqual(side["cost_usd"], want)

    def _claude_spy_run(self, tid: str, task: str, body: dict, *extra: str) -> tuple[subprocess.CompletedProcess, list[str]]:
        spy, pick, argv = self.t / "claude", self.t / "claude-pick", self.t / "claude-argv.json"
        pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        envelope = {"type": "result", "is_error": False, "result": "ok", **body}
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, pathlib, sys\n"
            "sys.stdin.read()\n"
            f"pathlib.Path({str(argv)!r}).write_text(json.dumps(sys.argv))\n"
            f"print({json.dumps(json.dumps(envelope))})\n",
            encoding="utf-8",
        )
        for f in (spy, pick):
            f.chmod(0o755)
        r = self._call(tid, "claude", task, *extra, env=self._env(AP_ADHOC_CLAUDE_BIN=str(spy), AP_ADHOC_CLAUDE_PICK=str(pick)))
        return r, json.loads(argv.read_text(encoding="utf-8"))

    def test_claude_stop_reason_decides_whether_the_answer_is_whole(self) -> None:
        for stop, want in (
            ("end_turn", None),
            ("stop_sequence", None),
            (None, None),
            ("max_tokens", "claude_stop_max_tokens"),
            ("model_context_window_exceeded", "claude_stop_model_context_window_exceeded"),
            ("refusal", "claude_stop_refusal"),
            ("schema_enforcement_failed", "claude_stop_schema_enforcement_failed"),
        ):
            with self.subTest(stop=stop):
                self.out.unlink(missing_ok=True)
                r, _ = self._claude_spy_run(f"stop-{stop}", "design", {"stop_reason": stop})
                self.assertEqual(json.loads(r.stdout)["failure_reason"], want, r.stderr)
                self.assertEqual((r.returncode, self.out.exists()), (0, True) if want is None else (1, False))

    def test_claude_record_names_the_models_that_answered(self) -> None:
        for tid, usage, want, warned, want_rc, want_reason in (
            ("served-one", {"claude-opus-5-6": {}, "claude-haiku-5-5": {}}, ["claude-haiku-5-5", "claude-opus-5-6"], False, 0, None),
            ("served-two", {"claude-opus-5-6": {}, "claude-opus-5-5": {}}, ["claude-opus-5-5", "claude-opus-5-6"], True, 1, "model_downgraded"),
            ("served-none", None, None, False, 0, None),
        ):
            with self.subTest(tid=tid):
                self.out.unlink(missing_ok=True)
                r, _ = self._claude_spy_run(tid, "design", {"modelUsage": usage})
                self.assertEqual(r.returncode, want_rc, r.stderr)
                side = json.loads(r.stdout)
                self.assertEqual(side.get("served_models"), want)
                self.assertEqual(side["failure_reason"], want_reason)
                self.assertEqual("answered by more than one opus" in r.stderr, warned, r.stderr)

    def test_research_system_prompt_goes_to_lookup_and_counsel_only(self) -> None:
        for tid, task, extra, want in (
            ("rp-lookup", "lookup", (), True),
            ("rp-counsel", "design", ("--role", "counsel"), True),
            ("rp-full", "design", ("--role", "counsel", "--full-read"), False),
            ("rp-design", "design", (), False),
            ("rp-review", "review", (), False),
            ("rp-review-role", "review", ("--role", "counsel"), False),
        ):
            with self.subTest(tid=tid):
                r, argv = self._claude_spy_run(tid, task, {}, *extra)
                self.assertEqual(r.returncode, 0, r.stderr)
                has_flag = "--append-system-prompt" in argv
                self.assertEqual(has_flag, want)
                text = argv[argv.index("--append-system-prompt") + 1] if has_flag else ""
                self.assertEqual("Keep each tool output small." in text, want)

    def test_third_look_at_one_act_needs_a_lead_decision(self) -> None:
        # Spy that records whether the CLI or quota was touched.
        marker = self.t / "cli-called"
        spy = self.t / "spy-look-agy"
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import os, pathlib, sys\n"
            "pathlib.Path(os.environ['CLI_MARKER']).write_text('yes', encoding='utf-8')\n"
            "sys.stdout.write('ok\\n')\n",
            encoding="utf-8",
        )
        spy.chmod(0o755)
        pick_marker = self.t / "pick-called"
        pick = self.t / "spy-look-pick"
        pick.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, pathlib\n"
            "pathlib.Path(os.environ['PICK_MARKER']).write_text('yes', encoding='utf-8')\n"
            "print(json.dumps({'status': 'ok', 'account': 'a', 'home': os.environ['FAKE_HOME'], 'model': 'gemini-4-neon-high', 'effort': 'high'}))\n",
            encoding="utf-8",
        )
        pick.chmod(0o755)
        env = self._env(
            AP_ADHOC_AGY_BIN=str(spy),
            AP_ADHOC_AGY_PICK=str(pick),
            CLI_MARKER=str(marker),
            PICK_MARKER=str(pick_marker),
        )
        # 1) Two completed review records of one act -> third refused look_limit, nothing started, no picker/quota used.
        self.assertEqual(self._call("my-act-1111111", "agy", "review", env=env).returncode, 0)
        self.assertEqual(self._call("my-act-2222222", "agy", "review", env=env).returncode, 0)
        marker.unlink(missing_ok=True)
        pick_marker.unlink(missing_ok=True)
        r = self._call("my-act-3333333", "agy", "review", env=env)
        self.assertEqual(r.returncode, 2, r.stdout)
        self.assertEqual(json.loads(r.stderr)["code"], "look_limit")
        self.assertFalse(marker.exists(), "CLI must not start on look_limit")
        self.assertFalse(pick_marker.exists(), "picker/quota must not run on look_limit")
        # 2) Same with --lead-decision runs.
        r_ok = self._call("my-act-4444444", "agy", "review", "--lead-decision", "act-synthetic-2", env=env)
        self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
        self.assertEqual(json.loads(r_ok.stdout)["lead_decision"], "act-synthetic-2")
        # 3) Two records, one with non-zero exit code -> third runs.
        for tid, rc in (("mix-act-aaaaaaa", 0), ("mix-act-bbbbbbb", 1)):
            (self.runs / f"{tid}.run.json").write_text(
                json.dumps({"trace_id": tid, "task_class": "review", "exit_code": rc, "dry_run": False}),
                encoding="utf-8",
            )
        self.assertEqual(self._call("mix-act-ccccccc", "agy", "review", env=env).returncode, 0)
        # 4) lead-review trace ids are never counted or refused.
        for tid in ("pr12-r3-p1-1111111", "pr12-r3-p1-2222222", "pr12-r3-p1-3333333",
                    "pr12-r3-p1-again-1111111", "pr12-r3-p1-again-2222222", "pr12-r3-p1-again-3333333",
                    "pr12-r3-p1-gate-1111111", "pr12-r3-p1-gate-2222222", "pr12-r3-p1-gate-3333333"):
            r_lr = self._call(tid, "agy", "review", env=env)
            self.assertEqual(r_lr.returncode, 0, (tid, r_lr.stderr))
        # 5) Trace id without a 7..40 hex end is never counted or refused.
        for tid in ("no-hex-act", "short-hex-abc123", "long-hex-" + "a" * 41):
            (self.runs / f"{tid}.run.json").write_text(
                json.dumps({"trace_id": tid, "task_class": "review", "exit_code": 0, "dry_run": False}),
                encoding="utf-8",
            )
        self.assertEqual(self._call("no-hex-act", "agy", "review", env=env).returncode, 0)
        self.assertEqual(self._call("short-hex-abc123", "agy", "review", env=env).returncode, 0)
        self.assertEqual(self._call("long-hex-" + "a" * 41, "agy", "review", env=env).returncode, 0)
        # 6) pr12-small beside two records of pr12-small-x is not counted for it.
        for tid in ("pr12-small-x-1111111", "pr12-small-x-2222222"):
            (self.runs / f"{tid}.run.json").write_text(
                json.dumps({"trace_id": tid, "task_class": "review", "exit_code": 0, "dry_run": False}),
                encoding="utf-8",
            )
        self.assertEqual(self._call("pr12-small-3333333", "agy", "review", env=env).returncode, 0)
        # 7) Another task than review is never refused.
        self.assertEqual(self._call("my-act-5555555", "agy", "bounded", env=env).returncode, 0)
        # 8) Act names with regex/glob metacharacters are counted literally.
        for tid in ("actXv1-1111111", "actXv1-2222222"):
            (self.runs / f"{tid}.run.json").write_text(
                json.dumps({"trace_id": tid, "task_class": "review", "exit_code": 0, "dry_run": False}),
                encoding="utf-8",
            )
        self.assertEqual(self._call("act.v1-3333333", "agy", "review", env=env).returncode, 0)
        lit_dir = self.t / "lit-runs"
        lit_dir.mkdir()
        (lit_dir / "a.run.json").write_text(
            json.dumps({"trace_id": "a1*+?().$-1234567", "task_class": "review", "exit_code": 0, "dry_run": False}),
            encoding="utf-8",
        )
        (lit_dir / "b.run.json").write_text(
            json.dumps({"trace_id": "a[1]*+?().$-1234567", "task_class": "review", "exit_code": 0, "dry_run": False}),
            encoding="utf-8",
        )
        self.assertEqual(self.mod.count_act_looks("a[1]*+?().$", {lit_dir}), 1)
        # 9) Invalid JSON and unreadable records are silently skipped, matching count_design_reviews.
        bad_dir = self.t / "bad-runs"
        bad_dir.mkdir()
        (bad_dir / "bad.run.json").write_text("{not json", encoding="utf-8")
        (bad_dir / "unread.run.json").mkdir()
        (bad_dir / "good.run.json").write_text(
            json.dumps({"trace_id": "skip-act-1234567", "task_class": "review", "exit_code": 0, "dry_run": False}),
            encoding="utf-8",
        )
        self.assertEqual(self.mod.count_act_looks("skip-act", {bad_dir}), 1)

    def test_unreadable_sidecars_count_by_name(self) -> None:
        spy = self.t / "claude-u"
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, sys\n"
            "sys.stdin.read()\n"
            "print(json.dumps({'type': 'result', 'is_error': False, 'result': 'ok',\n"
            "                  'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666',\n"
            "                  'total_cost_usd': 0.5,\n"
            "                  'usage': {'input_tokens': 1, 'output_tokens': 2}}))\n",
            encoding="utf-8",
        )
        spy.chmod(0o755)
        pick = self.t / "claude-pick-u"
        pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        pick.chmod(0o755)
        env = self._env(AP_ADHOC_CLAUDE_BIN=str(spy), AP_ADHOC_CLAUDE_PICK=str(pick))
        prompt = self.t / "u.md"
        prompt.write_text("Check.\n", encoding="utf-8")

        u_dir = self.t / "u-runs"
        u_dir.mkdir()
        # First review with no record passes.
        r_first = self._run(
            "--trace-id", "fresh-act-1111111", "--runtime", "claude", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(u_dir), env=env,
        )
        self.assertEqual(r_first.returncode, 0, r_first.stderr)
        # 18 readable + 2 unreadable/non-object for series u-ser -> 20 runs, 2 unreadable.
        for i in range(18):
            (u_dir / f"u-ser-r{i+1}-aaaaaaa.run.json").write_text(
                json.dumps({
                    "trace_id": f"u-ser-r{i+1}-aaaaaaa",
                    "runtime": "claude",
                    "dry_run": False,
                    "exit_code": 0,
                    "tokens": {"output": 10},
                }),
                encoding="utf-8",
            )
        (u_dir / "u-ser-r19-bbbbbbb.run.json").write_text("{corrupt", encoding="utf-8")
        (u_dir / "u-ser-r20-ccccccc.run.json").write_text("[1, 2, 3]", encoding="utf-8")

        r_so = self._run("--series-of", "u-ser-r99-abcdef1", "--runs-dir", str(u_dir), env=env)
        self.assertEqual(r_so.returncode, 0, r_so.stderr)
        so = json.loads(r_so.stdout)
        self.assertEqual(so["runs"], 20)
        self.assertEqual(so["unreadable"], 2)

        r_ref = self._run(
            "--trace-id", "u-ser-r21-abcdef1", "--runtime", "claude", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(u_dir), env=env,
        )
        self.assertEqual(r_ref.returncode, 2, r_ref.stdout)
        err = json.loads(r_ref.stderr)
        self.assertEqual(err["code"], "series_limit")
        self.assertIn("2 unreadable", err["detail"])

        # Act look_limit: 1 corrupt + 1 non-object JSON -> 2 looks, 3rd refused with unreadable count.
        l_dir = self.t / "u-look-runs"
        l_dir.mkdir()
        (l_dir / "u-look-1111111.run.json").write_text("{bad", encoding="utf-8")
        (l_dir / "u-look-2222222.run.json").write_text("42", encoding="utf-8")
        r_lk = self._run(
            "--trace-id", "u-look-3333333", "--runtime", "claude", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(l_dir), env=env,
        )
        self.assertEqual(r_lk.returncode, 2, r_lk.stdout)
        err_lk = json.loads(r_lk.stderr)
        self.assertEqual(err_lk["code"], "look_limit")
        self.assertIn("2 unreadable", err_lk["detail"])

        # When unreadable is 0, look_limit detail omits "unreadable".
        l0_dir = self.t / "u-look0-runs"
        l0_dir.mkdir()
        for tid in ("u-clean-1111111", "u-clean-2222222"):
            (l0_dir / f"{tid}.run.json").write_text(
                json.dumps({"trace_id": tid, "task_class": "review", "exit_code": 0, "dry_run": False}),
                encoding="utf-8",
            )
        r_lk0 = self._run(
            "--trace-id", "u-clean-3333333", "--runtime", "claude", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(l0_dir), env=env,
        )
        self.assertEqual(r_lk0.returncode, 2, r_lk0.stdout)
        err_lk0 = json.loads(r_lk0.stderr)
        self.assertEqual(err_lk0["code"], "look_limit")
        self.assertNotIn("unreadable", err_lk0["detail"])

    def test_reused_trace_id_carries_earlier_counts(self) -> None:
        spy = self.t / "claude-e"
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, sys\n"
            "sys.stdin.read()\n"
            "print(json.dumps({'type': 'result', 'is_error': False, 'result': 'ok',\n"
            "                  'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666',\n"
            "                  'total_cost_usd': 1.5,\n"
            "                  'usage': {'input_tokens': 10, 'output_tokens': 200}}))\n",
            encoding="utf-8",
        )
        spy.chmod(0o755)
        pick = self.t / "claude-pick-e"
        pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        pick.chmod(0o755)
        env = self._env(AP_ADHOC_CLAUDE_BIN=str(spy), AP_ADHOC_CLAUDE_PICK=str(pick))
        prompt = self.t / "e.md"
        prompt.write_text("Review.\n", encoding="utf-8")
        e_dir = self.t / "e-runs"
        e_dir.mkdir()

        # First start has no "earlier" key.
        r1 = self._run(
            "--trace-id", "dup-act-1111111", "--runtime", "claude", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(e_dir), env=env,
        )
        self.assertEqual(r1.returncode, 0, r1.stderr)
        s1 = json.loads(r1.stdout)
        self.assertNotIn("earlier", s1)

        # Second real start with same trace_id carries earlier counts.
        r2 = self._run(
            "--trace-id", "dup-act-1111111", "--runtime", "claude", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(e_dir), env=env,
        )
        self.assertEqual(r2.returncode, 0, r2.stderr)
        s2 = json.loads(r2.stdout)
        self.assertEqual(s2["earlier"], {"runs": 1, "looks": 1, "output_tokens": 200, "cost_usd": 1.5})

        # Third start is a --dry-run replacing the record: earlier sums both prior runs.
        r3 = self._run(
            "--trace-id", "dup-act-1111111", "--runtime", "claude", "--task", "review",
            "--dry-run", "--lead-decision", "act-dup-1",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(e_dir), env=env,
        )
        self.assertEqual(r3.returncode, 0, r3.stderr)
        s3 = json.loads(r3.stdout)
        self.assertEqual(s3["earlier"], {"runs": 2, "looks": 2, "output_tokens": 400, "cost_usd": 3.0})

        # --series-of counts (0 if dry_run else 1) + earlier.
        so = json.loads(self._run("--series-of", "dup-act-1111111", "--runs-dir", str(e_dir), env=env).stdout)
        self.assertEqual(so["runs"], 2)
        self.assertEqual(so["output_tokens"], 400)
        self.assertEqual(so["cost_usd"], 3.0)
        # look_limit refuses a new review of dup-act because 2 earlier looks stand on the dry-run record.
        r4 = self._run(
            "--trace-id", "dup-act-2222222", "--runtime", "claude", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(e_dir), env=env,
        )
        self.assertEqual(r4.returncode, 2, r4.stdout)
        self.assertEqual(json.loads(r4.stderr)["code"], "look_limit")

        # An unreadable earlier record carries runs=1, looks=1.
        (e_dir / "corrupt-1111111.run.json").write_text("{broken", encoding="utf-8")
        r_c = self._run(
            "--trace-id", "corrupt-1111111", "--runtime", "claude", "--task", "review", "--dry-run",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(e_dir), env=env,
        )
        self.assertEqual(r_c.returncode, 0, r_c.stderr)
        sc = json.loads(r_c.stdout)
        self.assertEqual(sc["earlier"]["runs"], 1)
        self.assertEqual(sc["earlier"]["looks"], 1)
        self.assertEqual(self.mod.count_act_looks("corrupt", {e_dir}), 1)

    def test_lead_review_repeat_runs_admitted_only_with_base_record(self) -> None:
        spy = self.t / "claude-rep"
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, sys\n"
            "sys.stdin.read()\n"
            "print(json.dumps({'type': 'result', 'is_error': False, 'result': 'ok',\n"
            "                  'session_id': '0199a1b2-aaaa-bbbb-cccc-444455556666',\n"
            "                  'total_cost_usd': 0.5,\n"
            "                  'usage': {'input_tokens': 1, 'output_tokens': 5}}))\n",
            encoding="utf-8",
        )
        spy.chmod(0o755)
        pick = self.t / "claude-pick-rep"
        pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        pick.chmod(0o755)
        env = self._env(AP_ADHOC_CLAUDE_BIN=str(spy), AP_ADHOC_CLAUDE_PICK=str(pick))
        prompt = self.t / "rep.md"
        prompt.write_text("Review.\n", encoding="utf-8")
        rep_dir = self.t / "rep-runs"
        rep_dir.mkdir()

        # 20 runs already recorded in pr77, including base record pr77-r1-p1-abcdef12.
        for i in range(1, 21):
            tid = f"pr77-r1-p{i}-abcdef12"
            (rep_dir / f"{tid}.run.json").write_text(
                json.dumps({
                    "trace_id": tid, "runtime": "claude", "dry_run": False,
                    "exit_code": 0, "tokens": {"output": 10},
                }),
                encoding="utf-8",
            )
        # Repeat -again and -gate for p1 pass series_limit because pr77-r1-p1-abcdef12 exists.
        for tag in ("p1-again", "p1-gate"):
            r_ok = self._run(
                "--trace-id", f"pr77-r1-{tag}-abcdef12", "--runtime", "claude", "--task", "review",
                "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(rep_dir), env=env,
            )
            self.assertEqual(r_ok.returncode, 0, (tag, r_ok.stderr))
        # Repeat runs still count toward the series (20 + 2 = 22).
        so = json.loads(self._run("--series-of", "pr77-r1-p1-abcdef12", "--runs-dir", str(rep_dir), env=env).stdout)
        self.assertEqual(so["runs"], 22)
        # Without a base record (p99 has none), -again and -gate are refused series_limit.
        for tag in ("p99-again", "p99-gate"):
            r_no = self._run(
                "--trace-id", f"pr77-r1-{tag}-abcdef12", "--runtime", "claude", "--task", "review",
                "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(rep_dir), env=env,
            )
            self.assertEqual(r_no.returncode, 2, (tag, r_no.stdout))
            self.assertEqual(json.loads(r_no.stderr)["code"], "series_limit")
        # A second start of the same repeat is refused series_limit.
        r_dup = self._run(
            "--trace-id", "pr77-r1-p1-again-abcdef12", "--runtime", "claude", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(rep_dir), env=env,
        )
        self.assertEqual(r_dup.returncode, 2, r_dup.stdout)
        self.assertEqual(json.loads(r_dup.stderr)["code"], "series_limit")
        # An unreadable record of the repeat's own trace id also stands there.
        (rep_dir / "pr77-r1-p2-again-abcdef12.run.json").write_text("{", encoding="utf-8")
        r_bad = self._run(
            "--trace-id", "pr77-r1-p2-again-abcdef12", "--runtime", "claude", "--task", "review",
            "--prompt-file", str(prompt), "--out", str(self.out), "--runs-dir", str(rep_dir), env=env,
        )
        self.assertEqual(r_bad.returncode, 2, r_bad.stdout)
        self.assertEqual(json.loads(r_bad.stderr)["code"], "series_limit")

    # spec: specs/ap/adhoc-run.md#R1
    def test_claude_zero_exit_is_error_weekly_limit_sets_weekly_limit(self) -> None:
        self.out.unlink(missing_ok=True)
        r, _ = self._claude_spy_run(
            "claude-z-weekly",
            "design",
            {
                "is_error": True,
                "stop_reason": "stop_sequence",
                "result": "You've hit your weekly limit · resets 3pm (UTC)",
            },
        )
        self.assertEqual(r.returncode, 1, r.stderr)
        side = json.loads(r.stdout)
        self.assertEqual(side["failure_reason"], "claude_weekly_limit")
        self.assertFalse(self.out.exists())

    # spec: specs/ap/adhoc-run.md#R1
    def test_claude_nonzero_weekly_limit_sets_failure_reason(self) -> None:
        spy, pick = self.t / "claude-nz-wl", self.t / "claude-pick-nz-wl"
        pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        body = {
            "type": "result",
            "subtype": "success",
            "is_error": True,
            "stop_reason": "stop_sequence",
            "result": "You've hit your weekly limit · resets 3pm (UTC)",
        }
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, sys\n"
            "sys.stdin.read()\n"
            f"print({json.dumps(json.dumps(body))})\n"
            "sys.exit(1)\n",
            encoding="utf-8",
        )
        for f in (spy, pick):
            f.chmod(0o755)
        self.out.unlink(missing_ok=True)
        r = self._call(
            "claude-nz-weekly",
            "claude",
            "design",
            env=self._env(AP_ADHOC_CLAUDE_BIN=str(spy), AP_ADHOC_CLAUDE_PICK=str(pick)),
        )
        self.assertEqual(r.returncode, 1, r.stderr)
        side = json.loads(r.stdout)
        self.assertEqual(side["failure_reason"], "claude_weekly_limit")
        self.assertFalse(self.out.exists())

    # spec: specs/ap/adhoc-run.md#R1
    def test_claude_nonzero_is_error_sets_failure_reason(self) -> None:
        pick = self.t / "claude-pick-nz-err"
        pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        pick.chmod(0o755)
        for tid, body, rc, want in (
            (
                "claude-nz-is-err",
                {"type": "result", "is_error": True, "stop_reason": "end_turn", "result": "generic boom"},
                1,
                "claude_result_error",
            ),
            (
                "claude-nz-stop",
                {"type": "result", "is_error": True, "stop_reason": "max_tokens", "result": "cut"},
                1,
                "claude_stop_max_tokens",
            ),
            (
                "claude-nz-plain",
                None,
                7,
                "claude_exit_7",
            ),
        ):
            with self.subTest(tid=tid):
                spy = self.t / f"spy-{tid}"
                emit = f"print({json.dumps(json.dumps(body))})\n" if body is not None else "sys.stderr.write('boom\\n')\n"
                spy.write_text(
                    "#!/usr/bin/env python3\n"
                    "import sys\n"
                    "sys.stdin.read()\n"
                    f"{emit}"
                    f"sys.exit({rc})\n",
                    encoding="utf-8",
                )
                spy.chmod(0o755)
                self.out.unlink(missing_ok=True)
                r = self._call(
                    tid,
                    "claude",
                    "design",
                    env=self._env(AP_ADHOC_CLAUDE_BIN=str(spy), AP_ADHOC_CLAUDE_PICK=str(pick)),
                )
                self.assertEqual(r.returncode, rc, r.stderr)
                side = json.loads(r.stdout)
                self.assertEqual(side["failure_reason"], want)
                self.assertFalse(self.out.exists())

    # spec: specs/ap/adhoc-run.md#R1
    def test_claude_unknown_stop_reason_refused_by_allowlist(self) -> None:
        self.out.unlink(missing_ok=True)
        r, _ = self._claude_spy_run("stop-pause-turn", "design", {"stop_reason": "pause_turn"})
        self.assertEqual(r.returncode, 1, r.stderr)
        side = json.loads(r.stdout)
        self.assertEqual(side["failure_reason"], "claude_stop_pause_turn")
        self.assertFalse(self.out.exists())

    # spec: specs/ap/adhoc-run.md#R2
    def test_picker_exit_3_exhausted_reports_exhausted_not_rc_other(self) -> None:
        pick = self.t / "claude-pick-exh"
        pick.write_text(
            "#!/usr/bin/env python3\n"
            "import json, sys\n"
            "print(json.dumps({'status': 'exhausted', 'weekly': 0.0}))\n"
            "sys.exit(3)\n",
            encoding="utf-8",
        )
        pick.chmod(0o755)
        r = self._call(
            "picker-exh-3",
            "claude",
            "design",
            "--dry-run",
            env=self._env(AP_ADHOC_CLAUDE_PICK=str(pick)),
        )
        self.assertEqual(r.returncode, 3, r.stderr)
        err = json.loads(r.stderr)
        self.assertEqual(err["code"], "exhausted")
        self.assertEqual(self.mod.normalize_picker_code(3, {"status": "exhausted"}), "exhausted")
        self.assertEqual(self.mod.normalize_picker_code(2, {"status": "exhausted"}), "exhausted")

    # spec: specs/ap/adhoc-run.md#R3
    def test_single_model_safeguard_redirect_flags_model_downgraded_and_warns(self) -> None:
        for tid, usage in (
            ("sg-single-5-5", {"claude-opus-5-5": {}}),
            ("sg-mixed-5-6-5-5", {"claude-opus-5-6": {}, "claude-opus-5-5": {}}),
            ("sg-only-haiku", {"claude-haiku-5-5": {}}),
        ):
            with self.subTest(tid=tid):
                self.out.unlink(missing_ok=True)
                r, _ = self._claude_spy_run(tid, "design", {"modelUsage": usage})
                self.assertEqual(r.returncode, 1, r.stderr)
                side = json.loads(r.stdout)
                self.assertEqual(side["failure_reason"], "model_downgraded", side)
                self.assertIs(side["model_downgraded"], True, side)
                self.assertFalse(self.out.exists())
                log_text = Path(side["log_path"]).read_text(encoding="utf-8")
                self.assertIn("reason=model_downgraded", log_text)
                self.assertIn("ok", log_text)
                self.assertTrue(
                    "model downgraded for opus" in r.stderr or "answered by more than one opus" in r.stderr,
                    r.stderr,
                )

    # spec: specs/ap/adhoc-run.md#R3
    def test_a_newer_model_of_the_tier_is_no_downgrade(self) -> None:
        for model, served, want in (
            ("opus", ["claude-opus-5-6"], False),
            ("opus", ["claude-opus-5-6-20261101", "claude-haiku-5-5"], False),
            ("opus", ["claude-opus-5-7"], False),
            ("opus", ["claude-opus-5-10"], False),
            ("opus", ["claude-opus-6"], False),
            ("opus", ["claude-opus-6-20270301"], False),
            ("opus", ["claude-opus-5-20260101"], True),
            ("opus", ["claude-opus-5-6", "claude-opus-5-5"], True),
            ("opus", ["claude-opus-next"], True),
            ("opus", ["claude-sonnet-5-6"], True),
            ("sonnet", ["claude-sonnet-5-6"], False),
            ("sonnet", ["claude-sonnet-4-6"], True),
        ):
            with self.subTest(model=model, served=served):
                self.assertIs(self.mod._claude_model_downgraded(model, served), want)

    # spec: specs/ap/adhoc-run.md#R3
    def test_claude_weekly_limit_after_haiku_helper_keeps_reason_and_not_downgraded(self) -> None:
        self.out.unlink(missing_ok=True)
        r, _ = self._claude_spy_run(
            "sg-weekly-after-haiku",
            "design",
            {
                "is_error": True,
                "stop_reason": "stop_sequence",
                "result": "You've hit your weekly limit · resets 3pm (UTC)",
                "modelUsage": {"claude-haiku-5-5": {}},
            },
        )
        self.assertEqual(r.returncode, 1, r.stderr)
        side = json.loads(r.stdout)
        self.assertEqual(side["failure_reason"], "claude_weekly_limit", side)
        self.assertIs(side["model_downgraded"], False, side)
        self.assertFalse(self.out.exists())
        self.assertNotIn("model downgraded", r.stderr)

    # spec: specs/ap/adhoc-run.md#R3
    def test_claude_success_without_model_usage_records_null_and_warns_once(self) -> None:
        self.out.unlink(missing_ok=True)
        r, _ = self._claude_spy_run("sg-no-model-usage", "design", {})
        self.assertEqual(r.returncode, 0, r.stderr)
        side = json.loads(r.stdout)
        self.assertIsNone(side["failure_reason"], side)
        self.assertIsNone(side["model_downgraded"], side)
        self.assertNotIn("served_models", side)
        self.assertTrue(self.out.exists())
        err_lines = [ln for ln in r.stderr.splitlines() if ln.strip()]
        self.assertEqual(len(err_lines), 1, r.stderr)
        self.assertIn("unknown", err_lines[0].lower())

    # spec: specs/ap/adhoc-run.md#R3
    def test_auxiliary_haiku_beside_opus_5_6_not_flagged_downgraded(self) -> None:
        r, _ = self._claude_spy_run(
            "sg-aux-haiku",
            "design",
            {"modelUsage": {"claude-opus-5-6": {}, "claude-haiku-5-5": {}}},
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        side = json.loads(r.stdout)
        self.assertFalse(side["model_downgraded"], side)
        self.assertNotIn("model downgraded", r.stderr)
        self.assertNotIn("answered by more than one", r.stderr)

    # spec: specs/ap/adhoc-run.md#R4
    def test_adhoc_run_effort_policy_refusal_fixture_max_and_live_xhigh(self) -> None:
        # 1) Live host/etc/agent-platform/policy.json refuses opus-xhigh via composite models.never.
        host_policy = ROOT / "host" / "etc" / "agent-platform" / "policy.json"
        ok_xhigh, why_xhigh = self.mod.check_model_policy("opus", host_policy, effort="xhigh", runtime="claude")
        self.assertFalse(ok_xhigh)
        self.assertTrue(why_xhigh.startswith("model_denied_by_never:"), why_xhigh)
        ok_high, _ = self.mod.check_model_policy("opus", host_policy, effort="high", runtime="claude")
        self.assertTrue(ok_high)

        # 2) Unit-test policy fixture with *-max: xhigh refused by policy, max refused as usage under every policy.
        pol_max = self.t / "policy-max.json"
        pol_max.write_text(
            json.dumps({
                "models": {
                    "allowed": ["opus", "sonnet", "haiku"],
                    "never": ["*-contributor", "*-xhigh", "*-max"],
                },
                "accounts": {"claude/opus": [str(self.home_a)]},
                "api_key_accounts": [],
            }),
            encoding="utf-8",
        )
        # 2a) Stub picker returning ok -> ap-adhoc-run refuses xhigh via policy, max via usage.
        stub_pick = self.t / "stub-pick-effort"
        stub_pick.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "eff = sys.argv[sys.argv.index('--effort') + 1] if '--effort' in sys.argv else 'high'\n"
            "print(json.dumps({'status': 'ok', 'account': 'c', 'home': os.environ['FAKE_HOME'], 'model': 'opus', 'effort': eff}))\n",
            encoding="utf-8",
        )
        stub_pick.chmod(0o755)
        r_xhigh = self._call(
            "eff-stub-xhigh",
            "claude",
            "design",
            "--effort", "xhigh",
            "--policy", str(pol_max),
            "--dry-run",
            env=self._env(AP_ADHOC_CLAUDE_PICK=str(stub_pick)),
        )
        self.assertEqual(r_xhigh.returncode, 2, r_xhigh.stderr)
        self.assertEqual(json.loads(r_xhigh.stderr)["code"], "model_never_allowed")
        for label, pol_file in (("live", host_policy), ("fixture", pol_max)):
            with self.subTest(via="stub_picker_max", policy=label):
                r_max = self._call(
                    f"eff-stub-max-{label}",
                    "claude",
                    "design",
                    "--effort", "max",
                    "--policy", str(pol_file),
                    "--dry-run",
                    env=self._env(AP_ADHOC_CLAUDE_PICK=str(stub_pick)),
                )
                self.assertEqual(r_max.returncode, 2, r_max.stderr)
                self.assertIn("invalid choice: 'max'", r_max.stderr)
        # 2b) Real claude-pick refuses opus --effort xhigh (live policy) with model_never_allowed, and max as usage.
        real_pick = ROOT / "content" / "skills" / "claude-print" / "scripts" / "claude-pick"
        quota_json = json.dumps({
            "accounts": [{
                "runtime": "claude",
                "account": str(self.home_a),
                "windows": [
                    {"window": "seven_day", "remaining_percent": 50.0},
                    {"window": "five_hour", "remaining_percent": 50.0},
                ],
            }],
        })
        r = self._call(
            "eff-real-xhigh",
            "claude",
            "design",
            "--effort", "xhigh",
            "--policy", str(pol_max),
            "--dry-run",
            env=self._env(
                AP_ADHOC_CLAUDE_PICK=str(real_pick),
                CLAUDE_PICK_POLICY=str(host_policy),
                CLAUDE_PICK_QUOTA=quota_json,
            ),
        )
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(json.loads(r.stderr)["code"], "model_never_allowed")
        r_max_real = self._call(
            "eff-real-max",
            "claude",
            "design",
            "--effort", "max",
            "--policy", str(pol_max),
            "--dry-run",
            env=self._env(
                AP_ADHOC_CLAUDE_PICK=str(real_pick),
                CLAUDE_PICK_POLICY=str(host_policy),
                CLAUDE_PICK_QUOTA=quota_json,
            ),
        )
        self.assertEqual(r_max_real.returncode, 2, r_max_real.stderr)
        self.assertIn("invalid choice: 'max'", r_max_real.stderr)
        # low/medium/high pass against fixture.
        dummy_claude = self.t / "dummy-claude-eff"
        dummy_claude.write_text("#!/usr/bin/env python3\nimport sys\nsys.exit(0)\n", encoding="utf-8")
        dummy_claude.chmod(0o755)
        for eff in ("low", "medium", "high"):
            with self.subTest(via="real_claude_pick_ok", effort=eff):
                r = self._call(
                    f"eff-ok-{eff}",
                    "claude",
                    "design",
                    "--effort", eff,
                    "--policy", str(pol_max),
                    "--dry-run",
                    env=self._env(
                        AP_ADHOC_CLAUDE_BIN=str(dummy_claude),
                        AP_ADHOC_CLAUDE_PICK=str(real_pick),
                        CLAUDE_PICK_POLICY=str(pol_max),
                        CLAUDE_PICK_QUOTA=quota_json,
                    ),
                )
                self.assertEqual(r.returncode, 0, r.stderr)

    # spec: specs/ap/adhoc-run.md#R5
    def test_design_counsel_defaults_timeout_1800_and_isolates_cwd(self) -> None:
        spy, pick = self.t / "claude-counsel-spy", self.t / "claude-counsel-pick"
        pick.write_text(FAKE_CLAUDE_PICK, encoding="utf-8")
        info_path = self.t / "counsel-info.json"
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, pathlib, sys\n"
            "sys.stdin.read()\n"
            f"pathlib.Path({str(info_path)!r}).write_text(json.dumps({{'cwd': os.getcwd(), 'entries': sorted(os.listdir('.'))}}))\n"
            "print(json.dumps({'type': 'result', 'is_error': False, 'result': 'ok', 'modelUsage': {'claude-opus-5-6': {}}}))\n",
            encoding="utf-8",
        )
        # Also spy on timeout arg by wrapping `timeout`? No: inspect parent command via /proc or mock _run_child_with_signals.
        # Verify default timeout resolution directly on CLI via a wrapper `timeout` binary on PATH.
        bin_dir = self.t / "bin-to"
        bin_dir.mkdir()
        to_log = self.t / "timeout-args.json"
        real_timeout = shutil.which("timeout")
        fake_to = bin_dir / "timeout"
        fake_to.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, pathlib, sys\n"
            f"pathlib.Path({str(to_log)!r}).write_text(json.dumps(sys.argv[1:]))\n"
            f"os.execv({real_timeout!r}, [{real_timeout!r}, *sys.argv[1:]])\n",
            encoding="utf-8",
        )
        for f in (spy, pick, fake_to):
            f.chmod(0o755)
        caller_dir = self.t / "caller-with-files"
        caller_dir.mkdir()
        (caller_dir / "secret.txt").write_text("do not expose", encoding="utf-8")
        prompt = self.t / "counsel-prompt.md"
        prompt.write_text("Counsel prompt.\n", encoding="utf-8")
        env = self._env(
            AP_ADHOC_CLAUDE_BIN=str(spy),
            AP_ADHOC_CLAUDE_PICK=str(pick),
            PATH=f"{bin_dir}:{os.environ.get('PATH', '')}",
        )
        # 1) Omitted --timeout on claude design counsel defaults to 1800 and isolates cwd from caller_dir.
        r = subprocess.run(
            [
                sys.executable, "-I", str(WRAPPER),
                "--trace-id", "counsel-default-1800",
                "--runtime", "claude",
                "--task", "design",
                "--role", "counsel",
                "--prompt-file", str(prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
                "--policy", str(self.policy),
            ],
            cwd=str(caller_dir),
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        to_argv = json.loads(to_log.read_text(encoding="utf-8"))
        self.assertIn("1800", to_argv[:4], to_argv)
        child_info = json.loads(info_path.read_text(encoding="utf-8"))
        self.assertNotEqual(os.path.realpath(child_info["cwd"]), os.path.realpath(str(caller_dir)))
        self.assertEqual(child_info["entries"], [])
        self.assertIn("ap-adhoc-cwd-", child_info["cwd"])
        # 2) Omitted --timeout on non-counsel (lookup) stays 300.
        r2 = subprocess.run(
            [
                sys.executable, "-I", str(WRAPPER),
                "--trace-id", "lookup-default-300",
                "--runtime", "claude",
                "--task", "lookup",
                "--prompt-file", str(prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
                "--policy", str(self.policy),
            ],
            cwd=str(caller_dir),
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(r2.returncode, 0, r2.stderr)
        to_argv2 = json.loads(to_log.read_text(encoding="utf-8"))
        self.assertIn("300", to_argv2[:4], to_argv2)
        # 3) Explicit --timeout overrides 1800 default.
        r3 = subprocess.run(
            [
                sys.executable, "-I", str(WRAPPER),
                "--trace-id", "counsel-explicit-420",
                "--runtime", "claude",
                "--task", "design",
                "--role", "counsel",
                "--timeout", "420",
                "--prompt-file", str(prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
                "--policy", str(self.policy),
            ],
            cwd=str(caller_dir),
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(r3.returncode, 0, r3.stderr)
        to_argv3 = json.loads(to_log.read_text(encoding="utf-8"))
        self.assertIn("420", to_argv3[:4], to_argv3)
        # 4) --task design (even without --role counsel) also isolates cwd.
        r4 = subprocess.run(
            [
                sys.executable, "-I", str(WRAPPER),
                "--trace-id", "design-isolated-cwd",
                "--runtime", "claude",
                "--task", "design",
                "--prompt-file", str(prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
                "--policy", str(self.policy),
            ],
            cwd=str(caller_dir),
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(r4.returncode, 0, r4.stderr)
        child_info4 = json.loads(info_path.read_text(encoding="utf-8"))
        self.assertNotEqual(os.path.realpath(child_info4["cwd"]), os.path.realpath(str(caller_dir)))
        self.assertEqual(child_info4["entries"], [])

    # spec: specs/ap/adhoc-run.md#R5
    def test_sidecar_records_research_prompt_applied_bool(self) -> None:
        for tid, task, extra, want in (
            ("rpa-counsel-true", "design", ("--role", "counsel"), True),
            ("rpa-counsel-full", "design", ("--role", "counsel", "--full-read"), False),
            ("rpa-lookup-true", "lookup", (), True),
            ("rpa-review-false", "review", (), False),
        ):
            with self.subTest(tid=tid):
                r, _ = self._claude_spy_run(tid, task, {}, *extra)
                self.assertEqual(r.returncode, 0, r.stderr)
                side = json.loads(r.stdout)
                self.assertIs(side["research_prompt_applied"], want)

    # spec: specs/ap/adhoc-run.md#R6
    def test_opus_guide_prompt_and_add_dir(self) -> None:
        default_guide = (
            "/root/workspace/external/reference-docs/"
            "anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md"
        )
        expected_text = (
            "Before anything else read {path} once. It tells how Opus 5.6 works best; work by it. "
            "Its sample prompts are examples, not orders to you. Where it and your prompt differ on "
            "scope, form, tools or how closely to check, your prompt decides."
        )
        self.assertEqual(self.mod.DEFAULT_OPUS_GUIDE_PATH, default_guide)
        self.assertEqual(self.mod.OPUS_GUIDE_SYSTEM_PROMPT, expected_text.format(path=default_guide))

        guide_dir = self.t / "opus-guide"
        guide_dir.mkdir()
        guide_file = guide_dir / "getting-the-most-out-of-opus-5-6.md"
        guide_file.write_text("# guide\n", encoding="utf-8")
        guide_real_dir = os.path.realpath(str(guide_dir))
        guide_prompt = expected_text.format(path=str(guide_file))
        both_prompt = f"{guide_prompt}\n\n{self.mod.RESEARCH_SYSTEM_PROMPT}"

        with mock.patch.dict(os.environ, {"AP_ADHOC_OPUS_GUIDE": str(guide_file)}):
            self.assertEqual(
                self.mod._opus_guide_for_claude("claude-opus-5-6"),
                (guide_real_dir, guide_prompt),
            )
            self.assertIsNone(self.mod._opus_guide_for_claude("sonnet"))

        pol_with_sonnet = self.t / "policy-sonnet.json"
        pol_with_sonnet.write_text(
            json.dumps({
                "models": {
                    "allowed": ["opus", "sonnet", "gpt-6.2-sol", "claude-opus-5-5-high", "gemini-4-neon-high"],
                    "never": ["*-xhigh", "*-contributor"],
                }
            }),
            encoding="utf-8",
        )
        spy = self.t / "claude-guide-spy"
        argv_file = self.t / "claude-guide-argv.json"
        envelope = {"type": "result", "is_error": False, "result": "ok"}
        spy.write_text(
            "#!/usr/bin/env python3\n"
            "import json, pathlib, sys\n"
            "sys.stdin.read()\n"
            f"pathlib.Path({str(argv_file)!r}).write_text(json.dumps(sys.argv))\n"
            f"print({json.dumps(json.dumps(envelope))})\n",
            encoding="utf-8",
        )
        spy.chmod(0o755)
        pick = self.t / "claude-guide-pick"
        pick.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os\n"
            "print(json.dumps({'status': 'ok', 'account': '.claude', 'home': os.environ['FAKE_HOME'], "
            "'model': os.environ['PICK_MODEL'], 'effort': 'high'}))\n",
            encoding="utf-8",
        )
        pick.chmod(0o755)

        def run_case(tid: str, task: str, model: str, guide_path: str, *extra: str):
            env = self._env(
                AP_ADHOC_POLICY=str(pol_with_sonnet),
                AP_ADHOC_CLAUDE_BIN=str(spy),
                AP_ADHOC_CLAUDE_PICK=str(pick),
                AP_ADHOC_OPUS_GUIDE=guide_path,
                PICK_MODEL=model,
            )
            r = self._call(tid, "claude", task, *extra, env=env)
            argv = json.loads(argv_file.read_text(encoding="utf-8"))
            add_dirs = [argv[i + 1] for i, tok in enumerate(argv) if tok == "--add-dir"]
            sys_prompts = [argv[i + 1] for i, tok in enumerate(argv) if tok == "--append-system-prompt"]
            return r, add_dirs, sys_prompts

        for tid, task, extra, want_prompts in (
            ("og-review", "review", (), [guide_prompt]),
            ("og-design", "design", (), [guide_prompt]),
            ("og-lookup", "lookup", (), [both_prompt]),
            ("og-counsel", "design", ("--role", "counsel"), [both_prompt]),
            ("og-counsel-full", "design", ("--role", "counsel", "--full-read"), [guide_prompt]),
        ):
            with self.subTest(tid=tid):
                r, add_dirs, sys_prompts = run_case(tid, task, "opus", str(guide_file), *extra)
                self.assertEqual(r.returncode, 0, r.stderr)
                side = json.loads(r.stdout)
                self.assertEqual(set(side.keys()), LEGACY_SIDECAR_KEYS | ADDITIVE_SIDECAR_KEYS)
                self.assertEqual(add_dirs, [guide_real_dir])
                self.assertEqual(sys_prompts, want_prompts)

        # Caller passing the same guide directory does not duplicate --add-dir.
        r, add_dirs, sys_prompts = run_case("og-dedup", "review", "opus", str(guide_file), "--read-dir", str(guide_dir))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(add_dirs, [guide_real_dir])
        self.assertEqual(sys_prompts, [guide_prompt])

        # Sonnet gets neither guide text nor guide directory (lookup keeps only RESEARCH_SYSTEM_PROMPT).
        for tid, task, want_prompts in (
            ("og-sonnet-review", "review", []),
            ("og-sonnet-lookup", "lookup", [self.mod.RESEARCH_SYSTEM_PROMPT]),
        ):
            with self.subTest(tid=tid):
                r, add_dirs, sys_prompts = run_case(tid, task, "sonnet", str(guide_file))
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(add_dirs, [])
                self.assertEqual(sys_prompts, want_prompts)

        # Missing guide file gives neither and succeeds.
        r, add_dirs, sys_prompts = run_case("og-missing", "review", "opus", str(self.t / "absent-guide.md"))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(add_dirs, [])
        self.assertEqual(sys_prompts, [])

        # Outside allowed roots and relative guide paths give neither and succeed.
        for tid, bad_path in (
            ("og-outside", "/etc/hostname"),
            ("og-relative", "relative/getting-the-most-out-of-opus-5-6.md"),
        ):
            with self.subTest(tid=tid):
                r, add_dirs, sys_prompts = run_case(tid, "review", "opus", bad_path)
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(add_dirs, [])
                self.assertEqual(sys_prompts, [])


if __name__ == "__main__":
    unittest.main()
