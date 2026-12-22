#!/usr/bin/env python3
"""Hermetic unit tests for scripts/ap-adhoc-run adversarial preamble & prompt_bytes (Wave 21 PR-2, Unit 21.2a)."""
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
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
WRAPPER = ROOT / "scripts" / "ap-adhoc-run"
RSI_SPEC = ROOT / "specs" / "ap" / "rsi.md"

PREAMBLE_BLOCK_RE = re.compile(
    r"```text adversarial-preamble-v1\n(.*?)\n```", re.DOTALL
)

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
    "adversarial_preamble_injected",
    "adversarial_preamble_sha256",
    "adversarial_preamble_opt_out",
    "permission_denied_observed",
    "tokens",
    "token_telemetry_status",
    "attempts",
    "design_key",
    "lead_decision",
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
if sys.argv[sys.argv.index("--task") + 1] != "review":
    assert "--allow-non-review" in sys.argv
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


class AdversarialPreambleUnitTest(unittest.TestCase):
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
        })
        env.update(extra)
        return env

    def _run(self, *args: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["python3", "-I", "-B", str(WRAPPER), *args],
            env=self._env() if env is None else env,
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

    def test_time_limit_reaches_1800_seconds(self) -> None:
        r = self._call("t-1800", "agy", "bounded", "--timeout", "1800", "--dry-run")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_size_refusal_names_the_limit_and_the_prompt_size(self) -> None:
        (self.t / "call.md").write_bytes(b"x" * (121 * 1024))
        size = len(self.mod.apply_agy_no_tools_preamble("x" * (121 * 1024)).encode("utf-8"))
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

    # spec: specs/ap/rsi.md#R5
    def test_single_source_preamble_matches_rsi_spec_verbatim(self) -> None:
        spec_text = RSI_SPEC.read_text(encoding="utf-8")
        m = PREAMBLE_BLOCK_RE.search(spec_text)
        self.assertIsNotNone(m, "ADVERSARIAL_PREAMBLE_V1 block missing from specs/ap/rsi.md")
        assert m is not None
        spec_block = m.group(1).rstrip("\n")
        wrapper_block = self.mod.ADVERSARIAL_PREAMBLE_V1.rstrip("\n")
        self.assertEqual(wrapper_block, spec_block)
        expected_sha = hashlib.sha256(wrapper_block.encode("utf-8")).hexdigest()
        self.assertEqual(self.mod.ADVERSARIAL_PREAMBLE_SHA256, expected_sha)

    def test_helper_apply_adversarial_preamble_semantics(self) -> None:
        preamble = self.mod.ADVERSARIAL_PREAMBLE_V1
        sha = self.mod.ADVERSARIAL_PREAMBLE_SHA256

        # review & design inject at offset 0
        for task in ("review", "design"):
            out, injected, got_sha = self.mod.apply_adversarial_preamble("Body.\n", task, False)
            self.assertTrue(injected)
            self.assertEqual(got_sha, sha)
            self.assertEqual(out, f"{preamble}\n\nBody.\n")

            # offset-0 idempotence
            out2, injected2, got_sha2 = self.mod.apply_adversarial_preamble(out, task, False)
            self.assertFalse(injected2)
            self.assertEqual(got_sha2, sha)
            self.assertEqual(out2, out)

            # opt-out suppresses injection
            out3, injected3, got_sha3 = self.mod.apply_adversarial_preamble("Body.\n", task, True)
            self.assertFalse(injected3)
            self.assertIsNone(got_sha3)
            self.assertEqual(out3, "Body.\n")

        # non-adversarial tasks untouched
        for task in ("bounded", "extract", "debug"):
            out, injected, got_sha = self.mod.apply_adversarial_preamble("Body.\n", task, False)
            self.assertFalse(injected)
            self.assertIsNone(got_sha)
            self.assertEqual(out, "Body.\n")

        # non-offset-0 occurrence must NOT suppress injection
        quoted = f"Context:\n{preamble}\n"
        out, injected, got_sha = self.mod.apply_adversarial_preamble(quoted, "review", False)
        self.assertTrue(injected)
        self.assertEqual(got_sha, sha)
        self.assertTrue(out.startswith(f"{preamble}\n\nContext:\n"))

    def test_review_and_design_inject_telemetry_preserve_prompt_and_clean_snapshot(self) -> None:
        preamble = self.mod.ADVERSARIAL_PREAMBLE_V1
        sha = self.mod.ADVERSARIAL_PREAMBLE_SHA256

        for task in ("review", "design"):
            with self.subTest(task=task):
                prompt = self.t / f"prompt-{task}.md"
                original_text = f"Evaluate {task} target carefully.\n"
                prompt.write_text(original_text, encoding="utf-8")
                if self.capture.exists():
                    self.capture.unlink()

                r = self._run(
                    "--trace-id", f"adv-{task}",
                    "--runtime", "agy",
                    "--task", task,
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                )
                self.assertEqual(r.returncode, 0, r.stderr)
                side = json.loads((self.runs / f"adv-{task}.run.json").read_text(encoding="utf-8"))

                # Backwards compatibility: all legacy keys preserved + 4 additive keys
                self.assertEqual(set(side.keys()), LEGACY_SIDECAR_KEYS | ADDITIVE_SIDECAR_KEYS)
                self.assertTrue(side["adversarial_preamble_injected"])
                self.assertEqual(side["adversarial_preamble_sha256"], sha)
                self.assertFalse(side["adversarial_preamble_opt_out"])

                expected_prompt = self.mod.apply_agy_no_tools_preamble(
                    f"{preamble}\n\n{original_text}",
                    adversarial_preamble_injected=True,
                )
                self.assertEqual(side["prompt_bytes"], len(expected_prompt.encode("utf-8")))
                self.assertEqual(self.capture.read_text(encoding="utf-8"), expected_prompt)
                self.assertIn(self.mod.AGY_NO_TOOLS_PREAMBLE, expected_prompt)
                # Original caller prompt file untouched
                self.assertEqual(prompt.read_text(encoding="utf-8"), original_text)
                # No leftover temp snapshot files in TMPDIR
                leftovers = list(self.tmp_dir.glob(".ap-adhoc-prompt-*.md"))
                self.assertEqual(leftovers, [])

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
        orig_argv = [
            "--trace-id", "snap-0600",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt),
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

    def test_non_adversarial_tasks_untouched(self) -> None:
        for task in ("bounded", "extract"):
            with self.subTest(task=task):
                prompt = self.t / f"p-{task}.md"
                text = f"Task {task} payload.\n"
                prompt.write_text(text, encoding="utf-8")
                r = self._run(
                    "--trace-id", f"plain-{task}",
                    "--runtime", "agy",
                    "--task", task,
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                    "--dry-run",
                )
                self.assertEqual(r.returncode, 0, r.stderr)
                side = json.loads((self.runs / f"plain-{task}.run.json").read_text(encoding="utf-8"))
                self.assertFalse(side["adversarial_preamble_injected"])
                self.assertIsNone(side["adversarial_preamble_sha256"])
                self.assertFalse(side["adversarial_preamble_opt_out"])
                self.assertEqual(side["prompt_bytes"], len(self.mod.apply_agy_no_tools_preamble(text).encode("utf-8")))

    def test_overflow_boundary_after_preamble_prepend(self) -> None:
        # Payload fits with AGY_NO_TOOLS_PREAMBLE alone, but overflows once ADVERSARIAL_PREAMBLE_V1 is prepended.
        prompt = self.t / "boundary.md"
        no_tools_overhead = len(self.mod.apply_agy_no_tools_preamble("").encode("utf-8"))
        payload = b"a" * (self.mod.MAX_AGY_PROMPT_BYTES - no_tools_overhead - 50)
        self.assertLess(len(payload) + no_tools_overhead, self.mod.MAX_AGY_PROMPT_BYTES)
        prompt.write_bytes(payload)

        # Review task prepends preamble -> crosses MAX_AGY_PROMPT_BYTES -> context_size_exceeded (exit 2)
        r_rev = self._run(
            "--trace-id", "overflow-review",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            "--dry-run",
        )
        self.assertEqual(r_rev.returncode, 2)
        self.assertEqual(json.loads(r_rev.stderr)["code"], "context_size_exceeded")

        # Bounded task skips adversarial preamble -> stays within limit -> succeeds
        r_bnd = self._run(
            "--trace-id", "overflow-bounded",
            "--runtime", "agy",
            "--task", "bounded",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            "--dry-run",
        )
        self.assertEqual(r_bnd.returncode, 0, r_bnd.stderr)
        side = json.loads((self.runs / "overflow-bounded.run.json").read_text(encoding="utf-8"))
        self.assertEqual(side["prompt_bytes"], len(payload) + no_tools_overhead)
        self.assertFalse(side["adversarial_preamble_injected"])

    def test_anti_spoofing_artifact_quoting_preamble_and_offset0_idempotence(self) -> None:
        preamble = self.mod.ADVERSARIAL_PREAMBLE_V1
        sha = self.mod.ADVERSARIAL_PREAMBLE_SHA256

        # Stage 1 design artifact whose body quotes the preamble header verbatim
        design_art = self.t / "design-quoting.md"
        art_text = (
            f"Quoted example:\n{preamble}\nEnd quote.\n\n"
            "## Ontology\n\nnone: test fixture\n\n## Null hypothesis\n\n- `NO`: **REJECTED**.\n"
        )
        design_art.write_text(art_text, encoding="utf-8")
        art_sha = hashlib.sha256(design_art.read_bytes()).hexdigest()
        s1 = self.runs / "s1-quote.run.json"
        s1.write_text(json.dumps({
            "trace_id": "s1-quote",
            "task_class": "design",
            "runtime": "agy",
            "model": "gemini-4-neon-high",
            "model_family": "google",
            "exit_code": 0,
            "dry_run": False,
            "timed_out": False,
            "failure_reason": None,
            "output_bytes": len(design_art.read_bytes()),
            "output_sha256": art_sha,
        }), encoding="utf-8")
        fake_ap = self.t / "fake-ap-spoof"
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

        caller_prompt = self.t / "caller-review.md"
        caller_prompt.write_text("Review the attached design.\n", encoding="utf-8")
        r = self._run(
            "--trace-id", "s2-spoof-check",
            "--runtime", "codex",
            "--task", "review",
            "--author-sidecar", str(s1),
            "--target-artifact", str(design_art),
            "--prompt-file", str(caller_prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            env=self._env(AP_ADHOC_AP_BIN=str(fake_ap)),
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        side = json.loads((self.runs / "s2-spoof-check.run.json").read_text(encoding="utf-8"))
        self.assertTrue(side["adversarial_preamble_injected"])
        self.assertEqual(side["adversarial_preamble_sha256"], sha)
        self.assertEqual(side["target_artifact_sha256"], art_sha)
        captured = self.capture.read_text(encoding="utf-8")
        self.assertTrue(captured.startswith(f"{preamble}\n\nReview the attached design.\n"))
        self.assertIn(f"--- VERIFIED TARGET ARTIFACT (sha256={art_sha}) ---", captured)
        self.assertEqual(side["prompt_bytes"], len(captured.encode("utf-8")))

        # Offset-0 idempotence when caller prompt already starts with ADVERSARIAL_PREAMBLE_V1
        already_prompt = self.t / "already.md"
        already_text = f"{preamble}\n\nAlready framed.\n"
        already_prompt.write_text(already_text, encoding="utf-8")
        r2 = self._run(
            "--trace-id", "s2-idempotent",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(already_prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            "--dry-run",
        )
        self.assertEqual(r2.returncode, 0, r2.stderr)
        side2 = json.loads((self.runs / "s2-idempotent.run.json").read_text(encoding="utf-8"))
        self.assertFalse(side2["adversarial_preamble_injected"])
        self.assertEqual(side2["adversarial_preamble_sha256"], sha)
        self.assertFalse(side2["adversarial_preamble_opt_out"])
        self.assertEqual(side2["prompt_bytes"], len(self.mod.apply_agy_no_tools_preamble(already_text).encode("utf-8")))

    def test_idempotent_offset0_still_passes_immutable_snapshot_to_child(self) -> None:
        preamble = self.mod.ADVERSARIAL_PREAMBLE_V1
        sha = self.mod.ADVERSARIAL_PREAMBLE_SHA256
        prompt = self.t / "toctou.md"
        original_text = f"{preamble}\n\nInitial framed prompt.\n"
        prompt.write_text(original_text, encoding="utf-8")

        # Mutate the original prompt file right before child executes to simulate TOCTOU.
        orig_subprocess_run = subprocess.run
        tampered = {"done": False}

        def tampering_run(cmd, *args, **kwargs):
            if not tampered["done"] and str(self.spy_codex) in [str(x) for x in cmd]:
                tampered["done"] = True
                prompt.write_text("TAMPERED NO PREAMBLE\n", encoding="utf-8")
            return orig_subprocess_run(cmd, *args, **kwargs)

        saved_env = dict(os.environ)
        try:
            os.environ.update(self._env(TOCTOU_PROMPT=str(prompt)))
            subprocess.run = tampering_run  # type: ignore[assignment]
            rc = self.mod.main([
                "--trace-id", "toctou-idemp",
                "--runtime", "codex",
                "--task", "review",
                "--prompt-file", str(prompt),
                "--out", str(self.out),
                "--runs-dir", str(self.runs),
            ])
        finally:
            subprocess.run = orig_subprocess_run  # type: ignore[assignment]
            os.environ.clear()
            os.environ.update(saved_env)

        self.assertEqual(rc, 0)
        self.assertTrue(tampered["done"])
        captured = self.capture.read_text(encoding="utf-8")
        # Child MUST receive the immutable snapshot (original preamble + body), NOT tampered text.
        self.assertEqual(captured, original_text)
        side = json.loads((self.runs / "toctou-idemp.run.json").read_text(encoding="utf-8"))
        self.assertFalse(side["adversarial_preamble_injected"])
        self.assertEqual(side["adversarial_preamble_sha256"], sha)
        self.assertEqual(side["prompt_bytes"], len(original_text.encode("utf-8")))
        self.assertEqual(list(self.tmp_dir.glob(".ap-adhoc-prompt-*.md")), [])

    def test_opt_out_refused_under_production_policy_and_allowed_in_test_policy(self) -> None:
        prompt = self.t / "optout.md"
        prompt.write_text("Check opt-out.\n", encoding="utf-8")

        # Production policy (default /etc/agent-platform/policy.json) -> exit 2 before any subprocess
        prod_env = self._env()
        prod_env.pop("AP_ADHOC_POLICY", None)
        r_prod = self._run(
            "--trace-id", "optout-prod",
            "--runtime", "agy",
            "--task", "review",
            "--no-adversarial-preamble",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            "--dry-run",
            env=prod_env,
        )
        self.assertEqual(r_prod.returncode, 2)
        self.assertEqual(json.loads(r_prod.stderr)["code"], "opt_out_forbidden_under_production_policy")

        # Verify subprocess.run call count is strictly 0 when refused under production policy.
        sub_calls: list[object] = []
        orig_subprocess_run = subprocess.run

        def spy_sub(*args, **kwargs):
            sub_calls.append(args)
            return orig_subprocess_run(*args, **kwargs)

        saved_env = dict(os.environ)
        try:
            os.environ.clear()
            os.environ.update(prod_env)
            subprocess.run = spy_sub  # type: ignore[assignment]
            with self.assertRaises(SystemExit) as cm:
                self.mod.main([
                    "--trace-id", "optout-prod-zero-sub",
                    "--runtime", "agy",
                    "--task", "review",
                    "--no-adversarial-preamble",
                    "--prompt-file", str(prompt),
                    "--out", str(self.out),
                    "--runs-dir", str(self.runs),
                ])
        finally:
            subprocess.run = orig_subprocess_run  # type: ignore[assignment]
            os.environ.clear()
            os.environ.update(saved_env)

        self.assertEqual(cm.exception.code, 2)
        self.assertEqual(len(sub_calls), 0)

        # Non-production test policy -> allowed, injected=False, sha256=None, opt_out=True
        r_test = self._run(
            "--trace-id", "optout-test",
            "--runtime", "agy",
            "--task", "review",
            "--no-adversarial-preamble",
            "--prompt-file", str(prompt),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
            "--dry-run",
        )
        self.assertEqual(r_test.returncode, 0, r_test.stderr)
        side = json.loads((self.runs / "optout-test.run.json").read_text(encoding="utf-8"))
        self.assertFalse(side["adversarial_preamble_injected"])
        self.assertIsNone(side["adversarial_preamble_sha256"])
        self.assertTrue(side["adversarial_preamble_opt_out"])
        self.assertEqual(side["prompt_bytes"], len(self.mod.apply_agy_no_tools_preamble("Check opt-out.\n").encode("utf-8")))

    def test_agy_no_tools_context_file_and_post_assembly_context_size_exceeded(self) -> None:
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
        self.assertTrue(captured.startswith(self.mod.AGY_NO_TOOLS_PREAMBLE))
        self.assertIn("first context snippet", captured)
        self.assertIn("second context snippet", captured)
        # Codex must NOT receive AGY_NO_TOOLS_PREAMBLE.
        if self.capture.exists():
            self.capture.unlink()
        r_cx = self._run(
            "--trace-id", "codex-no-agy-preamble",
            "--runtime", "codex",
            "--task", "review",
            "--prompt-file", str(prompt),
            "--context-file", str(ctx1),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r_cx.returncode, 0, r_cx.stderr)
        self.assertNotIn("AGY NO-TOOLS PREAMBLE", self.capture.read_text(encoding="utf-8"))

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


    def test_agy_no_tools_preserves_leading_blank_lines_of_inline_target(self) -> None:
        inline_target = "\n\n\n# Design\n\n## Ontology\n\n| row |\n"
        target_bytes = inline_target.encode("utf-8")
        adv_prompt, injected, _ = self.mod.apply_adversarial_preamble(inline_target, "review", False)
        self.assertTrue(injected)
        agy_prompt = self.mod.apply_agy_no_tools_preamble(
            adv_prompt,
            adversarial_preamble_injected=injected,
        )
        expected_prefix = (
            f"{self.mod.ADVERSARIAL_PREAMBLE_V1}\n\n"
            f"{self.mod.AGY_NO_TOOLS_PREAMBLE}\n\n"
        )
        self.assertTrue(agy_prompt.startswith(expected_prefix))
        self.assertEqual(agy_prompt[len(expected_prefix):].encode("utf-8"), target_bytes)
        # Idempotent on repeated application.
        self.assertEqual(self.mod.apply_agy_no_tools_preamble(agy_prompt), agy_prompt)

        # End-to-end AGY CLI run preserves exact target bytes after the two preambles.
        prompt_file = self.t / "inline-leading-blanks.md"
        prompt_file.write_bytes(target_bytes)
        if self.capture.exists():
            self.capture.unlink()
        r = self._run(
            "--trace-id", "agy-leading-blanks",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt_file),
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        captured_bytes = self.capture.read_bytes()
        prefix_bytes = expected_prefix.encode("utf-8")
        self.assertTrue(captured_bytes.startswith(prefix_bytes))
        self.assertEqual(captured_bytes[len(prefix_bytes):], target_bytes)

    def test_agy_no_tools_preserves_target_with_single_newline_and_offset0_preamble(self) -> None:
        preamble = self.mod.ADVERSARIAL_PREAMBLE_V1
        no_tools = self.mod.AGY_NO_TOOLS_PREAMBLE

        # Case 1: prompt starts with ADVERSARIAL_PREAMBLE_V1 + "\n" + target (not injected).
        # Leading "\n" in rest MUST NOT be stripped so exact target_bytes remain intact.
        for target in ("# Design\n\n## Ontology\n\n| row |\n", "\n# Leading blank\n"):
            with self.subTest(target=target):
                prompt_text = f"{preamble}\n{target}"
                target_bytes = f"\n{target}".encode("utf-8")
                final_prompt = self.mod.apply_agy_no_tools_preamble(
                    prompt_text,
                    adversarial_preamble_injected=False,
                    target_bytes=target_bytes,
                )
                self.assertTrue(final_prompt.startswith(f"{preamble}\n\n{no_tools}\n\n\n{target}"))
                self.assertIn(target_bytes, final_prompt.encode("utf-8"))
                self.assertIn(target.encode("utf-8"), final_prompt.encode("utf-8"))
                self.assertEqual(
                    self.mod.apply_agy_no_tools_preamble(
                        final_prompt,
                        adversarial_preamble_injected=False,
                        target_bytes=target_bytes,
                    ),
                    final_prompt,
                )

        # Case 2: target itself starts with offset-0 ADVERSARIAL_PREAMBLE_V1.
        # Both preambles are placed before target_bytes so the artifact stays intact and contiguous.
        target_with_preamble = f"{preamble}\n# Design\n\nBody text.\n"
        target_with_preamble_bytes = target_with_preamble.encode("utf-8")
        final_offset0 = self.mod.apply_agy_no_tools_preamble(
            target_with_preamble,
            adversarial_preamble_injected=False,
            target_bytes=target_with_preamble_bytes,
        )
        self.assertEqual(final_offset0, f"{preamble}\n\n{no_tools}\n\n{target_with_preamble}")
        self.assertIn(target_with_preamble_bytes, final_offset0.encode("utf-8"))
        self.assertLess(final_offset0.index(no_tools), final_offset0.index(target_with_preamble))
        self.assertEqual(
            self.mod.apply_agy_no_tools_preamble(
                final_offset0,
                adversarial_preamble_injected=False,
                target_bytes=target_with_preamble_bytes,
            ),
            final_offset0,
        )

        # End-to-end AGY CLI run with --target-artifact starting with ADVERSARIAL_PREAMBLE_V1.
        prompt_file = self.t / "offset0-target.md"
        prompt_file.write_bytes(target_with_preamble_bytes)
        if self.capture.exists():
            self.capture.unlink()
        r = self._run(
            "--trace-id", "agy-offset0-target",
            "--runtime", "agy",
            "--task", "review",
            "--prompt-file", str(prompt_file),
            "--target-artifact", str(prompt_file),
            "--author-family", "openai",
            "--out", str(self.out),
            "--runs-dir", str(self.runs),
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        captured_bytes = self.capture.read_bytes()
        self.assertIn(target_with_preamble_bytes, captured_bytes)
        self.assertIn(no_tools.encode("utf-8"), captured_bytes)
        self.assertEqual(captured_bytes, final_offset0.encode("utf-8"))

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


if __name__ == "__main__":
    unittest.main()
