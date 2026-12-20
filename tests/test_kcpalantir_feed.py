"""Direct PostgreSQL 17 regression tests for deploy/kcpalantir-feed.sql.

Executes against a disposable PG17 database named by ONT_PG_TEST_* (never mutating live work or
corpus). Uses the system `psql` client with zero third-party Python dependencies.

- When AP_REQUIRE_PG_TESTS=1, missing connection vars, unreachable PG17, or skipped tests FAIL.
- When AP_REQUIRE_PG_TESTS is unset/not '1' and ONT_PG_TEST_HOST is unset, tests skip cleanly.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import time
import unittest

REPO = Path(__file__).resolve().parent.parent
SCHEMA_SQL = REPO / "engine" / "crates" / "ont-pg" / "schema.sql"
FEED_SQL = REPO / "deploy" / "kcpalantir-feed.sql"

SEED_TYPES = (
    "intent",
    "unit",
    "merge",
    "review",
    "install",
    "run",
    "check_run",
    "finding",
    "hold",
    "credit_pool",
    "service_pass",
    "agent_session",
    "automation_rule",
)


def _require_pg() -> bool:
    return os.environ.get("AP_REQUIRE_PG_TESTS") == "1"


def _pg_env() -> dict[str, str]:
    env = dict(os.environ)
    password = os.environ.get("ONT_PG_TEST_PASSWORD", "")
    if password:
        env["PGPASSWORD"] = password
    return env


def _pg_conn_args(dbname: str) -> list[str]:
    host = os.environ.get("ONT_PG_TEST_HOST", "127.0.0.1")
    port = os.environ.get("ONT_PG_TEST_PORT", "5432")
    user = os.environ.get("ONT_PG_TEST_USER", "postgres")
    return ["-h", host, "-p", port, "-U", user, "-d", dbname, "-X", "-v", "ON_ERROR_STOP=1"]


def _psql(dbname: str, sql: str, *, tuples_only: bool = False, check: bool = True) -> subprocess.CompletedProcess[str]:
    psql_bin = shutil.which("psql")
    if not psql_bin:
        raise RuntimeError("psql binary not found on PATH")
    cmd = [psql_bin, *_pg_conn_args(dbname)]
    if tuples_only:
        cmd += ["-Atq"]
    return subprocess.run(
        cmd,
        input=sql,
        text=True,
        capture_output=True,
        env=_pg_env(),
        timeout=30,
        check=check,
    )


def _sql_literal(text: str) -> str:
    return "'" + text.replace("'", "''") + "'"


def _sql_jsonb(obj: object) -> str:
    return _sql_literal(json.dumps(obj, separators=(",", ":"))) + "::jsonb"


def _kv(value: object) -> dict[str, object]:
    return {"kind": "value", "value": value}


class KcPalantirFeedPg17Test(unittest.TestCase):
    db_name: str = ""
    admin_db: str = "postgres"

    @classmethod
    def setUpClass(cls) -> None:
        host = os.environ.get("ONT_PG_TEST_HOST", "")
        if not host:
            if _require_pg():
                raise AssertionError(
                    "AP_REQUIRE_PG_TESTS=1 but ONT_PG_TEST_HOST is unset; refusing to skip PG17 feed tests"
                )
            raise unittest.SkipTest("no ONT_PG_TEST_HOST set (set AP_REQUIRE_PG_TESTS=1 to require PG17)")

        if not shutil.which("psql"):
            if _require_pg():
                raise AssertionError("AP_REQUIRE_PG_TESTS=1 but psql is not installed")
            raise unittest.SkipTest("psql binary unavailable")

        cls.admin_db = os.environ.get("ONT_PG_TEST_DB", "postgres")
        cls.db_name = f"kcpalantir_feed_test_{os.getpid()}_{secrets.token_hex(4)}"
        if not re.fullmatch(r"kcpalantir_feed_test_[0-9]+_[0-9a-f]{8}", cls.db_name):
            raise AssertionError(f"unexpected db_name: {cls.db_name}")

        # Verify connectivity and create isolated throwaway DB (never touches live work/corpus).
        try:
            ver = _psql(cls.admin_db, "SHOW server_version_num;", tuples_only=True).stdout.strip()
        except (RuntimeError, subprocess.SubprocessError) as exc:
            if _require_pg():
                raise AssertionError(f"AP_REQUIRE_PG_TESTS=1 but PG17 unreachable: {exc}") from exc
            raise unittest.SkipTest(f"PG17 unreachable: {exc}") from exc
        if int(ver) < 170000:
            raise AssertionError(f"expected PostgreSQL 17+, got server_version_num={ver}")

        _psql(cls.admin_db, f'CREATE DATABASE "{cls.db_name}";')
        try:
            cls._apply_schema_and_seed()
        except Exception:
            _psql(cls.admin_db, f'DROP DATABASE IF EXISTS "{cls.db_name}" WITH (FORCE);', check=False)
            raise

    @classmethod
    def tearDownClass(cls) -> None:
        if cls.db_name:
            _psql(cls.admin_db, f'DROP DATABASE IF EXISTS "{cls.db_name}" WITH (FORCE);', check=False)

    @classmethod
    def _apply_schema_and_seed(cls) -> None:
        schema_ddl = SCHEMA_SQL.read_text(encoding="utf-8").replace("@S@", "work")
        part_ddl = "\n".join(
            f"CREATE TABLE IF NOT EXISTS work.heads_t_{t} PARTITION OF work.heads FOR VALUES IN ({_sql_literal(t)});"
            for t in SEED_TYPES
        )
        feed_ddl = FEED_SQL.read_text(encoding="utf-8")
        _psql(
            cls.db_name,
            "\n".join(
                [
                    "CREATE SCHEMA work;",
                    schema_ddl,
                    part_ddl,
                    feed_ddl,
                ]
            ),
        )

        # Build schema document with 6 action_types covering ALL 5 submission_criteria variants:
        #   - 2 non-empty arrays -> counted
        #   - 1 empty array [] -> not counted
        #   - 1 object {} -> not counted
        #   - 1 JSON null -> not counted
        #   - 1 omitted key -> not counted
        # Expected: action_type_count == 6, actions_with_criteria == 2
        cls.base_schema_doc = {
            "object_types": {"intent": {}, "unit": {}, "finding": {}},
            "link_types": {"unit_intent": {}},
            "action_types": {
                "a_nonempty_1": {"submission_criteria": [{"code": "c1"}]},
                "a_nonempty_2": {"submission_criteria": [{"code": "c2"}, {"code": "c3"}]},
                "a_empty_arr": {"submission_criteria": []},
                "a_object": {"submission_criteria": {"code": "wrong_shape"}},
                "a_null": {"submission_criteria": None},
                "a_omitted": {},
            },
            "functions": {"f1": {}, "f2": {}},
            "views": {"v1": {}},
            "grants": {"g1": {}, "g2": {}},
        }
        now_epoch = int(time.time())
        cls._insert_schema(version=1, doc=cls.base_schema_doc, installed_at=now_epoch)
        cls._seed_runtime_rows(now_epoch)

    @classmethod
    def _insert_schema(cls, *, version: int, doc: dict[str, object], installed_at: int | None = None) -> None:
        ts = installed_at if installed_at is not None else int(time.time())
        raw = json.dumps(doc, separators=(",", ":"))
        sql = (
            "INSERT INTO work.schema_installs (version, sha256, bytes, installed_at) "
            f"VALUES ({version}, {_sql_literal(f'{version:064x}')}, "
            f"pg_catalog.convert_to({_sql_literal(raw)}, 'UTF8'), {ts}) "
            "ON CONFLICT (version) DO UPDATE SET bytes = EXCLUDED.bytes, installed_at = EXCLUDED.installed_at;"
        )
        _psql(cls.db_name, sql)

    @classmethod
    def _insert_head(cls, obj_type: str, key: str, fields: dict[str, object], now_epoch: int, retracted: bool = False) -> None:
        retracted_sql = "TRUE" if retracted else "FALSE"
        sql = f"""
        WITH h AS (
          INSERT INTO work.history (
            type, key, revision, source_revision, observed_at, fresh_until,
            change, coverage, fields, lineage, ingested_at, schema_version
          )
          VALUES (
            {_sql_literal(obj_type)}, {_sql_literal(key)}, 'r#1', 'src#1',
            {now_epoch}, {now_epoch + 86400}, 'initial', 'complete',
            {_sql_jsonb(fields)}, '{{}}', {now_epoch}, 1
          )
          RETURNING sequence
        )
        INSERT INTO work.heads (type, key, fields, revision, sequence, scope, retracted)
        SELECT {_sql_literal(obj_type)}, {_sql_literal(key)}, {_sql_jsonb(fields)},
               'r#1', h.sequence, '{{}}', {retracted_sql}
        FROM h;
        """
        _psql(cls.db_name, sql)

    @classmethod
    def _seed_runtime_rows(cls, now_epoch: int) -> None:
        cls._insert_head("intent", "i-active", {"status": _kv("confirmed")}, now_epoch)
        cls._insert_head("intent", "i-retired", {"status": _kv("retired")}, now_epoch)
        # Unit owing use (merged, non-empty, not none:, no used_at, active intent) -> counted (1).
        cls._insert_head(
            "unit",
            "u-owing",
            {
                "state": _kv("merged"),
                "use": _kv("Run verify command"),
                "intent": _kv({"native_key": "i-active"}),
            },
            now_epoch,
        )
        # Unit with none: prefix -> excluded.
        cls._insert_head(
            "unit",
            "u-none",
            {
                "state": _kv("merged"),
                "use": _kv("none:internal refactor"),
                "intent": _kv({"native_key": "i-active"}),
            },
            now_epoch,
        )
        # Unit on retired intent -> excluded.
        cls._insert_head(
            "unit",
            "u-retired-intent",
            {
                "state": _kv("merged"),
                "use": _kv("Run old command"),
                "intent": _kv({"native_key": "i-retired"}),
            },
            now_epoch,
        )
        cls._insert_head("hold", "h-open", {}, now_epoch)
        cls._insert_head("finding", "f-open", {}, now_epoch)
        cls._insert_head(
            "review",
            "rev-1",
            {"started_at": _kv("2026-12-19T12:00:00Z"), "verdict": _kv("accept")},
            now_epoch,
        )
        cls._insert_head(
            "credit_pool",
            "pool-agy",
            {
                "provider": _kv("agy"),
                "pool_kind": _kv("rolling_5h"),
                "remaining_pct": _kv(80),
                "priority": _kv(1),
                "remaining_units": _kv("PRIVATE_MUST_NOT_LEAK"),
                "notes": _kv("PRIVATE_NOTE"),
            },
            now_epoch,
        )
        cls._insert_head(
            "run",
            "run-1",
            {"started_at": _kv("2026-12-19T01:00:00Z"), "settled_usd_micros": _kv(50000)},
            now_epoch,
        )
        cls._insert_head("service_pass", "sp-1", {"service": _kv("ap-deliver.service")}, now_epoch)
        cls._insert_head("agent_session", "s-1", {"state": _kv("running")}, now_epoch)
        cls._insert_head("automation_rule", "ar-1", {}, now_epoch)

        # Action log rows for 1h/6h counts and 14d finding resurrection counter-metric (1 / 2 = 50.00%).
        _psql(
            cls.db_name,
            f"""
            INSERT INTO work.action_log (
              action_id, action_type, domain, schema_domain, schema_version,
              actor, submitted_at, parameters, basis, edits, outcome, code, elapsed_ms
            ) VALUES
              ('a1', 'close_finding', 'work', 'work', 1, '{{}}', {now_epoch - 60}, '{{}}', '{{}}', '[]', 'applied', NULL, 12),
              ('a2', 'dismiss_finding', 'work', 'work', 1, '{{}}', {now_epoch - 120}, '{{}}', '{{}}', '[]', 'applied', NULL, 24),
              ('a3', 'reopen_finding', 'work', 'work', 1, '{{}}', {now_epoch - 180}, '{{}}', '{{}}', '[]', 'applied', NULL, 36),
              (NULL, 'record_check_run', 'work', 'work', 1, '{{}}', {now_epoch - 30}, '{{}}', '{{}}', '[]', 'refused', 'request_id_reused', 8);
            """,
        )
        _psql(cls.db_name, "ANALYZE work.action_log;")

    def _read_snapshot_as_ro(self) -> dict[str, object]:
        sql = """
        BEGIN;
        SET LOCAL ROLE kcpalantir_ro;
        SELECT kcpalantir_feed.read_snapshot()::text;
        COMMIT;
        """
        out = _psql(self.db_name, sql, tuples_only=True).stdout.strip()
        return json.loads(out)

    def _assert_sqlstate_42501(self, statement: str) -> None:
        # Execute under kcpalantir_ro inside an explicit SAVEPOINT so we verify SQLSTATE 42501 cleanly.
        sql = f"""
        BEGIN;
        SET LOCAL ROLE kcpalantir_ro;
        SAVEPOINT sp_deny;
        DO $$
        BEGIN
          EXECUTE {_sql_literal(statement)};
          RAISE EXCEPTION 'expected SQLSTATE 42501 but statement succeeded: %', {_sql_literal(statement)};
        EXCEPTION WHEN insufficient_privilege THEN
          RAISE NOTICE 'DENIED_SQLSTATE=%', SQLSTATE;
        END $$;
        ROLLBACK TO SAVEPOINT sp_deny;
        COMMIT;
        """
        proc = _psql(self.db_name, sql, tuples_only=True)
        self.assertIn("DENIED_SQLSTATE=42501", proc.stderr, f"stmt={statement}\nstdout={proc.stdout}\nstderr={proc.stderr}")

    def test_submission_criteria_and_snapshot_aggregates(self) -> None:
        _psql(self.db_name, "ANALYZE work.action_log;")
        snap = self._read_snapshot_as_ro()
        counts = snap["ontology_schema_counts"]
        self.assertEqual(counts["object_type_count"], 3)
        self.assertEqual(counts["link_type_count"], 1)
        self.assertEqual(counts["action_type_count"], 6)
        self.assertEqual(counts["actions_with_criteria"], 2)
        self.assertEqual(counts["function_count"], 2)
        self.assertEqual(counts["view_count"], 1)
        self.assertEqual(counts["grant_count"], 2)

        core = snap["core_tables"]
        self.assertEqual(set(core.keys()), {"heads", "history", "action_log", "action_edits", "fn_calls", "schema_installs"})
        self.assertEqual(core["action_log"], 4)
        self.assertEqual(snap["active_holds"], 1)
        self.assertEqual(snap["open_findings"], 1)
        self.assertEqual(snap["intents_total"], 1)
        self.assertEqual(snap["units_owing_use_count"], 1)
        self.assertEqual(snap["sessions_count"], 1)
        self.assertEqual(snap["active_leads"], 1)
        self.assertEqual(snap["rules_synced_rows"], 1)
        self.assertEqual(snap["finding_resurrection_14d"], {"resurrected_count": 1, "closed_count": 2, "rate_pct": 50.0})
        self.assertEqual(snap["action_log_1h"]["req_reused"], 1)
        self.assertEqual(snap["action_log_6h"]["req_reused"], 1)

        # Ensure private fields are stripped from quota_routes.
        self.assertEqual(snap["top_pool_provider"], "agy")
        self.assertEqual(snap["top_pool_remaining_pct"], 80)
        dumped = json.dumps(snap)
        self.assertNotIn("PRIVATE_MUST_NOT_LEAK", dumped)
        self.assertNotIn("PRIVATE_NOTE", dumped)

    def test_all_four_grants_shapes(self) -> None:
        # Insert higher versions in isolated rolled-back transactions? read_snapshot reads MAX(version),
        # so insert version=10 and clean it up in finally to keep base fixture intact.
        cases: list[tuple[str, dict[str, object], int | None]] = [
            ("map_2", {**self.base_schema_doc, "grants": {"g1": {}, "g2": {}}}, 2),
            ("array_3", {**self.base_schema_doc, "grants": [{}, {}, {}]}, 3),
            ("empty_map", {**self.base_schema_doc, "grants": {}}, 0),
            ("empty_array", {**self.base_schema_doc, "grants": []}, 0),
            ("omitted", {k: v for k, v in self.base_schema_doc.items() if k != "grants"}, None),
        ]
        try:
            for label, doc, expected in cases:
                with self.subTest(shape=label):
                    self._insert_schema(version=10, doc=doc)
                    snap = self._read_snapshot_as_ro()
                    self.assertEqual(snap["ontology_schema_counts"]["grant_count"], expected, f"shape={label}")
        finally:
            _psql(self.db_name, "DELETE FROM work.schema_installs WHERE version = 10;")

    def test_kcpalantir_ro_role_isolation_42501(self) -> None:
        # Snapshot execution succeeds for kcpalantir_ro.
        snap = self._read_snapshot_as_ro()
        self.assertIn("ontology_schema_counts", snap)

        # Direct SELECT, INSERT, DELETE on work.heads ALL fail with SQLSTATE 42501.
        self._assert_sqlstate_42501("SELECT COUNT(*) FROM work.heads")
        self._assert_sqlstate_42501(
            "INSERT INTO work.heads (type, key, fields, revision, sequence, scope, retracted) "
            "VALUES ('hold', 'x', '{}'::jsonb, 'r#1', 1, '{}', false)"
        )
        self._assert_sqlstate_42501("DELETE FROM work.heads WHERE type = 'hold'")

    def test_sparse_multistep_probe_and_boundary_inversion(self) -> None:
        now_epoch = int(time.time())
        sql = f"""
        BEGIN;
        TRUNCATE work.action_log CASCADE;
        ANALYZE work.action_log;
        SET LOCAL ROLE kcpalantir_ro;
        SELECT kcpalantir_feed.read_snapshot()::text;
        RESET ROLE;
        -- Sparse seq values > 1024 apart force multi-step exponential backward probing;
        -- seq=16000 carries an inverted timestamp 120s earlier than seq=12000 inside the 6h window.
        INSERT INTO work.action_log (
          seq, action_id, action_type, domain, schema_domain, schema_version,
          actor, submitted_at, parameters, basis, edits, outcome, code, elapsed_ms
        ) VALUES
          (10,    's1', 'close_finding',    'work', 'work', 1, '{{}}', {now_epoch - 1300000}, '{{}}', '{{}}', '[]', 'applied', NULL, 5),
          (3000,  's2', 'reopen_finding',   'work', 'work', 1, '{{}}', {now_epoch - 900000},  '{{}}', '{{}}', '[]', 'applied', NULL, 5),
          (12000, 's3', 'close_finding',    'work', 'work', 1, '{{}}', {now_epoch - 21400},   '{{}}', '{{}}', '[]', 'applied', NULL, 5),
          (16000, 's4', 'record_check_run', 'work', 'work', 1, '{{}}', {now_epoch - 21520},   '{{}}', '{{}}', '[]', 'applied', NULL, 5),
          (20000, 's5', 'record_check_run', 'work', 'work', 1, '{{}}', {now_epoch - 120},     '{{}}', '{{}}', '[]', 'applied', NULL, 5);
        ANALYZE work.action_log;
        SET LOCAL ROLE kcpalantir_ro;
        SELECT kcpalantir_feed.read_snapshot()::text;
        ROLLBACK;
        """
        try:
            lines = [ln.strip() for ln in _psql(self.db_name, sql, tuples_only=True).stdout.splitlines() if ln.strip().startswith("{")]
        finally:
            # Rolled-back TRUNCATE resets PG17 n_live_tup to 0 until re-analyzed.
            _psql(self.db_name, "ANALYZE work.action_log;")
        self.assertEqual(len(lines), 2)
        empty_snap, sparse_snap = json.loads(lines[0]), json.loads(lines[1])
        self.assertEqual(empty_snap["core_tables"]["action_log"], 0)
        self.assertEqual(empty_snap["action_log_6h"]["total"], 0)
        self.assertEqual(empty_snap["finding_resurrection_14d"], {"resurrected_count": 0, "closed_count": 0, "rate_pct": None})
        # Note: pg_stat_user_tables.n_live_tup reflects committed stats (checked in
        # test_submission_criteria_and_snapshot_aggregates), so assert window aggregates here.
        self.assertEqual(sparse_snap["action_log_6h"]["total"], 3)
        self.assertEqual(sparse_snap["action_log_1h"]["total"], 1)
        self.assertEqual(sparse_snap["finding_resurrection_14d"], {"resurrected_count": 1, "closed_count": 1, "rate_pct": 100.0})


if __name__ == "__main__":
    unittest.main()
