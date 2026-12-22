#!/usr/bin/env python3
"""Unit tests for ci/check-prices.py."""

from __future__ import annotations

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location("check_prices", ROOT / "ci" / "check-prices.py")
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class CheckPricesTest(unittest.TestCase):
    def _write(self, tmp: Path, policy: dict, prices: str) -> tuple[Path, Path]:
        p = tmp / "policy.json"
        t = tmp / "prices.tsv"
        p.write_text(json.dumps(policy), encoding="utf-8")
        t.write_text(prices, encoding="utf-8")
        return p, t

    def test_repo_policy_and_prices_pass(self) -> None:
        self.assertEqual(MOD.check_prices(), [])

    def test_missing_allowed_model_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p, t = self._write(
                Path(td),
                {"models": {"allowed": ["model-a", "model-missing"], "never": ["*-xhigh"]}},
                "model-a\tinput\t1\nmodel-a\toutput\t2\n",
            )
            errs = MOD.check_prices(p, t, known_unpriced={})
            self.assertTrue(any("model-missing" in e for e in errs), errs)

    def test_zero_price_allowed_model_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p, t = self._write(
                Path(td),
                {"models": {"allowed": ["model-zero"], "never": []}},
                "model-zero\tinput\t0\nmodel-zero\toutput\t0\n",
            )
            errs = MOD.check_prices(p, t, known_unpriced={})
            self.assertTrue(any("zero input price" in e for e in errs), errs)
            self.assertTrue(any("zero output price" in e for e in errs), errs)

    def test_cross_variant_mismatch_fails_unless_annotated(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            policy = {"models": {"allowed": ["gemini-x-high"], "never": ["*-xhigh"]}}
            bad_prices = (
                "gemini-x-high\tinput\t0.25\n"
                "gemini-x-high\toutput\t1.5\n"
                "gemini-x-high\tcache_read\t0.025\n"
                "gemini-x@global\tinput\t4\n"
                "gemini-x@global\toutput\t20\n"
                "gemini-x@global\tcache_read\t0.2\n"
            )
            p, t = self._write(Path(td), policy, bad_prices)
            errs = MOD.check_prices(p, t, known_unpriced={})
            self.assertTrue(any("cross-variant price mismatch" in e for e in errs), errs)

            ok_prices = "# price-mismatch-ok: gemini-x@global\n" + bad_prices
            p2, t2 = self._write(Path(td), policy, ok_prices)
            self.assertEqual(MOD.check_prices(p2, t2, known_unpriced={}), [])

    def test_audit_only_xhigh_in_prices_ok_but_banned_in_policy(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            ok_policy = {"models": {"allowed": ["gemini-y-high"], "never": ["*-xhigh"]}}
            prices = (
                "gemini-y-high\tinput\t1\n"
                "gemini-y-high\toutput\t5\n"
                "# audit-only: banned in policy.json\n"
                "gemini-y-xhigh\tinput\t1\n"
                "gemini-y-xhigh\toutput\t5\n"
            )
            p, t = self._write(Path(td), ok_policy, prices)
            self.assertEqual(MOD.check_prices(p, t, known_unpriced={}), [])

            bad_policy = {"models": {"allowed": ["gemini-y-high", "gemini-y-xhigh"], "never": ["*-xhigh"]}}
            p2, t2 = self._write(Path(td), bad_policy, prices)
            errs = MOD.check_prices(p2, t2, known_unpriced={})
            self.assertTrue(any("banned model" in e for e in errs), errs)

    def test_batch_vertex_api_jobs_and_zero_vs_nonzero_cache_read(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            policy = {
                "models": {"allowed": ["gemini-z-high"], "never": ["*-xhigh"]},
                "batch": {"vertex": {"models": ["gemini-z", "gemini-missing-v"]}},
                "api": {"jobs": {"evals": {"models": ["claude-missing-api"]}}},
            }
            prices = (
                "gemini-z-high\tinput\t1\n"
                "gemini-z-high\toutput\t5\n"
                "gemini-z-high\tcache_read\t0.1\n"
                "gemini-z@global\tinput\t1\n"
                "gemini-z@global\toutput\t5\n"
                "gemini-z@global\tcache_read\t0\n"
            )
            p, t = self._write(Path(td), policy, prices)
            errs = MOD.check_prices(p, t, known_unpriced={})
            self.assertTrue(any("batch.vertex model: gemini-missing-v" in e for e in errs), errs)
            self.assertTrue(any("api.jobs.evals model: claude-missing-api" in e for e in errs), errs)
            self.assertTrue(any("zero vs non-zero" in e for e in errs), errs)

    def test_generative_zero_output_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p, t = self._write(
                Path(td),
                {"models": {"allowed": ["gemini-gen-model"], "never": []}},
                "gemini-gen-model\tinput\t1\ngemini-gen-model\toutput\t0\n",
            )
            errs = MOD.check_prices(p, t, known_unpriced={})
            self.assertTrue(any("zero output price" in e for e in errs), errs)

    def test_missing_model_in_other_policy_sections_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            policy = {
                "models": {"allowed": ["model-a"], "never": []},
                "reviews": {"model": "missing-review", "models": ["model-a", "missing-reviewer"]},
                "writer": {"small": {"model": "missing-writer"}},
                "quota_routing": {"tiers": {"large": [{"model": "missing-tier"}]}},
            }
            p, t = self._write(Path(td), policy, "model-a\tinput\t1\nmodel-a\toutput\t2\n")
            errs = MOD.check_prices(p, t, known_unpriced={})
            for name in ("missing-review", "missing-reviewer", "missing-writer", "missing-tier"):
                self.assertTrue(any(name in e for e in errs), errs)


if __name__ == "__main__":
    unittest.main()
