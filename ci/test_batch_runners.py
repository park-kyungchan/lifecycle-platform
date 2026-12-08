#!/usr/bin/env python3
"""Offline unit tests for scripts/ap-batch-claude and scripts/ap-batch-vertex."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CLAUDE_BIN = ROOT / "scripts" / "ap-batch-claude"
VERTEX_BIN = ROOT / "scripts" / "ap-batch-vertex"


def run_cmd(cmd: list[str], env: dict[str, str] | None = None) -> tuple[int, dict]:
    merged = dict(os.environ)
    if env:
        merged.update(env)
    full_cmd = [sys.executable, "-I", "-B", *cmd]
    proc = subprocess.run(full_cmd, capture_output=True, text=True, env=merged, check=False)
    self_out = proc.stdout.strip().splitlines()[-1] if proc.stdout.strip() else "{}"
    data = json.loads(self_out)
    if proc.stderr.strip():
        data["_stderr"] = proc.stderr.strip()
    return proc.returncode, data


class TestClaudeBatchRunner(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name)
        self.policy = self.base / "policy.json"
        self.ledger = self.base / "ledger.jsonl"
        self.key_file = self.base / "anthropic-key"
        self.key_file.write_text("sk-ant-test-key-not-real\n", encoding="ascii")
        os.chmod(self.key_file, 0o600)
        self.policy.write_text(
            json.dumps(
                {
                    "api": {
                        "key_file": str(self.key_file),
                        "stops_usd": {"standard": 75, "soak": 90},
                        "day_cap_usd": 25,
                        "jobs": {
                            "evals": {
                                "cap_usd": 25,
                                "models": ["claude-haiku-5-5", "claude-sonnet-5-5"],
                                "max_tokens": 8000,
                                "max_requests": 10,
                            }
                        },
                    }
                }
            ),
            encoding="utf-8",
        )
        self.env = {
            "AP_POLICY_FILE": str(self.policy),
            "AP_CLAUDE_BATCH_LEDGER": str(self.ledger),
            "AP_CLAUDE_KEY_FILE": str(self.key_file),
            "AP_BATCH_NOW": "2026-12-08T12:00:00Z",
        }

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_budget_standard_and_soak_queues(self) -> None:
        rc, out = run_cmd([str(CLAUDE_BIN), "budget"], env=self.env)
        self.assertEqual(rc, 0)
        self.assertEqual(out["active_queue"], "standard")
        self.assertEqual(out["remaining_active_stop_usd"], 75.0)

        soak_env = dict(self.env, AP_BATCH_NOW="2026-12-27T12:00:00Z")
        rc, out = run_cmd([str(CLAUDE_BIN), "budget"], env=soak_env)
        self.assertEqual(rc, 0)
        self.assertEqual(out["active_queue"], "soak")
        self.assertEqual(out["remaining_active_stop_usd"], 90.0)

    def test_dry_run_and_cache_system(self) -> None:
        req = self.base / "req.jsonl"
        req.write_text(
            json.dumps(
                {
                    "custom_id": "case-1",
                    "params": {
                        "model": "claude-haiku-5-5",
                        "max_tokens": 1000,
                        "system": "You are a strict verifier.",
                        "messages": [{"role": "user", "content": "Hello"}],
                    },
                }
            )
            + "\n",
            encoding="utf-8",
        )
        rc, out = run_cmd(
            [str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(req), "--cache-system", "--dry-run"],
            env=self.env,
        )
        self.assertEqual(rc, 0)
        self.assertTrue(out["dry_run"])
        self.assertTrue(out["cache_system"])
        self.assertEqual(out["requests"], 1)
        self.assertGreater(out["reserved_usd"], 0.0)
        self.assertLess(out["reserved_usd"], 0.05)

    def test_refuses_academy_pii_paths(self) -> None:
        edu_dir = self.base / "edu-lessons"
        edu_dir.mkdir()
        req = edu_dir / "req.jsonl"
        req.write_text("{}\n", encoding="utf-8")
        rc, out = run_cmd(
            [str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(req), "--dry-run"],
            env=self.env,
        )
        self.assertEqual(rc, 2)
        self.assertEqual(out["code"], "academy_path")

    def test_refuses_over_monthly_stop(self) -> None:
        self.ledger.write_text(
            json.dumps(
                {
                    "batch_id": "msgbatch_prev",
                    "job": "drift",
                    "started_at": "2026-12-02T00:00:00Z",
                    "settled_usd": 74.999,
                }
            )
            + "\n",
            encoding="utf-8",
        )
        req = self.base / "req.jsonl"
        req.write_text(
            json.dumps(
                {
                    "custom_id": "case-1",
                    "params": {
                        "model": "claude-sonnet-5-5",
                        "max_tokens": 4000,
                        "messages": [{"role": "user", "content": "Check"}],
                    },
                }
            )
            + "\n",
            encoding="utf-8",
        )
        rc, out = run_cmd(
            [str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(req), "--dry-run"],
            env=self.env,
        )
        self.assertEqual(rc, 2)
        self.assertEqual(out["code"], "budget_exceeded")

        # On soak day (Dec 27), the same request fits under $90 soak stop!
        soak_env = dict(self.env, AP_BATCH_NOW="2026-12-27T12:00:00Z")
        rc, out = run_cmd(
            [str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(req), "--dry-run"],
            env=soak_env,
        )
        self.assertEqual(rc, 0)
        self.assertEqual(out["queue"], "soak")

    def test_refuses_world_readable_key_file(self) -> None:
        os.chmod(self.key_file, 0o644)
        rc, out = run_cmd([str(CLAUDE_BIN), "models"], env=self.env)
        self.assertEqual(rc, 2)
        self.assertEqual(out["code"], "key_group_or_other_access")


class TestVertexBatchRunner(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_vertex_dry_run_flash_and_embedding(self) -> None:
        req = self.base / "vreq.jsonl"
        req.write_text(
            json.dumps({"request": {"contents": [{"role": "user", "parts": [{"text": "Hi"}]}]}}) + "\n",
            encoding="utf-8",
        )
        for model in ("gemini-3-flash-preview", "gemini-embedding-001"):
            rc, out = run_cmd(
                [str(VERTEX_BIN), "submit", "--model", model, "--requests", str(req), "--dry-run"]
            )
            self.assertEqual(rc, 0)
            self.assertTrue(out["dry_run"])
            self.assertEqual(out["payload"]["model"], f"publishers/google/models/{model}")
            self.assertEqual(out["requests"], 1)

    def test_vertex_refuses_unsupported_model(self) -> None:
        req = self.base / "vreq.jsonl"
        req.write_text("{}\n", encoding="utf-8")
        rc, out = run_cmd(
            [str(VERTEX_BIN), "submit", "--model", "gemini-1.0-old", "--requests", str(req), "--dry-run"]
        )
        self.assertEqual(rc, 2)
        self.assertEqual(out["code"], "unsupported_model")


if __name__ == "__main__":
    unittest.main()
