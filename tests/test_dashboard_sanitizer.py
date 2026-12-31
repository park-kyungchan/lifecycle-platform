#!/usr/bin/env python3
"""Mandatory negative contract test suite for scripts/ap-dashboard-feed.

Verifies EVERY negative fixture fails closed with 0 bytes emitted:
  - synthetic email
  - Korean phone number
  - sk-ant- fake key
  - tskey- fake token
  - ghp_ / AIza fake keys
  - KRW- balance string
  - academy / student / dailyrecord / counseling terms
  - raw object_request.text / extra unknown JSON key
Plus verifies that every run pushes, that what is not measured is null, and the HMAC-SHA256 signing headers (SF-01).
"""
from __future__ import annotations

import copy
import hashlib
import hmac
import importlib.machinery
import importlib.util
import io
import json
import pathlib
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
FEED_PATH = REPO_ROOT / "scripts" / "ap-dashboard-feed"
SCHEMA_PATH = REPO_ROOT / "schemas" / "lifecycle-arch-snapshot-v1.schema.json"

loader = importlib.machinery.SourceFileLoader("ap_dashboard_feed", str(FEED_PATH))
spec = importlib.util.spec_from_loader("ap_dashboard_feed", loader)
assert spec is not None
feed = importlib.util.module_from_spec(spec)
loader.exec_module(feed)


def valid_snapshot() -> dict:
    return {
        "schema_version_format": "lifecycle-arch-snapshot/v1",
        "snapshot_rev": 1797676800,
        "generated_at": "2026-12-19T10:40:00Z",
        "freshness_sla_seconds": 600,
        "alerts": [{"class": "disk", "unit": "filesystem", "code": "floor"}],
        "dashboard_target": {"domain": "kcpalantir.tech", "mode": "live-push-kv", "read_only": True},
        "binaries": {"ap_sha": "19a07dec", "ont_sha": "361ffdc4"},
        "host_health": {
            "vps_load_1m": 1.12,
            "vps_load_5m": 1.05,
            "vps_load_15m": 0.98,
            "vps_load": "1.12, 1.05, 0.98",
            "pc_online": True,
            "pc_cpus": 22,
            "pc_load_1m": 0.42,
            "services": {
                "ap-door": "active",
                "ap-pg": "active",
                "ont-serve": "active",
                "ap-deliver": "inactive",
                "ap-merge": "inactive",
                "ap-watch": "inactive",
                "ap-orchestrate": "inactive",
                "ap-pg-dump-hot": "inactive",
                "ont-backup": "inactive",
            },
            "active_holds": 5,
            "open_findings": 9,
            "services_unhealthy": 0,
            "intents_total": 35,
            "write_set_overlaps": 7,
            "top_pool_provider": "agy",
            "top_pool_remaining_pct": 84,
            "quota_routes": [
                {"provider": "agy", "pool_kind": "rolling_5h", "remaining_pct": 84, "tier_rank": 1, "expires_date": None}
            ],
        },
        "ontology_schema": {
            "domain": "work",
            "live_version": 54,
            "schema_freeze_until": "2026-12-21T06:53:31Z",
            "object_type_count": 26,
            "link_type_count": 63,
            "action_type_count": 98,
            "actions_with_criteria": 91,
            "function_count": 39,
            "view_count": 19,
            "grant_count": 14,
        },
        "data_architecture": {
            "backend_kind": "postgresql",
            "work_schema_size_mb": 399.9,
            "rollback_sqlite_size_mb": 443.5,
            "core_tables": {"heads": 37341, "history": 107349, "action_log": 95318, "action_edits": 106132, "fn_calls": 34394, "schema_installs": 53},
            "pg17_rehearsal_ok": True,
            "pg17_cutover_ok": True,
            "pin_equal": True,
            "cold_archive_guarded": True,
            "effect_matches_active": True,
            "cli_gates": [],
        },
        "live_metrics": {
            "action_log_1h": {"total": 120, "refused": 1, "req_reused": 0, "elapsed_ms_populated": 100, "p95_ms": 42.5},
            "action_log_6h": {"total": 1500, "refused": 10, "req_reused": 0},
            "reviews_by_day": [{"day": "2026-12-19", "total": 45, "unit_null": 0, "repair": 10, "accept": 35}],
            "runs_since_12_18": {"total": 200, "priced_settled": 150, "xhigh_legacy": 0},
            "object_counts": {"intent": 83, "unit": 779, "merge": 414, "review": 3425, "install": 734, "run": 5465, "finding": 880, "hold": 56},
            "service_passes": {"ap_deliver": 83, "ont_backup": 11},
        },
        "orchestrator": {"rules_count": 7, "rules_synced_rows": 7, "sessions_count": 3, "rules": []},
        "lead_caps": {"max_lead_messages": 150, "max_merged_prs": 4, "merged_prs_this_session": 0, "max_concurrent_subagents": 3},
        "session_liveness": {"tracked_sessions": 3, "active_leads": 3, "idle_leads_with_work": 0, "stalled_workers": 0},
        "counter_kpis": {
            "units_owing_use": {"canonical_count": 46, "source_fn": "sql_units_owing_use", "recorded_use_post_merge_14d": 5, "none_excluded": True},
            "finding_resurrection_14d": {"resurrected_count": 1, "closed_count": 20, "rate_pct": 5.0},
            "adhoc_timeout_fixed_cap": {"cap_seconds": 300, "failed_or_salvaged_count": 0, "total_runs": 10, "rate_pct": 0.0},
            "eval_drill_objective_pass": {"passed_count": 0, "total_cases": 0, "pass_rate_pct": None, "max_store_calls": 2},
        },
        "telemetry_blind_spots": {
            "action_log_elapsed_ms_pct": 83.3,
            "batch_spend_untracked_pct": 12.0,
            "agy_tool_calls_counted_pct": 0.0,
        },
    }


class TestDashboardSanitizer(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))

    def test_valid_snapshot_passes(self) -> None:
        ok, payload, err = feed.sanitize_and_serialize(valid_snapshot(), self.schema)
        self.assertTrue(ok, err)
        self.assertGreater(len(payload), 100)
        self.assertEqual(err, "")

    def test_tripwire_blocks_every_negative_fixture_with_zero_bytes(self) -> None:
        samples = [
            ("email", "alice@example.com"),
            ("korean_phone", "010-1234-5678"),
            ("sk_ant_key", "sk-ant-api03-FAKEFAKEFAKEFAKEFAKE"),
            ("tskey_token", "tskey-auth-FAKETOKEN12345"),
            ("ghp_token", "ghp_123456789012345678901234567890"),
            ("aiza_key", "AIzaSyFAKEFAKEFAKEFAKEFAKE12345"),
            ("krw_balance", "KRW-181492 of 403070"),
            ("academy_term", "academy"),
            ("student_term", "student"),
            ("dailyrecord_term", "dailyrecord"),
        ]
        for label, bad_val in samples:
            with self.subTest(fixture=label):
                snap = valid_snapshot()
                # Inject into an existing string field so we test Stage 3 tripwire even if schema passes
                snap["data_architecture"]["cli_gates"] = [
                    {"command": "ap status", "sqlite_ms": 1.0, "pg_ms": 1.0, "limit_ms": 2.0, "pass": True}
                ]
                # Test direct tripwire on raw JSON text containing bad_val
                raw = json.dumps(snap) + bad_val
                self.assertIsNotNone(feed.scan_tripwire(raw), f"tripwire missed {label}")
                # Also inject into snapshot field and verify sanitize_and_serialize emits 0 bytes
                snap["binaries"]["ap_sha"] = bad_val
                ok, payload, err = feed.sanitize_and_serialize(snap, self.schema)
                self.assertFalse(ok)
                self.assertEqual(payload, "")
                self.assertTrue(err)

    def test_stage3_tripwire_fires_after_stage2_schema_passes(self) -> None:
        for term in ("academy", "student", "dailyrecord", "education-dc-gang-a"):
            with self.subTest(term=term):
                snap = valid_snapshot()
                snap["data_architecture"]["cli_gates"] = [
                    {"command": f"ap {term}", "sqlite_ms": 1.0, "pg_ms": 1.0, "limit_ms": 2.0, "pass": True}
                ]
                # Must pass Stage 2 JSON Schema first, proving Stage 3 blocks it directly
                self.assertEqual(feed.validate_schema(snap, self.schema), [])
                ok, payload, err = feed.sanitize_and_serialize(snap, self.schema)
                self.assertFalse(ok)
                self.assertEqual(payload, "")
                self.assertEqual(err, "tripwire_blocked:private_domain")

        # Standalone "education-" must also trigger private_domain
        self.assertEqual(feed.scan_tripwire('{"k":"education-"}'), "private_domain")

        # Trailing newline must fail strict pattern check (fullmatch)
        snap_nl = valid_snapshot()
        snap_nl["generated_at"] = "2026-12-19T10:40:00Z\n"
        ok_nl, payload_nl, _err_nl = feed.sanitize_and_serialize(snap_nl, self.schema)
        self.assertFalse(ok_nl)
        self.assertEqual(payload_nl, "")

        # Enum error must NOT leak raw sensitive value
        snap_enum = valid_snapshot()
        snap_enum["host_health"]["top_pool_provider"] = "SECRET_LEAK_TOKEN"
        errs = feed.validate_schema(snap_enum, self.schema)
        self.assertTrue(errs)
        self.assertNotIn("SECRET_LEAK_TOKEN", errs[0])

    def test_raw_request_text_and_extra_unknown_key_fail_closed(self) -> None:
        snap = valid_snapshot()
        snap["object_request"] = {"text": "private owner prompt"}
        ok, payload, err = feed.sanitize_and_serialize(snap, self.schema)
        self.assertFalse(ok)
        self.assertEqual(payload, "")
        self.assertIn("unexpected keys", err)

        snap2 = valid_snapshot()
        snap2["host_health"]["remaining_units"] = "KRW-100000"
        ok2, payload2, err2 = feed.sanitize_and_serialize(snap2, self.schema)
        self.assertFalse(ok2)
        self.assertEqual(payload2, "")
        self.assertIn("unexpected keys", err2)

    def test_cli_dry_run_and_negative_exit_nonzero_zero_stdout(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            bad_file = pathlib.Path(td) / "bad.json"
            snap = valid_snapshot()
            snap["extra_unknown"] = "leak"
            bad_file.write_text(json.dumps(snap), encoding="utf-8")
            proc = subprocess.run(
                [sys.executable, str(FEED_PATH), "--input-json", str(bad_file), "--dry-run"],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertEqual(proc.stdout, "")

    def test_every_run_pushes_the_same_snapshot_again(self) -> None:
        posts: list[bytes] = []

        class _OkResp:
            status = 200

            def __enter__(self):
                return self

            def __exit__(self, *a):
                return False

        def urlopen(req, timeout=10):
            posts.append(req.data)
            return _OkResp()

        env = {"INGEST_HMAC_SECRET": "test-hmac", "CF_ACCESS_CLIENT_ID": "test-id", "CF_ACCESS_CLIENT_SECRET": "test-sec"}
        with tempfile.TemporaryDirectory() as td:
            snap_file = pathlib.Path(td) / "snap.json"
            snap_file.write_text(json.dumps(valid_snapshot()), encoding="utf-8")
            with (
                mock.patch.dict(feed.os.environ, env),
                mock.patch.object(feed.urllib.request, "build_opener", return_value=mock.Mock(open=urlopen)),
                mock.patch.object(sys, "argv", [str(FEED_PATH), "--input-json", str(snap_file)]),
                mock.patch.object(sys, "stdout", io.StringIO()),
            ):
                self.assertEqual([feed.main(), feed.main()], [0, 0])
        self.assertEqual(len(posts), 2)

    def _push_with_count(self, state_dir: pathlib.Path, now: int = 1797676800) -> tuple[int, int, list[dict]]:
        """One run of main(): its exit, the POSTs it sent and the lines of its standard error."""
        resp = mock.MagicMock(status=200)
        resp.__enter__.return_value = resp
        opener = mock.Mock()
        opener.open.return_value = resp
        env = {
            "INGEST_HMAC_SECRET": "test-hmac",
            "CF_ACCESS_CLIENT_ID": "test-id",
            "CF_ACCESS_CLIENT_SECRET": "test-sec",
            "STATE_DIRECTORY": str(state_dir),
        }
        err = io.StringIO()
        with tempfile.TemporaryDirectory() as td:
            snap_file = pathlib.Path(td) / "snap.json"
            snap_file.write_text(json.dumps(valid_snapshot()), encoding="utf-8")
            with (
                mock.patch.dict(feed.os.environ, env),
                mock.patch.object(feed.urllib.request, "build_opener", return_value=opener),
                mock.patch.object(feed.time, "time", return_value=now),
                mock.patch.object(sys, "argv", [str(FEED_PATH), "--input-json", str(snap_file)]),
                mock.patch.object(sys, "stdout", io.StringIO()),
                mock.patch.object(sys, "stderr", err),
            ):
                rc = feed.main()
        return rc, opener.open.call_count, [json.loads(ln) for ln in err.getvalue().splitlines()]

    # spec: specs/ap/watch.md#R62
    def test_a_day_above_80_percent_of_the_kv_writes_pushes_and_exits_5(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            state = pathlib.Path(td)
            (state / "kv-writes.json").write_text('{"day": "2026-12-19", "writes": 799}', encoding="utf-8")
            self.assertEqual(self._push_with_count(state), (0, 1, []))  # 800 of 1,000 is not above 80 %
            line = {"status": "kv_writes", "day": "2026-12-19", "writes": 801, "limit": 1000, "percent": 80.1,
                    "source": "counted posts"}
            self.assertEqual(self._push_with_count(state), (5, 1, [line]))
            # The next UTC day gives the ended day's number once and starts again.
            self.assertEqual(self._push_with_count(state, 1797676800 + 86400), (0, 1, [line]))
            self.assertEqual(self._push_with_count(state, 1797676800 + 86400), (0, 1, []))
            self.assertEqual(
                json.loads((state / "kv-writes.json").read_text(encoding="utf-8")), {"day": "2026-12-20", "writes": 2}
            )
        unit = (REPO_ROOT / "deploy" / "ap-dashboard-feed.service").read_text(encoding="utf-8").splitlines()
        self.assertIn(f"RestartPreventExitStatus={feed.EXIT_KV_NEAR_LIMIT}", unit)
        self.assertIn("StateDirectory=ap-dashboard-feed", unit)

    # spec: specs/ap/watch.md#R62
    def test_an_unreadable_kv_count_is_unknown_for_its_day_and_never_stops_the_push(self) -> None:
        for held in (None, "", '{"day": "2026-12-', "[]", '{"day": "2026-12-19"}', '{"day": "2026-12-19", "writes": "9"}'):
            with self.subTest(held=held), tempfile.TemporaryDirectory() as td:
                state = pathlib.Path(td)
                if held is not None:
                    (state / "kv-writes.json").write_text(held, encoding="utf-8")
                for _ in range(2):
                    self.assertEqual(self._push_with_count(state), (0, 1, []))
                rc, posts, lines = self._push_with_count(state, 1797676800 + 86400)
                self.assertEqual((rc, posts, len(lines)), (0, 1, 1))
                self.assertEqual((lines[0]["day"], lines[0]["writes"], lines[0]["percent"]), ("2026-12-19", None, None))
        with tempfile.TemporaryDirectory() as td:
            rc, posts, lines = self._push_with_count(pathlib.Path(td) / "absent")
            self.assertEqual((rc, posts, [ln["status"] for ln in lines]), (0, 1, ["kv_count_failed"]))

    def test_push_refuses_redirect_without_contacting_target(self) -> None:
        import http.server
        hits: list[str] = []

        class Target(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_GET(self): hits.append(self.path); self.send_response(200); self.end_headers()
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
            env = {
                "KCPALANTIR_INGEST_URL": f"http://127.0.0.1:{srv.server_port}/ingest",
                "INGEST_HMAC_SECRET": "test-hmac",
                "CF_ACCESS_CLIENT_ID": "test-id",
                "CF_ACCESS_CLIENT_SECRET": "test-sec",
            }
            with tempfile.TemporaryDirectory() as td:
                snap_file = pathlib.Path(td) / "snap.json"
                snap_file.write_text(json.dumps(valid_snapshot()), encoding="utf-8")
                err = io.StringIO()
                with mock.patch.dict(feed.os.environ, env), \
                     mock.patch.object(sys, "argv", [str(FEED_PATH), "--input-json", str(snap_file)]), \
                     mock.patch.object(sys, "stderr", err):
                    rc = feed.main()
            self.assertEqual((rc, json.loads(err.getvalue().splitlines()[0]), hits), (4, {"status": "push_failed", "http_status": 302}, []))
        finally:
            srv.shutdown(); srv.server_close(); tgt.shutdown(); tgt.server_close()

    def _alerts(self, doc: object, now: int = 1797676800) -> object:
        with tempfile.TemporaryDirectory() as td:
            (pathlib.Path(td) / "alerts").write_text(json.dumps(doc), encoding="utf-8")
            with mock.patch.dict(feed.os.environ, {"CREDENTIALS_DIRECTORY": td}):
                return feed.read_alerts(now)

    def test_alerts_are_those_of_a_pass_of_the_last_15_minutes_else_not_measured(self) -> None:
        at = "2026-12-19T10:40:00Z"  # 1797676800
        alert = {"class": "delivery", "unit": "ap-deliver.service", "code": "disk_low"}
        doc = {"at": at, "alerts": [alert]}
        self.assertEqual(self._alerts(doc, 1797676800 + 900), [alert])
        self.assertIsNone(self._alerts(doc, 1797676800 + 901))
        self.assertEqual(self._alerts({"at": at, "alerts": []}), [])
        for bad in (None, [], {}, {"at": at}, {"at": "today", "alerts": []}, {"at": at, "alerts": ["x"]}):
            self.assertIsNone(self._alerts(bad), bad)
        with mock.patch.dict(feed.os.environ):
            feed.os.environ.pop("CREDENTIALS_DIRECTORY", None)
            self.assertIsNone(feed.read_alerts(1797676800))

    def test_a_code_that_may_not_leave_is_withheld_and_never_stops_the_heartbeat(self) -> None:
        at = "2026-12-19T10:40:00Z"
        for code in ("academy", "a b", "/root/.ssh", "alice@example.com", "x" * 65, ""):
            alerts = self._alerts({"at": at, "alerts": [{"class": "backup", "unit": "ont-backup-2", "code": code}]})
            self.assertEqual(alerts, [{"class": "backup", "unit": "ont-backup-2", "code": "withheld"}], code)
            snap = valid_snapshot()
            snap["alerts"] = alerts
            ok, _raw, err = feed.sanitize_and_serialize(snap, self.schema)
            self.assertTrue(ok, err)

    def test_hmac_signing_headers(self) -> None:
        body = '{"ok":true}'
        secret = "unit-test-secret"
        headers = feed.build_signed_headers(body, secret, "cf-id", "cf-sec", 1797676800)
        self.assertEqual(headers["User-Agent"], "ap-dashboard-feed/1.0")
        self.assertFalse(headers["User-Agent"].startswith("Python-urllib"))
        self.assertEqual(headers["CF-Access-Client-Id"], "cf-id")
        self.assertEqual(headers["CF-Access-Client-Secret"], "cf-sec")
        self.assertEqual(headers["X-Dashboard-Timestamp"], "1797676800")
        expected = hmac.new(secret.encode(), f"1797676800.{body}".encode(), hashlib.sha256).hexdigest()
        self.assertEqual(headers["X-Dashboard-HMAC-SHA256"], expected)

    def _serve_mock_pg(self, sock_path: pathlib.Path, handler) -> threading.Thread:
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(str(sock_path))
        srv.listen(1)

        def run() -> None:
            try:
                conn, _ = srv.accept()
                with conn:
                    handler(conn)
            finally:
                srv.close()

        t = threading.Thread(target=run, daemon=True)
        t.start()
        return t

    @staticmethod
    def _pg_msg(msg_type: bytes, body: bytes) -> bytes:
        return msg_type + struct.pack("!I", 4 + len(body)) + body

    def test_pg_unix_socket_reader_happy_path(self) -> None:
        payload = json.dumps({"live_version": 54}).encode("utf-8")

        def handle(conn: socket.socket) -> None:
            # Read StartupMessage length + body
            s_len = struct.unpack("!I", feed._pg_recv_exact(conn, 4))[0]
            _ = feed._pg_recv_exact(conn, s_len - 4)
            conn.sendall(self._pg_msg(b"R", struct.pack("!I", 0)))
            conn.sendall(self._pg_msg(b"Z", b"I"))
            # Read SimpleQuery
            q_type = feed._pg_recv_exact(conn, 1)
            q_len = struct.unpack("!I", feed._pg_recv_exact(conn, 4))[0]
            q_body = feed._pg_recv_exact(conn, q_len - 4)
            assert q_type == b"Q" and b"kcpalantir_feed.read_snapshot()" in q_body
            row = struct.pack("!Hi", 1, len(payload)) + payload
            conn.sendall(self._pg_msg(b"D", row))
            conn.sendall(self._pg_msg(b"Z", b"I"))

        with tempfile.TemporaryDirectory() as td:
            sock_path = pathlib.Path(td) / ".s.PGSQL.5432"
            t = self._serve_mock_pg(sock_path, handle)
            out = feed.query_pg_unix_socket(td, "kcpalantir_ro", "corpus", "SELECT kcpalantir_feed.read_snapshot()::text;")
            t.join(timeout=2)
            self.assertEqual(json.loads(out), {"live_version": 54})

    def test_pg_unix_socket_reader_fails_closed_on_error_and_auth(self) -> None:
        def handle_err(conn: socket.socket) -> None:
            s_len = struct.unpack("!I", feed._pg_recv_exact(conn, 4))[0]
            _ = feed._pg_recv_exact(conn, s_len - 4)
            err = b"SFATAL\x00C28000\x00Mno pg_hba.conf entry\x00\x00"
            conn.sendall(self._pg_msg(b"E", err))

        with tempfile.TemporaryDirectory() as td:
            sock_path = pathlib.Path(td) / ".s.PGSQL.5432"
            t = self._serve_mock_pg(sock_path, handle_err)
            with self.assertRaisesRegex(RuntimeError, r"pg_error:28000"):
                feed.query_pg_unix_socket(str(sock_path), "kcpalantir_ro", "corpus", "SELECT 1;")
            t.join(timeout=2)

        def handle_scram(conn: socket.socket) -> None:
            s_len = struct.unpack("!I", feed._pg_recv_exact(conn, 4))[0]
            _ = feed._pg_recv_exact(conn, s_len - 4)
            conn.sendall(self._pg_msg(b"R", struct.pack("!I", 10)))

        with tempfile.TemporaryDirectory() as td:
            sock_path = pathlib.Path(td) / ".s.PGSQL.5432"
            t = self._serve_mock_pg(sock_path, handle_scram)
            with self.assertRaisesRegex(RuntimeError, r"pg_unsupported_auth:10"):
                feed.query_pg_unix_socket(str(sock_path), "kcpalantir_ro", "corpus", "SELECT 1;")
            t.join(timeout=2)

    def test_assemble_snapshot_uses_dynamic_schema_counts_and_fails_closed(self) -> None:
        pg_data = {
            "live_version": 56,
            "ontology_schema_counts": {
                "object_type_count": 28,
                "link_type_count": 63,
                "action_type_count": 104,
                "actions_with_criteria": 99,
                "function_count": 45,
                "view_count": 19,
                "grant_count": 14,
            },
            "work_schema_size_mb": 400.1,
            "core_tables": {"heads": 1, "history": 1, "action_log": 1, "action_edits": 1, "fn_calls": 1, "schema_installs": 56},
            "active_holds": 5,
            "open_findings": 10,
            "intents_total": 33,
            "top_pool_provider": "agy",
            "top_pool_remaining_pct": 81,
            "quota_routes": [],
            "object_counts": {"intent": 1, "unit": 1, "merge": 1, "review": 1, "install": 1, "run": 1, "finding": 1, "hold": 1},
            "action_log_1h": {"total": 10, "refused": 0, "req_reused": 0, "elapsed_ms_populated": 5, "p95_ms": 10.0},
            "action_log_6h": {"total": 100, "refused": 0, "req_reused": 0},
            "reviews_by_day": [],
            "runs_since_12_18": {"total": 1, "priced_settled": 1, "xhigh_legacy": 0},
            "service_passes": {"ap_deliver": 1, "ont_backup": 1},
            "rules_synced_rows": 7,
            "sessions_count": 1,
            "active_leads": 1,
            "units_owing_use_count": 10,
            "finding_resurrection_14d": {"resurrected_count": 0, "closed_count": 1, "rate_pct": 0.0},
        }
        def fake_run(cmd, *args, **kwargs):
            name = cmd[0] if cmd else "bin"
            return mock.Mock(returncode=0, stdout=f"{name} 0.1.0 abcdef123456\n", stderr="")

        with mock.patch.object(feed.subprocess, "run", side_effect=fake_run):
            snap = feed.assemble_snapshot(pg_data, 1797676800)
        self.assertEqual(snap["ontology_schema"]["live_version"], 56)
        self.assertEqual(snap["ontology_schema"]["object_type_count"], 28)
        self.assertEqual(snap["ontology_schema"]["action_type_count"], 104)
        self.assertEqual(snap["ontology_schema"]["actions_with_criteria"], 99)
        self.assertEqual(snap["ontology_schema"]["function_count"], 45)
        # What the feed does not measure is null, and the time of the snapshot is the heartbeat.
        self.assertEqual(snap["snapshot_rev"], 1797676800)
        self.assertIsNone(snap["alerts"])
        for section, names in {
            "host_health": ("pc_online", "pc_cpus", "pc_load_1m", "write_set_overlaps"),
            "ontology_schema": ("schema_freeze_until",),
            "data_architecture": (
                "rollback_sqlite_size_mb", "pg17_rehearsal_ok", "pg17_cutover_ok", "pin_equal",
                "cold_archive_guarded", "effect_matches_active",
            ),
            "lead_caps": tuple(snap["lead_caps"]),
            "session_liveness": ("idle_leads_with_work", "stalled_workers"),
        }.items():
            for name in names:
                self.assertIsNone(snap[section][name], f"{section}.{name}")
        # The orchestrator is retired: its required members say that there is nothing.
        self.assertEqual(snap["host_health"]["services"]["ap-orchestrate"], "inactive")
        self.assertEqual(
            snap["orchestrator"], {"rules_count": 0, "rules_synced_rows": 0, "sessions_count": 0, "rules": []}
        )
        schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
        ok, raw, err = feed.sanitize_and_serialize(snap, schema)
        self.assertTrue(ok, err)
        self.assertTrue(raw)

        bad_pg = copy.deepcopy(pg_data)
        del bad_pg["ontology_schema_counts"]
        with self.assertRaisesRegex(RuntimeError, r"missing_ontology_schema_counts"):
            feed.assemble_snapshot(bad_pg, 1797676800)

        incomplete_pg = copy.deepcopy(pg_data)
        del incomplete_pg["ontology_schema_counts"]["function_count"]
        with self.assertRaisesRegex(RuntimeError, r"missing_ontology_schema_counts"):
            feed.assemble_snapshot(incomplete_pg, 1797676800)


if __name__ == "__main__":
    unittest.main()
