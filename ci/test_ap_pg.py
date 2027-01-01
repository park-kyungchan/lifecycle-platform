#!/usr/bin/env python3
"""Offline tests of scripts/ap-pg (the host's PostgreSQL with pgvector in the container ap-pg) and of its unit files
deploy/ap-pg.service, deploy/ap-pg-dump.{service,timer}. No container starts and no host file is read: the script
runs as a subprocess against a fake `docker` and a fake `systemctl` on PATH that note every argv and stdin, with
AP_PG_DIR and RUNTIME_DIRECTORY in temporary directories; probe's socket answers from a mock server on a Unix socket in
RUNTIME_DIRECTORY."""
import base64
import contextlib
import hashlib
import hmac
import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import socket
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "ap-pg"
DEPLOY = REPO_ROOT / "deploy"
DIGEST = "sha256:5b07d56d9dff59b4dcfa6bb385f1870c9c4a2f30389bab4444e8d361e0739061"
loader = importlib.machinery.SourceFileLoader("ap_pg", str(SCRIPT))
spec = importlib.util.spec_from_loader("ap_pg", loader)
appg = importlib.util.module_from_spec(spec)
loader.exec_module(appg)

# The fake docker: notes {"argv", "stdin"} per call in $FAKE_LOG and answers as a running ap-pg would. FAKE_READY
# (pg_isready's exit), FAKE_PSQL_RC, FAKE_PORT (docker port's lines, "\n"-joined), FAKE_VECTOR (the available version,
# empty for none), FAKE_HBA_ERRORS and FAKE_HBA_TRUST (error and trust rows the readback adds) and FAKE_RM_RC change its
# answers. Its psql and pg_dump admit only `exec --user postgres` (peer), and its readback of pg_hba_file_rules and
# pg_ident_file_mappings reads $AP_PG_DIR/data/pg_hba.conf and pg_ident.conf.
FAKE_DOCKER = r'''#!PYTHON
import json, os, sys
argv = sys.argv[1:]
stdin = ""
env = os.environ.get
opts = {}
rest = argv[1:]
while argv[:1] == ["exec"] and rest and rest[0].startswith("-"):
    if rest[0] in ("--user", "-u"):
        opts["user"], rest = rest[1], rest[2:]
    else:
        opts[rest[0]], rest = True, rest[1:]
def _log(entry):
    with open(os.environ["FAKE_LOG"], "a") as fh:
        fh.write(json.dumps(entry) + "\n")
interactive_psql = (
    argv[:1] == ["exec"] and "-i" in opts and len(rest) >= 2 and rest[1] == "psql"
)
if "-i" in opts and not interactive_psql:
    stdin = sys.stdin.read()
if not interactive_psql:
    _log({"prog": "docker", "argv": argv, "stdin": stdin})

def rules(name):
    path = os.path.join(env("AP_PG_DIR"), "data", name)
    if not os.path.exists(path):
        return []
    with open(path) as fh:
        return [l.split() for l in fh if l.strip() and not l.lstrip().startswith("#")]

def private(**change):
    """What private-create made so far: the catalog of the fake server, one file beside the log."""
    path = os.environ["FAKE_LOG"] + ".private"
    held = json.load(open(path)) if os.path.exists(path) else {}
    if change:
        held.update(change)
        with open(path, "w") as fh:
            json.dump(held, fh)
    return held

if argv[:1] == ["exec"]:
    name, cmd = rest[0], rest[1:]
    if name != env("FAKE_NAME", "ap-pg"):
        sys.stderr.write("Error: No such container: %s\n" % name)
        sys.exit(1)
    if cmd[0] == "sh":
        sys.exit(0)
    if cmd[0] == "pg_isready":
        sys.exit(int(env("FAKE_READY", "0")))
    if cmd[0] in ("psql", "pg_dump") and opts.get("user") != "postgres":
        sys.stderr.write('FATAL:  Peer authentication failed for user "postgres"\n')
        sys.exit(2)
    if cmd[0] == "pg_dump":
        db = cmd[cmd.index("-d") + 1]
        if env("FAKE_SNAPSHOT_MODE") in ("die_after_export", "session_lives_after_export") and any(a.startswith("--snapshot=") for a in cmd):
            sys.stdout.buffer.write(b"stale partial")
            sys.stdout.buffer.flush()
            sys.stderr.write("pg_dump: error: could not import the requested snapshot\n")
            sys.exit(1)
        sys.stdout.buffer.write(b"PGDMP fake archive of " + db.encode())
        sys.exit(int(env("FAKE_DUMP_RC", "0")))
    if cmd[0] == "pg_restore":
        sys.exit(int(env("FAKE_RESTORE_RC", "0")))
    if cmd[0] == "psql":
        rc = int(env("FAKE_PSQL_RC", "0"))
        if rc:
            if interactive_psql:
                stdin = sys.stdin.read()
                _log({"prog": "docker", "argv": argv, "stdin": stdin})
            sys.stderr.write("ERROR:  fake failure\n")
            sys.exit(rc)
        if interactive_psql:
            first_line = sys.stdin.readline()
            if "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY" in first_line:
                mode = env("FAKE_SNAPSHOT_MODE", "ok")
                db_name = cmd[cmd.index("-d") + 1]
                all_tables = [
                    ["public", "docs", 10],
                    ["work", "action_log", 4],
                    ["work", "heads", 3],
                    ["work", "history", 5],
                ]
                if env("FAKE_DB_TABLES_JSON"):
                    all_tables = json.loads(env("FAKE_DB_TABLES_JSON")).get(db_name, all_tables)
                elif env("FAKE_TABLES_JSON"):
                    all_tables = json.loads(env("FAKE_TABLES_JSON"))
                _log({"prog": "docker-snap-open", "argv": argv, "stdin": first_line})
                if mode == "eof":
                    sys.exit(1)
                if mode == "hang":
                    import time
                    time.sleep(5)
                    sys.exit(0)
                def pg_ident(ident):
                    return '"' + ident.replace('"', '""') + '"'
                def pg_lit(val):
                    return "'" + val.replace("'", "''") + "'"
                buf = ""
                while True:
                    line = sys.stdin.readline()
                    if not line or line.strip() == "\\q":
                        break
                    buf += line
                    if not line.strip().endswith(";"):
                        continue
                    q = buf
                    buf = ""
                    if "SET LOCAL " in q:
                        _log({"prog": "docker-snap-set", "argv": argv, "stdin": q})
                    elif "pg_export_snapshot" in q:
                        _log({"prog": "docker-snap-export", "argv": argv, "stdin": q})
                        if mode == "hang_export":
                            import time
                            time.sleep(10)
                            sys.exit(0)
                        if "json_build_object" in q:
                            if mode == "no_snapshot":
                                print(json.dumps({"snapshot": "", "tables": [["work", "heads"]]}), flush=True)
                                continue
                            chosen = []
                            for s, t, n in all_tables:
                                if s in ("pg_catalog", "information_schema", "pg_toast"):
                                    continue
                                if "NOT IN" in q and pg_lit(s) in q:
                                    continue
                                chosen.append([s, t])
                            print(json.dumps({"snapshot": f"snap-{db_name}-1", "tables": chosen}), flush=True)
                            if mode == "die_after_export":
                                _log({"prog": "docker-snap-died", "argv": argv, "stdin": ""})
                                sys.exit(1)
                        else:
                            if mode == "no_snapshot":
                                print("not a valid snapshot!", flush=True)
                                continue
                            print(f"snap-{db_name}-1", flush=True)
                            if mode == "die_after_export":
                                _log({"prog": "docker-snap-died", "argv": argv, "stdin": ""})
                                sys.exit(1)
                    elif "FROM pg_catalog.pg_class" in q:
                        _log({"prog": "docker-snap-list", "argv": argv, "stdin": q})
                        chosen = []
                        for s, t, n in all_tables:
                            if s in ("pg_catalog", "information_schema", "pg_toast"):
                                continue
                            if "NOT IN" in q and pg_lit(s) in q:
                                continue
                            chosen.append([s, t])
                        print(json.dumps(chosen), flush=True)
                        if mode == "stall_stdin_on_count":
                            import time
                            time.sleep(30)
                            sys.exit(0)
                    elif "json_agg(json_build_array(" in q:
                        _log({"prog": "docker-snap-sql", "argv": argv, "stdin": q})
                        if mode == "lock_timeout":
                            sys.stderr.write("ERROR:  canceling statement due to lock timeout\n")
                            sys.exit(1)
                        if mode == "cut_counts":
                            sys.stdout.write('[["work","heads",')
                            sys.stdout.flush()
                            sys.exit(0)
                        if mode == "bad_counts_form":
                            print(json.dumps({"wrong": "form"}), flush=True)
                            continue
                        if mode == "hang_counts":
                            import time
                            time.sleep(10)
                            sys.exit(0)
                        if mode == "first_db_count_fails" and db_name == env("FAKE_FAIL_DB", "corpus"):
                            sys.stderr.write("ERROR:  canceling statement due to lock timeout\n")
                            sys.exit(1)
                        counts = []
                        for s, t, n in all_tables:
                            if f"FROM {pg_ident(s)}.{pg_ident(t)}" in q:
                                counts.append([s, t, n])
                        print(json.dumps(counts), flush=True)
                    elif q.strip().startswith(("COMMIT", "ROLLBACK")):
                        _log({"prog": "docker-snap-end", "argv": argv, "stdin": q})
                        if mode == "hang_after_commit" and q.strip().startswith("COMMIT"):
                            import time
                            time.sleep(60)
                _log({"prog": "docker-snap-closed", "argv": argv, "stdin": ""})
                sys.exit(0)
            stdin = first_line + sys.stdin.read()
            _log({"prog": "docker", "argv": argv, "stdin": stdin})
        if "pg_available_extensions" in stdin:
            print("1\t17.12 (Debian 17.12-1.pgdg120+1)\t%s" % env("FAKE_VECTOR", "1.0.0"))
        elif "FROM pg_database WHERE datallowconn" in stdin:
            names = env("FAKE_DATABASES", "corpus\npostgres").split("\n")
            print("\n".join(sorted(names + (["academy"] if private().get("database") else []))))
        elif "FROM pg_authid" in stdin:
            p = private()
            print("%s\t0\t%d\t%s\t%s" % ("ok" if p.get("role") else "absent", 1 if p.get("database") else 0,
                                          "PUBLIC" if p.get("public") else "", p.get("grant", "")))
        elif stdin.startswith("CREATE ROLE academy_engine "):
            private(role=True)
        elif stdin == "CREATE DATABASE academy;\n":
            private(database=True, public=True)
        elif stdin.startswith("REVOKE ALL ON DATABASE academy FROM PUBLIC"):
            private(public=False)
        elif "GRANT CONNECT, CREATE ON DATABASE academy TO academy_engine" in stdin:
            private(grant="CONNECT,CREATE")
        elif "relkind IN" in stdin:
            print(env("FAKE_OWN", "0\t0"))
        elif "pg_hba_file_rules" in stdin:
            hba, ident = rules("pg_hba.conf"), rules("pg_ident.conf")
            errors, trust = int(env("FAKE_HBA_ERRORS", "0")), int(env("FAKE_HBA_TRUST", "0"))
            trust += sum(1 for r in hba if "trust" in r)
            ont_maps = sum(1 for r in ident if len(r) == 3 and r[0] == "ont" and r[2] == "ont_engine")
            feed_maps = sum(1 for r in ident if len(r) == 3 and r[0] == "kcpalantir" and r[2] == "kcpalantir_ro")
            own_maps = sum(1 for r in ident if r == ["academy", "root", "academy_engine"])
            print("%d\t%d\t%d\t0\t%d\t%d\t%d" % (errors, trust, len(hba) + errors + int(env("FAKE_HBA_TRUST", "0")), ont_maps, feed_maps, own_maps))
        elif "pg_reload_conf" in stdin:
            # The postmaster reads the files FAKE_RELOAD_LAG new connections later.
            private(loaded=private().get("loaded", 0) + 1, lag=int(env("FAKE_RELOAD_LAG", "0")))
            print("t")
        elif "pg_conf_load_time" in stdin:
            p = private()
            late = p.get("lag", 0) > 0
            if late:
                private(lag=p["lag"] - 1)
            print(p.get("loaded", 0) - late)
        elif "FROM pg_extension" in stdin:
            if env("FAKE_VECTOR", "1.0.0"):
                print(env("FAKE_VECTOR", "1.0.0"))
        sys.exit(0)
    sys.exit(0)
if argv[:1] == ["port"]:
    if argv[1] != env("FAKE_NAME", "ap-pg"):
        sys.exit(1)
    print(env("FAKE_PORT", "127.0.0.1:5432"))
    sys.exit(0)
if argv[:1] == ["inspect"]:
    if argv[-1] != env("FAKE_NAME", "ap-pg"):
        sys.exit(1)
    cid = env("FAKE_CID", "")
    if not cid:
        sys.exit(1)
    print(cid)
    sys.exit(0)
if argv[:1] == ["rm"]:
    sys.exit(int(env("FAKE_RM_RC", "0")))
if argv[:2] == ["container", "inspect"]:
    sys.exit(1)
sys.exit(0)
'''

FAKE_SYSTEMCTL = r'''#!PYTHON
import json, os, sys
argv = sys.argv[1:]
with open(os.environ["FAKE_LOG"], "a") as fh:
    fh.write(json.dumps({"prog": "systemctl", "argv": argv, "stdin": ""}) + "\n")
if argv[:1] == ["is-active"]:
    print("inactive")
    sys.exit(3)
if argv[:1] == ["is-enabled"]:
    print("static" if argv[1].endswith("-dump.service") else os.environ.get("FAKE_ENABLED", "disabled"))
    sys.exit(1)
sys.exit(0)
'''


class Bed(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = Path(self.tmp.name)
        self.bin = root / "bin"
        self.bin.mkdir()
        for name, body in (("docker", FAKE_DOCKER), ("systemctl", FAKE_SYSTEMCTL)):
            p = self.bin / name
            p.write_text(body.replace("PYTHON", sys.executable, 1))
            p.chmod(0o755)
        self.pg = root / "var" / "pg"
        self.run_dir = root / "run"
        self.cgroup_root = root / "cgroup"
        self.log = root / "log.jsonl"
        self.env = {
            "PATH": f"{self.bin}:/usr/bin:/bin",
            "AP_PG_DIR": str(self.pg),
            "RUNTIME_DIRECTORY": str(self.run_dir),
            "AP_PG_CGROUP_ROOT": str(self.cgroup_root),
            "AP_PG_WAIT": "0",
            "FAKE_LOG": str(self.log),
        }

    def tearDown(self):
        self.tmp.cleanup()

    def ap_pg(self, *args, **env):
        cp = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *args], capture_output=True, text=True,
                            env={**self.env, **env}, timeout=60)
        lines = cp.stdout.splitlines()
        self.assertEqual(len(lines), 1, (cp.stdout, cp.stderr))
        return cp.returncode, json.loads(lines[0]), cp

    def calls(self, prog=None):
        if not self.log.exists():
            return []
        rows = [json.loads(l) for l in self.log.read_text().splitlines()]
        return [r for r in rows if prog is None or r["prog"] == prog]

    def passwords(self):
        return json.loads((self.pg / "secrets.json").read_text())


HBA = ("local all postgres peer\n"
       "local academy academy_engine peer map=academy\n"
       "local academy all reject\n"
       "local all ont_engine peer map=ont\n"
       "local corpus kcpalantir_ro peer map=kcpalantir\n"
       "host academy all all reject\n"
       "host all all all scram-sha-256\n")
IDENT = "ont root ont_engine\nkcpalantir kcpalantir-feed kcpalantir_ro\nacademy root academy_engine\n"
# What the image's initdb leaves: synthetic, with the trust lines roles replaces.
INITDB_HBA = "# synthetic\nlocal all all trust\nhost all all 127.0.0.1/32 trust\nhost all all all scram-sha-256\n"


class PgSocket:
    """A mock server on a Unix socket: answers `auth` (0: AuthenticationOk, as peer does) to every startup, then
    SELECT 1; notes each startup's parameters in `startups`."""

    def __init__(self, path, auth=0):
        self.path, self.auth, self.startups = str(path), auth, []
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.bind(self.path)
        self.sock.listen(4)
        self.sock.settimeout(30)
        self.thread = threading.Thread(target=self.serve, daemon=True)
        self.thread.start()

    @staticmethod
    def read(conn, n):
        data = b""
        while len(data) < n:
            chunk = conn.recv(n - len(data))
            if not chunk:
                raise OSError("closed")
            data += chunk
        return data

    @staticmethod
    def send(conn, tag, body):
        conn.sendall(tag + struct.pack("!i", len(body) + 4) + body)

    def serve(self):
        try:
            conn = self.sock.accept()[0]
        except OSError:
            return
        with conn:
            try:
                (length,) = struct.unpack("!i", self.read(conn, 4))
                body = self.read(conn, length - 4)
                words = body[4:].split(b"\0")
                self.startups.append(dict(zip((w.decode() for w in words[0::2]), (w.decode() for w in words[1::2]))))
                self.send(conn, b"R", struct.pack("!i", self.auth) + (b"SCRAM-SHA-256\0\0" if self.auth == 10 else b""))
                if self.auth != 0:
                    self.read(conn, 1)
                    return
                self.send(conn, b"S", b"server_version\x0017.12\x00")
                self.send(conn, b"Z", b"I")
                head = self.read(conn, 5)
                query = self.read(conn, struct.unpack("!i", head[1:])[0] - 4)
                if head[:1] == b"Q" and query == b"SELECT 1\0":
                    self.send(conn, b"T", b"\x00\x01?column?\x00" + bytes(6) + struct.pack("!ihih", 23, 4, -1, 0))
                    self.send(conn, b"D", struct.pack("!hi", 1, 1) + b"1")
                    self.send(conn, b"C", b"SELECT 1\0")
                else:
                    self.send(conn, b"E", b"SERROR\0C42601\0Msyntax error\0\0")
                self.send(conn, b"Z", b"I")
                self.read(conn, 5)
            except OSError:
                pass

    def close(self):
        self.sock.close()
        self.thread.join(30)


class DoorServer:
    """A mock server on a Unix socket that admits the (role, database) pairs of `doors` as peer does and refuses the
    others with an error, for as many connections as come."""

    def __init__(self, path, doors):
        self.doors = set(doors)
        path.parent.mkdir(parents=True, exist_ok=True)
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.bind(str(path))
        self.sock.listen(16)
        self.thread = threading.Thread(target=self.serve, daemon=True)
        self.thread.start()

    def serve(self):
        read, send = PgSocket.read, PgSocket.send
        while True:
            try:
                conn = self.sock.accept()[0]
            except OSError:
                return
            with conn:
                try:
                    (length,) = struct.unpack("!i", read(conn, 4))
                    words = [w.decode() for w in read(conn, length - 4)[4:].split(b"\0")]
                    asked = dict(zip(words[0::2], words[1::2]))
                    if (asked["user"], asked["database"]) not in self.doors:
                        send(conn, b"E", b"SFATAL\0C28000\0Mno entry\0\0")
                        continue
                    send(conn, b"R", struct.pack("!i", 0))
                    send(conn, b"Z", b"I")
                    head = read(conn, 5)
                    read(conn, struct.unpack("!i", head[1:])[0] - 4)
                    send(conn, b"T", b"\x00\x01?column?\x00" + bytes(6) + struct.pack("!ihih", 23, 4, -1, 0))
                    send(conn, b"D", struct.pack("!hi", 1, 1) + b"1")
                    send(conn, b"C", b"SELECT 1\0")
                    send(conn, b"Z", b"I")
                    read(conn, 5)
                except OSError:
                    pass

    def close(self):
        with contextlib.suppress(OSError):
            self.sock.shutdown(socket.SHUT_RDWR)
        self.sock.close()
        self.thread.join(30)


class Prepare(Bed):
    def test_prepare_makes_the_directory_and_the_secrets_file_once(self):
        code, out, _ = self.ap_pg("prepare")
        self.assertEqual((code, out["ok"], out["secrets"]), (0, True, "created"))
        self.assertEqual(stat.S_IMODE(self.pg.stat().st_mode), 0o700)
        for sub in ("data", "dumps"):
            self.assertTrue((self.pg / sub).is_dir())
        path = self.pg / "secrets.json"
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        pw = self.passwords()
        self.assertEqual(sorted(pw), ["corpus_reader", "corpus_writer", "postgres"])
        self.assertEqual(len(set(pw.values())), 3)
        self.assertTrue(all(len(v) >= 32 for v in pw.values()))
        before = (path.read_bytes(), path.stat().st_ino, path.stat().st_mtime_ns)
        boot = (self.run_dir / "bootstrap-password").read_text()
        self.assertNotIn(boot, pw.values())
        self.assertEqual(stat.S_IMODE((self.run_dir / "bootstrap-password").stat().st_mode), 0o400)
        # The socket directory the container's /var/run/postgresql is mounted from.
        self.assertTrue((self.run_dir / "socket").is_dir())
        self.assertEqual(stat.S_IMODE((self.run_dir / "socket").stat().st_mode), 0o755)

        os.chmod(self.pg, 0o755)
        os.chmod(self.run_dir / "socket", 0o700)
        code, out, _ = self.ap_pg("prepare")
        self.assertEqual((code, out["secrets"]), (0, "kept"))
        self.assertEqual((path.read_bytes(), path.stat().st_ino, path.stat().st_mtime_ns), before)
        self.assertEqual(stat.S_IMODE(self.pg.stat().st_mode), 0o700)
        # A fresh throwaway bootstrap at each start, never a password of the secrets file.
        self.assertNotEqual((self.run_dir / "bootstrap-password").read_text(), boot)
        self.assertEqual(stat.S_IMODE((self.run_dir / "socket").stat().st_mode), 0o755)

    def test_prepare_never_rewrites_an_invalid_secrets_file(self):
        self.pg.mkdir(parents=True)
        (self.pg / "secrets.json").write_text('{"postgres": "x"}')
        code, out, _ = self.ap_pg("prepare")
        self.assertEqual((code, out["ok"], out["error"]), (1, False, "secrets_invalid"))
        self.assertEqual((self.pg / "secrets.json").read_text(), '{"postgres": "x"}')


class Roles(Bed):
    def test_roles_send_verifiers_on_stdin_and_grant_the_reader_now_and_later(self):
        self.ap_pg("prepare")
        code, out, _ = self.ap_pg("roles")
        self.assertEqual((code, out["ok"], out["database"], out["vector"]), (0, True, "corpus", "1.0.0"))
        psql = [c for c in self.calls("docker") if "psql" in c["argv"]]
        self.assertEqual([c["argv"][c["argv"].index("-d") + 1] for c in psql], ["postgres", "corpus", "postgres",
                                                                                 "postgres"])
        self.assertTrue(all(c["argv"][:5] == ["exec", "-i", "--user", "postgres", "ap-pg"] for c in psql))
        cluster, database = psql[0]["stdin"], psql[1]["stdin"]
        pw = self.passwords()
        for user in ("postgres", "corpus_writer", "corpus_reader"):
            m = re.search(rf"ALTER ROLE {user} [^;]*PASSWORD '(SCRAM-SHA-256\$[^']+)'", cluster)
            self.assertIsNotNone(m, user)
            iters, salt, stored, server = re.match(r"SCRAM-SHA-256\$(\d+):([^$]+)\$([^:]+):(.+)$", m.group(1)).groups()
            salted = hashlib.pbkdf2_hmac("sha256", pw[user].encode(), base64.b64decode(salt), int(iters))
            client_key = hmac.new(salted, b"Client Key", hashlib.sha256).digest()
            self.assertEqual(base64.b64decode(stored), hashlib.sha256(client_key).digest(), user)
            self.assertEqual(base64.b64decode(server), hmac.new(salted, b"Server Key", hashlib.sha256).digest())
        self.assertIn("CREATE DATABASE corpus", cluster)
        self.assertIn("\\gexec", cluster)
        self.assertIn("CREATE EXTENSION IF NOT EXISTS vector;", database)
        self.assertIn("GRANT SELECT ON ALL TABLES IN SCHEMA public TO corpus_reader;", database)
        self.assertIn("ALTER DEFAULT PRIVILEGES FOR ROLE postgres IN SCHEMA public GRANT SELECT ON TABLES TO "
                      "corpus_reader;", database)
        self.assertIn("ALTER DEFAULT PRIVILEGES FOR ROLE corpus_writer IN SCHEMA public GRANT SELECT ON TABLES TO "
                      "corpus_reader;", database)
        # The throwaway bootstrap is gone once postgres has the password of the secrets file.
        self.assertFalse((self.run_dir / "bootstrap-password").exists())
        # Idempotent: a second run answers the same.
        code, again, _ = self.ap_pg("roles")
        self.assertEqual((code, again), (0, out))

    def test_roles_write_peer_hba_without_trust(self):
        self.ap_pg("prepare")
        data = self.pg / "data"
        (data / "pg_hba.conf").write_text(INITDB_HBA)
        code, out, _ = self.ap_pg("roles")
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertEqual(out["roles"], ["corpus_reader", "corpus_writer", "ont_engine"])
        # The whole of both files: local peer only, TCP scram-sha-256 only, no trust anywhere.
        hba = (data / "pg_hba.conf").read_text()
        self.assertEqual(hba, HBA)
        self.assertNotIn("trust", hba)
        self.assertEqual((data / "pg_ident.conf").read_text(), IDENT)
        for name in ("pg_hba.conf", "pg_ident.conf"):
            self.assertEqual(stat.S_IMODE((data / name).stat().st_mode), 0o600, name)
        # The replaced file is kept once, with its stamp; no new file is left behind.
        before = sorted(n for n in os.listdir(data) if n.startswith("pg_hba.conf.before-"))
        self.assertEqual(len(before), 1, before)
        self.assertRegex(before[0], r"^pg_hba\.conf\.before-\d{8}T\d{6}Z$")
        self.assertEqual((data / before[0]).read_text(), INITDB_HBA)
        self.assertEqual(stat.S_IMODE((data / before[0]).stat().st_mode), 0o600)
        self.assertEqual(sorted(os.listdir(data)), sorted(["pg_hba.conf", "pg_ident.conf", before[0]]))
        self.assertEqual(out["hba"], {"rules": 7, "before": before[0]})
        # The role, then the reload, then the readback.
        psql = [c["stdin"] for c in self.calls("docker") if "psql" in c["argv"]]
        cluster, database = psql[0], psql[1]
        self.assertIn("CREATE ROLE ont_engine;", cluster)
        self.assertIn("ALTER ROLE ont_engine WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS"
                      " PASSWORD NULL;", cluster)
        self.assertIn("CREATE ROLE kcpalantir_ro;", cluster)
        self.assertIn("ALTER ROLE kcpalantir_ro WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS"
                      " PASSWORD NULL;", cluster)
        self.assertNotIn("kcpalantir_ro", database)
        self.assertFalse(re.search(r"(?m)^(GRANT|REVOKE)\b.*\bkcpalantir_ro\b", cluster))
        self.assertIn("GRANT CONNECT, CREATE ON DATABASE corpus TO ont_engine;", cluster)
        self.assertIn("GRANT USAGE ON SCHEMA corpus TO ont_engine;", database)
        self.assertNotIn("ont_engine", database.replace("TO ont_engine;", ""))
        self.assertIn("SELECT pg_reload_conf()", psql[2])
        self.assertIn("pg_hba_file_rules", psql[3])
        self.assertIn("auth_method = 'trust'", psql[3])
        # The readers' grants stay as they were.
        self.assertIn("GRANT CONNECT ON DATABASE corpus TO corpus_reader;", cluster)
        self.assertIn("GRANT CONNECT, TEMPORARY ON DATABASE corpus TO corpus_writer;", cluster)
        # A second run keeps the first file it replaced and adds none.
        code, again, _ = self.ap_pg("roles")
        self.assertEqual((code, again), (0, out))
        self.assertEqual(sorted(n for n in os.listdir(data) if n.startswith("pg_hba.conf.before-")), before)
        # A readback with an error row or a trust row fails.
        for env in ({"FAKE_HBA_ERRORS": "1"}, {"FAKE_HBA_TRUST": "1"}):
            code, bad, _ = self.ap_pg("roles", **env)
            self.assertEqual((code, bad["ok"], bad["error"]), (1, False, "hba_unreadable"), env)
        # The script writes exactly these texts.
        self.assertEqual(appg.HBA, HBA)
        self.assertEqual(appg.IDENT, IDENT)

    def test_roles_write_no_backup_when_there_was_no_file(self):
        self.ap_pg("prepare")
        code, out, _ = self.ap_pg("roles")
        self.assertEqual((code, out["hba"]), (0, {"rules": 7, "before": None}))
        self.assertEqual((self.pg / "data" / "pg_hba.conf").read_text(), HBA)

    def test_roles_wait_for_the_server_and_fail_when_it_never_answers(self):
        self.ap_pg("prepare")
        code, out, _ = self.ap_pg("roles", FAKE_READY="2")
        self.assertEqual((code, out["ok"], out["error"]), (1, False, "not_ready"))
        self.assertFalse(any("psql" in c["argv"] for c in self.calls("docker")))
        self.assertTrue((self.run_dir / "bootstrap-password").exists())

    def test_roles_without_the_secrets_file_fail(self):
        code, out, _ = self.ap_pg("roles")
        self.assertEqual((code, out["error"]), (1, "secrets_missing"))

    def test_roles_do_not_echo_psql_errors(self):
        self.ap_pg("prepare")
        code, out, cp = self.ap_pg("roles", FAKE_PSQL_RC="3")
        self.assertEqual((code, out["error"], out["detail"]), (1, "psql_failed", "exit status 3"))
        self.assertEqual(cp.stderr, "")


class Probe(Bed):
    def make_cgroup(self, rel: str, current: str, stat_body: str, max_body: str) -> Path:
        cg = self.cgroup_root / rel
        cg.mkdir(parents=True)
        (cg / "memory.current").write_text(current)
        (cg / "memory.stat").write_text(stat_body)
        (cg / "memory.max").write_text(max_body)
        return cg

    def test_probe_ok_on_loopback_with_vector(self):
        code, out, _ = self.ap_pg("probe")
        self.assertEqual(code, 0)
        self.assertEqual(
            out,
            {"ok": True, "version": "17.12", "vector": "1.0.0", "listen": ["127.0.0.1:5432"], "memory": None,
             "socket": False},
        )
        call = [c for c in self.calls("docker") if "psql" in c["argv"]][0]
        self.assertIn("SELECT 1", call["stdin"])

    def test_probe_reports_memory_from_systemd_scope_cgroup_v2(self):
        cid = "a" * 64
        self.make_cgroup(
            f"system.slice/docker-{cid}.scope",
            "524288000\n",
            "anon 134217728\nfile 360000000\nshmem 30070272\nkernel_stack 1048576\n",
            "1610612736\n",
        )
        code, out, _ = self.ap_pg("probe", FAKE_CID=cid)
        self.assertEqual(code, 0)
        self.assertEqual(
            out,
            {
                "ok": True,
                "version": "17.12",
                "vector": "1.0.0",
                "listen": ["127.0.0.1:5432"],
                "memory": {
                    "current_bytes": 524288000,
                    "anon_bytes": 134217728,
                    "file_bytes": 360000000,
                    "shmem_bytes": 30070272,
                    "limit_bytes": 1610612736,
                },
                "socket": False,
            },
        )

    def test_probe_reports_memory_from_docker_cgroup_fallback_and_max_limit(self):
        cid = "b" * 64
        self.make_cgroup(
            f"docker/{cid}",
            "200000000\n",
            "anon 50000000\nfile 140000000\nshmem 10000000\n",
            "max\n",
        )
        code, out, _ = self.ap_pg("probe", FAKE_CID=cid)
        self.assertEqual(code, 0)
        self.assertEqual(
            out["memory"],
            {
                "current_bytes": 200000000,
                "anon_bytes": 50000000,
                "file_bytes": 140000000,
                "shmem_bytes": 10000000,
                "limit_bytes": None,
            },
        )

    def test_probe_returns_null_memory_when_cgroup_dir_absent(self):
        code, out, _ = self.ap_pg("probe", FAKE_CID="c" * 64)
        self.assertEqual((code, out["ok"], out["memory"]), (0, True, None))

    def test_probe_fails_on_any_other_published_address(self):
        for port in ("0.0.0.0:5432", "127.0.0.1:5432\n[::]:5432", "100.64.0.1:5432"):
            code, out, _ = self.ap_pg("probe", FAKE_PORT=port)
            self.assertEqual((code, out["ok"]), (1, False), port)
            self.assertEqual(sorted(out), ["listen", "memory", "ok", "socket", "vector", "version"])

    def test_probe_fails_without_vector_or_server(self):
        code, out, _ = self.ap_pg("probe", FAKE_VECTOR="")
        self.assertEqual((code, out["ok"], out["vector"]), (1, False, None))
        code, out, _ = self.ap_pg("probe", FAKE_NAME="other")
        self.assertEqual(out, {"ok": False, "version": None, "vector": None, "listen": [], "memory": None,
                               "socket": False})
        self.assertEqual(code, 1)

    def serve(self, auth=0):
        sock_dir = self.run_dir / "socket"
        sock_dir.mkdir(parents=True, exist_ok=True)
        server = PgSocket(sock_dir / ".s.PGSQL.5432", auth)
        self.addCleanup(server.close)
        return server

    def test_probe_answers_socket_when_select_1_answers_as_ont_engine(self):
        server = self.serve()
        code, out, _ = self.ap_pg("probe")
        self.assertEqual((code, out["ok"], out["socket"]), (0, True, True), out)
        server.close()
        self.assertEqual(len(server.startups), 1)
        self.assertEqual((server.startups[0]["user"], server.startups[0]["database"]), ("ont_engine", "corpus"))

    def test_probe_socket_is_false_when_the_socket_asks_a_password(self):
        server = self.serve(auth=10)
        code, out, _ = self.ap_pg("probe")
        self.assertEqual((code, out["ok"], out["socket"]), (0, True, False), out)
        server.close()
        self.assertEqual(server.startups[0]["user"], "ont_engine")


class Dump(Bed):
    def write_archive_record(self, state_dir, rid, paths, *, state="restorable", cls="pg-dumps-old",
                             manifest_sha=None, manifest_bytes=None, row_overrides=None):
        import gzip
        state_dir.mkdir(parents=True, exist_ok=True)
        rows = []
        for idx, p in enumerate(paths):
            st = os.lstat(p)
            row = {
                "path": os.path.abspath(str(p)).lstrip("/"),
                "size": st.st_size,
                "mtime_ns": st.st_mtime_ns,
                "sha256": hashlib.sha256(p.read_bytes()).hexdigest(),
            }
            if row_overrides and idx in row_overrides:
                row.update(row_overrides[idx])
            rows.append(row)
        raw = ("\n".join(json.dumps(r, separators=(",", ":")) for r in rows) + "\n").encode()
        sha = hashlib.sha256(raw).hexdigest() if manifest_sha is None else manifest_sha
        mp = state_dir / f"{rid}.manifest.gz"
        if manifest_bytes is not None:
            mp.write_bytes(manifest_bytes)
        else:
            mp.write_bytes(gzip.compress(raw, mtime=0))
        rec = {"id": rid, "class": cls, "state": state, "sha256": sha}
        with (state_dir / "log.jsonl").open("ab") as fh:
            fh.write((json.dumps(rec, separators=(",", ":")) + "\n").encode())
        return rec

    # spec: specs/ap/archive.md#R61
    def test_dump_writes_every_database_and_keeps_the_newest_three(self):
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        old = [f"ap-pg-2020010{d}T034000Z.dump" for d in range(1, 5)]
        for n in old:
            (dumps / n).write_bytes(b"old")
        (dumps / "other.dump").write_bytes(b"not ours")
        state = Path(self.tmp.name) / "archive-state"
        self.write_archive_record(state, "pg-dumps-old-1", [dumps / old[0]], state="restorable")
        self.write_archive_record(state, "pg-dumps-old-2", [dumps / old[1]], state="pruned")
        db_tables = {
            "corpus": [["public", "docs", 10], ["work", "action_log", 4], ["work", "heads", 3], ["work", "history", 5]],
            "postgres": [["public", "notes", 7]],
        }
        code, out, _ = self.ap_pg(
            "dump",
            AP_ARCHIVE_STATE=str(state),
            FAKE_DB_TABLES_JSON=json.dumps(db_tables),
        )
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertNotIn("counts_missing", out)
        self.assertEqual(out["databases"], ["corpus", "postgres"])
        name = Path(out["file"]).name
        self.assertRegex(name, r"^ap-pg-\d{8}T\d{6}Z\.dump$")
        self.assertEqual(out["removed"], old[:2])
        self.assertEqual(out["kept_not_on_drive"], [])
        self.assertEqual(
            sorted(n for n in os.listdir(dumps) if n != ".dump-daily.lock"),
            sorted([*old[2:], name, "other.dump"]),
        )
        self.assertEqual(stat.S_IMODE((dumps / name).stat().st_mode), 0o600)
        with tarfile.open(dumps / name) as tar:
            self.assertEqual(tar.getnames(), ["corpus.dump", "corpus.counts.json", "postgres.dump", "postgres.counts.json"])
            self.assertEqual(tar.extractfile("corpus.dump").read(), b"PGDMP fake archive of corpus")
            c_counts = json.loads(tar.extractfile("corpus.counts.json").read())
            p_counts = json.loads(tar.extractfile("postgres.counts.json").read())
            self.assertEqual(c_counts, {
                "schema": 1, "database": "corpus",
                "tables": {'"public"."docs"': 10, '"work"."action_log"': 4, '"work"."heads"': 3, '"work"."history"': 5},
            })
            self.assertEqual(p_counts, {
                "schema": 1, "database": "postgres",
                "tables": {'"public"."notes"': 7},
            })
        dumped = [c["argv"] for c in self.calls("docker") if "pg_dump" in c["argv"]]
        self.assertEqual(dumped, [["exec", "--user", "postgres", "ap-pg", "pg_dump", "-Fc",
                                   f"--snapshot=snap-{db}-1", "-U", "postgres", "-d", db]
                                  for db in ("corpus", "postgres")])
        # Order in the calls for every database: export, pg_dump, count, commit.
        entries = [json.loads(l) for l in self.log.read_text().splitlines() if l]
        seq = []
        for e in entries:
            if e["prog"] == "docker-snap-export":
                seq.append("export")
            elif e["prog"] == "docker" and "pg_dump" in e["argv"]:
                seq.append("pg_dump")
            elif e["prog"] == "docker-snap-sql":
                seq.append("count")
            elif e["prog"] == "docker-snap-end":
                seq.append("end")
        self.assertEqual(seq, ["export", "pg_dump", "count", "end"] * 2, seq)
        # SET LOCAL lock_timeout and statement_timeout below session limit were sent before counting.
        sets = [c["stdin"] for c in self.calls("docker-snap-set")]
        self.assertTrue(any("lock_timeout = '5s'" in s for s in sets), sets)
        self.assertTrue(any("statement_timeout =" in s for s in sets), sets)
        # Both snapshot sessions were closed cleanly.
        self.assertEqual(len(self.calls("docker-snap-open")), 2)
        self.assertEqual(len(self.calls("docker-snap-closed")), 2)

    # spec: specs/ap/archive.md#R61
    def test_dump_deletes_only_proved_and_keeps_unproved_on_drive(self):
        import gzip
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        state = Path(self.tmp.name) / "archive-state"
        # 15 old dumps -> 16 after dump(); keep newest 3, inspect oldest 13
        names = [f"ap-pg-202001{d:02d}T034000Z.dump" for d in range(1, 16)]
        for n in names:
            (dumps / n).write_bytes(b"old-dump-" + n.encode())
        # Proved: restorable, pruned, closed (deleted)
        self.write_archive_record(state, "rec-restorable", [dumps / names[0]], state="restorable")
        self.write_archive_record(state, "rec-pruned", [dumps / names[1]], state="pruned")
        self.write_archive_record(state, "rec-closed", [dumps / names[2]], state="closed")
        # names[3]: no record
        # names[4]: state uploaded
        self.write_archive_record(state, "rec-uploaded", [dumps / names[4]], state="uploaded")
        # names[5]: state verified
        self.write_archive_record(state, "rec-verified", [dumps / names[5]], state="verified")
        # names[6]: other size
        self.write_archive_record(state, "rec-size", [dumps / names[6]], row_overrides={0: {"size": 1}})
        # names[7]: other mtime_ns
        self.write_archive_record(state, "rec-mtime", [dumps / names[7]], row_overrides={0: {"mtime_ns": 1}})
        # names[8]: missing manifest
        self.write_archive_record(state, "rec-missing-mf", [dumps / names[8]])
        (state / "rec-missing-mf.manifest.gz").unlink()
        # names[9]: damaged manifest (bad gzip)
        self.write_archive_record(state, "rec-bad-gz", [dumps / names[9]], manifest_bytes=b"not-gzip")
        # names[10]: damaged manifest (sha256 mismatch)
        self.write_archive_record(state, "rec-bad-sha", [dumps / names[10]], manifest_sha="0" * 64)
        # names[11]: damaged manifest (bad json)
        self.write_archive_record(state, "rec-bad-json", [dumps / names[11]],
                                  manifest_bytes=gzip.compress(b"{bad json\n", mtime=0),
                                  manifest_sha=hashlib.sha256(b"{bad json\n").hexdigest())
        # names[12]: damaged log line (valid manifest written, truncated JSON line in log)
        rec12 = self.write_archive_record(state, "rec-damaged-line", [dumps / names[12]])
        with (state / "log.jsonl").open("r+b") as fh:
            lines = fh.read().splitlines(keepends=True)
            lines[-1] = lines[-1][:len(lines[-1]) // 2] + b"\n"
            fh.seek(0)
            fh.truncate()
            fh.writelines(lines)
        self.assertEqual(rec12["id"], "rec-damaged-line")
        # > KEEP + 3 fails while keeping the new dump and all unproved dumps.
        code, out, cp = self.ap_pg("dump", AP_ARCHIVE_STATE=str(state), INVOCATION_ID="inv-unproved-0001")
        self.assertEqual((code, out["ok"], out["error"]), (1, False, "dumps_not_on_drive"), out)
        self.assertEqual(out["kept_not_on_drive"], names[3:13])
        remaining = sorted(n for n in os.listdir(dumps) if appg.DUMP_NAME.match(n))
        self.assertEqual(len(remaining), 13)
        for n in names[:3]:
            self.assertNotIn(n, remaining)
        for n in names[3:]:
            self.assertIn(n, remaining)
        ap_pass = json.loads(cp.stderr.strip().removeprefix("AP_PASS "))
        self.assertEqual(ap_pass["members"][0]["member_result"], "failed")
        self.assertEqual(ap_pass["members"][0]["reason_code"], "dumps_not_on_drive")

        # Last line per id wins: restorable followed by uploaded -> NOT proved.
        state2 = Path(self.tmp.name) / "archive-state-2"
        self.write_archive_record(state2, "rec-last-wins", [dumps / names[3]], state="restorable")
        self.write_archive_record(state2, "rec-last-wins", [dumps / names[3]], state="uploaded")
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_STATE": str(state2)}):
            self.assertEqual(appg._proved_pg_dumps(), set())

    # spec: specs/ap/archive.md#R61
    def test_dump_no_record_stays(self):
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        state = Path(self.tmp.name) / "empty-archive-state"
        old = [f"ap-pg-2020010{d}T034000Z.dump" for d in range(1, 5)]
        for n in old:
            (dumps / n).write_bytes(b"old")
        code, out, _ = self.ap_pg("dump", AP_ARCHIVE_STATE=str(state))
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertEqual(out["removed"], [])
        self.assertEqual(out["kept_not_on_drive"], old[:2])
        for n in old:
            self.assertTrue((dumps / n).exists())

    # spec: specs/ap/archive.md#R61
    def test_dump_dumps_not_on_drive_names_file_and_removed(self):
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        state = Path(self.tmp.name) / "state-p1"
        old = [f"ap-pg-2020010{d}T034000Z.dump" for d in range(1, 8)]
        for n in old:
            (dumps / n).write_bytes(b"old-" + n.encode())
        self.write_archive_record(state, "rec-p1", [dumps / old[0]], state="restorable")
        code, out, _ = self.ap_pg("dump", AP_ARCHIVE_STATE=str(state))
        self.assertEqual((code, out["ok"], out["error"]), (1, False, "dumps_not_on_drive"), out)
        self.assertIn("file", out, out)
        self.assertTrue(Path(out["file"]).is_file(), out)
        self.assertRegex(Path(out["file"]).name, r"^ap-pg-\d{8}T\d{6}Z\.dump$")
        self.assertEqual(out.get("removed"), [old[0]], out)
        self.assertEqual(out["kept_not_on_drive"], old[1:5])

    # spec: specs/ap/archive.md#R61, R62
    def test_dump_dumps_not_on_drive_reports_counts_missing(self):
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        state = Path(self.tmp.name) / "state-missing-counts"
        old = [f"ap-pg-2020010{d}T034000Z.dump" for d in range(1, 7)]
        for n in old:
            (dumps / n).write_bytes(b"old-" + n.encode())
        code, out, _ = self.ap_pg(
            "dump",
            AP_ARCHIVE_STATE=str(state),
            FAKE_DATABASES="corpus",
            FAKE_SNAPSHOT_MODE="lock_timeout",
        )
        self.assertEqual((code, out["ok"], out["error"]), (1, False, "dumps_not_on_drive"), out)
        self.assertEqual(out.get("counts_missing"), ["corpus"], out)
        self.assertTrue(Path(out["file"]).is_file(), out)
        self.assertEqual(len([n for n in os.listdir(dumps) if appg.DUMP_NAME.match(n)]), 7)

    # spec: specs/ap/archive.md#R61
    def test_dump_low_disk_prunes_proved_dumps_first_and_rechecks(self):
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        state = Path(self.tmp.name) / "state-p2"
        old = [f"ap-pg-2020010{d}T034000Z.dump" for d in range(1, 6)]
        for n in old:
            (dumps / n).write_bytes(b"old-" + n.encode())
        # Prove oldest (beyond KEEP=3) and newest (inside KEEP=3: must stay).
        self.write_archive_record(state, "rec-old", [dumps / old[0]], state="restorable")
        self.write_archive_record(state, "rec-new", [dumps / old[4]], state="restorable")
        low = type("Usage", (), {"free": appg.MIN_FREE_BYTES - 1})()
        with mock.patch.dict(os.environ, {**self.env, "AP_ARCHIVE_STATE": str(state)}), \
             mock.patch.object(appg.shutil, "disk_usage", return_value=low):
            with self.assertRaises(appg.Fail) as ctx:
                appg.dump([])
        self.assertEqual(ctx.exception.code, "low_disk")
        self.assertEqual(ctx.exception.fields.get("removed"), [old[0]], ctx.exception.fields)
        self.assertEqual(ctx.exception.fields.get("kept_not_on_drive"), [old[1]], ctx.exception.fields)
        self.assertFalse((dumps / old[0]).exists())
        for n in old[1:]:
            self.assertTrue((dumps / n).exists(), n)
        self.assertFalse(any("pg_dump" in c["argv"] for c in self.calls("docker")))

        # Recovering after pre-prune proceeds to write the new dump and reports removed.
        old2 = [f"ap-pg-2020020{d}T034000Z.dump" for d in range(1, 6)]
        for n in old:
            (dumps / n).unlink(missing_ok=True)
        for n in old2:
            (dumps / n).write_bytes(b"old-" + n.encode())
        state2 = Path(self.tmp.name) / "state-p2b"
        self.write_archive_record(state2, "rec-old2", [dumps / old2[0]], state="restorable")
        ok_usage = type("Usage", (), {"free": appg.MIN_FREE_BYTES + 1024})()
        emitted = {}
        with mock.patch.dict(os.environ, {**self.env, "AP_ARCHIVE_STATE": str(state2)}), \
             mock.patch.object(appg.shutil, "disk_usage", side_effect=[low, ok_usage]), \
             mock.patch.object(appg, "emit", side_effect=emitted.update):
            rc = appg.dump([])
        self.assertEqual((rc, emitted.get("ok"), emitted.get("removed")), (0, True, [old2[0]]))
        self.assertTrue(Path(emitted["file"]).is_file())
        self.assertFalse((dumps / old2[0]).exists())
        for n in old2[1:]:
            self.assertTrue((dumps / n).exists(), n)

    # spec: specs/ap/archive.md#R61
    def test_dump_ap_pass_detail_counts_unproved_and_distinguishes_unreadable_log(self):
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        old = [f"ap-pg-2020010{d}T034000Z.dump" for d in range(1, 5)]
        for n in old:
            (dumps / n).write_bytes(b"old-" + n.encode())
        absent_state = Path(self.tmp.name) / "absent-archive-state"
        code, out, cp = self.ap_pg("dump", AP_ARCHIVE_STATE=str(absent_state), INVOCATION_ID="inv-norec-1")
        self.assertEqual((code, out["ok"]), (0, True), out)
        p_norec = json.loads(cp.stderr.strip().removeprefix("AP_PASS "))
        d_norec = p_norec["members"][0]["detail"]
        self.assertIn("kept_not_on_drive=2", d_norec)
        self.assertNotIn("unreadable", d_norec)

        # Unreadable log.jsonl (symlink refused by O_NOFOLLOW even as root) -> told apart from no record.
        bad_state = Path(self.tmp.name) / "bad-archive-state"
        bad_state.mkdir(parents=True)
        target = bad_state / "real.jsonl"
        target.write_text("")
        (bad_state / "log.jsonl").symlink_to(target)
        # Keep total <= 6 so the run still exits 0.
        for n in os.listdir(dumps):
            if appg.DUMP_NAME.match(n):
                (dumps / n).unlink()
        for n in old:
            (dumps / n).write_bytes(b"old-" + n.encode())
        code, out, cp = self.ap_pg("dump", AP_ARCHIVE_STATE=str(bad_state), INVOCATION_ID="inv-unread-1")
        self.assertEqual((code, out["ok"]), (0, True), out)
        p_bad = json.loads(cp.stderr.strip().removeprefix("AP_PASS "))
        d_bad = p_bad["members"][0]["detail"]
        self.assertIn("kept_not_on_drive=2", d_bad)
        self.assertIn("archive_log=unreadable", d_bad)

    # spec: specs/ap/archive.md#R61
    def test_dump_fifo_in_archive_state_does_not_hang_and_is_not_proved(self):
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        old = [f"ap-pg-2020010{d}T034000Z.dump" for d in range(1, 5)]
        for n in old:
            (dumps / n).write_bytes(b"old-" + n.encode())
        # Case 1: FIFO in place of log.jsonl
        fifo_log_state = Path(self.tmp.name) / "fifo-log-state"
        fifo_log_state.mkdir(parents=True)
        os.mkfifo(fifo_log_state / "log.jsonl")
        cp = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "dump"],
            capture_output=True, text=True,
            env={**self.env, "AP_ARCHIVE_STATE": str(fifo_log_state), "INVOCATION_ID": "inv-fifo-log-1"},
            timeout=5,
        )
        out = json.loads(cp.stdout.strip())
        self.assertEqual((cp.returncode, out["ok"]), (0, True), out)
        self.assertEqual(out["removed"], [])
        self.assertEqual(out["kept_not_on_drive"], old[:2])
        p_log = json.loads(cp.stderr.strip().removeprefix("AP_PASS "))
        self.assertIn("archive_log=unreadable", p_log["members"][0]["detail"])

        # Case 2: FIFO in place of <id>.manifest.gz
        for n in os.listdir(dumps):
            if appg.DUMP_NAME.match(n):
                (dumps / n).unlink()
        for n in old:
            (dumps / n).write_bytes(b"old-" + n.encode())
        fifo_mf_state = Path(self.tmp.name) / "fifo-mf-state"
        self.write_archive_record(fifo_mf_state, "rec-fifo-mf", [dumps / old[0]], state="restorable")
        (fifo_mf_state / "rec-fifo-mf.manifest.gz").unlink()
        os.mkfifo(fifo_mf_state / "rec-fifo-mf.manifest.gz")
        cp2 = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "dump"],
            capture_output=True, text=True,
            env={**self.env, "AP_ARCHIVE_STATE": str(fifo_mf_state), "INVOCATION_ID": "inv-fifo-mf-1"},
            timeout=5,
        )
        out2 = json.loads(cp2.stdout.strip())
        self.assertEqual((cp2.returncode, out2["ok"]), (0, True), out2)
        self.assertEqual(out2["removed"], [])
        self.assertEqual(out2["kept_not_on_drive"], old[:2])

    # spec: specs/ap/archive.md#R61
    def test_dump_non_string_state_or_class_counts_as_not_proved(self):
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        old = [f"ap-pg-2020010{d}T034000Z.dump" for d in range(1, 5)]
        for n in old:
            (dumps / n).write_bytes(b"old-" + n.encode())
        state = Path(self.tmp.name) / "non-str-state"
        self.write_archive_record(state, "rec-list-state", [dumps / old[0]], state=["restorable"])
        self.write_archive_record(state, "rec-dict-class", [dumps / old[1]], cls={"c": "pg-dumps-old"}, state="restorable")
        self.write_archive_record(state, "rec-int-state", [dumps / old[0]], state=1)
        self.write_archive_record(state, "rec-none-class", [dumps / old[1]], cls=None, state="restorable")
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_STATE": str(state)}):
            self.assertEqual(appg._proved_pg_dumps(), set())
        code, out, _ = self.ap_pg("dump", AP_ARCHIVE_STATE=str(state))
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertEqual(out["removed"], [])
        self.assertEqual(out["kept_not_on_drive"], old[:2])

    # spec: specs/ap/archive.md#R61
    def test_dump_log_content_without_readable_lines_is_unreadable_in_all_outcomes(self):
        import io
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        old4 = [f"ap-pg-2020010{d}T034000Z.dump" for d in range(1, 5)]

        def reset_dumps(names):
            for n in os.listdir(dumps):
                if appg.DUMP_NAME.match(n):
                    (dumps / n).unlink()
            for n in names:
                (dumps / n).write_bytes(b"old-" + n.encode())

        # Empty log.jsonl (0 bytes) and absent log.jsonl are NOT unreadable.
        for label, content in (("absent", None), ("empty", b"")):
            reset_dumps(old4)
            st = Path(self.tmp.name) / f"log-{label}"
            if content is not None:
                st.mkdir(parents=True, exist_ok=True)
                (st / "log.jsonl").write_bytes(content)
            code, out, cp = self.ap_pg("dump", AP_ARCHIVE_STATE=str(st), INVOCATION_ID=f"inv-{label}")
            self.assertEqual((code, out["ok"]), (0, True), (label, out))
            detail = json.loads(cp.stderr.strip().removeprefix("AP_PASS "))["members"][0]["detail"]
            self.assertIn("kept_not_on_drive=2", detail, label)
            self.assertNotIn("archive_log=unreadable", detail, label)

        # Non-empty log.jsonl with zero readable record lines IS unreadable on exit 0.
        for label, content in (("garbage", b"not json\n"), ("spaces", b"   \n"), ("no_id", b'{"state":"restorable"}\n')):
            reset_dumps(old4)
            st = Path(self.tmp.name) / f"log-{label}"
            st.mkdir(parents=True, exist_ok=True)
            (st / "log.jsonl").write_bytes(content)
            code, out, cp = self.ap_pg("dump", AP_ARCHIVE_STATE=str(st), INVOCATION_ID=f"inv-{label}")
            self.assertEqual((code, out["ok"]), (0, True), (label, out))
            detail = json.loads(cp.stderr.strip().removeprefix("AP_PASS "))["members"][0]["detail"]
            self.assertIn("kept_not_on_drive=2", detail, label)
            self.assertIn("archive_log=unreadable", detail, label)

        # Unreadable log.jsonl on dumps_not_on_drive (> KEEP + 3 dumps).
        old7 = [f"ap-pg-2020010{d}T034000Z.dump" for d in range(1, 8)]
        reset_dumps(old7)
        st_bad = Path(self.tmp.name) / "log-bad-many"
        st_bad.mkdir(parents=True, exist_ok=True)
        (st_bad / "log.jsonl").write_bytes(b"corrupt\n")
        code, out, cp = self.ap_pg("dump", AP_ARCHIVE_STATE=str(st_bad), INVOCATION_ID="inv-many-unread")
        self.assertEqual((code, out["ok"], out["error"]), (1, False, "dumps_not_on_drive"), out)
        p_many = json.loads(cp.stderr.strip().removeprefix("AP_PASS "))["members"][0]["detail"]
        self.assertIn("archive_log=unreadable", p_many)
        self.assertIn("archive_log=unreadable", out.get("detail") or "")

        # Unreadable log.jsonl on low_disk vs empty log.jsonl on low_disk.
        low = type("Usage", (), {"free": appg.MIN_FREE_BYTES - 1})()
        for label, content, expect in (("bad", b"corrupt\n", True), ("empty", b"", False)):
            reset_dumps(old4)
            st_ld = Path(self.tmp.name) / f"log-ld-{label}"
            st_ld.mkdir(parents=True, exist_ok=True)
            (st_ld / "log.jsonl").write_bytes(content)
            out_buf, err_buf = io.StringIO(), io.StringIO()
            with mock.patch.dict(os.environ, {**self.env, "AP_ARCHIVE_STATE": str(st_ld),
                                              "INVOCATION_ID": f"inv-ld-{label}"}), \
                 mock.patch.object(appg.shutil, "disk_usage", return_value=low), \
                 contextlib.redirect_stdout(out_buf), contextlib.redirect_stderr(err_buf):
                rc = appg.main(["dump"])
            ld_out = json.loads(out_buf.getvalue().strip())
            self.assertEqual((rc, ld_out["ok"], ld_out["error"]), (1, False, "low_disk"), ld_out)
            ld_pass = json.loads(err_buf.getvalue().strip().removeprefix("AP_PASS "))["members"][0]["detail"]
            if expect:
                self.assertIn("archive_log=unreadable", ld_pass)
                self.assertIn("archive_log=unreadable", ld_out.get("detail") or "")
            else:
                self.assertNotIn("archive_log=unreadable", ld_pass)
                self.assertNotIn("archive_log=unreadable", ld_out.get("detail") or "")

    # spec: specs/ap/archive.md#R61
    def test_runbook_scripts_ap_pg_row_matches_dump_low_disk(self):
        text = (REPO_ROOT / "docs" / "runbooks" / "ap-pg.md").read_text()
        rows = [line for line in text.splitlines() if line.startswith("| `scripts/ap-pg` |")]
        self.assertEqual(len(rows), 1, rows)
        row = rows[0]
        self.assertNotIn("Both refuse with `low_disk`", row)
        self.assertIn("low_disk", row)
        self.assertIn("proved", row)

    def test_dump_hot_excludes_public_and_leaves_full_dumps_alone(self):
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        full = "ap-pg-20200101T034000Z.dump"
        old_hot = ["ap-pg-hot-20200101T030000Z.dump", "ap-pg-hot-20200101T034000Z.dump"]
        old_hot += [f"ap-pg-hot-20200102T{h:02d}0000Z.dump" for h in range(24)]
        (dumps / full).write_bytes(b"full")
        for n in old_hot:
            (dumps / n).write_bytes(b"old-hot")
        db_tables = {
            "corpus": [["public", "docs", 10], ["work", "heads", 3]],
            "postgres": [["public", "notes", 7]],
        }
        code, out, _ = self.ap_pg("dump-hot", FAKE_DB_TABLES_JSON=json.dumps(db_tables))
        self.assertEqual((code, out["ok"], out["verb"]), (0, True, "dump-hot"), out)
        name = Path(out["file"]).name
        self.assertRegex(name, r"^ap-pg-hot-\d{8}T\d{6}Z\.dump$")
        self.assertIn(full, os.listdir(dumps))
        # Day 1 03:00 is pruned (superseded by 03:40 in same hour/day, and 24 newer hourly buckets exist)
        self.assertIn("ap-pg-hot-20200101T030000Z.dump", out["removed"])
        with tarfile.open(dumps / name) as tar:
            self.assertEqual(tar.getnames(), ["corpus.dump", "corpus.counts.json", "postgres.dump", "postgres.counts.json"])
            c_counts = json.loads(tar.extractfile("corpus.counts.json").read())
            p_counts = json.loads(tar.extractfile("postgres.counts.json").read())
            self.assertEqual(c_counts["tables"], {'"work"."heads"': 3})
            self.assertNotIn('"public"."docs"', c_counts["tables"])
            self.assertEqual(p_counts["tables"], {})
        self.assertNotIn("counts_missing", out)
        dumped = [c["argv"] for c in self.calls("docker") if "pg_dump" in c["argv"]]
        self.assertEqual(
            dumped,
            [["exec", "--user", "postgres", "ap-pg", "pg_dump", "-Fc", "-N", "public", "-Z", "zstd:9",
              f"--snapshot=snap-{db}-1", "-U", "postgres", "-d", db]
             for db in ("corpus", "postgres")],
        )

    def test_dump_counts_table_name_needing_quotes(self):
        # spec: specs/ap/archive.md#R62
        self.ap_pg("prepare")
        tables = [["My Schema", "Odd Table", 9], ["work", "heads", 3], ["a.b", "c", 1], ["a", "b.c", 2]]
        code, out, _ = self.ap_pg("dump", FAKE_TABLES_JSON=json.dumps(tables), FAKE_DATABASES="corpus")
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertNotIn("counts_missing", out)
        with tarfile.open(out["file"]) as tar:
            c_counts = json.loads(tar.extractfile("corpus.counts.json").read())
        self.assertEqual(
            c_counts["tables"],
            {'"My Schema"."Odd Table"': 9, '"a"."b.c"': 2, '"a.b"."c"': 1, '"work"."heads"': 3},
        )
        sqls = [c["stdin"] for c in self.calls("docker-snap-sql")]
        self.assertTrue(any('"My Schema"."Odd Table"' in s for s in sqls), sqls)
        self.assertTrue(any('"a.b"."c"' in s and '"a"."b.c"' in s for s in sqls), sqls)

    def test_dump_fails_when_pg_dump_fails_and_closes_session(self):
        # spec: specs/ap/archive.md#R62
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        code, out, _ = self.ap_pg("dump", FAKE_DUMP_RC="1", FAKE_DATABASES="corpus")
        self.assertEqual((code, out["error"]), (1, "pg_dump_failed"))
        dumped = [c["argv"] for c in self.calls("docker") if "pg_dump" in c["argv"]]
        self.assertEqual(len(dumped), 2, dumped)
        self.assertEqual([n for n in os.listdir(dumps) if n != ".dump-daily.lock"], [])
        self.assertEqual(len(self.calls("docker-snap-open")), 1)
        self.assertEqual(len(self.calls("docker-snap-closed")), 1)

    def test_dump_keeps_backup_when_session_dies_after_export(self):
        # spec: specs/ap/archive.md#R62
        self.ap_pg("prepare")
        code, out, _ = self.ap_pg("dump", FAKE_SNAPSHOT_MODE="die_after_export", FAKE_DATABASES="corpus")
        self.assertEqual((code, out["ok"], out.get("counts_missing")), (0, True, ["corpus"]), out)
        dumped = [c["argv"] for c in self.calls("docker") if "pg_dump" in c["argv"]]
        self.assertEqual(dumped, [
            ["exec", "--user", "postgres", "ap-pg", "pg_dump", "-Fc", "--snapshot=snap-corpus-1", "-U", "postgres",
             "-d", "corpus"],
            ["exec", "--user", "postgres", "ap-pg", "pg_dump", "-Fc", "-U", "postgres", "-d", "corpus"],
        ])
        with tarfile.open(out["file"]) as tar:
            self.assertEqual(tar.getnames(), ["corpus.dump"])
            self.assertEqual(tar.extractfile("corpus.dump").read(), b"PGDMP fake archive of corpus")

    def test_dump_keeps_backup_when_session_lives_after_pg_dump_fails(self):
        # spec: specs/ap/archive.md#R62
        self.ap_pg("prepare")
        code, out, _ = self.ap_pg("dump", FAKE_SNAPSHOT_MODE="session_lives_after_export", FAKE_DATABASES="corpus")
        self.assertEqual((code, out["ok"], out.get("counts_missing")), (0, True, ["corpus"]), out)
        entries = [json.loads(l) for l in self.log.read_text().splitlines() if l]
        dumped = [e["argv"] for e in entries if e["prog"] == "docker" and "pg_dump" in e["argv"]]
        self.assertEqual(dumped, [
            ["exec", "--user", "postgres", "ap-pg", "pg_dump", "-Fc", "--snapshot=snap-corpus-1", "-U", "postgres",
             "-d", "corpus"],
            ["exec", "--user", "postgres", "ap-pg", "pg_dump", "-Fc", "-U", "postgres", "-d", "corpus"],
        ])
        dump_idx = [i for i, e in enumerate(entries) if e["prog"] == "docker" and "pg_dump" in e["argv"]]
        closed_idx = [i for i, e in enumerate(entries) if e["prog"] == "docker-snap-closed"]
        self.assertEqual(len(closed_idx), 1, entries)
        self.assertLess(dump_idx[1], closed_idx[0], "session was still alive during retry")
        with tarfile.open(out["file"]) as tar:
            self.assertEqual(tar.getnames(), ["corpus.dump"])
            self.assertEqual(tar.extractfile("corpus.dump").read(), b"PGDMP fake archive of corpus")

    def test_snapshot_timeout_huge_values_capped(self):
        # spec: specs/ap/archive.md#R62
        for raw in ("1e10", "1e300"):
            with self.subTest(raw=raw), mock.patch.dict(os.environ, {"AP_PG_SNAPSHOT_TIMEOUT": raw}):
                self.assertEqual(appg.snapshot_timeout(), 3600.0, raw)

    def test_dump_with_huge_snapshot_timeout_succeeds_with_counts(self):
        # spec: specs/ap/archive.md#R62
        self.ap_pg("prepare")
        code, out, cp = self.ap_pg("dump", AP_PG_SNAPSHOT_TIMEOUT="1e300", FAKE_DATABASES="corpus")
        self.assertEqual((code, out["ok"]), (0, True), (out, cp.stderr))
        self.assertNotIn("counts_missing", out)
        with tarfile.open(out["file"]) as tar:
            self.assertEqual(tar.getnames(), ["corpus.dump", "corpus.counts.json"])
            c_counts = json.loads(tar.extractfile("corpus.counts.json").read())
        self.assertEqual(
            c_counts["tables"],
            {'"public"."docs"': 10, '"work"."action_log"': 4, '"work"."heads"': 3, '"work"."history"': 5},
        )

    def test_snapshot_timeout_non_finite_uses_default(self):
        default = float(appg.SNAPSHOT_TIMEOUT)
        for bad in ("inf", "-inf", "Inf", "INFINITY", "nan", "NaN", "-nan", "abc"):
            with mock.patch.dict(os.environ, {"AP_PG_SNAPSHOT_TIMEOUT": bad}):
                self.assertEqual(appg.snapshot_timeout(), default, bad)
        for raw, expected in (("0", 0.0), ("-5", 0.0), ("12.5", 12.5)):
            with mock.patch.dict(os.environ, {"AP_PG_SNAPSHOT_TIMEOUT": raw}):
                self.assertEqual(appg.snapshot_timeout(), expected, raw)

    def test_dump_keeps_backup_when_snapshot_write_stalls(self):
        # spec: specs/ap/archive.md#R62
        import time
        self.ap_pg("prepare")
        tables = [["work", f"t_{i:04d}", 1] for i in range(2500)]
        t0 = time.monotonic()
        cp = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "dump"],
            capture_output=True, text=True, timeout=6,
            env={**self.env, "FAKE_SNAPSHOT_MODE": "stall_stdin_on_count",
                 "AP_PG_SNAPSHOT_TIMEOUT": "1", "FAKE_DATABASES": "corpus",
                 "FAKE_TABLES_JSON": json.dumps(tables)},
        )
        elapsed = time.monotonic() - t0
        self.assertEqual(cp.returncode, 0, (cp.stdout, cp.stderr))
        out = json.loads(cp.stdout)
        self.assertEqual((out["ok"], out.get("counts_missing")), (True, ["corpus"]), out)
        self.assertLess(elapsed, 5.5, elapsed)
        with tarfile.open(out["file"]) as tar:
            self.assertEqual(tar.getnames(), ["corpus.dump"])
            self.assertEqual(tar.extractfile("corpus.dump").read(), b"PGDMP fake archive of corpus")

    def test_dump_runs_without_snapshot_when_export_never_answers(self):
        # spec: specs/ap/archive.md#R62
        import time
        self.ap_pg("prepare")
        for mode in ("no_snapshot", "eof", "hang_export"):
            with self.subTest(mode=mode):
                if self.log.exists():
                    self.log.unlink()
                t0 = time.monotonic()
                code, out, _ = self.ap_pg(
                    "dump", FAKE_SNAPSHOT_MODE=mode, AP_PG_SNAPSHOT_TIMEOUT="1", FAKE_DATABASES="corpus"
                )
                elapsed = time.monotonic() - t0
                self.assertEqual((code, out["ok"], out.get("counts_missing")), (0, True, ["corpus"]), out)
                dumped = [c["argv"] for c in self.calls("docker") if "pg_dump" in c["argv"]]
                self.assertEqual(dumped, [["exec", "--user", "postgres", "ap-pg", "pg_dump", "-Fc",
                                           "-U", "postgres", "-d", "corpus"]])
                with tarfile.open(out["file"]) as tar:
                    self.assertEqual(tar.getnames(), ["corpus.dump"])
                if mode == "hang_export":
                    self.assertLess(elapsed, 6.0, elapsed)

    def test_dump_keeps_backup_when_count_fails_or_times_out(self):
        # spec: specs/ap/archive.md#R62
        import time
        self.ap_pg("prepare")
        for mode in ("lock_timeout", "cut_counts", "bad_counts_form", "hang_counts"):
            with self.subTest(mode=mode):
                if self.log.exists():
                    self.log.unlink()
                t0 = time.monotonic()
                code, out, _ = self.ap_pg(
                    "dump", FAKE_SNAPSHOT_MODE=mode, AP_PG_SNAPSHOT_TIMEOUT="1", FAKE_DATABASES="corpus"
                )
                elapsed = time.monotonic() - t0
                self.assertEqual((code, out["ok"], out.get("counts_missing")), (0, True, ["corpus"]), out)
                with tarfile.open(out["file"]) as tar:
                    self.assertEqual(tar.getnames(), ["corpus.dump"])
                    self.assertEqual(tar.extractfile("corpus.dump").read(), b"PGDMP fake archive of corpus")
                if mode == "hang_counts":
                    self.assertLess(elapsed, 6.0, elapsed)

    def test_dump_kills_psql_after_commit_hang_and_keeps_counts(self):
        # spec: specs/ap/archive.md#R62
        import time
        self.ap_pg("prepare")
        t0 = time.monotonic()
        code, out, _ = self.ap_pg(
            "dump", FAKE_SNAPSHOT_MODE="hang_after_commit", AP_PG_SNAPSHOT_TIMEOUT="30", FAKE_DATABASES="corpus"
        )
        elapsed = time.monotonic() - t0
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertNotIn("counts_missing", out)
        with tarfile.open(out["file"]) as tar:
            self.assertEqual(tar.getnames(), ["corpus.dump", "corpus.counts.json"])
            c_counts = json.loads(tar.extractfile("corpus.counts.json").read())
        self.assertEqual(
            c_counts["tables"],
            {'"public"."docs"': 10, '"work"."action_log"': 4, '"work"."heads"': 3, '"work"."history"': 5},
        )
        self.assertEqual(len(self.calls("docker-snap-end")), 1)
        self.assertEqual(len(self.calls("docker-snap-closed")), 0)
        self.assertGreaterEqual(elapsed, 8.0, elapsed)
        self.assertLess(elapsed, 25.0, elapsed)

    def test_dump_two_databases_first_count_fails_second_kept(self):
        # spec: specs/ap/archive.md#R62
        self.ap_pg("prepare")
        db_tables = {
            "corpus": [["work", "heads", 3]],
            "postgres": [["public", "notes", 7]],
        }
        code, out, _ = self.ap_pg(
            "dump",
            FAKE_SNAPSHOT_MODE="first_db_count_fails",
            FAKE_FAIL_DB="corpus",
            FAKE_DB_TABLES_JSON=json.dumps(db_tables),
        )
        self.assertEqual((code, out["ok"], out.get("counts_missing")), (0, True, ["corpus"]), out)
        with tarfile.open(out["file"]) as tar:
            self.assertEqual(tar.getnames(), ["corpus.dump", "postgres.dump", "postgres.counts.json"])
            p_counts = json.loads(tar.extractfile("postgres.counts.json").read())
        self.assertEqual(p_counts["tables"], {'"public"."notes"': 7})

    def test_dump_hot_skips_scratch_and_refuses_empty_or_low_disk(self):
        import importlib.machinery, importlib.util
        from unittest import mock
        spec = importlib.util.spec_from_loader(
            "ap_pg_mod_hot",
            importlib.machinery.SourceFileLoader("ap_pg_mod_hot", str(Path(__file__).resolve().parents[1] / "scripts" / "ap-pg")),
        )
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        # low_disk refusal
        Low = type("Usage", (), {"free": mod.MIN_FREE_BYTES - 1})
        with mock.patch.object(mod.shutil, "disk_usage", return_value=Low()):
            with self.assertRaises(mod.Fail) as ctx:
                mod.check_disk_free(str(dumps))
            self.assertEqual(ctx.exception.code, "low_disk")
        # scratch DBs excluded; empty non-scratch DB list refused
        with mock.patch.object(mod, "pg_dir", return_value=str(self.pg)), \
             mock.patch.object(mod, "check_disk_free"), \
             mock.patch.object(mod, "psql", return_value="rehearse_one\n"):
            with self.assertRaises(mod.Fail) as ctx:
                mod.dump_hot([])
            self.assertEqual(ctx.exception.code, "database_names")

    def test_a_failed_dump_leaves_no_file(self):
        self.ap_pg("prepare")
        code, out, _ = self.ap_pg("dump", FAKE_DUMP_RC="1")
        self.assertEqual((code, out["error"]), (1, "pg_dump_failed"))
        self.assertEqual([n for n in os.listdir(self.pg / "dumps") if n != ".dump-daily.lock"], [])

    def test_dump_and_dump_hot_emit_ap_pass_on_stderr_only_with_invocation_id(self):
        self.ap_pg("prepare")
        # Empty / unset INVOCATION_ID emits nothing on stderr.
        code, out, cp = self.ap_pg("dump", INVOCATION_ID="")
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertEqual(len(cp.stdout.splitlines()), 1)
        self.assertEqual(cp.stderr, "")

        # Success paths emit exact AP_PASS schema on stderr while stdout remains one JSON line.
        for verb, svc in (("dump", "ap-pg-dump.service"), ("dump-hot", "ap-pg-dump-hot.service")):
            inv = f"inv-{verb}-ok-0001"
            code, out, cp = self.ap_pg(verb, INVOCATION_ID=inv)
            self.assertEqual((code, out["ok"], out["verb"]), (0, True, verb), out)
            self.assertEqual(len(cp.stdout.splitlines()), 1)
            lines = cp.stderr.splitlines()
            self.assertEqual(len(lines), 1, cp.stderr)
            self.assertTrue(lines[0].startswith("AP_PASS "), lines[0])
            payload = json.loads(lines[0][len("AP_PASS "):])
            self.assertEqual(payload, {
                "schema": 1,
                "service": svc,
                "invocation": inv,
                "members": [{
                    "member": "pg_dump",
                    "member_result": "ok",
                    "reason_code": "ok",
                    "detail": "",
                }],
            })

        # Fail error paths emit failed AP_PASS with error code as reason_code.
        for verb, svc in (("dump", "ap-pg-dump.service"), ("dump-hot", "ap-pg-dump-hot.service")):
            inv = f"inv-{verb}-fail-0001"
            code, out, cp = self.ap_pg(verb, INVOCATION_ID=inv, FAKE_DUMP_RC="1")
            self.assertEqual((code, out["error"]), (1, "pg_dump_failed"), out)
            self.assertEqual(len(cp.stdout.splitlines()), 1)
            lines = cp.stderr.splitlines()
            self.assertEqual(len(lines), 1, cp.stderr)
            payload = json.loads(lines[0][len("AP_PASS "):])
            self.assertEqual(payload, {
                "schema": 1,
                "service": svc,
                "invocation": inv,
                "members": [{
                    "member": "pg_dump",
                    "member_result": "failed",
                    "reason_code": "pg_dump_failed",
                    "detail": "",
                }],
            })

        # Non-dump verbs emit no AP_PASS even when INVOCATION_ID is set.
        code, out, cp = self.ap_pg("probe", INVOCATION_ID="inv-probe-0001")
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertEqual(cp.stderr, "")

    def test_dump_emits_ap_pass_on_os_error(self):
        import io
        from contextlib import redirect_stderr, redirect_stdout
        from unittest import mock

        out_buf, err_buf = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, {"INVOCATION_ID": "inv-oserr-0001"}), \
             mock.patch.dict(appg.VERBS, {"dump": mock.Mock(side_effect=OSError(13, "Permission denied", "/tmp/x"))}), \
             redirect_stdout(out_buf), redirect_stderr(err_buf):
            rc = appg.main(["dump"])
        self.assertEqual(rc, 1)
        out_lines = out_buf.getvalue().splitlines()
        self.assertEqual(len(out_lines), 1)
        self.assertEqual(json.loads(out_lines[0])["error"], "os_error")
        err_lines = err_buf.getvalue().splitlines()
        self.assertEqual(len(err_lines), 1)
        payload = json.loads(err_lines[0][len("AP_PASS "):])
        self.assertEqual(payload, {
            "schema": 1,
            "service": "ap-pg-dump.service",
            "invocation": "inv-oserr-0001",
            "members": [{
                "member": "pg_dump",
                "member_result": "failed",
                "reason_code": "os_error",
                "detail": "",
            }],
        })

    def test_dump_hot_lock_serializes_concurrent_runs_and_cleans_stale_temps(self):
        import fcntl
        from unittest import mock
        self.ap_pg("prepare")
        dumps = self.pg / "dumps"
        # Seed orphaned temp files from a simulated SIGTERM/OOM-killed prior run.
        stale_partial = dumps / "ap-pg-hot-20261219T000000Z.dump.partial.99999"
        stale_part = dumps / ".ap-pg-hot-20261219T000000Z.99999.corpus.part"
        stale_partial.write_bytes(b"stale")
        stale_part.write_bytes(b"stale")
        full_dump = dumps / "ap-pg-20261219T000000Z.dump"
        full_dump.write_bytes(b"keep-full")

        seen_parts = []
        real_open = open

        def tracking_open(path, *args, **kwargs):
            s = str(path)
            if s.endswith(".part"):
                seen_parts.append(Path(s).name)
            return real_open(path, *args, **kwargs)

        fake_cp = type("CP", (), {"returncode": 0, "stderr": b""})()
        # Hold .dump-hot.lock externally and verify dump_hot waits until released.
        lock_path = dumps / appg.DUMP_HOT_LOCK
        lock_fd = os.open(str(lock_path), os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        locked = True

        def cleanup_lock():
            if locked:
                try:
                    fcntl.flock(lock_fd, fcntl.LOCK_UN)
                finally:
                    os.close(lock_fd)

        self.addCleanup(cleanup_lock)
        fcntl.flock(lock_fd, fcntl.LOCK_EX)
        started = threading.Event()
        finished = threading.Event()
        result = {}

        @contextlib.contextmanager
        def fake_snap(_db, _excluded):
            yield "snap-1", lambda: {'"work"."heads"': 1}

        def worker():
            started.set()
            with mock.patch.object(appg, "pg_dir", return_value=str(self.pg)), \
                 mock.patch.object(appg, "check_disk_free"), \
                 mock.patch.object(appg, "psql", return_value="corpus\n"), \
                 mock.patch.object(appg, "_snapshot_session", side_effect=fake_snap), \
                 mock.patch.object(appg, "run", return_value=fake_cp), \
                 mock.patch.object(appg, "emit", side_effect=lambda obj: result.update(obj)), \
                 mock.patch("builtins.open", side_effect=tracking_open):
                result["rc"] = appg.dump_hot([])
            finished.set()

        t = threading.Thread(target=worker, daemon=True)
        t.start()
        self.assertTrue(started.wait(2.0))
        self.assertFalse(finished.wait(0.25), "dump_hot did not wait for exclusive .dump-hot.lock")
        self.assertEqual(seen_parts, [], "dump_hot started writing .part before acquiring lock")
        self.assertTrue(stale_partial.exists(), "dump_hot cleaned stale temps before acquiring lock")
        fcntl.flock(lock_fd, fcntl.LOCK_UN)
        os.close(lock_fd)
        locked = False
        self.assertTrue(finished.wait(5.0))
        t.join(5.0)
        self.assertEqual((result.get("rc"), result.get("ok")), (0, True))
        self.assertEqual(len(seen_parts), 1)
        self.assertIn(f".{os.getpid()}.corpus.part", seen_parts[0])
        self.assertFalse(stale_partial.exists())
        self.assertFalse(stale_part.exists())
        self.assertTrue(full_dump.exists())
        self.assertEqual(list(dumps.glob("*.part")), [])
        self.assertEqual(list(dumps.glob("*.partial*")), [])

        # Distinct PIDs yield distinct .part temp filenames.
        seen_pids = []
        with mock.patch.object(appg, "_snapshot_session", side_effect=fake_snap), \
             mock.patch.object(appg, "run", return_value=fake_cp), \
             mock.patch("builtins.open", side_effect=tracking_open):
            for fake_pid in (11111, 22222):
                with mock.patch.object(appg.os, "getpid", return_value=fake_pid):
                    appg._write_dump_archive(str(dumps), ["corpus"], "ap-pg-hot", ("-N", "public"))
                seen_pids.append(seen_parts[-1])
        self.assertNotEqual(seen_pids[0], seen_pids[1])
        self.assertIn(".11111.corpus.part", seen_pids[0])
        self.assertIn(".22222.corpus.part", seen_pids[1])

    def test_ensure_feed_user_in_container_executes_script_all_cases(self):
        from unittest import mock
        captured = []

        def capture_run(argv, **_kwargs):
            captured.append(argv)
            return type("CP", (), {"returncode": 0, "stderr": b""})()

        with mock.patch.object(appg, "run", side_effect=capture_run):
            appg.ensure_feed_user_in_container()
        self.assertEqual(len(captured), 1)
        script = captured[0][-1]
        self.assertTrue(script.startswith("set -eu; "))

        # Execute the real shell script against stub getent/groupadd/useradd for 4 cases.
        stub_dir = Path(self.tmp.name) / "feed-stubs"
        stub_dir.mkdir()
        stub_log = stub_dir / "calls.log"
        (stub_dir / "getent").write_text(
            "#!/bin/sh\n"
            'if [ "$1" = "group" ] && [ -n "${STUB_GROUP:-}" ]; then echo "$STUB_GROUP:x:$2:"; fi\n'
            'if [ "$1" = "passwd" ] && [ -n "${STUB_USER:-}" ]; then echo "$STUB_USER:x:$2:$2::/nonexistent:/usr/sbin/nologin"; fi\n'
            "exit 0\n"
        )
        (stub_dir / "groupadd").write_text(
            f'#!/bin/sh\necho "groupadd $*" >> "{stub_log}"\nexit "${{STUB_GROUPADD_RC:-0}}"\n'
        )
        (stub_dir / "useradd").write_text(
            f'#!/bin/sh\necho "useradd $*" >> "{stub_log}"\nexit 0\n'
        )
        for name in ("getent", "groupadd", "useradd"):
            (stub_dir / name).chmod(0o755)
        base_env = {"PATH": f"{stub_dir}:/usr/bin:/bin"}

        # 1. Both absent -> both created, rc 0.
        cp = subprocess.run(["sh", "-c", script], env=base_env, capture_output=True, text=True)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        calls = stub_log.read_text().splitlines()
        self.assertEqual(len(calls), 2, calls)
        self.assertIn("groupadd -g 972 -r kcpalantir-feed", calls[0])
        self.assertIn("useradd -u 972 -g 972", calls[1])

        # 2. Both already correct -> no creates, rc 0.
        stub_log.write_text("")
        cp = subprocess.run(
            ["sh", "-c", script],
            env={**base_env, "STUB_GROUP": "kcpalantir-feed", "STUB_USER": "kcpalantir-feed"},
            capture_output=True, text=True,
        )
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertEqual(stub_log.read_text(), "")

        # 3. uid 972 owned by wrong user -> rc 1.
        cp = subprocess.run(
            ["sh", "-c", script],
            env={**base_env, "STUB_GROUP": "kcpalantir-feed", "STUB_USER": "wronguser"},
            capture_output=True, text=True,
        )
        self.assertNotEqual(cp.returncode, 0)
        self.assertIn("wronguser", cp.stderr)

        # 4. gid 972 owned by wrong group -> rc 1.
        cp = subprocess.run(
            ["sh", "-c", script],
            env={**base_env, "STUB_GROUP": "wronggroup", "STUB_USER": "kcpalantir-feed"},
            capture_output=True, text=True,
        )
        self.assertNotEqual(cp.returncode, 0)
        self.assertIn("wronggroup", cp.stderr)

        # 5. groupadd fails while user already exists -> set -e still fails rc != 0.
        cp = subprocess.run(
            ["sh", "-c", script],
            env={**base_env, "STUB_GROUPADD_RC": "9", "STUB_USER": "kcpalantir-feed"},
            capture_output=True, text=True,
        )
        self.assertNotEqual(cp.returncode, 0)


class PrivateDatabase(Bed):
    """The database of personal data (engine/specs/ont/store-pg.md R49): its doors, its dump and its restore."""
    DOORS = [("academy_engine", "academy"), ("ont_engine", "corpus"), ("ont_engine", "postgres")]

    def server(self, doors=None):
        server = DoorServer(self.run_dir / "socket" / ".s.PGSQL.5432", self.DOORS if doors is None else doors)
        self.addCleanup(server.close)

    def created(self):
        self.ap_pg("prepare")
        self.server()
        code, out, _ = self.ap_pg("private-create")
        self.assertEqual((code, out["ok"]), (0, True), out)
        return out

    def statements(self):
        return [c["stdin"] for c in self.calls("docker") if "psql" in c["argv"] and not c["stdin"].startswith("SELECT")]

    def test_private_create_makes_role_doors_database_and_grants_and_a_second_run_changes_nothing(self):
        out = self.created()
        self.assertEqual(out["changed"], ["role", "pg_hba.conf", "database", "revoke", "grant"])
        self.assertEqual((out["role_enters"], out["engine_enters"], out["wrong"]),
                         (["academy"], ["corpus", "postgres"], []))
        first = self.statements()
        self.assertIn("NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS", first[0])
        files = {n: (self.pg / "data" / n).stat().st_mtime_ns for n in ("pg_hba.conf", "pg_ident.conf")}
        code, again, _ = self.ap_pg("private-create")
        self.assertEqual((code, again["changed"]), (0, []))
        self.assertEqual(self.statements(), first)
        self.assertEqual({n: (self.pg / "data" / n).stat().st_mtime_ns for n in files}, files)

    def test_the_doors_stand_before_the_database_exists(self):
        self.created()
        stdins = [c["stdin"] for c in self.calls("docker")]
        self.assertLess(stdins.index("SELECT pg_reload_conf();\n"), stdins.index("CREATE DATABASE academy;\n"))

    def test_the_database_waits_until_a_new_connection_meets_the_new_rules(self):
        self.ap_pg("prepare")
        self.server()
        code, out, _ = self.ap_pg("private-create", FAKE_RELOAD_LAG="3")
        self.assertEqual((code, out["ok"]), (0, True), out)
        stdins = [c["stdin"] for c in self.calls("docker")]
        between = stdins[stdins.index("SELECT pg_reload_conf();\n") + 1:stdins.index("CREATE DATABASE academy;\n")]
        self.assertEqual([s for s in between if "pg_conf_load_time" in s], between)
        self.assertEqual(len(between), 4, "three old answers and the first new one")

    def test_a_run_after_a_kill_between_the_files_and_the_reload_reloads_before_the_database(self):
        self.ap_pg("prepare")
        self.server()
        with mock.patch.dict(os.environ, self.env), mock.patch.object(appg, "reload_and_wait", side_effect=KeyboardInterrupt), \
                self.assertRaises(KeyboardInterrupt):
            appg.private_create([])
        self.assertTrue((self.pg / "data" / "pg_hba.conf").exists())
        self.assertNotIn("SELECT pg_reload_conf();\n", [c["stdin"] for c in self.calls("docker")])
        code, out, _ = self.ap_pg("private-create")
        self.assertEqual((code, out["changed"]), (0, ["database", "revoke", "grant"]), out)
        stdins = [c["stdin"] for c in self.calls("docker")]
        self.assertIn("SELECT pg_reload_conf();\n", stdins)
        self.assertLess(stdins.index("SELECT pg_reload_conf();\n"), stdins.index("CREATE DATABASE academy;\n"))

    def test_a_server_that_never_reads_the_new_rules_gets_no_private_database(self):
        self.ap_pg("prepare")
        with mock.patch.dict(os.environ, {**self.env, "FAKE_RELOAD_LAG": "1000"}), \
                mock.patch.object(appg, "RELOAD_WAIT", 0), self.assertRaises(appg.Fail) as ctx:
            appg.private_create([])
        self.assertEqual(ctx.exception.code, "reload_timeout")
        self.assertNotIn("CREATE DATABASE academy;\n", [c["stdin"] for c in self.calls("docker")])

    def test_private_check_fails_when_a_role_passes_a_door_of_the_other(self):
        for extra, finding in ((("ont_engine", "academy"), "engine_enters"), (("academy_engine", "corpus"), "role_enters")):
            with self.subTest(finding):
                self.tearDown()
                self.setUp()
                self.ap_pg("prepare")
                self.server([*self.DOORS, extra])
                code, out, _ = self.ap_pg("private-create")
                self.assertEqual((code, out["error"], out["detail"]), (1, "private_check", finding))
                code, out, _ = self.ap_pg("private-check")
                self.assertEqual((code, out["ok"], out["wrong"]), (1, False, [finding]))

    def test_the_shared_dumps_hold_neither_the_private_database_nor_a_scratch_copy(self):
        self.created()
        for verb in ("dump", "dump-hot"):
            code, out, _ = self.ap_pg(verb, FAKE_DATABASES="corpus\npostgres\nrehearse_copy")
            self.assertEqual((code, out["databases"]), (0, ["corpus", "postgres"]), verb)
            with tarfile.open(out["file"]) as tar:
                self.assertEqual(tar.getnames(), ["corpus.dump", "corpus.counts.json", "postgres.dump", "postgres.counts.json"])

    def test_the_private_dump_holds_that_database_alone_in_a_directory_of_its_own(self):
        self.created()
        code, out, _ = self.ap_pg("dump-private")
        self.assertEqual((code, out["ok"], out["databases"]), (0, True, ["academy"]), out)
        path = Path(out["file"])
        self.assertEqual(path.parent, self.pg / "dumps-academy")
        self.assertRegex(path.name, r"^ap-pg-academy-\d{8}T\d{6}Z\.dump$")
        self.assertEqual((stat.S_IMODE(path.stat().st_mode), stat.S_IMODE(path.parent.stat().st_mode)), (0o600, 0o700))
        with tarfile.open(path) as tar:
            self.assertEqual(tar.getnames(), ["academy.dump", "academy.counts.json"])
        self.assertEqual([n for n in os.listdir(self.pg / "dumps") if n.endswith(".dump")], [])

    def test_dump_hot_alone_passes_zstd9(self):
        self.created()
        for verb, want_zstd in (("dump", False), ("dump-hot", True), ("dump-private", False)):
            with self.subTest(verb=verb):
                before = len(self.calls("docker"))
                code, out, _ = self.ap_pg(verb)
                self.assertEqual((code, out["ok"]), (0, True), out)
                dumped = [c["argv"] for c in self.calls("docker")[before:] if "pg_dump" in c["argv"]]
                self.assertTrue(dumped, verb)
                for argv in dumped:
                    if want_zstd:
                        idx = argv.index("-Z")
                        self.assertEqual(argv[idx + 1], "zstd:9", argv)
                    else:
                        self.assertNotIn("-Z", argv, argv)
                        self.assertNotIn("zstd:9", argv, argv)

    def test_restore_handles_tar_with_counts_member(self):
        # spec: specs/ap/archive.md#R62
        self.created()
        _, own, _ = self.ap_pg("dump-private")
        with tarfile.open(own["file"]) as tar:
            self.assertEqual(tar.getnames(), ["academy.dump", "academy.counts.json"])
        code, out, _ = self.ap_pg("restore", "--file", own["file"], "--database", "academy", "--into", "rehearse_cnt")
        self.assertEqual((code, out["ok"]), (0, True), out)

    def test_a_private_dump_that_cannot_be_read_back_leaves_no_file(self):
        self.created()
        code, out, _ = self.ap_pg("dump-private", FAKE_RESTORE_RC="1")
        self.assertEqual((code, out["error"]), (1, "dump_unreadable"))
        self.assertEqual([n for n in os.listdir(self.pg / "dumps-academy") if not n.endswith(".lock")], [])

    def test_the_private_dump_without_the_database_is_refused(self):
        self.ap_pg("prepare")
        code, out, _ = self.ap_pg("dump-private")
        self.assertEqual((code, out["error"]), (1, "database_missing"))

    def test_every_dump_is_refused_below_the_free_disk_limit(self):
        self.created()
        low = type("Usage", (), {"free": appg.MIN_FREE_BYTES - 1})()
        self.assertEqual(appg.MIN_FREE_BYTES, 10 * 1024**3)
        for verb in (appg.dump, appg.dump_hot, appg.dump_private):
            with mock.patch.dict(os.environ, self.env), mock.patch.object(appg.shutil, "disk_usage", return_value=low):
                with self.assertRaises(appg.Fail) as ctx:
                    verb([])
            self.assertEqual(ctx.exception.code, "low_disk")
        self.assertFalse(any("pg_dump" in c["argv"] for c in self.calls("docker")))

    def test_restore_refuses_the_other_database_a_full_target_and_an_archive_it_does_not_hold(self):
        self.created()
        _, own, _ = self.ap_pg("dump-private")
        _, shared, _ = self.ap_pg("dump")
        before = len(self.calls("docker"))
        for path, source, into, error in (
                (own["file"], "academy", "corpus", "target_refused"),
                (shared["file"], "corpus", "academy", "target_refused"),
                (own["file"], "academy", "elsewhere", "target_refused"),
                (own["file"], "corpus", "rehearse_a", "member_missing"),
                (shared["file"], "academy", "rehearse_a", "member_missing")):
            code, out, _ = self.ap_pg("restore", "--file", path, "--database", source, "--into", into)
            self.assertEqual((code, out["error"]), (1, error), (source, into))
        self.assertEqual(len(self.calls("docker")), before, "refused before any statement")
        code, out, _ = self.ap_pg("restore", "--file", own["file"], "--database", "academy", "--into", "academy",
                                  FAKE_OWN="1\t1")
        self.assertEqual((code, out["error"]), (1, "target_not_empty"))
        self.assertFalse(any("--single-transaction" in c["argv"] for c in self.calls("docker")))

    def test_a_scratch_copy_of_the_private_database_is_closed_to_the_role_of_the_work(self):
        self.created()
        _, own, _ = self.ap_pg("dump-private")
        _, shared, _ = self.ap_pg("dump")
        code, out, _ = self.ap_pg("restore", "--file", own["file"], "--database", "academy", "--into", "rehearse_a")
        self.assertEqual((code, out["ok"]), (0, True), out)
        self.assertIn('CREATE DATABASE "rehearse_a" ALLOW_CONNECTIONS false;\n', self.statements())
        self.assertIn('REVOKE ALL ON DATABASE "rehearse_a" FROM PUBLIC;\nALTER DATABASE "rehearse_a" ALLOW_CONNECTIONS '
                      'true;\n', self.statements())
        self.ap_pg("restore", "--file", shared["file"], "--database", "corpus", "--into", "rehearse_b")
        self.assertIn('CREATE DATABASE "rehearse_b" OWNER ont_engine;\n', self.statements())

    def test_a_failed_restore_drops_the_scratch_copy_it_made(self):
        self.created()
        _, own, _ = self.ap_pg("dump-private")
        code, out, _ = self.ap_pg("restore", "--file", own["file"], "--database", "academy", "--into", "rehearse_a",
                                  FAKE_RESTORE_RC="1")
        self.assertEqual((code, out["error"]), (1, "pg_restore_failed"))
        self.assertEqual(self.statements()[-1], 'DROP DATABASE IF EXISTS "rehearse_a" WITH (FORCE);\n')

    def test_the_name_comes_from_the_file_the_engine_compiles_in(self):
        """A copy of the script beside a changed file follows it; without a valid file no verb runs, for a dump that
        does not know which database is private would write it into the dump of the others."""
        root = Path(self.tmp.name) / "copy"
        (root / "scripts").mkdir(parents=True)
        shutil.copy(SCRIPT, root / "scripts" / "ap-pg")
        named = root / "engine" / "crates" / "ont-pg" / "private-database.json"
        named.parent.mkdir(parents=True)

        def run(*args):
            cp = subprocess.run([sys.executable, "-I", "-B", str(root / "scripts" / "ap-pg"), *args], timeout=60,
                                capture_output=True, text=True, env=self.env)
            return cp.returncode, json.loads(cp.stdout)

        named.write_text('{"database": "vault", "role": "vault_engine", "domain_prefix": "vault"}')
        run("prepare")
        self.assertEqual(run("dump-private")[1]["detail"], "vault is absent: run private-create")
        for bad in (None, "{}", '{"database": "corpus", "role": "x", "domain_prefix": "x"}',
                    '{"database": "vault", "role": "ont_engine", "domain_prefix": "x"}'):
            named.unlink() if bad is None else named.write_text(bad)
            self.assertEqual(run("dump-hot"), (1, {"ok": False, "error": "private_database_invalid"}), bad)

    def test_the_file_of_the_name_is_the_one_the_engine_reads(self):
        wire = (REPO_ROOT / "engine" / "crates" / "ont-pg" / "src" / "wire.rs").read_text()
        self.assertIn('include_str!("../private-database.json")', wire)
        self.assertEqual(Path(appg.PRIVATE_FILE).resolve(),
                         REPO_ROOT / "engine" / "crates" / "ont-pg" / "private-database.json")


class Undo(Bed):
    def test_undo_keeps_the_data_directory(self):
        self.ap_pg("prepare")
        (self.pg / "data" / "PG_VERSION").write_text("17\n")
        code, out, _ = self.ap_pg("undo")
        self.assertEqual((code, out["ok"], out["data"], out["container"]), (0, True, "kept", "removed"))
        self.assertTrue((self.pg / "data" / "PG_VERSION").exists())
        self.assertTrue((self.pg / "secrets.json").exists())
        acts = [c["argv"] for c in self.calls("systemctl") if c["argv"][0] in ("disable", "stop")]
        self.assertEqual(acts, [["disable", "--now", "ap-pg-dump-hot.timer"], ["stop", "ap-pg-dump-hot.service"],
                                ["disable", "--now", "ap-pg-dump.timer"], ["stop", "ap-pg-dump.service"],
                                ["disable", "--now", "ap-pg.service"]])
        self.assertIn(["rm", "--force", "ap-pg"], [c["argv"] for c in self.calls("docker")])
        self.assertEqual(out["units"]["ap-pg.service"], {"active": "inactive", "enabled": "disabled"})

    def test_undo_removes_the_data_only_with_confirm(self):
        self.ap_pg("prepare")
        code, out, _ = self.ap_pg("undo", "--remove-data")
        self.assertEqual((code, out["error"]), (2, "usage"))
        self.assertEqual(self.calls("systemctl"), [])
        self.assertTrue(self.pg.is_dir())
        code, out, _ = self.ap_pg("undo", "--remove-data", "--confirm", FAKE_RM_RC="1")
        self.assertEqual((code, out["data"], out["container"]), (0, "removed", "absent"))
        self.assertFalse(self.pg.exists())

    def test_undo_of_a_scratch_container_touches_none_of_the_hosts_units(self):
        code, out, _ = self.ap_pg("undo", AP_PG_CONTAINER="ap-pg-scratch")
        self.assertEqual(code, 0)
        named = {c["argv"][-1] for c in self.calls("systemctl")}
        self.assertEqual(named, {"ap-pg-scratch.service", "ap-pg-scratch-dump.timer", "ap-pg-scratch-dump.service",
                                 "ap-pg-scratch-dump-hot.timer", "ap-pg-scratch-dump-hot.service"})
        self.assertIn(["rm", "--force", "ap-pg-scratch"], [c["argv"] for c in self.calls("docker")])

    def test_undo_fails_when_a_unit_stays_enabled(self):
        code, out, _ = self.ap_pg("undo", FAKE_ENABLED="enabled")
        self.assertEqual((code, out["error"]), (1, "unit_running"))


class Scratch(Bed):
    def test_scratch_create_and_drop_name_a_rehearse_database_owned_by_ont_engine(self):
        code, out, _ = self.ap_pg("scratch-create", "rehearse_20261217t120000z")
        self.assertEqual((code, out), (0, {"ok": True, "verb": "scratch-create",
                                           "database": "rehearse_20261217t120000z", "owner": "ont_engine"}))
        code, out, _ = self.ap_pg("scratch-drop", "rehearse_20261217t120000z_restore")
        self.assertEqual((code, out["ok"], out["database"]), (0, True, "rehearse_20261217t120000z_restore"))
        psqls = [c for c in self.calls("docker") if "psql" in c["argv"]]
        self.assertEqual([c["stdin"] for c in psqls], [
            'CREATE DATABASE "rehearse_20261217t120000z" OWNER ont_engine;\n',
            'DROP DATABASE IF EXISTS "rehearse_20261217t120000z_restore" WITH (FORCE);\n'])
        for c in psqls:
            self.assertEqual(c["argv"][:4], ["exec", "-i", "--user", "postgres"])
            self.assertEqual(c["argv"][c["argv"].index("-d") + 1], "postgres")

    def test_any_other_name_is_refused_before_any_statement(self):
        for verb in ("scratch-create", "scratch-drop"):
            for name in ("corpus", "postgres", "rehearse_", "Rehearse_x", "rehearse_X", 'rehearse_a"; DROP',
                         "rehearse_a-b", "xrehearse_a", "rehearse_a\n", "rehearse_" + "a" * 55):
                code, out, _ = self.ap_pg(verb, name)
                self.assertEqual((code, out["ok"], out["error"]), (2, False, "name_refused"), (verb, name))
            for args in ((), ("rehearse_a", "rehearse_b")):
                code, out, _ = self.ap_pg(verb, *args)
                self.assertEqual((code, out["error"]), (2, "usage"), (verb, args))
        self.assertEqual(self.calls(), [])

    def test_a_failed_statement_fails_the_verb(self):
        code, out, _ = self.ap_pg("scratch-create", "rehearse_a", FAKE_PSQL_RC="1")
        self.assertEqual((code, out["ok"], out["error"]), (1, False, "psql_failed"))


class Usage(Bed):
    def test_usage_exits_2(self):
        for args in ((), ("start",), ("probe", "--x"), ("undo", "--confirm"), ("restore",), ("restore", "--keep"),
                     ("dump-domain",), ("verify-dump", "--database", "corpus")):
            code, out, _ = self.ap_pg(*args)
            self.assertEqual((code, out["ok"], out["error"]), (2, False, "usage"), args)


class Secrets(Bed):
    def test_no_password_in_argv_or_output(self):
        outputs = []
        for args in (("prepare",), ("roles",), ("probe",), ("dump",), ("undo",)):
            code, _, cp = self.ap_pg(*args)
            self.assertEqual(code, 0, args)
            outputs += [cp.stdout, cp.stderr]
        self.ap_pg("prepare")
        boot = (self.run_dir / "bootstrap-password").read_text()
        code, _, cp = self.ap_pg("roles")
        outputs += [cp.stdout, cp.stderr]
        secrets_ = [*self.passwords().values(), boot]
        argv = [" ".join(c["argv"]) for c in self.calls()]
        stdin = "".join(c["stdin"] for c in self.calls())
        self.assertTrue(argv and stdin)
        units = "".join((DEPLOY / n).read_text() for n in ("ap-pg.service", "ap-pg-dump.service", "ap-pg-dump.timer"))
        for s in secrets_:
            for a in argv:
                self.assertNotIn(s, a)
            for o in outputs:
                self.assertNotIn(s, o)
            # Not even psql's stdin: the server is sent verifiers, never a password.
            self.assertNotIn(s, stdin)
            self.assertNotIn(s, units)
        # The only file of AP_PG_DIR that holds a password is the secrets file.
        for path in self.pg.rglob("*"):
            if path.is_file() and path.name != "secrets.json":
                body = path.read_bytes()
                for s in secrets_:
                    self.assertNotIn(s.encode(), body, path)

    def test_scram_verifier_has_postgres_form(self):
        v = appg.scram_verifier("pencil", salt=b"0123456789abcdef", iterations=4096)
        self.assertRegex(v, r"^SCRAM-SHA-256\$4096:[A-Za-z0-9+/=]+\$[A-Za-z0-9+/=]+:[A-Za-z0-9+/=]+$")
        self.assertEqual(v, appg.scram_verifier("pencil", salt=b"0123456789abcdef"))
        self.assertNotIn("pencil", v)


class UnitFiles(unittest.TestCase):
    R52 = ("NoNewPrivileges=yes", "ProtectKernelModules=yes", "ProtectKernelLogs=yes", "ProtectKernelTunables=yes",
           "ProtectControlGroups=yes", "ProtectHostname=yes", "LockPersonality=yes", "RestrictRealtime=yes",
           "RestrictSUIDSGID=yes", "SystemCallArchitectures=native", "ProtectSystem=full")

    def lines(self, name):
        return (DEPLOY / name).read_text().splitlines()

    def test_the_service_runs_the_pinned_image_on_loopback_with_its_limits(self):
        lines = self.lines("ap-pg.service")
        start = [l for l in lines if l.startswith("ExecStart=")]
        self.assertEqual(len(start), 1)
        argv = start[0].removeprefix("ExecStart=").split()
        self.assertEqual(argv[:4], ["/usr/bin/docker", "run", "--rm", "--name"])
        self.assertIn(f"pgvector/pgvector@{DIGEST}", argv)
        published = [argv[i + 1] for i, a in enumerate(argv) if a in ("--publish", "-p")]
        self.assertEqual(published, ["127.0.0.1:5432:5432"])
        self.assertFalse(any(a in ("--network", "--net", "-P", "--publish-all") for a in argv))
        for pair in (("--memory", "1536m"), ("--memory-swap", "1536m"), ("--oom-score-adj", "-500"),
                     ("--cpus", "1"), ("-c", "shared_buffers=384MB"), ("-c", "maintenance_work_mem=256MB"),
                     ("--volume", "/var/lib/agent-platform/pg/data:/var/lib/postgresql/data"),
                     ("--volume", "/run/ap-pg/socket:/var/run/postgresql")):
            self.assertIn(pair, list(zip(argv, argv[1:])))
        self.assertIn("POSTGRES_PASSWORD_FILE=/run/secrets/ap-pg-bootstrap", argv)
        self.assertFalse(any(a.startswith("POSTGRES_PASSWORD=") for a in argv))
        self.assertIn("ExecStartPre=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg "
                      "prepare", lines)
        self.assertIn("ExecStartPost=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/"
                      "ap-pg roles", lines)
        self.assertIn("RuntimeDirectory=ap-pg", lines)
        self.assertIn("WantedBy=multi-user.target", lines)
        self.assertNotIn("Environment=ONT_ROLE=", "\n".join(lines))
        # 0711 lets static user kcpalantir-feed traverse to socket/ without listing /run/ap-pg.
        self.assertIn("RuntimeDirectoryMode=0711", lines)
        self.assertNotIn("trust", "\n".join(lines))

    def test_the_dump_timer_and_service(self):
        svc, tmr = self.lines("ap-pg-dump.service"), self.lines("ap-pg-dump.timer")
        self.assertEqual([l for l in svc if l.startswith("ExecStart=")],
                         ["ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/"
                          "ap-pg dump"])
        self.assertIn("Type=oneshot", svc)
        self.assertNotIn("[Install]", svc)
        self.assertIn("OnCalendar=*-*-* 17:10:15 UTC", tmr)
        self.assertIn("Persistent=true", tmr)
        self.assertIn("WantedBy=timers.target", tmr)

    def test_the_dump_hot_timer_and_service(self):
        svc, tmr = self.lines("ap-pg-dump-hot.service"), self.lines("ap-pg-dump-hot.timer")
        self.assertEqual([l for l in svc if l.startswith("ExecStart=")],
                         ["ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/"
                          "ap-pg dump-hot"])
        self.assertIn("Type=oneshot", svc)
        self.assertNotIn("[Install]", svc)
        self.assertIn("OnCalendar=*-*-* *:03,18,33,48:15 UTC", tmr)
        self.assertIn("Persistent=true", tmr)
        self.assertIn("WantedBy=timers.target", tmr)

    def test_prune_plan_tiered_retention(self):
        import importlib.machinery, importlib.util
        spec = importlib.util.spec_from_loader(
            "ap_pg_mod",
            importlib.machinery.SourceFileLoader("ap_pg_mod", str(Path(__file__).resolve().parents[1] / "scripts" / "ap-pg")),
        )
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        # Build 10 days of hot dumps: day 1..9 twice daily, day 10 4/h for hours 20..23 and 1/h otherwise.
        names = []
        for day in range(1, 10):
            for hour in (0, 12):
                names.append(f"ap-pg-hot-202612{day:02d}T{hour:02d}0000Z.dump")
        for hour in range(0, 24):
            mins = (0, 15, 30, 45) if hour >= 20 else (0,)
            for m in mins:
                names.append(f"ap-pg-hot-20261210T{hour:02d}{m:02d}00Z.dump")
        kept, removed = mod.prune_plan(names)
        # Newest 8 (day 10, hours 22 and 23, all 4 each)
        for hour in (22, 23):
            for m in (0, 15, 30, 45):
                self.assertIn(f"ap-pg-hot-20261210T{hour:02d}{m:02d}00Z.dump", kept)
        # Earlier hours on day 10 keep newest per hour (:45 for 20..21, :00 for 00..19)
        self.assertIn("ap-pg-hot-20261210T214500Z.dump", kept)
        self.assertIn("ap-pg-hot-20261210T204500Z.dump", kept)
        self.assertNotIn("ap-pg-hot-20261210T200000Z.dump", kept)
        self.assertIn("ap-pg-hot-20261210T000000Z.dump", kept)
        # Newest 1 per UTC day for 3 days (days 8..10); days 1..7 removed
        for day in (8, 9):
            self.assertIn(f"ap-pg-hot-202612{day:02d}T120000Z.dump", kept)
            self.assertNotIn(f"ap-pg-hot-202612{day:02d}T000000Z.dump", kept)
        for day in range(1, 8):
            self.assertIn(f"ap-pg-hot-202612{day:02d}T000000Z.dump", removed)
            self.assertIn(f"ap-pg-hot-202612{day:02d}T120000Z.dump", removed)

    def test_each_service_carries_the_r52_lines_in_service(self):
        for name in ("ap-pg.service", "ap-pg-dump.service", "ap-pg-dump-hot.service"):
            section, service = "", []
            for l in self.lines(name):
                if l.startswith("["):
                    section = l
                elif section == "[Service]":
                    service.append(l)
            for line in self.R52:
                self.assertEqual(service.count(line), 1, (name, line))
                self.assertEqual(self.lines(name).count(line), 1, (name, line))


class RunbooksTest(unittest.TestCase):
    """Contract checks for docs/runbooks/ap-pg.md, docs/runbooks/recover-host.md, and ONTOLOGY-USE.md."""

    def test_ap_pg_restore_picks_full_dump_and_stops_writers(self):
        text = (REPO_ROOT / "docs" / "runbooks" / "ap-pg.md").read_text(encoding="utf-8")
        m = re.search(r"## Restore a dump\n+.*?```sh\n(.*?)\n```", text, flags=re.S)
        self.assertIsNotNone(m, "Restore a dump shell block missing in docs/runbooks/ap-pg.md")
        block = m.group(1)
        f_lines = [line for line in block.splitlines() if line.startswith("F=")]
        self.assertEqual(len(f_lines), 1, f"expected one F= line in Restore a dump, got {f_lines!r}")
        with tempfile.TemporaryDirectory(prefix="test-ap-pg-restore-") as td:
            dumps = Path(td)
            full_dump = dumps / "ap-pg-20261222T022119Z.dump"
            hot_dump = dumps / "ap-pg-hot-20261222T144818Z.dump"
            partial = dumps / "ap-pg-20261222T022119Z.dump.partial.99"
            for p in (full_dump, hot_dump, partial):
                p.write_bytes(b"stub")
            cmd = f_lines[0].replace("/var/lib/agent-platform/pg/dumps", str(dumps)) + '\nprintf "%s" "$F"'
            cp = subprocess.run(["bash", "-euo", "pipefail", "-c", cmd], capture_output=True, text=True, check=False)
            self.assertEqual(cp.returncode, 0, cp.stderr)
            self.assertEqual(cp.stdout, str(full_dump))
        stop_pos = block.find("systemctl stop")
        restore_pos = block.find("pg_restore")
        roles_pos = block.find("scripts/ap-pg roles")
        start_pos = block.find("systemctl start")
        self.assertNotEqual(stop_pos, -1, "Restore a dump must stop writers before pg_restore")
        self.assertNotEqual(start_pos, -1, "Restore a dump must restart writers after restore")
        self.assertLess(stop_pos, restore_pos, "systemctl stop must precede pg_restore")
        self.assertLess(restore_pos, roles_pos, "pg_restore must precede scripts/ap-pg roles")
        self.assertLess(roles_pos, start_pos, "scripts/ap-pg roles must precede systemctl start")
        # ont-serve.service must only be started if it was active beforehand.
        self.assertIn("systemctl is-active --quiet ont-serve.service", block)
        self.assertNotIn("systemctl start ont-serve.service", block)
        # Daily dump schedule in docs/runbooks/ap-pg.md must match deploy/ap-pg-dump.timer (17:10:15 UTC).
        self.assertNotIn("03:40", text)
        self.assertIn("17:10:15 UTC", text)

    def test_recover_host_runbook_contract_and_guards(self):
        import hashlib
        import shutil
        import tarfile

        path = REPO_ROOT / "docs" / "runbooks" / "recover-host.md"
        self.assertTrue(path.is_file(), "docs/runbooks/recover-host.md must exist")
        text = path.read_text(encoding="utf-8")
        lines = text.splitlines()
        self.assertLessEqual(len(lines), 70, f"recover-host.md has {len(lines)} lines, limit is 70")
        self.assertIn(
            "followed by a stranger on 2027-01-01 on an empty machine with invented stores: "
            "steps 1, 3 to 10 and 13 as written in 10 minutes; the delivery of step 14 was refused; "
            "2, 11, 12 and the real sizes still not shown; steps 1, 7, 9, 10 and 13 changed since",
            text,
        )
        self.assertNotIn("not yet proven as a whole", text.lower())
        self.assertIn("OWNER", text)
        self.assertIn("--no-address", text)
        self.assertIn("gcloud compute ssh --tunnel-through-iap", text)
        self.assertIn("OS Login", text)
        self.assertIn("gcloud auth login --enable-gdrive-access", text)
        self.assertIn("12.0 min", text)
        self.assertIn("13.2 min", text)
        self.assertNotIn("40-60 min", text)
        # No host IP address or email address in public runbook.
        self.assertIsNone(re.search(r"\b\d{1,3}(?:\.\d{1,3}){3}\b", text), "IP address found in recover-host.md")
        self.assertIsNone(re.search(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}", text), "email found in recover-host.md")
        # Every repo path named in the runbook must exist.
        for rel in (
            "host/etc/agent-platform/policy.json",
            "deploy/deliver.json",
            "deploy/ap-pg.service",
            "scripts/ap-pg",
            "deploy/roles.json",
            "engine/scripts/install-ont.sh",
            "scripts/install-ap.sh",
            "deploy/ont-serve.service",
            "scripts/backup-store.sh",
            "deploy/ont-backup.service",
        ):
            self.assertIn(rel, text, f"expected {rel} in recover-host.md")
            self.assertTrue((REPO_ROOT / rel).is_file(), f"missing repo file {rel}")

        # Extract the Steps 1-5 and Steps 6-8 fenced blocks.
        m_b1 = re.search(r"## Steps 1-5:[^\n]*\n```(?:sh|bash)\n(.*?)\n```", text, flags=re.S)
        m_b2 = re.search(r"## Steps 6-8:[^\n]*\n```(?:sh|bash)\n(.*?)\n```", text, flags=re.S)
        self.assertIsNotNone(m_b1, "Steps 1-5 shell block missing in recover-host.md")
        self.assertIsNotNone(m_b2, "Steps 6-8 shell block missing in recover-host.md")
        b1, b2 = m_b1.group(1), m_b2.group(1)

        # Verify pg-hot selection pipeline chooses newest pg-hot over legacy SQLite backups.
        m_sel = re.search(r"F=\$\(rclone lsf [^\n]+\| ([^\n]+)\)", b1)
        self.assertIsNotNone(m_sel, "pg-hot selection pipeline missing in recover-host.md")
        listing = "\n".join([
            "work-20261219T060000Z-aaaaaaaaaaaa.sqlite.gpg",
            "work-frozen-cutover-20261219-ce3fe2bd61f7.sqlite.gpg",
            "pg-hot-20261222T130000Z-111111111111.dump.gpg",
            "pg-hot-20261222T140023Z-c92984fc9ecd.dump.gpg",
        ]) + "\n"
        cp = subprocess.run(["bash", "-euo", "pipefail", "-c", m_sel.group(1)], input=listing, capture_output=True, text=True, check=False)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertEqual(cp.stdout.strip(), "pg-hot-20261222T140023Z-c92984fc9ecd.dump.gpg")

        # Execute Steps 4-5 in a non-`-e` bash -c shell: a hash mismatch MUST stop without leaving f.tar or f.tar.part.
        w_start = b1.find("W=$(")
        self.assertNotEqual(w_start, -1, "W=$(...) missing in Steps 1-5 block")
        steps_4_5 = b1[w_start:]
        with tempfile.TemporaryDirectory(prefix="test-recover-hash-") as td:
            root = Path(td)
            shm = root / "shm"
            shm.mkdir()
            bins = root / "bin"
            bins.mkdir()
            tar_src = root / "payload.tar"
            dump_src = root / "corpus.dump"
            dump_src.write_bytes(b"synthetic-corpus-dump")
            with tarfile.open(tar_src, "w") as tf:
                tf.add(dump_src, arcname="corpus.dump")
            tar_bytes = tar_src.read_bytes()
            good_hash = hashlib.sha256(tar_bytes).hexdigest()[:12]
            bad_hash = "000000000000" if good_hash != "000000000000" else "111111111111"
            (bins / "rclone").write_text(
                "#!/bin/sh\n"
                'if [ "$1" = "lsf" ]; then printf "%s\\n" "$STUB_REMOTE_FILE"; exit 0; fi\n'
                'if [ "$1" = "copyto" ]; then printf "enc" > "$3"; exit 0; fi\n'
                "exit 1\n",
                encoding="utf-8",
            )
            (bins / "gcloud").write_text("#!/bin/sh\nprintf 'stub-key'\n", encoding="utf-8")
            (bins / "gpg").write_text(
                f"#!/bin/sh\n"
                'out=""\n'
                'while [ $# -gt 0 ]; do\n'
                '  case "$1" in\n'
                '    --import) cat >/dev/null; exit 0 ;;\n'
                '    -o) out="$2"; shift 2 ;;\n'
                '    *) shift ;;\n'
                '  esac\n'
                'done\n'
                f'cp "{tar_src}" "$out"\n',
                encoding="utf-8",
            )
            (bins / "gpgconf").write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            for p in bins.iterdir():
                p.chmod(0o755)
            script_4_5 = steps_4_5.replace("/dev/shm", str(shm))
            base_env = {"PATH": f"{bins}:/usr/bin:/bin", "HOME": str(root)}

            # Mismatch: must exit non-zero and leave neither f.tar nor f.tar.part (and never extract corpus.dump).
            cp_bad = subprocess.run(
                ["bash", "-c", script_4_5],
                env={**base_env, "STUB_REMOTE_FILE": f"pg-hot-20261222T140023Z-{bad_hash}.dump.gpg"},
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(cp_bad.returncode, 0, "hash mismatch must fail Steps 4-5 in plain bash -c")
            self.assertEqual(list(shm.glob("r.*/f.tar*")), [], "hash mismatch must not leave f.tar or f.tar.part")
            self.assertEqual(list(shm.glob("r.*/corpus.dump")), [], "hash mismatch must not extract corpus.dump")

            # Match: must succeed and keep verified f.tar without extracting corpus.dump.
            cp_ok = subprocess.run(
                ["bash", "-c", script_4_5],
                env={**base_env, "STUB_REMOTE_FILE": f"pg-hot-20261222T140023Z-{good_hash}.dump.gpg"},
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(cp_ok.returncode, 0, cp_ok.stderr)
            kept = list(shm.glob("r.*/f.tar"))
            self.assertEqual(len(kept), 1)
            self.assertEqual(kept[0].read_bytes(), tar_bytes)
            self.assertEqual(list(shm.glob("r.*/f.tar.part")), [])
            self.assertEqual(list(shm.glob("r.*/corpus.dump")), [])

        # Execute the entire Steps 6-8 block in a non-`-e` bash -c shell: guards MUST stop every later command.
        with tempfile.TemporaryDirectory(prefix="test-recover-b2-") as td:
            root = Path(td)
            etc_ap = root / "etc" / "agent-platform"
            var_ap = root / "var" / "lib" / "agent-platform"
            var_ont = root / "var" / "lib" / "ontology-platform" / "ont"
            systemd = root / "etc" / "systemd" / "system"
            work_w = root / "w"
            bins = root / "bin"
            for d in (etc_ap, var_ap, var_ont / "v2", systemd, work_w, bins):
                d.mkdir(parents=True, exist_ok=True)
            dump_src = root / "corpus.dump"
            dump_src.write_bytes(b"dump-bytes")
            counts_src = root / "corpus.counts.json"
            counts_src.write_text('{"schema":1,"database":"corpus","tables":{"\\"work\\".\\"heads\\"":3}}\n', encoding="utf-8")
            with tarfile.open(work_w / "f.tar", "w") as tf:
                tf.add(dump_src, arcname="corpus.dump")
                tf.add(counts_src, arcname="corpus.counts.json")
            calls_log = root / "calls.log"
            (bins / "systemctl").write_text(
                f'#!/bin/sh\necho "systemctl $*" >> "{calls_log}"\nexit 0\n', encoding="utf-8"
            )
            (bins / "docker").write_text(
                f'#!/bin/sh\necho "docker $*" >> "{calls_log}"\n'
                'case " $* " in\n'
                '  *" pg_restore "*) cat >/dev/null 2>&1 || true; exit 0 ;;\n'
                '  *" psql "*)\n'
                '    sql=$(cat)\n'
                '    case "$sql" in\n'
                '      *pg_depend*) printf \'0\\t%s\\n\' "${STUB_NS_COUNT:-0}" ;;\n'
                '      *relpersistence*) printf \'"work"."heads"\\n\' ;;\n'
                '      *"SELECT count(*) FROM "*) printf \'3\\n\' ;;\n'
                '      *) printf \'0\\t%s\\n\' "${STUB_NS_COUNT:-0}" ;;\n'
                '    esac\n'
                '    exit 0 ;;\n'
                'esac\n'
                'exit 0\n',
                encoding="utf-8",
            )
            for p in bins.iterdir():
                p.chmod(0o755)
            b2_sub = (
                re.sub(r"(?<!host)/etc/agent-platform", str(etc_ap), b2)
                .replace("/var/lib/agent-platform", str(var_ap))
                .replace("/var/lib/ontology-platform/ont", str(var_ont))
                .replace("/etc/systemd/system", str(systemd))
            )
            b2_env = {"PATH": f"{bins}:/usr/bin:/bin", "HOME": str(root), "W": str(work_w)}

            # Subcase A: existing pg/data must stop the entire block without overwriting live deliver.json or roles.json.
            (etc_ap / "deliver.json").write_text('{"pc":"keep-live"}\n', encoding="utf-8")
            (var_ont / "roles.json").write_text('{"live":true}\n', encoding="utf-8")
            (var_ap / "pg" / "data").mkdir(parents=True)
            cp_a = subprocess.run(["bash", "-c", b2_sub], cwd=REPO_ROOT, env=b2_env, stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False)
            self.assertNotEqual(cp_a.returncode, 0, "existing pg/data must fail Steps 6-8 in plain bash -c")
            self.assertEqual((etc_ap / "deliver.json").read_text(encoding="utf-8"), '{"pc":"keep-live"}\n')
            self.assertEqual((var_ont / "roles.json").read_text(encoding="utf-8"), '{"live":true}\n')
            self.assertFalse((var_ont / "v2" / "backend.json").exists())
            self.assertFalse(calls_log.exists(), "no systemctl/docker call may run when pg/data exists")
            shutil.rmtree(var_ap / "pg")

            # Subcase A2: dangling symlink at pg/data must also stop the entire block.
            (var_ap / "pg").mkdir(parents=True)
            (var_ap / "pg" / "data").symlink_to(root / "nonexistent-pg-data")
            cp_a2 = subprocess.run(["bash", "-c", b2_sub], cwd=REPO_ROOT, env=b2_env, stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False)
            self.assertNotEqual(cp_a2.returncode, 0, "dangling symlink at pg/data must fail Steps 6-8")
            self.assertFalse(calls_log.exists(), "no systemctl/docker call may run when pg/data is a symlink")
            shutil.rmtree(var_ap / "pg")

            # Subcase B: existing backend.json must stop the entire block without overwriting deliver.json or backend.json.
            (var_ont / "v2" / "backend.json").write_text('{"live_backend":true}\n', encoding="utf-8")
            cp_b = subprocess.run(["bash", "-c", b2_sub], cwd=REPO_ROOT, env=b2_env, stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False)
            self.assertNotEqual(cp_b.returncode, 0, "existing backend.json must fail Steps 6-8 in plain bash -c")
            self.assertEqual((etc_ap / "deliver.json").read_text(encoding="utf-8"), '{"pc":"keep-live"}\n')
            self.assertEqual((var_ont / "v2" / "backend.json").read_text(encoding="utf-8"), '{"live_backend":true}\n')
            self.assertFalse(calls_log.exists(), "no systemctl/docker call may run when backend.json exists")
            (var_ont / "v2" / "backend.json").unlink()

            # Subcase C: non-empty corpus at step 7 must fail inside real scripts/ap-pg restore before pg_restore and backend.json write.
            cp_c = subprocess.run(
                ["bash", "-c", b2_sub],
                cwd=REPO_ROOT,
                env={**b2_env, "STUB_NS_COUNT": "1"},
                stdin=subprocess.DEVNULL,
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(cp_c.returncode, 0, "non-empty corpus must fail Steps 6-8 before pg_restore")
            self.assertIn("target_not_empty", cp_c.stdout)
            calls = calls_log.read_text(encoding="utf-8") if calls_log.exists() else ""
            self.assertNotIn("pg_restore", calls)
            self.assertFalse((var_ont / "v2" / "backend.json").exists())

            # Subcase C2: differing corpus.counts.json must stop Steps 6-8 BEFORE backend.json is written.
            work_w_bad = root / "w-bad"
            work_w_bad.mkdir()
            bad_counts = root / "bad.counts.json"
            bad_counts.write_text('{"schema":1,"database":"corpus","tables":{"\\"work\\".\\"heads\\"":99}}\n', encoding="utf-8")
            with tarfile.open(work_w_bad / "f.tar", "w") as tf:
                tf.add(dump_src, arcname="corpus.dump")
                tf.add(bad_counts, arcname="corpus.counts.json")
            calls_log.unlink()
            cp_diff = subprocess.run(
                ["bash", "-c", b2_sub], cwd=REPO_ROOT, env={**b2_env, "W": str(work_w_bad)},
                stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(cp_diff.returncode, 0, "differing counts must fail Steps 6-8 before backend.json")
            self.assertIn("DIFFERS", cp_diff.stdout)
            self.assertFalse((var_ont / "v2" / "backend.json").exists())

            # Subcase D: bare host (no pg/data, no backend.json, empty corpus) completes Steps 6-8 cleanly via real scripts/ap-pg restore.
            calls_log.unlink()
            cp_d = subprocess.run(["bash", "-c", b2_sub], cwd=REPO_ROOT, env=b2_env, stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False)
            self.assertEqual(cp_d.returncode, 0, cp_d.stderr or cp_d.stdout)
            self.assertTrue((etc_ap / "policy.json").is_file())
            self.assertTrue((etc_ap / "deliver.json").is_file())
            self.assertTrue((systemd / "ap-pg.service").is_file())
            self.assertTrue((var_ont / "v2" / "backend.json").is_file())
            d_calls = calls_log.read_text(encoding="utf-8")
            self.assertIn("pg_restore", d_calls)
            self.assertIn("--exit-on-error --single-transaction", d_calls)
            self.assertNotIn("--clean", d_calls)

        # Verify backend.json literal parses with required fields.
        m_json = re.search(r"(\{\"backend\":\"postgresql\"[^\n']+\})", text)
        self.assertIsNotNone(m_json, "backend.json payload missing in recover-host.md")
        payload = json.loads(m_json.group(1))
        self.assertEqual(
            set(payload.keys()),
            {"backend", "socket_dir", "port", "database", "user", "domains"},
        )
        # Verify pinned docker pull precedes systemctl start ap-pg, ap-pg restore runs without CREATE ROLE or --clean.
        self.assertIn(f"docker pull pgvector/pgvector@{DIGEST}", b2)
        self.assertLess(b2.find("docker pull"), b2.find("systemctl start ap-pg"))
        self.assertIn('scripts/ap-pg restore --file "$W/f.tar" --database corpus --into corpus', b2)
        self.assertLess(b2.find("systemctl start ap-pg"), b2.find("scripts/ap-pg restore"))
        self.assertNotIn("CREATE ROLE", b2)
        self.assertNotIn("--clean", b2.replace("never --clean", ""))
        self.assertIn("What no copy holds", text)

        # Verify Step 1 installs curl + rustup 1.100.0, Step 9 exports cargo PATH, Step 10 exports backup-recipient.asc
        # before removing $W, partial-failure reset is documented, and all three shell blocks pass bash -n.
        self.assertIn("apt-get install -y curl ", b1)
        self.assertIn("https://sh.rustup.rs", b1)
        self.assertIn("--default-toolchain 1.100.0", b1)
        m_b3 = re.search(r"## Steps 9-14:[^\n]*\n```(?:sh|bash)\n(.*?)\n```", text, flags=re.S)
        self.assertIsNotNone(m_b3, "Steps 9-14 shell block missing in recover-host.md")
        b3 = m_b3.group(1)
        path_pos = b3.find('export PATH="$HOME/.cargo/bin:$PATH"')
        ont_pos = b3.find("install-ont.sh")
        self.assertNotEqual(path_pos, -1, 'Step 9 must export PATH="$HOME/.cargo/bin:$PATH"')
        self.assertLess(path_pos, ont_pos, "cargo PATH export must precede install-ont.sh")
        exp_pos = b3.find("--armor --export")
        rm_pos = b3.find('rm -rf -- "$W"')
        self.assertNotEqual(exp_pos, -1, "Step 10 must export backup-recipient.asc with gpg --armor --export")
        self.assertIn("/etc/agent-platform/backup-recipient.asc", b3)
        self.assertLess(exp_pos, rm_pos, "backup-recipient.asc export must precede rm -rf -- \"$W\"")
        with tempfile.TemporaryDirectory(prefix="test-recover-b3-") as td:
            root = Path(td); bins, w_dir, etc_ap, var_ont, shm = (root / n for n in ("bin", "w", "etc", "ont", "shm"))
            for d in (bins, w_dir / "g", etc_ap, var_ont / "v2", shm, root / "engine/scripts", root / "scripts"): d.mkdir(parents=True)
            (var_ont / "v2/backend.json").write_text("{}\n"); (w_dir / "f.tar").write_bytes(b"keep")
            for rel in ("engine/scripts/install-ont.sh", "scripts/install-ap.sh", "scripts/install-content.sh"): (root / rel).write_text("exit 0\n")
            for name, rc in (("git", 0), ("ont", 1), ("ap", 0), ("gpg", 0), ("gpgconf", 0), ("mkdir", 0), ("zstd", 0), ("tar", 0)):
                p = bins / name; p.write_text(f"#!/bin/sh\nexit {rc}\n"); p.chmod(0o755)
            b3_sub = b3.replace("/var/lib/ontology-platform/ont", str(var_ont)).replace("/var/tmp/ap", str(root / "ap")).replace("/etc/agent-platform", str(etc_ap)).replace("/dev/shm", str(shm))
            with self.subTest("steps-9-10"):
                cp_b3 = subprocess.run(["bash", "-c", b3_sub], cwd=root, env={"PATH": f"{bins}:/usr/bin:/bin", "HOME": str(root), "W": str(w_dir)}, stdin=subprocess.DEVNULL, capture_output=True, text=True)
                self.assertTrue(cp_b3.returncode != 0 and (w_dir / "f.tar").is_file(), (cp_b3.returncode, (w_dir / "f.tar").exists()))
            cmds = [c.replace("<set>", "s") for c in re.findall(r"`([^`]+)`", (REPO_ROOT / "docs/runbooks/recover-services.md").read_text(encoding="utf-8").split("\n## 3. ", 1)[1].split("\n## ", 1)[0]) if re.search(r"\$\{?[UKW]\b", c) and " " in c]
            self.assertGreaterEqual(len(cmds), 3)
            for cmd in cmds:
                for var in sorted(set(re.findall(r"\$\{?([UKW])\b", cmd))):
                    with self.subTest(cmd=cmd, var=var):
                        self.assertNotEqual(subprocess.run(["bash", "-c", cmd], env={"PATH": f"{bins}:/usr/bin:/bin", "U": "/x", "K": "/x", "W": "/x", var: ""}, stdin=subprocess.DEVNULL, capture_output=True).returncode, 0)
        m_reset = re.search(r"^Reset after a partial failure[^`\n]*`([^`\n]+)`", text, flags=re.M)
        self.assertIsNotNone(m_reset, "partial-failure reset command missing in recover-host.md")
        reset_cmd = m_reset.group(1)
        self.assertTrue(
            reset_cmd.startswith("test ! -e /usr/local/bin/ont && "),
            f"reset command must guard on /usr/local/bin/ont first: {reset_cmd!r}",
        )
        self.assertIn("scripts/ap-pg undo --remove-data --confirm", reset_cmd)
        with tempfile.TemporaryDirectory(prefix="test-recover-reset-") as td:
            root = Path(td)
            fake_ont = root / "ont-bin"
            var_ont = root / "ont-state"
            (var_ont / "v2").mkdir(parents=True)
            bins = root / "bin"
            bins.mkdir()
            reset_log = root / "reset-calls.log"
            (bins / "python3").write_text(
                f'#!/bin/sh\necho "python3 $*" >> "{reset_log}"\nexit "${{STUB_PY_RC:-0}}"\n',
                encoding="utf-8",
            )
            (bins / "python3").chmod(0o755)
            reset_sub = (
                reset_cmd.replace("/usr/local/bin/ont", str(fake_ont))
                .replace("/var/lib/ontology-platform/ont", str(var_ont))
            )
            self.assertNotIn("/usr/local/bin/ont", reset_sub)
            self.assertNotIn("/var/lib/ontology-platform/ont", reset_sub)
            reset_env = {"PATH": f"{bins}:/usr/bin:/bin", "HOME": str(root)}

            # Living host (ont installed): reset line must refuse by itself in plain bash -c and run nothing.
            fake_ont.write_text("#!/bin/sh\n", encoding="utf-8")
            (var_ont / "v2" / "backend.json").write_text('{"live":true}\n', encoding="utf-8")
            cp_live = subprocess.run(["bash", "-c", reset_sub], env=reset_env, capture_output=True, text=True, check=False)
            self.assertNotEqual(cp_live.returncode, 0, "reset command must refuse when /usr/local/bin/ont exists")
            self.assertFalse(reset_log.exists(), "reset command must not run ap-pg undo when /usr/local/bin/ont exists")
            self.assertEqual((var_ont / "v2" / "backend.json").read_text(encoding="utf-8"), '{"live":true}\n')

            # Bare host before step 9 (ont absent): reset line runs ap-pg undo and removes backend.json.
            fake_ont.unlink()
            cp_bare = subprocess.run(["bash", "-c", reset_sub], env=reset_env, capture_output=True, text=True, check=False)
            self.assertEqual(cp_bare.returncode, 0, cp_bare.stderr)
            self.assertIn("scripts/ap-pg undo --remove-data --confirm", reset_log.read_text(encoding="utf-8"))
            self.assertFalse((var_ont / "v2" / "backend.json").exists())

        for label, block in (("Steps 1-5", b1), ("Steps 6-8", b2), ("Steps 9-14", b3), ("Reset line", reset_cmd)):
            syn = subprocess.run(["bash", "-n"], input=block, capture_output=True, text=True, check=False)
            self.assertEqual(syn.returncode, 0, f"{label} bash -n failed: {syn.stderr}")

        # Verify Step 13 installs ont-backup.service and omits legacy keep/keep_daily settings.
        self.assertNotIn("keep_daily", text)
        self.assertNotIn('"keep"', text)
        m_s13 = re.search(r"^- \*\*13:\*\* (.+)$", text, flags=re.M)
        self.assertIsNotNone(m_s13, "Step 13 line missing in recover-host.md")
        s13 = m_s13.group(1)
        self.assertIn("deploy/ont-backup.service", s13)
        self.assertIn("scripts/backup-store.sh", s13)
        self.assertIn("systemctl daemon-reload", s13)
        m_bcfg = re.search(r"(\{\"remote\":[^\n`]+\})", s13)
        self.assertIsNotNone(m_bcfg, "backup.json JSON payload missing in Step 13")
        bcfg = json.loads(m_bcfg.group(1))
        self.assertEqual(
            bcfg,
            {
                "remote": "gdrive-lifecycle:vps-store-backup-enc",
                "recipient": "/etc/agent-platform/backup-recipient.asc",
            },
        )
        # deploy/README.md keeps the schedule table and points to recover-host.md without copying its steps.
        readme = (REPO_ROOT / "deploy" / "README.md").read_text(encoding="utf-8")
        self.assertIn("### Dump and drill schedule (UTC)", readme)
        self.assertIn("docs/runbooks/recover-host.md", readme)
        self.assertNotIn("Recovery on a new server (in order)", readme)
        self.assertNotIn("gcloud secrets versions access latest --secret vps-store-backup-key-2026-12", readme)

    def test_ontology_use_points_to_recover_host(self):
        text = (REPO_ROOT / "content" / "runtime-references" / "ONTOLOGY-USE.md").read_text(encoding="utf-8")
        self.assertIn("docs/runbooks/ap-pg.md", text)
        self.assertIn("Restore a dump", text)
        self.assertIn("docs/runbooks/recover-host.md", text)
        self.assertIn("bare machine", text)
        self.assertNotIn("deploy/README.md", text)


if __name__ == "__main__":
    unittest.main()
