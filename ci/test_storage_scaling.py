#!/usr/bin/env python3
"""Offline unit tests for Stage 1 storage scaling tools:
- scripts/ap-store-archive (90d cold archive export, checksum verification, --prune --confirm safety)
- scripts/ap-storage-check (read-only telemetry & Stage 3 Cloud SQL trigger firing)
"""
import gzip
import hashlib
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
ARCHIVE_BIN = REPO_ROOT / "scripts" / "ap-store-archive"
CHECK_BIN = REPO_ROOT / "scripts" / "ap-storage-check"
ONT_SCHEMA_SQL = REPO_ROOT / "engine" / "crates" / "ont-sql" / "schema.sql"

NOW = 1_760_000_000
DAY = 86_400


def create_ont_store(db_path: Path) -> None:
    con = sqlite3.connect(str(db_path))
    try:
        con.executescript(ONT_SCHEMA_SQL.read_text(encoding="utf-8"))
        con.execute("PRAGMA journal_mode = WAL")
        con.execute("PRAGMA foreign_keys = ON")
        con.execute(
            """
            INSERT INTO schema_installs(version, sha256, bytes, installed_at)
            VALUES (1, ?, ?, ?)
            """,
            ("0" * 64, b"{}", NOW - 200 * DAY),
        )
        # seq 1: old superseded revision for obj-a (120 days old, NOT referenced by heads)
        con.execute(
            """
            INSERT INTO history(
                sequence, type, key, revision, source_revision, observed_at, fresh_until,
                change, supersedes, coverage, fields, lineage, ingested_at, schema_version
            ) VALUES (
                1, 'item', 'obj-a', 'r1', 's1', ?, ?, 'initial', NULL, 'complete',
                '{"status":{"value":"open"}}', '{}', ?, 1
            )
            """,
            (NOW - 120 * DAY, NOW - 110 * DAY, NOW - 120 * DAY),
        )
        # seq 2: old revision for obj-b (120 days old, STILL referenced by heads!)
        con.execute(
            """
            INSERT INTO history(
                sequence, type, key, revision, source_revision, observed_at, fresh_until,
                change, supersedes, coverage, fields, lineage, ingested_at, schema_version
            ) VALUES (
                2, 'item', 'obj-b', 'r1', 's1', ?, ?, 'initial', NULL, 'complete',
                '{"status":{"value":"pinned"}}', '{}', ?, 1
            )
            """,
            (NOW - 120 * DAY, NOW - 110 * DAY, NOW - 120 * DAY),
        )
        # seq 3: recent revision for obj-a (10 days old, current head)
        con.execute(
            """
            INSERT INTO history(
                sequence, type, key, revision, source_revision, observed_at, fresh_until,
                change, supersedes, coverage, fields, lineage, ingested_at, schema_version
            ) VALUES (
                3, 'item', 'obj-a', 'r2', 's2', ?, ?, 'update', 'r1', 'complete',
                '{"status":{"value":"closed"}}', '{}', ?, 1
            )
            """,
            (NOW - 10 * DAY, NOW + 10 * DAY, NOW - 10 * DAY),
        )
        # heads: obj-a -> seq 3, obj-b -> seq 2
        con.execute(
            """
            INSERT INTO heads(type, key, fields, revision, sequence, scope, retracted)
            VALUES ('item', 'obj-a', '{"status":{"value":"closed"}}', 'r2', 3, '{}', 0)
            """
        )
        con.execute(
            """
            INSERT INTO heads(type, key, fields, revision, sequence, scope, retracted)
            VALUES ('item', 'obj-b', '{"status":{"value":"pinned"}}', 'r1', 2, '{}', 0)
            """
        )
        # Add an automatic expression index to test idx_ont_* counting.
        con.execute(
            """
            CREATE INDEX idx_ont_item_status
            ON heads(json_extract(fields, '$.status.value'))
            WHERE type='item' AND retracted=0
            """
        )
        # Old action_log (120 days old) referencing seq 1 and seq 2
        con.execute(
            """
            INSERT INTO action_log(
                seq, action_id, action_type, domain, schema_domain, schema_version,
                actor, submitted_at, parameters, basis, edits, outcome, code, failed,
                request_id, elapsed_ms, functions
            ) VALUES (
                1, 'act-old', 'create_item', 'work', 'work', 1,
                '{}', ?, '{}', '{}', '[]', 'applied', NULL, NULL, NULL, 5, '[]'
            )
            """,
            (NOW - 120 * DAY,),
        )
        con.execute("INSERT INTO action_edits(action_seq, ordinal, history_sequence) VALUES (1, 0, 1)")
        con.execute("INSERT INTO action_edits(action_seq, ordinal, history_sequence) VALUES (1, 1, 2)")
        # Recent action_log (10 days old) referencing seq 3
        con.execute(
            """
            INSERT INTO action_log(
                seq, action_id, action_type, domain, schema_domain, schema_version,
                actor, submitted_at, parameters, basis, edits, outcome, code, failed,
                request_id, elapsed_ms, functions
            ) VALUES (
                2, 'act-new', 'update_item', 'work', 'work', 1,
                '{}', ?, '{}', '{}', '[]', 'applied', NULL, NULL, NULL, 4, '[]'
            )
            """,
            (NOW - 10 * DAY,),
        )
        con.execute("INSERT INTO action_edits(action_seq, ordinal, history_sequence) VALUES (2, 0, 3)")
        con.commit()
    finally:
        con.close()


def create_vectors_db(db_path: Path, n_chunks: int) -> None:
    con = sqlite3.connect(str(db_path))
    try:
        con.execute("CREATE TABLE chunks (id INTEGER PRIMARY KEY, text TEXT)")
        con.executemany(
            "INSERT INTO chunks(text) VALUES (?)",
            [(f"chunk-{i}",) for i in range(n_chunks)],
        )
        con.commit()
    finally:
        con.close()


class StorageScalingTests(unittest.TestCase):
    def test_archive_export_checksum_and_prune_preserves_heads(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db = root / "work.sqlite"
            out_dir = root / "archives"
            create_ont_store(db)

            # 1. Default mode is export-only (read-only on SQLite).
            proc = subprocess.run(
                [
                    sys.executable,
                    str(ARCHIVE_BIN),
                    "--store",
                    str(db),
                    "--older-than-days",
                    "90",
                    "--out",
                    str(out_dir),
                    "--now",
                    str(NOW),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            res = json.loads(proc.stdout)
            self.assertEqual(res["status"], "ok")
            self.assertEqual(res["mode"], "export_only")
            self.assertTrue(res["checksum_verified"])
            self.assertFalse(res["vacuumed"])
            # Only seq 1 (superseded old history) is archivable; seq 2 is referenced by heads!
            self.assertEqual(res["exported_counts"]["history"], 1)
            self.assertEqual(res["exported_counts"]["action_log"], 1)
            self.assertEqual(res["exported_counts"]["action_edits"], 2)
            self.assertEqual(res["pruned_counts"], {"history": 0, "action_log": 0, "action_edits": 0})

            # Verify .sha256 manifest matches on-disk gzipped JSONL files.
            sha_path = Path(res["files"]["sha256"])
            self.assertTrue(sha_path.is_file())
            for line in sha_path.read_text(encoding="utf-8").splitlines():
                digest, fname = line.split("  ", 1)
                actual = hashlib.sha256((out_dir / fname).read_bytes()).hexdigest()
                self.assertEqual(digest, actual)

            with gzip.open(res["files"]["history"], "rt", encoding="utf-8") as gz:
                exported_hist = [json.loads(line) for line in gz]
            self.assertEqual([r["sequence"] for r in exported_hist], [1])

            # Confirm DB is untouched in export-only mode.
            con = sqlite3.connect(str(db))
            self.assertEqual(con.execute("SELECT COUNT(*) FROM history").fetchone()[0], 3)
            self.assertEqual(con.execute("SELECT COUNT(*) FROM action_log").fetchone()[0], 2)
            con.close()

            # 2. --prune without --confirm is refused (exit 2) and leaves DB untouched.
            refused = subprocess.run(
                [
                    sys.executable,
                    str(ARCHIVE_BIN),
                    "--store",
                    str(db),
                    "--older-than-days",
                    "90",
                    "--out",
                    str(out_dir),
                    "--prune",
                    "--now",
                    str(NOW),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(refused.returncode, 2, refused.stdout + refused.stderr)
            self.assertEqual(json.loads(refused.stdout)["code"], "prune_requires_confirm")

            # 3. --prune --confirm deletes archived rows, preserves all heads, passes FK check, VACUUMs.
            pruned = subprocess.run(
                [
                    sys.executable,
                    str(ARCHIVE_BIN),
                    "--store",
                    str(db),
                    "--older-than-days",
                    "90",
                    "--out",
                    str(out_dir),
                    "--prune",
                    "--confirm",
                    "--now",
                    str(NOW),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(pruned.returncode, 0, pruned.stdout + pruned.stderr)
            pres = json.loads(pruned.stdout)
            self.assertEqual(pres["mode"], "pruned")
            self.assertTrue(pres["vacuumed"])
            self.assertTrue(pres["checksum_verified"])
            self.assertEqual(pres["heads_count_before"], 2)
            self.assertEqual(pres["heads_count_after"], 2)
            self.assertEqual(pres["pruned_counts"]["history"], 1)
            self.assertEqual(pres["pruned_counts"]["action_log"], 1)
            self.assertEqual(pres["pruned_counts"]["action_edits"], 2)

            con = sqlite3.connect(str(db))
            con.execute("PRAGMA foreign_keys = ON")
            self.assertEqual(con.execute("PRAGMA foreign_key_check").fetchall(), [])
            self.assertEqual(
                [r[0] for r in con.execute("SELECT key FROM heads ORDER BY key").fetchall()],
                ["obj-a", "obj-b"],
            )
            # seq 2 (old head's history) and seq 3 (new head's history) must survive!
            self.assertEqual(
                [r[0] for r in con.execute("SELECT sequence FROM history ORDER BY sequence").fetchall()],
                [2, 3],
            )
            self.assertEqual(
                [r[0] for r in con.execute("SELECT seq FROM action_log ORDER BY seq").fetchall()],
                [2],
            )
            con.close()

    def test_storage_check_ok_and_warn_triggers(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            create_ont_store(store_dir / "work.sqlite")
            vectors_db = root / "corpus-vectors.sqlite"
            create_vectors_db(vectors_db, n_chunks=12)

            # 1. Well below default Stage 3 thresholds -> status == "ok"
            ok_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(ok_proc.returncode, 0, ok_proc.stdout + ok_proc.stderr)
            ok_data = json.loads(ok_proc.stdout)
            self.assertEqual(ok_data["status"], "ok")
            self.assertEqual(ok_data["stage3_triggers"], [])
            self.assertEqual(ok_data["totals"]["heads"], 2)
            self.assertEqual(ok_data["totals"]["history"], 3)
            self.assertEqual(ok_data["totals"]["action_log"], 2)
            self.assertEqual(ok_data["totals"]["idx_ont"], 1)
            self.assertEqual(ok_data["totals"]["vector_chunks"], 12)
            self.assertTrue(ok_data["vectors"]["present"])

            # 2. Trigger heads + vector_chunks + db_mib -> status == "warn"
            warn_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--max-heads",
                    "2",
                    "--max-vector-chunks",
                    "10",
                    "--max-db-mib",
                    "0.001",
                    "--fail-on-warn",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(warn_proc.returncode, 1, warn_proc.stdout + warn_proc.stderr)
            warn_data = json.loads(warn_proc.stdout)
            self.assertEqual(warn_data["status"], "warn")
            metrics = {t["metric"] for t in warn_data["stage3_triggers"]}
            self.assertEqual(metrics, {"heads", "db_mib", "vector_chunks"})

            # 3. Missing vectors DB is handled cleanly via env overrides.
            env = dict(os.environ)
            env["AP_ONT_STORE_DIR"] = str(store_dir)
            env["AP_CORPUS_VECTORS_DB"] = str(root / "missing-vectors.sqlite")
            missing_proc = subprocess.run(
                [sys.executable, str(CHECK_BIN)],
                capture_output=True,
                text=True,
                env=env,
                check=False,
            )
            self.assertEqual(missing_proc.returncode, 0, missing_proc.stdout + missing_proc.stderr)
            mdata = json.loads(missing_proc.stdout)
            self.assertEqual(mdata["status"], "ok")
            self.assertFalse(mdata["vectors"]["present"])
            self.assertEqual(mdata["totals"]["vector_chunks"], 0)


if __name__ == "__main__":
    unittest.main()
