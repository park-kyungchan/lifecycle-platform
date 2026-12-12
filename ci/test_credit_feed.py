#!/usr/bin/env python3
"""Offline tests of scripts/ap-credit-feed (GCP credit pools from the Cloud Billing BigQuery export) and of its unit
files deploy/ap-credit-feed.{service,timer}. No network and no store: compute() and request_of() are pure, and
store_row() and main() run against a fake `ont` and a fake `gcloud` on PATH. All values are invented."""
import importlib.machinery
import importlib.util
import io
import json
import os
import stat
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "ap-credit-feed"
loader = importlib.machinery.SourceFileLoader("ap_credit_feed", str(SCRIPT))
spec = importlib.util.spec_from_loader("ap_credit_feed", loader)
feed = importlib.util.module_from_spec(spec)
loader.exec_module(feed)

POOLS = {"pool-a": {"credit_id": "invented-credit-a", "start": "2040-01-01 00:00:00"},
         "pool-b": {"credit_id": "invented-credit-b", "start": "2040-01-01 00:00:00"}}
ROW = {"provider": "gcp-vertex-ai", "pool_kind": "monthly_credit", "priority": 3, "expires_at": "2040-03-09T00:00:00Z"}
COVER = {"first_use": "2040-01-01 00:00:00+00", "through": "2040-01-05 10:00:00+00", "currencies": "1", "currency": "KRW", "table": "gcp_billing_export_v1_T"}


def rows(a="KRW-300000 of 400000", b="KRW-50000 of 50000"):
    return {"pool-a": {**ROW, "remaining_units": a}, "pool-b": {**ROW, "priority": 2, "remaining_units": b}}


class Compute(unittest.TestCase):
    def test_remaining_is_original_minus_exactly_this_credit(self):
        credits = [{"id": "invented-credit-a", "amount": "-120000.4"}, {"id": "invented-credit-b", "amount": "-1000"},
                   {"id": "invented-credit-a-next-month", "amount": "-999999"}]
        out, skipped = feed.compute(POOLS, rows(), credits, COVER)
        self.assertEqual(skipped, [])
        by = {o["pool"]: o for o in out}
        self.assertEqual(by["pool-a"]["remaining_units"], "KRW-279999 of 400000")
        self.assertEqual(by["pool-a"]["remaining_pct"], 69)
        self.assertEqual(by["pool-b"]["remaining_units"], "KRW-49000 of 50000")
        self.assertEqual(by["pool-b"]["priority"], 2)
        self.assertEqual(by["pool-a"]["expires_at"], "2040-03-09T00:00:00Z")

    def test_an_export_that_starts_after_the_credit_is_skipped_to_the_second(self):
        for late in ("2040-01-03 00:00:00+00", "2040-01-01 18:00:00+00"):
            out, skipped = feed.compute(POOLS, rows(), [], {**COVER, "first_use": late})
            self.assertEqual(out, [])
            self.assertEqual({s["reason"] for s in skipped}, {"export_not_covering"})

    def test_an_anchored_pool_counts_from_its_anchor_when_the_export_starts_later(self):
        pools = {"pool-a": {**POOLS["pool-a"], "anchor": {"remaining": 290000, "at": "2040-01-03 06:00:00"}}, "pool-b": POOLS["pool-b"]}
        late = {**COVER, "first_use": "2040-01-03 00:00:00+00"}
        out, skipped = feed.compute(pools, rows(), [{"id": "invented-credit-a", "amount": "-99999"}], late, {"pool-a": "-2500.2"})
        self.assertEqual(out[0]["pool"], "pool-a")
        self.assertEqual(out[0]["remaining_units"], "KRW-287499 of 400000")
        self.assertIn("anchor KRW-290000 at 2040-01-03 06:00", out[0]["notes"])
        self.assertEqual(skipped, [{"pool": "pool-b", "reason": "export_not_covering"}])
        too_late = {**COVER, "first_use": "2040-01-04 00:00:00+00"}
        out, skipped = feed.compute(pools, rows(), [], too_late, {"pool-a": "0"})
        self.assertEqual(out, [])
        covered, _ = feed.compute(pools, rows(), [{"id": "invented-credit-a", "amount": "-1000"}], COVER, {})
        self.assertEqual({o["pool"]: o["remaining_units"] for o in covered}["pool-a"], "KRW-399000 of 400000")

    def test_currency_mixed_or_other_and_unknown_original_are_skipped(self):
        out, skipped = feed.compute(POOLS, rows(a="KRW-400"), [], {**COVER, "currencies": "2"})
        self.assertEqual(out, [])
        self.assertEqual(sorted(s["reason"] for s in skipped), ["currency_differs", "original_unknown"])
        out, skipped = feed.compute(POOLS, rows(), [], {**COVER, "currency": "USD"})
        self.assertEqual({s["reason"] for s in skipped}, {"currency_differs"})
        out, skipped = feed.compute(POOLS, {"pool-a": None, "pool-b": None}, [], COVER)
        self.assertEqual({s["reason"] for s in skipped}, {"original_unknown"})

    def test_remaining_never_below_zero_and_unused_keeps_the_original(self):
        out, _ = feed.compute(POOLS, rows(), [{"id": "invented-credit-a", "amount": "-999999"}], COVER)
        by = {o["pool"]: o for o in out}
        self.assertEqual((by["pool-a"]["remaining_units"], by["pool-a"]["remaining_pct"]), ("KRW-0 of 400000", 0))
        self.assertEqual((by["pool-b"]["remaining_units"], by["pool-b"]["remaining_pct"]), ("KRW-50000 of 50000", 100))

    def test_request_id_is_stable_for_one_reading_and_new_for_another(self):
        out, _ = feed.compute(POOLS, rows(), [], COVER)
        again, _ = feed.compute(POOLS, rows(), [], COVER)
        later, _ = feed.compute(POOLS, rows(), [{"id": "invented-credit-a", "amount": "-5"}], {**COVER, "through": "2040-01-05 11:00:00+00"})
        r1, r2, r3 = (feed.request_of(x[0]) for x in (out, again, later))
        self.assertEqual(r1["request_id"], r2["request_id"])
        self.assertNotEqual(r1["request_id"], r3["request_id"])
        self.assertEqual(r1["role"], "watch")
        self.assertEqual(r1["parameters"]["credit_pool"]["native_key"], "pool-a")

    def test_parse_units(self):
        self.assertEqual(feed.parse_units("KRW-100 of 400"), ("KRW", 100, 400))
        self.assertIsNone(feed.parse_units("KRW-400/mo"))


def fake_bin(directory, name, script):
    path = Path(directory) / name
    path.write_text("#!/bin/sh\n" + script, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IEXEC)


class WithFakes(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.old = os.environ.get("PATH", "")
        os.environ["PATH"] = self.tmp.name + ":" + self.old

    def tearDown(self):
        os.environ["PATH"] = self.old
        self.tmp.cleanup()

    def test_store_row_is_none_when_ont_refuses_and_reads_the_head_observation(self):
        fake_bin(self.tmp.name, "ont", 'echo \'{"status":"refused","code":"unavailable"}\'; exit 2\n')
        self.assertIsNone(feed.store_row("pool-a"))
        answer = {"status": "ok", "result": {"objects": [{"head": "r2", "observations": [
            {"revision": "r1", "fields": {"remaining_units": {"kind": "value", "value": "KRW-1 of 2"}, "expires_at": {"kind": "value", "value": "x"}}},
            {"revision": "r2", "fields": {"remaining_units": {"kind": "value", "value": "KRW-2 of 2"}}}]}]}}
        fake_bin(self.tmp.name, "ont", "cat >/dev/null; echo '%s'\n" % json.dumps(answer))
        self.assertEqual(feed.store_row("pool-a"), {"remaining_units": "KRW-2 of 2"})

    def test_main_without_config_or_gcloud_fails_in_one_line_and_writes_nothing(self):
        fake_bin(self.tmp.name, "ont", "echo called >> %s/ont.log; exit 1\n" % self.tmp.name)
        fake_bin(self.tmp.name, "gcloud", "exit 1\n")
        for config in (str(Path(self.tmp.name) / "absent.json"), None):
            if config is None:
                config = str(Path(self.tmp.name) / "c.json")
                Path(config).write_text(json.dumps({"pools": POOLS}))
            buf = io.StringIO()
            with redirect_stdout(buf):
                self.assertEqual(feed.main(["--config", config]), 1)
            line = json.loads(buf.getvalue())
            self.assertEqual(line["pools"], [])
            self.assertTrue(line["failed"])
        self.assertFalse((Path(self.tmp.name) / "ont.log").exists())


class Query(unittest.TestCase):
    def test_a_query_writes_to_a_table_of_the_export_dataset_never_an_anonymous_one(self):
        calls = []

        def fake(url, token, body=None):
            calls.append((url, body))
            if url.endswith("/jobs"):
                return {"jobReference": {"jobId": "j1", "location": "US"}}
            return {"jobComplete": True, "schema": {"fields": [{"name": "n"}]}, "rows": [{"f": [{"v": "3"}]}]}
        old = feed.http_json
        feed.http_json = fake
        try:
            self.assertEqual(feed.bq("p", "t", "SELECT 3 AS n"), [{"n": "3"}])
        finally:
            feed.http_json = old
        dest = calls[0][1]["configuration"]["query"]["destinationTable"]
        self.assertEqual((dest["datasetId"], dest["tableId"]), ("billing_export", "credit_feed_result"))
        self.assertIn("/queries/j1?location=US", calls[1][0])


class Units(unittest.TestCase):
    def test_unit_files_run_the_script_as_role_watch_every_hour(self):
        service = (REPO_ROOT / "deploy" / "ap-credit-feed.service").read_text()
        timer = (REPO_ROOT / "deploy" / "ap-credit-feed.timer").read_text()
        self.assertIn("scripts/ap-credit-feed", service)
        self.assertIn("Environment=ONT_ROLE=watch", service)
        self.assertIn("OnCalendar=*:45:00", timer)
        self.assertIn("ap-credit-feed.service", (REPO_ROOT / "deploy" / "README.md").read_text())


if __name__ == "__main__":
    unittest.main()
