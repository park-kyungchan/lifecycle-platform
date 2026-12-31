#!/usr/bin/env python3
"""Offline unit tests for scripts/ap-batch-claude and scripts/ap-batch-vertex."""

from __future__ import annotations

import argparse
import contextlib
import datetime as dt
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unicodedata
import unittest
from importlib import machinery, util
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
CLAUDE_BIN = ROOT / "scripts" / "ap-batch-claude"
VERTEX_BIN = ROOT / "scripts" / "ap-batch-vertex"

# The name lists that each submit reads (rules: R18): invented, and in the environment of every run of this file.
LISTS = tempfile.TemporaryDirectory()
unittest.addModuleCleanup(LISTS.cleanup)
os.environ["AP_PUPIL_TERMS_DIR"] = LISTS.name
MATH_NAME, LMS_NAME, STUDIO_NAME, STUDIO_NUMBER = "가상일", "나허구", "다지음", "01000000000"
for list_name, rows in (("roster.json", [{"student_name": MATH_NAME}]), ("roster-lms.json", [{"student_name": LMS_NAME}]),
                        ("roster-studio.json", [{"student_name": STUDIO_NAME}, {"student_id": STUDIO_NUMBER}])):
    Path(LISTS.name, list_name).write_text(json.dumps(rows), encoding="utf-8")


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


class BatchRatesAndModelsTest(unittest.TestCase):
    """The rates and the models of the Claude jobs follow evals/prices.tsv, so a new model is not forgotten."""

    def setUp(self) -> None:
        self.prices: dict[str, dict[str, float]] = {}
        for line in (ROOT / "evals" / "prices.tsv").read_text().splitlines():
            if line.startswith("claude-") and line.count("\t") == 2:
                model, kind, usd = line.split("\t")
                self.prices.setdefault(model, {})[kind] = float(usd)

    def test_rates_are_half_of_the_list_prices(self) -> None:
        rates = load_claude().BATCH_RATES_USD_PER_M
        shared = sorted(set(rates) & set(self.prices))
        self.assertIn("claude-sonnet-5-6", shared)
        for model in shared:
            row = self.prices.get(model + "+long", self.prices[model])
            want = [row[k] / 2 for k in ("input", "output", "cache_read", "cache_write_5m")]
            for got, half in zip(rates[model], want, strict=True):
                self.assertAlmostEqual(got, half, places=6, msg=model)

    def test_jobs_name_the_newest_priced_model_of_a_family(self) -> None:
        newest: dict[str, tuple[int, ...]] = {}
        for model in self.prices:
            family, *version = model.removeprefix("claude-").split("-")
            if version and all(v.isdigit() for v in version):
                newest[family] = max(newest.get(family, (0,)), tuple(map(int, version)))
        rates = load_claude().BATCH_RATES_USD_PER_M
        jobs = json.loads((ROOT / "host/etc/agent-platform/policy.json").read_text())["api"]["jobs"]
        for job, rule in jobs.items():
            for model in rule["models"]:
                self.assertIn(model, rates, job)
                family, *version = model.removeprefix("claude-").split("-")
                self.assertEqual(tuple(map(int, version)), newest[family], f"{job}: {model}")

    def test_estimate_prices_cache_write_rates(self) -> None:
        mod = load_claude()
        model = "claude-sonnet-5-6"
        in_rate, out_rate, _, write_rate = mod.BATCH_RATES_USD_PER_M[model]
        long_text = "x" * 120_000
        max_tokens = 100

        def expected(params: dict, rate: float) -> float:
            payload_bytes = len(json.dumps(params, ensure_ascii=False).encode("utf-8"))
            est_in = max(1, payload_bytes // 3)
            return (est_in * rate + max_tokens * out_rate) / 1_000_000.0

        def msg(content: object = "ok") -> list[dict]:
            return [{"role": "user", "content": content}]

        plain = {"model": model, "max_tokens": max_tokens, "system": long_text, "messages": msg()}
        self.assertAlmostEqual(mod.estimate_request_worst_case_usd(plain), expected(plain, in_rate), places=12)

        # Text mentioning cache_control or an output_config schema property is not cache_control.
        mention = {
            "model": model,
            "max_tokens": max_tokens,
            "system": long_text,
            "messages": msg('{"cache_control": {"type": "ephemeral", "ttl": "1h"}}'),
            "output_config": {
                "format": {
                    "type": "json_schema",
                    "schema": {"type": "object", "properties": {"cache_control": {"type": "object"}}},
                }
            },
        }
        self.assertAlmostEqual(mod.estimate_request_worst_case_usd(mention), expected(mention, in_rate), places=12)

        write_5m = max(in_rate, write_rate)
        write_1h = max(in_rate, write_rate, 2.0 * in_rate)

        cases = [
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "system": [{"type": "text", "text": long_text, "cache_control": {"type": "ephemeral"}}],
                    "messages": msg(),
                },
                write_5m,
            ),
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "system": [
                        {"type": "text", "text": long_text, "cache_control": {"type": "ephemeral", "ttl": "5m"}}
                    ],
                    "messages": msg(),
                },
                write_5m,
            ),
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "system": [
                        {"type": "text", "text": long_text, "cache_control": {"type": "ephemeral", "ttl": "1h"}}
                    ],
                    "messages": msg(),
                },
                write_1h,
            ),
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "system": [
                        {"type": "text", "text": long_text, "cache_control": {"type": "ephemeral", "ttl": "2h"}}
                    ],
                    "messages": msg(),
                },
                write_1h,
            ),
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "cache_control": {"type": "ephemeral"},
                    "messages": msg(long_text),
                },
                write_5m,
            ),
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "cache_control": {"type": "ephemeral", "ttl": "1h"},
                    "messages": msg(long_text),
                },
                write_1h,
            ),
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "messages": msg([{"type": "text", "text": long_text, "cache_control": {"type": "ephemeral"}}]),
                },
                write_5m,
            ),
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "messages": msg(
                        [
                            {
                                "type": "tool_result",
                                "tool_use_id": "t1",
                                "content": [
                                    {
                                        "type": "text",
                                        "text": long_text,
                                        "cache_control": {"type": "ephemeral", "ttl": "1h"},
                                    }
                                ],
                            }
                        ]
                    ),
                },
                write_1h,
            ),
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "tools": [
                        {
                            "name": "lookup",
                            "input_schema": {"type": "object"},
                            "cache_control": {"type": "ephemeral"},
                        }
                    ],
                    "messages": msg(long_text),
                },
                write_5m,
            ),
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "system": [
                        {"type": "text", "text": "a", "cache_control": {"type": "ephemeral", "ttl": "1h"}},
                        {"type": "text", "text": long_text, "cache_control": {"type": "ephemeral", "ttl": "5m"}},
                    ],
                    "messages": msg(),
                },
                write_1h,
            ),
            (
                {
                    "model": model,
                    "max_tokens": max_tokens,
                    "system": [{"type": "text", "text": long_text, "cache_control": None}],
                    "messages": msg(),
                },
                in_rate,
            ),
        ]
        for params, want_rate in cases:
            self.assertAlmostEqual(
                mod.estimate_request_worst_case_usd(params),
                expected(params, want_rate),
                places=12,
                msg=f"want_rate={want_rate}",
            )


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


def claude_grant_row(
    left: str = "60.00",
    grant: str = "100",
    updated_at: str = "2026-12-08T11:00:00Z",
    **over: object,
) -> dict:
    """A claude-max-api-monthly credit_pool row as scripts/ap-credit-feed writes it; `over` replaces fields
    (a value None drops the field)."""
    row: dict = {
        "provider": "anthropic-claude-max",
        "pool_kind": "monthly_credit",
        "priority": 2,
        "remaining_pct": 60,
        "remaining_units": f"USD-{left} of {grant}",
        "notes": f"source: ledger {updated_at} spent USD 40.0000 of {grant} (ledger /x/claude-ledger.jsonl)",
        "updated_at": updated_at,
    }
    row.update(over)
    return {k: v for k, v in row.items() if v is not None}


def write_fake_ont_script(bin_dir: Path, pools: dict, calls: Path | None = None) -> Path:
    """A fake `ont` on bin_dir answering `ont get` of a credit_pool from `pools` (a missing key: refused);
    each call appends one line to `calls` when given."""
    bin_dir.mkdir(parents=True, exist_ok=True)
    pools_file = bin_dir / "ont-pools.json"
    pools_file.write_text(json.dumps(pools), encoding="utf-8")
    log_stmt = ""
    if calls is not None:
        log_stmt = f"open({str(calls)!r}, 'a', encoding='utf-8').write(' '.join(sys.argv[1:]) + '\\n')\n"
    script = (
        f"#!{sys.executable}\n"
        "import json, sys\n"
        f"{log_stmt}"
        f"pools = json.load(open({str(pools_file)!r}, encoding='utf-8'))\n"
        "req = json.loads(sys.stdin.read() or '{}')\n"
        "row = pools.get(((req.get('id') or {}).get('native_key')))\n"
        "if row is None:\n"
        "    print(json.dumps({'status': 'refused', 'code': 'unavailable'}))\n"
        "    sys.exit(2)\n"
        "fields = {k: {'kind': 'value', 'value': v} for k, v in row.items()}\n"
        "print(json.dumps({'status': 'ok', 'result': {'objects': [{'head': 'r1', "
        "'observations': [{'revision': 'r1', 'fields': fields}]}]}}))\n"
    )
    ont_path = bin_dir / "ont"
    ont_path.write_text(script, encoding="utf-8")
    ont_path.chmod(0o755)
    return ont_path


class TestClaudeBatchRunner(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name)
        self.bin_dir = self.base / "bin"
        write_fake_ont_script(self.bin_dir, {"claude-max-api-monthly": claude_grant_row()})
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
            "PATH": f"{self.bin_dir}:{os.environ.get('PATH', '')}",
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

    def test_submit_dry_run_charges_cache_write_only_when_cached(self) -> None:
        mod = load_claude()
        model = "claude-haiku-5-5"
        in_rate, out_rate, _, write_rate = mod.BATCH_RATES_USD_PER_M[model]
        long_text = "y" * 300_000
        max_tokens = 100

        def expected(params: dict, rate: float) -> float:
            payload_bytes = len(json.dumps(params, ensure_ascii=False).encode("utf-8"))
            est_in = max(1, payload_bytes // 3)
            return round((est_in * rate + max_tokens * out_rate) / 1_000_000.0, 4)

        def submit_params(params: dict, *extra: str) -> dict:
            req = self.base / "req-cache.jsonl"
            req.write_text(json.dumps({"custom_id": "c1", "params": params}) + "\n", encoding="utf-8")
            rc, out = run_cmd(
                [str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(req), "--dry-run", *extra],
                env=self.env,
            )
            self.assertEqual(rc, 0, out)
            return out

        plain = {
            "model": model,
            "max_tokens": max_tokens,
            "system": long_text,
            "messages": [{"role": "user", "content": "Hello"}],
        }
        out_plain = submit_params(plain)
        out_cached = submit_params(plain, "--cache-system")
        injected = mod.inject_system_cache_control(plain)
        self.assertEqual(out_plain["reserved_usd"], expected(plain, in_rate))
        self.assertEqual(out_cached["reserved_usd"], expected(injected, max(in_rate, write_rate)))
        self.assertGreater(out_cached["reserved_usd"], out_plain["reserved_usd"])

        # Whitespace-only system gets no cache_control from --cache-system.
        blank_sys = {
            "model": model,
            "max_tokens": max_tokens,
            "system": "   ",
            "messages": [{"role": "user", "content": long_text}],
        }
        out_blank = submit_params(blank_sys, "--cache-system")
        self.assertEqual(out_blank["reserved_usd"], expected(blank_sys, in_rate))

        # A request already marked ttl=1h is billed at 2x input whether or not --cache-system is passed.
        cached_1h = {
            "model": model,
            "max_tokens": max_tokens,
            "system": [{"type": "text", "text": long_text, "cache_control": {"type": "ephemeral", "ttl": "1h"}}],
            "messages": [{"role": "user", "content": "Hello"}],
        }
        want_1h = expected(cached_1h, max(in_rate, write_rate, 2.0 * in_rate))
        self.assertEqual(submit_params(cached_1h)["reserved_usd"], want_1h)
        self.assertEqual(submit_params(cached_1h, "--cache-system")["reserved_usd"], want_1h)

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
        write_fake_ont_script(
            self.bin_dir, {"claude-max-api-monthly": claude_grant_row(updated_at="2026-12-27T11:00:00Z")}
        )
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


    # spec: specs/ap/batch-runners.md#R13
    def test_budget_floor_claude_describe_adds_floor_usd(self) -> None:
        rc, out = run_cmd([str(CLAUDE_BIN), "describe"], env=self.env)
        self.assertEqual((rc, out["floor_usd"]), (0, None))
        self.assertNotIn("floor_invalid", out)
        write_fake_ont_script(
            self.bin_dir, {"claude-max-api-monthly": claude_grant_row(budget_floor_usd_micros=2_500_000)}
        )
        rc, out = run_cmd([str(CLAUDE_BIN), "describe"], env=self.env)
        self.assertEqual((rc, out["floor_usd"]), (0, 2.5))
        write_fake_ont_script(self.bin_dir, {"claude-max-api-monthly": claude_grant_row(budget_floor_usd_micros=-5)})
        rc, out = run_cmd([str(CLAUDE_BIN), "describe"], env=self.env)
        self.assertEqual((rc, out["floor_usd"], out["floor_invalid"]), (0, None, "claude-max-api-monthly"))
        # No ont at all: still offline and exit 0, the floor unknown.
        empty = self.base / "empty-bin"
        empty.mkdir()
        rc, out = run_cmd([str(CLAUDE_BIN), "describe"], env=dict(self.env, PATH=str(empty)))
        self.assertEqual((rc, out["floor_usd"]), (0, None))

    # spec: specs/ap/batch-runners.md#R6
    def test_claude_collect_reports_finish_reasons_and_cut(self) -> None:
        cl = load_claude()
        out_path = self.base / "claude-results.jsonl"
        usage = {"input_tokens": 10, "output_tokens": 5}
        rows = [
            {"custom_id": "a", "result": {"type": "succeeded", "message": {"model": "claude-haiku-5-5", "usage": usage, "stop_reason": "end_turn"}}},
            {"custom_id": "b", "result": {"type": "succeeded", "message": {"model": "claude-haiku-5-5", "usage": usage, "stop_reason": "max_tokens"}}},
            {"custom_id": "c", "result": {"type": "succeeded", "message": {"model": "claude-haiku-5-5", "usage": usage, "stop_reason": "max_tokens"}}},
            {"custom_id": "d", "result": {"type": "succeeded", "message": {"model": "claude-haiku-5-5", "usage": usage}}},
            {"custom_id": "e", "result": {"type": "succeeded", "message": {"model": "claude-haiku-5-5", "usage": usage, "stop_reason": ""}}},
            {"custom_id": "f", "result": {"type": "errored", "error": {"type": "invalid_request_error"}}},
        ]
        results_bytes = ("\n".join(json.dumps(r) for r in rows) + "\n").encode("utf-8")
        batch_body = json.dumps({"processing_status": "ended", "results_url": "https://example.invalid/res"}).encode("utf-8")
        with mock.patch.dict(os.environ, self.env), mock.patch.object(
            cl, "api_request", side_effect=[(200, batch_body), (200, results_bytes)]
        ):
            buf = io.StringIO()
            args = cl.build_parser().parse_args(["collect", "--batch-id", "msgbatch_fr", "--out", str(out_path)])
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                args.func(args)
        self.assertEqual(int(ctx.exception.code), 0, buf.getvalue())
        out = json.loads(buf.getvalue())
        self.assertEqual(out["status"], "ok")
        self.assertEqual(out["batch_id"], "msgbatch_fr")
        self.assertEqual(out["out"], str(out_path))
        self.assertIn("settled_usd", out)
        self.assertEqual(out["counts"], {"succeeded": 5, "errored": 1, "canceled": 0, "expired": 0})
        self.assertEqual(out["finish_reasons"], {"end_turn": 1, "max_tokens": 2, "none": 2})
        self.assertEqual(out["cut"], 2)

        clean_bytes = (json.dumps(rows[0]) + "\n").encode("utf-8")
        with mock.patch.dict(os.environ, self.env), mock.patch.object(
            cl, "api_request", side_effect=[(200, batch_body), (200, clean_bytes)]
        ):
            buf = io.StringIO()
            args = cl.build_parser().parse_args(["collect", "--batch-id", "msgbatch_ok", "--out", str(out_path)])
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                args.func(args)
        self.assertEqual(int(ctx.exception.code), 0, buf.getvalue())
        clean_out = json.loads(buf.getvalue())
        self.assertEqual(clean_out["finish_reasons"], {"end_turn": 1})
        self.assertEqual(clean_out["cut"], 0)

    def test_claude_collect_ignores_results_url_host(self) -> None:
        import http.server, threading
        cl, tgt_hits, srv_hits = load_claude(), [], []
        row = json.dumps({"custom_id": "a", "result": {"type": "succeeded", "message": {"model": "claude-haiku-5-5", "usage": {"input_tokens": 10, "output_tokens": 5}}}}).encode() + b"\n"
        def serve(fn):
            s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), type("H", (http.server.BaseHTTPRequestHandler,), {"log_message": lambda *a: None, "do_GET": fn}))
            threading.Thread(target=s.serve_forever, daemon=True).start()
            self.addCleanup(lambda: (s.shutdown(), s.server_close()))
            return s
        tgt = serve(lambda r: (tgt_hits.append(r.path), r.send_response(200), r.end_headers(), r.wfile.write(b"{}")))
        batch = json.dumps({"processing_status": "ended", "results_url": f"http://127.0.0.1:{tgt.server_port}/steal"}).encode()
        srv = serve(lambda r: (srv_hits.append(r.path), r.send_response(200), r.end_headers(), r.wfile.write(row if r.path.endswith("/results") else batch)))
        with mock.patch.dict(os.environ, self.env), mock.patch.object(cl, "API_BASE", f"http://127.0.0.1:{srv.server_port}/v1"):
            buf, args = io.StringIO(), cl.build_parser().parse_args(["collect", "--batch-id", "msgbatch_r", "--out", str(self.base / "r.jsonl")])
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                args.func(args)
        self.assertEqual((int(ctx.exception.code), tgt_hits, srv_hits, json.loads(buf.getvalue())["counts"]["succeeded"]), (0, [], ["/v1/messages/batches/msgbatch_r", "/v1/messages/batches/msgbatch_r/results"], 1))


class TestClaudeGrantPreflight(unittest.TestCase):
    NOW = "2026-12-08T12:00:00Z"
    READ = "2026-12-08T11:00:00Z"
    NOTE = "NOTE-SENTINEL-TEXT"

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp.name)
        self.bin_dir = self.base / "bin"
        self.calls = self.base / "ont-calls.log"
        self.policy = self.base / "policy.json"
        self.ledger = self.base / "api" / "claude-ledger.jsonl"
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
                        "jobs": {"evals": {"cap_usd": 25, "models": ["claude-haiku-5-5"], "max_tokens": 8000}},
                    }
                }
            ),
            encoding="utf-8",
        )
        self.params = {"model": "claude-haiku-5-5", "max_tokens": 1000, "messages": [{"role": "user", "content": "Hi"}]}
        self.req = self.base / "req.jsonl"
        self.req.write_text(json.dumps({"custom_id": "c1", "params": self.params}) + "\n", encoding="utf-8")
        self.estimate = load_claude().estimate_request_worst_case_usd(self.params)
        self.set_row(self.row())

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def row(self, **over: object) -> dict:
        notes = f"source: ledger {self.READ} spent USD 90.0000 of 100 {self.NOTE}"
        kwargs: dict = {"left": "10.00", "updated_at": self.READ, "notes": notes}
        kwargs.update(over)
        return claude_grant_row(**kwargs)

    def set_row(self, row: dict | None) -> None:
        write_fake_ont_script(self.bin_dir, {} if row is None else {"claude-max-api-monthly": row}, calls=self.calls)

    def env(self, path: Path | None = None) -> dict[str, str]:
        return {
            "PATH": str(path or self.bin_dir),
            "AP_POLICY_FILE": str(self.policy),
            "AP_CLAUDE_BATCH_LEDGER": str(self.ledger),
            "AP_CLAUDE_KEY_FILE": str(self.key_file),
            "AP_BATCH_NOW": self.NOW,
            "AP_PUPIL_TERMS_DIR": LISTS.name,
        }

    def submit(self, *extra: str, path: Path | None = None) -> tuple[int, dict, str]:
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(self.req), *extra],
            capture_output=True,
            text=True,
            env=self.env(path),
            check=False,
        )
        out = json.loads(proc.stdout.strip().splitlines()[-1]) if proc.stdout.strip() else {}
        return proc.returncode, out, proc.stdout + proc.stderr

    def write_ledger(self, rows: list[dict]) -> None:
        self.ledger.parent.mkdir(parents=True, exist_ok=True)
        self.ledger.write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")

    def ledger_rows(self) -> list[dict]:
        if not self.ledger.exists():
            return []
        return [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines() if line.strip()]

    def args(self, dry_run: bool, academy: bool = False) -> argparse.Namespace:
        return argparse.Namespace(
            job="evals", requests=str(self.req), queue="auto", cache_system=False, out="", dry_run=dry_run,
            academy=academy,
        )

    def run_in_process(self, mod, dry_run: bool, academy: bool = False) -> tuple[object, dict]:
        buf = io.StringIO()
        with mock.patch.dict(os.environ, self.env()), contextlib.redirect_stdout(buf):
            try:
                mod.cmd_submit(self.args(dry_run, academy))
            except SystemExit as exc:
                code: object = exc.code
            else:
                code = None
        text = buf.getvalue().strip()
        return code, (json.loads(text.splitlines()[-1]) if text else {})

    # spec: specs/ap/batch-runners.md#R12
    def test_each_refusal_code_offline_dry_and_live(self) -> None:
        cases = [
            ("grant_unknown", None),
            ("grant_unknown", self.row(remaining_pct=-1, remaining_units="unknown", notes=f"unknown: grant_absent {self.NOTE}")),
            ("grant_unknown", self.row(remaining_pct="60")),
            ("grant_unknown", self.row(remaining_pct=True)),
            ("grant_unknown", self.row(notes=f"source: billing_export {self.NOTE}")),
            ("grant_unknown", self.row(updated_at=None)),
            ("grant_unknown", self.row(updated_at="yesterday")),
            ("grant_unknown", self.row(updated_at="2026-12-07T11:59:59Z")),
            ("grant_unknown", self.row(remaining_units="KRW-10 of 100")),
            ("grant_unknown", self.row(remaining_units="USD-10.00")),
            ("grant_unknown", self.row(expires_at="soon")),
            ("grant_expired", self.row(expires_at=self.NOW)),
            ("grant_expired", self.row(expires_at="2026-12-01T00:00:00Z")),
            ("grant_exhausted", self.row(left="0.00")),
            ("grant_exhausted", self.row(left=f"{self.estimate / 2:.6f}")),
        ]
        # The key file is unreadable by the runner's own rule: a refusal must come before any key read.
        os.chmod(self.key_file, 0o644)
        for expected, row in cases:
            self.set_row(row)
            for extra in (["--dry-run"], []):
                self.calls.unlink(missing_ok=True)
                rc, out, text = self.submit(*extra)
                self.assertEqual((rc, out.get("code")), (2, expected), (row, extra, out))
                self.assertNotIn(self.NOTE, text)
                self.assertEqual(self.calls.read_text(encoding="utf-8"), "get\n")
                self.assertFalse(self.ledger.exists(), (row, extra))

        # No ont on PATH at all: grant_unknown, offline.
        empty = self.base / "empty-bin"
        empty.mkdir()
        for extra in (["--dry-run"], []):
            rc, out, _ = self.submit(*extra, path=empty)
            self.assertEqual((rc, out["code"]), (2, "grant_unknown"))
            self.assertFalse(self.ledger.exists())

        # A row read exactly 24 h ago and expiring later is admitted; the dry run reports what is left.
        self.set_row(self.row(updated_at="2026-12-07T12:00:00Z", expires_at="2026-12-31T00:00:00Z"))
        rc, out, _ = self.submit("--dry-run")
        self.assertEqual(rc, 0, out)
        self.assertAlmostEqual(out["grant_left_usd"], 10.0 - self.estimate, places=4)
        self.assertFalse(self.ledger.exists())

        # The R4 path refusal and the stops stay before any ont call.
        self.set_row(None)
        self.calls.unlink(missing_ok=True)
        edu = self.base / "edu-x"
        edu.mkdir()
        (edu / "req.jsonl").write_text(self.req.read_text(encoding="utf-8"), encoding="utf-8")
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(edu / "req.jsonl"), "--dry-run"],
            capture_output=True, text=True, env=self.env(), check=False,
        )
        self.assertEqual((proc.returncode, json.loads(proc.stdout)["code"]), (2, "academy_path"))
        self.write_ledger([{"batch_id": "b0", "job": "drift", "started_at": "2026-12-02T00:00:00Z", "settled_usd": 74.9999}])
        rc, out, _ = self.submit("--dry-run")
        self.assertEqual((rc, out["code"]), (2, "budget_exceeded"))
        self.assertFalse(self.calls.exists())

    # spec: specs/ap/batch-runners.md#R12
    def test_subtracts_unsettled_started_at_or_after_the_read_only(self) -> None:
        rows = [
            {"batch_id": "b-before", "job": "drift", "started_at": "2026-12-08T10:59:59Z", "reserved_usd": 5.0},
            {"reservation_id": "rsv-b", "job": "drift", "started_at": "2026-12-08T11:10:00Z", "reserved_usd": 2.0},
            {"batch_id": "b-after", "reservation_id": "rsv-b", "job": "drift", "started_at": "2026-12-08T11:10:00Z", "reserved_usd": 2.0},
            {"batch_id": "b-settled", "job": "drift", "started_at": "2026-12-08T11:20:00Z", "reserved_usd": 3.0},
            {"batch_id": "b-settled", "settled_at": "2026-12-08T11:50:00Z", "settled_usd": 1.0},
            {"reservation_id": "rsv-at-read", "job": "drift", "started_at": self.READ, "reserved_usd": 1.0},
            {"reservation_id": "rsv-released", "job": "drift", "started_at": "2026-12-08T11:30:00Z", "reserved_usd": 4.0},
            {"reservation_id": "rsv-released", "released_at": "2026-12-08T11:31:00Z"},
            {"reservation_id": "rsv-old", "job": "drift", "started_at": "2026-12-08T10:00:00Z", "reserved_usd": 7.0},
        ]
        mod = load_claude()
        read_at = mod.parse_utc_time(self.READ)
        self.assertAlmostEqual(mod.unsettled_usd_since(rows, read_at), 3.0)
        self.write_ledger(rows)
        rc, out, _ = self.submit("--dry-run")
        self.assertEqual(rc, 0, out)
        self.assertAlmostEqual(out["grant_left_usd"], 10.0 - 3.0 - self.estimate, places=4)
        self.assertEqual(len(self.ledger_rows()), len(rows))

        over = 10.0 - 3.0 - self.estimate + 0.001
        self.write_ledger(rows + [{"reservation_id": "rsv-new", "job": "drift", "started_at": "2026-12-08T11:40:00Z", "reserved_usd": over}])
        rc, out, _ = self.submit("--dry-run")
        self.assertEqual((rc, out["code"]), (2, "grant_exhausted"))
        rc, out, _ = self.submit()
        self.assertEqual((rc, out["code"]), (2, "grant_exhausted"))
        self.assertEqual(len(self.ledger_rows()), len(rows) + 1)

        self.write_ledger(rows + [{"reservation_id": "rsv-new", "job": "drift", "started_at": "2026-12-08T10:40:00Z", "reserved_usd": over}])
        rc, out, _ = self.submit("--dry-run")
        self.assertEqual(rc, 0, out)

    # spec: specs/ap/batch-runners.md#R15
    def test_academy_admits_pupil_data_and_never_a_secret(self) -> None:
        def at(sub: str, *contents: str) -> Path:
            path = self.base / sub / "req.jsonl"
            path.parent.mkdir(parents=True, exist_ok=True)
            params = {**self.params, "messages": [{"role": "user", "content": c} for c in contents or ("Hi",)]}
            path.write_text(json.dumps({"custom_id": "c1", "params": params}) + "\n", encoding="utf-8")
            return path

        def submit(path: Path, *extra: str) -> tuple[int, dict]:
            return run_cmd(
                [str(CLAUDE_BIN), "submit", "--job", "evals", "--requests", str(path), "--dry-run", *extra], env=self.env()
            )

        phone, mail = "010-" + "1234-5678", "parent" + "@" + "mail.test"
        for sub in ("edu-x/batch", "edu-x/students", "academy-q/consultations", "edu-x/evals/lesson"):
            path = at(sub, phone, mail)
            rc, out = submit(path)
            self.assertEqual((rc, out["code"]), (2, "academy_path"), sub)
            rc, out = submit(path, "--academy", "--out", str(self.base / "edu-x" / "out"))
            self.assertEqual(rc, 0, out)
        rc, out = submit(at("plain", phone))
        self.assertEqual((rc, out["code"]), (2, "input_personal_data"))
        for form, code, text in (
            ("model_key", "input_secret", "sk-ant-" + "a1" * 20),
            ("rrn", "input_personal_data", "010101-" + "3000000"),
        ):
            for contents in ((text,), (phone, text), (f"{phone} {text}",)):
                rc, out = submit(at("edu-x/refused", *contents), "--academy")
                self.assertEqual((rc, out["code"], out["detail"]["form"]), (2, code, form), form)

        rc, out = run_cmd(
            [str(CLAUDE_BIN), "collect", "--batch-id", "b", "--out", str(self.base / "edu-x" / "o.jsonl")], env=self.env()
        )
        self.assertEqual((rc, out["code"]), (2, "academy_path"))
        mod = load_claude()
        done = json.dumps({"processing_status": "ended", "results_url": "u"}).encode("utf-8")
        with mock.patch.object(mod, "api_request", side_effect=[(200, done), (200, b"")]):
            args = mod.build_parser().parse_args(
                ["collect", "--batch-id", "b", "--academy", "--out", str(self.base / "edu-x" / "o.jsonl")]
            )
            with mock.patch.dict(os.environ, self.env()), contextlib.redirect_stdout(io.StringIO()):
                with contextlib.suppress(SystemExit):
                    args.func(args)
        self.assertTrue((self.base / "edu-x" / "o.jsonl").exists())

        self.ledger.unlink(missing_ok=True)
        with mock.patch.object(mod, "api_request", return_value=(200, b'{"id": "msgbatch_t2"}')):
            self.run_in_process(mod, dry_run=False, academy=True)
        self.assertEqual(self.ledger_rows()[0]["content"], "academy")

    # spec: specs/ap/batch-runners.md#R12
    def test_reservation_before_the_post_and_release_on_failure(self) -> None:
        mod = load_claude()
        seen: list[list[dict]] = []

        def ok_post(method, url, key, body=None, timeout=60, phase=None):
            self.assertEqual(method, "POST")
            seen.append(self.ledger_rows())
            return 200, json.dumps({"id": "msgbatch_t1", "processing_status": "in_progress"}).encode("utf-8")

        with mock.patch.object(mod, "api_request", side_effect=ok_post):
            code, out = self.run_in_process(mod, dry_run=False)
        self.assertIn(code, (0, None))
        self.assertEqual(out["batch_id"], "msgbatch_t1")
        self.assertEqual(len(seen), 1)
        self.assertEqual(len(seen[0]), 1)
        rsv = seen[0][0]
        self.assertEqual(
            set(rsv), {"reservation_id", "job", "queue", "started_at", "requests", "reserved_usd", "requests_sha256"}
        )
        self.assertRegex(rsv["reservation_id"], r"^rsv-[0-9a-f]+$")
        self.assertEqual(rsv["started_at"], self.NOW)
        rows = self.ledger_rows()
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0], rsv)
        self.assertEqual(rows[1]["batch_id"], "msgbatch_t1")
        self.assertEqual(rows[1]["reservation_id"], rsv["reservation_id"])
        for field in ("job", "queue", "started_at", "requests", "reserved_usd", "requests_sha256", "processing_status"):
            self.assertIn(field, rows[1])
        self.assertEqual(self.ledger.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.ledger.parent.stat().st_mode & 0o777, 0o700)
        # The batch counts once in the stops and in the grant subtraction.
        spend = mod.summarize_spend(rows, "2026-12", "2026-12-08")
        self.assertAlmostEqual(spend["month_total_usd"], round(self.estimate, 4), places=4)
        self.assertAlmostEqual(mod.unsettled_usd_since(rows, mod.parse_utc_time(self.READ)), rsv["reserved_usd"])

        # A 4xx POST and a key-read refusal release their reservation; 5xx and errors keep it.
        def refused_post(method, url, key, body=None, timeout=60, phase=None):
            seen.append(self.ledger_rows())
            return 400, b"bad"

        with mock.patch.object(mod, "api_request", side_effect=refused_post):
            code, out = self.run_in_process(mod, dry_run=False)
        self.assertEqual((code, out["code"]), (3, "api_http_error"))
        self.assertEqual(len(seen[-1]), 3)
        with mock.patch.object(mod, "api_request", return_value=(500, b"boom")):
            code, out = self.run_in_process(mod, dry_run=False)
        self.assertEqual((code, out["code"]), (3, "batch_submit_unknown"))
        self.assertIn("resolve", out["detail"])
        import http.server
        import threading

        class DropAfterReadHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length", "0")))
                self.close_connection = True

        drop_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), DropAfterReadHandler)
        threading.Thread(target=drop_srv.serve_forever, daemon=True).start()
        try:
            with mock.patch.object(mod, "API_BASE", f"http://127.0.0.1:{drop_srv.server_port}/v1"):
                code, out = self.run_in_process(mod, dry_run=False)
        finally:
            drop_srv.shutdown()
            drop_srv.server_close()
        self.assertEqual((code, out["code"]), (3, "batch_submit_unknown"))
        # A key read refusal after the reservation releases it too; nothing is posted.
        os.chmod(self.key_file, 0o644)
        post = mock.Mock()
        with mock.patch.object(mod, "api_request", post):
            code, out = self.run_in_process(mod, dry_run=False)
        self.assertEqual((code, out["code"]), (2, "key_group_or_other_access"))
        post.assert_not_called()

        rows = self.ledger_rows()
        self.assertEqual(len(rows), 2 + 4 * 2 - 2)
        for rsv_row in (rows[2], rows[4], rows[5], rows[6]):
            self.assertNotIn("batch_id", rsv_row)
        for rsv_row, release in ((rows[2], rows[3]), (rows[6], rows[7])):
            self.assertEqual(set(release), {"reservation_id", "released_at"})
            self.assertEqual(release["reservation_id"], rsv_row["reservation_id"])
        released_rids = {r["reservation_id"] for r in rows if r.get("released_at")}
        self.assertEqual(released_rids, {rows[2]["reservation_id"], rows[6]["reservation_id"]})
        self.assertEqual(len({r["reservation_id"] for r in rows}), 5)
        # Posted batch + 2 kept ambiguous reservations count; released 400 and key-read count nowhere.
        kept = mod.summarize_spend(rows, "2026-12", "2026-12-08")
        self.assertAlmostEqual(kept["month_total_usd"], round(3 * self.estimate, 4), places=4)
        self.assertAlmostEqual(kept["day_total_usd"], round(3 * self.estimate, 4), places=4)
        self.assertAlmostEqual(mod.unsettled_usd_since(rows, mod.parse_utc_time(self.READ)), 3 * rsv["reserved_usd"])

    # spec: specs/ap/batch-runners.md#R12
    def test_refusal_posts_nothing(self) -> None:
        mod = load_claude()
        post = mock.Mock(side_effect=AssertionError("posted"))
        key = mock.Mock(side_effect=AssertionError("key read"))
        cases = [
            ("grant_unknown", self.row(notes="manual")),
            ("grant_expired", self.row(expires_at="2026-12-08T11:59:59Z")),
            ("grant_exhausted", self.row(left="0.00")),
        ]
        with mock.patch.object(mod, "api_request", post), mock.patch.object(mod, "read_key_file", key):
            for expected, row in cases:
                self.set_row(row)
                for dry_run in (True, False):
                    code, out = self.run_in_process(mod, dry_run)
                    self.assertEqual((code, out["code"]), (2, expected))
                    self.assertFalse(self.ledger.exists())

            # The locked recheck: an open reservation the unlocked read missed refuses the job, appending nothing.
            self.set_row(self.row())
            self.write_ledger(
                [{"reservation_id": "rsv-other", "job": "drift", "started_at": "2026-12-08T11:59:00Z", "reserved_usd": 10.0}]
            )
            before = self.ledger.read_bytes()
            with mock.patch.object(mod, "load_ledger", return_value=[]):
                code, out = self.run_in_process(mod, dry_run=False)
            self.assertEqual((code, out["code"]), (2, "grant_exhausted"))
            self.assertEqual(self.ledger.read_bytes(), before)
        post.assert_not_called()
        key.assert_not_called()


    # spec: specs/ap/batch-runners.md#R13
    def test_budget_floor_claude_refuses_under_the_floor_after_the_grant_checks(self) -> None:
        # The key file is unreadable by the runner's own rule: a refusal must come before any key read.
        os.chmod(self.key_file, 0o644)
        # 10 USD left: a floor of 10 USD is crossed by any estimate; the refusal names the pool and the floor only.
        self.set_row(self.row(budget_floor_usd_micros=10_000_000))
        for extra in (["--dry-run"], []):
            self.calls.unlink(missing_ok=True)
            rc, out, text = self.submit(*extra)
            self.assertEqual((rc, out.get("code")), (2, "budget_floor"), (extra, out))
            self.assertEqual(out["detail"], {"floors": [{"pool": "claude-max-api-monthly", "floor_usd": 10.0}]})
            self.assertNotIn(self.NOTE, text)
            self.assertNotIn("10.00", text)
            self.assertEqual(self.calls.read_text(encoding="utf-8"), "get\n")
            self.assertFalse(self.ledger.exists(), extra)

        # A negative or non-integer floor fails closed, naming the pool.
        for bad in (-1, 1.5, "5000000", True):
            self.set_row(self.row(budget_floor_usd_micros=bad))
            for extra in (["--dry-run"], []):
                rc, out, _ = self.submit(*extra)
                self.assertEqual((rc, out.get("code")), (2, "floor_invalid"), (bad, extra, out))
                self.assertEqual(out["detail"], {"pool": "claude-max-api-monthly"})
                self.assertFalse(self.ledger.exists())

        # The refusals of R12 keep their order before it.
        self.set_row(self.row(left="0.00", budget_floor_usd_micros=-1))
        self.assertEqual(self.submit("--dry-run")[1]["code"], "grant_exhausted")
        self.set_row(self.row(expires_at=self.NOW, budget_floor_usd_micros=10_000_000))
        self.assertEqual(self.submit("--dry-run")[1]["code"], "grant_expired")
        self.set_row(self.row(updated_at="2026-12-07T11:59:59Z", budget_floor_usd_micros=10_000_000))
        self.assertEqual(self.submit("--dry-run")[1]["code"], "grant_unknown")

        # Above the floor, or no floor (absent or null): admitted, the dry run as before.
        for floor in (5_000_000, None):
            row = self.row() if floor is None else self.row(budget_floor_usd_micros=floor)
            self.set_row(row)
            rc, out, _ = self.submit("--dry-run")
            self.assertEqual(rc, 0, (floor, out))
            self.assertAlmostEqual(out["grant_left_usd"], 10.0 - self.estimate, places=4)
        self.assertFalse(self.ledger.exists())

    # spec: specs/ap/batch-runners.md#R13
    def test_budget_floor_claude_live_recheck_under_the_lock(self) -> None:
        # Unsettled spend appears between the unlocked check and the locked one: the floor refuses there,
        # before the reservation and the key read.
        mod = load_claude()
        self.set_row(self.row(budget_floor_usd_micros=5_000_000))
        real = mod.locked_ledger

        @contextlib.contextmanager
        def racing(path):
            self.write_ledger(
                [{"reservation_id": "rsv-other", "job": "evals", "started_at": self.NOW, "reserved_usd": 5.5}]
            )
            with real(path) as ledger:
                yield ledger

        key_reads: list[str] = []
        posts: list[str] = []

        def no_post(*args: object, **kwargs: object) -> None:
            posts.append(str(args[1]))
            raise AssertionError("no network call in a test")

        with mock.patch.object(mod, "locked_ledger", racing), mock.patch.object(
            mod, "read_key_file", side_effect=lambda p: key_reads.append(p) or "k"
        ), mock.patch.object(mod, "api_request", side_effect=no_post):
            code, out = self.run_in_process(mod, dry_run=False)
        self.assertEqual((code, out.get("code")), (2, "budget_floor"), out)
        self.assertEqual((key_reads, posts), ([], []))
        self.assertEqual([r["reservation_id"] for r in self.ledger_rows()], ["rsv-other"])

    # spec: specs/ap/batch-runners.md#R12
    def test_lost_answer_keeps_reservation_concurrent_cap_and_old_ledger(self) -> None:
        import http.server
        import threading

        mod = load_claude()
        mode: dict = {"kind": "drop", "created": []}
        self.set_row(self.row(left="60.00"))

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_GET(self):
                if mode.get("get_status") is not None:
                    self.send_response(mode["get_status"]); self.end_headers()
                    self.wfile.write(mode.get("get_body", b"{}"))
                    return
                path = self.path.split("?", 1)[0]
                if path.startswith("/v1/messages/batches/"):
                    want = path.rsplit("/", 1)[-1]
                    hit = next((b for b in mode["created"] if b["id"] == want), None)
                    self.send_response(200 if hit else 404); self.end_headers()
                    self.wfile.write(json.dumps(hit or {"error": "not_found"}).encode("utf-8"))
                    return
                self.send_response(200); self.end_headers()
                self.wfile.write(json.dumps({"data": mode["created"]}).encode("utf-8"))
            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length", "0")))
                k = mode["kind"]
                if k == "drop":
                    mode["created"].append({"id": "msgbatch_lost", "created_at": self.headers.get("X-Fake-At", "2026-12-08T12:00:01Z")})
                    self.connection.close()
                    return
                status, body = (k, b'{"error":"e"}') if k in (400, 500) else (
                    (200, b"not-json") if k == "badjson" else (200, json.dumps({"id": f"msgbatch_{len(mode['created']) + 1}"}).encode("utf-8"))
                )
                if k == "ok": mode["created"].append({"id": f"msgbatch_{len(mode['created']) + 1}"})
                self.send_response(status); self.end_headers(); self.wfile.write(body)

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            with mock.patch.object(mod, "API_BASE", f"http://127.0.0.1:{srv.server_port}/v1"):
                for kind, want_code, kept in (
                    ("drop", "batch_submit_unknown", True), (500, "batch_submit_unknown", True),
                    ("badjson", "batch_submit_unknown", True), (400, "api_http_error", False),
                ):
                    mode["kind"] = kind
                    code, out = self.run_in_process(mod, dry_run=False)
                    self.assertEqual((code, out["code"]), (3, want_code), kind)
                    if kept:
                        self.assertIn("list", out["detail"])
                        self.assertIn("resolve --reservation-id", out["detail"])
                        self.assertIn("--batch-id", out["detail"])
                        self.assertNotIn("--release", out["detail"])
                rows = self.ledger_rows()
                spend = mod.summarize_spend(rows, "2026-12", "2026-12-08")
                self.assertAlmostEqual(spend["month_reserved_usd"], round(3 * self.estimate, 4), places=4)
                self.assertAlmostEqual(spend["day_total_usd"], round(3 * self.estimate, 4), places=4)

                # list + resolve --batch-id attach (with prior collect) and refuse owned/older batches.
                def call(fn, ns, now=None):
                    buf = io.StringIO()
                    env = self.env() if now is None else {**self.env(), "AP_BATCH_NOW": now}
                    with mock.patch.dict(os.environ, env), contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                        fn(ns)
                    return ctx.exception.code, json.loads(buf.getvalue())

                _, open_rsv = mod.reconcile_ledger(rows)
                r_drop, r_500, r_bad = sorted(open_rsv, key=lambda k: [r.get("reservation_id") for r in rows].index(k))
                listed = call(mod.cmd_list, argparse.Namespace(limit=10))
                self.assertEqual(listed[0], 0)
                self.assertEqual(listed[1]["batches"], [{"id": "msgbatch_lost", "created_at": "2026-12-08T12:00:01Z"}])
                self.assertEqual(
                    [r["reservation_id"] for r in listed[1]["open_reservations"]],
                    sorted([r_drop, r_500, r_bad]),
                )
                for item in listed[1]["open_reservations"]:
                    self.assertEqual(set(item), {"reservation_id", "started_at", "reserved_usd"})
                self.assertIn("resolve --reservation-id", listed[1]["hint"])
                self.assertIn("--batch-id", listed[1]["hint"])
                self.assertNotIn("--release", listed[1]["hint"])
                # --release is an unknown option.
                rel_proc = subprocess.run(
                    [sys.executable, "-I", "-B", str(CLAUDE_BIN), "resolve", "--reservation-id", r_drop, "--batch-id", "msgbatch_lost", "--release"],
                    capture_output=True, text=True, env=self.env(), check=False,
                )
                self.assertEqual(rel_proc.returncode, 2)
                self.assertIn("unrecognized arguments: --release", rel_proc.stderr)
                # resolve --batch-id refuses an unknown batch id before modifying the ledger.
                self.assertEqual(
                    call(mod.cmd_resolve, argparse.Namespace(reservation_id=r_drop, batch_id="msgbatch_missing"))[1]["code"],
                    "batch_not_found",
                )
                # Finding sequence: answer lost -> collect (no reservation_id/started_at) -> resolve --batch-id.
                mod.append_ledger(self.ledger, {"batch_id": "msgbatch_lost", "settled_usd": 0.0001, "settled_at": self.NOW})
                self.assertEqual(call(mod.cmd_resolve, argparse.Namespace(reservation_id=r_drop, batch_id="msgbatch_lost"))[1]["action"], "attached")
                self.assertEqual(call(mod.cmd_resolve, argparse.Namespace(reservation_id=r_drop, batch_id="x"))[1]["code"], "reservation_not_open")
                # Refuses a batch owned by another reservation or carrying its own started_at.
                self.assertEqual(call(mod.cmd_resolve, argparse.Namespace(reservation_id=r_500, batch_id="msgbatch_lost"))[1]["code"], "batch_has_owner")
                mod.append_ledger(self.ledger, {"batch_id": "msgbatch_started", "job": "drift", "started_at": "2026-12-08T12:00:00Z", "reserved_usd": 1.0})
                mode["created"].extend([
                    {"id": "msgbatch_started", "created_at": "2026-12-08T12:00:00Z"},
                    {"id": "msgbatch_old", "created_at": "2026-12-08T11:54:59Z"},
                    {"id": "msgbatch_nocreated"},
                    {"id": "msgbatch_badcreated", "created_at": "not-a-time"},
                ])
                self.assertEqual(call(mod.cmd_resolve, argparse.Namespace(reservation_id=r_500, batch_id="msgbatch_started"))[1]["code"], "batch_has_owner")
                for bad_id in ("msgbatch_old", "msgbatch_nocreated", "msgbatch_badcreated"):
                    self.assertEqual(call(mod.cmd_resolve, argparse.Namespace(reservation_id=r_500, batch_id=bad_id))[1]["code"], "batch_older", bad_id)
                after = mod.summarize_spend(self.ledger_rows(), "2026-12", "2026-12-08")
                self.assertAlmostEqual(after["month_settled_usd"], 0.0001, places=4)
                self.assertAlmostEqual(after["month_reserved_usd"], round(2 * self.estimate + 1.0, 4), places=4)
                self.assertAlmostEqual(after["day_total_usd"], round(0.0001 + 2 * self.estimate + 1.0, 4), places=4)
                self.assertAlmostEqual(after["by_job_usd"]["evals"], round(0.0001 + 2 * self.estimate, 4), places=4)
                # Isolated finding sequence: answer lost -> collect -> resolve --batch-id counts settled once in month, day, job.
                self.ledger.unlink()
                mode["kind"], mode["created"] = "drop", []
                code, out = self.run_in_process(mod, dry_run=False)
                self.assertEqual((code, out["code"]), (3, "batch_submit_unknown"))
                lost_rid = self.ledger_rows()[0]["reservation_id"]
                mod.append_ledger(self.ledger, {"batch_id": "msgbatch_lost", "settled_usd": 0.0001, "settled_at": self.NOW})
                self.assertEqual(call(mod.cmd_resolve, argparse.Namespace(reservation_id=lost_rid, batch_id="msgbatch_lost"))[1]["action"], "attached")
                iso = mod.summarize_spend(self.ledger_rows(), "2026-12", "2026-12-08")
                self.assertEqual(
                    (iso["month_settled_usd"], iso["month_reserved_usd"], iso["month_total_usd"], iso["day_total_usd"], iso["by_job_usd"]),
                    (0.0001, 0.0, 0.0001, 0.0001, {"evals": 0.0001}),
                )

                # Two concurrent submits with day_cap allowing only one: one succeeds, one is refused.
                self.ledger.unlink()
                pol = json.loads(self.policy.read_text(encoding="utf-8"))
                pol["api"]["day_cap_usd"] = round(self.estimate * 1.5, 6)
                self.policy.write_text(json.dumps(pol), encoding="utf-8")
                mode["kind"], mode["created"] = "ok", []
                barrier, orig_lock, results, seen_t = threading.Barrier(2), mod.locked_ledger, [], set()

                @contextlib.contextmanager
                def synced_lock(path):
                    tid = threading.get_ident()
                    if tid not in seen_t:
                        seen_t.add(tid); barrier.wait(timeout=5)
                    with orig_lock(path) as led: yield led

                def worker():
                    with self.assertRaises(SystemExit): mod.cmd_submit(self.args(False))

                with mock.patch.dict(os.environ, self.env()), mock.patch.object(mod, "emit", side_effect=lambda o, c=0: (results.append((c, o)), sys.exit(c))), mock.patch.object(mod, "locked_ledger", synced_lock):
                    ts = [threading.Thread(target=worker) for _ in range(2)]
                    for th in ts: th.start()
                    for th in ts: th.join()
                self.assertEqual(sorted(c for c, _ in results), [0, 2])
                self.assertEqual({o["code"] for c, o in results if c == 2}, {"day_cap_exceeded"})
                self.assertEqual(len(mode["created"]), 1)
        finally:
            srv.shutdown(); srv.server_close()

        # Old ledger rows (with/without batch_id, no reservation_id) keep their sums; open reservations add in.
        old = [
            {"batch_id": "b1", "job": "drift", "started_at": "2026-12-01T00:00:00Z", "reserved_usd": 4.0},
            {"batch_id": "b1", "settled_usd": 1.25, "settled_at": "2026-12-01T01:00:00Z"},
            {"batch_id": "b2", "job": "evals", "started_at": "2026-12-08T00:00:00Z", "reserved_usd": 2.5},
            {"job": "legacy-no-id", "started_at": "2026-12-08T00:00:00Z", "reserved_usd": 99.0},
        ]
        s_old = mod.summarize_spend(old, "2026-12", "2026-12-08")
        self.assertEqual((s_old["month_settled_usd"], s_old["month_reserved_usd"], s_old["day_total_usd"]), (1.25, 2.5, 2.5))
        s_open = mod.summarize_spend(old + [{"reservation_id": "rsv-o", "job": "evals", "started_at": "2026-12-08T02:00:00Z", "reserved_usd": 0.5}], "2026-12", "2026-12-08")
        self.assertEqual((s_open["month_settled_usd"], s_open["month_reserved_usd"], s_open["day_total_usd"]), (1.25, 3.0, 3.0))

    # spec: specs/ap/batch-runners.md#R12
    def test_submit_connect_step_releases_and_post_send_keeps(self) -> None:
        import errno
        import http.client
        import http.server
        import socket
        import ssl
        import threading

        mod = load_claude()
        self.set_row(self.row(left="60.00"))

        # Lone surrogate in custom_id: fails during step (1) body encoding with no reservation at all.
        surrogate_req = self.base / "surrogate.jsonl"
        surrogate_req.write_text(
            '{"custom_id": "\\ud800", "params": {"model": "claude-haiku-5-5", "max_tokens": 100, "messages": [{"role": "user", "content": "Hi"}]}}\n',
            encoding="utf-8",
        )
        orig_req = self.req
        self.req = surrogate_req
        try:
            code, out = self.run_in_process(mod, dry_run=False)
        finally:
            self.req = orig_req
        self.assertEqual((code, out["code"]), (2, "requests_invalid_json"))
        self.assertFalse(self.ledger.exists())

        # Closed port on 127.0.0.1: connection refused in step (3) releases the reservation.
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.bind(("127.0.0.1", 0))
        closed_port = sock.getsockname()[1]
        sock.close()
        with mock.patch.object(mod, "API_BASE", f"http://127.0.0.1:{closed_port}/v1"):
            code, out = self.run_in_process(mod, dry_run=False)
        self.assertEqual((code, out["code"]), (3, "api_network_error"))
        self.assertEqual(mod.reconcile_ledger(self.ledger_rows())[1], {})

        # Unresolvable name (patched resolver): step (3) failure releases the reservation.
        with mock.patch.object(socket, "getaddrinfo", side_effect=socket.gaierror(socket.EAI_NONAME, "no host")):
            with mock.patch.object(mod, "API_BASE", "http://no-such-host.invalid/v1"):
                code, out = self.run_in_process(mod, dry_run=False)
        self.assertEqual((code, out["code"]), (3, "api_network_error"))
        self.assertEqual(mod.reconcile_ledger(self.ledger_rows())[1], {})

        # Connect timeout, unreachable network, and failed TLS handshake in HTTPSConnection.connect(): all release.
        for label, err in (
            ("timeout", TimeoutError("connect timed out")),
            ("unreachable", OSError(errno.ENETUNREACH, "Network is unreachable")),
            ("handshake", ssl.SSLError("TLS handshake failed")),
        ):
            with mock.patch.object(http.client.HTTPSConnection, "connect", side_effect=err):
                with mock.patch.object(mod, "API_BASE", "https://api.example.invalid/v1"):
                    code, out = self.run_in_process(mod, dry_run=False)
            self.assertEqual((code, out["code"]), (3, "api_network_error"), label)
            self.assertEqual(mod.reconcile_ledger(self.ledger_rows())[1], {}, label)

        # KeyboardInterrupt before the POST begins: releases the reservation.
        post = mock.Mock(side_effect=AssertionError("posted"))
        with mock.patch.object(mod, "read_key_file", side_effect=KeyboardInterrupt), mock.patch.object(mod, "api_request", post):
            with mock.patch.dict(os.environ, self.env()), self.assertRaises(KeyboardInterrupt):
                mod.cmd_submit(self.args(False))
        post.assert_not_called()
        self.assertEqual(mod.reconcile_ledger(self.ledger_rows())[1], {})

        # KeyboardInterrupt during connect() (step 3): releases the reservation and re-raises.
        with mock.patch.object(http.client.HTTPSConnection, "connect", side_effect=KeyboardInterrupt):
            with mock.patch.object(mod, "API_BASE", "https://api.example.invalid/v1"):
                with mock.patch.dict(os.environ, self.env()), self.assertRaises(KeyboardInterrupt):
                    mod.cmd_submit(self.args(False))
        self.assertEqual(mod.reconcile_ledger(self.ledger_rows())[1], {})

        # Proxy with a bad port before connect(): releases the reservation.
        with mock.patch.dict(os.environ, {**self.env(), "HTTPS_PROXY": "http://proxy.example:80a0"}):
            with mock.patch.object(mod, "API_BASE", "https://api.example.invalid/v1"):
                code, out = self.run_in_process(mod, dry_run=False)
        self.assertEqual((code, out["code"]), (3, "api_network_error"))
        self.assertEqual(mod.reconcile_ledger(self.ledger_rows())[1], {})

        # KeyboardInterrupt while building the TLS context before connect(): releases and re-raises.
        with mock.patch.object(http.client, "_create_https_context", side_effect=KeyboardInterrupt):
            with mock.patch.object(mod, "API_BASE", "https://api.example.invalid/v1"):
                with mock.patch.dict(os.environ, self.env()), self.assertRaises(KeyboardInterrupt):
                    mod.cmd_submit(self.args(False))
        self.assertEqual(mod.reconcile_ledger(self.ledger_rows())[1], {})

        # Body without an id (after step 4 succeeded): keeps the reservation.
        class NoIdHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length", "0")))
                self.send_response(200); self.end_headers(); self.wfile.write(b"{}")

        noid_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), NoIdHandler)
        threading.Thread(target=noid_srv.serve_forever, daemon=True).start()
        try:
            with mock.patch.object(mod, "API_BASE", f"http://127.0.0.1:{noid_srv.server_port}/v1"):
                code, out = self.run_in_process(mod, dry_run=False)
        finally:
            noid_srv.shutdown()
            noid_srv.server_close()
        self.assertEqual((code, out["code"]), (3, "batch_submit_unknown"))
        self.assertEqual(len(mod.reconcile_ledger(self.ledger_rows())[1]), 1)

        # Timeout after the request was read: keeps the reservation with end-of-day/month hint.
        release_server = threading.Event()

        class SlowHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length", "0")))
                release_server.wait(timeout=2)

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), SlowHandler)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            with mock.patch.object(mod, "API_BASE", f"http://127.0.0.1:{srv.server_port}/v1"), mock.patch.object(mod, "POST_TIMEOUT_SECONDS", 0.1):
                code, out = self.run_in_process(mod, dry_run=False)
        finally:
            release_server.set()
            srv.shutdown()
            srv.server_close()
        self.assertEqual((code, out["code"]), (3, "batch_submit_unknown"))
        self.assertIn("2026-12-08", out["detail"])
        self.assertIn("2026-12", out["detail"])
        self.assertEqual(len(mod.reconcile_ledger(self.ledger_rows())[1]), 2)

    def test_submit_refuses_redirect_and_keeps_reservation(self) -> None:
        import http.server, threading
        mod = load_claude()
        hits: list[str] = []

        class Target(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_GET(self): hits.append(self.path); self.send_response(200); self.end_headers(); self.wfile.write(b"{}")
            do_POST = do_GET

        tgt = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Target)
        threading.Thread(target=tgt.serve_forever, daemon=True).start()

        class Redir(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length", "0")))
                self.send_response(302); self.send_header("Location", f"http://127.0.0.1:{tgt.server_port}/steal"); self.end_headers()

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Redir)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            with mock.patch.object(mod, "API_BASE", f"http://127.0.0.1:{srv.server_port}/v1"):
                code, out = self.run_in_process(mod, dry_run=False)
        finally:
            srv.shutdown(); srv.server_close(); tgt.shutdown(); tgt.server_close()
        self.assertEqual((code, out["code"], hits), (3, "batch_submit_unknown", []))
        self.assertIn("HTTP 302", out["detail"])
        self.assertEqual(len(mod.reconcile_ledger(self.ledger_rows())[1]), 1)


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
                        "gemini-helium",
                        "gemini-4-neon",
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
            "gemini-helium@global\tinput\t1.5",
            "gemini-helium@global\toutput\t7.5",
            "gemini-helium@global\tcache_read\t0.15",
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

    def write_watch_log(self, until_90_krw: int = 200000, at: str | None = None, closes_now: list[str] | None = None) -> Path:
        wl = self.base / "watch.log"
        row = {
            "at": at or self.NOW,
            "credit_krw": 403070,
            "until_90_krw": until_90_krw,
            "left_billed": 150000,
            "not_billed_yet": 0,
            "used_pct": 60.0,
            "card_krw": 0,
            "closes_now": closes_now or [],
            "vertex_batches": "allowed",
            "ledger_unread": 0,
            "ledger_unpriced": 0,
        }
        wl.write_text(json.dumps(row) + "\n", encoding="utf-8")
        return wl

    def vertex_env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        wl = self.base / "watch.log"
        if not wl.exists():
            self.write_watch_log()
        merged = {
            "PATH": f"{self.bin_dir}:{os.environ.get('PATH', '')}",
            "AP_POLICY_FILE": str(self.policy),
            "AP_VERTEX_PRICES": str(self.prices),
            "AP_VERTEX_BATCH_LEDGER": str(self.ledger),
            "AP_CLOUD_COST_WATCH_LOG": str(wl),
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

    def test_vertex_dry_run_helium_and_embedding(self) -> None:
        req = self.request_file()
        for model in ("gemini-helium", "gemini-embedding-001"):
            rc, out = self.dry_run("submit", "--model", model, "--requests", str(req), "--dry-run")
            self.assertEqual(rc, 0, out)
            self.assertTrue(out["dry_run"])
            self.assertEqual(out["payload"]["model"], f"publishers/google/models/{model}")
            self.assertEqual(out["requests"], 1)
            self.assertFalse(self.ledger.exists())

    # spec: specs/ap/batch-runners.md#R1
    def test_vertex_generative_models_default_to_global(self) -> None:
        req = self.request_file()
        for model in ("gemini-4-neon", "gemini-helium"):
            rc, out = self.dry_run("submit", "--model", model, "--requests", str(req), "--dry-run")
            self.assertEqual(rc, 0, out)
            self.assertEqual(out["location"], "global")
            self.assertEqual(out["payload"]["model"], f"publishers/google/models/{model}")
        rc, out = self.dry_run(
            "submit", "--model", "publishers/google/models/gemini-4-neon", "--requests", str(req), "--dry-run"
        )
        self.assertEqual((rc, out["location"]), (0, "global"))
        rc, out = self.dry_run(
            "submit", "--model", "publishers/google/models/gemini-helium", "--requests", str(req), "--dry-run"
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
        for model in ("gemini-4-neon", "gemini-helium", "gemini-embedding-001"):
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
        for model in ("gemini-helium", "gemini-4-neon", "gemini-embedding-001"):
            self.assertIn(model, flat)
        for retired in ("gemini-3-flash-preview", "gemini-4-carbon"):
            self.assertNotIn(retired, flat)

    # spec: specs/ap/batch-runners.md#R3
    # spec: specs/ap/batch-runners.md#R8
    def test_vertex_refuses_unsupported_model(self) -> None:
        req = self.request_file()
        for bad in ("gemini-1.0-old", "publishers/google/models/gemini-9-x"):
            rc, out = self.dry_run("submit", "--model", bad, "--requests", str(req), "--dry-run")
            self.assertEqual((rc, out["code"]), (2, "unsupported_model"), bad)

        # Retired generative models are refused on new submit even if still present in policy.
        self.write_policy(
            models=[
                "gemini-3-flash-preview",
                "gemini-4-carbon",
                "gemini-4-neon",
                "gemini-helium",
                "gemini-embedding-001",
            ]
        )
        for retired in (
            "gemini-3-flash-preview",
            "publishers/google/models/gemini-3-flash-preview",
            "gemini-4-carbon",
            "publishers/google/models/gemini-4-carbon",
        ):
            rc, out = self.dry_run("submit", "--model", retired, "--requests", str(req), "--dry-run")
            self.assertEqual((rc, out["code"]), (2, "unsupported_model"), retired)

        # Narrowing batch.vertex.models refuses models removed from it.
        self.write_policy(models=["gemini-helium"])
        rc, out = self.dry_run("submit", "--model", "gemini-4-neon", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "unsupported_model"))
        self.write_policy(models=["gemini-4-neon"])
        rc, out = self.dry_run("submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run")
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

    # spec: specs/ap/batch-runners.md#R15
    def test_vertex_academy_admits_pupil_data_and_never_a_secret(self) -> None:
        def submit(sub: str, *texts: str, flag: bool = True) -> tuple[int, dict]:
            lines = [{"request": {"contents": [{"role": "user", "parts": [{"text": t} for t in texts]}]}}]
            req = self.request_file(directory=self.base / sub, lines=lines)
            extra = ["--academy"] if flag else []
            return self.dry_run("submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run", *extra)

        phone = "010-" + "1234-5678"
        for sub in ("edu-x/batch", "education-notes", "edu-x/students", "academy-q/consultations", "edu-x/evals/lesson"):
            rc, out = submit(sub, phone, flag=False)
            self.assertEqual((rc, out["code"]), (2, "academy_path"), sub)
            rc, out = submit(sub, phone)
            self.assertEqual(rc, 0, out)
        for form, code, text in (
            ("model_key", "input_secret", "sk-ant-" + "a1" * 20),
            ("rrn", "input_personal_data", "010101-" + "3000000"),
        ):
            for texts in ((text,), (phone, text), (f"{phone} {text}",)):
                rc, out = submit("edu-x/refused", *texts)
                self.assertEqual((rc, out["code"], out["detail"]["form"]), (2, code, form), form)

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
                "gemini-helium": ("publishers/google/models/gemini-helium", "global"),
                "gemini-embedding-001": ("publishers/google/models/gemini-embedding-001", "us-central1"),
                "gemini-4-neon": ("publishers/google/models/gemini-4-neon", "global"),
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

        # Retired generative models in batch.vertex.models are omitted by describe.
        self.write_policy(
            models=[
                "gemini-3-flash-preview",
                "gemini-4-carbon",
                "gemini-4-neon",
                "gemini-helium",
                "gemini-embedding-001",
            ]
        )
        rc, out_retired = self.dry_run("describe", env={"PATH": str(empty)})
        self.assertEqual(rc, 0, out_retired)
        self.assertEqual(
            [m["name"] for m in out_retired["models"]],
            ["gemini-4-neon", "gemini-helium", "gemini-embedding-001"],
        )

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
                        "generationConfig": {"maxOutputTokens": 16000},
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

        def run_live(*extra: str) -> tuple[int, dict]:
            buf = io.StringIO()
            args = vx.build_parser().parse_args(
                ["submit", "--model", "gemini-helium", "--requests", str(req), *extra]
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
            [8192, 16000, 256],
        )
        rows = [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]
        self.assertEqual([r["event"] for r in rows], ["reserve", "submitted"])
        self.assertNotIn("content", rows[0])
        rc, out = run_live("--academy")  # the declaration stands in the reservation (R15)
        self.assertEqual(rc, 0, out)
        rows = [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]
        self.assertEqual((rows[-2]["event"], rows[-2]["content"]), ("reserve", "academy"))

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

    # spec: specs/ap/batch-runners.md#R6
    def test_vertex_collect_wait_refreshes_token_each_poll(self) -> None:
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

        job_name = "projects/p/locations/global/batchPredictionJobs/job-wait"
        self.ledger.parent.mkdir(parents=True, exist_ok=True)
        self.ledger.write_text(
            "\n".join(
                [
                    json.dumps(
                        {
                            "event": "reserve",
                            "at": "2026-12-13T10:30:00Z",
                            "rid": "r-wait",
                            "model": "gemini-3-flash-preview",
                            "location": "global",
                            "requests": 1,
                            "usd_micros": 10000,
                            "priced": True,
                        }
                    ),
                    json.dumps(
                        {
                            "event": "submitted",
                            "at": "2026-12-13T10:30:05Z",
                            "rid": "r-wait",
                            "job": job_name,
                            "model": "gemini-3-flash-preview",
                            "location": "global",
                            "requests": 1,
                            "usd_micros": 10000,
                            "priced": True,
                        }
                    ),
                ]
            )
            + "\n",
            encoding="utf-8",
        )

        pred_jsonl = (
            json.dumps(
                {
                    "response": {
                        "usageMetadata": {
                            "promptTokenCount": 100,
                            "cachedContentTokenCount": 0,
                            "candidatesTokenCount": 50,
                        }
                    }
                }
            )
            + "\n"
        ).encode()

        issued_tokens = iter(["tok-1", "tok-2"])
        poll_calls = 0
        http_calls: list[tuple[str, str]] = []

        def fake_http(method, url, token, project, **kwargs):
            nonlocal poll_calls
            if "batchPredictionJobs/job-wait" in url:
                poll_calls += 1
                http_calls.append(("poll", token))
                if poll_calls == 1:
                    self.assertEqual(token, "tok-1")
                    return 200, json.dumps({"name": job_name, "state": "JOB_STATE_RUNNING"}).encode()
                if token != "tok-2":
                    return 401, json.dumps(
                        {
                            "error": {
                                "code": 401,
                                "message": "Request had invalid authentication credentials.",
                                "status": "UNAUTHENTICATED",
                                "details": [{"reason": "ACCESS_TOKEN_TYPE_UNSUPPORTED"}],
                            }
                        }
                    ).encode()
                return 200, json.dumps(
                    {
                        "name": job_name,
                        "model": "publishers/google/models/gemini-3-flash-preview",
                        "state": "JOB_STATE_SUCCEEDED",
                        "outputInfo": {"gcsOutputDirectory": "gs://bkt/outputs/r-wait/pred"},
                    }
                ).encode()
            if "/storage/v1/b/bkt/o?prefix=" in url:
                http_calls.append(("gcs_list", token))
                if token != "tok-2":
                    return 401, b'{"error": {"reason": "ACCESS_TOKEN_TYPE_UNSUPPORTED"}}'
                return 200, json.dumps({"items": [{"name": "outputs/r-wait/pred/001.jsonl"}]}).encode()
            if "001.jsonl" in url:
                http_calls.append(("gcs_download", token))
                if token != "tok-2":
                    return 401, b'{"error": {"reason": "ACCESS_TOKEN_TYPE_UNSUPPORTED"}}'
                return 200, pred_jsonl
            raise AssertionError(f"unexpected {method} {url}")

        vx.adc_token = lambda: next(issued_tokens)
        vx.http_json = fake_http
        out_file = self.base / "wait-preds.jsonl"

        buf = io.StringIO()
        args = vx.build_parser().parse_args(["collect", "--job", job_name, "--out", str(out_file), "--wait"])
        with mock.patch.object(vx.time, "sleep") as sleep_mock:
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                args.func(args)

        self.assertEqual(int(ctx.exception.code), 0, buf.getvalue())
        out = json.loads(buf.getvalue())
        self.assertEqual(out["status"], "ok")
        self.assertEqual(out["files"], 1)
        self.assertFalse(out["already_settled"])
        self.assertEqual(out_file.read_bytes(), pred_jsonl)
        sleep_mock.assert_called_once_with(20)
        self.assertEqual(
            http_calls,
            [
                ("poll", "tok-1"),
                ("poll", "tok-2"),
                ("gcs_list", "tok-2"),
                ("gcs_download", "tok-2"),
            ],
        )
        rows = [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]
        settle_rows = [r for r in rows if r["event"] == "settle"]
        self.assertEqual(len(settle_rows), 1)
        self.assertEqual(settle_rows[0]["rid"], "r-wait")

    # spec: specs/ap/batch-runners.md#R6
    def test_vertex_collect_reports_finish_reasons_and_cut_except_embeddings(self) -> None:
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

        gen_job = "projects/p/locations/global/batchPredictionJobs/job-fr"
        gen_lines = [
            {"response": {"candidates": [{"finishReason": "STOP"}], "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 5}}},
            {"response": {"candidates": [{"finishReason": "MAX_TOKENS"}], "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 8}}},
            {"response": {"candidates": [{"finishReason": "MAX_TOKENS"}], "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 8}}},
            {"response": {"candidates": [{"content": {}}]}},
            {"response": {"candidates": []}},
            {"response": {"candidates": [{"finishReason": ""}]}},
            {"response": {}},
        ]
        gen_jsonl = ("\n".join(json.dumps(x) for x in gen_lines) + "\n").encode("utf-8")

        emb_job = "projects/p/locations/us-central1/batchPredictionJobs/job-emb"
        emb_jsonl = (json.dumps({"embeddings": {"statistics": {"token_count": 50}}}) + "\n").encode("utf-8")

        def make_http(job_name: str, model: str, body_bytes: bytes):
            def fake_http(method, url, token, project, **kwargs):
                if job_name.rsplit("/", 1)[-1] in url:
                    return 200, json.dumps(
                        {
                            "name": job_name,
                            "model": model,
                            "state": "JOB_STATE_SUCCEEDED",
                            "outputInfo": {"gcsOutputDirectory": "gs://bkt/outputs/r-fr/"},
                        }
                    ).encode()
                if "/storage/v1/b/bkt/o?prefix=" in url:
                    return 200, json.dumps({"items": [{"name": "outputs/r-fr/001.jsonl"}]}).encode()
                if "001.jsonl" in url:
                    return 200, body_bytes
                raise AssertionError(f"unexpected {method} {url}")

            return fake_http

        vx.adc_token = lambda: "fake-token"
        out_file = self.base / "fr-preds.jsonl"

        def run_collect(job_name: str) -> tuple[int, dict]:
            buf = io.StringIO()
            args = vx.build_parser().parse_args(["collect", "--job", job_name, "--out", str(out_file)])
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                args.func(args)
            return int(ctx.exception.code), json.loads(buf.getvalue())

        vx.http_json = make_http(gen_job, "publishers/google/models/gemini-4-neon", gen_jsonl)
        rc, out1 = run_collect(gen_job)
        self.assertEqual(rc, 0, out1)
        self.assertEqual(out1["status"], "ok")
        self.assertEqual(out1["finish_reasons"], {"MAX_TOKENS": 2, "STOP": 1, "none": 4})
        self.assertEqual(out1["cut"], 2)
        self.assertFalse(out1["already_settled"])

        # Repeated collect keeps finish_reasons and cut.
        rc, out2 = run_collect(gen_job)
        self.assertEqual(rc, 0, out2)
        self.assertTrue(out2["already_settled"])
        self.assertEqual(out2["finish_reasons"], {"MAX_TOKENS": 2, "STOP": 1, "none": 4})
        self.assertEqual(out2["cut"], 2)

        # Embedding job has neither member.
        vx.http_json = make_http(emb_job, "publishers/google/models/gemini-embedding-001", emb_jsonl)
        rc, emb_out = run_collect(emb_job)
        self.assertEqual(rc, 0, emb_out)
        self.assertEqual(emb_out["status"], "ok")
        self.assertNotIn("finish_reasons", emb_out)
        self.assertNotIn("cut", emb_out)

    # spec: specs/ap/batch-runners.md#R7
    def test_vertex_submit_refuses_max_output_tokens_over_cap(self) -> None:
        empty = self.base / "empty-bin"
        empty.mkdir(exist_ok=True)
        offline_env = dict(self.vertex_env(), PATH=str(empty))

        # 32769 is refused on dry-run and live submit before any token read, ont call, upload, or network call.
        over_camel = self.request_file(
            name="over-camel.jsonl",
            lines=[
                {
                    "request": {
                        "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                        "generationConfig": {"maxOutputTokens": 32769},
                    }
                }
            ],
        )
        for extra in (["--dry-run"], []):
            rc, out = run_cmd(
                [str(VERTEX_BIN), "submit", "--model", "gemini-4-neon", "--requests", str(over_camel), *extra],
                env=offline_env,
            )
            self.assertEqual(
                (rc, out.get("code"), out.get("detail")),
                (2, "max_output_tokens_over_cap", {"line": 1, "given": 32769, "cap": 32768}),
                (extra, out),
            )
            self.assertFalse(self.ledger.exists())

        # Snake-case max_output_tokens on line 3 (after a blank line on line 2) reports line 3.
        over_snake = self.base / "over-snake.jsonl"
        over_snake.write_text(
            json.dumps({"request": {"contents": [{"role": "user", "parts": [{"text": "ok"}]}]}})
            + "\n\n"
            + json.dumps(
                {
                    "request": {
                        "contents": [{"role": "user", "parts": [{"text": "too big"}]}],
                        "generationConfig": {"max_output_tokens": 40000},
                    }
                }
            )
            + "\n",
            encoding="utf-8",
        )
        vx = load_vertex()
        saved_env = {k: os.environ.get(k) for k in offline_env}
        os.environ.update(offline_env)
        self.addCleanup(
            lambda: [
                os.environ.__setitem__(k, v) if v is not None else os.environ.pop(k, None)
                for k, v in saved_env.items()
            ]
        )
        vx.adc_token = mock.Mock(side_effect=AssertionError("adc_token called"))
        vx.http_json = mock.Mock(side_effect=AssertionError("http_json called"))
        vx.read_credit_pool_row = mock.Mock(side_effect=AssertionError("ont called"))
        buf = io.StringIO()
        args = vx.build_parser().parse_args(
            ["submit", "--model", "gemini-4-neon", "--requests", str(over_snake)]
        )
        with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
            args.func(args)
        self.assertEqual(int(ctx.exception.code), 2)
        out = json.loads(buf.getvalue())
        self.assertEqual(out["code"], "max_output_tokens_over_cap")
        self.assertEqual(out["detail"], {"line": 3, "given": 40000, "cap": 32768})
        vx.adc_token.assert_not_called()
        vx.http_json.assert_not_called()
        vx.read_credit_pool_row.assert_not_called()
        self.assertFalse(self.ledger.exists())

        # Exactly 32768 is admitted; absent maxOutputTokens still defaults to 8192.
        # On gemini-4-neon@global (in=3, out=15): 4 * 8192 * 15 / 2 = 245760 vs 4 * 32768 * 15 / 2...
        # 1 request: 32768 * 15 / 2 = 245760 micros; 8192 * 15 / 2 = 61440 micros.
        at_cap = self.request_file(
            name="at-cap.jsonl",
            lines=[
                {
                    "request": {
                        "contents": [{"role": "user", "parts": [{"text": "x"}]}],
                        "generationConfig": {"maxOutputTokens": 32768},
                    }
                }
            ],
        )
        default_req = self.request_file(
            name="default-req.jsonl",
            lines=[{"request": {"contents": [{"role": "user", "parts": [{"text": "x"}]}]}}],
        )
        rc, cap_out = self.dry_run("submit", "--model", "gemini-4-neon", "--requests", str(at_cap), "--dry-run")
        self.assertEqual(rc, 0, cap_out)
        rc, def_out = self.dry_run("submit", "--model", "gemini-4-neon", "--requests", str(default_req), "--dry-run")
        self.assertEqual(rc, 0, def_out)
        self.assertGreater(cap_out["worst_case_usd_micros"], 245_760)
        self.assertLess(def_out["worst_case_usd_micros"], 62_000)
        self.assertGreater(def_out["worst_case_usd_micros"], 61_440)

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
            "gemini-helium",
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
        rc, out = self.dry_run("submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))

        # 2) Absent pool row.
        pools = self.default_pools()
        pools["gcp-free-trial"] = None
        self.write_fake_ont(pools)
        rc, out = self.dry_run("submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))

        # 3) Negative remaining_pct.
        pools = self.default_pools()
        pools["gcp-gdp-monthly"]["remaining_pct"] = -1
        self.write_fake_ont(pools)
        rc, out = self.dry_run("submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))

        # 4) Notes not from billing_export.
        pools = self.default_pools()
        pools["gcp-gdp-monthly"]["notes"] = "source: declared manually"
        self.write_fake_ont(pools)
        rc, out = self.dry_run("submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))

        # 5) Non-KRW remaining_units.
        pools = self.default_pools()
        pools["gcp-gdp-monthly"]["remaining_units"] = "USD-100 of 100"
        self.write_fake_ont(pools)
        rc, out = self.dry_run("submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run")
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))

    # spec: specs/ap/batch-runners.md#R7
    def test_vertex_refuses_project_bucket_override_and_unsupported_input(self) -> None:
        req = self.request_file()
        for argv, extra_env in (
            (["--project", "other-proj", "submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run"], {}),
            (["--bucket", "other-bkt", "submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run"], {}),
            (["submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run"], {"VERTEX_PROJECT": "other-proj"}),
            (["submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run"], {"VERTEX_BATCH_BUCKET": "other-bkt"}),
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
                "gemini-helium",
                "--requests",
                str(bad_req),
                "--dry-run",
            )
            self.assertEqual((rc, out["code"]), (2, "unsupported_input"))

    # spec: specs/ap/batch-runners.md#R10
    def test_vertex_prices_tsv_unpriced_model_and_repo_fallback(self) -> None:
        req = self.request_file()
        real_prices = ROOT / "evals" / "prices.tsv"

        # Embedding model at default us-central1 succeeds against real evals/prices.tsv.
        rc, out = self.dry_run(
            "submit",
            "--model",
            "gemini-embedding-001",
            "--requests",
            str(req),
            "--dry-run",
            env={"AP_VERTEX_PRICES": str(real_prices)},
        )
        self.assertEqual(rc, 0, out)
        self.assertEqual(out["location"], "us-central1")
        self.assertGreater(out["estimate_usd_micros"], 0)

        # Unpriced location for embedding model -> unpriced_model.
        rc, out = self.dry_run(
            "--location",
            "global",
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

        # Priced model (gemini-helium@global) succeeds against real evals/prices.tsv.
        rc, out = self.dry_run(
            "submit",
            "--model",
            "gemini-helium",
            "--requests",
            str(req),
            "--dry-run",
            env={"AP_VERTEX_PRICES": str(real_prices)},
        )
        self.assertEqual(rc, 0, out)
        self.assertGreater(out["estimate_usd_micros"], 0)

        # Unpriced location for gemini-helium -> unpriced_model.
        rc, out = self.dry_run(
            "--location",
            "us-central1",
            "submit",
            "--model",
            "gemini-helium",
            "--requests",
            str(req),
            "--dry-run",
            env={"AP_VERTEX_PRICES": str(real_prices)},
        )
        self.assertEqual((rc, out["code"]), (2, "unpriced_model"))

        # Missing explicit AP_VERTEX_PRICES -> prices_not_found.
        rc, out = self.dry_run(
            "submit",
            "--model",
            "gemini-helium",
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
        forms = clone_dir / "host" / "git" / "hooks" / "private_forms.py"
        forms.parent.mkdir(parents=True)
        shutil.copyfile(ROOT / "host" / "git" / "hooks" / "private_forms.py", forms)
        installed_bin = self.base / "installed" / "bin" / "ap-batch-vertex"
        installed_bin.parent.mkdir(parents=True)
        installed_bin.write_text(VERTEX_BIN.read_text(encoding="utf-8"), encoding="utf-8")
        installed_bin.chmod(0o755)
        for part in ("scripts/ap_batch_wall.py", "scripts/ap_programs.py", "host/programs.json"):  # what the installed runner reads there (R18)
            (clone_dir / part).parent.mkdir(exist_ok=True)
            (clone_dir / part).write_bytes((ROOT / part).read_bytes())
        self.write_policy(repositories={"park-kyungchan/lifecycle-platform": {"clone": str(clone_dir)}})
        rc, out = run_cmd(
            [str(installed_bin), "submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run"],
            env=self.vertex_env({"AP_VERTEX_PRICES": ""}),
        )
        self.assertEqual(rc, 0, out)

        # Without clone prices either, installed script refuses prices_not_found.
        clone_prices.unlink()
        rc, out = run_cmd(
            [str(installed_bin), "submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run"],
            env=self.vertex_env({"AP_VERTEX_PRICES": ""}),
        )
        self.assertEqual((rc, out["code"]), (2, "prices_not_found"))


    # spec: specs/ap/batch-runners.md#R13
    def test_budget_floor_vertex_refuses_under_the_sum_of_the_floors(self) -> None:
        req = self.request_file()
        gcloud_log = self.base / "gcloud-calls"
        gcloud = self.bin_dir / "gcloud"
        gcloud.write_text(f"#!/bin/sh\necho \"$*\" >> {gcloud_log}\nexit 1\n", encoding="utf-8")
        gcloud.chmod(0o755)

        def submit(*extra: str) -> tuple[int, dict]:
            return self.dry_run("submit", "--model", "gemini-helium", "--requests", str(req), *extra)

        def pools(gdp: object = None, trial: object = None, **kw: object) -> dict:
            out = self.default_pools(**kw)
            if gdp is not None:
                out["gcp-gdp-monthly"]["budget_floor_usd_micros"] = gdp
            if trial is not None:
                out["gcp-free-trial"]["budget_floor_usd_micros"] = trial
            return out

        # 150,000 + 300,000 KRW = 300 USD left: floors of 150 USD each leave nothing for any estimate.
        self.write_fake_ont(pools(gdp=150_000_000, trial=150_000_000))
        for extra in (["--dry-run"], []):
            rc, out = submit(*extra)
            self.assertEqual((rc, out.get("code")), (2, "budget_floor"), (extra, out))
            self.assertEqual(
                out["detail"],
                {"floors": [{"pool": "gcp-gdp-monthly", "floor_usd": 150.0}, {"pool": "gcp-free-trial", "floor_usd": 150.0}]},
            )
            self.assertNotIn("billing_export", json.dumps(out))
            self.assertNotIn("left", json.dumps(out))
            self.assertFalse(gcloud_log.exists(), "no token read before the floor")
            rows = self.ledger.read_text(encoding="utf-8").splitlines() if self.ledger.exists() else []
            self.assertEqual(rows, [])

        # One pool's floor alone names that pool.
        self.write_fake_ont(pools(gdp=299_999_999))
        rc, out = submit("--dry-run")
        self.assertEqual((rc, out["code"]), (2, "budget_floor"))
        self.assertEqual(out["detail"], {"floors": [{"pool": "gcp-gdp-monthly", "floor_usd": 299.999999}]})

        # Under the floors' sum: admitted; no floor at all: admitted as before.
        for p in (pools(gdp=100_000_000, trial=100_000_000), pools()):
            self.write_fake_ont(p)
            rc, out = submit("--dry-run")
            self.assertEqual(rc, 0, out)

        # An expired pool holds nothing to keep: its floor does not count.
        self.write_fake_ont(pools(gdp=50_000_000, trial=900_000_000, trial_expires=self.NOW))
        rc, out = submit("--dry-run")
        self.assertEqual(rc, 0, out)

        # A negative or non-integer floor fails closed, naming the pool, in a dry run and live.
        for bad in (-1, 1.5, "5000000", True):
            self.write_fake_ont(pools(trial=bad))
            for extra in (["--dry-run"], []):
                rc, out = submit(*extra)
                self.assertEqual((rc, out.get("code")), (2, "floor_invalid"), (bad, extra, out))
                self.assertEqual(out["detail"], {"pool": "gcp-free-trial"})
        self.assertFalse(gcloud_log.exists())

        # The refusals of R7 keep their order before it.
        self.write_fake_ont(pools(gdp=-1, updated_at="2026-12-12T11:59:59Z"))
        self.assertEqual(submit("--dry-run")[1]["code"], "balance_unknown")
        self.write_fake_ont(pools(gdp=-1, monthly_krw=0, trial_krw=0))
        self.assertEqual(submit("--dry-run")[1]["code"], "pool_exhausted")
        self.write_policy(day_cap_usd=0)
        self.write_fake_ont(pools(gdp=-1))
        self.assertEqual(submit("--dry-run")[1]["code"], "day_cap_exceeded")

    # spec: specs/ap/batch-runners.md#R13
    def test_budget_floor_vertex_describe_adds_floor_usd(self) -> None:
        rc, out = self.dry_run("describe")
        self.assertEqual((rc, out["floor_usd"]), (0, None))
        self.assertNotIn("floor_invalid", out)
        pools = self.default_pools()
        pools["gcp-gdp-monthly"]["budget_floor_usd_micros"] = 5_000_000
        pools["gcp-free-trial"]["budget_floor_usd_micros"] = 2_500_000
        self.write_fake_ont(pools)
        rc, out = self.dry_run("describe")
        self.assertEqual((rc, out["floor_usd"]), (0, 7.5))
        pools["gcp-free-trial"]["budget_floor_usd_micros"] = -2
        self.write_fake_ont(pools)
        rc, out = self.dry_run("describe")
        self.assertEqual((rc, out["floor_usd"], out["floor_invalid"]), (0, None, "gcp-free-trial"))

    # spec: specs/ap/batch-runners.md#R14
    # spec: specs/ap/batch-runners.md#R7
    def test_reserve_observed_p95(self) -> None:
        vx = load_vertex()
        # Prefix normalization: trailing digits/-/_/. and default rid suffixes collapse cleanly.
        self.assertEqual(vx.display_name_prefix("corpus-context-part-001"), "corpus-context-part")
        self.assertEqual(vx.display_name_prefix("corpus-context-part_2.3"), "corpus-context-part")
        self.assertEqual(
            vx.display_name_prefix("ap-batch-gemini-3-flash-preview-20261215T131430Z-683d78319749"),
            "ap-batch-gemini-3-flash-preview",
        )
        self.assertEqual(
            vx.display_name_prefix("ap-batch-gemini-4-neon-20261215T111202Z-0c83f507478f"),
            "ap-batch-gemini-4-neon",
        )

        # Build a 4-request file for gemini-helium@global (in=1.5, out=7.5, default maxOutputTokens=8192).
        req = self.request_file(
            name="ctx.jsonl",
            lines=[{"request": {"contents": [{"role": "user", "parts": [{"text": f"doc {i}"}]}]}} for i in range(4)],
        )

        # 0 matching settled jobs -> worst_case, byte-for-byte equal to worst_case_usd_micros.
        rc, base_out = self.dry_run(
            "submit",
            "--model",
            "gemini-helium",
            "--requests",
            str(req),
            "--display-name",
            "corpus-context-part-004",
            "--dry-run",
        )
        self.assertEqual(rc, 0, base_out)
        self.assertEqual(base_out["basis"], "worst_case")
        self.assertNotIn("samples", base_out)
        self.assertEqual(base_out["estimate_usd_micros"], base_out["worst_case_usd_micros"])
        worst_case = base_out["worst_case_usd_micros"]
        self.assertGreater(worst_case, 40_000)

        def write_ledger(rows: list[dict]) -> None:
            self.ledger.parent.mkdir(parents=True, exist_ok=True)
            self.ledger.write_text("\n".join(json.dumps(r) for r in rows) + "\n", encoding="utf-8")

        def settled_pair(
            rid: str,
            *,
            display_name: str | None = "corpus-context-part-001",
            model: str = "gemini-helium",
            requests: int = 10,
            settled_micros: int = 10_000,
            settled_at: str = "2026-12-12T12:00:00Z",
            reserved_at: str = "2026-12-12T10:00:00Z",
            priced: bool = True,
        ) -> list[dict]:
            res: dict = {
                "event": "reserve",
                "at": reserved_at,
                "rid": rid,
                "model": model,
                "location": "global",
                "requests": requests,
                "usd_micros": 100_000,
                "priced": True,
            }
            if display_name is not None:
                res["display_name"] = display_name
            settle: dict = {
                "event": "settle",
                "at": settled_at,
                "rid": rid,
                "job": f"projects/p/locations/global/batchPredictionJobs/{rid}",
                "model": model,
                "location": "global",
                "requests": requests,
                "tokens": {"input": 100, "output": 100, "cache_read": 0},
                "usd_micros": settled_micros if priced else None,
                "priced": priced,
            }
            return [res, settle]

        # Only 2 valid matches plus non-qualifying rows (no display_name, >7d old, other model, other prefix, unpriced, unreleased):
        # still falls back to worst_case byte-for-byte.
        rows = (
            settled_pair("r-ok-1", display_name="corpus-context-part-1", requests=10, settled_micros=9_000)
            + settled_pair("r-ok-2", display_name="corpus-context-part_2", requests=10, settled_micros=10_000)
            + settled_pair("r-no-dn", display_name=None, requests=10, settled_micros=5_000)
            + settled_pair("r-old", display_name="corpus-context-part-0", settled_at="2026-12-06T11:59:59Z")
            + settled_pair("r-other-model", display_name="corpus-context-part-9", model="gemini-4-neon")
            + settled_pair("r-other-prefix", display_name="other-job-1")
            + settled_pair("r-unpriced", display_name="corpus-context-part-8", priced=False)
            + [
                {
                    "event": "reserve",
                    "at": "2026-12-12T10:00:00Z",
                    "rid": "r-open-only",
                    "display_name": "corpus-context-part-7",
                    "model": "gemini-helium",
                    "location": "global",
                    "requests": 10,
                    "usd_micros": 5_000,
                    "priced": True,
                }
            ]
        )
        write_ledger(rows)
        rc, out2 = self.dry_run(
            "submit",
            "--model",
            "gemini-helium",
            "--requests",
            str(req),
            "--display-name",
            "corpus-context-part-004",
            "--dry-run",
        )
        self.assertEqual(rc, 0, out2)
        self.assertEqual(out2["basis"], "worst_case")
        self.assertNotIn("samples", out2)
        self.assertEqual(out2["estimate_usd_micros"], worst_case)
        self.assertEqual(out2["worst_case_usd_micros"], worst_case)

        # Adding a 3rd matching priced settle right on the 7-day boundary switches to observed:
        # per-req costs: 900, 1000, 1250 -> n=3 -> p95 rank=ceil(2.85)=3 -> 1250 micros/req
        # for 4 requests: ceil(1250 * 4 * 1.2) = 6000 micros.
        rows += settled_pair(
            "r-ok-3",
            display_name="corpus-context-part.3",
            requests=4,
            settled_micros=5_000,
            settled_at="2026-12-06T12:00:00Z",
        )
        write_ledger(rows)
        rc, out3 = self.dry_run(
            "submit",
            "--model",
            "gemini-helium",
            "--requests",
            str(req),
            "--display-name",
            "corpus-context-part-004",
            "--dry-run",
        )
        self.assertEqual(rc, 0, out3)
        self.assertEqual(out3["basis"], "observed")
        self.assertEqual(out3["samples"], 3)
        self.assertEqual(out3["estimate_usd_micros"], 6_000)
        self.assertEqual(out3["estimate_usd"], 0.006)
        self.assertEqual(out3["worst_case_usd_micros"], worst_case)

        # 20 samples: 19 at 1,000 micros/req and 1 outlier at 9,000 micros/req.
        # Nearest-rank p95: ceil(0.95 * 20) = 19th value (1,000 micros/req), dropping the single outlier.
        # For 4 requests: ceil(1000 * 4 * 1.2) = 4800 micros.
        twenty_rows: list[dict] = []
        for i in range(19):
            twenty_rows += settled_pair(
                f"r-20-{i}",
                display_name=f"corpus-context-part-{i}",
                requests=10,
                settled_micros=10_000,
            )
        twenty_rows += settled_pair(
            "r-20-outlier",
            display_name="corpus-context-part-99",
            requests=10,
            settled_micros=90_000,
        )
        write_ledger(twenty_rows)
        rc, out20 = self.dry_run(
            "submit",
            "--model",
            "gemini-helium",
            "--requests",
            str(req),
            "--display-name",
            "corpus-context-part-100",
            "--dry-run",
        )
        self.assertEqual(rc, 0, out20)
        self.assertEqual(out20["basis"], "observed")
        self.assertEqual(out20["samples"], 20)
        self.assertEqual(out20["estimate_usd_micros"], 4_800)
        self.assertEqual(out20["worst_case_usd_micros"], worst_case)

        # Default display name ap-batch-<model>-<rid> collapses to ap-batch-<model> across submits.
        default_rows: list[dict] = []
        for i, micros in enumerate((2_000, 3_000, 2_500)):
            rid = f"20261212T10000{i}Z-abcdef01234{i}"
            default_rows += settled_pair(
                rid,
                display_name=f"ap-batch-gemini-helium-{rid}",
                requests=2,
                settled_micros=micros,
            )
        write_ledger(default_rows)
        rc, out_def = self.dry_run("submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run")
        self.assertEqual(rc, 0, out_def)
        # per-req costs: 1000, 1250, 1500 -> p95 = 1500 -> ceil(1500 * 4 * 1.2) = 7200.
        self.assertEqual(out_def["basis"], "observed")
        self.assertEqual(out_def["samples"], 3)
        self.assertEqual(out_def["estimate_usd_micros"], 7_200)

        # Live submit under a tight day cap where worst_case (123,000 micros) exceeds day_cap ($0.02 = 20,000 micros),
        # but observed reservation (6,000 micros) admits multiple submits and writes display_name/basis/samples/worst_case_usd_micros.
        self.write_policy(day_cap_usd=0.02)
        write_ledger(
            settled_pair("r-cap-1", display_name="corpus-context-part-1", requests=4, settled_micros=5_000, settled_at="2026-12-12T12:00:00Z")
            + settled_pair("r-cap-2", display_name="corpus-context-part-2", requests=4, settled_micros=5_000, settled_at="2026-12-12T13:00:00Z")
            + settled_pair("r-cap-3", display_name="corpus-context-part-3", requests=4, settled_micros=5_000, settled_at="2026-12-12T14:00:00Z")
        )
        env = self.vertex_env()
        saved_env = {k: os.environ.get(k) for k in env}
        os.environ.update(env)
        self.addCleanup(
            lambda: [
                os.environ.__setitem__(k, v) if v is not None else os.environ.pop(k, None)
                for k, v in saved_env.items()
            ]
        )

        job_n = {"i": 0}

        def fake_http(method, url, token, project, body=None, **kwargs):
            if method == "POST" and "batchPredictionJobs" in url:
                job_n["i"] += 1
                return 200, json.dumps(
                    {
                        "name": f"projects/p/locations/global/batchPredictionJobs/obs-{job_n['i']}",
                        "state": "JOB_STATE_PENDING",
                    }
                ).encode()
            return 200, b"{}"

        vx.adc_token = lambda: "fake-token"
        vx.http_json = fake_http

        for part in (4, 5):
            buf = io.StringIO()
            args = vx.build_parser().parse_args(
                [
                    "submit",
                    "--model",
                    "gemini-helium",
                    "--requests",
                    str(req),
                    "--display-name",
                    f"corpus-context-part-{part}",
                ]
            )
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                args.func(args)
            self.assertEqual(ctx.exception.code, 0, buf.getvalue())
            out_live = json.loads(buf.getvalue())
            self.assertEqual(out_live["basis"], "observed")
            self.assertEqual(out_live["samples"], 3)
            self.assertEqual(out_live["estimate_usd_micros"], 6_000)
            self.assertEqual(out_live["worst_case_usd_micros"], worst_case)

        ledger_rows = [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]
        new_reserves = [r for r in ledger_rows if r["event"] == "reserve" and r["display_name"] in ("corpus-context-part-4", "corpus-context-part-5")]
        self.assertEqual(len(new_reserves), 2)
        for r in new_reserves:
            self.assertEqual(r["basis"], "observed")
            self.assertEqual(r["samples"], 3)
            self.assertEqual(r["usd_micros"], 6_000)
            self.assertEqual(r["worst_case_usd_micros"], worst_case)

        # A job with an unrecorded prefix still hits worst_case and is refused day_cap_exceeded.
        rc, out_ref = self.dry_run(
            "submit",
            "--model",
            "gemini-helium",
            "--requests",
            str(req),
            "--display-name",
            "fresh-prefix-1",
            "--dry-run",
        )
        self.assertEqual((rc, out_ref["code"]), (2, "day_cap_exceeded"))

    # spec: specs/ap/batch-runners.md#R14
    def test_settle_over_reservation_opens_finding(self) -> None:
        vx = load_vertex()
        ont_log = self.base / "ont-apply.jsonl"
        ont_mode = self.base / "ont-mode.json"
        ont_mode.write_text(json.dumps({"mode": "ok"}), encoding="utf-8")

        fake_ont = (
            f"#!{sys.executable}\n"
            "import json, os, sys\n"
            f"log_path = {str(ont_log)!r}\n"
            f"mode = json.load(open({str(ont_mode)!r}, encoding='utf-8'))\n"
            "body = json.loads(sys.stdin.read() or '{}')\n"
            "with open(log_path, 'a', encoding='utf-8') as lf:\n"
            "    lf.write(json.dumps({'argv': sys.argv[1:], 'body': body, 'ONT_ROLE': os.environ.get('ONT_ROLE'), 'ONT_AGENT': os.environ.get('ONT_AGENT')}) + '\\n')\n"
            "if mode['mode'] == 'refused':\n"
            "    print(json.dumps({'status': 'refused', 'code': 'not_granted'}))\n"
            "    sys.exit(2)\n"
            "print(json.dumps({'status': 'ok', 'result': {'outcome': 'applied', 'edits': []}}))\n"
        )
        ont_path = self.bin_dir / "ont"
        ont_path.write_text(fake_ont, encoding="utf-8")
        ont_path.chmod(0o755)

        env = self.vertex_env({"ONT_ROLE": "lead", "ONT_AGENT": "caller-agent"})
        saved_env = {k: os.environ.get(k) for k in env}
        os.environ.update(env)
        self.addCleanup(
            lambda: [
                os.environ.__setitem__(k, v) if v is not None else os.environ.pop(k, None)
                for k, v in saved_env.items()
            ]
        )

        # Prediction JSONL that settles at (1000*0.5 + 1000*3) / 2 = 1750 micros ($0.001750).
        pred_jsonl = (
            json.dumps(
                {
                    "response": {
                        "usageMetadata": {
                            "promptTokenCount": 1000,
                            "cachedContentTokenCount": 0,
                            "candidatesTokenCount": 1000,
                        }
                    }
                }
            )
            + "\n"
        ).encode()

        def setup_job(rid: str, job_id: str, reserved_micros: int) -> str:
            job_name = f"projects/p/locations/global/batchPredictionJobs/{job_id}"
            self.ledger.parent.mkdir(parents=True, exist_ok=True)
            with self.ledger.open("a", encoding="utf-8") as fh:
                fh.write(
                    json.dumps(
                        {
                            "event": "reserve",
                            "at": "2026-12-13T10:00:00Z",
                            "rid": rid,
                            "display_name": "corpus-context-part-1",
                            "model": "gemini-3-flash-preview",
                            "location": "global",
                            "requests": 1,
                            "usd_micros": reserved_micros,
                            "worst_case_usd_micros": 12_300,
                            "basis": "observed",
                            "samples": 3,
                            "priced": True,
                        }
                    )
                    + "\n"
                )
                fh.write(
                    json.dumps(
                        {
                            "event": "submitted",
                            "at": "2026-12-13T10:00:05Z",
                            "rid": rid,
                            "job": job_name,
                            "model": "gemini-3-flash-preview",
                            "location": "global",
                            "requests": 1,
                            "usd_micros": reserved_micros,
                            "priced": True,
                        }
                    )
                    + "\n"
                )
            return job_name

        def make_http(job_name: str, rid: str):
            def fake_http(method, url, token, project, **kwargs):
                if f"batchPredictionJobs/{job_name.rsplit('/', 1)[-1]}" in url:
                    return 200, json.dumps(
                        {
                            "name": job_name,
                            "model": "publishers/google/models/gemini-3-flash-preview",
                            "state": "JOB_STATE_SUCCEEDED",
                            "outputInfo": {"gcsOutputDirectory": f"gs://bkt/outputs/{rid}/pred"},
                        }
                    ).encode()
                if "/storage/v1/b/bkt/o?prefix=" in url:
                    return 200, json.dumps({"items": [{"name": f"outputs/{rid}/pred/001.jsonl"}]}).encode()
                if "001.jsonl" in url:
                    return 200, pred_jsonl
                raise AssertionError(f"unexpected {method} {url}")

            return fake_http

        vx.adc_token = lambda: "fake-token"
        out_file = self.base / "preds.jsonl"

        def run_collect(job_name: str) -> tuple[int, dict]:
            buf = io.StringIO()
            args = vx.build_parser().parse_args(["collect", "--job", job_name, "--out", str(out_file)])
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                args.func(args)
            return int(ctx.exception.code), json.loads(buf.getvalue())

        # 1) Settled (1750) > reserved (1000) -> opens one finding (kind incident, severity act).
        rid1 = "20261213T100000Z-aaaa11112222"
        job1 = setup_job(rid1, "job-over-1", reserved_micros=1_000)
        vx.http_json = make_http(job1, rid1)
        rc, ans1 = run_collect(job1)
        self.assertEqual(rc, 0, ans1)
        self.assertEqual(ans1["status"], "ok")
        self.assertEqual(ans1["usd_micros"], 1_750)
        self.assertEqual(ans1["finding"], {"status": "applied", "key": f"vertex-over-reserve-{rid1}"})

        calls = [json.loads(line) for line in ont_log.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(len(calls), 1)
        c = calls[0]
        self.assertEqual(c["argv"], ["action", "apply", "--client", "ap-batch-vertex"])
        self.assertIsNone(c["ONT_ROLE"])
        self.assertIsNone(c["ONT_AGENT"])
        body = c["body"]
        self.assertEqual(body["action_type"], "open_finding")
        self.assertEqual(body["role"], "watch")
        self.assertEqual(body["agent"], "ap-batch-vertex")
        params = body["parameters"]
        self.assertEqual(params["kind"], "incident")
        self.assertEqual(params["severity"], "act")
        self.assertEqual(params["detector"], "ap-batch-vertex")
        self.assertEqual(params["finding"]["native_key"], f"vertex-over-reserve-{rid1}")
        self.assertIn(rid1, params["summary"])
        self.assertIn("gemini-3-flash-preview", params["summary"])
        self.assertIn("0.001000", params["summary"])
        self.assertIn("0.001750", params["summary"])

        # Repeated collect on the same settled job does not open another finding.
        rc, ans1_again = run_collect(job1)
        self.assertEqual(rc, 0, ans1_again)
        self.assertTrue(ans1_again["already_settled"])
        self.assertNotIn("finding", ans1_again)
        self.assertEqual(len(ont_log.read_text(encoding="utf-8").splitlines()), 1)

        # 2) Settled (1750) <= reserved (1750) -> no finding opened.
        rid2 = "20261213T100100Z-bbbb11112222"
        job2 = setup_job(rid2, "job-within-2", reserved_micros=1_750)
        vx.http_json = make_http(job2, rid2)
        rc, ans2 = run_collect(job2)
        self.assertEqual(rc, 0, ans2)
        self.assertNotIn("finding", ans2)
        self.assertEqual(len(ont_log.read_text(encoding="utf-8").splitlines()), 1)

        # 3) Store refusal is reported in answer['finding'] and never fails collect.
        ont_mode.write_text(json.dumps({"mode": "refused"}), encoding="utf-8")
        rid3 = "20261213T100200Z-cccc11112222"
        job3 = setup_job(rid3, "job-over-refused", reserved_micros=1_000)
        vx.http_json = make_http(job3, rid3)
        rc, ans3 = run_collect(job3)
        self.assertEqual(rc, 0, ans3)
        self.assertEqual(ans3["status"], "ok")
        self.assertEqual(ans3["finding"], {"status": "failed", "key": f"vertex-over-reserve-{rid3}", "code": "not_granted"})
        # Ledger still received the settle row and output file was written.
        rows = [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]
        self.assertTrue(any(r["event"] == "settle" and r["rid"] == rid3 for r in rows))
        self.assertEqual(out_file.read_bytes(), pred_jsonl)

        # 4) Missing ont binary is also reported in answer['finding'] and never fails collect.
        empty = self.base / "empty-ont-bin"
        empty.mkdir()
        os.environ["PATH"] = str(empty)
        rid4 = "20261213T100300Z-dddd11112222"
        job4 = setup_job(rid4, "job-over-no-ont", reserved_micros=1_000)
        vx.http_json = make_http(job4, rid4)
        rc, ans4 = run_collect(job4)
        self.assertEqual(rc, 0, ans4)
        self.assertEqual(ans4["status"], "ok")
        self.assertEqual(
            ans4["finding"],
            {"status": "failed", "key": f"vertex-over-reserve-{rid4}", "code": "ont_unavailable"},
        )

    def test_http_json_and_submit_refuse_redirect(self) -> None:
        import http.server, threading
        vx = load_vertex()
        hits: list[str] = []

        class Target(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_GET(self): hits.append(self.path); self.send_response(200); self.end_headers(); self.wfile.write(b"{}")
            do_POST = do_GET

        tgt = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Target)
        threading.Thread(target=tgt.serve_forever, daemon=True).start()

        class Redir(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_GET(self):
                self.send_response(302); self.send_header("Location", f"http://127.0.0.1:{tgt.server_port}/steal"); self.end_headers()
            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length", "0")))
                self.do_GET()

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Redir)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            url = f"http://127.0.0.1:{srv.server_port}/v1"
            self.assertEqual(vx.http_json("GET", url, "tok", "proj")[0], 302)
            req = self.request_file(lines=[{"request": {"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}}])
            env = self.vertex_env()
            real_http = vx.http_json
            with mock.patch.dict(os.environ, env), mock.patch.object(vx, "adc_token", lambda: "fake-tok"), \
                 mock.patch.object(vx, "vertex_endpoint", lambda _loc: url), \
                 mock.patch.object(vx, "http_json", side_effect=lambda m, u, *a, **kw: real_http(m, u, *a, **kw) if "batchPredictionJobs" in u else (200, b"{}")):
                buf = io.StringIO()
                args = vx.build_parser().parse_args(["submit", "--model", "gemini-helium", "--requests", str(req)])
                with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                    args.func(args)
            self.assertEqual((int(ctx.exception.code), json.loads(buf.getvalue())["code"]), (3, "vertex_batch_submit_failed"))
            self.assertIn("HTTP 302", json.loads(buf.getvalue())["detail"])
            rows = [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]
            self.assertEqual([r["event"] for r in rows], ["reserve"])
            self.assertEqual(hits, [])
        finally:
            srv.shutdown(); srv.server_close(); tgt.shutdown(); tgt.server_close()

    def test_invalid_location_refused_before_request(self) -> None:
        vx, req, calls, bad = load_vertex(), self.request_file(), [], "evil.example#"
        bad_job = f"projects/p/locations/{bad}/batchPredictionJobs/1"
        cases = [
            (["status", "--job", bad_job], {}), (["collect", "--job", bad_job, "--out", f"{req}.o"], {}),
            (["--location", bad, "status", "--job", "batchPredictionJobs/1"], {}), (["status", "--job", "batchPredictionJobs/1"], {"VERTEX_BATCH_LOCATION": bad}),
            (["--location", bad, "submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run"], {}),
            (["submit", "--model", "gemini-helium", "--requests", str(req), "--dry-run"], {"VERTEX_BATCH_LOCATION": bad}),
        ]
        for argv, extra in cases:
            with mock.patch.dict(os.environ, {**self.vertex_env(), **extra}), mock.patch.object(vx, "adc_token", side_effect=AssertionError("token")), \
                 mock.patch.object(vx, "http_json", side_effect=lambda *a, **kw: calls.append(a[1])):
                buf, args = io.StringIO(), vx.build_parser().parse_args(argv)
                with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                    args.func(args)
            self.assertEqual((int(ctx.exception.code), json.loads(buf.getvalue())["code"]), (2, "invalid_location"), argv)
        self.assertEqual(calls, [])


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
                            "models": ["gemini-helium", "gemini-4-neon"],
                            "day_cap_usd": 10,
                        }
                    },
                }
            ),
            encoding="utf-8",
        )
        self.prices.write_text(
            "gemini-helium@global\tinput\t1.5\n"
            "gemini-helium@global\toutput\t7.5\n"
            "gemini-helium@global\tcache_read\t0.15\n",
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
            "claude-max-api-monthly": claude_grant_row(updated_at="2026-12-13T11:00:00Z"),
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
        wl = self.base / "watch.log"
        if not wl.exists():
            wl.write_text(
                json.dumps(
                    {
                        "at": self.NOW,
                        "credit_krw": 403070,
                        "until_90_krw": 200000,
                        "left_billed": 150000,
                        "not_billed_yet": 0,
                        "used_pct": 60.0,
                        "card_krw": 0,
                        "closes_now": [],
                        "vertex_batches": "allowed",
                        "ledger_unread": 0,
                        "ledger_unpriced": 0,
                    }
                )
                + "\n",
                encoding="utf-8",
            )
        return {
            "PATH": str(self.empty_bin) if offline else f"{self.bin_dir}:{os.environ.get('PATH', '')}",
            "AP_POLICY_FILE": str(self.policy),
            "AP_VERTEX_PRICES": str(self.prices),
            "AP_VERTEX_BATCH_LEDGER": str(self.vertex_ledger),
            "AP_CLOUD_COST_WATCH_LOG": str(wl),
            "AP_BATCH_NOW": self.NOW,
            "VERTEX_BATCH_LOCATION": "",
            "VERTEX_PROJECT": "",
            "VERTEX_BATCH_BUCKET": "",
        }

    def _claude_env(self) -> dict[str, str]:
        return {
            "PATH": str(self.bin_dir),
            "AP_POLICY_FILE": str(self.policy),
            "AP_CLAUDE_BATCH_LEDGER": str(self.claude_ledger),
            "AP_CLAUDE_KEY_FILE": str(self.key_file),
            "AP_BATCH_NOW": self.NOW,
            "AP_PUPIL_TERMS_DIR": LISTS.name,
        }

    @staticmethod
    def _planted_cases() -> list[tuple[str, str, str]]:
        # Every piece is shorter than specs/ap/watch.md#R50 minimums and joined at runtime.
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
            ("input_secret", "google_client_secret", "GOC" + "SPX-" + "h8" * 14),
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
                        [str(VERTEX_BIN), "submit", "--model", "gemini-helium", "--requests", str(vreq), *extra],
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
            [str(VERTEX_BIN), "submit", "--model", "gemini-helium", "--requests", str(vclean), "--dry-run"],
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
        gs = "GOC" + "SPX-" + "h_" * 14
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
                ("google_client_secret", gs),
                ("rrn", rrn),
                ("rrn", "920304-" + "6345678"),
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
                "the prefix GOC" + "SPX- alone, in prose",
                "GOC" + "SPX-" + "h" * 27,  # 27 < 28
                "goc" + "spx-" + "h8" * 14,  # case-sensitive
                "1900101-" + "1234567",  # leading digit
                "900101-" + "12345678",  # trailing digit
                "900101-" + "9234567",  # seventh digit outside 1-8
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
            [str(VERTEX_BIN), "submit", "--model", "gemini-helium", "--requests", str(bad_json), "--dry-run"],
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
                [str(VERTEX_BIN), "submit", "--model", "gemini-helium", "--requests", str(p), "--dry-run"],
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
                academy=False,
            )
            with contextlib.redirect_stdout(buf), self.assertRaises(SystemExit) as ctx:
                cl.cmd_submit(args)
        finally:
            Path.read_bytes = orig_read_bytes  # type: ignore[method-assign]

        self.assertEqual(ctx.exception.code, 0)
        out = json.loads(buf.getvalue())
        self.assertEqual(reads["count"], 1)
        self.assertEqual(out["requests_sha256"], expected_sha)

    def test_api_credit_readme_h3_matches_key_file_checks(self):
        readme = (ROOT / "host" / "deployments" / "api-credit" / "README.md").read_text(encoding="utf-8")
        self.assertNotIn("specs/ap/api.md", readme)
        h3 = next((line for line in readme.splitlines() if line.startswith("- **H3.**")), "")
        self.assertTrue(h3)
        for phrase in (
            "regular file",
            "not a link",
            "no group or other access",
            "1 to 256 printable ASCII characters without spaces",
            "at most one final newline",
            "read_key_file",
            "scripts/ap-batch-claude",
        ):
            self.assertIn(phrase, h3)


class TestProgramWall(unittest.TestCase):
    """R18 on both runners: the table of programs and the name lists, with invented homes and names."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).resolve()
        row = {"also": [], "repositories": [], "copy": "private"}
        table = [{**row, "name": n, "intent": n, "directory": str(self.base / "work" / n), "data": d,
                  "places": [{"at": str(self.base / "var" / n), "ends": "live"}]}
                 for n, d in (("studio", "pupils"), ("academy", "pupils"), ("learning", "owner"), ("host", "none"))]
        self.table = self.base / "programs.json"
        self.table.write_text(json.dumps(table), encoding="utf-8")
        self.policy = self.base / "policy.json"
        self.policy.write_text(json.dumps({
            "api": {"key_file": "/nonexistent", "jobs": {"evals": {"models": ["claude-haiku-5-5"]}}},
            "batch": {"vertex": {"models": ["gemini-helium"], "day_cap_usd": 5}},
        }), encoding="utf-8")
        self.env = {"PATH": "/nonexistent", "AP_POLICY_FILE": str(self.policy), "AP_PROGRAMS_FILE": str(self.table), "AP_PUPIL_TERMS_DIR": LISTS.name,
                    "AP_CLAUDE_BATCH_LEDGER": str(self.base / "c.jsonl"), "AP_VERTEX_BATCH_LEDGER": str(self.base / "v.jsonl"),
                    "AP_CLOUD_COST_WATCH_LOG": str(self.base / "none.log"), "AP_VERTEX_PRICES": str(ROOT / "evals" / "prices.tsv")}

    def submit(self, directory: str, text: str = "Hi", *extra: str, env: dict | None = None, raw: str | None = None) -> list[tuple[str, object]]:
        """(code, detail) of a dry run of each runner; the text of an answer never holds a listed term."""
        path = self.base / directory / "req.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        claude = {"custom_id": "c1", "params": {"model": "claude-haiku-5-5", "max_tokens": 10, "messages": [{"role": "user", "content": text}]}}
        vertex = {"request": {"contents": [{"role": "user", "parts": [{"text": text}]}]}}
        found = []
        for body, cmd in ((claude, [str(CLAUDE_BIN), "submit", "--job", "evals"]), (vertex, [str(VERTEX_BIN), "submit", "--model", "gemini-helium"])):
            path.write_text((json.dumps(body, ensure_ascii=False) if raw is None else raw) + "\n", encoding="utf-8")
            proc = subprocess.run([sys.executable, "-I", "-B", *cmd, "--requests", str(path), "--dry-run", *extra],
                                  capture_output=True, text=True, env={**self.env, **(env or {})}, check=False)
            for term in (MATH_NAME, LMS_NAME, STUDIO_NAME, STUDIO_NUMBER):
                self.assertNotIn(term, proc.stdout + proc.stderr)
                self.assertNotIn(json.dumps(term)[1:-1], proc.stdout + proc.stderr)
            out = json.loads(proc.stdout)
            self.assertEqual((proc.returncode, out["status"]), (2, "refused"), proc.stderr)
            found.append((out["code"], out.get("detail")))
        return found

    def passes(self, found: list[tuple[str, object]]) -> None:
        # Past R18 a run ends at the first thing that this bed does not have: the credit row, and the watch log.
        self.assertEqual([code for code, _ in found], ["grant_unknown", "balance_unknown"])

    # spec: specs/ap/batch-runners.md#R18
    def test_a_path_of_a_program_whose_data_stays_is_refused(self) -> None:
        for name in ("studio", "learning", "academy"):
            for directory in (f"work/{name}/real", f"var/{name}/x"):
                with self.subTest(directory=directory):
                    refused = [("program_path", {"program": name})] * 2
                    self.assertEqual(self.submit(directory), refused)
                    if name == "academy":
                        self.passes(self.submit(directory, "Hi", "--academy"))
                    else:
                        self.assertEqual(self.submit(directory, "Hi", "--academy"), refused)
        for directory in ("work/host/try", "scratch", "work/studios"):
            with self.subTest(directory=directory):
                self.passes(self.submit(directory))
        # Through a link into a home, from a link that lies in one, and by a relative way back.
        (self.base / "way").symlink_to(self.base / "var" / "studio")
        (self.base / "work" / "studio" / "out").symlink_to(self.base / "scratch")
        for directory in ("way/x", "work/studio/out", "scratch/../work/studio/real"):
            with self.subTest(directory=directory):
                self.assertEqual(self.submit(directory, "Hi", "--academy"), [("program_path", {"program": "studio"})] * 2)

    # spec: specs/ap/batch-runners.md#R18
    def test_the_output_path_of_the_claude_runner_is_held_too(self) -> None:
        out = str(self.base / "work" / "studio" / "out")
        for cmd in (["submit", "--job", "evals", "--requests", str(self.base / "x"), "--out", out], ["collect", "--batch-id", "b", "--out", out]):
            for extra in ([], ["--academy"]):
                rc, answer = run_cmd([str(CLAUDE_BIN), *cmd, *extra], env=self.env)
                self.assertEqual((rc, answer["code"], answer["detail"]), (2, "program_path", {"program": "studio"}))

    # spec: specs/ap/batch-runners.md#R18
    def test_a_listed_name_in_a_scratch_file_is_refused(self) -> None:
        refused = [("input_personal_data", {"line": 1, "form": "listed_name"})] * 2
        nested = json.dumps({"who": STUDIO_NAME})  # the name as six-character escapes inside a string
        for text in (STUDIO_NAME, f"이름: {STUDIO_NAME}이", unicodedata.normalize("NFD", STUDIO_NAME), nested, f"x {STUDIO_NUMBER[:3]}{STUDIO_NUMBER[3:]}"):
            for extra in ([], ["--academy"]):
                if text.startswith("x ") and not extra: continue  # without the flag the phone form of R11 refuses it before
                with self.subTest(extra=extra): self.assertEqual(self.submit("scratch", text, *extra), refused)
        for text in (MATH_NAME, f"학생{MATH_NAME}", LMS_NAME):
            self.assertEqual(self.submit("scratch", text), refused)
            self.passes(self.submit("scratch", text, "--academy"))
        self.assertEqual(self.submit("scratch", raw=json.dumps({STUDIO_NAME: 1})), refused)
        for text in (f"가{STUDIO_NAME}", f"가{LMS_NAME}", "다 지음"):  # inside a longer word, as in ap-pupil-terms, and no name at all
            self.passes(self.submit("scratch", text))

    # spec: specs/ap/batch-runners.md#R18
    def test_a_listed_name_in_the_display_name_is_refused(self) -> None:
        for name, extra, code in ((STUDIO_NAME, ["--academy"], "input_personal_data"), (MATH_NAME, [], "input_personal_data"),
                                  (MATH_NAME, ["--academy"], "requests_not_found"), ("a job", [], "requests_not_found")):
            rc, answer = run_cmd([str(VERTEX_BIN), "submit", "--model", "gemini-helium", "--requests", str(self.base / f"no-{MATH_NAME}"), "--dry-run",
                                  "--display-name", f"x {name}", *extra], env=self.env)
            with self.subTest(extra=extra, code=code):
                self.assertEqual((rc, answer["code"]), (2, code))
                self.assertNotIn(MATH_NAME, json.dumps(answer, ensure_ascii=False))  # nor the path of a file that is not there

    # spec: specs/ap/batch-runners.md#R18
    def test_what_cannot_be_read_refuses(self) -> None:
        lists = self.base / "lists"
        lists.mkdir()
        env = {"AP_PUPIL_TERMS_DIR": str(lists)}
        first = lists / "roster.json"
        good = json.dumps([{"student_name": MATH_NAME}])
        whole = {"roster.json": good, "roster-lms.json": good, "roster-studio.json": good}
        for rows in ({}, *({k: v for k, v in whole.items() if k != gone} for gone in whole), {**whole, "roster.json": "["}, {**whole, "roster.json": "[]"},
                     {**whole, "roster-studio.json": "{}"}, {**whole, "roster-other.json": "[1]"},
                     *({**whole, "roster-studio.json": json.dumps([{"student_name": STUDIO_NAME}, entry])} for entry in ({"student_name": None}, {"student_name": "가"}, {}))):
            for old in lists.iterdir(): old.unlink()
            for name, text in rows.items(): (lists / name).write_text(text, encoding="utf-8")
            with self.subTest(rows=sorted(rows)):
                self.assertEqual([c for c, _ in self.submit("scratch", "Hi", "--academy", env=env)], ["roster_unreadable"] * 2)
        for old in lists.iterdir(): old.unlink()
        for name, text in whole.items(): (lists / name).write_text(text, encoding="utf-8")
        (lists / "roster-third.json").write_text(json.dumps([{"student_name": STUDIO_NAME}]), encoding="utf-8")  # a list of nobody known stays closed
        self.assertEqual([c for c, _ in self.submit("scratch", STUDIO_NAME, "--academy", env=env)], ["input_personal_data"] * 2)
        first.write_text(json.dumps([{"student_name": STUDIO_NAME}]), encoding="utf-8")  # a name of both: the academy's own work passes, no other does
        self.passes(self.submit("scratch", STUDIO_NAME, "--academy", env=env))
        self.assertEqual([c for c, _ in self.submit("scratch", STUDIO_NAME, env=env)], ["input_personal_data"] * 2)
        self.table.write_text("[]", encoding="utf-8")
        self.assertEqual([c for c, _ in self.submit("scratch")], ["programs_invalid"] * 2)
        alone = self.base / "bin" / "runner"  # installed, and its policy names no clone
        alone.parent.mkdir()
        for source, cmd in ((CLAUDE_BIN, ["--job", "evals"]), (VERTEX_BIN, ["--model", "gemini-helium"])):
            alone.write_bytes(source.read_bytes())
            rc, answer = run_cmd([str(alone), "submit", *cmd, "--requests", str(self.base / "x"), "--dry-run"], env=self.env)
            self.assertEqual((rc, answer["code"]), (2, "forms_unreadable"))
        clone = self.base / "clone"  # it names one that holds the forms and no wall
        (clone / "host/git/hooks").mkdir(parents=True)
        shutil.copyfile(ROOT / "host/git/hooks/private_forms.py", clone / "host/git/hooks/private_forms.py")
        self.policy.write_text(json.dumps({"repositories": {"park-kyungchan/lifecycle-platform": {"clone": str(clone)}}}), encoding="utf-8")
        for source, cmd in ((CLAUDE_BIN, ["--job", "evals"]), (VERTEX_BIN, ["--model", "gemini-helium"])):
            alone.write_bytes(source.read_bytes())
            rc, answer = run_cmd([str(alone), "submit", *cmd, "--requests", str(self.base / "x"), "--dry-run"], env=self.env)
            self.assertEqual((rc, answer["code"]), (2, "wall_unreadable"))

    # spec: specs/ap/batch-runners.md#R11
    # spec: specs/ap/batch-runners.md#R18
    def test_the_installed_runner_lets_no_caller_choose_its_forms_or_lists(self) -> None:
        def policy(name: str) -> Path:
            path = self.base / f"{name}.json"
            path.write_text(json.dumps({"repositories": {"park-kyungchan/lifecycle-platform": {"clone": str(self.base / name)}}}), encoding="utf-8")
            return path
        host, chosen = policy("host-clone"), policy("chosen")
        for source in (CLAUDE_BIN, VERTEX_BIN):
            loader = machinery.SourceFileLoader("runner_as_installed", str(source))
            runner = util.module_from_spec(util.spec_from_loader(loader.name, loader))
            loader.exec_module(runner)
            env = {"AP_POLICY_FILE": str(chosen), "AP_PUPIL_TERMS_DIR": str(self.base), "AP_PROGRAMS_FILE": str(self.table)}
            with mock.patch.dict(os.environ, env), mock.patch.object(runner, "HOST_POLICY", host):
                self.assertEqual(runner.checks_clone(), self.base / "chosen")  # a copy elsewhere, as in these tests
                with mock.patch.object(runner, "INSTALLED", source.parent):
                    self.assertEqual(runner.checks_clone(), self.base / "host-clone")
                    runner.wall("check_paths", False)
                    self.assertFalse({"AP_PUPIL_TERMS_DIR", "AP_PROGRAMS_FILE"} & os.environ.keys())


class TestVertexTranscribeAndRule61(unittest.TestCase):
    """Offline tests for shared Rule 6.1 (F2/F4) and ap-batch-vertex transcribe (F1/F3/F4/F5)."""

    NOW = "2026-12-27T12:30:00Z"

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name)
        self.bin_dir = self.base / "bin"
        self.bin_dir.mkdir()
        self.policy = self.base / "policy.json"
        self.prices = self.base / "prices.tsv"
        self.ledger = self.base / "vertex-ledger.jsonl"
        self.watch_log = self.base / "watch.log"
        self.policy.write_text(
            json.dumps(
                {
                    "batch": {
                        "vertex": {
                            "models": ["gemini-helium", "gemini-4-neon", "gemini-embedding-001"],
                            "day_cap_usd": 25,
                        }
                    }
                }
            ),
            encoding="utf-8",
        )
        self.prices.write_text(
            "gemini-helium@global\tinput\t1.5\n"
            "gemini-helium@global\toutput\t7.5\n"
            "gemini-helium@global\tcache_read\t0.15\n",
            encoding="utf-8",
        )
        self.write_watch_log()
        self.write_fake_ont()

    def write_watch_log(self, until_90_krw: int = 68592, at: str | None = None, closes_now: list[str] | None = None) -> None:
        self.watch_log.write_text(
            json.dumps(
                {
                    "at": at or self.NOW,
                    "credit_krw": 403070,
                    "until_90_krw": until_90_krw,
                    "left_billed": 118142,
                    "not_billed_yet": 9244,
                    "used_pct": 73.0,
                    "card_krw": 0,
                    "closes_now": closes_now or [],
                    "vertex_batches": "allowed",
                    "ledger_unread": 0,
                    "ledger_unpriced": 0,
                }
            )
            + "\n",
            encoding="utf-8",
        )

    def write_fake_ont(self) -> None:
        pools = {
            "gcp-gdp-monthly": {
                "remaining_pct": 50,
                "remaining_units": "KRW-150000 of 300000",
                "notes": "source: billing_export gcp_billing_export_v1_T through 2026-12-27 10:00:00+00",
                "updated_at": "2026-12-27T11:00:00Z",
            },
            "gcp-free-trial": {
                "remaining_pct": 75,
                "remaining_units": "KRW-300000 of 400000",
                "notes": "source: billing_export gcp_billing_export_v1_T through 2026-12-27 10:00:00+00",
                "updated_at": "2026-12-27T11:00:00Z",
                "expires_at": "2027-03-09T00:00:00Z",
            },
        }
        pf = self.base / "pools.json"
        pf.write_text(json.dumps(pools), encoding="utf-8")
        ont = self.bin_dir / "ont"
        ont.write_text(
            f"#!{sys.executable}\n"
            "import json, sys\n"
            f"pools = json.load(open({str(pf)!r}, encoding='utf-8'))\n"
            "k = ((json.loads(sys.stdin.read() or '{}').get('id') or {}).get('native_key'))\n"
            "r = pools.get(k)\n"
            "f = {a: {'kind': 'value', 'value': b} for a, b in r.items()}\n"
            "print(json.dumps({'status': 'ok', 'result': {'objects': [{'head': 'r1', 'observations': [{'revision': 'r1', 'fields': f}]}]}}))\n",
            encoding="utf-8",
        )
        ont.chmod(0o755)

    def env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        e = {
            "PATH": f"{self.bin_dir}:{os.environ.get('PATH', '')}",
            "AP_POLICY_FILE": str(self.policy),
            "AP_VERTEX_PRICES": str(self.prices),
            "AP_VERTEX_BATCH_LEDGER": str(self.ledger),
            "AP_CLOUD_COST_WATCH_LOG": str(self.watch_log),
            "AP_BATCH_NOW": self.NOW,
        }
        if extra:
            e.update(extra)
        return e

    # spec: specs/ap/batch-runners.md#R17
    def test_transcribe_cli_guardrails_and_dry_run(self) -> None:
        out_md = self.base / "out.md"
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://example.com/v", "--duration", "200", "--out", str(out_md), "--dry-run"], env=self.env())
        self.assertEqual((rc, out["code"]), (2, "invalid_url"))
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=33eOel6132A", "--duration", "107", "--out", str(out_md), "--dry-run"], env=self.env())
        self.assertEqual((rc, out["code"]), (2, "video_too_short"))
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=33eOel6132A", "--duration", "107", "--out", str(out_md), "--allow-short", "--dry-run"], env=self.env())
        self.assertEqual(rc, 0, out)
        self.assertEqual(out["chunks"], [[0, 107]])
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ", "--duration", "4000", "--out", str(out_md), "--dry-run"], env=self.env())
        self.assertEqual((rc, out["code"]), (2, "video_too_long"))
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ", "--duration", "204", "--model", "gemini-3-flash-preview", "--out", str(out_md), "--dry-run"], env=self.env())
        self.assertEqual((rc, out["code"]), (2, "unsupported_model"))
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ", "--duration", "1200", "--out", str(out_md), "--dry-run"], env=self.env())
        self.assertEqual(rc, 0, out)
        self.assertEqual(out["chunks"], [[0, 600], [600, 1200]])
        for k in ("prompt_version", "fps", "resolution", "chunk_seconds", "covered_seconds"):
            self.assertIn(k, out)
        self.assertFalse(self.ledger.exists())

    # spec: specs/ap/batch-runners.md#R16
    def test_rule_61_watch_log_stale_closed_floor_and_per_rid_delta(self) -> None:
        out_md = self.base / "out.md"
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ", "--duration", "204", "--out", str(out_md), "--dry-run"], env=self.env({"AP_CLOUD_COST_WATCH_LOG": str(self.base / "nope.log")}))
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))
        self.assertIn("watch", str(out.get("detail", "")).lower())
        self.write_watch_log(at="2026-12-27T09:00:00Z")
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ", "--duration", "204", "--out", str(out_md), "--dry-run"], env=self.env())
        self.assertEqual((rc, out["code"]), (2, "balance_unknown"))
        self.write_watch_log(closes_now=["gcp-free-trial"])
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ", "--duration", "204", "--out", str(out_md), "--dry-run"], env=self.env())
        self.assertEqual((rc, out["code"]), (2, "gate_closed"))
        self.write_watch_log(until_90_krw=30100)
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ", "--duration", "204", "--out", str(out_md), "--dry-run"], env=self.env())
        self.assertEqual((rc, out["code"]), (2, "reserve_floor_exceeded"))
        # Per-rid delta: reserved 400_000 BEFORE watch.at, settled 100_000 AFTER watch.at (delta -450 KRW, NOT +150 KRW)
        self.write_watch_log(until_90_krw=30600, at="2026-12-27T12:00:00Z")
        rows = [
            {"event": "reserve", "at": "2026-12-27T11:50:00Z", "rid": "r-old", "model": "gemini-helium", "usd_micros": 400000, "priced": True},
            {"event": "settle", "at": "2026-12-27T12:10:00Z", "rid": "r-old", "model": "gemini-helium", "usd_micros": 100000, "priced": True},
            {"event": "reserve", "at": "2026-12-27T12:05:00Z", "rid": "r-rel", "model": "gemini-helium", "usd_micros": 5000000, "priced": True},
            {"event": "release", "at": "2026-12-27T12:06:00Z", "rid": "r-rel", "reason": "vertex_http_429"},
        ]
        self.ledger.write_text("\n".join(json.dumps(r) for r in rows) + "\n", encoding="utf-8")
        rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ", "--duration", "204", "--out", str(out_md), "--dry-run"], env=self.env())
        self.assertEqual(rc, 0, out)
        # Settle with usd_micros: null falls back to reserve amount
        mod = load_vertex()
        null_rows = [
            {"event": "reserve", "at": "2026-12-27T12:05:00Z", "rid": "r-null", "model": "gemini-helium", "usd_micros": 2000000, "priced": True},
            {"event": "settle", "at": "2026-12-27T12:10:00Z", "rid": "r-null", "model": "gemini-helium", "usd_micros": None, "priced": False},
        ]
        self.assertEqual(mod.ledger_committed_by_rid(null_rows)["r-null"], 2000000)

    # spec: specs/ap/batch-runners.md#R17
    def test_transcribe_offsets_100pct_pricing_split_unknown_settle_and_orphans(self) -> None:
        mod = load_vertex()
        self.ledger.write_text(
            json.dumps({
                "event": "reserve",
                "at": "2026-12-27T10:00:00Z",
                "rid": "orphan-1",
                "source": "ap-yt-transcribe",
                "model": "gemini-helium",
                "location": "global",
                "requests": 1,
                "usd_micros": 300000,
                "priced": True,
            }) + "\n",
            encoding="utf-8",
        )
        seen_payloads: list[dict] = []

        def fake_http(method, url, token, project, body=None, content_type="application/json", timeout=120):
            seen_payloads.append(body)
            vm = body["contents"][0]["parts"][0]["videoMetadata"]
            s = int(vm["startOffset"].rstrip("s"))
            e = int(vm["endOffset"].rstrip("s"))
            if (s, e) == (0, 300):
                return 200, json.dumps({
                    "candidates": [{"finishReason": "MAX_TOKENS", "content": {"parts": [{"text": f"[{s//60:02d}:{s%60:02d}] cut"}]}}],
                    "usageMetadata": {"promptTokenCount": 1000, "candidatesTokenCount": 500, "thoughtsTokenCount": 100},
                }).encode("utf-8")
            text = (
                f"[{s//60:02d}:{s%60:02d}] Spoken start.\n\n"
                f"[VISUAL @ {s//60:02d}:{s%60:02d}] Slide text.\n\n"
                f"[{e//60:02d}:{e%60:02d}] End of clip"
            )
            return 200, json.dumps({
                "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": text}]}}],
                "usageMetadata": {"promptTokenCount": 10000, "candidatesTokenCount": 2000, "thoughtsTokenCount": 3000},
            }).encode("utf-8")

        out_md = self.base / "merged.md"
        outdir = self.base / "chunks"
        old_env = dict(os.environ)
        os.environ.update(self.env())
        try:
            args = mod.build_parser().parse_args([
                "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ",
                "--duration", "300", "--chunk-sec", "300", "--concurrency", "1",
                "--out", str(out_md), "--outdir", str(outdir),
            ])
            buf = io.StringIO()
            with mock.patch.object(mod, "adc_token", return_value="fake-tok"), \
                 mock.patch.object(mod, "http_json", side_effect=fake_http), \
                 mock.patch.object(sys, "stdout", buf):
                with self.assertRaises(SystemExit) as cm:
                    mod.cmd_transcribe(args)
                self.assertEqual(cm.exception.code, 0, buf.getvalue())
            res = json.loads(buf.getvalue())
        finally:
            os.environ.clear()
            os.environ.update(old_env)

        self.assertEqual(len(seen_payloads), 3)
        for p in seen_payloads:
            vm = p["contents"][0]["parts"][0]["videoMetadata"]
            self.assertIn("startOffset", vm)
            self.assertIn("endOffset", vm)
            self.assertEqual(p["generationConfig"]["temperature"], 1.0)
        self.assertTrue((outdir / "0-150.md").is_file())
        self.assertTrue((outdir / "150-300.md").is_file())
        for k in ("prompt_version", "fps", "resolution", "chunk_seconds", "covered_seconds"):
            self.assertIn(k, res)
        self.assertEqual(res["covered_seconds"], "300")
        self.assertEqual(res["usd_micros"], 111000)
        lrows = [json.loads(l) for l in self.ledger.read_text(encoding="utf-8").splitlines() if l.strip()]
        orphan_settles = [r for r in lrows if r.get("event") == "settle" and r.get("rid") == "orphan-1"]
        self.assertEqual(len(orphan_settles), 1)
        self.assertEqual(orphan_settles[0]["outcome"], "unknown")
        self.assertEqual(orphan_settles[0]["usd_micros"], 300000)

        def boom_http(method, url, token, project, body=None, content_type="application/json", timeout=120):
            return 503, b"unavailable"

        out_md2 = self.base / "merged2.md"
        outdir2 = self.base / "chunks2"
        os.environ.update(self.env())
        try:
            args2 = mod.build_parser().parse_args([
                "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ",
                "--duration", "200", "--out", str(out_md2), "--outdir", str(outdir2),
            ])
            buf2 = io.StringIO()
            with mock.patch.object(mod, "adc_token", return_value="fake-tok"), \
                 mock.patch.object(mod, "http_json", side_effect=boom_http), \
                 mock.patch.object(sys, "stdout", buf2):
                with self.assertRaises(SystemExit) as cm2:
                    mod.cmd_transcribe(args2)
                self.assertNotEqual(cm2.exception.code, 0)
        finally:
            os.environ.clear()
            os.environ.update(old_env)
        lrows2 = [json.loads(l) for l in self.ledger.read_text(encoding="utf-8").splitlines() if l.strip()]
        unk = [r for r in lrows2 if r.get("event") == "settle" and r.get("outcome") == "unknown" and r.get("rid") != "orphan-1"]
        self.assertEqual(len(unk), 1)
        self.assertGreater(unk[0]["usd_micros"], 0)

    # spec: specs/ap/batch-runners.md#R17
    def test_transcribe_timestamp_range_check_and_429_release(self) -> None:
        mod = load_vertex()
        ok, err = mod.check_chunk_timestamps("[05:00] ok\n\n[VISUAL @ 05:30] slide\n\n[09:59] End of clip", 300, 600)
        self.assertTrue(ok, err)
        bad, err = mod.check_chunk_timestamps("[00:10] wrong offset\n\n[09:59] End of clip", 300, 600)
        self.assertFalse(bad)
        self.assertIn("out of range", err)

        def rate_limit_http(method, url, token, project, body=None, content_type="application/json", timeout=120):
            return 429, b"rate limited"

        old_env = dict(os.environ)
        os.environ.update(self.env())
        try:
            args = mod.build_parser().parse_args([
                "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ",
                "--duration", "200", "--out", str(self.base / "rl.md"), "--outdir", str(self.base / "rl_chunks"),
            ])
            buf = io.StringIO()
            with mock.patch.object(mod, "adc_token", return_value="fake-tok"), \
                 mock.patch.object(mod, "http_json", side_effect=rate_limit_http), \
                 mock.patch.object(sys, "stdout", buf):
                with self.assertRaises(SystemExit) as cm:
                    mod.cmd_transcribe(args)
                self.assertNotEqual(cm.exception.code, 0)
        finally:
            os.environ.clear()
            os.environ.update(old_env)
        lrows = [json.loads(l) for l in self.ledger.read_text(encoding="utf-8").splitlines() if l.strip()]
        rels = [r for r in lrows if r.get("event") == "release"]
        self.assertEqual(len(rels), 1)
        self.assertEqual(rels[0]["reason"], "vertex_http_429")

    # spec: specs/ap/batch-runners.md#R16
    def test_default_watch_log_path_matches_ap_cloud_cost(self) -> None:
        mod = load_vertex()
        self.assertEqual(mod.DEFAULT_WATCH_LOG_PATH, "/var/lib/agent-platform/cloud-cost/watch.log")
        self.assertIn("ap-cloud-cost.timer", mod.WATCH_RESTART_HINT)
        self.assertIn("scripts/cloud-cost/watch.py", mod.WATCH_RESTART_HINT)
        self.assertNotIn("ws-opus56-brain", mod.DEFAULT_WATCH_LOG_PATH)
        self.assertNotIn("cloud-cost-gate.timer", mod.WATCH_RESTART_HINT)

    # spec: specs/ap/batch-runners.md#R17
    def test_transcribe_missing_usage_metadata_settles_unknown_no_split(self) -> None:
        mod = load_vertex()
        bad_bodies = (
            "{}",
            json.dumps({"usageMetadata": {}}),
            json.dumps({"usageMetadata": "bad"}),
            json.dumps({"usageMetadata": {"promptTokenCount": True}}),
            json.dumps({"usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": "x"}}),
        )
        for idx, raw_body in enumerate(bad_bodies):
            with self.subTest(case=idx):
                self.ledger.unlink(missing_ok=True)
                calls: list[int] = []

                def bad_http(method, url, token, project, body=None, content_type="application/json", timeout=120, _b=raw_body):
                    calls.append(1)
                    return 200, _b.encode("utf-8")

                old_env = dict(os.environ)
                os.environ.update(self.env())
                try:
                    args = mod.build_parser().parse_args([
                        "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ",
                        "--duration", "300", "--chunk-sec", "300", "--concurrency", "1",
                        "--out", str(self.base / f"u{idx}.md"), "--outdir", str(self.base / f"u{idx}_chunks"),
                    ])
                    buf = io.StringIO()
                    with mock.patch.object(mod, "adc_token", return_value="fake-tok"), \
                         mock.patch.object(mod, "http_json", side_effect=bad_http), \
                         mock.patch.object(sys, "stdout", buf):
                        with self.assertRaises(SystemExit) as cm:
                            mod.cmd_transcribe(args)
                        self.assertEqual(cm.exception.code, 3, buf.getvalue())
                finally:
                    os.environ.clear()
                    os.environ.update(old_env)
                self.assertEqual(len(calls), 1, "must not split/retry on missing usageMetadata")
                rows = [json.loads(l) for l in self.ledger.read_text(encoding="utf-8").splitlines() if l.strip()]
                reserves = [r for r in rows if r.get("event") == "reserve"]
                settles = [r for r in rows if r.get("event") == "settle"]
                self.assertEqual((len(reserves), len(settles)), (1, 1))
                self.assertEqual(settles[0].get("outcome"), "unknown")
                self.assertEqual(settles[0]["usd_micros"], reserves[0]["usd_micros"])
                self.assertGreater(settles[0]["usd_micros"], 0)

    # spec: specs/ap/batch-runners.md#R16
    def test_rule_61_fail_closed_edge_snapshots_floor_override_and_submit(self) -> None:
        base_snap = {
            "at": self.NOW,
            "credit_krw": 403070,
            "until_90_krw": 200000,
            "left_billed": 150000,
            "not_billed_yet": 0,
            "used_pct": 60.0,
            "card_krw": 0,
            "closes_now": [],
            "vertex_batches": "allowed",
            "ledger_unread": 0,
            "ledger_unpriced": 0,
        }
        bad_snaps = [
            ("future_at", {**base_snap, "at": "2027-01-01T00:00:00Z"}),
            ("missing_closes_now", {k: v for k, v in base_snap.items() if k != "closes_now"}),
            ("null_closes_now", {**base_snap, "closes_now": None}),
            ("string_closes_now", {**base_snap, "closes_now": "gcp-free-trial"}),
            ("projected_true", {**base_snap, "projected": True}),
            ("ledger_unread_pos", {**base_snap, "ledger_unread": 1}),
            ("missing_ledger_unread", {k: v for k, v in base_snap.items() if k != "ledger_unread"}),
            ("ledger_unpriced_pos", {**base_snap, "ledger_unpriced": 1}),
            ("missing_ledger_unpriced", {k: v for k, v in base_snap.items() if k != "ledger_unpriced"}),
        ]
        req_file = self.base / "reqs.jsonl"
        req_file.write_text(json.dumps({"request": {"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}}) + "\n", encoding="utf-8")
        out_md = self.base / "fc.md"
        for label, snap in bad_snaps:
            with self.subTest(snap=label):
                self.watch_log.write_text(json.dumps(snap) + "\n", encoding="utf-8")
                rc, out = run_cmd([str(VERTEX_BIN), "transcribe", "--url", "https://www.youtube.com/watch?v=VLlPJOjxvGQ", "--duration", "200", "--out", str(out_md), "--dry-run"], env=self.env())
                self.assertEqual((rc, out["code"]), (2, "balance_unknown"), (label, out))
                rc_s, out_s = run_cmd([str(VERTEX_BIN), "submit", "--model", "gemini-helium", "--requests", str(req_file), "--dry-run"], env=self.env())
                self.assertEqual((rc_s, out_s["code"]), (2, "balance_unknown"), (label, out_s))

        # submit R16 refusals: gate_closed and reserve_floor_exceeded
        self.watch_log.write_text(json.dumps({**base_snap, "closes_now": ["90"]}) + "\n", encoding="utf-8")
        rc_s, out_s = run_cmd([str(VERTEX_BIN), "submit", "--model", "gemini-helium", "--requests", str(req_file), "--dry-run"], env=self.env())
        self.assertEqual((rc_s, out_s["code"]), (2, "gate_closed"), out_s)
        self.watch_log.write_text(json.dumps({**base_snap, "until_90_krw": 30020}) + "\n", encoding="utf-8")
        rc_s, out_s = run_cmd([str(VERTEX_BIN), "submit", "--model", "gemini-helium", "--requests", str(req_file), "--dry-run"], env=self.env())
        self.assertEqual((rc_s, out_s["code"]), (2, "reserve_floor_exceeded"), out_s)

        # AP_CLOUD_COST_RESERVE_FLOOR_KRW cannot lower/disable the 30,000 KRW floor, and invalid values fail closed.
        self.watch_log.write_text(json.dumps(base_snap) + "\n", encoding="utf-8")
        for bad_floor in ("0", "10000", "-5", "abc"):
            with self.subTest(floor=bad_floor):
                rc_f, out_f = run_cmd(
                    [str(VERTEX_BIN), "submit", "--model", "gemini-helium", "--requests", str(req_file), "--dry-run"],
                    env=self.env({"AP_CLOUD_COST_RESERVE_FLOOR_KRW": bad_floor}),
                )
                self.assertEqual((rc_f, out_f["code"]), (2, "floor_invalid"), (bad_floor, out_f))
        # Raising the floor above 30,000 KRW is honored.
        self.watch_log.write_text(json.dumps({**base_snap, "until_90_krw": 45000}) + "\n", encoding="utf-8")
        rc_hi, out_hi = run_cmd(
            [str(VERTEX_BIN), "submit", "--model", "gemini-helium", "--requests", str(req_file), "--dry-run"],
            env=self.env({"AP_CLOUD_COST_RESERVE_FLOOR_KRW": "50000"}),
        )
        self.assertEqual((rc_hi, out_hi["code"]), (2, "reserve_floor_exceeded"), out_hi)

    # spec: specs/ap/batch-runners.md#R17
    def test_transcribe_chunk_cache_checks_full_key(self) -> None:
        mod = load_vertex()
        calls: list[str] = []

        def fake_http(method, url, token, project, body=None, content_type="application/json", timeout=120):
            uri = body["contents"][0]["parts"][0]["fileData"]["fileUri"]
            res = body["generationConfig"]["mediaResolution"]
            tag = f"{uri}:{res}"
            calls.append(tag)
            text = f"[00:00] {tag}\n\n[03:20] End of clip"
            return 200, json.dumps({
                "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": text}]}}],
                "usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 50, "thoughtsTokenCount": 10},
            }).encode("utf-8")

        def run_one(vid: str, resolution: str, out_name: str, outdir: Path) -> str:
            old_env = dict(os.environ)
            os.environ.update(self.env())
            out_path = self.base / out_name
            try:
                args = mod.build_parser().parse_args([
                    "transcribe", "--url", f"https://www.youtube.com/watch?v={vid}",
                    "--duration", "200", "--resolution", resolution,
                    "--out", str(out_path), "--outdir", str(outdir),
                ])
                buf = io.StringIO()
                with mock.patch.object(mod, "adc_token", return_value="fake-tok"), \
                     mock.patch.object(mod, "http_json", side_effect=fake_http), \
                     mock.patch.object(sys, "stdout", buf):
                    with self.assertRaises(SystemExit) as cm:
                        mod.cmd_transcribe(args)
                    self.assertEqual(cm.exception.code, 0, buf.getvalue())
            finally:
                os.environ.clear()
                os.environ.update(old_env)
            return out_path.read_text(encoding="utf-8")

        shared = self.base / "shared_chunks"
        t_a = run_one("AAAAAAAAAAA", "medium", "a.md", shared)
        self.assertIn("AAAAAAAAAAA:MEDIA_RESOLUTION_MEDIUM", t_a)
        self.assertEqual(len(calls), 1)
        # Same inputs hit cache (0 new calls).
        t_a2 = run_one("AAAAAAAAAAA", "medium", "a2.md", shared)
        self.assertEqual(t_a2, t_a)
        self.assertEqual(len(calls), 1)
        # Different video sharing --outdir must NOT reuse video A's cache.
        t_b = run_one("BBBBBBBBBBB", "medium", "b.md", shared)
        self.assertIn("BBBBBBBBBBB:MEDIA_RESOLUTION_MEDIUM", t_b)
        self.assertEqual(len(calls), 2)
        # Different resolution for same video must NOT reuse medium cache.
        t_b_hi = run_one("BBBBBBBBBBB", "high", "b_hi.md", shared)
        self.assertIn("BBBBBBBBBBB:MEDIA_RESOLUTION_HIGH", t_b_hi)
        self.assertEqual(len(calls), 3)
        # Legacy chunk without .meta.json must NOT be trusted.
        legacy = self.base / "legacy_chunks"
        legacy.mkdir()
        (legacy / "0-200.md").write_text("[00:00] stale legacy\n\n[03:20] End of clip\n", encoding="utf-8")
        t_leg = run_one("CCCCCCCCCCC", "medium", "leg.md", legacy)
        self.assertIn("CCCCCCCCCCC:MEDIA_RESOLUTION_MEDIUM", t_leg)
        self.assertEqual(len(calls), 4)

    # spec: specs/ap/batch-runners.md#R17
    def test_transcribe_estimate_has_audio_floor_and_resolution_scaling(self) -> None:
        from decimal import Decimal
        mod = load_vertex()
        price_row = {"input": Decimal("1.5"), "output": Decimal("7.5")}
        est_in_tiny, est_micros_tiny = mod.estimate_transcribe_micros(600, 0.001, 1, price_row, "medium")
        self.assertGreaterEqual(est_in_tiny, 600 * 64 + 1000)
        self.assertGreater(est_micros_tiny, 50000)
        low_in, _ = mod.estimate_transcribe_micros(600, 0.2, 1, price_row, "low")
        med_in, _ = mod.estimate_transcribe_micros(600, 0.2, 1, price_row, "medium")
        hi_in, _ = mod.estimate_transcribe_micros(600, 0.2, 1, price_row, "high")
        self.assertGreaterEqual(hi_in, med_in)
        self.assertGreaterEqual(med_in, low_in)
        self.assertGreater(hi_in, low_in)


if __name__ == "__main__":
    unittest.main()
