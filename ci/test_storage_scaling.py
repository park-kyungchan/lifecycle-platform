#!/usr/bin/env python3
"""Offline unit tests for Stage 1 storage scaling tools:
- scripts/ap-storage-check (read-only telemetry & Stage 3 Cloud SQL trigger firing)
"""
import ast
import json
import os
import sqlite3
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
CHECK_BIN = REPO_ROOT / "scripts" / "ap-storage-check"
# A fake free size, so that the result does not depend on the disk of the host that runs the test.
FAKE_ROOT_FREE_BYTES = str(40 * 1024**3)
STORAGE_CHECK_SERVICE = REPO_ROOT / "deploy" / "ap-storage-check.service"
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
    def setUp(self):
        self._poison_tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._poison_tmp.cleanup)
        poison_root = Path(self._poison_tmp.name)
        poison_bin = poison_root / "poison-bin"
        poison_bin.mkdir()
        self.poison_marker = poison_root / "host-ont-invoked"
        poison_ont = poison_bin / "ont"
        poison_ont.write_text(
            "#!/usr/bin/env python3\n"
            "from pathlib import Path\n"
            f"Path({str(self.poison_marker)!r}).write_text('called')\n"
            "raise SystemExit(99)\n",
            encoding="utf-8",
        )
        poison_ont.chmod(0o755)
        self._orig_path = os.environ.get("PATH")
        poisoned_path = f"{poison_bin}{os.pathsep}{self._orig_path or ''}"
        os.environ["PATH"] = poisoned_path
        self.addCleanup(self._restore_path)
        self.addCleanup(self._assert_no_poison_ont)
        arch = poison_root / "archive"
        arch.mkdir(mode=0o700)
        cfg = poison_root / "backup.json"
        cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:enc"}), encoding="utf-8")
        import datetime as _dt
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
        self.isolated_env = {k: v for k, v in os.environ.items() if k != "INVOCATION_ID"}
        self.isolated_env.update(AP_BACKUP_CONFIG=str(cfg), AP_ARCHIVE_STATE=str(arch))

    def _restore_path(self):
        if self._orig_path is None:
            os.environ.pop("PATH", None)
        else:
            os.environ["PATH"] = self._orig_path

    def _assert_no_poison_ont(self):
        self.assertFalse(
            self.poison_marker.exists(),
            "host/poison PATH ont was invoked instead of explicit --ont",
        )

    def test_storage_check_ok_and_warn_triggers(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            create_ont_store(store_dir / "work.sqlite")
            vectors_db = root / "corpus-vectors.sqlite"
            create_vectors_db(vectors_db, n_chunks=12)

            fake_ont = root / "fake-ont"
            fake_ont.write_text(
                '#!/usr/bin/env python3\nimport sys\nsys.stdin.read()\nsys.stdout.write(\'{"status":"ok"}\\n\')\n',
                encoding="utf-8",
            )
            fake_ont.chmod(0o755)

            # 1. Well below default Stage 3 thresholds -> status == "ok"
            ok_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(fake_ont),
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(ok_proc.returncode, 0, ok_proc.stdout + ok_proc.stderr)
            ok_data = json.loads(ok_proc.stdout)
            self.assertEqual(ok_data["status"], "ok")
            self.assertEqual(ok_data["stage3_triggers"], [])
            self.assertEqual(ok_data["measurement_failed"], [])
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
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(fake_ont),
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
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(warn_proc.returncode, 1, warn_proc.stdout + warn_proc.stderr)
            warn_data = json.loads(warn_proc.stdout)
            self.assertEqual(warn_data["status"], "warn")
            self.assertEqual(warn_data["measurement_failed"], [])
            metrics = {t["metric"] for t in warn_data["stage3_triggers"]}
            self.assertEqual(metrics, {"heads", "db_mib", "vector_chunks"})

            # 2b. Stage 3 trigger only under --fail-on-measurement-failure -> exit 0,
            #     status stays "warn" in stdout and the --record line.
            trigger_record = root / "trigger-only.jsonl"
            trigger_unit_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(fake_ont),
                    "--max-heads",
                    "2",
                    "--record",
                    str(trigger_record),
                    "--fail-on-measurement-failure",
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(
                trigger_unit_proc.returncode,
                0,
                trigger_unit_proc.stdout + trigger_unit_proc.stderr,
            )
            trigger_unit_data = json.loads(trigger_unit_proc.stdout)
            self.assertEqual(trigger_unit_data["status"], "warn")
            self.assertEqual(trigger_unit_data["measurement_failed"], [])
            self.assertEqual(
                [t["metric"] for t in trigger_unit_data["stage3_triggers"]],
                ["heads"],
            )
            rec_lines = trigger_record.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(rec_lines), 1)
            self.assertEqual(json.loads(rec_lines[0])["status"], "warn")
            self.assertEqual(json.loads(rec_lines[0]), trigger_unit_data)

            # 3. Missing vectors DB is handled cleanly via env overrides.
            env = dict(self.isolated_env)
            env["AP_ONT_STORE_DIR"] = str(store_dir)
            env["AP_CORPUS_VECTORS_DB"] = str(root / "missing-vectors.sqlite")
            missing_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--ont",
                    str(fake_ont),
                ],
                capture_output=True,
                text=True,
                env=env,
                check=False,
            )
            self.assertEqual(missing_proc.returncode, 0, missing_proc.stdout + missing_proc.stderr)
            mdata = json.loads(missing_proc.stdout)
            self.assertEqual(mdata["status"], "ok")
            self.assertEqual(mdata["measurement_failed"], [])
            self.assertFalse(mdata["vectors"]["present"])
            self.assertEqual(mdata["totals"]["vector_chunks"], 0)

    def test_storage_check_describe_bytes_and_record(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            create_ont_store(store_dir / "work.sqlite")
            vectors_db = root / "missing-vectors.sqlite"
            record_file = root / "logs" / "storage-check.jsonl"

            fake_ont = root / "fake-ont"
            stdin_capture = root / "ont-stdin.txt"
            argv_capture = root / "ont-argv.txt"
            prefix = '{"status":"ok","result":{"domains":["work"]}}'
            payload = prefix + (" " * (100 - len(prefix) - 1)) + "\n"
            self.assertEqual(len(payload.encode("utf-8")), 100)
            fake_ont.write_text(
                "#!/usr/bin/env python3\n"
                "import sys\n"
                f"open({str(argv_capture)!r}, 'w').write(' '.join(sys.argv[1:]))\n"
                f"open({str(stdin_capture)!r}, 'w').write(sys.stdin.read())\n"
                f"sys.stdout.write({payload!r})\n",
                encoding="utf-8",
            )
            fake_ont.chmod(0o755)

            # 1. Below threshold without --record -> ok, no file written.
            ok_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(fake_ont),
                    "--max-describe-bytes",
                    "101",
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(ok_proc.returncode, 0, ok_proc.stdout + ok_proc.stderr)
            ok_data = json.loads(ok_proc.stdout)
            self.assertEqual(ok_data["status"], "ok")
            self.assertEqual(ok_data["stage3_triggers"], [])
            self.assertEqual(ok_data["measurement_failed"], [])
            self.assertEqual(ok_data["totals"]["describe_bytes"], 100)
            # An answer that is no index (an engine before the bound) is whole: its own bytes.
            self.assertEqual(ok_data["describe"], {"describe_bytes": 100, "describe_answer_bytes": 100, "cause": None})
            self.assertEqual(ok_data["thresholds"]["describe_bytes"], 101)
            self.assertEqual(argv_capture.read_text(encoding="utf-8"), f"--sql-store {store_dir} describe")
            self.assertEqual(stdin_capture.read_text(encoding="utf-8"), "{}")
            self.assertFalse(record_file.exists())

            # 2. At threshold + --record -> warn (exit 1 with --fail-on-warn), creates 0644 JSONL line.
            warn_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(fake_ont),
                    "--max-describe-bytes",
                    "100",
                    "--record",
                    str(record_file),
                    "--fail-on-warn",
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(warn_proc.returncode, 1, warn_proc.stdout + warn_proc.stderr)
            warn_data = json.loads(warn_proc.stdout)
            self.assertEqual(warn_data["status"], "warn")
            self.assertEqual(warn_data["measurement_failed"], [])
            self.assertEqual(
                warn_data["stage3_triggers"],
                [
                    {
                        "metric": "describe_bytes",
                        "target": "all_domains",
                        "value": 100,
                        "threshold": 100,
                    }
                ],
            )
            self.assertTrue(record_file.is_file())
            self.assertEqual(stat.S_IMODE(record_file.stat().st_mode), 0o644)
            lines1 = record_file.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(lines1), 1)
            self.assertEqual(json.loads(lines1[0]), warn_data)

            # 3. Real ont refusal (JSON on stdout, empty stderr, exit 2) -> status is "warn"
            #    with measurement_failed taking only "code" (never path or trust_limit),
            #    --fail-on-measurement-failure exits 1, and --record appends 2nd line keeping 1st.
            refusal_json = json.dumps(
                {
                    "code": "store_not_found",
                    "path": "/tmp/secret-store-path-never-copy",
                    "status": "refused",
                    "trust_limit": "OS-account principal only",
                }
            )
            failing_ont = root / "fail-ont"
            failing_ont.write_text(
                "#!/usr/bin/env python3\n"
                "import sys\n"
                f"sys.stdout.write({(refusal_json + chr(10))!r})\n"
                "raise SystemExit(2)\n",
                encoding="utf-8",
            )
            failing_ont.chmod(0o755)
            fail_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(failing_ont),
                    "--max-describe-bytes",
                    "100",
                    "--record",
                    str(record_file),
                    "--fail-on-measurement-failure",
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(fail_proc.returncode, 1, fail_proc.stdout + fail_proc.stderr)
            self.assertNotIn("secret-store-path-never-copy", fail_proc.stdout)
            self.assertNotIn("OS-account principal only", fail_proc.stdout)
            fail_data = json.loads(fail_proc.stdout)
            self.assertEqual(fail_data["status"], "warn")
            self.assertEqual(fail_data["stage3_triggers"], [])
            self.assertEqual(
                fail_data["measurement_failed"],
                [
                    {
                        "metric": "describe_bytes",
                        "target": "all_domains",
                        "cause": "exit 2: store_not_found",
                    }
                ],
            )
            self.assertIsNone(fail_data["totals"]["describe_bytes"])
            self.assertIsNone(fail_data["describe"]["describe_bytes"])
            self.assertEqual(fail_data["describe"]["cause"], "exit 2: store_not_found")

            lines2 = record_file.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(lines2), 2)
            self.assertEqual(lines2[0], lines1[0])
            self.assertEqual(json.loads(lines2[1]), fail_data)

            # 3b. Non-empty stderr case still populates cause from stderr first.
            stderr_ont = root / "stderr-ont"
            stderr_ont.write_text(
                "#!/bin/sh\necho 'role_not_admitted' >&2\nexit 3\n",
                encoding="utf-8",
            )
            stderr_ont.chmod(0o755)
            stderr_fail_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(stderr_ont),
                    "--fail-on-measurement-failure",
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(stderr_fail_proc.returncode, 1, stderr_fail_proc.stdout + stderr_fail_proc.stderr)
            stderr_fail_data = json.loads(stderr_fail_proc.stdout)
            self.assertEqual(stderr_fail_data["status"], "warn")
            self.assertEqual(
                stderr_fail_data["measurement_failed"],
                [
                    {
                        "metric": "describe_bytes",
                        "target": "all_domains",
                        "cause": "exit 3: role_not_admitted",
                    }
                ],
            )

            # Without --fail-on-warn or --fail-on-measurement-failure, failed measurement still reports status == "warn" and exits 0.
            fail_no_exit_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(failing_ont),
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(fail_no_exit_proc.returncode, 0, fail_no_exit_proc.stdout + fail_no_exit_proc.stderr)
            self.assertEqual(json.loads(fail_no_exit_proc.stdout)["status"], "warn")

            # 4. Timed-out ont -> status is "warn" with measurement_failed naming describe_bytes and timeout cause.
            slow_ont = root / "slow-ont"
            slow_ont.write_text(
                "#!/usr/bin/env python3\nimport time\ntime.sleep(5)\n",
                encoding="utf-8",
            )
            slow_ont.chmod(0o755)
            timeout_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(slow_ont),
                    "--describe-timeout",
                    "0.1",
                    "--fail-on-warn",
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(timeout_proc.returncode, 1, timeout_proc.stdout + timeout_proc.stderr)
            timeout_data = json.loads(timeout_proc.stdout)
            self.assertEqual(timeout_data["status"], "warn")
            self.assertEqual(timeout_data["stage3_triggers"], [])
            self.assertEqual(len(timeout_data["measurement_failed"]), 1)
            self.assertEqual(timeout_data["measurement_failed"][0]["metric"], "describe_bytes")
            self.assertIn("timeout", timeout_data["measurement_failed"][0]["cause"])

            # 5. Missing ont -> status is "warn" with measurement_failed naming describe_bytes and spawn cause.
            missing_ont_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(root / "missing-ont"),
                    "--fail-on-warn",
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(missing_ont_proc.returncode, 1, missing_ont_proc.stdout + missing_ont_proc.stderr)
            missing_ont_data = json.loads(missing_ont_proc.stdout)
            self.assertEqual(missing_ont_data["status"], "warn")
            self.assertEqual(missing_ont_data["stage3_triggers"], [])
            self.assertEqual(len(missing_ont_data["measurement_failed"]), 1)
            self.assertEqual(missing_ont_data["measurement_failed"][0]["metric"], "describe_bytes")
            self.assertIn("spawn:", missing_ont_data["measurement_failed"][0]["cause"])

    def test_describe_bytes_checks_answer_bytes_not_whole_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            store_dir = root / "ont"
            store_dir.mkdir()
            create_ont_store(store_dir / "work.sqlite")
            vectors_db = root / "missing-vectors.sqlite"
            # An indexed describe answer of 42,303 B with 349,012 B whole_bytes emits no trigger.
            index = {
                "status": "ok",
                "schema": {"lesson": {"version": 1}, "work": {"version": 2}},
                "result": {
                    "form": "index",
                    "domains": [
                        {"domain": "lesson", "whole_bytes": 40_000},
                        {"domain": "work", "whole_bytes": 349_012},
                    ],
                    "whole_bytes": 389_012,
                    "continuation": None,
                    "object_types": [],
                },
            }
            base = json.dumps(index)
            fake_ont = root / "fake-ont"

            def write_fake_ont(answer_bytes: int) -> None:
                pad = answer_bytes - len(base.encode("utf-8")) - 1
                self.assertGreaterEqual(pad, 0)
                fake_ont.write_text(
                    "#!/usr/bin/env python3\nimport sys\nsys.stdin.read()\n"
                    f"sys.stdout.write({base!r} + ' ' * {pad} + '\\n')\n",
                    encoding="utf-8",
                )
                fake_ont.chmod(0o755)

            write_fake_ont(42_303)
            proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(fake_ont),
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            data = json.loads(proc.stdout)
            self.assertEqual(
                data["describe"],
                {"describe_bytes": 42_303, "describe_answer_bytes": 42_303, "cause": None},
            )
            self.assertEqual(data["totals"]["describe_bytes"], 42_303)
            self.assertEqual(data["totals"]["describe_answer_bytes"], 42_303)
            self.assertEqual(data["thresholds"]["describe_bytes"], 235_930)
            self.assertEqual(data["stage3_triggers"], [])
            self.assertEqual(data["status"], "ok")

            # An indexed answer at or above 235,930 B triggers describe_bytes.
            write_fake_ont(235_930)
            warn_proc = subprocess.run(
                [
                    sys.executable,
                    str(CHECK_BIN),
                    "--root-free-bytes",
                    FAKE_ROOT_FREE_BYTES,
                    "--store-dir",
                    str(store_dir),
                    "--vectors-db",
                    str(vectors_db),
                    "--ont",
                    str(fake_ont),
                ],
                capture_output=True,
                text=True,
                env=self.isolated_env,
                check=False,
            )
            self.assertEqual(warn_proc.returncode, 0, warn_proc.stdout + warn_proc.stderr)
            warn = json.loads(warn_proc.stdout)
            self.assertEqual(
                warn["describe"],
                {"describe_bytes": 235_930, "describe_answer_bytes": 235_930, "cause": None},
            )
            self.assertEqual(warn["totals"]["describe_bytes"], 235_930)
            self.assertEqual(warn["totals"]["describe_answer_bytes"], 235_930)
            self.assertEqual(
                warn["stage3_triggers"],
                [{"metric": "describe_bytes", "target": "all_domains", "value": 235_930, "threshold": 235_930}],
            )
            self.assertEqual(warn["status"], "warn")

    def test_storage_check_service_and_explicit_ont_in_tests(self):
        service_text = STORAGE_CHECK_SERVICE.read_text(encoding="utf-8")
        exec_lines = [l for l in service_text.splitlines() if l.startswith("ExecStart=")]
        self.assertEqual(len(exec_lines), 1)
        self.assertIn("--record /var/lib/agent-platform/storage-check.jsonl", exec_lines[0])
        self.assertIn("--fail-on-measurement-failure", exec_lines[0])
        self.assertNotIn("--fail-on-warn", exec_lines[0])
        self.assertIn("Environment=ONT_ROLE=verifier", service_text.splitlines())

        tree = ast.parse(Path(__file__).read_text(encoding="utf-8"))
        check_calls = 0
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            if not (
                isinstance(node.func, ast.Attribute)
                and isinstance(node.func.value, ast.Name)
                and node.func.value.id == "subprocess"
                and node.func.attr == "run"
                and node.args
                and isinstance(node.args[0], ast.List)
            ):
                continue
            elts = node.args[0].elts
            uses_check_bin = any(
                isinstance(e, ast.Call)
                and isinstance(e.func, ast.Name)
                and e.func.id == "str"
                and len(e.args) == 1
                and isinstance(e.args[0], ast.Name)
                and e.args[0].id == "CHECK_BIN"
                for e in elts
            )
            if not uses_check_bin:
                continue
            check_calls += 1
            has_ont_flag = any(
                isinstance(e, ast.Constant) and e.value == "--ont" for e in elts
            )
            self.assertTrue(
                has_ont_flag,
                f"CHECK_BIN call at line {node.lineno} must pass --ont with an explicit fake ont",
            )
        self.assertEqual(check_calls, 13)


if __name__ == "__main__":
    unittest.main()
