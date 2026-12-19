#!/usr/bin/env python3
"""Offline tests of scripts/ap-store-rehearse (the rehearsal of the work domain's cutover on scratch copies). No
container, no database and no store of the host: the script runs as a subprocess with fake `ap`, `ont`,
`ont-pg-corpus`, `docker` and `systemctl` on PATH that note every call in $FAKE_LOG, the real scripts/ap-pg (its scratch
verbs speak to the fake docker), a backup directory and TMPDIR in temporary directories."""
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "ap-store-rehearse"

# Every fake notes {"prog", "argv", "stdin", "cwd", "env"} in $FAKE_LOG, env holding the variables the rehearsal must
# set or drop.
PRELUDE = r'''#!PYTHON
import json, os, sys, time
argv = sys.argv[1:]
prog = os.path.basename(sys.argv[0])
def note(stdin="", **extra):
    keys = ("AP_POLICY_FILE", "AP_STORE_URL", "AP_ORCHESTRATE_DIR", "ONT_ROLE")
    rec = {"prog": prog, "argv": argv, "stdin": stdin, "cwd": os.getcwd(),
           "env": {k: os.environ[k] for k in keys if k in os.environ}}
    rec.update(extra)
    with open(os.environ["FAKE_LOG"], "a") as fh:
        fh.write(json.dumps(rec) + "\n")
def opt(name):
    return argv[argv.index(name) + 1] if name in argv else None
def pause(store, extra=0):
    # A timed command's own time: FAKE_SQLITE_MS on the SQLite store, FAKE_PG_MS (plus extra) on the marked one.
    pg = os.path.exists(os.path.join(store, "backend.json"))
    time.sleep((int(os.environ.get("FAKE_PG_MS" if pg else "FAKE_SQLITE_MS", "0")) + (extra if pg else 0)) / 1000)
'''

# docker: psql of ap-pg's scratch verbs, pg_dump (a few bytes on stdout) and pg_restore (reads stdin);
# FAKE_RESTORE_RC is pg_restore's exit.
FAKE_DOCKER = PRELUDE + r'''
stdin = sys.stdin.read() if "-i" in argv else ""
note(stdin)
if "pg_dump" in argv:
    sys.stdout.write("PGDMP fake dump")
elif "pg_restore" in argv:
    sys.exit(int(os.environ.get("FAKE_RESTORE_RC", "0")))
'''

# ont-pg-corpus: install-ddl, sync-and-bench, bench-gate and export answer as the real ones on equal sides;
# FAKE_UNEQUAL makes the reconcile of sync-and-bench differ; FAKE_GATE_FAIL/FAKE_GATE_RC/FAKE_GATE_BAD_JSON control bench-gate.
FAKE_CORPUS = PRELUDE + r'''
verb = argv[0]
lite = os.path.join(opt("--sqlite-dir") or "", "work.sqlite")
mode = oct(os.stat(lite).st_mode & 0o777) if os.path.exists(lite) else None
inp = opt("--input")
inp_mode = oct(os.stat(inp).st_mode & 0o777) if inp and os.path.exists(inp) else None
note(source_mode=mode, source_bytes=open(lite, "rb").read().decode() if mode else None, input_mode=inp_mode)
eq = {"sqlite": 1, "pg": 1, "equal": True}
sums = {"tables": {"heads": eq}, "sequences": {"history.sequence": eq}, "heads": {"unit": eq},
        "history_sha256": {"sqlite": "a", "pg": "a", "equal": True}}
if verb == "install-ddl":
    print(json.dumps({"ok": True, "domain": "work", "schema": opt("--schema"), "statements": 40, "ms": 12.5}))
elif verb == "sync-and-bench":
    if os.environ.get("FAKE_UNEQUAL"):
        sums["history_sha256"] = {"sqlite": "a", "pg": "b", "equal": False}
    ok = not os.environ.get("FAKE_UNEQUAL")
    print(json.dumps({"ok": ok, "domain": "work", "schema": "work", "pin": {"equal": True}, "copy": {"ms": 900.0,
          "rows": {"heads": 1}}, "reconcile": sums, "reconcile_ms": 300.0,
          "functions": {"sql_work_brief": {"calls": 1, "equal": True, "sqlite_median_ms": 10.0, "pg_median_ms": 12.0}}}))
    sys.exit(0 if ok else 1)
elif verb == "bench-gate":
    if os.environ.get("FAKE_GATE_RC"):
        print("ont-pg-corpus: invalid input", file=sys.stderr)
        sys.exit(int(os.environ["FAKE_GATE_RC"]))
    if os.environ.get("FAKE_GATE_BAD_JSON"):
        print("not-json")
        sys.exit(0)
    if os.environ.get("FAKE_GATE_FAIL"):
        print(json.dumps({"ok": False, "checked": 1, "passed": 0, "failed": 1,
                          "failures": [{"name": "sql_work_brief", "reason": "over_threshold"}]}))
        sys.exit(1)
    print(json.dumps({"ok": True, "checked": 1, "passed": 1, "failed": 0, "failures": []}))
    sys.exit(0)
elif verb == "export":
    to = opt("--to")
    if os.path.exists(to):
        print("ont-pg-corpus: --to exists", file=sys.stderr)
        sys.exit(2)
    open(to, "w").write("exported")
    print(json.dumps({"ok": True, "to": to, "pin": {"equal": True}, "rows": {"heads": 1}, "export_ms": 50.0,
                      "verify_ms": 5.0, "reconcile": sums, "source": sums}))
else:
    sys.exit(2)
'''

# ap: `status --sql-brief` and `work` answer a pass that starts nothing. FAKE_WORK_RUN calls systemd-run from PATH and
# FAKE_WORK_STOP `systemctl stop` (each still answering no start); FAKE_WORK_STARTED answers a start; FAKE_WORK_SKIP a
# skip. FAKE_AP_PG_EXTRA_MS slows it on the marked store.
FAKE_AP = PRELUDE + r'''
import subprocess
store = opt("--store")
policy = os.environ.get("AP_POLICY_FILE")
note(policy=json.load(open(policy)) if policy else None,
     marker=json.load(open(os.path.join(store, "backend.json"))) if os.path.exists(os.path.join(store, "backend.json")) else None,
     units_exists=os.path.isdir(json.load(open(policy))["units"]["directory"]) if policy else None)
pause(store, int(os.environ.get("FAKE_AP_PG_EXTRA_MS", "0")))
is_pg = os.path.exists(os.path.join(store, "backend.json"))
if argv[0] == "status":
    if is_pg and os.environ.get("FAKE_STATUS_PG_REFUSED"):
        print(json.dumps({"status": "refused", "code": "function_step_bound"}))
        sys.exit(int(os.environ.get("FAKE_STATUS_PG_RC", "1")))
    if not is_pg and os.environ.get("FAKE_STATUS_SQLITE_REFUSED"):
        print(json.dumps({"status": "refused", "code": "function_step_bound"}))
        sys.exit(0)
    print(json.dumps({"intents": [], "next_units": []}))
elif argv[0] == "work":
    subprocess.run(["systemctl", "list-units", "--all", "--plain", "--no-legend", "rehearse-*"])
    if os.environ.get("FAKE_WORK_RUN"):
        subprocess.run(["systemd-run", "--unit", "rehearse-x", "ap", "unit", "run", "x"])
    if os.environ.get("FAKE_WORK_STOP"):
        subprocess.run(["systemctl", "stop", "ap-unit-x"])
    if is_pg and os.environ.get("FAKE_WORK_PG_EXIT"):
        print("boom", file=sys.stderr)
        sys.exit(int(os.environ["FAKE_WORK_PG_EXIT"]))
    if os.environ.get("FAKE_WORK_SKIP"):
        print(json.dumps({"skipped": "no service manager"}))
    else:
        started = ["x"] if os.environ.get("FAKE_WORK_STARTED") else []
        print(json.dumps({"started": started, "cut": [], "waiting": []}))
else:
    sys.exit(2)
'''

FAKE_ONT = PRELUDE + r'''
stdin = sys.stdin.read()
store = opt("--sql-store")
note(stdin, roles=json.load(open(os.path.join(store, "roles.json"))),
     roles_mode=oct(os.stat(os.path.join(store, "roles.json")).st_mode & 0o777))
pause(store)
if "apply" in argv:
    print(json.dumps({"status": "ok", "action": {"action_type": json.loads(stdin)["action_type"]}}))
else:
    print(json.dumps({"status": "ok", "objects": []}))
'''

# The host's systemctl as the rehearsal's stub finds it on PATH: notes every call.
FAKE_SYSTEMCTL = PRELUDE + r'''
note()
'''


class Bed(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        t = Path(self.tmp.name)
        self.bin = t / "bin"
        self.bin.mkdir()
        for name, body in (("docker", FAKE_DOCKER), ("ont-pg-corpus", FAKE_CORPUS), ("ap", FAKE_AP),
                           ("ont", FAKE_ONT), ("systemctl", FAKE_SYSTEMCTL)):
            path = self.bin / name
            path.write_text(body.replace("#!PYTHON", "#!" + sys.executable))
            path.chmod(0o755)
        self.log = t / "calls.jsonl"
        self.backups = t / "backup"
        self.backups.mkdir()
        for stamp, text in (("20261216T150001Z", "older"), ("20261216T170001Z", "newest")):
            (self.backups / f"work-{stamp}.sqlite").write_text(text)
        (self.backups / "corpus-20261216T180001Z.sqlite").write_text("other domain")
        self.scratch = t / "scratch"
        self.scratch.mkdir()
        self.env = {
            # Only the fakes: a program the rehearsal looks for and that has no fake is not found.
            "PATH": str(self.bin),
            # Timed commands far slower than a process's start, so the noise of the host never decides the gate.
            "FAKE_SQLITE_MS": "150",
            "FAKE_PG_MS": "150",
            "FAKE_LOG": str(self.log),
            "AP_REHEARSE_BACKUP_DIR": str(self.backups),
            "AP_REHEARSE_SOCKET": str(t / "socket"),
            "AP_PG_CONTAINER": "ap-pg-test",
            "TMPDIR": str(self.scratch),
            "AP_STORE_URL": "http://100.64.0.1:8080",
            "AP_ORCHESTRATE_DIR": str(t / "orchestrator"),
            "AP_POLICY_FILE": str(t / "host-policy.json"),
            "ONT_ROLE": "lead",
        }

    def tearDown(self):
        self.tmp.cleanup()

    def run_script(self, *args, **env):
        e = dict(self.env)
        e.update(env)
        cp = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *args], capture_output=True, text=True,
                            env=e, timeout=300)
        lines = [json.loads(line) for line in cp.stdout.splitlines() if line.strip()]
        return cp, lines

    def calls(self, prog=None):
        if not self.log.exists():
            return []
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        return [c for c in calls if prog is None or c["prog"] == prog]

    def psql(self):
        return [c["stdin"] for c in self.calls("docker") if "psql" in c["argv"]]

    def assert_dropped(self, *names):
        drops = [s for s in self.psql() if s.startswith("DROP DATABASE")]
        self.assertEqual(sorted(drops), sorted(f'DROP DATABASE IF EXISTS "{n}" WITH (FORCE);\n' for n in names))

    def assert_clean(self):
        self.assertEqual(list(self.scratch.iterdir()), [], "the scratch directory is removed")


class Rehearsal(Bed):
    def test_a_whole_rehearsal_reports_each_step_and_the_gate(self):
        cp, lines = self.run_script("--runs", "3")
        self.assertEqual(cp.returncode, 0, cp.stdout + cp.stderr)
        final = lines[-1]
        self.assertEqual(set(final), {"ok", "steps", "gate", "functions_gate", "load_1m"})
        self.assertTrue(final["ok"])
        self.assertEqual(final["functions_gate"], {"ok": True, "checked": 1, "passed": 1, "failed": 0, "failures": []})
        names = [line["step"] for line in lines[:-1]]
        self.assertEqual(names, ["start", "source", "create", "install", "copy", "verify", "bench_gate", "export",
                                 "dump", "restore", "time ap status --sql-brief", "time ap work",
                                 "time ont action apply", "time ont search", "cleanup"])
        for line in lines[:-1]:
            self.assertTrue(line["ok"], line)
            self.assertIn("ms", line)
        self.assertTrue(lines[6]["pass"])
        self.assertEqual(lines[6]["checked"], 1)
        self.assertEqual([s["step"] for s in final["steps"]], names[1:])
        self.assertEqual([g["command"] for g in final["gate"]],
                         ["ap status --sql-brief", "ap work", "ont action apply", "ont search"])
        for g in final["gate"]:
            self.assertEqual(set(g), {"command", "sqlite_ms", "pg_ms", "limit_ms", "pass"})
            self.assertEqual(g["limit_ms"], round(max(1.5 * g["sqlite_ms"], g["sqlite_ms"] + 15), 1))
            self.assertTrue(g["pass"])
        start = lines[0]
        self.assertEqual(start["backup"], str(self.backups / "work-20261216T170001Z.sqlite"))
        db, restore = start["databases"]
        self.assertRegex(db, r"^rehearse_[0-9]{8}t[0-9]{6}z$")
        self.assertEqual(restore, db + "_restore")
        self.assertEqual(lines[3]["schema"], "work_install")
        self.assertEqual(lines[5]["sequences"], {"history.sequence": {"sqlite": 1, "pg": 1, "equal": True}})
        self.assertEqual(lines[12]["action"], "record_check_run")

        # The scratch databases: created and dropped through ap-pg, by psql on the postgres database as postgres.
        creates = [s for s in self.psql() if s.startswith("CREATE DATABASE")]
        self.assertEqual(creates, [f'CREATE DATABASE "{db}" OWNER ont_engine;\n',
                                   f'CREATE DATABASE "{restore}" OWNER ont_engine;\n'])
        self.assert_dropped(db, restore)
        for c in self.calls("docker"):
            self.assertEqual(c["argv"][:4] if "-i" not in c["argv"] else c["argv"][:5],
                             ["exec", "--user", "postgres", "ap-pg-test"] if "-i" not in c["argv"]
                             else ["exec", "-i", "--user", "postgres", "ap-pg-test"])
        dump = [c for c in self.calls("docker") if "pg_dump" in c["argv"]]
        self.assertEqual(dump[0]["argv"][-5:], ["-Fc", "-U", "postgres", "-d", db])
        restored = [c for c in self.calls("docker") if "pg_restore" in c["argv"]]
        self.assertEqual(restored[0]["argv"][-2:], ["-d", restore])
        self.assertEqual(restored[0]["stdin"], "PGDMP fake dump")

        # ont-pg-corpus: on the socket as ont_engine with a finite timeout, no secrets; the source is the 0400 copy
        # of the newest backup.
        corpus = self.calls("ont-pg-corpus")
        self.assertEqual([c["argv"][0] for c in corpus],
                         ["install-ddl", "sync-and-bench", "bench-gate", "export", "export"])
        for c in corpus:
            a = c["argv"]
            if a[0] == "bench-gate":
                self.assertEqual(c["input_mode"], "0o600")
                self.assertTrue(a[a.index("--input") + 1].endswith("sync-and-bench.json"))
                continue
            self.assertEqual(a[a.index("--host") + 1], self.env["AP_REHEARSE_SOCKET"])
            self.assertEqual(a[a.index("--user") + 1], "ont_engine")
            self.assertEqual(a[a.index("--domain") + 1], "work")
            self.assertEqual(a[a.index("--io-timeout-ms") + 1], "600000")
            self.assertNotIn("--secrets-json", a)
            self.assertEqual(c["source_mode"], "0o400")
            self.assertEqual(c["source_bytes"], "newest")
        db_corpus = [c for c in corpus if c["argv"][0] != "bench-gate"]
        self.assertEqual([c["argv"][c["argv"].index("--database") + 1] for c in db_corpus], [db, db, db, restore])
        sync = corpus[1]["argv"]
        self.assertEqual(sync[sync.index("--runs") + 1], "3")

        # The timed commands: each on both scratch stores, runs times, from a scratch directory, never with the
        # caller's store, orchestrator or role variables.
        ap = self.calls("ap")
        self.assertEqual(len(ap), 2 * 2 * 3)
        markers = [c["marker"] for c in ap if c["marker"]]
        self.assertEqual(len(markers), 6)
        self.assertEqual(markers[0], {"backend": "postgresql", "socket_dir": self.env["AP_REHEARSE_SOCKET"],
                                      "port": 5432, "database": db, "user": "ont_engine",
                                      "domains": [{"name": "work", "pg_schema": "work"}]})
        for c in ap:
            self.assertTrue(c["cwd"].startswith(str(self.scratch)))
            self.assertNotIn("AP_STORE_URL", c["env"])
            self.assertNotIn("AP_ORCHESTRATE_DIR", c["env"])
            self.assertNotIn("ONT_ROLE", c["env"])
            store = c["argv"][c["argv"].index("--store") + 1]
            self.assertTrue(store.startswith(str(self.scratch)))
            policy = c["policy"]
            self.assertTrue(c["env"]["AP_POLICY_FILE"].startswith(str(self.scratch)))
            self.assertNotIn("repositories", policy)
            self.assertEqual(policy["work"]["pages"], 0)
            self.assertEqual(policy["quota"]["floor"], 6400)
            self.assertTrue(policy["units"]["directory"].startswith(str(self.scratch)))
            self.assertTrue(c["units_exists"])
        units = [c["policy"]["units"]["directory"] for c in ap if c["argv"][0] == "work"]
        self.assertEqual(len(set(units)), len(units), "a fresh units directory a pass")
        ont = self.calls("ont")
        applies = [c for c in ont if "apply" in c["argv"]]
        self.assertEqual(len(applies), 6)
        body = json.loads(applies[0]["stdin"])
        self.assertEqual(body["action_type"], "record_check_run")
        self.assertEqual(applies[0]["env"], {"ONT_ROLE": "measure"})
        self.assertEqual([json.loads(c["stdin"])["request_id"] for c in applies],
                         ["rehearse-apply-1", "rehearse-apply-2", "rehearse-apply-3"] * 2)
        searches = [c for c in ont if "search" in c["argv"]]
        self.assertEqual(json.loads(searches[0]["stdin"]), {"object_type": "unit", "limit": 100})
        for c in ont:
            self.assertEqual(c["argv"][0], "--sql-store")
            self.assertTrue(c["argv"][1].startswith(str(self.scratch)))
            self.assertEqual(c["roles_mode"], "0o600")
            self.assertEqual(list(c["roles"]["principals"]), [f"uid:{os.getuid()}"])
        # The stub systemctl passed the reading verb through to the host's; nothing was recorded as started.
        self.assertEqual(len(self.calls("systemctl")), 2 * 3)
        self.assertEqual(self.calls("systemctl")[0]["argv"][0], "list-units")
        self.assert_clean()
        # The backup is never changed.
        self.assertEqual((self.backups / "work-20261216T170001Z.sqlite").read_text(), "newest")

    def test_a_backup_given_is_copied(self):
        other = Path(self.tmp.name) / "chosen.sqlite"
        other.write_text("chosen")
        cp, lines = self.run_script("--backup", str(other), "--runs", "1")
        self.assertEqual(cp.returncode, 0, cp.stdout + cp.stderr)
        self.assertEqual(lines[0]["backup"], str(other))
        self.assertEqual(self.calls("ont-pg-corpus")[0]["source_bytes"], "chosen")

    def test_a_slower_postgresql_fails_the_gate_with_exit_1(self):
        cp, lines = self.run_script("--runs", "1", FAKE_AP_PG_EXTRA_MS="600")
        self.assertEqual(cp.returncode, 1, cp.stdout + cp.stderr)
        final = lines[-1]
        self.assertFalse(final["ok"])
        failed = {g["command"] for g in final["gate"] if not g["pass"]}
        self.assertEqual(failed, {"ap status --sql-brief", "ap work"})
        self.assertNotIn("error", final)
        self.assert_dropped(*lines[0]["databases"])
        self.assert_clean()

    def test_keep_keeps_the_scratch_directory_but_drops_the_databases(self):
        cp, lines = self.run_script("--runs", "1", "--keep")
        self.assertEqual(cp.returncode, 0, cp.stdout + cp.stderr)
        cleanup = lines[-2]
        self.assertEqual(cleanup["step"], "cleanup")
        kept = Path(cleanup["scratch"])
        self.assertTrue((kept / "pg" / "backend.json").is_file())
        self.assertEqual(stat.S_IMODE((kept / "source" / "work.sqlite").stat().st_mode), 0o400)
        self.assertEqual(stat.S_IMODE((kept / "sync-and-bench.json").stat().st_mode), 0o600)
        self.assert_dropped(*lines[0]["databases"])

    def test_bench_gate_failure_continues_and_exits_1(self):
        cp, lines = self.run_script("--runs", "1", FAKE_GATE_FAIL="1")
        self.assertEqual(cp.returncode, 1, cp.stdout + cp.stderr)
        final = lines[-1]
        self.assertFalse(final["ok"])
        self.assertFalse(final["functions_gate"]["ok"])
        self.assertEqual(final["functions_gate"]["failed"], 1)
        self.assertNotIn("error", final)
        self.assertEqual([g["command"] for g in final["gate"]],
                         ["ap status --sql-brief", "ap work", "ont action apply", "ont search"])
        self.assertTrue(all(g["pass"] for g in final["gate"]))
        self.assert_dropped(*lines[0]["databases"])
        self.assert_clean()

    def test_pg_refusal_records_gate_fail_and_continues_all_commands(self):
        cp, lines = self.run_script("--runs", "2", FAKE_STATUS_PG_REFUSED="1", FAKE_STATUS_PG_RC="1")
        self.assertEqual(cp.returncode, 1, cp.stdout + cp.stderr)
        final = lines[-1]
        self.assertFalse(final["ok"])
        self.assertNotIn("error", final)
        self.assertEqual([g["command"] for g in final["gate"]],
                         ["ap status --sql-brief", "ap work", "ont action apply", "ont search"])
        first = final["gate"][0]
        self.assertIsNone(first["pg_ms"])
        self.assertFalse(first["pass"])
        self.assertEqual(first["refused"], "refused function_step_bound")
        self.assertTrue(all(g["pass"] for g in final["gate"][1:]))
        self.assert_dropped(*lines[0]["databases"])
        self.assert_clean()


class Failures(Bed):
    def assert_failed_at(self, lines, cp, step):
        self.assertEqual(cp.returncode, 2, cp.stdout + cp.stderr)
        final = lines[-1]
        self.assertFalse(final["ok"])
        self.assertEqual(final["error"]["step"], step)
        self.assertEqual(lines[-2]["step"], "cleanup")
        self.assertTrue(lines[-2]["ok"])
        failed = [line for line in lines if line.get("step") == step]
        self.assertEqual(len(failed), 1)
        self.assertFalse(failed[0]["ok"])
        self.assert_clean()

    def test_a_pass_that_runs_systemd_run_fails(self):
        cp, lines = self.run_script("--runs", "1", FAKE_WORK_RUN="1")
        self.assert_failed_at(lines, cp, "time ap work")
        self.assertIn("systemd-run was called", lines[-1]["error"]["detail"])
        self.assertEqual(self.calls("systemd-run"), [], "the stub, not a fake, answered")
        self.assert_dropped(*lines[0]["databases"])

    def test_a_pass_that_stops_a_unit_fails_and_the_stop_never_reaches_systemctl(self):
        cp, lines = self.run_script("--runs", "1", FAKE_WORK_STOP="1")
        self.assert_failed_at(lines, cp, "time ap work")
        self.assertIn("systemctl was called", lines[-1]["error"]["detail"])
        self.assertEqual([c["argv"][0] for c in self.calls("systemctl")], ["list-units"])

    def test_a_pass_that_answers_a_start_fails(self):
        cp, lines = self.run_script("--runs", "1", FAKE_WORK_STARTED="1")
        self.assert_failed_at(lines, cp, "time ap work")
        self.assertIn("the pass started", lines[-1]["error"]["detail"])

    def test_a_skipped_pass_fails(self):
        cp, lines = self.run_script("--runs", "1", FAKE_WORK_SKIP="1")
        self.assert_failed_at(lines, cp, "time ap work")
        self.assertIn("not a pass", lines[-1]["error"]["detail"])

    def test_an_unequal_copy_stops_before_the_export_and_drops_the_database(self):
        cp, lines = self.run_script("--runs", "1", FAKE_UNEQUAL="1")
        self.assert_failed_at(lines, cp, "verify")
        self.assertEqual([c["argv"][0] for c in self.calls("ont-pg-corpus")], ["install-ddl", "sync-and-bench"])
        self.assertEqual(self.calls("ap"), [])
        db = lines[0]["databases"][0]
        self.assert_dropped(db)

    def test_a_failed_restore_drops_both_databases(self):
        cp, lines = self.run_script("--runs", "1", FAKE_RESTORE_RC="1")
        self.assert_failed_at(lines, cp, "restore")
        self.assert_dropped(*lines[0]["databases"])

    def test_a_missing_program_fails_and_cleans_up(self):
        (self.bin / "ont-pg-corpus").unlink()
        cp, lines = self.run_script("--runs", "1")
        self.assert_failed_at(lines, cp, "install")
        self.assertIn("not found", lines[-1]["error"]["detail"])
        self.assert_dropped(lines[0]["databases"][0])

    def test_bench_gate_exit_2_fails_with_exit_2(self):
        cp, lines = self.run_script("--runs", "1", FAKE_GATE_RC="2")
        self.assert_failed_at(lines, cp, "bench_gate")
        self.assert_dropped(lines[0]["databases"][0])

    def test_bench_gate_invalid_json_fails_with_exit_2(self):
        cp, lines = self.run_script("--runs", "1", FAKE_GATE_BAD_JSON="1")
        self.assert_failed_at(lines, cp, "bench_gate")
        self.assert_dropped(lines[0]["databases"][0])

    def test_sqlite_refusal_still_fails_with_exit_2(self):
        cp, lines = self.run_script("--runs", "1", FAKE_STATUS_SQLITE_REFUSED="1")
        self.assert_failed_at(lines, cp, "time ap status --sql-brief")

    def test_stub_trip_on_pg_exit_still_fails_with_exit_2(self):
        cp, lines = self.run_script("--runs", "1", FAKE_WORK_RUN="1", FAKE_WORK_PG_EXIT="1")
        self.assert_failed_at(lines, cp, "time ap work")
        self.assertIn("systemd-run was called", lines[-1]["error"]["detail"])


class Refusals(Bed):
    def assert_refused(self, args, detail):
        cp, lines = self.run_script(*args)
        self.assertEqual(cp.returncode, 2, cp.stdout + cp.stderr)
        self.assertEqual(lines, [{"ok": False, "error": "usage", "detail": lines[0]["detail"]}])
        self.assertIn(detail, lines[0]["detail"])
        self.assertEqual(self.calls(), [], "nothing is called")
        self.assert_clean()

    def test_a_live_store_file_is_refused_before_any_read(self):
        for path in ("/var/lib/ontology-platform/ont/v2/work.sqlite",
                     "/var/lib/ontology-platform/ont/v2/backup/../work.sqlite",
                     "/var/lib/ontology-platform/ont/v2/backup",
                     "/var/lib/ontology-platform/ont/v2"):
            with self.subTest(path=path):
                self.assert_refused(["--backup", path], "is in the live store")

    def test_a_link_into_the_live_store_is_refused(self):
        link = Path(self.tmp.name) / "link.sqlite"
        link.symlink_to("/var/lib/ontology-platform/ont/v2/work.sqlite")
        self.assert_refused(["--backup", str(link)], "is in the live store")

    def test_usage(self):
        for args, detail in ((["--runs", "0"], "--runs"), (["--runs", "x"], "--runs"), (["--runs", "51"], "--runs"),
                             (["--backup"], "--backup"), (["--keep", "--keep"], "twice"), (["work"], "unknown")):
            with self.subTest(args=args):
                self.assert_refused(args, detail)

    def test_no_backup_is_a_failure_before_any_call(self):
        for p in self.backups.iterdir():
            p.unlink()
        cp, lines = self.run_script()
        self.assertEqual(cp.returncode, 2)
        self.assertEqual(lines[0]["error"], "start")
        self.assertEqual(self.calls(), [])
        self.assert_clean()

    def test_restore_db_dropped_and_checkpoint_analyze_run_before_cli_timings(self):
        cp, lines = self.run_script("--runs", "1")
        self.assertEqual(cp.returncode, 0, cp.stdout + cp.stderr)
        db, restore = lines[0]["databases"]
        calls = self.calls()
        first_ap = next(i for i, c in enumerate(calls) if c["prog"] == "ap")
        restore_drop = next(
            i for i, c in enumerate(calls)
            if c["prog"] == "docker" and c["stdin"].startswith(f'DROP DATABASE IF EXISTS "{restore}"')
        )
        quiesce = next(
            i for i, c in enumerate(calls)
            if c["prog"] == "docker" and "CHECKPOINT; ANALYZE;" in c["argv"] and db in c["argv"]
        )
        self.assertLess(restore_drop, quiesce)
        self.assertLess(quiesce, first_ap)
        self.assert_dropped(db, restore)
        self.assert_clean()


if __name__ == "__main__":
    unittest.main()
