#!/usr/bin/env python3
"""Offline unit tests for scripts/ap-batch-claude and scripts/ap-batch-vertex."""

from __future__ import annotations

import argparse
import contextlib
import datetime as dt
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from importlib import machinery, util
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CLAUDE_BIN = ROOT / "scripts" / "ap-batch-claude"
VERTEX_BIN = ROOT / "scripts" / "ap-batch-vertex"


def load_vertex():
    loader = machinery.SourceFileLoader("ap_batch_vertex", str(VERTEX_BIN))
    spec = util.spec_from_loader("ap_batch_vertex", loader)
    mod = util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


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

    # spec: specs/ap/batch-runners.md#R5
    def test_claude_describe(self) -> None:
        # The key file is unreadable by the runner's own rule: describe must not touch it.
        os.chmod(self.key_file, 0o644)
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(CLAUDE_BIN), "describe"],
            capture_output=True, text=True, env=dict(os.environ, **self.env), check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(proc.stdout.strip().splitlines()), 1)
        out = json.loads(proc.stdout)
        self.assertEqual(out["runner"], "ap-batch-claude")
        self.assertEqual(out["source"], "tool")
        self.assertEqual(out["auth"], "key-file")
        read_at = dt.datetime.strptime(out["read_at"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=dt.timezone.utc)
        self.assertLess(abs((dt.datetime.now(dt.timezone.utc) - read_at).total_seconds()), 120)
        self.assertEqual(
            out["jobs"],
            {
                "evals": {
                    "models": ["claude-haiku-5-5", "claude-sonnet-5-5"],
                    "cap_usd": 25.0,
                    "max_tokens": 8000,
                    "max_requests": 10,
                }
            },
        )
        self.assertEqual(out["stops_usd"], {"standard": 75.0, "soak": 90.0})
        self.assertEqual(out["day_cap_usd"], 25.0)
        self.assertIn("ledger", out)
        # No value of the policy's key_file (the path, its directory, its name) and no key text.
        for secret in (str(self.key_file), self.key_file.name, "sk-ant-test-key-not-real"):
            self.assertNotIn(secret, proc.stdout)

    # spec: specs/ap/batch-runners.md#R5
    def test_claude_describe_follows_the_policy_and_its_refusal(self) -> None:
        data = json.loads(self.policy.read_text(encoding="utf-8"))
        data["api"]["jobs"]["mining"] = {"models": ["claude-haiku-5-5"]}
        data["api"]["day_cap_usd"] = 7
        self.policy.write_text(json.dumps(data), encoding="utf-8")
        rc, out = run_cmd([str(CLAUDE_BIN), "describe"], env=self.env)
        self.assertEqual(rc, 0)
        self.assertEqual(
            out["jobs"]["mining"],
            {"models": ["claude-haiku-5-5"], "cap_usd": 25.0, "max_tokens": 8000, "max_requests": 100},
        )
        self.assertEqual(out["day_cap_usd"], 7.0)
        rc, out = run_cmd([str(CLAUDE_BIN), "describe"], env=dict(self.env, AP_POLICY_FILE=str(self.base / "none")))
        self.assertEqual((rc, out["code"]), (2, "policy_not_found"))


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

    def request_file(self, name: str = "vreq.jsonl", directory: Path | None = None) -> Path:
        req = (directory or self.base) / name
        req.parent.mkdir(parents=True, exist_ok=True)
        req.write_text(
            json.dumps({"request": {"contents": [{"role": "user", "parts": [{"text": "Hi"}]}]}}) + "\n",
            encoding="utf-8",
        )
        return req

    def dry_run(self, *args: str, env: dict[str, str] | None = None) -> tuple[int, dict]:
        # An empty VERTEX_BATCH_LOCATION is unset, whatever the host's environment holds.
        merged = {"VERTEX_BATCH_LOCATION": ""}
        merged.update(env or {})
        return run_cmd([str(VERTEX_BIN), *args], env=merged)

    # spec: specs/ap/batch-runners.md#R1
    def test_vertex_generative_models_default_to_global(self) -> None:
        req = self.request_file()
        for model in ("gemini-4-neon", "gemini-3-flash-preview"):
            rc, out = self.dry_run("submit", "--model", model, "--requests", str(req), "--dry-run")
            self.assertEqual(rc, 0)
            self.assertEqual(out["location"], "global")
            self.assertEqual(out["payload"]["model"], f"publishers/google/models/{model}")
        rc, out = self.dry_run(
            "submit", "--model", "publishers/google/models/gemini-9-x", "--requests", str(req), "--dry-run"
        )
        self.assertEqual((rc, out["location"]), (0, "global"))

    # spec: specs/ap/batch-runners.md#R1
    def test_vertex_embedding_models_default_to_us_central1(self) -> None:
        req = self.request_file()
        for model in ("gemini-embedding-001", "publishers/google/models/text-embedding-9"):
            rc, out = self.dry_run("submit", "--model", model, "--requests", str(req), "--dry-run")
            self.assertEqual(rc, 0)
            self.assertEqual(out["location"], "us-central1")

    # spec: specs/ap/batch-runners.md#R1
    def test_vertex_location_flag_and_environment_win(self) -> None:
        req = self.request_file()
        base = ["submit", "--model", "gemini-4-neon", "--requests", str(req), "--dry-run"]
        rc, out = self.dry_run(*base, env={"VERTEX_BATCH_LOCATION": "europe-west4"})
        self.assertEqual((rc, out["location"]), (0, "europe-west4"))
        rc, out = self.dry_run("--location", "us-east5", *base, env={"VERTEX_BATCH_LOCATION": "europe-west4"})
        self.assertEqual((rc, out["location"]), (0, "us-east5"))
        rc, out = self.dry_run("--location", "global", "submit", "--model", "gemini-embedding-001",
                               "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["location"]), (0, "global"))
        rc, out = self.dry_run(
            "submit", "--model", "gemini-embedding-001", "--requests", str(req), "--dry-run",
            env={"VERTEX_BATCH_LOCATION": "global"},
        )
        self.assertEqual((rc, out["location"]), (0, "global"))

    # spec: specs/ap/batch-runners.md#R2
    def test_vertex_status_and_collect_find_the_job_location(self) -> None:
        vx = load_vertex()
        name = "projects/p/locations/us-central1/batchPredictionJobs/42"
        old_env = os.environ.pop("VERTEX_BATCH_LOCATION", None)
        self.addCleanup(lambda: old_env is None or os.environ.__setitem__("VERTEX_BATCH_LOCATION", old_env))
        self.assertEqual(vx.job_location_candidates(None, name), ["us-central1"])
        self.assertEqual(vx.job_location_candidates("global", name), ["us-central1"])
        self.assertEqual(vx.job_location_candidates("europe-west4", "locations/x/jobs/1"), ["europe-west4"])
        self.assertEqual(vx.job_location_candidates(None, "jobs/1"), ["global", "us-central1"])
        os.environ["VERTEX_BATCH_LOCATION"] = "global"
        self.assertEqual(vx.job_location_candidates(None, "jobs/1"), ["global"])
        del os.environ["VERTEX_BATCH_LOCATION"]

        calls: list[str] = []

        def fake_http(method, url, token, project, **kwargs):
            calls.append(url)
            if url.startswith("https://aiplatform.googleapis.com/"):
                return 404, b"not found"
            return 200, json.dumps({"name": "n", "state": "JOB_STATE_RUNNING"}).encode()

        vx.http_json = fake_http
        args = argparse.Namespace(location=None, project="p", job="batchPredictionJobs/1")
        url, code, _ = vx.locate_job(args, "tok")
        self.assertEqual(code, 200)
        self.assertEqual(
            calls,
            ["https://aiplatform.googleapis.com/v1/batchPredictionJobs/1",
             "https://us-central1-aiplatform.googleapis.com/v1/batchPredictionJobs/1"],
        )
        self.assertTrue(url.startswith("https://us-central1-"))

    # spec: specs/ap/batch-runners.md#R3
    def test_vertex_short_names_and_help(self) -> None:
        req = self.request_file()
        for model in ("gemini-4-neon", "gemini-4-carbon", "gemini-3-flash-preview", "gemini-embedding-001"):
            rc, out = self.dry_run("submit", "--model", model, "--requests", str(req), "--dry-run")
            self.assertEqual(rc, 0)
            self.assertEqual(out["payload"]["model"], f"publishers/google/models/{model}")
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(VERTEX_BIN), "submit", "--help"],
            capture_output=True, text=True, check=False,
        )
        flat = " ".join(proc.stdout.split())
        for model in ("gemini-3-flash-preview", "gemini-embedding-001", "gemini-4-neon", "gemini-4-carbon"):
            self.assertIn(model, flat)

    # spec: specs/ap/batch-runners.md#R3
    def test_vertex_refuses_unsupported_model(self) -> None:
        req = self.base / "vreq.jsonl"
        req.write_text("{}\n", encoding="utf-8")
        rc, out = self.dry_run("submit", "--model", "gemini-1.0-old", "--requests", str(req), "--dry-run")
        self.assertEqual(rc, 2)
        self.assertEqual(out["code"], "unsupported_model")

    # spec: specs/ap/batch-runners.md#R4
    def test_vertex_refuses_academy_pii_paths(self) -> None:
        dirs = [
            "edu-x", "education-notes", "academy-q", "consultations", "students", "student-records",
            "evals/lesson", "work/EDU-Y/data",
        ]
        # No gcloud on PATH: a refusal comes before any token is read.
        empty = self.base / "empty-bin"
        empty.mkdir()
        for sub in dirs:
            req = self.request_file(directory=self.base / sub)
            for extra in (["--dry-run"], []):
                rc, out = self.dry_run(
                    "submit", "--model", "gemini-4-neon", "--requests", str(req), *extra,
                    env={"PATH": str(empty)},
                )
                self.assertEqual((rc, out["code"]), (2, "academy_path"), sub)
        link = self.base / "plain.jsonl"
        link.symlink_to(self.request_file(directory=self.base / "edu-x"))
        rc, out = self.dry_run(
            "submit", "--model", "gemini-4-neon", "--requests", str(link), "--dry-run", env={"PATH": str(empty)}
        )
        self.assertEqual((rc, out["code"]), (2, "academy_path"))


    # spec: specs/ap/batch-runners.md#R5
    def test_vertex_describe(self) -> None:
        vx = load_vertex()
        empty = self.base / "empty-bin"
        empty.mkdir()
        # No gcloud on PATH and a project, bucket and location in the environment: none may show.
        env = {
            "PATH": str(empty),
            "VERTEX_PROJECT": "sentinel-project-id",
            "VERTEX_BATCH_BUCKET": "sentinel-bucket-name",
            "VERTEX_BATCH_LOCATION": "sentinel-location",
        }
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(VERTEX_BIN), "describe"],
            capture_output=True, text=True, env=dict(os.environ, **env), check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(proc.stdout.strip().splitlines()), 1)
        out = json.loads(proc.stdout)
        self.assertEqual((out["runner"], out["source"], out["auth"]), ("ap-batch-vertex", "tool", "gcloud-adc"))
        self.assertIsNone(out["ledger"])
        self.assertIsNone(out["caps"])
        dt.datetime.strptime(out["read_at"], "%Y-%m-%dT%H:%M:%SZ")
        self.assertEqual(
            {m["name"]: (m["resource"], m["default_location"]) for m in out["models"]},
            {
                "gemini-3-flash-preview": ("publishers/google/models/gemini-3-flash-preview", "global"),
                "gemini-embedding-001": ("publishers/google/models/gemini-embedding-001", "us-central1"),
                "gemini-4-neon": ("publishers/google/models/gemini-4-neon", "global"),
                "gemini-4-carbon": ("publishers/google/models/gemini-4-carbon", "global"),
            },
        )
        self.assertIn("VERTEX_BATCH_LOCATION", out["location_rule"])
        for private in ("sentinel-project-id", "sentinel-bucket-name", "sentinel-location",
                        vx.DEFAULT_PROJECT, vx.DEFAULT_BUCKET):
            self.assertNotIn(private, proc.stdout)

    # spec: specs/ap/batch-runners.md#R5
    def test_vertex_describe_reads_the_table_submit_uses(self) -> None:
        vx = load_vertex()

        def refuse(*_a, **_k):
            raise AssertionError("describe must not use the network or a token")

        vx.http_json = refuse
        vx.adc_token = refuse
        vx.urllib.request.urlopen = refuse
        vx.SUPPORTED_MODELS["gemini-9-new"] = "publishers/google/models/gemini-9-new"
        vx.SUPPORTED_MODELS["text-embedding-9"] = "publishers/google/models/text-embedding-9"
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
            vx.build_parser().parse_args(["describe"]).func(argparse.Namespace())
        self.assertEqual(ctx.exception.code, 0)
        out = json.loads(buf.getvalue())
        listed = {m["name"]: m for m in out["models"]}
        self.assertEqual(listed["gemini-9-new"]["default_location"], "global")
        self.assertEqual(listed["text-embedding-9"]["default_location"], "us-central1")
        for name in listed:
            # What describe lists, submit's name resolution accepts, and on the listed location.
            self.assertEqual(vx.resolve_model_resource(name), listed[name]["resource"])
            self.assertEqual(vx.default_location(listed[name]["resource"]), listed[name]["default_location"])
        self.assertEqual(set(listed), set(vx.SUPPORTED_MODELS))


if __name__ == "__main__":
    unittest.main()
