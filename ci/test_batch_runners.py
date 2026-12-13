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


def load_claude():
    loader = machinery.SourceFileLoader("ap_batch_claude", str(CLAUDE_BIN))
    spec = util.spec_from_loader("ap_batch_claude", loader)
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
    NOW = "2026-12-13T12:00:00Z"

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name)
        self.bin_dir = self.base / "bin"
        self.bin_dir.mkdir()
        self.policy = self.base / "policy.json"
        self.prices = self.base / "prices.tsv"
        self.ledger = self.base / "ledger-dir" / "vertex-ledger.jsonl"
        self.write_policy()
        self.write_prices()
        self.write_fake_ont(self.default_pools())

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write_policy(
        self,
        models: list[str] | None = None,
        day_cap_usd: float = 10,
        repositories: dict | None = None,
    ) -> None:
        data: dict = {
            "batch": {
                "vertex": {
                    "models": models
                    if models is not None
                    else [
                        "gemini-3-flash-preview",
                        "gemini-4-neon",
                        "gemini-4-carbon",
                        "gemini-embedding-001",
                    ],
                    "day_cap_usd": day_cap_usd,
                }
            }
        }
        if repositories is not None:
            data["repositories"] = repositories
        self.policy.write_text(json.dumps(data), encoding="utf-8")

    def write_prices(self, extra: str = "") -> None:
        rows = [
            "gemini-3-flash-preview@global\tinput\t0.5",
            "gemini-3-flash-preview@global\toutput\t3",
            "gemini-3-flash-preview@global\tcache_read\t0.05",
            "gemini-4-neon@global\tinput\t3",
            "gemini-4-neon@global\toutput\t15",
            "gemini-4-neon@global\tcache_read\t0.15",
            "gemini-4-neon@europe-west4\tinput\t3",
            "gemini-4-neon@europe-west4\toutput\t15",
            "gemini-4-neon@us-east5\tinput\t3",
            "gemini-4-neon@us-east5\toutput\t15",
            "gemini-4-carbon@global\tinput\t4",
            "gemini-4-carbon@global\toutput\t20",
            "gemini-4-carbon@global\tcache_read\t0.2",
            "gemini-embedding-001@us-central1\tinput\t0.15",
            "gemini-embedding-001@global\tinput\t0.15",
        ]
        if extra:
            rows.append(extra.strip())
        self.prices.write_text("\n".join(rows) + "\n", encoding="utf-8")

    def default_pools(
        self,
        monthly_krw: int = 150000,
        trial_krw: int = 300000,
        through: str = "2026-12-13 10:00:00+00",
        updated_at: str = "2026-12-13T11:00:00Z",
        trial_expires: str = "2027-03-09T00:00:00Z",
    ) -> dict[str, dict | None]:
        return {
            "gcp-gdp-monthly": {
                "provider": "gcp-vertex-ai",
                "pool_kind": "monthly_credit",
                "priority": 2,
                "remaining_pct": 50,
                "remaining_units": f"KRW-{monthly_krw} of 300000",
                "notes": f"source: billing_export gcp_billing_export_v1_T through {through} (all projects)",
                "updated_at": updated_at,
            },
            "gcp-free-trial": {
                "provider": "gcp-vertex-ai",
                "pool_kind": "one_time_credit",
                "priority": 3,
                "remaining_pct": 75,
                "remaining_units": f"KRW-{trial_krw} of 400000",
                "notes": f"source: billing_export gcp_billing_export_v1_T through {through} (all projects)",
                "updated_at": updated_at,
                "expires_at": trial_expires,
            },
        }

    def write_fake_ont(self, pools: dict[str, dict | None], env_log: Path | None = None) -> None:
        pools_file = self.base / "fake-ont-pools.json"
        pools_file.write_text(json.dumps(pools), encoding="utf-8")
        log_stmt = ""
        if env_log is not None:
            log_stmt = (
                f"with open({str(env_log)!r}, 'a', encoding='utf-8') as lf:\n"
                "    lf.write(json.dumps({'ONT_ROLE': os.environ.get('ONT_ROLE'), "
                "'ONT_AGENT': os.environ.get('ONT_AGENT')}) + '\\n')\n"
            )
        script = (
            f"#!{sys.executable}\n"
            "import json, os, sys\n"
            f"{log_stmt}"
            f"pools = json.load(open({str(pools_file)!r}, encoding='utf-8'))\n"
            "req = json.loads(sys.stdin.read() or '{}')\n"
            "key = ((req.get('id') or {}).get('native_key'))\n"
            "row = pools.get(key)\n"
            "if row is None:\n"
            "    print(json.dumps({'status': 'refused', 'code': 'unavailable'}))\n"
            "    sys.exit(2)\n"
            "fields = {k: {'kind': 'value', 'value': v} for k, v in row.items()}\n"
            "print(json.dumps({'status': 'ok', 'result': {'objects': [{'head': 'r1', "
            "'observations': [{'revision': 'r1', 'fields': fields}]}]}}))\n"
        )
        ont_path = self.bin_dir / "ont"
        ont_path.write_text(script, encoding="utf-8")
        ont_path.chmod(0o755)

    def vertex_env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        merged = {
            "PATH": f"{self.bin_dir}:{os.environ.get('PATH', '')}",
            "AP_POLICY_FILE": str(self.policy),
            "AP_VERTEX_PRICES": str(self.prices),
            "AP_VERTEX_BATCH_LEDGER": str(self.ledger),
            "AP_BATCH_NOW": self.NOW,
            "VERTEX_BATCH_LOCATION": "",
            "VERTEX_PROJECT": "",
            "VERTEX_BATCH_BUCKET": "",
        }
        if extra:
            merged.update(extra)
        return merged

    def request_file(
        self,
        name: str = "vreq.jsonl",
        directory: Path | None = None,
        lines: list[dict] | None = None,
    ) -> Path:
        req = (directory or self.base) / name
        req.parent.mkdir(parents=True, exist_ok=True)
        items = (
            lines
            if lines is not None
            else [{"request": {"contents": [{"role": "user", "parts": [{"text": "Hi"}]}]}}]
        )
        req.write_text("\n".join(json.dumps(x) for x in items) + "\n", encoding="utf-8")
        return req

    def dry_run(self, *args: str, env: dict[str, str] | None = None) -> tuple[int, dict]:
        return run_cmd([str(VERTEX_BIN), *args], env=self.vertex_env(env))

    def test_vertex_dry_run_flash_and_embedding(self) -> None:
        req = self.request_file()
        for model in ("gemini-3-flash-preview", "gemini-embedding-001"):
            rc, out = self.dry_run("submit", "--model", model, "--requests", str(req), "--dry-run")
            self.assertEqual(rc, 0, out)
            self.assertTrue(out["dry_run"])
            self.assertEqual(out["payload"]["model"], f"publishers/google/models/{model}")
            self.assertEqual(out["requests"], 1)
            self.assertFalse(self.ledger.exists())

    # spec: specs/ap/batch-runners.md#R1
    def test_vertex_generative_models_default_to_global(self) -> None:
        req = self.request_file()
        for model in ("gemini-4-neon", "gemini-3-flash-preview"):
            rc, out = self.dry_run("submit", "--model", model, "--requests", str(req), "--dry-run")
            self.assertEqual(rc, 0, out)
            self.assertEqual(out["location"], "global")
            self.assertEqual(out["payload"]["model"], f"publishers/google/models/{model}")
        rc, out = self.dry_run(
            "submit", "--model", "publishers/google/models/gemini-4-neon", "--requests", str(req), "--dry-run"
        )
        self.assertEqual((rc, out["location"]), (0, "global"))

    # spec: specs/ap/batch-runners.md#R1
    def test_vertex_embedding_models_default_to_us_central1(self) -> None:
        req = self.request_file()
        for model in ("gemini-embedding-001", "publishers/google/models/gemini-embedding-001"):
            rc, out = self.dry_run("submit", "--model", model, "--requests", str(req), "--dry-run")
            self.assertEqual(rc, 0, out)
            self.assertEqual(out["location"], "us-central1")

    # spec: specs/ap/batch-runners.md#R1
    def test_vertex_location_flag_and_environment_win(self) -> None:
        req = self.request_file()
        base = ["submit", "--model", "gemini-4-neon", "--requests", str(req), "--dry-run"]
        rc, out = self.dry_run(*base, env={"VERTEX_BATCH_LOCATION": "europe-west4"})
        self.assertEqual((rc, out["location"]), (0, "europe-west4"))
        rc, out = self.dry_run("--location", "us-east5", *base, env={"VERTEX_BATCH_LOCATION": "europe-west4"})
        self.assertEqual((rc, out["location"]), (0, "us-east5"))
        rc, out = self.dry_run(
            "--location", "global", "submit", "--model", "gemini-embedding-001", "--requests", str(req), "--dry-run"
        )
        self.assertEqual((rc, out["location"]), (0, "global"))
        rc, out = self.dry_run(
            "submit",
            "--model",
            "gemini-embedding-001",
            "--requests",
            str(req),
            "--dry-run",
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
            [
                "https://aiplatform.googleapis.com/v1/batchPredictionJobs/1",
                "https://us-central1-aiplatform.googleapis.com/v1/batchPredictionJobs/1",
            ],
        )
        self.assertTrue(url.startswith("https://us-central1-"))

    # spec: specs/ap/batch-runners.md#R3
    def test_vertex_short_names_and_help(self) -> None:
        req = self.request_file()
        for model in ("gemini-4-neon", "gemini-4-carbon", "gemini-3-flash-preview", "gemini-embedding-001"):
            rc, out = self.dry_run("submit", "--model", model, "--requests", str(req), "--dry-run")
            self.assertEqual(rc, 0, out)
            self.assertEqual(out["payload"]["model"], f"publishers/google/models/{model}")
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(VERTEX_BIN), "submit", "--help"],
            capture_output=True,
            text=True,
            check=False,
        )
        flat = " ".join(proc.stdout.split())
        for model in ("gemini-3-flash-preview", "gemini-embedding-001", "gemini-4-neon", "gemini-4-carbon"):
            self.assertIn(model, flat)

    # spec: specs/ap/batch-runners.md#R3
    # spec: specs/ap/batch-runners.md#R8
    def test_vertex_refuses_unsupported_model(self) -> None:
        req = self.request_file()
        for bad in ("gemini-1.0-old", "publishers/google/models/gemini-9-x"):
            rc, out = self.dry_run("submit", "--model", bad, "--requests", str(req), "--dry-run")
            self.assertEqual((rc, out["code"]), (2, "unsupported_model"), bad)

        # Narrowing batch.vertex.models refuses models removed from it.
        self.write_policy(models=["gemini-3-flash-preview"])
        rc, out = self.dry_run("submit", "--model", "gemini-4-neon", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "unsupported_model"))

    # spec: specs/ap/batch-runners.md#R4
    def test_vertex_refuses_academy_pii_paths(self) -> None:
        dirs = [
            "edu-x",
            "education-notes",
            "academy-q",
            "consultations",
            "students",
            "student-records",
            "evals/lesson",
            "work/EDU-Y/data",
        ]
        empty = self.base / "empty-bin"
        empty.mkdir()
        for sub in dirs:
            req = self.request_file(directory=self.base / sub)
            for extra in (["--dry-run"], []):
                rc, out = self.dry_run(
                    "submit",
                    "--model",
                    "gemini-4-neon",
                    "--requests",
                    str(req),
                    *extra,
                    env={"PATH": str(empty)},
                )
                self.assertEqual((rc, out["code"]), (2, "academy_path"), sub)
        link = self.base / "plain.jsonl"
        link.symlink_to(self.request_file(directory=self.base / "edu-x"))
        rc, out = self.dry_run(
            "submit",
            "--model",
            "gemini-4-neon",
            "--requests",
            str(link),
            "--dry-run",
            env={"PATH": str(empty)},
        )
        self.assertEqual((rc, out["code"]), (2, "academy_path"))

    # spec: specs/ap/batch-runners.md#R5
    # spec: specs/ap/batch-runners.md#R9
    def test_vertex_describe_offline_with_project_env_and_no_ont(self) -> None:
        vx = load_vertex()
        empty = self.base / "empty-bin"
        empty.mkdir()
        # No gcloud and no ont on PATH; project/bucket env set: describe still exits 0 and leaks nothing.
        env = self.vertex_env(
            {
                "PATH": str(empty),
                "VERTEX_PROJECT": "sentinel-project-id",
                "VERTEX_BATCH_BUCKET": "sentinel-bucket-name",
                "VERTEX_BATCH_LOCATION": "sentinel-location",
            }
        )
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(VERTEX_BIN), "describe"],
            capture_output=True,
            text=True,
            env=dict(os.environ, **env),
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(proc.stdout.strip().splitlines()), 1)
        out = json.loads(proc.stdout)
        self.assertEqual((out["runner"], out["source"], out["auth"]), ("ap-batch-vertex", "tool", "gcloud-adc"))
        self.assertEqual(
            out["ledger"],
            {"path": str(self.ledger), "reservations": 0, "settled": 0, "unsettled_usd": 0.0},
        )
        self.assertFalse(self.ledger.exists())
        self.assertEqual(out["caps"]["day_cap_usd"], 10.0)
        self.assertEqual(out["caps"]["day_spent_usd"], 0.0)
        self.assertEqual(out["caps"]["krw_per_usd"], 1500)
        self.assertIn("balance_unknown", out["caps"])
        self.assertNotIn("left_usd", out["caps"])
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
        for private in (
            "sentinel-project-id",
            "sentinel-bucket-name",
            "sentinel-location",
            vx.DEFAULT_PROJECT,
            vx.DEFAULT_BUCKET,
        ):
            self.assertNotIn(private, proc.stdout)

    # spec: specs/ap/batch-runners.md#R5
    # spec: specs/ap/batch-runners.md#R9
    def test_vertex_describe_shows_caps_ledger_and_policy_refusals(self) -> None:
        self.ledger.parent.mkdir(parents=True, exist_ok=True)
        self.ledger.write_text(
            "\n".join(
                [
                    json.dumps(
                        {
                            "event": "settle",
                            "at": "2026-12-13T09:30:00Z",
                            "rid": None,
                            "job": "projects/p/locations/global/batchPredictionJobs/0",
                            "model": "gemini-3-flash-preview",
                            "location": "global",
                            "requests": 1,
                            "tokens": {"input": 100, "output": 100, "cache_read": 0},
                            "usd_micros": 500000,
                            "priced": True,
                        }
                    ),
                    json.dumps(
                        {
                            "event": "reserve",
                            "at": "2026-12-13T09:00:00Z",
                            "rid": "r-settled",
                            "model": "gemini-3-flash-preview",
                            "location": "global",
                            "requests": 2,
                            "usd_micros": 500000,
                            "priced": True,
                        }
                    ),
                    json.dumps(
                        {
                            "event": "settle",
                            "at": "2026-12-13T11:00:00Z",
                            "rid": "r-settled",
                            "job": "projects/p/locations/global/batchPredictionJobs/1",
                            "model": "gemini-3-flash-preview",
                            "location": "global",
                            "requests": 2,
                            "tokens": {"input": 100, "output": 100, "cache_read": 0},
                            "usd_micros": 1000000,
                            "priced": True,
                        }
                    ),
                    json.dumps(
                        {
                            "event": "reserve",
                            "at": "2026-12-13T11:30:00Z",
                            "rid": "r-open",
                            "model": "gemini-4-neon",
                            "location": "global",
                            "requests": 1,
                            "usd_micros": 2000000,
                            "priced": True,
                        }
                    ),
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        # Pools total 150,000 + 300,000 = 450,000 KRW -> 300 USD; minus $2 unsettled and $1 settled after 10:00 = $297
        # (the $0.50 settled at 09:30 is at/before through=10:00, so it is counted in day_spent_usd=3.5 but not subtracted again from left_usd).
        rc, out = self.dry_run("describe")
        self.assertEqual(rc, 0, out)
        self.assertEqual(
            out["ledger"],
            {"path": str(self.ledger), "reservations": 1, "settled": 2, "unsettled_usd": 2.0},
        )
        self.assertEqual(out["caps"]["day_cap_usd"], 10.0)
        self.assertEqual(out["caps"]["day_spent_usd"], 3.5)
        self.assertEqual(out["caps"]["krw_per_usd"], 1500)
        self.assertEqual(out["caps"]["left_usd"], 297.0)

        # Policy errors refuse with exit 2.
        rc, out = self.dry_run("describe", env={"AP_POLICY_FILE": str(self.base / "missing.json")})
        self.assertEqual((rc, out["code"]), (2, "policy_not_found"))
        bad_pol = self.base / "bad.json"
        bad_pol.write_text("{not-json", encoding="utf-8")
        rc, out = self.dry_run("describe", env={"AP_POLICY_FILE": str(bad_pol)})
        self.assertEqual((rc, out["code"]), (2, "policy_invalid"))
        no_vx = self.base / "no-vx.json"
        no_vx.write_text(json.dumps({"api": {}}), encoding="utf-8")
        rc, out = self.dry_run("describe", env={"AP_POLICY_FILE": str(no_vx)})
        self.assertEqual((rc, out["code"]), (2, "policy_missing_vertex"))

    # spec: specs/ap/batch-runners.md#R6
    def test_vertex_live_submit_ledger_0600_upload_cap_and_release_rules(self) -> None:
        req = self.request_file(
            lines=[
                {"request": {"contents": [{"role": "user", "parts": [{"text": "one"}]}]}},
                {
                    "request": {
                        "contents": [{"role": "user", "parts": [{"text": "two"}]}],
                        "generationConfig": {"maxOutputTokens": 99999},
                    }
                },
                {
                    "request": {
                        "contents": [{"role": "user", "parts": [{"text": "three"}]}],
                        "generationConfig": {"maxOutputTokens": 256},
                    }
                },
            ]
        )
        vx = load_vertex()
        env = self.vertex_env()
        saved_env = {k: os.environ.get(k) for k in env}
        os.environ.update(env)
        self.addCleanup(
            lambda: [
                os.environ.__setitem__(k, v) if v is not None else os.environ.pop(k, None)
                for k, v in saved_env.items()
            ]
        )

        uploaded: list[bytes] = []
        mode = {"step": "ok"}

        def fake_http(method, url, token, project, body=None, **kwargs):
            if method == "GET" and "/storage/v1/b/" in url:
                return 200, b"{}"
            if method == "POST" and "/upload/storage/v1/b/" in url:
                if mode["step"] == "upload_fail":
                    return 500, b"upload err"
                assert isinstance(body, bytes)
                uploaded.append(body)
                return 200, b"{}"
            if method == "POST" and "batchPredictionJobs" in url:
                if mode["step"] == "create_4xx":
                    return 400, b"bad request"
                if mode["step"] == "create_5xx":
                    return 503, b"unavailable"
                return 200, json.dumps(
                    {
                        "name": "projects/p/locations/global/batchPredictionJobs/job-1",
                        "state": "JOB_STATE_PENDING",
                    }
                ).encode()
            raise AssertionError(f"unexpected http {method} {url}")

        vx.adc_token = lambda: "fake-token"
        vx.http_json = fake_http

        def run_live() -> tuple[int, dict]:
            buf = io.StringIO()
            args = vx.build_parser().parse_args(
                ["submit", "--model", "gemini-3-flash-preview", "--requests", str(req)]
            )
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                args.func(args)
            return int(ctx.exception.code), json.loads(buf.getvalue())

        # 1) Successful submit: verifies 0o600 ledger, 0o700 new parent dir, capped maxOutputTokens in upload, staging paths.
        rc, out = run_live()
        self.assertEqual(rc, 0, out)
        self.assertEqual(os.stat(self.ledger).st_mode & 0o777, 0o600)
        self.assertEqual(os.stat(self.ledger.parent).st_mode & 0o777, 0o700)
        rid = out["rid"]
        self.assertTrue(out["input_uri"].endswith(f"/inputs/{rid}.jsonl"))
        self.assertTrue(out["output_prefix"].endswith(f"/outputs/{rid}/"))
        up_lines = [json.loads(line) for line in uploaded[0].decode("utf-8").splitlines()]
        self.assertEqual(
            [ln["request"]["generationConfig"]["maxOutputTokens"] for ln in up_lines],
            [8192, 8192, 256],
        )
        rows = [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]
        self.assertEqual([r["event"] for r in rows], ["reserve", "submitted"])

        # 2) Pre-create upload failure releases its reservation.
        mode["step"] = "upload_fail"
        rc, out = run_live()
        self.assertEqual((rc, out["code"]), (3, "gcs_upload_failed"))
        rows = [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]
        self.assertEqual([r["event"] for r in rows[-2:]], ["reserve", "release"])

        # 3) Definite HTTP 4xx create refusal releases its reservation.
        mode["step"] = "create_4xx"
        rc, out = run_live()
        self.assertEqual((rc, out["code"]), (3, "vertex_batch_submit_failed"))
        rows = [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]
        self.assertEqual([r["event"] for r in rows[-2:]], ["reserve", "release"])

        # 4) Ambiguous HTTP 5xx create stays reserved (no release row).
        mode["step"] = "create_5xx"
        rc, out = run_live()
        self.assertEqual((rc, out["code"]), (3, "vertex_batch_submit_failed"))
        rows = [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(rows[-1]["event"], "reserve")

    # spec: specs/ap/batch-runners.md#R6
    # spec: specs/ap/batch-runners.md#R10
    def test_vertex_paginated_collect_settles_once_and_extracts_all_token_shapes(self) -> None:
        vx = load_vertex()
        env = self.vertex_env()
        saved_env = {k: os.environ.get(k) for k in env}
        os.environ.update(env)
        self.addCleanup(
            lambda: [
                os.environ.__setitem__(k, v) if v is not None else os.environ.pop(k, None)
                for k, v in saved_env.items()
            ]
        )

        job_name = "projects/p/locations/global/batchPredictionJobs/job-paged"
        self.ledger.parent.mkdir(parents=True, exist_ok=True)
        self.ledger.write_text(
            "\n".join(
                [
                    json.dumps(
                        {
                            "event": "reserve",
                            "at": "2026-12-13T10:30:00Z",
                            "rid": "r-paged",
                            "model": "gemini-3-flash-preview",
                            "location": "global",
                            "requests": 3,
                            "usd_micros": 50000,
                            "priced": True,
                        }
                    ),
                    json.dumps(
                        {
                            "event": "submitted",
                            "at": "2026-12-13T10:30:05Z",
                            "rid": "r-paged",
                            "job": job_name,
                            "model": "gemini-3-flash-preview",
                            "location": "global",
                            "requests": 3,
                            "usd_micros": 50000,
                            "priced": True,
                        }
                    ),
                ]
            )
            + "\n",
            encoding="utf-8",
        )

        page1_jsonl = (
            json.dumps(
                {
                    "response": {
                        "usageMetadata": {
                            "promptTokenCount": 1200,
                            "cachedContentTokenCount": 200,
                            "candidatesTokenCount": 400,
                        }
                    }
                }
            )
            + "\n"
        ).encode()
        page2_jsonl = (
            json.dumps({"response": {"tokenCount": "100"}})
            + "\n"
            + json.dumps({"embeddings": {"statistics": {"token_count": 50}}})
            + "\n"
        ).encode()

        def fake_http(method, url, token, project, **kwargs):
            if "batchPredictionJobs/job-paged" in url:
                return 200, json.dumps(
                    {
                        "name": job_name,
                        "model": "publishers/google/models/gemini-3-flash-preview",
                        "state": "JOB_STATE_SUCCEEDED",
                        "outputInfo": {"gcsOutputDirectory": "gs://bkt/outputs/r-paged/pred"},
                    }
                ).encode()
            if "/storage/v1/b/bkt/o?prefix=" in url and "pageToken=" not in url:
                return 200, json.dumps(
                    {
                        "items": [{"name": "outputs/r-paged/pred/001.jsonl"}],
                        "nextPageToken": "tok-2",
                    }
                ).encode()
            if "pageToken=tok-2" in url:
                return 200, json.dumps(
                    {"items": [{"name": "outputs/r-paged/pred/002.jsonl"}]}
                ).encode()
            if "001.jsonl" in url:
                return 200, page1_jsonl
            if "002.jsonl" in url:
                return 200, page2_jsonl
            raise AssertionError(f"unexpected {method} {url}")

        vx.adc_token = lambda: "fake-token"
        vx.http_json = fake_http
        out_file = self.base / "preds.jsonl"

        def run_collect() -> tuple[int, dict]:
            buf = io.StringIO()
            args = vx.build_parser().parse_args(["collect", "--job", job_name, "--out", str(out_file)])
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                args.func(args)
            return int(ctx.exception.code), json.loads(buf.getvalue())

        rc, out1 = run_collect()
        self.assertEqual(rc, 0, out1)
        self.assertEqual(out1["files"], 2)
        self.assertFalse(out1["already_settled"])
        # input = (1200-200) + 100 + 50 = 1150; output = 400; cache_read = 200
        # half rate for gemini-3-flash-preview@global (in=0.5, out=3, cache=0.05):
        # (1150*0.5 + 400*3 + 200*0.05) / 2 = (575 + 1200 + 10) / 2 = 892.5 -> ceil = 893 micros
        self.assertEqual(out1["tokens"], {"input": 1150, "output": 400, "cache_read": 200})
        self.assertEqual(out1["usd_micros"], 893)
        self.assertTrue(out1["priced"])

        # Repeated collect adds nothing to the ledger.
        ledger_before = self.ledger.read_text(encoding="utf-8")
        rc, out2 = run_collect()
        self.assertEqual(rc, 0, out2)
        self.assertTrue(out2["already_settled"])
        self.assertEqual(self.ledger.read_text(encoding="utf-8"), ledger_before)

        # Unpriced model at collect records tokens with priced=false, usd_micros=None.
        unpriced_job = "projects/p/locations/us-central1/batchPredictionJobs/job-unpriced"

        def fake_http_unpriced(method, url, token, project, **kwargs):
            if "job-unpriced" in url:
                return 200, json.dumps(
                    {
                        "name": unpriced_job,
                        "model": "publishers/google/models/gemini-4-neon",
                        "state": "JOB_STATE_SUCCEEDED",
                        "outputInfo": {"gcsOutputDirectory": "gs://bkt/outputs/u/"},
                    }
                ).encode()
            if "/storage/v1/b/bkt/o?prefix=" in url:
                return 200, json.dumps({"items": [{"name": "outputs/u/001.jsonl"}]}).encode()
            return 200, page1_jsonl

        vx.http_json = fake_http_unpriced
        buf = io.StringIO()
        args = vx.build_parser().parse_args(["collect", "--job", unpriced_job, "--out", str(out_file)])
        with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
            args.func(args)
        self.assertEqual(ctx.exception.code, 0)
        unpriced_out = json.loads(buf.getvalue())
        self.assertFalse(unpriced_out["priced"])
        self.assertIsNone(unpriced_out["usd_micros"])
        last_row = json.loads(self.ledger.read_text(encoding="utf-8").splitlines()[-1])
        self.assertFalse(last_row["priced"])
        self.assertIsNone(last_row["usd_micros"])
        self.assertEqual(last_row["tokens"]["output"], 400)

    # spec: specs/ap/batch-runners.md#R7
    def test_vertex_day_cap_and_two_submits_fit_one_at_a_time(self) -> None:
        # 1 request with maxOutputTokens=8192 on gemini-4-neon@global (out=15):
        # output part alone is 8192*15/2 = 61440 micros ($0.06144).
        # With day_cap_usd=0.10 ($0.10 = 100,000 micros), ONE submit fits, TWO do not!
        self.write_policy(day_cap_usd=0.10)
        req = self.request_file()

        vx = load_vertex()
        env = self.vertex_env()
        saved_env = {k: os.environ.get(k) for k in env}
        os.environ.update(env)
        self.addCleanup(
            lambda: [
                os.environ.__setitem__(k, v) if v is not None else os.environ.pop(k, None)
                for k, v in saved_env.items()
            ]
        )

        def fake_http(method, url, token, project, body=None, **kwargs):
            if method == "POST" and "batchPredictionJobs" in url:
                return 200, json.dumps({"name": "projects/p/locations/global/batchPredictionJobs/j1", "state": "JOB_STATE_PENDING"}).encode()
            return 200, b"{}"

        vx.adc_token = lambda: "fake-token"
        vx.http_json = fake_http

        buf = io.StringIO()
        args = vx.build_parser().parse_args(["submit", "--model", "gemini-4-neon", "--requests", str(req)])
        with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
            args.func(args)
        self.assertEqual(ctx.exception.code, 0)

        # Second submit (even dry-run, with no gcloud on PATH) is refused day_cap_exceeded!
        empty = self.base / "empty-bin"
        empty.mkdir(exist_ok=True)
        rc, out = self.dry_run(
            "submit",
            "--model",
            "gemini-4-neon",
            "--requests",
            str(req),
            "--dry-run",
            env={"PATH": str(self.bin_dir)},
        )
        self.assertEqual((rc, out["code"]), (2, "day_cap_exceeded"))

        # Now raise day cap and tighten pool balance so only ONE submit fits in KRW pools.
        self.ledger.unlink()
        self.write_policy(day_cap_usd=10)
        # 150 KRW // 1500 = 0.10 USD = 100,000 micros (fits one ~61,460 micro submit, not two).
        self.write_fake_ont(self.default_pools(monthly_krw=150, trial_krw=0))
        buf = io.StringIO()
        args = vx.build_parser().parse_args(["submit", "--model", "gemini-4-neon", "--requests", str(req)])
        with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
            args.func(args)
        self.assertEqual(ctx.exception.code, 0)

        rc, out = self.dry_run("submit", "--model", "gemini-4-neon", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "pool_exhausted"))

        # Expired pool counts 0 -> pool_exhausted even when its remaining_units is positive.
        self.ledger.unlink()
        self.write_fake_ont(
            self.default_pools(monthly_krw=0, trial_krw=300000, trial_expires=self.NOW)
        )
        rc, out = self.dry_run("submit", "--model", "gemini-4-neon", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "pool_exhausted"))

    # spec: specs/ap/batch-runners.md#R7
    def test_vertex_balance_unknown_cases_and_ont_env_sanitized(self) -> None:
        req = self.request_file()
        env_log = self.base / "ont-env.jsonl"

        # Verify ONT_ROLE and ONT_AGENT are dropped when calling ont get.
        self.write_fake_ont(self.default_pools(), env_log=env_log)
        rc, out = self.dry_run(
            "submit",
            "--model",
            "gemini-3-flash-preview",
            "--requests",
            str(req),
            "--dry-run",
            env={"ONT_ROLE": "lead", "ONT_AGENT": "should-drop"},
        )
        self.assertEqual(rc, 0, out)
        seen = [json.loads(line) for line in env_log.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(len(seen), 2)
        self.assertTrue(all(e["ONT_ROLE"] is None and e["ONT_AGENT"] is None for e in seen))

        # 1) Stale updated_at (> 24h old).
        self.write_fake_ont(self.default_pools(updated_at="2026-12-12T11:59:59Z"))
        rc, out = self.dry_run("submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))

        # 2) Absent pool row.
        pools = self.default_pools()
        pools["gcp-free-trial"] = None
        self.write_fake_ont(pools)
        rc, out = self.dry_run("submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))

        # 3) Negative remaining_pct.
        pools = self.default_pools()
        pools["gcp-gdp-monthly"]["remaining_pct"] = -1
        self.write_fake_ont(pools)
        rc, out = self.dry_run("submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))

        # 4) Notes not from billing_export.
        pools = self.default_pools()
        pools["gcp-gdp-monthly"]["notes"] = "source: declared manually"
        self.write_fake_ont(pools)
        rc, out = self.dry_run("submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))

        # 5) Non-KRW remaining_units.
        pools = self.default_pools()
        pools["gcp-gdp-monthly"]["remaining_units"] = "USD-100 of 100"
        self.write_fake_ont(pools)
        rc, out = self.dry_run("submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))

    # spec: specs/ap/batch-runners.md#R7
    def test_vertex_refuses_project_bucket_override_and_unsupported_input(self) -> None:
        req = self.request_file()
        for argv, extra_env in (
            (["--project", "other-proj", "submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run"], {}),
            (["--bucket", "other-bkt", "submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run"], {}),
            (["submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run"], {"VERTEX_PROJECT": "other-proj"}),
            (["submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run"], {"VERTEX_BATCH_BUCKET": "other-bkt"}),
            (["--project", "other-proj", "status", "--job", "projects/p/locations/global/batchPredictionJobs/1"], {}),
            (["--bucket", "other-bkt", "collect", "--job", "projects/p/locations/global/batchPredictionJobs/1", "--out", str(self.base / "o.jsonl")], {}),
            (["init-bucket"], {"VERTEX_PROJECT": "other-proj"}),
        ):
            rc, out = self.dry_run(*argv, env=extra_env)
            self.assertEqual((rc, out["code"]), (2, "project_not_credited"), (argv, extra_env))

        # fileData and inlineData refused offline before token/network.
        for bad_part in (
            {"fileData": {"mimeType": "application/pdf", "fileUri": "gs://x/y.pdf"}},
            {"inlineData": {"mimeType": "image/png", "data": "AAAA"}},
        ):
            bad_req = self.request_file(
                name="bad-input.jsonl",
                lines=[{"request": {"contents": [{"role": "user", "parts": [bad_part]}]}}],
            )
            rc, out = self.dry_run(
                "submit",
                "--model",
                "gemini-3-flash-preview",
                "--requests",
                str(bad_req),
                "--dry-run",
            )
            self.assertEqual((rc, out["code"]), (2, "unsupported_input"))

    # spec: specs/ap/batch-runners.md#R10
    def test_vertex_prices_tsv_unpriced_model_and_repo_fallback(self) -> None:
        req = self.request_file()
        real_prices = ROOT / "evals" / "prices.tsv"

        # Embedding model has no row in real evals/prices.tsv -> unpriced_model.
        rc, out = self.dry_run(
            "submit",
            "--model",
            "gemini-embedding-001",
            "--requests",
            str(req),
            "--dry-run",
            env={"AP_VERTEX_PRICES": str(real_prices)},
        )
        self.assertEqual((rc, out["code"]), (2, "unpriced_model"))

        # Unpriced location for generative model -> unpriced_model.
        rc, out = self.dry_run(
            "--location",
            "us-central1",
            "submit",
            "--model",
            "gemini-4-neon",
            "--requests",
            str(req),
            "--dry-run",
            env={"AP_VERTEX_PRICES": str(real_prices)},
        )
        self.assertEqual((rc, out["code"]), (2, "unpriced_model"))

        # Priced model at global succeeds against real evals/prices.tsv.
        rc, out = self.dry_run(
            "submit",
            "--model",
            "gemini-4-carbon",
            "--requests",
            str(req),
            "--dry-run",
            env={"AP_VERTEX_PRICES": str(real_prices)},
        )
        self.assertEqual(rc, 0, out)
        self.assertGreater(out["estimate_usd_micros"], 0)

        # Missing explicit AP_VERTEX_PRICES -> prices_not_found.
        rc, out = self.dry_run(
            "submit",
            "--model",
            "gemini-3-flash-preview",
            "--requests",
            str(req),
            "--dry-run",
            env={"AP_VERTEX_PRICES": str(self.base / "no-such-prices.tsv")},
        )
        self.assertEqual((rc, out["code"]), (2, "prices_not_found"))

        # Installed-script fallback: policy repositories["park-kyungchan/lifecycle-platform"].clone/evals/prices.tsv.
        clone_dir = self.base / "clone-repo"
        (clone_dir / "evals").mkdir(parents=True)
        clone_prices = clone_dir / "evals" / "prices.tsv"
        clone_prices.write_text(self.prices.read_text(encoding="utf-8"), encoding="utf-8")
        installed_bin = self.base / "installed" / "bin" / "ap-batch-vertex"
        installed_bin.parent.mkdir(parents=True)
        installed_bin.write_text(VERTEX_BIN.read_text(encoding="utf-8"), encoding="utf-8")
        installed_bin.chmod(0o755)
        self.write_policy(repositories={"park-kyungchan/lifecycle-platform": {"clone": str(clone_dir)}})
        rc, out = run_cmd(
            [str(installed_bin), "submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run"],
            env=self.vertex_env({"AP_VERTEX_PRICES": ""}),
        )
        self.assertEqual(rc, 0, out)

        # Without clone prices either, installed script refuses prices_not_found.
        clone_prices.unlink()
        rc, out = run_cmd(
            [str(installed_bin), "submit", "--model", "gemini-3-flash-preview", "--requests", str(req), "--dry-run"],
            env=self.vertex_env({"AP_VERTEX_PRICES": ""}),
        )
        self.assertEqual((rc, out["code"]), (2, "prices_not_found"))


class TestBatchInputScan(unittest.TestCase):
    NOW = "2026-12-13T12:00:00Z"

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name)
        self.bin_dir = self.base / "bin"
        self.bin_dir.mkdir()
        self.empty_bin = self.base / "empty-bin"
        self.empty_bin.mkdir()
        self.policy = self.base / "policy.json"
        self.prices = self.base / "prices.tsv"
        self.vertex_ledger = self.base / "vertex-ledger.jsonl"
        self.claude_ledger = self.base / "claude-ledger.jsonl"
        self.key_file = self.base / "anthropic-key"
        self.key_file.write_text("placeholder-key\n", encoding="ascii")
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
                    },
                    "batch": {
                        "vertex": {
                            "models": ["gemini-3-flash-preview", "gemini-4-neon"],
                            "day_cap_usd": 10,
                        }
                    },
                }
            ),
            encoding="utf-8",
        )
        self.prices.write_text(
            "gemini-3-flash-preview@global\tinput\t0.5\n"
            "gemini-3-flash-preview@global\toutput\t3\n"
            "gemini-3-flash-preview@global\tcache_read\t0.05\n",
            encoding="utf-8",
        )
        self._write_fake_ont()

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _write_fake_ont(self) -> None:
        pools = {
            "gcp-gdp-monthly": {
                "provider": "gcp-vertex-ai",
                "pool_kind": "monthly_credit",
                "priority": 2,
                "remaining_pct": 50,
                "remaining_units": "KRW-150000 of 300000",
                "notes": "source: billing_export gcp_billing_export_v1_T through 2026-12-13 10:00:00+00 (all projects)",
                "updated_at": "2026-12-13T11:00:00Z",
            },
            "gcp-free-trial": {
                "provider": "gcp-vertex-ai",
                "pool_kind": "one_time_credit",
                "priority": 3,
                "remaining_pct": 75,
                "remaining_units": "KRW-300000 of 400000",
                "notes": "source: billing_export gcp_billing_export_v1_T through 2026-12-13 10:00:00+00 (all projects)",
                "updated_at": "2026-12-13T11:00:00Z",
                "expires_at": "2027-03-09T00:00:00Z",
            },
        }
        pools_file = self.base / "ont-pools.json"
        pools_file.write_text(json.dumps(pools), encoding="utf-8")
        script = (
            f"#!{sys.executable}\n"
            "import json, sys\n"
            f"pools = json.load(open({str(pools_file)!r}, encoding='utf-8'))\n"
            "req = json.loads(sys.stdin.read() or '{}')\n"
            "row = pools.get(((req.get('id') or {}).get('native_key')))\n"
            "fields = {k: {'kind': 'value', 'value': v} for k, v in row.items()}\n"
            "print(json.dumps({'status': 'ok', 'result': {'objects': [{'head': 'r1', "
            "'observations': [{'revision': 'r1', 'fields': fields}]}]}}))\n"
        )
        ont_path = self.bin_dir / "ont"
        ont_path.write_text(script, encoding="utf-8")
        ont_path.chmod(0o755)

    def _vertex_env(self, offline: bool = False) -> dict[str, str]:
        return {
            "PATH": str(self.empty_bin) if offline else f"{self.bin_dir}:{os.environ.get('PATH', '')}",
            "AP_POLICY_FILE": str(self.policy),
            "AP_VERTEX_PRICES": str(self.prices),
            "AP_VERTEX_BATCH_LEDGER": str(self.vertex_ledger),
            "AP_BATCH_NOW": self.NOW,
            "VERTEX_BATCH_LOCATION": "",
            "VERTEX_PROJECT": "",
            "VERTEX_BATCH_BUCKET": "",
        }

    def _claude_env(self) -> dict[str, str]:
        return {
            "PATH": str(self.empty_bin),
            "AP_POLICY_FILE": str(self.policy),
            "AP_CLAUDE_BATCH_LEDGER": str(self.claude_ledger),
            "AP_CLAUDE_KEY_FILE": str(self.key_file),
            "AP_BATCH_NOW": self.NOW,
        }

    @staticmethod
    def _planted_cases() -> list[tuple[str, str, str]]:
        # Every piece is shorter than specs/ap/unit-run.md#R44 minimums and joined at runtime.
        return [
            ("input_secret", "private_key", "-----BEG" + "IN RSA PRI" + "VATE KEY-----"),
            ("input_secret", "private_key", "-----BEG" + "IN PRI" + "VATE KEY-----"),
            ("input_secret", "github_token", "g" + "hp_" + "a1" * 18),
            ("input_secret", "github_token", "github_" + "pat_" + "b2" * 11),
            ("input_secret", "model_key", "s" + "k-" + "c3" * 16),
            ("input_secret", "model_key", "AI" + "za" + "d4" * 17 + "x"),
            ("input_secret", "tailnet_key", "ts" + "key-" + "e5" * 10),
            ("input_secret", "assigned_value", "api" + "_key=" + "f6" * 16),
            ("input_secret", "assigned_value", "tok" + "en:=" + "g7" * 15 + "x"),
            ("input_personal_data", "rrn", "900101-" + "1234567"),
            ("input_personal_data", "kr_mobile", "010-" + "1234-5678"),
            ("input_personal_data", "kr_mobile", "016 " + "234 5678"),
            ("input_personal_data", "kr_mobile", "019" + "12345678"),
            ("input_personal_data", "email", "alice@" + "corp.co.kr"),
        ]

    @staticmethod
    def _vertex_line(text: str) -> dict:
        return {"request": {"contents": [{"role": "user", "parts": [{"text": text}]}]}}

    @staticmethod
    def _claude_line(cid: str, text: str) -> dict:
        return {
            "custom_id": cid,
            "params": {
                "model": "claude-haiku-5-5",
                "max_tokens": 256,
                "messages": [{"role": "user", "content": text}],
            },
        }

    # spec: specs/ap/batch-runners.md#R11
    def test_planted_table_refused_and_clean_admitted_on_both_runners(self) -> None:
        import hashlib

        # Make key file unreadable by policy so live Claude submit proves key_file is never read.
        os.chmod(self.key_file, 0o644)
        sentinel = "SENTINEL-LINE-TEXT"

        for idx, (expected_code, expected_form, planted) in enumerate(self._planted_cases()):
            payload_text = f"{sentinel} {planted} tail"
            digest = hashlib.sha256(planted.encode("utf-8")).hexdigest()

            vreq = self.base / f"v-{idx}.jsonl"
            vreq.write_text(
                json.dumps(self._vertex_line("clean public brief"))
                + "\n\n"
                + json.dumps(self._vertex_line(payload_text))
                + "\n",
                encoding="utf-8",
            )
            creq = self.base / f"c-{idx}.jsonl"
            creq.write_text(
                json.dumps(self._claude_line("ok-1", "clean public brief"))
                + "\n\n"
                + json.dumps(self._claude_line("hit-3", payload_text))
                + "\n",
                encoding="utf-8",
            )

            for extra in (["--dry-run"], []):
                for runner_cmd, env in (
                    (
                        [str(VERTEX_BIN), "submit", "--model", "gemini-3-flash-preview", "--requests", str(vreq), *extra],
                        self._vertex_env(offline=True),
                    ),
                    (
                        [str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(creq), *extra],
                        self._claude_env(),
                    ),
                ):
                    merged = dict(os.environ)
                    merged.update(env)
                    proc = subprocess.run(
                        [sys.executable, "-I", "-B", *runner_cmd],
                        capture_output=True,
                        text=True,
                        env=merged,
                        check=False,
                    )
                    self.assertEqual(proc.returncode, 2, (runner_cmd, proc.stdout, proc.stderr))
                    out = json.loads(proc.stdout)
                    self.assertEqual(out["status"], "refused")
                    self.assertEqual(out["code"], expected_code, (expected_form, out))
                    self.assertEqual(out["detail"], {"line": 3, "form": expected_form})
                    combined = proc.stdout + proc.stderr
                    for forbidden in (planted, digest, sentinel):
                        self.assertNotIn(forbidden, combined)

        self.assertFalse(self.vertex_ledger.exists())
        self.assertFalse(self.claude_ledger.exists())

        # Clean public brief + admitted emails pass dry-run on both runners.
        os.chmod(self.key_file, 0o600)
        admitted_text = (
            "Public design brief: contact a@" + "example.com, b@" + "sub.example.org, "
            "c@" + "a.b.example.net, noreply@" + "corp.kr, No-Reply+tag@" + "corp.kr, "
            "NOREPLY+ci@" + "service.io"
        )
        vclean = self.base / "v-clean.jsonl"
        vclean.write_text(json.dumps(self._vertex_line(admitted_text)) + "\n", encoding="utf-8")
        cclean = self.base / "c-clean.jsonl"
        cclean.write_text(json.dumps(self._claude_line("clean-1", admitted_text)) + "\n", encoding="utf-8")

        rc, out = run_cmd(
            [str(VERTEX_BIN), "submit", "--model", "gemini-3-flash-preview", "--requests", str(vclean), "--dry-run"],
            env=self._vertex_env(offline=False),
        )
        self.assertEqual(rc, 0, out)
        rc, out = run_cmd(
            [str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(cclean), "--dry-run"],
            env=self._claude_env(),
        )
        self.assertEqual(rc, 0, out)

    # spec: specs/ap/batch-runners.md#R11
    def test_scan_form_order_boundaries_and_structure(self) -> None:
        pk = "-----BEG" + "IN EC PRI" + "VATE KEY-----"
        gh = "g" + "ho_" + "a1" * 18
        mk = "s" + "k-" + "b2" * 16
        tk = "ts" + "key-" + "c3" * 10
        av = "pass" + "wd: '" + "d4" * 16 + "'"
        rrn = "920304-" + "2345678"
        mob = "010-" + "9876-5432"
        mail = "user@" + "notexample.com"

        for mod in (load_vertex(), load_claude()):
            # Exact form priority order within a single string.
            ordered = [
                ("private_key", pk),
                ("github_token", gh),
                ("model_key", mk),
                ("tailnet_key", tk),
                ("assigned_value", av),
                ("rrn", rrn),
                ("kr_mobile", mob),
                ("email", mail),
            ]
            for i in range(len(ordered)):
                combined = " ".join(val for _, val in ordered[i:])
                self.assertEqual(mod.scan_items([(1, combined)]), (1, ordered[i][0]))

            # Dict keys are not scanned; nested values, lists, and top-level strings are scanned.
            self.assertIsNone(mod.scan_items([(1, {pk: "safe", gh: [1, True, None]})]))
            self.assertEqual(mod.scan_items([(2, {"outer": [{"inner": tk}]})]), (2, "tailnet_key"))
            self.assertEqual(mod.scan_items([(4, mob)]), (4, "kr_mobile"))

            # Boundary and minimum-length exclusions.
            clean_samples = [
                "x" + gh,
                "_" + mk,
                "-" + tk,
                "g" + "hp_" + "a1" * 17 + "a",  # 35 < 36
                "github_" + "pat_" + "b" * 21,  # 21 < 22
                "s" + "k-" + "c" * 31,  # 31 < 32
                "AI" + "za" + "d" * 34,  # 34 < 35
                "ts" + "key-" + "e" * 19,  # 19 < 20
                "-----beg" + "in rsa pri" + "vate key-----",  # case-sensitive
                "G" + "HP_" + "A1" * 18,  # case-sensitive
                "S" + "K-" + "B2" * 16,  # case-sensitive
                "TS" + "KEY-" + "C3" * 10,  # case-sensitive
                "sec" + "ret=" + "a" * 32,  # no digit
                "sec" + "ret=" + "1" * 32,  # no letter
                "sec" + "ret=" + "a1" * 15 + "a",  # 31 < 32
                "tok" + "en=\n" + "a1" * 16,  # newline breaks blank run
                "1900101-" + "1234567",  # leading digit
                "900101-" + "12345678",  # trailing digit
                "900101-" + "5234567",  # gender digit outside 1-4
                "0010-" + "1234-5678",  # leading digit
                "010-" + "1234-56789",  # trailing digit
                "012-" + "1234-5678",  # invalid prefix
                "user@" + "EXAMPLE.COM",
                "user@" + "sub.example.org",
                "user@" + "a.b.example.net",
                "NoReply@" + "corp.kr",
                "no-reply+build@" + "corp.kr",
                "bad@" + "corp.com-extra",  # trailing hyphen lookahead
            ]
            for sample in clean_samples:
                self.assertIsNone(mod.scan_items([(1, sample)]), sample)

            # Non-ASCII prefix before b-d is a valid boundary; mixed admitted+disallowed emails hit.
            self.assertEqual(mod.scan_items([(1, "가" + gh)]), (1, "github_token"))
            self.assertEqual(
                mod.scan_items([(1, "noreply@" + "c.kr and real@" + "example.com.kr")]),
                (1, "email"),
            )
            for bad_mail in ("noreply2@" + "c.kr", "my-noreply@" + "c.kr", "a@" + "notexample.com"):
                self.assertEqual(mod.scan_items([(1, bad_mail)]), (1, "email"), bad_mail)

            # scan_requests wrapper skips blank lines and preserves 1-based line numbers.
            req = self.base / "scan-wrap.jsonl"
            req.write_text(
                "\n"
                + json.dumps({"ok": "a@" + "example.com"})
                + "\n\n"
                + json.dumps({"nested": [rrn]})
                + "\n",
                encoding="utf-8",
            )
            self.assertEqual(mod.scan_requests(req), (4, "rrn"))

    # spec: specs/ap/batch-runners.md#R11
    def test_scan_order_before_shape_model_tokens_unsupported_and_single_read_sha256(self) -> None:
        import hashlib

        rrn = "900101-" + "1234567"
        tk = "ts" + "key-" + "e5" * 10

        # Invalid JSON still refuses requests_invalid_json before scan.
        bad_json = self.base / "bad-json.jsonl"
        bad_json.write_text("{not-json " + tk + "\n", encoding="utf-8")
        rc, out = run_cmd(
            [str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(bad_json), "--dry-run"],
            env=self._claude_env(),
        )
        self.assertEqual((rc, out["code"]), (2, "requests_invalid_json"))
        rc, out = run_cmd(
            [str(VERTEX_BIN), "submit", "--model", "gemini-3-flash-preview", "--requests", str(bad_json), "--dry-run"],
            env=self._vertex_env(offline=True),
        )
        self.assertEqual((rc, out["code"]), (2, "requests_invalid_json"))

        # Look 1 option (a): Claude refuses input_secret / input_personal_data before shape, model, max_tokens.
        claude_bad_items = [
            json.dumps(tk),  # top-level string (non-dict)
            json.dumps({"missing": rrn}),  # missing custom_id and params
            json.dumps(
                {
                    "custom_id": "c1",
                    "params": {
                        "model": "disallowed-model",
                        "max_tokens": 999999,
                        "messages": [{"role": "user", "content": tk}],
                    },
                }
            ),
        ]
        expected_hits = [
            ("input_secret", "tailnet_key"),
            ("input_personal_data", "rrn"),
            ("input_secret", "tailnet_key"),
        ]
        for idx, (raw_line, (exp_code, exp_form)) in enumerate(zip(claude_bad_items, expected_hits)):
            p = self.base / f"c-order-{idx}.jsonl"
            p.write_text(raw_line + "\n", encoding="utf-8")
            rc, out = run_cmd(
                [str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(p), "--dry-run"],
                env=self._claude_env(),
            )
            self.assertEqual((rc, out["code"], out["detail"]), (2, exp_code, {"line": 1, "form": exp_form}))

        # Vertex refuses input_secret / input_personal_data before shape, unsupported_input, maxOutputTokens.
        vertex_bad_items = [
            json.dumps(tk),  # top-level string (non-dict)
            json.dumps(
                {
                    "request": {
                        "contents": [
                            {
                                "role": "user",
                                "parts": [
                                    {"fileData": {"mimeType": "application/pdf", "fileUri": "gs://x/y.pdf"}},
                                    {"text": rrn},
                                ],
                            }
                        ],
                        "generationConfig": {"maxOutputTokens": -5},
                    }
                }
            ),
        ]
        for idx, (raw_line, (exp_code, exp_form)) in enumerate(
            zip(vertex_bad_items, [("input_secret", "tailnet_key"), ("input_personal_data", "rrn")])
        ):
            p = self.base / f"v-order-{idx}.jsonl"
            p.write_text(raw_line + "\n", encoding="utf-8")
            rc, out = run_cmd(
                [str(VERTEX_BIN), "submit", "--model", "gemini-3-flash-preview", "--requests", str(p), "--dry-run"],
                env=self._vertex_env(offline=True),
            )
            self.assertEqual((rc, out["code"], out["detail"]), (2, exp_code, {"line": 1, "form": exp_form}))

        # Claude computes requests_sha256 from the single read_bytes() snapshot (no second read).
        cl = load_claude()
        req = self.base / "single-read.jsonl"
        content = (json.dumps(self._claude_line("s1", "hello public")) + "\n").encode("utf-8")
        req.write_bytes(content)
        expected_sha = hashlib.sha256(content).hexdigest()

        env = self._claude_env()
        saved_env = {k: os.environ.get(k) for k in env}
        os.environ.update(env)
        self.addCleanup(
            lambda: [
                os.environ.__setitem__(k, v) if v is not None else os.environ.pop(k, None)
                for k, v in saved_env.items()
            ]
        )

        reads = {"count": 0}
        orig_read_bytes = Path.read_bytes

        def counting_read_bytes(path_self: Path) -> bytes:
            if path_self == req:
                reads["count"] += 1
                if reads["count"] > 1:
                    raise AssertionError("req_path.read_bytes() called more than once")
            return orig_read_bytes(path_self)

        Path.read_bytes = counting_read_bytes  # type: ignore[method-assign]
        try:
            buf = io.StringIO()
            args = argparse.Namespace(
                job="evals",
                requests=str(req),
                queue="auto",
                cache_system=False,
                out=None,
                dry_run=True,
            )
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                cl.cmd_submit(args)
        finally:
            Path.read_bytes = orig_read_bytes  # type: ignore[method-assign]

        self.assertEqual(ctx.exception.code, 0)
        out = json.loads(buf.getvalue())
        self.assertEqual(reads["count"], 1)
        self.assertEqual(out["requests_sha256"], expected_sha)


if __name__ == "__main__":
    unittest.main()
