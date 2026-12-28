#!/usr/bin/env python3
"""Offline unit tests for PG-aware scripts/ap-storage-check and served corpus release vectors."""
import json
import os
import socket
import sqlite3
import struct
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
CHECK_BIN = REPO_ROOT / "scripts" / "ap-storage-check"
DUMP_TIMER = REPO_ROOT / "deploy" / "ap-pg-dump.timer"
ONT_SCHEMA_SQL = REPO_ROOT / "engine" / "crates" / "ont-sql" / "schema.sql"
RELEASE_ID = "113a5a0fa12d5a4f"


def make_fake_ont(path: Path, describe_bytes: int = 100) -> Path:
    index = {
        "status": "ok",
        "schema": {"work": {"version": 1}},
        "result": {
            "form": "index",
            "domains": [{"domain": "work", "whole_bytes": describe_bytes}],
            "whole_bytes": describe_bytes,
            "continuation": None,
            "object_types": [],
        },
    }
    line = json.dumps(index) + "\n"
    path.write_text(
        f"#!/usr/bin/env python3\nimport sys\nsys.stdin.read()\nsys.stdout.write({line!r})\n",
        encoding="utf-8",
    )
    path.chmod(0o755)
    return path


def create_sqlite_domain(db_path: Path, heads_count: int = 1) -> None:
    con = sqlite3.connect(str(db_path))
    try:
        con.executescript(ONT_SCHEMA_SQL.read_text(encoding="utf-8"))
        con.execute("PRAGMA foreign_keys = ON")
        con.execute(
            "INSERT INTO schema_installs(version, sha256, bytes, installed_at) VALUES (1, ?, ?, 1760000000)",
            ("0" * 64, b"{}"),
        )
        for i in range(1, heads_count + 1):
            con.execute(
                """
                INSERT INTO history(
                    sequence, type, key, revision, source_revision, observed_at, fresh_until,
                    change, supersedes, coverage, fields, lineage, ingested_at, schema_version
                ) VALUES (?, 'item', ?, 'r1', 's1', 1760000000, 1760086400, 'initial', NULL, 'complete',
                          '{"status":{"value":"open"}}', '{}', 1760000000, 1)
                """,
                (i, f"k-{i}"),
            )
            con.execute(
                "INSERT INTO heads(type, key, fields, revision, sequence, scope, retracted) "
                "VALUES ('item', ?, '{\"status\":{\"value\":\"open\"}}', 'r1', ?, '{}', 0)",
                (f"k-{i}", i),
            )
        con.commit()
    finally:
        con.close()


def create_vectors_index(db_path: Path, chunks: int = 3) -> None:
    db_path.parent.mkdir(parents=True, exist_ok=True)
    con = sqlite3.connect(str(db_path))
    try:
        con.execute("CREATE TABLE chunks(id INTEGER PRIMARY KEY, text TEXT)")
        con.executemany("INSERT INTO chunks(text) VALUES (?)", [(f"c{i}",) for i in range(chunks)])
        con.commit()
    finally:
        con.close()


def _pg_msg(tag: bytes, body: bytes) -> bytes:
    return tag + struct.pack("!i", len(body) + 4) + body


def _recv_exact(conn: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk:
            raise EOFError("closed")
        buf.extend(chunk)
    return bytes(buf)


class FakePgUnixServer:
    """Minimal PostgreSQL v3 Unix-socket server for peer-auth unit tests."""

    def __init__(self, sock_dir: Path, port: int, *, auth_method: int = 0, rows=None, error_code: str | None = None):
        self.sock_dir = sock_dir
        self.port = port
        self.sock_path = sock_dir / f".s.PGSQL.{port}"
        self.auth_method = auth_method
        self.rows = rows
        self.error_code = error_code
        self.queries: list[str] = []
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(str(self.sock_path))
        self._srv.listen(4)
        self._srv.settimeout(0.1)
        self._thread = threading.Thread(target=self._serve, daemon=True)

    def __enter__(self):
        self._thread.start()
        return self

    def __exit__(self, *_):
        self._stop.set()
        self._thread.join(timeout=2.0)
        self._srv.close()
        self.sock_path.unlink(missing_ok=True)

    def _serve(self):
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            with conn:
                conn.settimeout(2.0)
                try:
                    self._handle(conn)
                except (OSError, EOFError, struct.error):
                    pass

    def _handle(self, conn: socket.socket):
        # StartupMessage: length(4) + protocol(4) + params
        (length,) = struct.unpack("!i", _recv_exact(conn, 4))
        _recv_exact(conn, length - 4)
        conn.sendall(_pg_msg(b"R", struct.pack("!i", self.auth_method)))
        if self.auth_method != 0:
            return
        conn.sendall(_pg_msg(b"Z", b"I"))
        while True:
            tag = _recv_exact(conn, 1)
            (qlen,) = struct.unpack("!i", _recv_exact(conn, 4))
            body = _recv_exact(conn, qlen - 4)
            if tag == b"X":
                return
            if tag == b"Q":
                sql = body.rstrip(b"\0").decode("utf-8", "replace")
                self.queries.append(sql)
                if self.error_code is not None:
                    err = b"SERROR\0C" + self.error_code.encode("ascii") + b"\0Msecret-must-not-leak\0\0"
                    conn.sendall(_pg_msg(b"E", err))
                    conn.sendall(_pg_msg(b"Z", b"I"))
                    continue
                for row in (self.rows or []):
                    payload = bytearray(struct.pack("!h", len(row)))
                    for val in row:
                        enc = str(val).encode("utf-8")
                        payload.extend(struct.pack("!i", len(enc)))
                        payload.extend(enc)
                    conn.sendall(_pg_msg(b"D", bytes(payload)))
                conn.sendall(_pg_msg(b"C", b"SELECT 1\0"))
                conn.sendall(_pg_msg(b"Z", b"I"))


def run_check(extra_args: list[str], env: dict[str, str]) -> subprocess.CompletedProcess:
    # A fake free size, so that the result does not depend on the disk of the host that runs the test.
    if "--root-free-bytes" not in extra_args:
        extra_args = [*extra_args, "--root-free-bytes", str(40 * 1024**3)]
    return subprocess.run(
        [sys.executable, "-I", "-B", str(CHECK_BIN), *extra_args],
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )


class StorageCheckPgAndVectorsTest(unittest.TestCase):
    def setUp(self):
        import datetime as _dt
        self._hook_tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._hook_tmp.cleanup)
        hroot = Path(self._hook_tmp.name)
        arch = hroot / "archive"
        arch.mkdir(mode=0o700)
        cfg = hroot / "backup.json"
        cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:enc"}), encoding="utf-8")
        obs = _dt.datetime.now(_dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        (arch / "hook-last.json").write_text(
            json.dumps({
                "schema_version": 1,
                "cycle_id": "hk-test",
                "observed_at": obs,
                "status": "ok",
                "remote_ok": True,
                "consecutive_degraded_cycles": 0,
                "skip_reason": None,
            }),
            encoding="utf-8",
        )
        self.base_env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": "/nonexistent",
            "AP_BACKUP_CONFIG": str(cfg),
            "AP_ARCHIVE_STATE": str(arch),
        }

    def test_pg_marker_measures_pg_skips_frozen_sqlite_and_keeps_mixed_domains(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            sock_dir = root / "pgsock"
            sock_dir.mkdir()
            releases_dir = root / "releases"
            releases_dir.mkdir()
            fake_ont = make_fake_ont(root / "ont-bin")

            # Frozen work.sqlite exists on disk, but backend.json moves work to PG; academy_read stays SQLite.
            create_sqlite_domain(store_dir / "work.sqlite", heads_count=99)
            create_sqlite_domain(store_dir / "academy_read.sqlite", heads_count=2)

            marker = {
                "backend": "postgresql",
                "socket_dir": str(sock_dir),
                "port": 5432,
                "database": "work",
                "user": "ont_engine",
                "domains": [{"name": "work", "pg_schema": "work"}],
            }
            (store_dir / "backend.json").write_text(json.dumps(marker), encoding="utf-8")

            # Served release index has 42 chunks.
            create_vectors_index(releases_dir / RELEASE_ID / "index.sqlite", chunks=42)
            (releases_dir / "current.json").write_text(
                json.dumps({"release_id": RELEASE_ID, "previous": None, "switched_at": "2026-12-16T00:00:00Z"}),
                encoding="utf-8",
            )

            # Fake PG returns: db_bytes, schema_bytes, heads, active_heads, history, action_log, idx_ont
            pg_row = [12_000_000, 10_485_760, 15, 12, 30, 8, 7]
            with FakePgUnixServer(sock_dir, 5432, rows=[pg_row]) as srv:
                proc = run_check(
                    [
                        "--store-dir", str(store_dir),
                        "--corpus-releases-dir", str(releases_dir),
                        "--ont", str(fake_ont),
                        "--max-heads", "100",
                    ],
                    self.base_env,
                )
                self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
                self.assertEqual(len(srv.queries), 1)
                self.assertIn("relkind IN ('r', 'm')", srv.queries[0])
                self.assertIn('"work"."heads"', srv.queries[0])
                self.assertIn("NOT retracted", srv.queries[0])
                self.assertNotIn("retracted = 0", srv.queries[0])

            data = json.loads(proc.stdout)
            self.assertEqual(data["status"], "ok")
            self.assertEqual(data["backend"], "mixed")
            self.assertEqual(data["measurement_failed"], [])
            by_domain = {d["domain"]: d for d in data["domains"]}
            self.assertEqual(set(by_domain), {"academy_read", "work"})
            self.assertEqual(by_domain["work"]["backend"], "pg")
            self.assertEqual(by_domain["work"]["heads_count"], 15)
            self.assertEqual(by_domain["work"]["active_heads_count"], 12)
            self.assertEqual(by_domain["work"]["size_bytes"], 10_485_760)
            self.assertEqual(by_domain["work"]["pg_database_bytes"], 12_000_000)
            self.assertEqual(by_domain["academy_read"]["backend"], "sqlite")
            self.assertEqual(by_domain["academy_read"]["heads_count"], 2)
            # Total heads = 15 (PG) + 2 (SQLite), NOT 99 from frozen work.sqlite!
            self.assertEqual(data["totals"]["heads"], 17)
            self.assertEqual(data["vectors"]["source"], "corpus_release")
            self.assertEqual(data["vectors"]["release_id"], RELEASE_ID)
            self.assertTrue(data["vectors"]["present"])
            self.assertIsNone(data["vectors"]["reason"])
            self.assertEqual(data["vectors"]["vector_chunks"], 42)
            self.assertEqual(data["totals"]["vector_chunks"], 42)

    def test_pg_only_missing_sqlite_file_does_not_crash_and_fires_triggers(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            sock_dir = root / "pgsock"
            sock_dir.mkdir()
            releases_dir = root / "releases"
            releases_dir.mkdir()
            fake_ont = make_fake_ont(root / "ont-bin")
            (store_dir / "backend.json").write_text(
                json.dumps(
                    {
                        "backend": "postgresql",
                        "socket_dir": str(sock_dir),
                        "port": 5432,
                        "database": "work",
                        "user": "ont_engine",
                        "domains": [{"name": "work", "pg_schema": "work"}],
                    }
                ),
                encoding="utf-8",
            )
            pg_row = [600 * 1024 * 1024, 520 * 1024 * 1024, 55_000, 50_000, 100_000, 20_000, 180]
            with FakePgUnixServer(sock_dir, 5432, rows=[pg_row]):
                proc = run_check(
                    [
                        "--store-dir", str(store_dir),
                        "--corpus-releases-dir", str(releases_dir),
                        "--ont", str(fake_ont),
                        "--root-free-bytes", str(int(30.9 * 1024 * 1024 * 1024)),
                        "--fail-on-measurement-failure",
                    ],
                    self.base_env,
                )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            data = json.loads(proc.stdout)
            self.assertEqual(data["backend"], "pg")
            self.assertEqual(data["status"], "warn")
            self.assertEqual(data["measurement_failed"], [])
            # Retired 500 MiB db_mib trigger must NOT fire by default on 520 MiB local PG17.
            self.assertEqual({t["metric"] for t in data["stage3_triggers"]}, {"heads"})
            self.assertEqual(data["root_free_gib"], 30.9)
            self.assertFalse(data["vectors"]["present"])
            self.assertEqual(data["vectors"]["reason"], "current_json_missing")
            self.assertIsNone(data["vectors"]["path"])

    def test_520mib_pg17_with_free_root_has_zero_cloud_sql_alerts(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            sock_dir = root / "pgsock"
            sock_dir.mkdir()
            releases_dir = root / "releases"
            releases_dir.mkdir()
            fake_ont = make_fake_ont(root / "ont-bin", describe_bytes=120_000)
            (store_dir / "backend.json").write_text(
                json.dumps(
                    {
                        "backend": "postgresql",
                        "socket_dir": str(sock_dir),
                        "port": 5432,
                        "database": "work",
                        "user": "ont_engine",
                        "domains": [{"name": "work", "pg_schema": "work"}],
                    }
                ),
                encoding="utf-8",
            )
            pg_row = [600 * 1024 * 1024, 520 * 1024 * 1024, 10_000, 9_000, 20_000, 5_000, 120]
            with FakePgUnixServer(sock_dir, 5432, rows=[pg_row]):
                proc = run_check(
                    [
                        "--store-dir", str(store_dir),
                        "--corpus-releases-dir", str(releases_dir),
                        "--ont", str(fake_ont),
                        "--root-free-bytes", str(int(30.9 * 1024 * 1024 * 1024)),
                        "--fail-on-measurement-failure",
                    ],
                    self.base_env,
                )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            data = json.loads(proc.stdout)
            self.assertEqual(data["status"], "ok")
            self.assertEqual(data["stage3_triggers"], [])
            self.assertEqual(data["measurement_failed"], [])
            self.assertEqual(data["root_free_gib"], 30.9)
            self.assertEqual(data["describe"]["describe_bytes"], data["describe"]["describe_answer_bytes"])
            self.assertLess(data["describe"]["describe_bytes"], 1_000)
            self.assertEqual(data["latency_p95"]["reason"], "telemetry_missing")
            self.assertEqual(data["unknown_metrics"][0]["metric"], "latency_p95")
            self.assertEqual(data["unknown_metrics"][0]["reason"], "telemetry_missing")

    def test_mf11_telemetry_missing_does_not_suppress_root_free_critical(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            releases_dir = root / "releases"
            releases_dir.mkdir()
            fake_ont = make_fake_ont(root / "ont-bin", describe_bytes=120_000)
            samples_file = root / "latency.json"
            samples_file.write_text(json.dumps({"samples_ms": [120, 180, 210, 190, 150]}), encoding="utf-8")
            proc = run_check(
                [
                    "--store-dir", str(store_dir),
                    "--corpus-releases-dir", str(releases_dir),
                    "--ont", str(fake_ont),
                    "--root-free-bytes", str(int(12.4 * 1024 * 1024 * 1024)),
                    "--latency-samples-file", str(samples_file),
                    "--fail-on-measurement-failure",
                ],
                self.base_env,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            data = json.loads(proc.stdout)
            self.assertEqual(data["status"], "warn")
            self.assertEqual(data["measurement_failed"], [])
            self.assertEqual(
                [t["metric"] for t in data["stage3_triggers"]],
                ["root_free_gib_critical"],
            )
            self.assertEqual(data["latency_p95"]["status"], "unknown")
            self.assertEqual(data["latency_p95"]["reason"], "telemetry_missing")
            self.assertEqual(data["latency_p95"]["samples"], 5)
            self.assertEqual(data["unknown_metrics"][0]["reason"], "telemetry_missing")

    def test_latency_p95_triggers_when_enough_samples(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            releases_dir = root / "releases"
            releases_dir.mkdir()
            fake_ont = make_fake_ont(root / "ont-bin", describe_bytes=120_000)
            samples_file = root / "latency.json"
            samples = [100.0] * 18 + [550.0, 620.0]
            samples_file.write_text(json.dumps(samples), encoding="utf-8")
            proc = run_check(
                [
                    "--store-dir", str(store_dir),
                    "--corpus-releases-dir", str(releases_dir),
                    "--ont", str(fake_ont),
                    "--root-free-bytes", str(int(30.9 * 1024 * 1024 * 1024)),
                    "--latency-samples-file", str(samples_file),
                ],
                self.base_env,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            data = json.loads(proc.stdout)
            self.assertEqual(data["status"], "warn")
            self.assertEqual(data["unknown_metrics"], [])
            self.assertEqual(data["latency_p95"]["status"], "breach")
            self.assertEqual(data["latency_p95"]["p95_ms"], 550.0)
            self.assertEqual([t["metric"] for t in data["stage3_triggers"]], ["latency_p95_ms"])

    def test_pg_errors_and_invalid_markers_report_measurement_failed_without_secrets(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            sock_dir = root / "pgsock"
            sock_dir.mkdir()
            releases_dir = root / "releases"
            releases_dir.mkdir()
            fake_ont = make_fake_ont(root / "ont-bin")
            marker_path = store_dir / "backend.json"
            marker = {
                "backend": "postgresql",
                "socket_dir": str(sock_dir),
                "port": 5432,
                "database": "work",
                "user": "ont_engine",
                "domains": [{"name": "work", "pg_schema": "work"}],
            }
            marker_path.write_text(json.dumps(marker), encoding="utf-8")

            # 1. PG query error leaks only SQLSTATE, never error message text.
            with FakePgUnixServer(sock_dir, 5432, error_code="42P01"):
                proc = run_check(
                    [
                        "--store-dir", str(store_dir),
                        "--corpus-releases-dir", str(releases_dir),
                        "--ont", str(fake_ont),
                        "--fail-on-measurement-failure",
                    ],
                    self.base_env,
                )
            self.assertEqual(proc.returncode, 1)
            self.assertNotIn("secret-must-not-leak", proc.stdout)
            data = json.loads(proc.stdout)
            self.assertEqual(data["measurement_failed"], [{"metric": "pg_domain", "target": "work", "cause": "sqlstate_42P01"}])

            # 2. Non-peer auth refused cleanly.
            with FakePgUnixServer(sock_dir, 5432, auth_method=10):
                proc = run_check(
                    [
                        "--store-dir", str(store_dir),
                        "--corpus-releases-dir", str(releases_dir),
                        "--ont", str(fake_ont),
                        "--fail-on-measurement-failure",
                    ],
                    self.base_env,
                )
            self.assertEqual(proc.returncode, 1)
            data = json.loads(proc.stdout)
            self.assertEqual(data["measurement_failed"][0]["cause"], "auth_not_peer")

            # 3. Invalid marker (duplicate key / extra key / trailing newline in schema name / symlink).
            for label, bad_text in [
                ("dup", '{"backend":"sqlite","backend":"sqlite"}'),
                ("extra", '{"backend":"sqlite","extra":"secret-val"}'),
                (
                    "trailing_nl_schema",
                    json.dumps(
                        {
                            "backend": "postgresql",
                            "socket_dir": str(sock_dir),
                            "port": 5432,
                            "database": "work",
                            "user": "ont_engine",
                            "domains": [{"name": "work", "pg_schema": "work\n"}],
                        }
                    ),
                ),
            ]:
                marker_path.write_text(bad_text, encoding="utf-8")
                proc = run_check(
                    [
                        "--store-dir", str(store_dir),
                        "--corpus-releases-dir", str(releases_dir),
                        "--ont", str(fake_ont),
                        "--fail-on-measurement-failure",
                    ],
                    self.base_env,
                )
                self.assertEqual(proc.returncode, 1, label)
                self.assertNotIn("secret-val", proc.stdout)
                data = json.loads(proc.stdout)
                self.assertEqual(data["backend"], "invalid")
                self.assertEqual(data["measurement_failed"][0]["metric"], "backend_marker")
                self.assertEqual(data["measurement_failed"][0]["cause"], "backend_marker_invalid")

            target = root / "real.json"
            target.write_text('{"backend":"sqlite"}', encoding="utf-8")
            marker_path.unlink()
            marker_path.symlink_to(target)
            proc = run_check(
                [
                    "--store-dir", str(store_dir),
                    "--corpus-releases-dir", str(releases_dir),
                    "--ont", str(fake_ont),
                    "--fail-on-measurement-failure",
                ],
                self.base_env,
            )
            self.assertEqual(proc.returncode, 1)
            self.assertEqual(json.loads(proc.stdout)["measurement_failed"][0]["cause"], "store_path_is_symlink")

    def test_corpus_release_vector_fallbacks_never_read_stale_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            releases_dir = root / "releases"
            releases_dir.mkdir()
            fake_ont = make_fake_ont(root / "ont-bin")

            # Invalid release_id -> present False, explicit reason.
            (releases_dir / "current.json").write_text('{"release_id":"../escape"}', encoding="utf-8")
            proc = run_check(
                ["--store-dir", str(store_dir), "--corpus-releases-dir", str(releases_dir), "--ont", str(fake_ont)],
                self.base_env,
            )
            data = json.loads(proc.stdout)
            self.assertFalse(data["vectors"]["present"])
            self.assertEqual(data["vectors"]["source"], "corpus_release")
            self.assertEqual(data["vectors"]["reason"], "current_json_invalid")
            self.assertIsNone(data["vectors"]["release_id"])

            # Trailing newline in release_id -> rejected cleanly (fullmatch / \Z).
            (releases_dir / "current.json").write_text(json.dumps({"release_id": RELEASE_ID + "\n"}), encoding="utf-8")
            proc = run_check(
                ["--store-dir", str(store_dir), "--corpus-releases-dir", str(releases_dir), "--ont", str(fake_ont)],
                self.base_env,
            )
            data = json.loads(proc.stdout)
            self.assertFalse(data["vectors"]["present"])
            self.assertEqual(data["vectors"]["reason"], "current_json_invalid")
            self.assertIsNone(data["vectors"]["release_id"])

            # Valid release_id but missing index.sqlite -> explicit reason and release_id kept.
            (releases_dir / "current.json").write_text(json.dumps({"release_id": RELEASE_ID}), encoding="utf-8")
            proc = run_check(
                ["--store-dir", str(store_dir), "--corpus-releases-dir", str(releases_dir), "--ont", str(fake_ont)],
                self.base_env,
            )
            data = json.loads(proc.stdout)
            self.assertFalse(data["vectors"]["present"])
            self.assertEqual(data["vectors"]["release_id"], RELEASE_ID)
            self.assertEqual(data["vectors"]["reason"], "release_index_missing")

            # Symlinked index.sqlite -> rejected cleanly.
            real_idx = root / "real.sqlite"
            create_vectors_index(real_idx, chunks=5)
            rel_dir = releases_dir / RELEASE_ID
            rel_dir.mkdir()
            (rel_dir / "index.sqlite").symlink_to(real_idx)
            proc = run_check(
                ["--store-dir", str(store_dir), "--corpus-releases-dir", str(releases_dir), "--ont", str(fake_ont)],
                self.base_env,
            )
            data = json.loads(proc.stdout)
            self.assertFalse(data["vectors"]["present"])
            self.assertEqual(data["vectors"]["reason"], "release_index_invalid")

    def test_pg_dump_timer_stays_daily_until_tiered_retention(self):
        lines = DUMP_TIMER.read_text(encoding="utf-8").splitlines()
        self.assertIn("OnCalendar=*-*-* 17:10:15 UTC", lines)
        self.assertFalse(any("*:00,15,30,45" in line for line in lines))
        self.assertIn("Persistent=true", lines)


class _MultiQueryPgServer(FakePgUnixServer):
    """Per-query response FakePgUnixServer so domain and latency queries return distinct results."""

    def __init__(self, sock_dir: Path, port: int, handler):
        super().__init__(sock_dir, port)
        self._handler = handler

    def _handle(self, conn: socket.socket):
        (length,) = struct.unpack("!i", _recv_exact(conn, 4))
        _recv_exact(conn, length - 4)
        conn.sendall(_pg_msg(b"R", struct.pack("!i", 0)))
        conn.sendall(_pg_msg(b"Z", b"I"))
        while True:
            tag = _recv_exact(conn, 1)
            (qlen,) = struct.unpack("!i", _recv_exact(conn, 4))
            body = _recv_exact(conn, qlen - 4)
            if tag == b"X":
                return
            if tag == b"Q":
                sql = body.rstrip(b"\0").decode("utf-8", "replace")
                self.queries.append(sql)
                rows, err_code = self._handler(sql)
                if err_code is not None:
                    err = b"SERROR\0C" + err_code.encode("ascii") + b"\0Msecret\0\0"
                    conn.sendall(_pg_msg(b"E", err))
                else:
                    for row in rows:
                        payload = struct.pack("!h", len(row))
                        for col in row:
                            if col is None:
                                payload += struct.pack("!i", -1)
                            else:
                                raw = str(col).encode("utf-8")
                                payload += struct.pack("!i", len(raw)) + raw
                        conn.sendall(_pg_msg(b"D", payload))
                conn.sendall(_pg_msg(b"Z", b"I"))


class LatencyFromPgTests(unittest.TestCase):
    def setUp(self):
        self.base_env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin")}

    def _make_pg_fixture(self, root: Path):
        store_dir = root / "ont"
        store_dir.mkdir()
        sock_dir = root / "pgsock"
        sock_dir.mkdir()
        releases_dir = root / "releases"
        releases_dir.mkdir()
        fake_ont = make_fake_ont(root / "ont-bin", describe_bytes=120_000)
        (store_dir / "backend.json").write_text(
            json.dumps(
                {
                    "backend": "postgresql",
                    "socket_dir": str(sock_dir),
                    "port": 5432,
                    "database": "corpus",
                    "user": "ont_engine",
                    "domains": [{"name": "work", "pg_schema": "work"}],
                }
            ),
            encoding="utf-8",
        )
        return store_dir, sock_dir, releases_dir, fake_ont

    def test_service_unit_and_program_agree_on_latency_from_pg(self):
        import shlex
        unit_text = (REPO_ROOT / "deploy" / "ap-storage-check.service").read_text(encoding="utf-8")
        exec_line = next(ln.split("=", 1)[1].strip() for ln in unit_text.splitlines() if ln.startswith("ExecStart="))
        argv = shlex.split(exec_line)
        self.assertIn("--latency-from-pg", argv, f"service unit missing --latency-from-pg: {exec_line}")
        idx = argv.index("--latency-from-pg")
        self.assertEqual(argv[idx + 1], "work")
        help_proc = subprocess.run(
            [sys.executable, "-I", "-B", str(CHECK_BIN), "--help"],
            capture_output=True, text=True, check=True,
        )
        self.assertIn("--latency-from-pg", help_proc.stdout)

    def test_latency_from_pg_computes_p95_and_counts_refused_and_timed_out(self):
        domain_row = [600 * 1024 * 1024, 520 * 1024 * 1024, 10_000, 9_000, 20_000, 5_000, 120]
        latency_rows = (
            [["answered", "", 100]] * 18
            + [["answered", "", 550], ["answered", "", 620]]
            + [["refused", "invalid_parameter", 5], ["refused", "invalid_parameter", 7]]
            + [["refused", "function_step_bound", 5000]]
        )

        def handle(sql: str):
            if "fn_calls" in sql:
                return latency_rows, None
            return [domain_row], None

        with tempfile.TemporaryDirectory() as tmp:
            store_dir, sock_dir, releases_dir, fake_ont = self._make_pg_fixture(Path(tmp))
            with _MultiQueryPgServer(sock_dir, 5432, handle) as srv:
                proc = run_check(
                    [
                        "--store-dir", str(store_dir),
                        "--corpus-releases-dir", str(releases_dir),
                        "--ont", str(fake_ont),
                        "--root-free-bytes", str(int(30.9 * 1024 * 1024 * 1024)),
                        "--latency-from-pg", "work",
                        "--latency-max-rows", "5000",
                        "--latency-window-hours", "24",
                    ],
                    self.base_env,
                )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            data = json.loads(proc.stdout)
            lat_queries = [q for q in srv.queries if "fn_calls" in q]
            self.assertEqual(len(lat_queries), 1)
            self.assertIn("READ ONLY", lat_queries[0])
            self.assertIn("LIMIT 5000", lat_queries[0])
            self.assertIn("statement_timeout", lat_queries[0])
            lat = data["latency_p95"]
            self.assertEqual(lat["status"], "breach")
            self.assertEqual(lat["p95_ms"], 550.0)
            self.assertEqual(lat["samples"], 20)
            self.assertEqual(lat["excluded_refused"], 3)
            self.assertEqual(lat["excluded_timed_out"], 1)
            ans_sql, cnt_sql = lat_queries[0].split("SELECT '__excluded_counts__'", 1)
            self.assertIn("LOWER(COALESCE(code, '')) <> 'function_step_bound'", ans_sql)
            self.assertIn("LOWER(COALESCE(code, '')) = 'function_step_bound'", cnt_sql)
            self.assertIn("answered", lat["coverage"])
            self.assertEqual(data["unknown_metrics"], [])
            self.assertEqual([t["metric"] for t in data["stage3_triggers"]], ["latency_p95_ms"])

    def test_latency_from_pg_under_20_answered_stays_telemetry_missing(self):
        domain_row = [600 * 1024 * 1024, 520 * 1024 * 1024, 10_000, 9_000, 20_000, 5_000, 120]
        latency_rows = [["answered", "", 40]] * 19 + [["refused", "invalid_parameter", 3]] * 5

        def handle(sql: str):
            return (latency_rows, None) if "fn_calls" in sql else ([domain_row], None)

        with tempfile.TemporaryDirectory() as tmp:
            store_dir, sock_dir, releases_dir, fake_ont = self._make_pg_fixture(Path(tmp))
            with _MultiQueryPgServer(sock_dir, 5432, handle):
                proc = run_check(
                    [
                        "--store-dir", str(store_dir),
                        "--corpus-releases-dir", str(releases_dir),
                        "--ont", str(fake_ont),
                        "--root-free-bytes", str(int(30.9 * 1024 * 1024 * 1024)),
                        "--latency-from-pg", "work",
                    ],
                    self.base_env,
                )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            data = json.loads(proc.stdout)
            lat = data["latency_p95"]
            self.assertEqual(lat["status"], "unknown")
            self.assertEqual(lat["reason"], "telemetry_missing")
            self.assertEqual(lat["samples"], 19)
            self.assertEqual(lat["excluded_refused"], 5)
            self.assertEqual(data["unknown_metrics"][0]["metric"], "latency_p95")

    def test_latency_from_pg_query_failure_sets_measurement_failed_never_ok(self):
        domain_row = [600 * 1024 * 1024, 520 * 1024 * 1024, 10_000, 9_000, 20_000, 5_000, 120]

        def handle(sql: str):
            if "fn_calls" in sql:
                return [], "57014"
            return [domain_row], None

        with tempfile.TemporaryDirectory() as tmp:
            store_dir, sock_dir, releases_dir, fake_ont = self._make_pg_fixture(Path(tmp))
            with _MultiQueryPgServer(sock_dir, 5432, handle):
                proc = run_check(
                    [
                        "--store-dir", str(store_dir),
                        "--corpus-releases-dir", str(releases_dir),
                        "--ont", str(fake_ont),
                        "--root-free-bytes", str(int(30.9 * 1024 * 1024 * 1024)),
                        "--latency-from-pg", "work",
                        "--fail-on-measurement-failure",
                    ],
                    self.base_env,
                )
            self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
            data = json.loads(proc.stdout)
            self.assertEqual(data["status"], "warn")
            self.assertNotEqual(data["latency_p95"]["status"], "ok")
            self.assertEqual(data["latency_p95"]["reason"], "measurement_failed")
            self.assertTrue(any(m["metric"] == "latency_p95" for m in data["measurement_failed"]))
            self.assertTrue(any(u["metric"] == "latency_p95" for u in data["unknown_metrics"]))

    def test_latency_from_pg_refused_burst_does_not_mask_answered_p95_breach(self):
        import re

        domain_row = [600 * 1024 * 1024, 520 * 1024 * 1024, 10_000, 9_000, 20_000, 5_000, 120]
        table = (
            [["refused", "invalid_parameter", 5]] * 49
            + [["refused", "function_step_bound", 5000]]
            + [["answered", "", 900]] * 25
        )

        def handle(sql: str):
            if "fn_calls" not in sql:
                return [domain_row], None
            m = re.search(r"LIMIT\s+(\d+)", sql, re.I)
            limit = int(m.group(1)) if m else len(table)
            lim_pos = sql.lower().find("limit")
            ans_pos = sql.find("outcome = 'answered'")
            if ans_pos == -1 or (lim_pos != -1 and ans_pos > lim_pos):
                return table[:limit], None
            ans_sql, cnt_sql = (
                sql.split("SELECT '__excluded_counts__'", 1)
                if "SELECT '__excluded_counts__'" in sql
                else (sql, "")
            )
            out = [
                r
                for r in table
                if r[0] == "answered"
                and "timeout" not in r[1].lower()
                and "timed_out" not in r[1].lower()
                and not ("function_step_bound" in ans_sql and r[1].lower() == "function_step_bound")
            ][:limit]
            if cnt_sql:
                ref_n = sum(1 for r in table if r[0] == "refused")
                to_n = sum(
                    1
                    for r in table
                    if "timeout" in r[1].lower()
                    or "timed_out" in r[1].lower()
                    or ("function_step_bound" in cnt_sql and r[1].lower() == "function_step_bound")
                )
                out.append(["__excluded_counts__", str(ref_n), str(to_n)])
            return out, None

        with tempfile.TemporaryDirectory() as tmp:
            store_dir, sock_dir, releases_dir, fake_ont = self._make_pg_fixture(Path(tmp))
            with _MultiQueryPgServer(sock_dir, 5432, handle):
                proc = run_check(
                    [
                        "--store-dir", str(store_dir),
                        "--corpus-releases-dir", str(releases_dir),
                        "--ont", str(fake_ont),
                        "--root-free-bytes", str(int(30.9 * 1024 * 1024 * 1024)),
                        "--latency-from-pg", "work",
                        "--latency-max-rows", "50",
                        "--latency-window-hours", "24",
                    ],
                    self.base_env,
                )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            data = json.loads(proc.stdout)
            lat = data["latency_p95"]
            self.assertEqual(lat["status"], "breach", lat)
            self.assertEqual(lat["samples"], 25, lat)
            self.assertEqual(lat["p95_ms"], 900.0, lat)
            self.assertEqual(lat["excluded_refused"], 50, lat)
            self.assertEqual(lat["excluded_timed_out"], 1, lat)
            self.assertTrue(any(t["metric"] == "latency_p95_ms" for t in data["stage3_triggers"]), data["stage3_triggers"])

    def test_deploy_readme_unit_table_matches_latency_from_pg(self):
        readme = (REPO_ROOT / "deploy" / "README.md").read_text(encoding="utf-8")
        rows = [ln for ln in readme.splitlines() if ln.startswith("| `ap-storage-check.service` |")]
        self.assertEqual(len(rows), 1, rows)
        self.assertIn("--latency-from-pg work", rows[0])


if __name__ == "__main__":
    unittest.main()
