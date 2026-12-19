"""Tests for scripts/ap-store-cutover (plan, run, rollback, verify-dump)."""
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import unittest
from collections import namedtuple
from contextlib import redirect_stdout
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-store-cutover"
NOW = datetime(2026, 12, 19, 1, 0, 0, tzinfo=timezone.utc)
NOW_STR = "2026-12-19T01:00:00Z"
DISK_USAGE = namedtuple("usage", ["total", "used", "free"])


def load_module():
    loader = importlib.machinery.SourceFileLoader("ap_store_cutover", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def parse_jsonl(text):
    lines = [ln.strip() for ln in text.splitlines() if ln.strip()]
    return [json.loads(ln) for ln in lines]


def write_exec(path, body):
    path.write_text(body, encoding="utf-8")
    os.chmod(path, 0o755)


def make_test_sqlite(path, history_seq=10, action_seq=5, fn_seq=3):
    conn = sqlite3.connect(str(path))
    try:
        conn.execute("CREATE TABLE history (sequence INTEGER PRIMARY KEY)")
        conn.execute("CREATE TABLE action_log (seq INTEGER PRIMARY KEY)")
        conn.execute("CREATE TABLE fn_calls (seq INTEGER PRIMARY KEY)")
        if history_seq:
            conn.execute("INSERT INTO history(sequence) VALUES (?)", (history_seq,))
        if action_seq:
            conn.execute("INSERT INTO action_log(seq) VALUES (?)", (action_seq,))
        if fn_seq:
            conn.execute("INSERT INTO fn_calls(seq) VALUES (?)", (fn_seq,))
        conn.commit()
    finally:
        conn.close()


class CutoverTestBase(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="test-cutover-"))
        self.store = self.tmp / "store"
        self.store.mkdir(mode=0o700)
        self.sqlite_file = self.store / "work.sqlite"
        make_test_sqlite(self.sqlite_file)
        self.orig_sqlite_bytes = self.sqlite_file.read_bytes()
        self.socket_dir = self.tmp / "pgsock"
        self.socket_dir.mkdir(mode=0o700)
        self.unit_dir = self.tmp / "units"
        self.unit_dir.mkdir(mode=0o700)
        self.scripts_dir = self.tmp / "scripts"
        self.scripts_dir.mkdir(mode=0o700)
        self.bin_dir = self.tmp / "bin"
        self.bin_dir.mkdir(mode=0o700)
        self.state_dir = self.tmp / "fake-state"
        self.state_dir.mkdir(mode=0o700)
        self.questions_dir = self.tmp / "questions"
        self.questions_dir.mkdir(mode=0o700)
        (self.questions_dir / "cases.json").write_text(json.dumps([{"id": "q1"}]), encoding="utf-8")

        # All 4 consumer scripts with executable backend.json reference (not just a comment).
        for name in ("ap-storage-check", "ap-store-archive", "backup-store.sh", "restore-drill.sh"):
            (self.scripts_dir / name).write_text('#!/bin/sh\nMARKER="backend.json"\n', encoding="utf-8")

        # Three store units: ont-serve.service (active), ap-work.service (active), ap-work.timer (active),
        # plus an inactive unit and an unrelated unit that must NOT be matched.
        for unit, active, body in [
            ("ont-serve.service", True, f"ExecStart=/usr/bin/ont serve --sql-store {self.store}\n"),
            ("ap-work.service", True, f"Environment=ONT_STORE={self.store}\n"),
            ("ap-work.timer", True, f"# triggers store {self.store}/work.sqlite\n"),
            ("ap-idle.service", False, f"ExecStart=/usr/bin/echo {self.store}\n"),
            ("unrelated.service", True, f"ExecStart=/usr/bin/echo {self.store}-other\n"),
        ]:
            (self.unit_dir / unit).write_text(body, encoding="utf-8")
            (self.state_dir / f"{unit}.state").write_text("active\n" if active else "inactive\n", encoding="utf-8")

        self.ctl_log = self.state_dir / "systemctl.log"
        self.corpus_log = self.state_dir / "corpus.log"
        self.docker_log = self.state_dir / "docker.log"
        self.psql_log = self.state_dir / "psql.log"
        self.psql_calls = self.state_dir / "psql.calls"

        self.fake_psql = self.bin_dir / "psql"
        write_exec(
            self.fake_psql,
            f"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
log = Path({str(self.psql_log)!r})
calls_file = Path({str(self.psql_calls)!r})
sql = sys.stdin.read()
n = int(calls_file.read_text()) if calls_file.exists() else 0
n += 1
calls_file.write_text(str(n))
with log.open("a") as fh:
    fh.write(json.dumps({{"args": sys.argv[1:], "sql": sql}}) + "\\n")
if os.environ.get("FAKE_PG_DRIFT") == "1" and n >= 2:
    print(json.dumps({{"history.sequence": 21, "action_log.seq": 9}}))
else:
    print(json.dumps({{"history.sequence": 20, "action_log.seq": 8}}))
sys.exit(0)
""",
        )

        self.fake_systemctl = self.bin_dir / "systemctl"
        write_exec(
            self.fake_systemctl,
            f"""#!/usr/bin/env python3
import os, sys
from pathlib import Path
state_dir = Path({str(self.state_dir)!r})
log = Path({str(self.ctl_log)!r})
verb, unit = sys.argv[1], sys.argv[2]
with log.open("a") as fh:
    fh.write(f"{{verb}} {{unit}}\\n")
sf = state_dir / f"{{unit}}.state"
fail_stop = os.environ.get("FAKE_FAIL_STOP", "")
stuck_unit = os.environ.get("FAKE_STUCK_UNIT", "")
if verb == "is-active":
    st = sf.read_text().strip() if sf.exists() else "inactive"
    print(st)
    sys.exit(0 if st == "active" else 3)
elif verb == "stop":
    if unit == fail_stop:
        sys.stderr.write("cannot stop\\n")
        sys.exit(1)
    if unit != stuck_unit:
        sf.write_text("inactive\\n")
    sys.exit(0)
elif verb == "start":
    sf.write_text("active\\n")
    sys.exit(0)
sys.exit(2)
""",
        )

        self.fake_corpus = self.bin_dir / "ont-pg-corpus"
        write_exec(
            self.fake_corpus,
            f"""#!/usr/bin/env python3
import json, os, sqlite3, sys
from pathlib import Path
log = Path({str(self.corpus_log)!r})
with log.open("a") as fh:
    fh.write(json.dumps(sys.argv[1:]) + "\\n")
verb = sys.argv[1]
mode = os.environ.get("FAKE_CORPUS_MODE", "ok")
if verb == "sync-and-bench":
    if mode == "copy_fail":
        sys.stderr.write("connection refused\\n")
        print(json.dumps({{"ok": False}}))
        sys.exit(1)
    if mode == "verify_fail":
        print(json.dumps({{
            "ok": True,
            "pin": {{"domain": "work", "version": 51, "sha256": "abc", "equal": True}},
            "copy": {{"ms": 120.5, "rows": 42}},
            "reconcile": {{
                "tables": {{"heads": {{"equal": False}}}},
                "sequences": {{
                    "history.sequence": {{"sqlite": 10, "pg": 10, "equal": True}},
                    "action_log.seq": {{"sqlite": 5, "pg": 5, "equal": True}},
                    "fn_calls.seq": {{"sqlite": 3, "pg": 3, "equal": True}}
                }}
            }}
        }}))
        sys.exit(0)
    if mode == "pin_fail":
        print(json.dumps({{
            "ok": True,
            "pin": {{"domain": "work", "version": 51, "sha256": "abc", "equal": False}},
            "copy": {{"ms": 120.5, "rows": 42}},
            "reconcile": {{
                "tables": {{"heads": {{"equal": True}}}},
                "sequences": {{
                    "history.sequence": {{"sqlite": 10, "pg": 10, "equal": True}},
                    "action_log.seq": {{"sqlite": 5, "pg": 5, "equal": True}},
                    "fn_calls.seq": {{"sqlite": 3, "pg": 3, "equal": True}}
                }}
            }}
        }}))
        sys.exit(0)
    if mode == "drift":
        sqlite_dir = Path(sys.argv[sys.argv.index("--sqlite-dir") + 1])
        conn = sqlite3.connect(str(sqlite_dir / "work.sqlite"))
        conn.execute("INSERT INTO history(sequence) VALUES (11)")
        conn.commit()
        conn.close()
    print(json.dumps({{
        "ok": True,
        "pin": {{"domain": "work", "version": 51, "sha256": "abc", "equal": True}},
        "copy": {{"ms": 120.5, "rows": 42}},
        "reconcile": {{
            "tables": {{"heads": {{"sqlite": 10, "pg": 10, "equal": True}}, "action_log": {{"sqlite": 5, "pg": 5, "equal": True}}}},
            "history_sha256": {{"sqlite": "deadbeef", "pg": "deadbeef", "equal": True}},
            "sequences": {{
                "history.sequence": {{"sqlite": 10, "pg": 10, "equal": True}},
                "action_log.seq": {{"sqlite": 5, "pg": 5, "equal": True}},
                "fn_calls.seq": {{"sqlite": 3, "pg": 3, "equal": True}}
            }}
        }}
    }}))
    sys.exit(0)
elif verb == "export":
    to = sys.argv[sys.argv.index("--to") + 1]
    if mode == "export_fail":
        sys.stderr.write("export boom\\n")
        print(json.dumps({{"ok": False, "pin": {{"equal": False}}, "reconcile": {{}}}}))
        sys.exit(1)
    if mode == "export_mismatch":
        Path(to).write_bytes(b"sqlite-bad")
        print(json.dumps({{"ok": True, "pin": {{"equal": True}}, "reconcile": {{"tables": {{"equal": False}}}}}}))
        sys.exit(0)
    conn = sqlite3.connect(to)
    conn.execute("CREATE TABLE history (sequence INTEGER PRIMARY KEY)")
    conn.execute("CREATE TABLE action_log (seq INTEGER PRIMARY KEY)")
    conn.execute("CREATE TABLE fn_calls (seq INTEGER PRIMARY KEY)")
    conn.execute("INSERT INTO history(sequence) VALUES (20)")
    conn.execute("INSERT INTO action_log(seq) VALUES (8)")
    conn.execute("INSERT INTO fn_calls(seq) VALUES (3)")
    conn.commit()
    conn.close()
    if mode == "export_leaves_wal":
        Path(to + "-wal").write_bytes(b"stale-wal")
    print(json.dumps({{
        "ok": True,
        "rows": 45,
        "export_ms": 88.2,
        "pin": {{"domain": "work", "version": 51, "sha256": "abc", "equal": True}},
        "reconcile": {{"tables": {{"heads": {{"equal": True}}}}}}
    }}))
    sys.exit(0)
sys.exit(2)
""",
        )

        self.fake_docker = self.bin_dir / "docker"
        write_exec(
            self.fake_docker,
            f"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
log = Path({str(self.docker_log)!r})
args = sys.argv[1:]
stdin_data = sys.stdin.buffer.read()
with log.open("a") as fh:
    fh.write(json.dumps({{"args": args, "stdin": stdin_data.decode("utf-8", "replace")[:200]}}) + "\\n")
mode = os.environ.get("FAKE_DOCKER_MODE", "ok")
if "pg_restore" in args:
    if mode == "restore_fail":
        sys.stderr.write("corrupt archive\\n")
        sys.exit(1)
    sys.exit(0)
if "psql" in args:
    sql = stdin_data.decode("utf-8", "replace")
    if "CREATE DATABASE" in sql:
        if mode == "create_fail":
            sys.stderr.write("create boom\\n")
            sys.exit(1)
        sys.exit(0)
    if "DROP DATABASE" in sql:
        sys.exit(0)
    if "SELECT json_build_object" in sql:
        if mode == "query_fail":
            sys.stderr.write("relation missing\\n")
            sys.exit(1)
        print(json.dumps({{
            "heads_count": 100,
            "heads_latest_sequence": 250,
            "history_count": 250,
            "history_latest_sequence": 250,
            "action_log_count": 75,
            "action_log_latest_seq": 75
        }}))
        sys.exit(0)
sys.exit(2)
""",
        )

        self.rehearsal = self.tmp / "rehearsal.json"
        self.write_rehearsal()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def write_rehearsal(self, ok=True, age_days=1, bench_ok=True, failed=0, checked=10, passed=10, as_jsonl=False):
        ts = (NOW - timedelta(days=age_days)).strftime("%Y-%m-%dT%H:%M:%SZ")
        if as_jsonl:
            lines = [
                json.dumps({"step": "start", "ok": True, "ms": 0}),
                json.dumps({"step": "bench_gate", "ok": True, "pass": bench_ok, "checked": checked, "passed": passed, "failed": failed}),
                json.dumps({
                    "ok": ok,
                    "finished_at": ts,
                    "gate": [{"command": "ap status --sql-brief", "pass": True}],
                    "functions_gate": {"ok": bench_ok, "checked": checked, "passed": passed, "failed": failed, "failures": []},
                }),
            ]
            self.rehearsal.write_text("\n".join(lines) + "\n", encoding="utf-8")
        else:
            doc = {
                "ok": ok,
                "finished_at": ts,
                "bench_gate": {"ok": bench_ok, "checked": checked, "passed": passed, "failed": failed, "failures": []},
            }
            self.rehearsal.write_text(json.dumps(doc), encoding="utf-8")

    def base_args(self, cmd, include_rehearsal=True):
        args = [
            cmd,
            "--store", str(self.store),
            "--pg-socket", str(self.socket_dir),
            "--pg-db", "ont_work",
            "--pg-user", "ont_engine",
            "--domain", "work",
            "--unit-dir", str(self.unit_dir),
            "--scripts-dir", str(self.scripts_dir),
            "--ont-pg-corpus", str(self.fake_corpus),
            "--now", NOW_STR,
        ]
        if include_rehearsal:
            args.extend(["--rehearsal", str(self.rehearsal)])
        return args

    def invoke(self, args, extra_env=None):
        env = dict(os.environ)
        env["PATH"] = str(self.bin_dir) + os.pathsep + env.get("PATH", "")
        if extra_env:
            env.update(extra_env)
        cp = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT)] + args,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
            timeout=30,
        )
        return cp, parse_jsonl(cp.stdout.decode("utf-8"))


class TestPlan(CutoverTestBase):
    def test_plan_dry_run_passes_and_mutates_nothing(self):
        cp, lines = self.invoke(self.base_args("plan") + ["--min-free-mib", "1"])
        self.assertEqual(cp.returncode, 0, lines)
        self.assertTrue(lines[-1]["ok"])
        self.assertEqual(lines[-1]["mode"], "plan")
        units_step = next(r for r in lines if r.get("step") == "units")
        self.assertEqual(units_step["active"], ["ap-work.service", "ap-work.timer", "ont-serve.service"])
        self.assertEqual(units_step["inactive"], ["ap-idle.service"])
        self.assertNotIn("unrelated.service", units_step["units"])
        # No flags/markers written and no stop/start called.
        self.assertFalse((self.store / "freeze.json").exists())
        self.assertFalse((self.store / "backend.json").exists())
        self.assertFalse((self.store / "schema-freeze.json").exists())
        ctl = self.ctl_log.read_text() if self.ctl_log.exists() else ""
        self.assertNotIn("stop ", ctl)
        self.assertNotIn("start ", ctl)

    def test_plan_accepts_rehearse_jsonl_and_rejects_failed_latency_gate(self):
        self.write_rehearsal(as_jsonl=True)
        cp, lines = self.invoke(self.base_args("plan") + ["--min-free-mib", "1"])
        self.assertEqual(cp.returncode, 0, lines)
        self.assertTrue(lines[-1]["ok"])

        bad_lines = [
            json.dumps({
                "ok": True,
                "finished_at": NOW_STR,
                "gate": [{"command": "ap work", "pass": False}],
                "functions_gate": {"ok": True, "checked": 5, "passed": 5, "failed": 0},
            })
        ]
        self.rehearsal.write_text("\n".join(bad_lines) + "\n", encoding="utf-8")
        cp, lines = self.invoke(self.base_args("plan") + ["--min-free-mib", "1"])
        self.assertEqual(cp.returncode, 1)
        self.assertFalse(lines[-1]["ok"])
        self.assertEqual(lines[-1]["error"]["step"], "rehearsal")

    def test_plan_rejects_stale_and_failed_rehearsal(self):
        for kwargs in [
            {"age_days": 8},
            {"ok": False},
            {"bench_ok": False},
            {"failed": 1, "passed": 9, "checked": 10},
            {"checked": 0, "passed": 0, "failed": 0},
        ]:
            self.write_rehearsal(**kwargs)
            cp, lines = self.invoke(self.base_args("plan") + ["--min-free-mib", "1"])
            self.assertEqual(cp.returncode, 1, kwargs)
            self.assertFalse(lines[-1]["ok"], kwargs)
            self.assertEqual(lines[-1]["error"]["step"], "rehearsal", kwargs)

    def test_plan_rejects_missing_backend_json_awareness(self):
        (self.scripts_dir / "backup-store.sh").write_text("#!/bin/sh\necho sqlite-only\n", encoding="utf-8")
        cp, lines = self.invoke(self.base_args("plan") + ["--min-free-mib", "1"])
        self.assertEqual(cp.returncode, 1)
        self.assertEqual(lines[-1]["error"]["step"], "consumers")
        step = next(r for r in lines if r.get("step") == "consumers")
        self.assertEqual(step["missing_backend_json"], ["backup-store.sh"])

        # Comment-only mention of backend.json must also fail.
        (self.scripts_dir / "backup-store.sh").write_text(
            '#!/bin/sh\n# reads backend.json\n"""backend.json"""\necho sqlite-only # backend.json\n',
            encoding="utf-8",
        )
        cp, lines = self.invoke(self.base_args("plan") + ["--min-free-mib", "1"])
        self.assertEqual(cp.returncode, 1)
        self.assertEqual(lines[-1]["error"]["step"], "consumers")

    def test_plan_discovers_dropins_explicit_units_and_default_store_ont_serve(self):
        dropin_dir = self.unit_dir / "custom-dropin.service.d"
        dropin_dir.mkdir()
        (self.unit_dir / "custom-dropin.service").write_text("ExecStart=/bin/true\n", encoding="utf-8")
        (dropin_dir / "override.conf").write_text(f"Environment=ONT_STORE={self.store}\n", encoding="utf-8")
        cp, lines = self.invoke(
            self.base_args("plan") + ["--min-free-mib", "1", "--unit", "extra-manual.service"]
        )
        self.assertEqual(cp.returncode, 0, lines)
        units_step = next(r for r in lines if r.get("step") == "units")
        self.assertIn("custom-dropin.service", units_step["units"])
        self.assertIn("extra-manual.service", units_step["units"])

        # DEFAULT_STORE must match ont-serve.service even without explicit store path,
        # and must refuse when ont-serve.service is missing.
        mod = load_module()
        default_units = self.tmp / "default-units"
        default_units.mkdir()
        (default_units / "other.service").write_text("ExecStart=/bin/true\n", encoding="utf-8")
        with self.assertRaises(mod.StepError):
            mod.find_store_units(str(default_units), mod.DEFAULT_STORE)
        (default_units / "ont-serve.service").write_text(
            "ExecStart=ont serve --bind 127.0.0.1:7432\n",
            encoding="utf-8",
        )
        found = mod.find_store_units(str(default_units), mod.DEFAULT_STORE)
        self.assertEqual(found, ["ont-serve.service"])

    def test_plan_rejects_existing_backend_marker_unless_rollback(self):
        (self.store / "backend.json").write_text('{"backend":"postgresql"}\n', encoding="utf-8")
        cp, lines = self.invoke(self.base_args("plan") + ["--min-free-mib", "1"])
        self.assertEqual(cp.returncode, 1)
        self.assertEqual(lines[-1]["error"]["step"], "store")

        cp, lines = self.invoke(self.base_args("plan") + ["--min-free-mib", "1", "--rollback"])
        self.assertEqual(cp.returncode, 0, lines)

    def test_plan_enforces_10_gib_default_disk_floor(self):
        mod = load_module()
        nine_gib = 9 * 1024 * 1024 * 1024
        ten_gib = 10 * 1024 * 1024 * 1024
        with mock.patch.dict(os.environ, {"PATH": str(self.bin_dir) + os.pathsep + os.environ.get("PATH", "")}):
            with mock.patch.object(shutil, "disk_usage", return_value=DISK_USAGE(100, 91, nine_gib)):
                buf = io.StringIO()
                with redirect_stdout(buf):
                    rc = mod.main(self.base_args("plan"))
                lines = parse_jsonl(buf.getvalue())
                self.assertEqual(rc, 1)
                self.assertEqual(lines[-1]["error"]["step"], "disk")

            with mock.patch.object(shutil, "disk_usage", return_value=DISK_USAGE(100, 90, ten_gib)):
                buf = io.StringIO()
                with redirect_stdout(buf):
                    rc = mod.main(self.base_args("plan"))
                lines = parse_jsonl(buf.getvalue())
                self.assertEqual(rc, 0, lines)
                self.assertTrue(lines[-1]["ok"])


class TestRun(CutoverTestBase):
    def test_run_requires_confirm(self):
        cp, lines = self.invoke(self.base_args("run") + ["--min-free-mib", "1"])
        self.assertEqual(cp.returncode, 2)
        self.assertEqual(lines[-1]["error"]["step"], "confirm")
        self.assertFalse((self.store / "freeze.json").exists())

    def test_run_refuses_questions_dir_as_unsupported(self):
        cp, lines = self.invoke(
            self.base_args("run") + ["--min-free-mib", "1", "--questions-dir", str(self.questions_dir), "--confirm"]
        )
        self.assertEqual(cp.returncode, 2)
        self.assertEqual(lines[-1]["error"]["step"], "questions_check_unsupported")
        self.assertFalse((self.store / "freeze.json").exists())

    def test_run_refuses_if_active_unit_fails_to_stop_or_stays_active(self):
        for env in [{"FAKE_FAIL_STOP": "ap-work.service"}, {"FAKE_STUCK_UNIT": "ap-work.timer"}]:
            for unit in ("ont-serve.service", "ap-work.service", "ap-work.timer"):
                (self.state_dir / f"{unit}.state").write_text("active\n", encoding="utf-8")
            cp, lines = self.invoke(self.base_args("run") + ["--min-free-mib", "1", "--confirm"], extra_env=env)
            self.assertEqual(cp.returncode, 1, env)
            self.assertEqual(lines[-1]["error"]["step"], "stop_units")
            self.assertFalse((self.store / "freeze.json").exists())
            self.assertFalse((self.store / "backend.json").exists())
            self.assertEqual(self.sqlite_file.read_bytes(), self.orig_sqlite_bytes)

    def test_run_happy_path_writes_exact_r37_marker_and_soak_freeze(self):
        cp, lines = self.invoke(
            self.base_args("run") + ["--min-free-mib", "1", "--confirm"]
        )
        self.assertEqual(cp.returncode, 0, lines)
        final = lines[-1]
        self.assertTrue(final["ok"])
        self.assertEqual(final["mode"], "run")
        self.assertEqual(final["soak_until"], "2026-12-21T01:00:00Z")

        # freeze.json removed, schema-freeze.json and backend.json present (0600), work.sqlite kept.
        self.assertFalse((self.store / "freeze.json").exists())
        self.assertEqual(self.sqlite_file.read_bytes(), self.orig_sqlite_bytes)

        marker_path = self.store / "backend.json"
        sf_path = self.store / "schema-freeze.json"
        self.assertEqual(stat.S_IMODE(marker_path.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(sf_path.stat().st_mode), 0o600)

        marker = json.loads(marker_path.read_text(encoding="utf-8"))
        self.assertEqual(
            set(marker.keys()),
            {"backend", "socket_dir", "port", "database", "user", "domains"},
        )
        self.assertEqual(marker["backend"], "postgresql")
        self.assertEqual(marker["socket_dir"], str(self.socket_dir))
        self.assertEqual(marker["port"], 5432)
        self.assertEqual(marker["database"], "ont_work")
        self.assertEqual(marker["user"], "ont_engine")
        self.assertEqual(marker["domains"], [{"name": "work", "pg_schema": "work"}])

        sf = json.loads(sf_path.read_text(encoding="utf-8"))
        self.assertEqual(sf["domains"], ["work"])
        self.assertEqual(sf["started_at"], NOW_STR)
        self.assertEqual(sf["soak_until"], "2026-12-21T01:00:00Z")

        # Restart order: ont-serve.service FIRST, then remaining services, then timers.
        ctl_ops = self.ctl_log.read_text().splitlines()
        starts = [ln.split()[1] for ln in ctl_ops if ln.startswith("start ")]
        self.assertEqual(starts, ["ont-serve.service", "ap-work.service", "ap-work.timer"])
        stops = [ln.split()[1] for ln in ctl_ops if ln.startswith("stop ")]
        self.assertEqual(stops, ["ap-work.timer", "ap-work.service", "ont-serve.service"])

    def test_run_failure_before_marker_keeps_freeze_and_prints_recovery(self):
        for mode, expected_step in [
            ("copy_fail", "copy"),
            ("verify_fail", "verify"),
            ("pin_fail", "verify"),
            ("drift", "verify"),
        ]:
            if (self.store / "freeze.json").exists():
                (self.store / "freeze.json").unlink()
            for unit in ("ont-serve.service", "ap-work.service", "ap-work.timer"):
                (self.state_dir / f"{unit}.state").write_text("active\n", encoding="utf-8")
            cp, lines = self.invoke(
                self.base_args("run") + ["--min-free-mib", "1", "--confirm"],
                extra_env={"FAKE_CORPUS_MODE": mode},
            )
            self.assertEqual(cp.returncode, 1, mode)
            self.assertFalse(lines[-1]["ok"], mode)
            self.assertEqual(lines[-1]["error"]["step"], expected_step, mode)
            self.assertIn("recovery", lines[-1], mode)
            self.assertTrue((self.store / "freeze.json").exists(), mode)
            self.assertFalse((self.store / "backend.json").exists(), mode)
            self.assertFalse((self.store / "schema-freeze.json").exists(), mode)
            if mode != "drift":
                self.assertEqual(self.sqlite_file.read_bytes(), self.orig_sqlite_bytes, mode)
            else:
                verify_step = next(r for r in lines if r.get("step") == "verify")
                self.assertIn("drift:history.sequence", verify_step["sequence_drift"])
                self.assertIn("moved:history.sequence", verify_step["sequence_drift"])


class TestRollback(CutoverTestBase):
    def _cut_over(self):
        cp, lines = self.invoke(self.base_args("run") + ["--min-free-mib", "1", "--confirm"])
        self.assertEqual(cp.returncode, 0, lines)
        self.ctl_log.write_text("", encoding="utf-8")

    def test_rollback_refuses_without_confirm_or_schema_freeze_or_past_soak(self):
        self._cut_over()
        # No --confirm
        cp, lines = self.invoke(self.base_args("rollback", include_rehearsal=False))
        self.assertEqual(cp.returncode, 2)
        self.assertEqual(lines[-1]["error"]["step"], "confirm")

        # Past 48h soak without --force-after-soak
        args = self.base_args("rollback", include_rehearsal=False)
        args[args.index("--now") + 1] = "2026-12-22T01:00:00Z"
        cp, lines = self.invoke(args + ["--confirm"])
        self.assertEqual(cp.returncode, 1)
        self.assertEqual(lines[-1]["error"]["step"], "soak_check")
        self.assertTrue((self.store / "backend.json").exists())

        # Missing schema-freeze.json
        (self.store / "schema-freeze.json").unlink()
        cp, lines = self.invoke(self.base_args("rollback", include_rehearsal=False) + ["--confirm"])
        self.assertEqual(cp.returncode, 1)
        self.assertEqual(lines[-1]["error"]["step"], "soak_check")

    def test_rollback_within_soak_swaps_sqlite_and_removes_markers(self):
        self._cut_over()
        args = self.base_args("rollback", include_rehearsal=False)
        args[args.index("--now") + 1] = "2026-12-20T12:00:00Z"
        cp, lines = self.invoke(args + ["--confirm"])
        self.assertEqual(cp.returncode, 0, lines)
        self.assertTrue(lines[-1]["ok"])
        conn = sqlite3.connect(str(self.sqlite_file))
        try:
            self.assertEqual(conn.execute("SELECT max(sequence) FROM history").fetchone()[0], 20)
            self.assertEqual(conn.execute("SELECT max(seq) FROM action_log").fetchone()[0], 8)
        finally:
            conn.close()
        kept = Path(lines[-1]["kept_before"])
        self.assertEqual(kept.read_bytes(), self.orig_sqlite_bytes)
        self.assertFalse((self.store / "backend.json").exists())
        self.assertFalse((self.store / "freeze.json").exists())
        self.assertFalse((self.store / "schema-freeze.json").exists())
        starts = [ln.split()[1] for ln in self.ctl_log.read_text().splitlines() if ln.startswith("start ")]
        self.assertEqual(starts, ["ont-serve.service", "ap-work.service", "ap-work.timer"])
        psql_ops = [json.loads(ln) for ln in self.psql_log.read_text().splitlines()]
        self.assertEqual(len(psql_ops), 2)
        self.assertIn('LOCK TABLE "work".history, "work".action_log IN SHARE MODE', psql_ops[0]["sql"])

    def test_rollback_fails_closed_on_late_pg_write_drift(self):
        self._cut_over()
        cp, lines = self.invoke(
            self.base_args("rollback", include_rehearsal=False) + ["--confirm"],
            extra_env={"FAKE_PG_DRIFT": "1"},
        )
        self.assertEqual(cp.returncode, 1, lines)
        self.assertEqual(lines[-1]["error"]["step"], "export")
        export_step = next(r for r in lines if r.get("step") == "export")
        self.assertIn("pg_moved_during_export", export_step["sequence_drift"])
        self.assertIn("mismatch:history.sequence", export_step["sequence_drift"])
        self.assertIn("mismatch:action_log.seq", export_step["sequence_drift"])
        self.assertTrue((self.store / "backend.json").exists())
        self.assertTrue((self.store / "freeze.json").exists())
        self.assertTrue((self.store / "schema-freeze.json").exists())
        self.assertEqual(self.sqlite_file.read_bytes(), self.orig_sqlite_bytes)

    def test_rollback_refuses_stale_live_or_target_sidecars(self):
        self._cut_over()
        wal = self.store / "work.sqlite-wal"
        wal.write_bytes(b"stale-wal")
        cp, lines = self.invoke(self.base_args("rollback", include_rehearsal=False) + ["--confirm"])
        self.assertEqual(cp.returncode, 1)
        self.assertEqual(lines[-1]["error"]["step"], "soak_check")
        self.assertTrue((self.store / "backend.json").exists())
        wal.unlink()

        cp, lines = self.invoke(
            self.base_args("rollback", include_rehearsal=False) + ["--confirm"],
            extra_env={"FAKE_CORPUS_MODE": "export_leaves_wal"},
        )
        self.assertEqual(cp.returncode, 1)
        self.assertEqual(lines[-1]["error"]["step"], "swap")
        self.assertTrue((self.store / "backend.json").exists())
        self.assertEqual(self.sqlite_file.read_bytes(), self.orig_sqlite_bytes)

    def test_rollback_force_after_soak_and_export_failure_keeps_markers(self):
        self._cut_over()
        # Export failure keeps backend.json, freeze.json, schema-freeze.json and original sqlite.
        cp, lines = self.invoke(
            self.base_args("rollback", include_rehearsal=False) + ["--confirm"],
            extra_env={"FAKE_CORPUS_MODE": "export_mismatch"},
        )
        self.assertEqual(cp.returncode, 1)
        self.assertEqual(lines[-1]["error"]["step"], "export")
        self.assertTrue((self.store / "backend.json").exists())
        self.assertTrue((self.store / "freeze.json").exists())
        self.assertTrue((self.store / "schema-freeze.json").exists())
        self.assertEqual(self.sqlite_file.read_bytes(), self.orig_sqlite_bytes)

        # Clean up staged rollback file from failed export, then rollback past soak with --force-after-soak.
        (self.store / "work.sqlite.rollback").unlink()
        args = self.base_args("rollback", include_rehearsal=False)
        args[args.index("--now") + 1] = "2026-12-25T00:00:00Z"
        cp, lines = self.invoke(args + ["--force-after-soak", "--confirm"])
        self.assertEqual(cp.returncode, 0, lines)
        conn = sqlite3.connect(str(self.sqlite_file))
        try:
            self.assertEqual(conn.execute("SELECT max(sequence) FROM history").fetchone()[0], 20)
            self.assertEqual(conn.execute("SELECT max(seq) FROM action_log").fetchone()[0], 8)
        finally:
            conn.close()


class TestVerifyDump(CutoverTestBase):
    def test_verify_dump_restores_counts_and_always_drops_scratch_db(self):
        dump = self.tmp / "ap-pg-hot-20261219T010000Z.dump"
        dump.write_bytes(b"PGDMP-fake-dump")

        cp, lines = self.invoke([
            "verify-dump",
            "--dump", str(dump),
            "--pg-container", "ap-pg",
            "--pg-db", "ont_work",
            "--domain", "work",
            "--now", NOW_STR,
        ])
        self.assertEqual(cp.returncode, 0, lines)
        self.assertTrue(lines[-1]["ok"])
        self.assertEqual(lines[-1]["verification_scope"], "restorability_and_counts_only")
        self.assertEqual(lines[-1]["counts"]["heads_count"], 100)
        self.assertEqual(lines[-1]["counts"]["history_latest_sequence"], 250)
        self.assertEqual(lines[-1]["counts"]["action_log_count"], 75)
        ops = [json.loads(ln) for ln in self.docker_log.read_text().splitlines()]
        self.assertIn("CREATE DATABASE rehearse_verify_20261219t010000z", ops[0]["stdin"])
        self.assertIn("pg_restore", ops[1]["args"])
        self.assertIn("DROP DATABASE IF EXISTS rehearse_verify_20261219t010000z WITH (FORCE)", ops[-1]["stdin"])

        # --expect-counts passes on match and fails on mismatch.
        exp_ok = self.tmp / "exp-ok.json"
        exp_ok.write_text(json.dumps({"heads_count": 100, "history_latest_sequence": 250}), encoding="utf-8")
        cp, lines = self.invoke([
            "verify-dump", "--dump", str(dump), "--pg-container", "ap-pg",
            "--pg-db", "ont_work", "--domain", "work", "--expect-counts", str(exp_ok), "--now", NOW_STR,
        ])
        self.assertEqual(cp.returncode, 0, lines)
        self.assertEqual(lines[-1]["verification_scope"], "expected_counts_matched")

        exp_bad = self.tmp / "exp-bad.json"
        exp_bad.write_text(json.dumps({"heads_count": 99}), encoding="utf-8")
        cp, lines = self.invoke([
            "verify-dump", "--dump", str(dump), "--pg-container", "ap-pg",
            "--pg-db", "ont_work", "--domain", "work", "--expect-counts", str(exp_bad), "--now", NOW_STR,
        ])
        self.assertEqual(cp.returncode, 1, lines)
        self.assertEqual(lines[-1]["error"]["step"], "verify_counts")

    def test_verify_dump_drops_scratch_db_on_create_restore_or_query_failure(self):
        dump = self.tmp / "ap-pg-hot-20261219T010000Z.dump"
        dump.write_bytes(b"PGDMP-fake-dump")
        for mode, step in [("create_fail", "create_scratch"), ("restore_fail", "restore"), ("query_fail", "verify_counts")]:
            self.docker_log.write_text("", encoding="utf-8")
            cp, lines = self.invoke([
                "verify-dump",
                "--dump", str(dump),
                "--pg-container", "ap-pg",
                "--pg-db", "ont_work",
                "--domain", "work",
                "--now", NOW_STR,
            ], extra_env={"FAKE_DOCKER_MODE": mode})
            self.assertEqual(cp.returncode, 1, mode)
            self.assertEqual(lines[-1]["error"]["step"], step, mode)
            ops = [json.loads(ln) for ln in self.docker_log.read_text().splitlines()]
            self.assertIn("DROP DATABASE IF EXISTS rehearse_verify_20261219t010000z WITH (FORCE)", ops[-1]["stdin"], mode)

    def test_verify_dump_rejects_empty_missing_or_symlink_dump(self):
        empty = self.tmp / "empty.dump"
        empty.write_bytes(b"")
        link = self.tmp / "link.dump"
        link.symlink_to(empty)
        for path in [self.tmp / "missing.dump", empty, link]:
            cp, lines = self.invoke([
                "verify-dump",
                "--dump", str(path),
                "--pg-container", "ap-pg",
                "--pg-db", "ont_work",
                "--domain", "work",
            ])
            self.assertEqual(cp.returncode, 1, path)
            self.assertEqual(lines[-1]["error"]["step"], "dump_check", path)


if __name__ == "__main__":
    unittest.main()
