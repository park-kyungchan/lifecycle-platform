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
Plus verifies delta-hash dedup (SF-06) and HMAC-SHA256 signing headers (SF-01).
"""
from __future__ import annotations

import copy
import hashlib
import hmac
import importlib.machinery
import importlib.util
import json
import pathlib
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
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
        "freshness_sla_seconds": 60,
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
            "action_log_1h": {"total": 120, "refused": 1, "req_reused": 0, "record_check_run": 30, "elapsed_ms_populated": 100, "p95_ms": 42.5},
            "action_log_6h": {"total": 1500, "refused": 10, "req_reused": 0, "record_check_run": 800},
            "reviews_by_day": [{"day": "2026-12-19", "total": 45, "unit_null": 0, "repair": 10, "accept": 35}],
            "runs_since_12_18": {"total": 200, "priced_settled": 150, "xhigh_legacy": 0},
            "object_counts": {"intent": 83, "unit": 779, "merge": 414, "review": 3425, "install": 734, "run": 5465, "check_run": 20519, "finding": 880, "hold": 56},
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
            "record_check_run_share_6h_pct": 53.3,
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

    def test_delta_hash_dedup_and_heartbeat(self) -> None:
        s1 = valid_snapshot()
        s2 = copy.deepcopy(s1)
        s2["generated_at"] = "2026-12-19T10:40:15Z"
        s2["snapshot_rev"] += 15
        h1 = feed.compute_delta_hash(s1)
        h2 = feed.compute_delta_hash(s2)
        self.assertEqual(h1, h2)
        self.assertFalse(feed.should_push(h2, {"delta_hash": h1, "pushed_at": 1000}, now_epoch=1015, heartbeat_s=60))
        self.assertTrue(feed.should_push(h2, {"delta_hash": h1, "pushed_at": 1000}, now_epoch=1060, heartbeat_s=60))
        s3 = copy.deepcopy(s1)
        s3["host_health"]["open_findings"] = 10
        h3 = feed.compute_delta_hash(s3)
        self.assertNotEqual(h1, h3)
        self.assertTrue(feed.should_push(h3, {"delta_hash": h1, "pushed_at": 1000}, now_epoch=1005, heartbeat_s=60))

        # Default constants: 300s heartbeat and 900/day budget guard.
        self.assertEqual(feed.HEARTBEAT_INTERVAL_S, 300)
        self.assertEqual(feed.DEFAULT_MAX_DAILY_WRITES, 900)
        self.assertFalse(feed.should_push(h2, {"delta_hash": h1, "pushed_at": 1000}, now_epoch=1299))
        self.assertTrue(feed.should_push(h2, {"delta_hash": h1, "pushed_at": 1000}, now_epoch=1300))

    def test_daily_budget_guard_and_utc_day_rollover(self) -> None:
        # 2026-12-19T23:59:00Z and 2026-12-20T00:01:00Z
        day1 = 1797724740
        day2 = day1 + 120
        d1 = feed.utc_date_str(day1)
        d2 = feed.utc_date_str(day2)
        self.assertEqual(d1, "2026-12-19")
        self.assertEqual(d2, "2026-12-20")

        # Legacy state file without daily_date/daily_count starts at 0.
        legacy = {"delta_hash": "abc", "pushed_at": day1 - 600}
        self.assertEqual(feed.daily_write_count(legacy, day1), 0)
        self.assertFalse(feed.budget_exhausted(legacy, day1, max_daily_writes=900))
        st1 = feed.next_push_state("abc", legacy, day1)
        self.assertEqual(st1["daily_date"], d1)
        self.assertEqual(st1["daily_count"], 1)

        # At max_daily_writes on the same UTC date, budget is exhausted.
        at_cap = {"delta_hash": "abc", "pushed_at": day1 - 600, "daily_date": d1, "daily_count": 900}
        self.assertTrue(feed.budget_exhausted(at_cap, day1, max_daily_writes=900))

        # On UTC day rollover, counter resets cleanly to 0 (next push records 1).
        self.assertEqual(feed.daily_write_count(at_cap, day2), 0)
        self.assertFalse(feed.budget_exhausted(at_cap, day2, max_daily_writes=900))
        st2 = feed.next_push_state("def", at_cap, day2)
        self.assertEqual(st2["daily_date"], d2)
        self.assertEqual(st2["daily_count"], 1)

        # Pinned-clock in-process test with mocked transport (never hits network).
        with tempfile.TemporaryDirectory() as td:
            snap_file = pathlib.Path(td) / "snap.json"
            state_file = pathlib.Path(td) / "last_push.json"
            snap_file.write_text(json.dumps(valid_snapshot()), encoding="utf-8")
            state_file.write_text(
                json.dumps({"delta_hash": "different", "pushed_at": 0, "daily_date": d1, "daily_count": 900}),
                encoding="utf-8",
            )
            import io
            buf = io.StringIO()
            with (
                mock.patch.object(feed.time, "time", return_value=float(day1)),
                mock.patch.object(feed.urllib.request, "urlopen", side_effect=AssertionError("must not call network")),
                mock.patch.object(sys, "argv", [
                    str(FEED_PATH),
                    "--input-json", str(snap_file),
                    "--state-file", str(state_file),
                    "--max-daily-writes", "900",
                ]),
                mock.patch.object(sys, "stdout", buf),
            ):
                rc = feed.main()
            self.assertEqual(rc, 0)
            out = json.loads(buf.getvalue().strip())
            self.assertEqual(out["status"], "daily_budget_paused")
            self.assertEqual(out["daily_count"], 900)
            self.assertEqual(out["max_daily_writes"], 900)

            # Corrupt state files fail closed with exit 2 (including impossible dates, empty object, null pushed_at, bad UTF-8).
            for bad_body in (
                "{broken",
                '["list"]',
                "{}",
                '{"delta_hash":"abc","pushed_at":null}',
                '{"daily_date":"2026-12-19"}',
                '{"daily_date":"bad","daily_count":1}',
                '{"daily_date":"2026-02-30","daily_count":1}',
                '{"daily_date":"2026-12-19","daily_count":-1}',
                '{"daily_date":"2026-12-19","daily_count":1,"pushed_at":null}',
            ):
                state_file.write_text(bad_body, encoding="utf-8")
                err_buf = io.StringIO()
                with (
                    mock.patch.object(feed.time, "time", return_value=float(day1)),
                    mock.patch.object(feed.urllib.request, "urlopen", side_effect=AssertionError("must not call network")),
                    mock.patch.object(sys, "argv", [
                        str(FEED_PATH),
                        "--input-json", str(snap_file),
                        "--state-file", str(state_file),
                        "--max-daily-writes", "900",
                    ]),
                    mock.patch.object(sys, "stderr", err_buf),
                ):
                    rc_bad = feed.main()
                self.assertEqual(rc_bad, 2, bad_body)
                self.assertEqual(json.loads(err_buf.getvalue().strip())["reason"], "corrupt_state_file")

            state_file.write_bytes(b"\xff\xfe\x00bad")
            err_buf = io.StringIO()
            with (
                mock.patch.object(feed.time, "time", return_value=float(day1)),
                mock.patch.object(feed.urllib.request, "urlopen", side_effect=AssertionError("must not call network")),
                mock.patch.object(sys, "argv", [
                    str(FEED_PATH),
                    "--input-json", str(snap_file),
                    "--state-file", str(state_file),
                    "--max-daily-writes", "900",
                ]),
                mock.patch.object(sys, "stderr", err_buf),
            ):
                rc_utf8 = feed.main()
            self.assertEqual(rc_utf8, 2)
            self.assertEqual(json.loads(err_buf.getvalue().strip())["reason"], "corrupt_state_file")

            # Verify write_state_atomic fsyncs parent directory after replace.
            with mock.patch.object(feed.os, "fsync", wraps=feed.os.fsync) as fsync_spy:
                feed.write_state_atomic(state_file, {"daily_date": d1, "daily_count": 1})
            self.assertGreaterEqual(fsync_spy.call_count, 2)

            # Reserve happens BEFORE POST: on HTTP error, daily_count increments while old delta_hash stays.
            state_file.write_text(
                json.dumps({"delta_hash": "old-hash", "pushed_at": 100, "daily_date": d1, "daily_count": 899}),
                encoding="utf-8",
            )
            seen_before_post: list[int] = []

            def failing_urlopen(req, timeout=10):
                st = json.loads(state_file.read_text(encoding="utf-8"))
                seen_before_post.append(st["daily_count"])
                raise feed.urllib.error.HTTPError(req.full_url, 500, "kv limit", {}, io.BytesIO(b""))

            err_buf = io.StringIO()
            with (
                mock.patch.object(feed.time, "time", return_value=float(day1)),
                mock.patch.dict(feed.os.environ, {
                    "INGEST_HMAC_SECRET": "test-hmac",
                    "CF_ACCESS_CLIENT_ID": "test-id",
                    "CF_ACCESS_CLIENT_SECRET": "test-sec",
                    "KCPALANTIR_INGEST_URL": "http://127.0.0.1:1/unreachable",
                }),
                mock.patch.object(feed.urllib.request, "urlopen", side_effect=failing_urlopen),
                mock.patch.object(sys, "argv", [
                    str(FEED_PATH),
                    "--input-json", str(snap_file),
                    "--state-file", str(state_file),
                    "--max-daily-writes", "900",
                ]),
                mock.patch.object(sys, "stderr", err_buf),
            ):
                rc_fail = feed.main()
            self.assertEqual(rc_fail, 4)
            self.assertEqual(seen_before_post, [900])
            after_fail = json.loads(state_file.read_text(encoding="utf-8"))
            self.assertEqual(after_fail["daily_count"], 900)
            self.assertEqual(after_fail["delta_hash"], "old-hash")
            self.assertEqual(
                json.loads(err_buf.getvalue().strip().splitlines()[0]),
                {"status": "push_failed", "http_status": 500},
            )

            # Concurrent callers at daily_count=899 serialize via flock: EXACTLY 1 POST occurs.
            state_file.write_text(
                json.dumps({"delta_hash": "old-hash", "pushed_at": 100, "daily_date": d1, "daily_count": 899}),
                encoding="utf-8",
            )
            post_calls = 0
            post_lock = threading.Lock()

            class _OkResp:
                status = 200
                def __enter__(self):
                    return self
                def __exit__(self, *a):
                    return False

            def ok_urlopen(req, timeout=10):
                nonlocal post_calls
                time.sleep(0.05)
                with post_lock:
                    post_calls += 1
                return _OkResp()

            results: list[int] = []
            def invoke():
                out_b = io.StringIO()
                with mock.patch.object(sys, "stdout", out_b):
                    results.append(feed.main())

            with (
                mock.patch.object(feed.time, "time", return_value=float(day1)),
                mock.patch.dict(feed.os.environ, {
                    "INGEST_HMAC_SECRET": "test-hmac",
                    "CF_ACCESS_CLIENT_ID": "test-id",
                    "CF_ACCESS_CLIENT_SECRET": "test-sec",
                    "KCPALANTIR_INGEST_URL": "http://127.0.0.1:1/unreachable",
                }),
                mock.patch.object(feed.urllib.request, "urlopen", side_effect=ok_urlopen),
                mock.patch.object(sys, "argv", [
                    str(FEED_PATH),
                    "--input-json", str(snap_file),
                    "--state-file", str(state_file),
                    "--max-daily-writes", "900",
                ]),
            ):
                t1 = threading.Thread(target=invoke)
                t2 = threading.Thread(target=invoke)
                t1.start()
                t2.start()
                t1.join(timeout=5)
                t2.join(timeout=5)
            self.assertEqual(sorted(results), [0, 0])
            self.assertEqual(post_calls, 1)
            final_st = json.loads(state_file.read_text(encoding="utf-8"))
            self.assertEqual(final_st["daily_count"], 900)
            self.assertEqual(final_st["daily_date"], d1)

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
            "object_counts": {"intent": 1, "unit": 1, "merge": 1, "review": 1, "install": 1, "run": 1, "check_run": 1, "finding": 1, "hold": 1},
            "action_log_1h": {"total": 10, "refused": 0, "req_reused": 0, "record_check_run": 1, "elapsed_ms_populated": 5, "p95_ms": 10.0},
            "action_log_6h": {"total": 100, "refused": 0, "req_reused": 0, "record_check_run": 20},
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
