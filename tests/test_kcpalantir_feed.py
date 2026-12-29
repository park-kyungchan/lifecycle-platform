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
import stat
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


REQUIRED_PG_VARS = (
    "ONT_PG_TEST_HOST",
    "ONT_PG_TEST_PORT",
    "ONT_PG_TEST_USER",
    "ONT_PG_TEST_PASSWORD",
    "ONT_PG_TEST_DB",
    "ONT_PG_TEST_NONCE",
)
_IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]{0,62}")


def _scrub_pg_env_in_process() -> None:
    for key in list(os.environ):
        if key.startswith("PG"):
            os.environ.pop(key, None)


def _pg_env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("PG")}
    password = os.environ.get("ONT_PG_TEST_PASSWORD", "")
    if password:
        env["PGPASSWORD"] = password
    env["PGOPTIONS"] = ""
    return env


def _pg_conn_args(dbname: str) -> list[str]:
    host = os.environ["ONT_PG_TEST_HOST"]
    port = os.environ["ONT_PG_TEST_PORT"]
    user = os.environ["ONT_PG_TEST_USER"]
    return ["-X", "-v", "ON_ERROR_STOP=1", "-h", host, "-p", port, "-U", user, "-d", dbname]


def _validate_ci_pg_env() -> tuple[str, str]:
    """Validate CI ephemeral PG17 config and 6-field mode-0600 O_NOFOLLOW provisioner metadata."""
    if os.environ.get("ONT_PG_TEST_CI_MODE") != "1":
        raise AssertionError(
            "pg_test_external_env_forbidden: ONT_PG_TEST_CI_MODE=1 required when ONT_PG_TEST_* is present"
        )
    if "ONT_PG_TEST_DSN" in os.environ:
        raise AssertionError("pg_test_dsn_unsupported: ONT_PG_TEST_DSN is unsupported")

    missing = [k for k in REQUIRED_PG_VARS if k not in os.environ]
    if missing:
        raise AssertionError(f"pg_test_config_invalid: missing ONT_PG_TEST_* vars: {', '.join(missing)}")

    host = os.environ["ONT_PG_TEST_HOST"]
    port = os.environ["ONT_PG_TEST_PORT"]
    user = os.environ["ONT_PG_TEST_USER"]
    password = os.environ["ONT_PG_TEST_PASSWORD"]
    db = os.environ["ONT_PG_TEST_DB"]
    nonce = os.environ["ONT_PG_TEST_NONCE"]

    if host not in ("127.0.0.1", "localhost"):
        raise AssertionError("pg_test_config_invalid: ONT_PG_TEST_HOST must be 127.0.0.1 or localhost")
    if not re.fullmatch(r"[0-9]{1,5}", port) or not (1 <= int(port) <= 65535):
        raise AssertionError("pg_test_config_invalid: ONT_PG_TEST_PORT must be in 1..=65535")
    if not _IDENT_RE.fullmatch(user):
        raise AssertionError("pg_test_config_invalid: ONT_PG_TEST_USER failed identifier regex")
    if not _IDENT_RE.fullmatch(db) or db in ("work", "corpus"):
        raise AssertionError("pg_test_config_invalid: ONT_PG_TEST_DB invalid or forbidden")
    if not password or any(ord(c) < 0x20 or ord(c) == 0x7F for c in password):
        raise AssertionError("pg_test_config_invalid: ONT_PG_TEST_PASSWORD empty or contains control chars")
    if not re.fullmatch(r"[0-9a-f]{32}", nonce):
        raise AssertionError("pg_test_config_invalid: ONT_PG_TEST_NONCE must be 32 lowercase hex chars")

    if os.environ.get("GITHUB_ACTIONS") != "true":
        raise AssertionError("pg_test_ci_provenance_failed: GITHUB_ACTIONS must equal 'true'")
    run_id = os.environ.get("GITHUB_RUN_ID", "")
    run_attempt = os.environ.get("GITHUB_RUN_ATTEMPT", "")
    job = os.environ.get("GITHUB_JOB", "")
    runner_temp = os.environ.get("RUNNER_TEMP", "")
    if not re.fullmatch(r"[0-9]+", run_id):
        raise AssertionError("pg_test_ci_provenance_failed: GITHUB_RUN_ID missing or invalid")
    if not re.fullmatch(r"[0-9]+", run_attempt):
        raise AssertionError("pg_test_ci_provenance_failed: GITHUB_RUN_ATTEMPT missing or invalid")
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", job):
        raise AssertionError("pg_test_ci_provenance_failed: GITHUB_JOB missing or invalid")
    if not runner_temp:
        raise AssertionError("pg_test_ci_provenance_failed: RUNNER_TEMP missing")
    try:
        rt_st = os.lstat(runner_temp)
    except OSError as exc:
        raise AssertionError(f"pg_test_ci_provenance_failed: RUNNER_TEMP unreadable: {exc}") from exc
    if not stat.S_ISDIR(rt_st.st_mode) or rt_st.st_uid != os.geteuid():
        raise AssertionError("pg_test_ci_provenance_failed: RUNNER_TEMP must be a UID-owned directory")

    meta_path = os.path.join(runner_temp, "ont-pg-ci-provisioner.meta")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(meta_path, flags)
    except OSError as exc:
        raise AssertionError(f"pg_test_ci_provenance_failed: cannot open metadata {meta_path}: {exc}") from exc
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode) or st.st_uid != os.geteuid() or stat.S_IMODE(st.st_mode) != 0o600:
            raise AssertionError("pg_test_ci_provenance_failed: metadata must be UID-owned regular mode-0600 file")
        if st.st_size > 8192:
            raise AssertionError(f"pg_test_ci_provenance_failed: metadata exceeds 8192 bytes ({st.st_size})")
        chunks = []
        total = 0
        while True:
            chunk = os.read(fd, 4096)
            if not chunk:
                break
            total += len(chunk)
            if total > 8192:
                raise AssertionError("pg_test_ci_provenance_failed: metadata exceeds 8192 bytes")
            chunks.append(chunk)
        raw = b"".join(chunks).decode("utf-8", "strict")
    except (OSError, UnicodeDecodeError) as exc:
        raise AssertionError(f"pg_test_ci_provenance_failed: metadata unreadable: {exc}") from exc
    finally:
        os.close(fd)

    expected = {
        "run_id": run_id,
        "run_attempt": run_attempt,
        "job": job,
        "host": host,
        "port": port,
        "nonce": nonce,
    }
    parsed: dict[str, str] = {}
    for line in raw.splitlines():
        if not line.strip():
            continue
        if "=" not in line:
            raise AssertionError("pg_test_ci_provenance_failed: malformed metadata line")
        k, v = line.split("=", 1)
        if k in parsed or k not in expected:
            raise AssertionError(f"pg_test_ci_provenance_failed: unexpected or duplicate metadata key: {k}")
        parsed[k] = v
    if parsed != expected:
        raise AssertionError("pg_test_ci_provenance_failed: metadata does not match live runner environment")
    return db, nonce


def _psql(dbname: str, sql: str, *, tuples_only: bool = False, check: bool = True) -> subprocess.CompletedProcess[str]:
    psql_bin = shutil.which("psql")
    if not psql_bin:
        raise RuntimeError("psql binary not found on PATH")
    cmd = [psql_bin, *_pg_conn_args(dbname)]
    if tuples_only:
        cmd += ["-Atq", "-F", "|"]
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
        # Defense-in-depth Step 0: scrub all ambient PG* variables in-process before any probe or psql call.
        _scrub_pg_env_in_process()

        # R9-E1 3-state truth table (checks variable presence, including empty strings "").
        ont_keys = [k for k in os.environ if k.startswith("ONT_PG_TEST_")]
        if not ont_keys:
            if os.environ.get("AP_REQUIRE_PG_TESTS") == "1":
                raise AssertionError(
                    "AP_REQUIRE_PG_TESTS=1 but ONT_PG_TEST_* configuration is absent"
                )
            raise unittest.SkipTest("no CI ephemeral PG17 config; runs in GitHub CI python-pg job")

        admin_db, nonce = _validate_ci_pg_env()

        if not shutil.which("psql"):
            raise AssertionError("psql binary not found on PATH for CI ephemeral PG17 tests")

        cls.admin_db = admin_db
        cls.db_name = f"kcpalantir_feed_test_{os.getpid()}_{secrets.token_hex(4)}"
        if not re.fullmatch(r"kcpalantir_feed_test_[0-9]+_[0-9a-f]{8}", cls.db_name):
            raise AssertionError(f"unexpected db_name: {cls.db_name}")

        # Read-only sentinel + prod-DB exclusion probe BEFORE any CREATE DATABASE.
        probe_sql = (
            "SELECT "
            f"EXISTS(SELECT 1 FROM pg_database WHERE datname = 'ont_ephemeral_{nonce}'), "
            "EXISTS(SELECT 1 FROM pg_database WHERE datname IN ('work', 'corpus'));"
        )
        try:
            probe_out = _psql(cls.admin_db, probe_sql, tuples_only=True).stdout.strip()
        except (RuntimeError, subprocess.SubprocessError) as exc:
            raise AssertionError(f"pg_test_cluster_nonce_failed: sentinel probe failed: {exc}") from exc
        if probe_out != "t|f":
            raise AssertionError(
                f"pg_test_cluster_nonce_failed: expected t|f from sentinel probe, got {probe_out!r}"
            )

        # Verify PG17+ and create isolated throwaway DB (never touches live work/corpus).
        try:
            ver = _psql(cls.admin_db, "SHOW server_version_num;", tuples_only=True).stdout.strip()
        except (RuntimeError, subprocess.SubprocessError) as exc:
            raise AssertionError(f"PG17 unreachable: {exc}") from exc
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
        # The feed counts no CI copies any more (specs/ap/measure.md R20).
        self.assertNotIn("check_run", snap["object_counts"])
        self.assertNotIn("record_check_run", snap["action_log_1h"])
        self.assertNotIn("record_check_run", snap["action_log_6h"])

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

    def test_core_tables_use_n_live_tup_estimates(self) -> None:
        _psql(self.db_name, "ANALYZE work.history, work.action_log, work.action_edits, work.fn_calls;")
        sql = """
        BEGIN;
        SELECT jsonb_build_object(
          'history', COALESCE((SELECT n_live_tup::bigint FROM pg_catalog.pg_stat_user_tables WHERE schemaname = 'work' AND relname = 'history'), 0),
          'action_log', COALESCE((SELECT n_live_tup::bigint FROM pg_catalog.pg_stat_user_tables WHERE schemaname = 'work' AND relname = 'action_log'), 0),
          'action_edits', COALESCE((SELECT n_live_tup::bigint FROM pg_catalog.pg_stat_user_tables WHERE schemaname = 'work' AND relname = 'action_edits'), 0),
          'fn_calls', COALESCE((SELECT n_live_tup::bigint FROM pg_catalog.pg_stat_user_tables WHERE schemaname = 'work' AND relname = 'fn_calls'), 0)
        )::text;
        INSERT INTO work.history (
          type, key, revision, source_revision, observed_at, fresh_until,
          change, coverage, fields, lineage, ingested_at, schema_version
        ) VALUES ('hold', 'est-probe', 'r#1', 'src#1', 1, 2, 'initial', 'complete', '{}', '{}', 1, 1);
        INSERT INTO work.action_edits (action_seq, ordinal, history_sequence)
          SELECT (SELECT MAX(seq) FROM work.action_log), 0, (SELECT MAX(sequence) FROM work.history);
        INSERT INTO work.fn_calls (
          function, kind, schema_version, schema_sha256, text_sha256, actor,
          called_at, parameters_sha256, outcome, code, answer, answer_sha256, elapsed_ms
        ) VALUES (
          'f1', 'sql', 1, repeat('0', 64), repeat('0', 64), '{}',
          1, repeat('0', 64), 'answered', NULL, '{}', repeat('0', 64), 1
        );
        SET LOCAL ROLE kcpalantir_ro;
        SELECT kcpalantir_feed.read_snapshot()::text;
        ROLLBACK;
        """
        lines = [ln.strip() for ln in _psql(self.db_name, sql, tuples_only=True).stdout.splitlines() if ln.strip().startswith("{")]
        self.assertEqual(len(lines), 2)
        est, snap = json.loads(lines[0]), json.loads(lines[1])
        core = snap["core_tables"]
        self.assertEqual(set(core.keys()), {"heads", "history", "action_log", "action_edits", "fn_calls", "schema_installs"})
        for k in ("history", "action_log", "action_edits", "fn_calls"):
            self.assertEqual(core[k], est[k], f"core_tables.{k} must read n_live_tup estimate, not COUNT(*)")


if __name__ == "__main__":
    unittest.main()
