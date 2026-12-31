#!/usr/bin/env python3
"""Offline tests of scripts/ap-credit-feed (GCP credit pools from the Cloud Billing BigQuery export) and of its unit
files deploy/ap-credit-feed.{service,timer}. No network and no store: compute(), claude_item() and request_of() are
pure, and store_row() and main() run against a fake `ont` and a fake `gcloud` on PATH, with the policy and the Claude
batch ledger in temporary files (AP_POLICY_FILE, AP_CLAUDE_BATCH_LEDGER). All values are invented."""
import datetime as dt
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
BATCH = REPO_ROOT / "scripts" / "ap-batch-claude"
batch_loader = importlib.machinery.SourceFileLoader("ap_batch_claude_for_feed", str(BATCH))
batch_spec = importlib.util.spec_from_loader("ap_batch_claude_for_feed", batch_loader)
batch = importlib.util.module_from_spec(batch_spec)
batch_loader.exec_module(batch)
ENV = ("AP_POLICY_FILE", "AP_CLAUDE_BATCH_LEDGER", "AP_BATCH_NOW")
GRANT = {"amount": 100, "unit": "USD", "kind": "monthly"}
HOST_GRANT = {"amount": 210, "unit": "USD", "kind": "monthly"}
NOW = dt.datetime(2040, 2, 10, 12, 30, 5, tzinfo=dt.timezone.utc)
LEDGER = [
    {"batch_id": "b1", "job": "drift", "started_at": "2040-02-01T01:00:00Z", "reserved_usd": 10.0},
    {"batch_id": "b1", "settled_usd": 7.25, "settled_at": "2040-02-01T02:00:00Z"},
    {"batch_id": "b2", "job": "drift", "started_at": "2040-02-09T01:00:00Z", "reserved_usd": 12.5},
    {"batch_id": "b3", "job": "merge-review", "started_at": "2040-01-31T23:59:59Z", "reserved_usd": 40.0},
    {"batch_id": "b4", "job": "merge-review", "started_at": "2040-02-10T00:00:00Z", "reserved_usd": 5.0, "settled_usd": 0.3333},
    {"job": "no-batch-id", "started_at": "2040-02-10T00:00:00Z", "reserved_usd": 99.0},
]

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

    # spec: specs/ap/batch-runners.md#R13
    def test_a_stored_floor_passes_through_every_upsert(self):
        stored = rows()
        stored["pool-a"]["budget_floor_usd_micros"] = 5000000
        stored["pool-b"]["budget_floor_usd_micros"] = None
        out, _ = feed.compute(POOLS, stored, [], COVER)
        by = {o["pool"]: o for o in out}
        self.assertEqual(by["pool-a"]["budget_floor_usd_micros"], 5000000)
        self.assertNotIn("budget_floor_usd_micros", by["pool-b"])
        params = feed.request_of(by["pool-a"])["parameters"]
        self.assertEqual(params["budget_floor_usd_micros"], 5000000)
        self.assertNotIn("budget_floor_usd_micros", feed.request_of(by["pool-b"])["parameters"])
        # The Claude pool keeps its floor too, also when its reading is unknown; a row without one sends none.
        row = {"provider": "anthropic-claude-max", "pool_kind": "monthly_credit", "priority": 2, "budget_floor_usd_micros": 2500000}
        for item in (feed.claude_item([], GRANT, row, NOW), feed.claude_item(None, GRANT, row, NOW)):
            self.assertEqual(feed.request_of(item)["parameters"]["budget_floor_usd_micros"], 2500000)
        self.assertNotIn("budget_floor_usd_micros", feed.request_of(feed.claude_item([], GRANT, None, NOW))["parameters"])
        self.assertNotIn("budget_floor_usd_micros", feed.keep_floor({}, {"budget_floor_usd_micros": True}))

    def test_parse_units(self):
        self.assertEqual(feed.parse_units("KRW-100 of 400"), ("KRW", 100, 400))
        self.assertIsNone(feed.parse_units("KRW-400/mo"))


def fake_bin(directory, name, script):
    path = Path(directory) / name
    path.write_text("#!/bin/sh\n" + script, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IEXEC)


class WithFakes(unittest.TestCase):
    """A fake `ont` and `gcloud` go on PATH; the policy and the ledger are temporary files, the clock unset."""
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.old = os.environ.get("PATH", "")
        self.old_env = {k: os.environ.get(k) for k in ENV}
        os.environ["PATH"] = self.tmp.name + ":" + self.old
        self.policy = Path(self.tmp.name) / "policy.json"
        self.ledger = Path(self.tmp.name) / "claude-ledger.jsonl"
        os.environ["AP_POLICY_FILE"] = str(self.policy)
        os.environ["AP_CLAUDE_BATCH_LEDGER"] = str(self.ledger)
        os.environ.pop("AP_BATCH_NOW", None)

    def tearDown(self):
        os.environ["PATH"] = self.old
        for k, v in self.old_env.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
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
        # Only the Claude pool (R43) reaches ont: no GCP pool is read or written without a config or gcloud.
        fake_bin(self.tmp.name, "ont", "cat >> %s/ont.log; echo >> %s/ont.log; exit 1\n" % (self.tmp.name, self.tmp.name))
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
            self.assertIn({"pool": "claude-max-api-monthly", "reason": "ont_exit_1"}, line["failed"])
        calls = [json.loads(x) for x in (Path(self.tmp.name) / "ont.log").read_text().splitlines() if x.strip()]
        self.assertTrue(calls)
        for call in calls:
            key = (call.get("id") or call.get("parameters", {}).get("credit_pool") or {}).get("native_key")
            self.assertEqual(key, "claude-max-api-monthly")


# spec: specs/ap/watch.md#R43
class ClaudeFeed(WithFakes):
    """The pool claude-max-api-monthly from the ledger of scripts/ap-batch-claude against credit_grants."""

    def test_spend_is_counted_as_summarize_spend_counts_it(self):
        with_open = LEDGER + [
            {"reservation_id": "rsv-open", "job": "evals", "started_at": "2040-02-10T01:00:00Z", "reserved_usd": 3.5},
            {"reservation_id": "rsv-rel", "job": "evals", "started_at": "2040-02-10T02:00:00Z", "reserved_usd": 9.0},
            {"reservation_id": "rsv-rel", "released_at": "2040-02-10T02:01:00Z"},
            {"reservation_id": "rsv-att", "job": "drift", "started_at": "2040-02-10T03:00:00Z", "reserved_usd": 4.0},
            {"reservation_id": "rsv-att", "batch_id": "b-att", "job": "drift", "started_at": "2040-02-10T03:00:00Z", "reserved_usd": 4.0},
            {"reservation_id": "rsv-prev", "job": "drift", "started_at": "2040-01-31T23:59:59Z", "reserved_usd": 2.25},
        ]
        for rows in (LEDGER, with_open):
            for month in ("2040-02", "2040-01", "2040-03"):
                want = batch.summarize_spend(rows, month, month + "-10")
                self.assertEqual(feed.month_spend(rows, month), (want["month_settled_usd"], want["month_reserved_usd"]))
        self.assertEqual(feed.month_spend(LEDGER, "2040-02"), (7.5833, 12.5))
        self.assertEqual(feed.month_spend(with_open, "2040-02"), (7.5833, 20.0))
        self.assertEqual(feed.month_spend(with_open, "2040-01"), (0.0, 42.25))
        self.assertEqual(feed.month_spend([], "2040-02"), (0.0, 0.0))
        bad = LEDGER + [{"batch_id": "b9", "started_at": "2040-02-01T00:00:00Z", "reserved_usd": "many"}]
        with self.assertRaises(ValueError):
            batch.summarize_spend(bad, "2040-02", "2040-02-10")
        with self.assertRaises(ValueError):
            feed.month_spend(bad, "2040-02")

    def test_values_against_the_grant_keep_the_row_and_create_a_missing_one(self):
        row = {"provider": "kept-provider", "pool_kind": "monthly_credit", "priority": 5, "expires_at": "2040-12-31T00:00:00Z",
               "remaining_pct": 100, "remaining_units": "USD-100 of 100", "notes": "source: declared"}
        item = feed.claude_item(LEDGER, GRANT, row, NOW, "/ledger/x.jsonl")
        self.assertEqual(item["remaining_pct"], 79)
        self.assertEqual(item["remaining_units"], "USD-79.92 of 100")
        self.assertEqual(item["notes"], "source: ledger 2040-02-10T12:30:05Z spent USD 20.0833 of 100 (ledger /ledger/x.jsonl)")
        self.assertEqual((item["provider"], item["pool_kind"], item["priority"], item["expires_at"]),
                         ("kept-provider", "monthly_credit", 5, "2040-12-31T00:00:00Z"))
        new = feed.claude_item([], GRANT, None, NOW, "/ledger/x.jsonl")
        self.assertEqual((new["remaining_pct"], new["remaining_units"]), (100, "USD-100.00 of 100"))
        self.assertEqual((new["provider"], new["pool_kind"], new["priority"]), ("anthropic-claude-max", "monthly_credit", 2))
        self.assertNotIn("expires_at", new)
        over = feed.claude_item(LEDGER + [{"batch_id": "b5", "started_at": "2040-02-03", "settled_usd": 500}], GRANT, None, NOW)
        self.assertEqual((over["remaining_pct"], over["remaining_units"]), (0, "USD-0.00 of 100"))
        exact = feed.claude_item([{"batch_id": "e", "started_at": "2040-02-01", "settled_usd": 0.3}], {**GRANT, "amount": 1}, None, NOW)
        self.assertEqual(exact["remaining_pct"], 70)
        self.assertLessEqual(len(feed.claude_item([], GRANT, None, NOW, "/" + "p" * 900)["notes"].encode()), 600)
        r1, r2 = feed.request_of(item), feed.request_of(dict(item))
        self.assertEqual(r1["request_id"], r2["request_id"])
        self.assertTrue(r1["request_id"].startswith("credit-feed-claude-max-api-monthly-"))
        self.assertEqual(r1["role"], "watch")

    def test_unknown_is_minus_one_and_never_100_unread(self):
        row = {"provider": "anthropic-claude-max", "pool_kind": "monthly_credit", "priority": 2, "remaining_pct": 100}
        cases = [(LEDGER, GRANT, None, "now_unparsable"), (None, GRANT, NOW, "ledger_unreadable"),
                 (LEDGER, None, NOW, "grant_absent"), (LEDGER, {**GRANT, "unit": "KRW"}, NOW, "grant_not_monthly_usd"),
                 (LEDGER, {**GRANT, "kind": "one_time"}, NOW, "grant_not_monthly_usd"),
                 (LEDGER, {**GRANT, "amount": 0}, NOW, "grant_not_monthly_usd"),
                 (LEDGER, {**GRANT, "amount": True}, NOW, "grant_not_monthly_usd"),
                 (LEDGER, {**GRANT, "amount": "100"}, NOW, "grant_not_monthly_usd"),
                 (LEDGER, 100, NOW, "grant_not_monthly_usd"),
                 ([{"batch_id": "m", "started_at": "2040-02-01", "settled_usd": "x"}], GRANT, NOW, "ledger_malformed"),
                 ([{"batch_id": "m", "started_at": "2040-02-01", "reserved_usd": None}], GRANT, NOW, "ledger_malformed")]
        for ledger, grant, now, reason in cases:
            item = feed.claude_item(ledger, grant, row, now)
            self.assertEqual((item["remaining_pct"], item["remaining_units"]), (-1, "unknown"), reason)
            self.assertTrue(item["notes"].startswith("unknown: " + reason), item["notes"])
            self.assertEqual(item["priority"], 2)

    def test_read_ledger_and_read_grant(self):
        self.assertEqual(feed.read_ledger(str(self.ledger)), [])
        self.ledger.write_text('{"batch_id":"a","reserved_usd":1}\n\nnot json\n[1]\n{"batch_id":"b"}\n{"batch_id":"c", "reser', encoding="utf-8")
        self.assertEqual(feed.read_ledger(str(self.ledger)), [{"batch_id": "a", "reserved_usd": 1}, {"batch_id": "b"}])
        self.assertEqual(feed.read_ledger(str(Path(self.tmp.name))), None)
        self.ledger.write_bytes(b"\xff\xfe\n")
        self.assertIsNone(feed.read_ledger(str(self.ledger)))
        self.assertEqual(feed.ledger_file(), str(self.ledger))
        self.assertEqual(feed.policy_file(), str(self.policy))
        os.environ["AP_CLAUDE_BATCH_LEDGER"] = ""
        self.assertEqual(feed.ledger_file(), str(batch.ledger_path()))
        self.assertIsNone(feed.read_grant(str(self.policy)))
        self.policy.write_text("{not json", encoding="utf-8")
        self.assertIsNone(feed.read_grant(str(self.policy)))
        self.policy.write_text(json.dumps({"api": {"stops_usd": {"standard": 75}}}), encoding="utf-8")
        self.assertIsNone(feed.read_grant(str(self.policy)))
        self.policy.write_text(json.dumps({"credit_grants": {"claude-max-api-monthly": GRANT}}), encoding="utf-8")
        self.assertEqual(feed.read_grant(str(self.policy)), GRANT)
        host = json.loads((REPO_ROOT / "host" / "etc" / "agent-platform" / "policy.json").read_text())
        self.assertEqual(host["credit_grants"], {"claude-max-api-monthly": HOST_GRANT})

    def test_main_writes_the_claude_pool_first_when_gcloud_fails(self):
        log = Path(self.tmp.name) / "ont.log"
        fake_bin(self.tmp.name, "ont", 'body=$(cat); printf "%%s %%s\\n" "$1" "$body" >> %s\n'
                 'if [ "$1" = action ]; then echo \'{"status":"ok","result":{"outcome":"applied"}}\'; else echo \'{"status":"refused","code":"unavailable"}\'; exit 2; fi\n' % log)
        fake_bin(self.tmp.name, "gcloud", "exit 1\n")
        self.policy.write_text(json.dumps({"credit_grants": {"claude-max-api-monthly": GRANT}}), encoding="utf-8")
        self.ledger.write_text("\n".join(json.dumps(r) for r in LEDGER) + "\n{broken", encoding="utf-8")
        os.environ["AP_BATCH_NOW"] = "2040-02-10T12:30:05Z"
        config = Path(self.tmp.name) / "c.json"
        config.write_text(json.dumps({"pools": POOLS}))
        buf = io.StringIO()
        with redirect_stdout(buf):
            self.assertEqual(feed.main(["--config", str(config)]), 1)
        line = json.loads(buf.getvalue())
        self.assertEqual(line["pools"], [{"pool": "claude-max-api-monthly", "remaining_pct": 79, "remaining_units": "USD-79.92 of 100"}])
        self.assertEqual([f["pool"] for f in line["failed"]], ["*"])
        applied = [json.loads(x.split(" ", 1)[1]) for x in log.read_text().splitlines() if x.startswith("action ")]
        self.assertEqual(len(applied), 1)
        params = applied[0]["parameters"]
        self.assertTrue(params["notes"].startswith("source: ledger 2040-02-10T12:30:05Z spent USD 20.0833 of 100 (ledger "))
        self.assertEqual((params["provider"], params["priority"]), ("anthropic-claude-max", 2))
        # An unreadable clock or ledger and an absent grant write -1, and the pass still ends in one line.
        os.environ["AP_BATCH_NOW"] = "not a time"
        self.policy.unlink()
        for ledger in (str(self.ledger), self.tmp.name):
            os.environ["AP_CLAUDE_BATCH_LEDGER"] = ledger
            buf = io.StringIO()
            with redirect_stdout(buf):
                self.assertEqual(feed.main(["--config", str(config)]), 1)
            got = json.loads(buf.getvalue())["pools"]
            self.assertEqual([(p["pool"], p["remaining_pct"]) for p in got], [("claude-max-api-monthly", -1)])
        os.environ["AP_BATCH_NOW"] = "2040-02-10T12:30:05Z"
        os.environ["PATH"] = self.tmp.name  # no ont at all: no traceback, the pool lands in failed
        os.unlink(Path(self.tmp.name) / "ont")
        buf = io.StringIO()
        with redirect_stdout(buf):
            self.assertEqual(feed.main(["--config", str(config)]), 1)
        self.assertIn({"pool": "claude-max-api-monthly", "reason": "ont_exit_127"}, json.loads(buf.getvalue())["failed"])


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

    def test_http_json_refuses_redirect_without_contacting_target(self):
        import http.server, threading, urllib.error
        hits = []

        class Target(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_GET(self): hits.append(self.path); self.send_response(200); self.end_headers(); self.wfile.write(b"{}")

        tgt = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Target)
        threading.Thread(target=tgt.serve_forever, daemon=True).start()

        class Redir(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_GET(self):
                self.send_response(302); self.send_header("Location", f"http://127.0.0.1:{tgt.server_port}/steal"); self.end_headers()

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Redir)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            with self.assertRaises(urllib.error.HTTPError) as ctx:
                feed.http_json(f"http://127.0.0.1:{srv.server_port}/bq", "tok")
            self.assertEqual((ctx.exception.code, hits), (302, []))
        finally:
            srv.shutdown(); srv.server_close(); tgt.shutdown(); tgt.server_close()


class Units(unittest.TestCase):
    def test_unit_files_run_the_script_as_role_watch_every_hour(self):
        service = (REPO_ROOT / "deploy" / "ap-credit-feed.service").read_text()
        timer = (REPO_ROOT / "deploy" / "ap-credit-feed.timer").read_text()
        self.assertIn("scripts/ap-credit-feed", service)
        self.assertIn("Environment=ONT_ROLE=watch", service)
        self.assertIn("OnCalendar=*-*-* *:37:15 UTC", timer)
        self.assertIn("ap-credit-feed.service", (REPO_ROOT / "deploy" / "README.md").read_text())


if __name__ == "__main__":
    unittest.main()
