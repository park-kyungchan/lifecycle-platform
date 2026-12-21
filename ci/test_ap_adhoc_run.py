#!/usr/bin/env python3
"""Hermetic unit tests for scripts/ap-adhoc-run adversarial preamble & prompt_bytes (Wave 21 PR-2, Unit 21.2a)."""
from __future__ import annotations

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

                expected_prompt = f"{preamble}\n\n{original_text}"
                self.assertEqual(side["prompt_bytes"], len(expected_prompt.encode("utf-8")))
                self.assertEqual(self.capture.read_text(encoding="utf-8"), expected_prompt)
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
                self.assertEqual(side["prompt_bytes"], len(text.encode("utf-8")))

    def test_overflow_boundary_after_preamble_prepend(self) -> None:
        # 122,780 B < 122,880 B (MAX_AGY_PROMPT_BYTES), but after prepending preamble it overflows.
        prompt = self.t / "boundary.md"
        payload = b"a" * 122780
        self.assertLess(len(payload), self.mod.MAX_AGY_PROMPT_BYTES)
        prompt.write_bytes(payload)

        # Review task prepends preamble -> crosses MAX_AGY_PROMPT_BYTES -> prompt_too_large (exit 2)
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
        self.assertEqual(json.loads(r_rev.stderr)["code"], "prompt_too_large")

        # Bounded task skips preamble -> stays within limit -> succeeds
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
        self.assertEqual(side["prompt_bytes"], 122780)
        self.assertFalse(side["adversarial_preamble_injected"])

    def test_anti_spoofing_artifact_quoting_preamble_and_offset0_idempotence(self) -> None:
        preamble = self.mod.ADVERSARIAL_PREAMBLE_V1
        sha = self.mod.ADVERSARIAL_PREAMBLE_SHA256

        # Stage 1 design artifact whose body quotes the preamble header verbatim
        design_art = self.t / "design-quoting.md"
        art_text = f"Quoted example:\n{preamble}\nEnd quote.\n"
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
        self.assertEqual(side2["prompt_bytes"], len(already_text.encode("utf-8")))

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
        self.assertEqual(side["prompt_bytes"], len("Check opt-out.\n".encode("utf-8")))


if __name__ == "__main__":
    unittest.main()
