#!/usr/bin/env python3
"""Offline unit tests for backend.json fail-closed handling in scripts/ap-store-archive."""
import gzip
import json
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
ARCHIVE_BIN = REPO_ROOT / "scripts" / "ap-store-archive"
ONT_SCHEMA_SQL = REPO_ROOT / "engine" / "crates" / "ont-sql" / "schema.sql"
NOW = 1_765_000_000
DAY = 86_400


def create_minimal_store(path: Path) -> None:
    con = sqlite3.connect(str(path))
    try:
        con.executescript(ONT_SCHEMA_SQL.read_text(encoding="utf-8"))
        con.execute(
            "INSERT INTO schema_installs(version, sha256, bytes, installed_at) VALUES (1, ?, ?, ?)",
            ("0" * 64, b"{}", NOW - 200 * DAY),
        )
        con.commit()
    finally:
        con.close()


def run_archive(args: list[str]) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, "-I", "-B", str(ARCHIVE_BIN), *args],
        capture_output=True,
        text=True,
        check=False,
    )


class StoreArchiveBackendMarkerTest(unittest.TestCase):
    def _pg_marker(self) -> str:
        return json.dumps(
            {
                "backend": "postgresql",
                "socket_dir": "/run/ap-pg/socket",
                "port": 5432,
                "database": "work",
                "user": "ont_engine",
                "domains": [{"name": "work", "pg_schema": "work"}],
            }
        )

    def test_pg_domain_refuses_fail_closed_even_when_sqlite_file_exists_or_absent(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            out_dir = root / "archive"
            (store_dir / "backend.json").write_text(self._pg_marker(), encoding="utf-8")
            work_db = store_dir / "work.sqlite"
            create_minimal_store(work_db)
            before_bytes = work_db.read_bytes()

            # Existing frozen SQLite file: refused before open/archive/vacuum.
            proc = run_archive(["--store", str(work_db), "--out", str(out_dir), "--now", str(NOW)])
            self.assertEqual(proc.returncode, 2, proc.stdout + proc.stderr)
            reply = json.loads(proc.stdout)
            self.assertEqual(reply["status"], "refused")
            self.assertEqual(reply["code"], "pg_backend_uses_pg_dump")
            self.assertEqual(work_db.read_bytes(), before_bytes)
            self.assertFalse(out_dir.exists())

            # Missing SQLite file on a PG domain still reports pg_backend_uses_pg_dump (not store_not_found).
            work_db.unlink()
            proc = run_archive(["--store", str(work_db), "--out", str(out_dir), "--now", str(NOW)])
            self.assertEqual(proc.returncode, 2, proc.stdout + proc.stderr)
            self.assertEqual(json.loads(proc.stdout)["code"], "pg_backend_uses_pg_dump")

    def test_sqlite_domain_not_in_pg_marker_still_archives(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            out_dir = root / "archive"
            (store_dir / "backend.json").write_text(self._pg_marker(), encoding="utf-8")
            academy_db = store_dir / "academy_read.sqlite"
            create_minimal_store(academy_db)

            proc = run_archive(["--store", str(academy_db), "--out", str(out_dir), "--now", str(NOW)])
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            reply = json.loads(proc.stdout)
            self.assertEqual(reply["status"], "ok")
            self.assertEqual(reply["domain"], "academy_read")

    def test_sqlite_marker_and_absent_marker_archive_normally(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            out_dir = root / "archive"
            work_db = store_dir / "work.sqlite"
            create_minimal_store(work_db)

            # No marker
            proc = run_archive(["--store", str(work_db), "--out", str(out_dir), "--now", str(NOW)])
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertEqual(json.loads(proc.stdout)["status"], "ok")

            # Explicit sqlite marker
            (store_dir / "backend.json").write_text('{"backend":"sqlite"}', encoding="utf-8")
            proc = run_archive(["--store", str(work_db), "--out", str(out_dir), "--now", str(NOW + 1)])
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertEqual(json.loads(proc.stdout)["status"], "ok")

    def test_invalid_and_symlink_marker_fail_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            out_dir = root / "archive"
            work_db = store_dir / "work.sqlite"
            create_minimal_store(work_db)
            marker_path = store_dir / "backend.json"

            trailing_nl_marker = json.dumps(
                {
                    "backend": "postgresql",
                    "socket_dir": "/run/ap-pg/socket",
                    "port": 5432,
                    "database": "work",
                    "user": "ont_engine",
                    "domains": [{"name": "work\n", "pg_schema": "work"}],
                }
            )
            for bad in ('{bad', '{"backend":"sqlite","x":1}', '{"backend":"sqlite","backend":"sqlite"}', trailing_nl_marker):
                marker_path.write_text(bad, encoding="utf-8")
                proc = run_archive(["--store", str(work_db), "--out", str(out_dir), "--now", str(NOW)])
                self.assertEqual(proc.returncode, 2, bad)
                self.assertEqual(json.loads(proc.stdout)["code"], "backend_marker_invalid")

            target = root / "target.json"
            target.write_text('{"backend":"sqlite"}', encoding="utf-8")
            marker_path.unlink()
            marker_path.symlink_to(target)
            proc = run_archive(["--store", str(work_db), "--out", str(out_dir), "--now", str(NOW)])
            self.assertEqual(proc.returncode, 2)
            self.assertEqual(json.loads(proc.stdout)["code"], "store_path_is_symlink")
            self.assertFalse(out_dir.exists())

    def test_read_still_works_with_pg_marker(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out_dir = root / "archive"
            out_dir.mkdir()
            row = json.dumps({"sequence": 7, "type": "item", "key": "k-7"}, sort_keys=True, separators=(",", ":")) + "\n"
            gz_path = out_dir / "work-archive-20261201T000000Z.history.jsonl.gz"
            with gzip.open(gz_path, "wt", encoding="utf-8") as gz:
                gz.write(row)
            proc = run_archive(["--read", "history:7", "--out", str(out_dir)])
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertEqual(proc.stdout, row)


if __name__ == "__main__":
    unittest.main()
