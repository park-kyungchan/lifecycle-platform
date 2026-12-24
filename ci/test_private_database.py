"""The separation of the database of personal data from the database of the work, on a real server (engine/specs/ont/
store-pg.md R49; docs/runbooks/ap-pg.md). Everything here is invented; no live store, and not the container ap-pg, is
touched: the server is a container of its own (the image of deploy/ap-pg.service, 512 MB, a random loopback port) that
is removed at the end.

It runs only where AP_PRIVATE_DB_BIN names a directory with `ont` and `ont-pg-corpus` built from this tree, for root and
with docker; elsewhere it is a declared skip (ci/skips.json, private-database-server). The schema of the Academy and the
cache of edu-ops are read from the checkout AP_ACADEMY_REPO at origin/main, so the test holds for the present ones."""
import json
import os
import shutil
import socket
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
AP_PG = ROOT / "scripts" / "ap-pg"
REHEARSE = ROOT / "scripts" / "ap-academy-rehearse"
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
                    self.assertEqual(tar.getnames(), [f"{n}.dump" for n in held])
                    for member in tar:
                        # The archive is compressed, so a grep of the file itself would find nothing in either.
                        cp = subprocess.run(["docker", "exec", "-i", "--user", "postgres", NAME, "pg_restore", "-f", "-"],
                                            input=tar.extractfile(member).read(), capture_output=True, timeout=120)
                        self.assertEqual(cp.returncode, 0, cp.stderr)
                        text += cp.stdout.decode()
                self.assertGreater(text.count(own), 0)
                self.assertEqual((text.count(other), text.count("invented-row-of-a-scratch-copy")), (0, 0))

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

    # The installation's own steps (docs/runbooks/ap-pg.md, "Move the Academy's store"), there and back.
    def test_g_the_move_and_its_way_back_lose_no_action_and_admit_none_in_between(self):
        self.assertEqual(W.psql("DROP DATABASE academy WITH (FORCE);\n").returncode, 0)
        self.assertEqual(W.ap_pg("private-create")[0], 0)
        live = W.store("live")
        shutil.copy(W.lite / "academy_memory.sqlite", live / "academy_memory.sqlite")

        def remind(key):
            return W.ont(live, "action", "apply", stdin={"action_type": "open_reminder", "request_id": key, "parameters": {
                "reminder": W.ref("reminder", key, W.schema), "text": "invented"}})

        def held(key):
            return W.ont(live, "get", stdin={"id": W.ref("reminder", key, W.schema)})[0] == 0

        def tool(verb, *args):
            cp = subprocess.run([str(Path(BIN) / "ont-pg-corpus"), verb, "--domain", "academy_memory", "--host",
                                 str(W.run / "socket"), "--user", "academy_engine", "--database", "academy", *args],
                                capture_output=True, text=True, timeout=300, env=W.env)
            self.assertEqual((cp.returncode, json.loads(cp.stdout)["ok"]), (0, True), cp.stderr)

        self.assertEqual(remind("before")[0], 0)
        (live / "freeze.json").write_text("{}")
        self.assertNotEqual(remind("while-frozen")[0], 0)
        code, out = W.ont(live, "backup")
        self.assertEqual(code, 0, out)
        copy = W.root / "move"
        copy.mkdir()
        shutil.copy(out["result"]["files"][0]["path"], copy / "academy_memory.sqlite")
        tool("sync-and-bench", "--sqlite-dir", str(copy), "--runs", "1")
        W.mark(live, "academy", "academy_engine", ["academy_memory"])
        self.assertNotEqual(remind("while-frozen")[0], 0)
        (live / "freeze.json").unlink()
        code, out = W.ont(live, "pg", "reconcile-indexes", "--domain", "academy_memory")
        self.assertEqual(code, 0, out)
        self.assertEqual((held("before"), held("while-frozen")), (True, False))
        self.assertEqual(remind("after")[0], 0)

        (live / "freeze.json").write_text("{}")
        tool("export", "--to", str(copy / "back.sqlite"))
        (live / "backend.json").unlink()
        os.replace(copy / "back.sqlite", live / "academy_memory.sqlite")
        (live / "freeze.json").unlink()
        self.assertEqual((held("before"), held("after"), held("while-frozen")), (True, True, False))
        self.assertEqual(remind("home-again")[0], 0)


if __name__ == "__main__":
    unittest.main()
