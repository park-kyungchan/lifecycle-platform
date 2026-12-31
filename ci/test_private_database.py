"""The separation of the database of personal data from the database of the work, on a real server (engine/specs/ont/
store-pg.md R49; docs/runbooks/ap-pg.md). Everything here is invented; no live store, and not the container ap-pg, is
touched: the server is a container of its own (the image of deploy/ap-pg.service, 512 MB, a random loopback port) that
is removed at the end.

It runs only where AP_PRIVATE_DB_BIN names a directory with `ont` and `ont-pg-corpus` built from this tree, for root and
with docker; elsewhere it is a declared skip (ci/skips.json, private-database-server). The schema of the Academy and the
cache of edu-ops are read from the checkout AP_ACADEMY_REPO at origin/main, so the test holds for the present ones."""
import contextlib
import importlib.util
import json
import os
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
AP_PG = ROOT / "scripts" / "ap-pg"
REHEARSE = ROOT / "scripts" / "ap-academy-rehearse"
MOVE = ROOT / "scripts" / "ap-academy-move"
ACADEMY = Path(os.environ.get("AP_ACADEMY_REPO") or "/root/workspace/platforms/academy-platform")
BIN = os.environ.get("AP_PRIVATE_DB_BIN")
RUNS = bool(BIN) and os.geteuid() == 0 and shutil.which("docker") is not None and ACADEMY.is_dir()
if not RUNS:
    with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as skips: skips.write("private-database-server\n")

NAME = f"ap-private-db-test-{os.getpid()}"
WORK_MARK = "invented-row-of-the-work-7f3a"
ACADEMY_MARK = "invented-row-of-the-academy-c41d"
STUDENTS = 40
# A small domain of the work: only its place, not its form, matters here.
WORK_SCHEMA = {
    "format": "ontology-schema/v1", "domain": "work", "version": 1,
    "namespace": {"instance": "test", "account": "test"},
    "object_types": {"note": {"owner": "ontology", "primary_key": {"from": "/native_key"}, "title": "text",
                              "properties": {"text": {"type": "string"}}}},
    "action_types": {"write_note": {
        "parameters": {"note": {"type": {"ref": "note"}, "required": True},
                       "text": {"type": "string", "required": True, "max_bytes": 200}},
        "rules": [{"create_or_modify_object": "note", "set": {"text": "$text"}}]}},
    "grants": [{"principal": "agent", "scope": {}, "role": "academy", "read": ["note"], "derive": ["note"],
                "actions": ["write_note"], "functions": []}],
}


def academy_file(path):
    return subprocess.run(["git", "-C", str(ACADEMY), "show", f"origin/main:{path}"], capture_output=True, check=True,
                          timeout=60).stdout


def killed():
    """The harness of the offline tests that cuts ap-academy-move with SIGKILL beside one of its files."""
    spec = importlib.util.spec_from_file_location("move_offline", ROOT / "ci" / "test_ap_academy_move.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.KILLED


class World:
    """One server, one store of the work in `corpus`, and one invented SQLite store of the Academy."""

    def __init__(self):
        self.root = Path(tempfile.mkdtemp(prefix="ap-private-db-"))
        self.pg, self.run = self.root / "pg", self.root / "run"
        self.env = {"PATH": f"{BIN}:{os.environ['PATH']}", "HOME": str(self.root), "AP_PG_DIR": str(self.pg),
                    "RUNTIME_DIRECTORY": str(self.run), "AP_PG_CONTAINER": NAME, "AP_PG_WAIT": "120",
                    "TMPDIR": str(self.root), "ONT_ROLE": "academy"}

    def ap_pg(self, *args):
        cp = subprocess.run([sys.executable, "-I", "-B", str(AP_PG), *args], capture_output=True, text=True, timeout=300,
                            env=self.env)
        return cp.returncode, json.loads(cp.stdout)

    def ont(self, store, *args, stdin=None):
        cp = subprocess.run([str(Path(BIN) / "ont"), "--sql-store", str(store), *args], capture_output=True, text=True,
                            timeout=120, env=self.env, input=json.dumps(stdin) if stdin is not None else "")
        # A failure of the store itself is one line on stderr, `store_failure@<place>`, and no JSON.
        return cp.returncode, json.loads(cp.stdout) if cp.stdout.strip() else {"failure": cp.stderr.strip()}

    def psql(self, sql, database="postgres", role="postgres"):
        """psql inside the container on the socket, as the OS user that peer maps to the role."""
        user = "postgres" if role == "postgres" else "root"
        return subprocess.run(["docker", "exec", "-i", "--user", user, NAME, "psql", "-X", "-At", "-v", "ON_ERROR_STOP=1",
                               "-U", role, "-d", database], input=sql, capture_output=True, text=True, timeout=120)

    def store(self, name, database=None, user=None, domains=()):
        """A store directory; with `database`, one whose marker names the server."""
        d = self.root / name
        d.mkdir(mode=0o700)
        (d / "roles.json").write_text(json.dumps({"principals": {"uid:0": ["academy"]}}))
        (d / "roles.json").chmod(0o600)
        if database:
            self.mark(d, database, user, domains)
        return d

    def mark(self, store, database, user, domains):
        (store / "backend.json").write_text(json.dumps({
            "backend": "postgresql", "socket_dir": str(self.run / "socket"), "port": 5432, "database": database,
            "user": user, "domains": [{"name": n, "pg_schema": n} for n in domains]}))
        (store / "backend.json").chmod(0o600)

    def start(self):
        code, out = self.ap_pg("prepare")
        assert code == 0, out
        unit = (ROOT / "deploy" / "ap-pg.service").read_text()
        image = next(w for w in unit.split() if w.startswith("pgvector/pgvector@sha256:"))
        subprocess.run(["docker", "run", "--detach", "--rm", "--name", NAME, "--publish", "127.0.0.1::5432", "--memory",
                        "512m", "--memory-swap", "512m", "--volume", f"{self.pg}/data:/var/lib/postgresql/data",
                        "--volume", f"{self.run}/bootstrap-password:/run/secrets/ap-pg-bootstrap:ro",
                        "--volume", f"{self.run}/socket:/var/run/postgresql",
                        "--env", "POSTGRES_PASSWORD_FILE=/run/secrets/ap-pg-bootstrap", image, "postgres", "-c",
                        "shared_buffers=64MB"], check=True, capture_output=True, timeout=120)
        port = subprocess.run(["docker", "port", NAME, "5432/tcp"], check=True, capture_output=True, text=True, timeout=60)
        self.port = int(port.stdout.strip().rsplit(":", 1)[1])
        code, out = self.ap_pg("roles")
        assert code == 0, out
        self.first = self.ap_pg("private-create")
        self.second = self.ap_pg("private-create")
        assert self.first[0] == 0, self.first

    def fill(self):
        self.work_schema = self.root / "work.schema.json"
        self.work_schema.write_text(json.dumps(WORK_SCHEMA))
        self.work = self.store("work", "corpus", "ont_engine", ["work"])
        code, out = self.ont(self.work, "schema", "install", str(self.work_schema))
        assert code == 0, out
        code, out = self.ont(self.work, "action", "apply", stdin={"action_type": "write_note", "request_id": "n-1",
            "parameters": {"note": self.ref("note", "n-1", WORK_SCHEMA), "text": WORK_MARK}})
        assert code == 0, out
        self.schema_file = self.root / "academy-memory.schema.json"
        self.schema_file.write_bytes(academy_file("ontology/academy-memory.schema.json"))
        self.schema = json.loads(self.schema_file.read_text())
        self.lite = self.store("lite")
        code, out = self.ont(self.lite, "schema", "install", str(self.schema_file))
        assert code == 0, out
        actions = self.actions()
        for n in range(0, len(actions), 64):
            code, out = self.ont(self.lite, "action", "batch", stdin={
                "request_id": f"b-{n}", "actions": [{"action_type": t, "parameters": p, "request_id": f"i-{n + i}"}
                                                      for i, (t, p) in enumerate(actions[n:n + 64])]})
            assert code == 0 and out["status"] == "ok", out
        self.objects = len(actions)

    @staticmethod
    def ref(kind, key, schema):
        return {"object_type": kind, "namespace": schema["namespace"], "native_key": key}

    def actions(self):
        """More than 1,000 invented objects of seven types, the Korean and the empty value among them."""
        made, time = [], "2026-11-02T09:00:00Z"
        r = lambda kind, key: self.ref(kind, key, self.schema)
        for s in range(STUDENTS):
            slug = f"invented-{s:02d}"
            who = r("student", slug)
            made.append(("register_student", {"student": who, "slug": slug, "status": "active", "name": f"가상 {s}"}))
            for n in range(3):
                made.append(("bind_textbook", {"binding": r("textbook_binding", f"{slug}|{n}"), "student": who,
                                               "book_no": str(n), "status": "active"}))
            for n in range(12):
                made.append(("record_observation", {
                    "observation": r("observation", f"{slug}|{n}"), "student": who, "kind": "clinic", "observed_at": time,
                    "lesson_date": f"2026-11-{n + 1:02d}", "summary": f'{ACADEMY_MARK} "{n}" \\ 관찰\n{"é" * n}'}))
                made.append(("write_lesson_note", {
                    "note": r("lesson_note", f"{slug}|2026-11-{n + 1:02d}"), "student": who, "text": f"note {n}",
                    "lesson_date": f"2026-11-{n + 1:02d}", "provenance": "teacher_confirmed"}))
            made.append(("open_reminder", {"reminder": r("reminder", f"{slug}|r"), "student": who, "text": "remember"}))
            made.append(("log_inquiry", {"inquiry": r("inquiry", f"{slug}|q"), "student": who, "channel": "call",
                                         "received_on": "2026-11-03", "asker_role": "parent", "topic": "schedule",
                                         "summary": "an invented ask"}))
            made.append(("open_grade", {"grade": r("assessment_grade", f"{slug}|1|1"), "student": who, "ass_no": "1",
                                        "testing_no": "1"}))
        return made

    def move(self, role="academy_engine"):
        """The Academy's store into its database: what the installation does after the rehearsal."""
        cp = subprocess.run([str(Path(BIN) / "ont-pg-corpus"), "sync-and-bench", "--sqlite-dir", str(self.lite),
                             "--domain", "academy_memory", "--host", str(self.run / "socket"), "--user", role,
                             "--database", "academy", "--runs", "1"], capture_output=True, text=True, timeout=300,
                            env=self.env)
        assert cp.returncode == 0, (cp.stdout[-600:], cp.stderr[-600:])
        self.academy = self.store("academy", "academy", "academy_engine", ["academy_memory"])

    def stop(self):
        subprocess.run(["docker", "rm", "--force", "--volumes", NAME], capture_output=True, timeout=120, check=False)
        shutil.rmtree(self.root, ignore_errors=True)


def setUpModule():
    global W
    if not RUNS:
        return
    W = World()
    unittest.addModuleCleanup(W.stop)
    W.start()
    W.fill()
    W.move()


@unittest.skipUnless(RUNS, "AP_PRIVATE_DB_BIN names no engine build, or this is not root with docker")
class PrivateDatabase(unittest.TestCase):
    maxDiff = 2000

    def roster(self, store):
        code, out = W.ont(store, "fn", "sql_roster_overview", stdin={})
        self.assertEqual(code, 0, out)
        self.assertEqual(len(out["answer"]), STUDENTS)
        return out["answer"]

    # (a)
    def test_a_repeated_create_changes_nothing(self):
        self.assertEqual(W.first[1]["changed"], ["role", "database", "revoke", "grant"])
        self.assertEqual((W.second[0], W.second[1]["changed"], W.second[1]["wrong"]), (0, [], []))

    def test_a_each_role_enters_its_own_database_and_is_refused_in_the_other(self):
        for role, database, enters in (("academy_engine", "academy", True), ("ont_engine", "corpus", True),
                                       ("ont_engine", "academy", False), ("academy_engine", "corpus", False),
                                       ("academy_engine", "postgres", False)):
            with self.subTest(role=role, database=database):
                cp = W.psql("SELECT 1;\n", database, role)
                self.assertEqual(cp.returncode == 0, enters, cp.stderr)
                if not enters:
                    self.assertIn("pg_hba.conf", cp.stderr)

    def test_a_no_grant_admits_the_role_of_the_work_if_the_door_were_open(self):
        cp = W.psql("SELECT rolname FROM pg_roles WHERE NOT rolsuper AND rolname !~ '^pg_'"
                    " AND has_database_privilege(rolname, 'academy', 'CONNECT');\n")
        self.assertEqual(cp.stdout.split(), ["academy_engine"])

    def test_a_no_login_reaches_the_private_database_over_tcp(self):
        def first_answer(user, database):
            with socket.create_connection(("127.0.0.1", W.port), timeout=10) as s:
                body = struct.pack("!i", 196608) + f"user\0{user}\0database\0{database}\0\0".encode()
                s.sendall(struct.pack("!i", len(body) + 4) + body)
                return s.recv(1)
        self.assertEqual(first_answer("corpus_reader", "corpus"), b"R", "the other database asks for the password")
        for user in ("corpus_reader", "corpus_writer", "ont_engine", "academy_engine", "postgres"):
            self.assertEqual(first_answer(user, "academy"), b"E", user)

    def test_a_the_engine_is_refused_through_a_marker_that_names_the_other_role_or_database(self):
        crossed = W.store("crossed", "academy", "ont_engine", ["academy_memory"])
        code, out = W.ont(crossed, "fn", "sql_roster_overview", stdin={})
        self.assertNotEqual(code, 0, out)
        W.mark(crossed, "corpus", "academy_engine", ["work"])
        code, out = W.ont(crossed, "search", stdin={"object_type": "note"})
        self.assertNotEqual(code, 0, out)

    # (b) and (c)
    def test_b_no_dump_holds_a_row_of_the_other_and_none_holds_a_scratch_copy(self):
        self.assertEqual(W.ap_pg("scratch-create", "rehearse_seen")[0], 0)
        self.addCleanup(W.ap_pg, "scratch-drop", "rehearse_seen")
        cp = W.psql("CREATE TABLE t AS SELECT 'invented-row-of-a-scratch-copy'::text AS c;\n", "rehearse_seen")
        self.assertEqual(cp.returncode, 0, cp.stderr)
        for verb, held, own, other in (("dump", ["corpus", "postgres"], WORK_MARK, ACADEMY_MARK),
                                       ("dump-hot", ["corpus", "postgres"], WORK_MARK, ACADEMY_MARK),
                                       ("dump-private", ["academy"], ACADEMY_MARK, WORK_MARK)):
            with self.subTest(verb):
                code, out = W.ap_pg(verb)
                self.assertEqual((code, out["databases"]), (0, held), out)
                text = ""
                with tarfile.open(out["file"]) as tar:
                    expected = [m for n in held for m in (f"{n}.dump", f"{n}.counts.json")]
                    self.assertEqual(tar.getnames(), expected)
                    for n in held:
                        # The archive is compressed, so a grep of the file itself would find nothing in either.
                        cp = subprocess.run(["docker", "exec", "-i", "--user", "postgres", NAME, "pg_restore", "-f", "-"],
                                            input=tar.extractfile(f"{n}.dump").read(), capture_output=True, timeout=120)
                        self.assertEqual(cp.returncode, 0, cp.stderr)
                        text += cp.stdout.decode()
                        c = json.loads(tar.extractfile(f"{n}.counts.json").read())
                        self.assertEqual((c["schema"], c["database"]), (1, n))
                        if verb == "dump-hot":
                            self.assertFalse(any(k.startswith('"public".') for k in c["tables"]), c)
                self.assertGreater(text.count(own), 0)
                self.assertEqual((text.count(other), text.count("invented-row-of-a-scratch-copy")), (0, 0))

    def test_b_dump_counts_and_pg_dump_share_one_snapshot(self):
        # spec: specs/ap/archive.md#R62
        # Write a row into work.note after pg_export_snapshot() is called and before pg_dump finishes.
        self.assertEqual(W.psql('CREATE TABLE IF NOT EXISTS "work"."Odd Table" (id int);\n', "corpus").returncode, 0)
        self.addCleanup(W.psql, 'DROP TABLE "work"."Odd Table";\n', "corpus")
        self.assertEqual(W.psql('INSERT INTO "work"."Odd Table" VALUES (1);\n', "corpus").returncode, 0)
        self.assertEqual(W.psql('CREATE TABLE "work"."Parted" (id int) PARTITION BY RANGE (id);\n'
                                'CREATE TABLE "work"."Parted_1" PARTITION OF "work"."Parted" FOR VALUES FROM (0) TO (9);\n'
                                'INSERT INTO "work"."Parted" VALUES (1), (2);\n', "corpus").returncode, 0)
        self.addCleanup(W.psql, 'DROP TABLE "work"."Parted";\n', "corpus")
        self.assertEqual(W.psql('CREATE SCHEMA "a.b"; CREATE TABLE "a.b"."c" (id int); INSERT INTO "a.b"."c" VALUES (1);\n'
                                'CREATE SCHEMA "a"; CREATE TABLE "a"."b.c" (id int); INSERT INTO "a"."b.c" VALUES (1), (2);\n',
                                "corpus").returncode, 0)
        self.addCleanup(W.psql, 'DROP SCHEMA "a.b" CASCADE; DROP SCHEMA "a" CASCADE;\n', "corpus")
        # A temporary table of another session cannot be read by the dump and is no part of it.
        other = subprocess.Popen(["docker", "exec", "-i", "--user", "postgres", NAME, "psql", "-X", "-q", "-A", "-t",
                                  "-U", "postgres", "-d", "corpus"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.addCleanup(other.kill)
        other.stdin.write("CREATE TEMP TABLE of_another (id int);\nSELECT 'ready';\n")
        other.stdin.flush()
        self.assertEqual(other.stdout.readline().strip(), "ready")
        wrapper_dir = W.root / "snap-wrap"
        wrapper_dir.mkdir(exist_ok=True)
        real_docker = shutil.which("docker")
        marker = W.root / "snap-wrote"
        wrapper = wrapper_dir / "docker"
        wrapper.write_text(f"""#!/usr/bin/env python3
import os, subprocess, sys
argv = sys.argv[1:]
if "pg_dump" in argv and any(a.startswith("--snapshot=") for a in argv) and not os.path.exists({str(marker)!r}):
    open({str(marker)!r}, "w").write("1")
    subprocess.run([{real_docker!r}, "exec", "--user", "postgres", {NAME!r}, "psql", "-X", "-v", "ON_ERROR_STOP=1",
                    "-U", "postgres", "-d", "corpus", "-c", 'INSERT INTO "work"."Odd Table" VALUES (2);'],
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
os.execv({real_docker!r}, [{real_docker!r}, *argv])
""")
        wrapper.chmod(0o755)
        env = {**W.env, "PATH": f"{wrapper_dir}:{W.env['PATH']}"}
        cp = subprocess.run([sys.executable, "-I", "-B", str(AP_PG), "dump-hot"], capture_output=True, text=True,
                            timeout=300, env=env)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        out = json.loads(cp.stdout)
        self.assertTrue(marker.exists())
        with tarfile.open(out["file"]) as tar:
            counts = json.loads(tar.extractfile("corpus.counts.json").read())
            self.assertEqual(counts["tables"]['"work"."Odd Table"'], 1)
            self.assertEqual((counts["tables"]['"work"."Parted"'], counts["tables"]['"work"."Parted_1"']), (2, 2))
            self.assertEqual((counts["tables"]['"a.b"."c"'], counts["tables"]['"a"."b.c"']), (1, 2))
            self.assertEqual([t for t in counts["tables"] if "of_another" in t], [])
            dump_bytes = tar.extractfile("corpus.dump").read()
        self.assertNotIn("counts_missing", out)
        self.assertEqual(W.ap_pg("scratch-create", "rehearse_snap")[0], 0)
        self.addCleanup(W.ap_pg, "scratch-drop", "rehearse_snap")
        cp = subprocess.run([real_docker, "exec", "-i", "--user", "postgres", NAME, "pg_restore", "-U", "postgres",
                             "-d", "rehearse_snap", "--no-owner"], input=dump_bytes, capture_output=True, timeout=120)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        cnt = W.psql('SELECT count(*) FROM "work"."Odd Table";\n', "rehearse_snap").stdout.strip()
        self.assertEqual(cnt, "1")
        # Live database holds both rows.
        self.assertEqual(W.psql('SELECT count(*) FROM "work"."Odd Table";\n', "corpus").stdout.strip(), "2")
        other.communicate("\\q\n", timeout=30)
        # No idle snapshot session left open in the server.
        left = W.psql("SELECT count(*) FROM pg_stat_activity WHERE datname = 'corpus' AND state <> 'active'"
                      " AND pid <> pg_backend_pid() AND application_name = 'psql';\n").stdout.strip()
        self.assertEqual(left, "0")

    def test_b_alter_table_during_pg_dump_does_not_deadlock(self):
        # spec: specs/ap/archive.md#R62
        self.assertEqual(W.psql('CREATE TABLE "work"."alter_target" (id int);\n'
                                'INSERT INTO "work"."alter_target" VALUES (1);\n', "corpus").returncode, 0)
        self.addCleanup(W.psql, 'DROP TABLE IF EXISTS "work"."alter_target";\n', "corpus")
        wrapper_dir = W.root / "alter-wrap"
        wrapper_dir.mkdir(exist_ok=True)
        real_docker = shutil.which("docker")
        marker = W.root / "alter-done"
        wrapper = wrapper_dir / "docker"
        wrapper.write_text(f"""#!/usr/bin/env python3
import os, subprocess, sys
argv = sys.argv[1:]
if "pg_dump" in argv and "-d" in argv and argv[argv.index("-d") + 1] == "corpus" and not os.path.exists({str(marker)!r}):
    open({str(marker)!r}, "w").write("started")
    cp = subprocess.run(
        [{real_docker!r}, "exec", "--user", "postgres", {NAME!r}, "psql", "-X", "-v", "ON_ERROR_STOP=1",
         "-U", "postgres", "-d", "corpus", "-c", 'ALTER TABLE "work"."alter_target" ADD COLUMN extra int;'],
        capture_output=True, text=True, timeout=15,
    )
    open({str(marker)!r}, "w").write(f"rc={{cp.returncode}}")
os.execv({real_docker!r}, [{real_docker!r}, *argv])
""")
        wrapper.chmod(0o755)
        env = {**W.env, "PATH": f"{wrapper_dir}:{W.env['PATH']}", "AP_PG_SNAPSHOT_TIMEOUT": "15"}
        cp = subprocess.run([sys.executable, "-I", "-B", str(AP_PG), "dump-hot"], capture_output=True, text=True,
                            timeout=30, env=env)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertEqual(marker.read_text(), "rc=0")
        left = W.psql("SELECT count(*) FROM pg_stat_activity WHERE datname = 'corpus' AND state <> 'active'"
                      " AND pid <> pg_backend_pid() AND application_name = 'psql';\n").stdout.strip()
        self.assertEqual(left, "0")

    def test_b_access_exclusive_after_pg_dump_keeps_dump_with_counts_missing(self):
        # spec: specs/ap/archive.md#R62
        self.assertEqual(W.psql('CREATE TABLE "work"."locked_target" (id int);\n'
                                'INSERT INTO "work"."locked_target" VALUES (1);\n', "corpus").returncode, 0)
        self.addCleanup(W.psql, 'DROP TABLE IF EXISTS "work"."locked_target";\n', "corpus")
        locker = subprocess.Popen(["docker", "exec", "-i", "--user", "postgres", NAME, "psql", "-X", "-q", "-A", "-t",
                                   "-U", "postgres", "-d", "corpus"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.addCleanup(locker.kill)
        wrapper_dir = W.root / "lock-wrap"
        wrapper_dir.mkdir(exist_ok=True)
        real_docker = shutil.which("docker")
        trigger = W.root / "lock-now"
        locked = W.root / "lock-held"
        wrapper = wrapper_dir / "docker"
        wrapper.write_text(f"""#!/usr/bin/env python3
import os, subprocess, sys, time
argv = sys.argv[1:]
if "pg_dump" in argv and "-d" in argv and argv[argv.index("-d") + 1] == "corpus" and not os.path.exists({str(trigger)!r}):
    rc = subprocess.call([{real_docker!r}, *argv])
    open({str(trigger)!r}, "w").write("1")
    deadline = time.monotonic() + 10
    while not os.path.exists({str(locked)!r}) and time.monotonic() < deadline:
        time.sleep(0.05)
    sys.exit(rc)
os.execv({real_docker!r}, [{real_docker!r}, *argv])
""")
        wrapper.chmod(0o755)
        def hold_lock():
            deadline = time.monotonic() + 20
            while not trigger.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            locker.stdin.write('BEGIN; LOCK TABLE "work"."locked_target" IN ACCESS EXCLUSIVE MODE; SELECT \'locked\';\n')
            locker.stdin.flush()
            if locker.stdout.readline().strip() == "locked":
                locked.write_text("1")
        t = threading.Thread(target=hold_lock, daemon=True)
        t.start()
        env = {**W.env, "PATH": f"{wrapper_dir}:{W.env['PATH']}", "AP_PG_SNAPSHOT_TIMEOUT": "15"}
        t0 = time.monotonic()
        cp = subprocess.run([sys.executable, "-I", "-B", str(AP_PG), "dump-hot"], capture_output=True, text=True,
                            timeout=30, env=env)
        elapsed = time.monotonic() - t0
        locker.communicate("ROLLBACK;\n\\q\n", timeout=30)
        t.join(5)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertLess(elapsed, 30.0, elapsed)
        out = json.loads(cp.stdout)
        self.assertIn("corpus", out.get("counts_missing", []), out)
        with tarfile.open(out["file"]) as tar:
            self.assertIn("corpus.dump", tar.getnames())
            self.assertNotIn("corpus.counts.json", tar.getnames())
            rc = subprocess.run([real_docker, "exec", "-i", "--user", "postgres", NAME, "pg_restore", "-f", "-"],
                                input=tar.extractfile("corpus.dump").read(), capture_output=True, timeout=120)
            self.assertEqual(rc.returncode, 0, rc.stderr)
        left = W.psql("SELECT count(*) FROM pg_stat_activity WHERE datname = 'corpus' AND state <> 'active'"
                      " AND pid <> pg_backend_pid() AND application_name = 'psql';\n").stdout.strip()
        self.assertEqual(left, "0")

    def test_c_the_dump_of_the_work_is_restored_alone(self):
        for verb in ("dump", "dump-hot"):
            with self.subTest(verb):
                _, dumped = W.ap_pg(verb)
                target = "rehearse_" + verb.replace("-", "_")
                code, out = W.ap_pg("restore", "--file", dumped["file"], "--database", "corpus", "--into", target)
                self.assertEqual((code, out["ok"]), (0, True), out)
                self.addCleanup(W.ap_pg, "scratch-drop", target)
                back = W.store(target, target, "ont_engine", ["work"])
                code, out = W.ont(back, "search", stdin={"object_type": "note"})
                self.assertEqual(code, 0, out)
                self.assertIn(WORK_MARK, json.dumps(out["result"]))

    def test_c_the_dump_of_the_academy_is_restored_alone_into_its_empty_database(self):
        before = self.roster(W.academy)
        self.assertEqual(before, self.roster(W.lite))
        _, dumped = W.ap_pg("dump-private")
        code, out = W.ap_pg("restore", "--file", dumped["file"], "--database", "academy", "--into", "academy")
        self.assertEqual((code, out["error"]), (1, "target_not_empty"))
        self.assertEqual(W.psql("DROP DATABASE academy WITH (FORCE);\n").returncode, 0)
        self.assertEqual(W.ap_pg("private-create")[1]["changed"], ["database", "revoke", "grant"])
        code, out = W.ap_pg("restore", "--file", dumped["file"], "--database", "academy", "--into", "academy")
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertEqual(self.roster(W.academy), before)
        self.assertEqual(W.ap_pg("private-check")[1]["wrong"], [])
        ref = W.ref("reminder", "after-the-restore", W.schema)
        code, out = W.ont(W.academy, "action", "apply", stdin={"action_type": "open_reminder", "request_id": "after-1",
                                                               "parameters": {"reminder": ref, "text": "still writes"}})
        self.assertEqual((code, out["result"]["outcome"]), (0, "applied"), out)

    def test_c_a_scratch_copy_of_the_academy_is_closed_to_the_role_of_the_work(self):
        _, dumped = W.ap_pg("dump-private")
        code, out = W.ap_pg("restore", "--file", dumped["file"], "--database", "academy", "--into", "rehearse_closed")
        self.addCleanup(W.ap_pg, "scratch-drop", "rehearse_closed")
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertNotEqual(W.psql("SELECT 1;\n", "rehearse_closed", "ont_engine").returncode, 0)

    # (d)
    def restricted(self, domain, version):
        schema = {**WORK_SCHEMA, "domain": domain, "version": version, "pii_classification": "restricted"}
        path = W.root / f"{domain}-{version}.schema.json"
        path.write_text(json.dumps(schema))
        return path

    def test_d_a_restricted_schema_and_its_action_are_accepted_in_the_private_database_only(self):
        own = W.store("own", "academy", "academy_engine", ["academy_vault"])
        code, out = W.ont(own, "schema", "install", str(self.restricted("academy_vault", 1)))
        self.assertEqual(code, 0, out)
        note = W.ref("note", "v-1", WORK_SCHEMA)
        write = {"action_type": "write_note", "request_id": "v-1", "parameters": {"note": note, "text": "restricted"}}
        code, out = W.ont(own, "action", "apply", stdin=write)
        self.assertEqual((code, out["result"]["outcome"]), (0, "applied"), out)

        # In the other database the marking alone is refused: the same schema without it installs.
        marked = self.restricted("work", 2)
        code, out = W.ont(W.work, "schema", "install", str(marked))
        self.assertEqual((code == 0, "store_failure@" in out.get("failure", "")), (False, True), out)
        plain = json.loads(marked.read_text())
        del plain["pii_classification"]
        marked.write_text(json.dumps(plain))
        code, out = W.ont(W.work, "schema", "install", str(marked))
        self.assertEqual(code, 0, out)
        # The same domain through a marker of the other database: refused before any connection, for the action as well.
        W.mark(own, "corpus", "ont_engine", ["academy_vault"])
        for args, stdin in ((("schema", "install", str(W.root / "academy_vault-1.schema.json")), None),
                            (("action", "apply"), write)):
            code, out = W.ont(own, *args, stdin=stdin)
            self.assertNotEqual(code, 0, out)
            self.assertIn("isolation policy", json.dumps(out))

    # (e)
    def test_e_the_rehearsal_moves_compares_and_exports_a_thousand_objects_and_leaves_nothing(self):
        self.assertGreaterEqual(W.objects, 1000)
        backup = W.root / "academy_memory-20261101T000000Z.sqlite"
        shutil.copy(W.lite / "academy_memory.sqlite", backup)
        digest = backup.read_bytes()
        cp = subprocess.run([sys.executable, "-I", "-B", str(REHEARSE), "--backup", str(backup), "--runs", "1", "--bin",
                             BIN], capture_output=True, text=True, timeout=300, env=W.env)
        lines = [json.loads(l) for l in cp.stdout.splitlines()]
        self.assertEqual((cp.returncode, lines[-1]["ok"]), (0, True), cp.stdout)
        steps = {l["step"]: l for l in lines[:-1]}
        self.assertEqual(list(steps), ["start", "source", "server", "private", "copy", "compare", "functions", "export",
                                       "cleanup"])
        self.assertEqual(steps["functions"]["compared"], len(W.schema["functions"]))
        self.assertNotIn(ACADEMY_MARK, cp.stdout)
        self.assertEqual(backup.read_bytes(), digest)
        self.assertFalse(Path(steps["start"]["scratch"]).exists())
        left = subprocess.run(["docker", "ps", "--all", "--quiet", "--filter", f"name={steps['start']['container']}"],
                              capture_output=True, text=True, timeout=60)
        self.assertEqual(left.stdout, "")

    # (f)
    def test_f_the_cache_of_edu_ops_opens_beside_the_marker_and_the_engine_reads_it_from_its_own_directory(self):
        tree = W.root / "edu-ops"
        tree.mkdir()
        archive = subprocess.run(["git", "-C", str(ACADEMY), "archive", "origin/main",
                                  "modules/academy-workbench/tools/edu-ops/src", "apps/academy/dc-gang-a/src"], capture_output=True, check=True, timeout=60)
        subprocess.run(["tar", "-x", "-C", str(tree)], input=archive.stdout, check=True, timeout=60)
        cache = tree / "modules/academy-workbench/tools/edu-ops/src/cache.ts"
        # edu-ops opens its cache itself, with no engine, so the marker in the same directory is not its concern.
        script = W.root / "open-cache.ts"
        script.write_text(f'import {{ AcademyReadCache }} from {json.dumps(str(cache))};\n'
                          f'const c = new AcademyReadCache({{ storeDir: {json.dumps(str(W.academy))} }});\n'
                          'console.log(c.sqlitePath);\n')
        for _ in range(2):  # made, then opened again
            cp = subprocess.run(["bun", str(script)], capture_output=True, text=True, timeout=60, env=W.env)
            self.assertEqual(cp.returncode, 0, cp.stderr)
        opened = Path(cp.stdout.strip())
        self.assertEqual(opened.parent, W.academy)
        self.assertEqual(opened.read_bytes()[:15], b"SQLite format 3")

        # The engine's own SQLite domain academy_read is another matter: a marker makes it invisible in this directory
        # (the failure of 2026-12-19), and a directory without a marker serves it.
        schema = W.root / "academy-read.schema.json"
        schema.write_bytes(academy_file("ontology/academy-read.schema.json"))
        apart = W.store("read")
        code, out = W.ont(apart, "schema", "install", str(schema))
        self.assertEqual(code, 0, out)
        shutil.copy(apart / "academy_read.sqlite", W.academy / "academy_read.sqlite")
        ask = {"domain": "academy_read"}
        code, out = W.ont(W.academy, "describe", stdin=ask)
        self.assertEqual((code == 0, out.get("code")), (False, "unknown_domain"), out)
        code, out = W.ont(apart, "describe", stdin=ask)
        self.assertEqual(code, 0, out)

    # The installation itself (docs/runbooks/ap-pg.md, "Move the Academy's store"): scripts/ap-academy-move, there and back.
    # Real are the engine, the server, scripts/backup-store.sh, gpg, rclone (onto a directory) and the restore drill;
    # `systemctl` runs the backup script as the service does, and `gcloud` hands out a key made here.
    def test_g_the_move_and_its_way_back_lose_no_acknowledged_action(self):
        host = self.host("there-and-back")
        with host.writer() as writer:
            # The finding of the review: a run by hand has its snapshot, holds the lock and still encrypts, while an action
            # is acknowledged. The timer's service would only answer `busy` and exit 0.
            hold = W.root / "hold"
            hold.write_text("")
            by_hand = subprocess.Popen(["bash", str(host.script)], env={**host.env, "PATH": f"{host.slow}:{host.env['PATH']}"},
                                       stdout=subprocess.DEVNULL)
            host.until(lambda: list((host.live / "backup").glob("academy_memory-*.sqlite")))
            self.assertEqual(host.remind("after-the-snapshot-of-that-run"), 0)
            install = subprocess.Popen([sys.executable, "-I", "-B", str(MOVE), "install"], env=host.env, text=True,
                                       stdout=subprocess.PIPE)
            host.until(lambda: not (host.root / "timer").exists())
            time.sleep(1)
            self.assertFalse((host.live / "freeze.json").exists(), "it waits for the run by hand before it freezes")
            hold.unlink()
            out = install.communicate(timeout=300)[0]
            self.assertEqual(by_hand.wait(timeout=60), 0)
        self.assertNotIn(ACADEMY_MARK, out)
        lines = [json.loads(l) for l in out.splitlines()]
        self.assertEqual((install.returncode, lines[-1]), (0, {"ok": True, "verb": "install", "store": "postgresql",
                                                               "frozen": False}), out)
        steps = {l["step"]: l for l in lines[:-1]}
        self.assertEqual((steps["dump"]["remote"], (host.root / "timer").exists()), ("copied", True))
        host.check(self, writer, "after-the-snapshot-of-that-run")
        self.assertTrue(json.loads((host.live / "backend.json").read_text())["database"] == "academy")
        for script_name in ("ap-pupil-terms", "ap-live-copy"):
            cp = subprocess.run([sys.executable, "-I", "-B", str(ROOT / "scripts" / script_name), "--check-store",
                                 "--academy-db", str(host.live / "academy_memory.sqlite")], capture_output=True,
                                text=True, timeout=60, env={**host.env, "AP_BACKUP_CONFIG": str(host.root / "absent.json")})
            self.assertEqual(cp.returncode, 0, (script_name, cp.stdout, cp.stderr))
            self.assertEqual(len(cp.stdout.splitlines()), 1, script_name)
            self.assertEqual(json.loads(cp.stdout), {"ok": True, "store": "postgresql", "pupils": STUDENTS}, script_name)
        self.assertEqual(W.ont(Path(f"{host.live}-read"), "describe", stdin={"domain": "academy_read"})[0], 0)
        self.assertEqual(W.ap_pg("private-check")[1]["wrong"], [])

        # Again on PostgreSQL: nothing is copied a second time.
        code, last, steps = host.move("install")
        self.assertEqual((code, last["store"], "copy" in steps), (0, "postgresql", False), steps)

        # A freeze that a cut verb left: the engine reads the schema version and the roster behind it, and takes a write again.
        (host.live / "freeze.json").write_text('{"reason":"ap-academy-move","for":"back"}')
        self.assertNotEqual(host.remind("while-frozen"), 0)
        code, last, steps = host.move("lift")
        self.assertEqual((code, last), (0, {"ok": True, "verb": "lift", "store": "postgresql", "frozen": False}), steps)
        self.assertEqual(host.remind("after-the-lift"), 0)

        # The monthly drill, on the copy that lies on the remote.
        ran = host.drill()
        out, err = ran.communicate(timeout=120)
        drill = json.loads(out)
        self.assertEqual((ran.returncode, drill["status"], drill["local_sha_match"]), (0, "ok", True), (out, err))
        self.assertRegex(drill["remote_file"], r"^pg-academy-")
        self.assertGreaterEqual(drill["counts"]["academy_memory"]["heads"], W.objects)
        self.assertEqual(W.psql("SELECT count(*) FROM pg_database WHERE datname ~ '^rehearse_';\n").stdout.strip(), "0")

        # What the runbook does before a refresh of the DDL.
        code, dumped = W.ap_pg("dump-domain", "--database", "academy", "--schema", "academy_memory")
        self.assertEqual(code, 0, dumped)
        code, out = W.ap_pg("verify-dump", "--file", dumped["file"], "--database", "academy", "--schema", "academy_memory",
                            "--verify-restore")
        self.assertEqual((code, out.get("staging_restore_verified")), (0, True), out)
        code, out = W.ont(host.live, "pg", "refresh-ddl", "--domain", "academy_memory", "--dry-run")
        self.assertEqual(code, 0, out)

        with host.writer() as writer:
            code, last, steps = host.move("back", "--everything")
        self.assertEqual((code, last), (0, {"ok": True, "verb": "back", "store": "sqlite", "frozen": False}), steps)
        host.check(self, writer, "after-the-snapshot-of-that-run")
        self.assertEqual(host.remind("home-again"), 0)
        self.assertEqual(W.psql("SELECT (SELECT count(*) FROM pg_database WHERE datname = 'academy'),"
                                " (SELECT count(*) FROM pg_roles WHERE rolname = 'academy_engine');\n").stdout.strip(), "0|0")
        self.assertEqual(host.script.read_text(), host.older)

    def host(self, name):
        """A host of its own whose store is not moved yet."""
        self.assertEqual(W.psql("DROP DATABASE IF EXISTS academy WITH (FORCE);\n").returncode, 0)
        host = Host(W, name)
        self.addCleanup(host.close)
        return host

    def moved(self, name):
        """A host whose store lies in PostgreSQL. Its hourly backup has run once before: the rehearsal takes that copy."""
        host = self.host(name)
        subprocess.run(["systemctl", "start", "ont-backup-academy.service"], env=host.env, check=True, capture_output=True,
                       timeout=120)
        code, last, steps = host.move("install")
        self.assertEqual((code, last["store"]), (0, "postgresql"), (last, steps))
        return host

    def scratch(self):
        return W.psql("SELECT datname FROM pg_database WHERE datname ~ '^rehearse' ORDER BY 1;\n").stdout.split()

    def stays_frozen(self, host, *args):
        """Somebody is still connected to the database that is left: the store stays frozen, and the answer says who."""
        code, last, steps = host.move(*args, wait="2")
        error = last["error"]
        self.assertEqual((code, error["code"], last["store"], last["frozen"]), (1, "freeze_stays", "sqlite", True), steps)
        self.assertRegex(error["detail"], "^database_in_use: 1 sessions in academy")
        self.assertNotEqual(host.remind("while-frozen"), 0)

    def test_h_a_way_back_that_was_cut_asks_the_server_who_is_still_connected(self):
        host = self.moved("cut")
        self.assertEqual(host.remind("on-postgresql"), 0)
        for again in ("lift", "back"):
            with self.subTest(again):
                host.cut_back()
                with host.session():
                    self.stays_frozen(host, "back")
                    self.stays_frozen(host, "back")
                    self.stays_frozen(host, "lift")
                code, last, steps = host.move(again)
                self.assertEqual((code, last), (0, {"ok": True, "verb": again, "store": "sqlite", "frozen": False}), steps)
                self.assertNotIn("export", steps)
                self.assertEqual((host.remind(f"after-{again}"), host.holds("on-postgresql")), (0, True))
            if again == "lift":
                self.assertEqual(host.move("install")[0], 0)
        # A session without a cut: `back` finds it before its lift and leaves the store where it was.
        self.assertEqual(host.move("install")[0], 0)
        with host.session():
            code, last, steps = host.move("back", wait="2")
            self.assertEqual((code, last["error"]["code"], last["store"], last["frozen"]),
                             (1, "database_in_use", "postgresql", False), steps)
        self.assertEqual(host.move("back")[0], 0)
        self.assertTrue(all(map(host.holds, ("on-postgresql", "after-lift", "after-back"))))

    def test_i_everything_waits_for_a_drill_and_then_drops_the_copies_before_the_role_that_owns_them(self):
        host = self.moved("copies")
        # A drill that has made its copy and still reads it.
        hold = W.root / "hold-drill"
        hold.write_text("")
        drill = host.drill(AP_PG_BIN=str(host.slow / "ap-pg"))
        self.addCleanup(drill.kill)
        host.until(lambda: (host.root / "restored").exists())
        running = self.scratch()
        self.assertRegex(" ".join(running), r"^rehearse_drill_academy_\d{8}t\d{6}z$")
        code, last, steps = host.move("back", "--everything", wait="2")
        self.assertEqual((code, last["error"]["code"], last["store"], last["frozen"]), (1, "drill_runs", "sqlite", False), steps)
        self.assertEqual((self.scratch(), W.psql("SELECT 1;\n", "academy").returncode), (running, 0))
        hold.unlink()
        out, err = drill.communicate(timeout=120)
        self.assertEqual((drill.returncode, json.loads(out)["status"]), (0, "ok"), (out, err))
        self.assertEqual(self.scratch(), [])

        # What a killed drill, a killed step `dump` and a hand have left.
        dumped = W.ap_pg("dump-private")[1]["file"]
        left = ["rehearse_by_hand", "rehearse_drill_academy_20261101t000000z", "rehearse_first_dump"]
        for name in left:
            self.addCleanup(W.ap_pg, "scratch-drop", name)
            code, out = W.ap_pg("restore", "--file", dumped, "--database", "academy", "--into", name)
            self.assertEqual((code, out["ok"]), (0, True), out)
        code, last, steps = host.move("back", "--everything")
        self.assertEqual((code, last["error"]["code"], self.scratch()), (1, "role_in_use", ["rehearse_by_hand"]), steps)
        self.assertIn("rehearse_by_hand", last["error"]["detail"])
        cp = W.psql("DROP ROLE academy_engine;\n")
        self.assertIn("some objects depend on it", cp.stderr, "what the fake of the offline tests says is what the server does")
        self.assertEqual(W.ap_pg("scratch-drop", "rehearse_by_hand")[0], 0)

        # The finding: with nothing but the copies of killed runs left, one call ends it.
        self.assertEqual(W.ap_pg("private-create")[0], 0)
        for name in left[1:]:
            self.assertEqual(W.ap_pg("restore", "--file", dumped, "--database", "academy", "--into", name)[0], 0)
        code, last, steps = host.move("back", "--everything")
        self.assertEqual((code, last), (0, {"ok": True, "verb": "back", "store": "sqlite", "frozen": False}), steps)
        self.assertEqual((steps["drop"]["copies"], steps["drop"]["database"], self.scratch()), (2, True, []))
        self.assertEqual(W.psql("SELECT count(*) FROM pg_roles WHERE rolname = 'academy_engine';\n").stdout.strip(), "0")
        self.assertEqual((host.script.read_text(), host.remind("home-again")), (host.older, 0))


class Host:
    """What the installation finds on the host, made in the scratch directory of `world`."""

    def __init__(self, world, name):
        self.world, self.root = world, world.root / f"host-{name}"
        self.live, self.bin, self.slow = world.store(f"live-{name}"), self.root / "bin", self.root / "slow"
        for d in (self.root, self.bin, self.slow, self.root / "remote"):
            d.mkdir()
        shutil.copy(world.lite / "academy_memory.sqlite", self.live)
        schema = world.root / "academy-read.schema.json"
        schema.write_bytes(academy_file("ontology/academy-read.schema.json"))
        code, out = world.ont(self.live, "schema", "install", str(schema))
        assert code == 0, out
        self.shm = Path(tempfile.mkdtemp(prefix="ap-move-test-", dir="/dev/shm"))
        self.gpg = Path(tempfile.mkdtemp(prefix="mv.", dir="/tmp"))  # an agent's socket allows a short path only
        gpg = ["gpg", "--homedir", str(self.gpg), "--batch", "--quiet", "--pinentry-mode", "loopback", "--passphrase", ""]
        subprocess.run([*gpg, "--quick-generate-key", "move@example.invalid", "default", "default", "never"], check=True,
                       capture_output=True, timeout=120)
        for name, verb in (("public.asc", "--export"), ("secret.asc", "--export-secret-keys")):
            (self.root / name).write_bytes(subprocess.run([*gpg, "--armor", verb], check=True, capture_output=True,
                                                          timeout=60).stdout)
        (self.root / "rclone.conf").write_text(f"[r]\ntype = alias\nremote = {self.root / 'remote'}\n")
        config = self.root / "backup-academy.json"
        config.write_text(json.dumps({"store": str(self.live), "state": str(self.root / "state"), "remote": "r:academy",
                                      "recipient": str(self.root / "public.asc")}))
        self.script = self.root / "backup-store.sh"
        self.older = (ROOT / "scripts" / "backup-store.sh").read_text() + "# the older one\n"
        self.script.write_text(self.older)
        self.env = {**world.env, "PATH": f"{self.bin}:{world.env['PATH']}", "AP_BACKUP_CONFIG": str(config),
                    "AP_MOVE_CONFIG": str(config), "AP_MOVE_DIR": str(self.root / "keep"), "AP_MOVE_SCRIPT": str(self.script),
                    "AP_MOVE_TOOL": str(AP_PG), "AP_MOVE_WAIT": "60", "AP_PG_BIN": str(AP_PG),
                    "RCLONE_CONFIG": str(self.root / "rclone.conf")}
        (self.root / "timer").write_text("")
        for path, text in ((self.bin / "systemctl", f"""case "$1 $2" in
  "is-active ont-backup-academy.timer") [ -e {self.root}/timer ] && echo active || echo inactive ;;
  "stop ont-backup-academy.timer") rm -f {self.root}/timer ;;
  "start ont-backup-academy.timer") touch {self.root}/timer ;;
  "is-active ont-backup-academy.service" | "is-active ap-restore-drill-academy.service") echo inactive ;;
  "start ont-backup-academy.service") exec bash {self.script} ;;
  *) exit 9 ;;
esac"""),
                           (self.bin / "gcloud", f"cat {self.root}/secret.asc"),
                           (self.bin / "record", """cat > /dev/null; echo '{"status":"ok","result":{"outcome":"applied"}}'"""),
                           (self.slow / "ap-pg", f"""{AP_PG} "$@" || exit
[ "$1" != restore ] || {{ touch {self.root}/restored; while [ -e {world.root}/hold-drill ]; do sleep 0.1; done; }}"""),
                           (self.slow / "gpg", f"""while [ -e {world.root}/hold ]; do sleep 0.1; done; exec {shutil.which('gpg')} "$@" """)):
            path.write_text(f"#!/usr/bin/env bash\n{text}\n")
            path.chmod(0o755)

    def close(self):
        subprocess.run(["gpgconf", "--homedir", str(self.gpg), "--kill", "all"], capture_output=True, timeout=60, check=False)
        for d in (self.gpg, self.shm):
            shutil.rmtree(d, ignore_errors=True)

    @staticmethod
    def until(holds):
        deadline = time.monotonic() + 60
        while not holds():
            assert time.monotonic() < deadline, "waited 60 seconds in vain"
            time.sleep(0.05)

    def holds(self, key):
        return self.world.ont(self.live, "get", stdin={"id": self.world.ref("reminder", key, self.world.schema)})[0] == 0

    def drill(self, **env):
        return subprocess.Popen(["bash", str(ROOT / "scripts" / "restore-drill.sh")], text=True, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, env={
                                    **self.env, "AP_DRILL_DOMAIN": "academy_memory", "AP_DRILL_SHM_BASE": str(self.shm),
                                    "AP_DRILL_RECORD_STORE": "/invented/work", "ONT_BIN": str(self.bin / "record"), **env})

    def cut_back(self):
        """`back`, killed just after it took the marker away: SQLite is the store, frozen, and nobody has asked yet."""
        cp = subprocess.run([sys.executable, "-I", "-B", "-c", killed(), str(MOVE), "after", "remove", "backend.json", "back"],
                            capture_output=True, text=True, timeout=300, env=self.env)
        assert cp.returncode == -signal.SIGKILL, (cp.stdout, cp.stderr)
        assert [(self.live / n).exists() for n in ("backend.json", "freeze.json")] == [False, True], cp.stdout

    @contextlib.contextmanager
    def session(self):
        """One real session of the engine's own role in the database, idle, as an engine that has found PostgreSQL has it."""
        one = subprocess.Popen(["docker", "exec", "-i", "--user", "root", NAME, "psql", "-X", "-At", "-U", "academy_engine", "-d",
                                "academy"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        try:
            one.stdin.write("SELECT 'here';\n")
            one.stdin.flush()
            assert one.stdout.readline().strip() == "here"
            yield
        finally:
            one.communicate(timeout=60)

    def remind(self, key):
        return self.world.ont(self.live, "action", "apply", stdin={
            "action_type": "open_reminder", "request_id": key,
            "parameters": {"reminder": self.world.ref("reminder", key, self.world.schema), "text": "invented"}})[0]

    @contextlib.contextmanager
    def writer(self):
        """Somebody who writes all the while: {key: whether the engine acknowledged it}."""
        said, stop = {}, threading.Event()

        def write():
            while not stop.is_set():
                key = f"w-{time.monotonic_ns()}"
                said[key] = self.remind(key) == 0
                time.sleep(0.3)
        thread = threading.Thread(target=write)
        thread.start()
        try:
            yield said
        finally:
            stop.set()
            thread.join()

    def check(self, test, said, *more):
        """The store holds each acknowledged action and none of the refused ones."""
        held = {k: self.holds(k) for k in said}
        test.assertEqual(held, said)
        test.assertEqual(set(said.values()), {True, False}, "some were written, and some met the freeze")
        for key in more:
            test.assertTrue(self.holds(key), key)

    def move(self, *args, wait="60"):
        cp = subprocess.run([sys.executable, "-I", "-B", str(MOVE), *args], capture_output=True, text=True, timeout=300,
                            env={**self.env, "AP_MOVE_WAIT": wait})
        lines = [json.loads(l) for l in cp.stdout.splitlines()]
        return cp.returncode, lines[-1], {l["step"]: l for l in lines[:-1]}


if __name__ == "__main__":
    unittest.main()
