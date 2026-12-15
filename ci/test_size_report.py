"""Tests of scripts/ap-size-report and deploy/ap-size-report.{service,timer} (specs/ap/measure.md R30).

All tests run offline against scratch directories only; no host store or cgroup is touched.
"""
import datetime as dt
import importlib.machinery
import importlib.util
import json
import os
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "ap-size-report"
DEPLOY_DIR = REPO_ROOT / "deploy"
DEPLOY_README = DEPLOY_DIR / "README.md"
ONT_SQL_SCHEMA = REPO_ROOT / "engine" / "crates" / "ont-sql" / "schema.sql"

GIB = 1024 * 1024 * 1024
MIB = 1024 * 1024
FIVE_GIB = 5 * GIB
SIX_HALF_GIB = 6656 * MIB
AP_PG_LIMIT = 1536 * MIB


def load_module():
    loader = importlib.machinery.SourceFileLoader("ap_size_report_under_test", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


MOD = load_module()
NOW = dt.datetime(2026, 12, 16, 3, 50, 0, tzinfo=dt.timezone.utc)


def at(t: dt.datetime) -> str:
    return t.strftime("%Y-%m-%dT%H:%M:%SZ")


def make_domain_db(
    path: Path,
    heads: list[tuple[str, str, int]] | None = None,
    fn_calls: list[tuple[str, int]] | None = None,
    wal: bool = False,
) -> None:
    """Create a synthetic ontology SQLite domain DB matching engine/crates/ont-sql/schema.sql."""
    path.parent.mkdir(parents=True, exist_ok=True)
    schema_sql = ONT_SQL_SCHEMA.read_text(encoding="utf-8")
    con = sqlite3.connect(str(path))
    try:
        if wal:
            con.execute("PRAGMA journal_mode=WAL")
        con.executescript(schema_sql)
        con.execute(
            "INSERT INTO schema_installs(version, sha256, bytes, installed_at) VALUES (1, 'a', X'7b7d', 1)"
        )
        seq = 1
        for obj_type, key, retracted in heads or []:
            con.execute(
                """
                INSERT INTO history(
                    sequence, type, key, revision, source_revision, observed_at, fresh_until,
                    change, coverage, fields, lineage, ingested_at, schema_version
                ) VALUES (?, ?, ?, 'r1', 's1', 1, 2, 'initial', 'complete', '{}', '{}', 1, 1)
                """,
                (seq, obj_type, key),
            )
            con.execute(
                """
                INSERT INTO heads(type, key, fields, revision, sequence, scope, retracted)
                VALUES (?, ?, '{}', 'r1', ?, '{}', ?)
                """,
                (obj_type, key, seq, retracted),
            )
            seq += 1
        for fn_name, elapsed_ms in fn_calls or []:
            con.execute(
                """
                INSERT INTO fn_calls(
                    function, kind, schema_version, schema_sha256, text_sha256, actor,
                    called_at, parameters_sha256, outcome, answer, answer_sha256, elapsed_ms
                ) VALUES (?, 'sql', 1, 's', 't', '{}', 1, 'p', 'answered', '{}', 'h', ?)
                """,
                (fn_name, elapsed_ms),
            )
        con.commit()
    finally:
        con.close()


def load_line(
    t: dt.datetime,
    agents_slice: dict | None,
    load1: float = 0.5,
    cpus: int = 4,
) -> str:
    return (
        json.dumps(
            {"at": at(t), "load1": load1, "cpus": cpus, "agents_slice": agents_slice},
            separators=(",", ":"),
        )
        + "\n"
    )


class Base(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="test-size-report-"))
        self.store_dir = self.tmp / "store"
        self.store_dir.mkdir()
        self.load_series = self.tmp / "measure" / "load.jsonl"
        self.out = self.tmp / "measure" / "size-report.jsonl"

    def tearDown(self) -> None:
        # Ensure any read-only test dirs/files are removable on teardown.
        for root, dirs, files in os.walk(self.tmp):
            os.chmod(root, 0o700)
            for d in dirs:
                os.chmod(os.path.join(root, d), 0o700)
            for f in files:
                os.chmod(os.path.join(root, f), 0o600)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def run_main(self, extra: list[str] | None = None, now: dt.datetime = NOW) -> int:
        argv = [
            "--store-dir",
            str(self.store_dir),
            "--load-series",
            str(self.load_series),
            "--output",
            str(self.out),
        ]
        if extra:
            argv.extend(extra)
        return MOD.main(argv, now=now)

    def lines(self) -> list[dict]:
        return [json.loads(x) for x in self.out.read_text(encoding="utf-8").splitlines()]


# spec: specs/ap/measure.md#R30
class TestSizeReportStore(Base):
    def test_live_heads_table_bytes_and_fn_p95_ms(self) -> None:
        make_domain_db(
            self.store_dir / "work.sqlite",
            heads=[
                ("unit", "u1", 0),
                ("unit", "u2", 0),
                ("unit", "u3", 1),  # retracted: excluded
                ("run", "r1", 0),
            ],
            fn_calls=[
                ("sql_work_brief", 10),
                ("sql_work_brief", 20),
                ("sql_work_brief", 30),
                ("sql_work_brief", 40),
                ("sql_work_brief", 200),
                ("cost", 50),
                ("cost", 70),
            ],
        )
        self.assertEqual(self.run_main(), 0)
        (rec,) = self.lines()
        self.assertEqual(rec["at"], at(NOW))
        self.assertEqual(rec["work_backend"], "sqlite")
        work = rec["domains"]["work"]
        self.assertEqual(work["live_heads_by_type"], {"run": 1, "unit": 2})
        self.assertGreater(work["table_bytes"]["heads"], 0)
        self.assertGreater(work["table_bytes"]["fn_calls"], 0)
        self.assertEqual(
            work["fn_p95_ms"],
            {
                "cost": {"count": 2, "median_ms": 60.0, "p95_ms": 70.0},
                "sql_work_brief": {"count": 5, "median_ms": 30.0, "p95_ms": 200.0},
            },
        )
        self.assertEqual(work["partition_triggers"], [])
        # On sqlite backend, typed_column_triggers never fires even though sql_work_brief p95 > 100.0.
        self.assertEqual(work["typed_column_triggers"], [])
        self.assertEqual(stat.S_IMODE(self.out.stat().st_mode), 0o600)

    def test_reads_sqlite_strictly_read_only_without_modifying_store(self) -> None:
        db = self.store_dir / "work.sqlite"
        make_domain_db(db, heads=[("unit", "u1", 0)], fn_calls=[("cost", 12)])
        before_bytes = db.read_bytes()
        before_mtime = db.stat().st_mtime_ns
        # Make file and directory read-only; any write attempt would fail with PermissionError/OperationalError.
        os.chmod(db, 0o444)
        os.chmod(self.store_dir, 0o555)
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(db.read_bytes(), before_bytes)
        self.assertEqual(db.stat().st_mtime_ns, before_mtime)
        self.assertEqual(sorted(p.name for p in self.store_dir.iterdir()), ["work.sqlite"])

    def test_partition_and_typed_column_triggers(self) -> None:
        # H4: partition_triggers fires strictly above 5 GiB.
        self.assertEqual(MOD.evaluate_partition_triggers({"history": FIVE_GIB}), [])
        self.assertEqual(
            MOD.evaluate_partition_triggers({"history": FIVE_GIB + 1, "heads": 100}),
            [{"table": "history", "bytes": FIVE_GIB + 1, "threshold_bytes": FIVE_GIB}],
        )

        # H5: typed_column_triggers never fires on sqlite, fires on pg with generated_column_speedup: null.
        self.assertEqual(
            MOD.evaluate_typed_column_triggers(
                "sqlite",
                {"unit": 150_000},
                {"sql_work_brief": {"count": 20, "median_ms": 50.0, "p95_ms": 150.0}},
            ),
            [],
        )
        pg_triggers = MOD.evaluate_typed_column_triggers(
            "pg",
            {"unit": 60_000, "run": 40_001},
            {
                "fast_fn": {"count": 10, "median_ms": 5.0, "p95_ms": 100.0},
                "slow_fn": {"count": 10, "median_ms": 50.0, "p95_ms": 100.1},
            },
        )
        self.assertEqual(
            pg_triggers,
            [
                {
                    "reason": "live_heads",
                    "live_heads": 100_001,
                    "threshold": 100_000,
                    "generated_column_speedup": None,
                },
                {
                    "reason": "fn_p95_ms",
                    "function": "slow_fn",
                    "p95_ms": 100.1,
                    "threshold_ms": 100.0,
                    "generated_column_speedup": None,
                },
            ],
        )

    def test_work_backend_pg_triggers_end_to_end(self) -> None:
        make_domain_db(
            self.store_dir / "work.sqlite",
            heads=[("unit", "u1", 0)],
            fn_calls=[("sql_waste", 150)],
        )
        self.assertEqual(self.run_main(["--work-backend", "pg"]), 0)
        (rec,) = self.lines()
        self.assertEqual(rec["work_backend"], "pg")
        self.assertEqual(
            rec["domains"]["work"]["typed_column_triggers"],
            [
                {
                    "reason": "fn_p95_ms",
                    "function": "sql_waste",
                    "p95_ms": 150.0,
                    "threshold_ms": 100.0,
                    "generated_column_speedup": None,
                }
            ],
        )


class TestAgentsSliceWindow(Base):
    def write_load_series(self, rows: list[str]) -> None:
        self.load_series.parent.mkdir(parents=True, exist_ok=True)
        self.load_series.write_text("".join(rows), encoding="utf-8")

    def test_window_filtering_kernel_bytes_fallback_and_ceiling(self) -> None:
        rows = [
            "not json\n",
            # Older than 3-day window -> ignored even though huge.
            load_line(
                NOW - dt.timedelta(days=4),
                {
                    "current_bytes": 10 * GIB,
                    "anon_bytes": 9 * GIB,
                    "file_bytes": 1 * GIB,
                    "kernel_bytes": 100 * MIB,
                    "high_events": 999,
                },
            ),
            # Null agents_slice -> ignored.
            load_line(NOW - dt.timedelta(hours=10), None),
            # Sample 1: has explicit kernel_bytes -> anon_plus_kernel = 1000 + 200 = 1200 MiB.
            load_line(
                NOW - dt.timedelta(days=2),
                {
                    "current_bytes": 2000 * MIB,
                    "anon_bytes": 1000 * MIB,
                    "file_bytes": 500 * MIB,
                    "kernel_bytes": 200 * MIB,
                    "high_events": 3,
                },
            ),
            # Sample 2: kernel_bytes absent -> fallback max(0, current - file) = 2600 - 600 = 2000 MiB.
            load_line(
                NOW - dt.timedelta(days=1),
                {
                    "current_bytes": 2600 * MIB,
                    "anon_bytes": 1800 * MIB,
                    "file_bytes": 600 * MIB,
                    "high_events": 10,
                },
            ),
        ]
        self.write_load_series(rows)
        self.assertEqual(self.run_main(), 0)
        (rec,) = self.lines()
        sl = rec["agents_slice"]
        self.assertEqual(sl["window_days"], 3)
        self.assertEqual(sl["samples"], 2)
        self.assertEqual(sl["p99_anon_plus_kernel_bytes"], 2000 * MIB)
        self.assertEqual(sl["p99_anon_bytes"], 1800 * MIB)
        self.assertEqual(sl["p99_file_bytes"], 600 * MIB)
        self.assertEqual(sl["max_high_events"], 10)
        self.assertEqual(sl["high_events_delta"], 7)
        self.assertEqual(sl["recommended_slice_ceiling_bytes"], 2000 * MIB + 512 * MIB)
        self.assertEqual(sl["memory_max_cap_bytes"], FIVE_GIB)
        self.assertEqual(sl["ap_pg_limit_bytes"], AP_PG_LIMIT)
        self.assertEqual(sl["host_budget_cap_bytes"], SIX_HALF_GIB)
        self.assertLessEqual(sl["recommended_slice_ceiling_bytes"], FIVE_GIB)
        self.assertLessEqual(sl["recommended_slice_ceiling_bytes"] + sl["ap_pg_limit_bytes"], SIX_HALF_GIB)

    def test_recommended_ceiling_is_capped_at_5_gib_and_6_5_gib_host_budget(self) -> None:
        self.write_load_series(
            [
                load_line(
                    NOW - dt.timedelta(hours=1),
                    {
                        "current_bytes": 7 * GIB,
                        "anon_bytes": 4800 * MIB,
                        "file_bytes": 500 * MIB,
                        "kernel_bytes": 300 * MIB,
                        "high_events": 42,
                    },
                )
            ]
        )
        self.assertEqual(self.run_main(), 0)
        (rec,) = self.lines()
        sl = rec["agents_slice"]
        self.assertEqual(sl["recommended_slice_ceiling_bytes"], FIVE_GIB)
        self.assertEqual(sl["recommended_slice_ceiling_bytes"] + sl["ap_pg_limit_bytes"], SIX_HALF_GIB)

    def test_absent_load_series_yields_zero_samples_and_null_ceiling(self) -> None:
        self.assertEqual(self.run_main(), 0)
        (rec,) = self.lines()
        sl = rec["agents_slice"]
        self.assertEqual(sl["samples"], 0)
        self.assertIsNone(sl["p99_anon_plus_kernel_bytes"])
        self.assertIsNone(sl["p99_anon_bytes"])
        self.assertIsNone(sl["p99_file_bytes"])
        self.assertIsNone(sl["max_high_events"])
        self.assertIsNone(sl["high_events_delta"])
        self.assertIsNone(sl["recommended_slice_ceiling_bytes"])
        self.assertEqual(sl["memory_max_cap_bytes"], FIVE_GIB)
        self.assertEqual(sl["host_budget_cap_bytes"], SIX_HALF_GIB)
        self.assertEqual(sl["ap_pg_limit_bytes"], AP_PG_LIMIT)


class TestCommandLineAndRetention(Base):
    def cli(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_cli_quiet_by_default_and_prints_with_flag(self) -> None:
        make_domain_db(self.store_dir / "work.sqlite", heads=[("unit", "u1", 0)])
        p1 = self.cli(
            "--store-dir",
            str(self.store_dir),
            "--load-series",
            str(self.load_series),
            "--output",
            str(self.out),
        )
        self.assertEqual(p1.returncode, 0, p1.stderr)
        self.assertEqual(p1.stdout, "")
        self.assertEqual(p1.stderr, "")

        p2 = self.cli(
            "--store-dir",
            str(self.store_dir),
            "--load-series",
            str(self.load_series),
            "--output",
            str(self.out),
            "--print",
        )
        self.assertEqual(p2.returncode, 0, p2.stderr)
        self.assertEqual(p2.stderr, "")
        printed = json.loads(p2.stdout.strip())
        self.assertEqual(len(self.lines()), 2)
        self.assertEqual(self.lines()[-1], printed)

    def test_errors_are_one_line_on_stderr_and_exit_1(self) -> None:
        cases = [
            ["--store-dir", str(self.tmp / "no-such-dir"), "--output", str(self.out)],
            ["--store-dir", str(self.store_dir), "--window-days", "0", "--output", str(self.out)],
            ["--store-dir", str(self.store_dir), "--output", str(self.tmp)],
        ]
        for args in cases:
            proc = self.cli(*args)
            self.assertEqual(proc.returncode, 1, args)
            self.assertEqual(proc.stdout, "", args)
            self.assertEqual(len(proc.stderr.splitlines()), 1, (args, proc.stderr))
            self.assertTrue(proc.stderr.startswith("error: "), (args, proc.stderr))

    def test_retention_rewrites_when_oldest_line_exceeds_31_days(self) -> None:
        self.out.parent.mkdir(parents=True, exist_ok=True)
        old_line = json.dumps({"at": at(NOW - dt.timedelta(days=32)), "work_backend": "sqlite"}) + "\n"
        recent_line = json.dumps({"at": at(NOW - dt.timedelta(days=5)), "work_backend": "sqlite"}) + "\n"
        self.out.write_text("not json\n" + old_line + recent_line, encoding="utf-8")
        os.chmod(self.out, 0o600)
        before_ino = self.out.stat().st_ino
        self.assertEqual(self.run_main(), 0)
        self.assertNotEqual(self.out.stat().st_ino, before_ino)
        self.assertEqual(stat.S_IMODE(self.out.stat().st_mode), 0o600)
        raw_lines = self.out.read_text(encoding="utf-8").splitlines()
        self.assertEqual(raw_lines[0], "not json")
        kept = [json.loads(x) for x in raw_lines[1:]]
        self.assertEqual(len(kept), 2)
        self.assertEqual(kept[0]["at"], at(NOW - dt.timedelta(days=5)))
        self.assertEqual(kept[1]["at"], at(NOW))


class TestUnitsAndDocs(unittest.TestCase):
    @staticmethod
    def value(text: str, key: str) -> list[str]:
        return [x.split("=", 1)[1] for x in text.splitlines() if x.startswith(key + "=")]

    def test_service_and_timer_contract(self) -> None:
        svc = (DEPLOY_DIR / "ap-size-report.service").read_text(encoding="utf-8")
        tmr = (DEPLOY_DIR / "ap-size-report.timer").read_text(encoding="utf-8")
        svc_lines = svc.splitlines()
        self.assertEqual(self.value(svc, "Type"), ["oneshot"])
        self.assertEqual(self.value(svc, "Slice"), ["agents.slice"])
        self.assertEqual(self.value(svc, "Nice"), ["19"])
        self.assertEqual(self.value(svc, "IOSchedulingClass"), ["idle"])
        self.assertEqual(self.value(svc, "CPUQuota"), ["15%"])
        self.assertEqual(self.value(svc, "TimeoutStartSec"), ["300"])
        self.assertNotIn("Environment=ONT_ROLE=", svc)
        for line in (
            "NoNewPrivileges=yes",
            "ProtectKernelModules=yes",
            "ProtectKernelLogs=yes",
            "ProtectKernelTunables=yes",
            "ProtectControlGroups=yes",
            "ProtectHostname=yes",
            "LockPersonality=yes",
            "RestrictRealtime=yes",
            "RestrictSUIDSGID=yes",
            "SystemCallArchitectures=native",
            "ProtectSystem=full",
        ):
            self.assertEqual(svc_lines.count(line), 1, line)
        self.assertEqual(self.value(tmr, "OnCalendar"), ["*-*-* 03:50:00 UTC"])
        self.assertEqual(self.value(tmr, "Persistent"), ["true"])
        self.assertEqual(self.value(tmr, "WantedBy"), ["timers.target"])

    def test_deploy_readme_documents_size_report(self) -> None:
        text = DEPLOY_README.read_text(encoding="utf-8")
        self.assertIn("ap-size-report.service", text)
        self.assertIn("ap-size-report.timer", text)
        self.assertIn("/var/lib/agent-platform/measure/size-report.jsonl", text)
        self.assertIn("## Daily size report", text)


if __name__ == "__main__":
    unittest.main()
