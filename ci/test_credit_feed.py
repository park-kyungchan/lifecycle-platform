#!/usr/bin/env python3
"""Offline tests of scripts/ap-credit-feed (the credit feed from the Cloud Billing BigQuery export) and of its
unit files deploy/ap-credit-feed.{service,timer}. No network, no store: compute() is pure."""
import importlib.machinery
import importlib.util
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "ap-credit-feed"
loader = importlib.machinery.SourceFileLoader("ap_credit_feed", str(SCRIPT))
spec = importlib.util.spec_from_loader("ap_credit_feed", loader)
feed = importlib.util.module_from_spec(spec)
loader.exec_module(feed)

ROW = {"provider": "gcp-vertex-ai", "pool_kind": "monthly_credit", "priority": 3, "expires_at": "2040-03-09T00:00:00Z"}
COVER = {"first_use": "2040-01-01 00:00:00+00", "through": "2040-01-05 10:00:00+00", "currency": "KRW", "table": "gcp_billing_export_v1_X"}


def rows(trial="KRW-300000 of 400000", monthly="KRW-50000 of 50000"):
    return {"gcp-free-trial": {**ROW, "remaining_units": trial}, "gcp-gdp-monthly": {**ROW, "priority": 2, "remaining_units": monthly}}


class CreditFeed(unittest.TestCase):
    def setUp(self):
        self.pools = dict(feed.POOLS)
        feed.POOLS = {"gcp-free-trial": {"match": "FreeTrial", "start": "2040-01-01"},
                      "gcp-gdp-monthly": {"match": "CREDIT_TYPE_MONTHLY", "start": "2040-01-01"}}

    def tearDown(self):
        feed.POOLS = self.pools

    def test_remaining_is_original_minus_the_credits_of_the_pool(self):
        credits = [{"id": "FreeTrialUpgrade:CreditId-FreeTrial:Credit-X", "amount": "-120000.4"},
                   {"id": "abc-CREDIT_TYPE_MONTHLY-def", "amount": "-1000"},
                   {"id": "other-credit", "amount": "-999999"}]
        out, skipped = feed.compute(rows(), credits, COVER, "2040-01-05T11:00:00Z")
        self.assertEqual(skipped, [])
        by = {o["pool"]: o for o in out}
        self.assertEqual(by["gcp-free-trial"]["remaining_units"], "KRW-279999 of 400000")
        self.assertEqual(by["gcp-free-trial"]["remaining_pct"], 69)
        self.assertEqual(by["gcp-gdp-monthly"]["remaining_units"], "KRW-49000 of 50000")
        self.assertEqual(by["gcp-gdp-monthly"]["priority"], 2)
        self.assertIn("source: billing_export", by["gcp-free-trial"]["notes"])

    def test_a_pool_is_skipped_when_the_export_starts_after_its_credit(self):
        late = {**COVER, "first_use": "2040-01-03 00:00:00+00"}
        out, skipped = feed.compute(rows(), [], late, "2040-01-05T11:00:00Z")
        self.assertEqual(out, [])
        self.assertEqual({s["reason"] for s in skipped}, {"export_not_covering"})

    def test_currency_and_unknown_original_are_skipped(self):
        out, skipped = feed.compute(rows(trial="KRW-403070"), [], {**COVER, "currency": "USD"}, "t")
        self.assertEqual(out, [])
        self.assertEqual(sorted(s["reason"] for s in skipped), ["currency_differs", "original_unknown"])

    def test_no_credit_used_keeps_the_original_and_never_goes_below_zero(self):
        out, _ = feed.compute(rows(), [{"id": "x-FreeTrial", "amount": "-999999"}], COVER, "t")
        by = {o["pool"]: o for o in out}
        self.assertEqual(by["gcp-free-trial"]["remaining_units"], "KRW-0 of 400000")
        self.assertEqual(by["gcp-free-trial"]["remaining_pct"], 0)
        self.assertEqual(by["gcp-gdp-monthly"]["remaining_units"], "KRW-50000 of 50000")
        self.assertEqual(by["gcp-gdp-monthly"]["remaining_pct"], 100)

    def test_parse_units(self):
        self.assertEqual(feed.parse_units("KRW-292243 of 403070"), ("KRW", 292243, 403070))
        self.assertIsNone(feed.parse_units("KRW-53743/mo"))

    def test_unit_files_run_the_script_as_role_watch_every_hour(self):
        service = (REPO_ROOT / "deploy" / "ap-credit-feed.service").read_text()
        timer = (REPO_ROOT / "deploy" / "ap-credit-feed.timer").read_text()
        self.assertIn("scripts/ap-credit-feed", service)
        self.assertIn("Environment=ONT_ROLE=watch", service)
        self.assertIn("OnCalendar=*:45:00", timer)
        self.assertIn("ap-credit-feed.service", (REPO_ROOT / "deploy" / "README.md").read_text())


if __name__ == "__main__":
    unittest.main()
