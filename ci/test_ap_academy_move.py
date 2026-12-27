"""Offline tests of scripts/ap-academy-move, the installation of the Academy's database and its way back
(docs/runbooks/ap-pg.md). Real are the script, scripts/backup-store.sh with its lock and its last.json, and the SQLite
files; `ont`, `ont-pg-corpus`, `systemctl`, ap-pg and the rehearsal are fakes that keep the database in one more SQLite file.
Every row is invented. The same way on a real server and with the real engine is ci/test_private_database.py."""
import contextlib
import fcntl
import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
TABLES = ("heads", "history", "action_log", "action_edits", "fn_calls")

FAKE = r'''#!PYTHON
import hashlib, json, os, shutil, sqlite3, subprocess, sys, time
from pathlib import Path
me, argv, env = os.path.basename(sys.argv[0]), sys.argv[1:], os.environ.get
bed = Path(os.environ["BED"])
with open(bed / "log", "a") as fh:
    fh.write(" ".join([me, *argv]) + "\n")

def flag(name):
    """A switch of the test: a file in the bed. Its number counts down; empty means always."""
    p = bed / name
    if not p.exists():
        return False
    n = p.read_text().strip()
    if n:
        p.unlink() if n == "1" else p.write_text(str(int(n) - 1))
    return True

def say(value, code=0):
    print(json.dumps(value))
    sys.exit(code)

def ids(path):
    c = sqlite3.connect(path)
    return [r[0] for r in c.execute("SELECT action_id FROM action_log ORDER BY seq")]

if me == "systemctl":
    verb, unit = argv
    timer = bed / "timer"
    if verb == "is-active":
        if unit.endswith(".timer"):
            print("active" if timer.exists() else "inactive")
        elif unit == "ap-restore-drill-academy.service":
            print("activating" if flag("drill-runs") else "inactive")
        else:
            print("activating" if flag("service-runs") else "inactive")
    elif unit.endswith(".timer"):
        if verb == "stop" and timer.exists():
            timer.unlink()
        if verb == "start" and not flag("timer-broken"):
            timer.write_text("")
    elif verb == "start":
        holder = None
        if flag("by-hand"):
            # Another run took the lock a moment ago, with a snapshot from before the freeze, and is still encrypting.
            holder = subprocess.Popen(
                [sys.executable, "-I", "-c",
                 "import fcntl, sys, time\n"
                 "from pathlib import Path\n"
                 "lock, log = Path(sys.argv[1]), Path(sys.argv[2])\n"
                 "with open(lock, 'a') as fh:\n"
                 "    fcntl.flock(fh, fcntl.LOCK_EX)\n"
                 "    print('locked', flush=True)\n"
                 "    deadline = time.monotonic() + 30\n"
                 "    while time.monotonic() < deadline:\n"
                 "        if log.exists() and 'backup: busy' in log.read_text().splitlines():\n"
                 "            break\n"
                 "        time.sleep(0.02)\n",
                 str(bed / "state" / "lock"), str(bed / "service.log")],
                stdout=subprocess.PIPE, text=True)
            holder.stdout.readline()
        rc = subprocess.run(["bash", str(bed / "installed" / "backup-store.sh")], env={
            **os.environ, "AP_BACKUP_CONFIG": env("AP_MOVE_CONFIG"), "AP_PG_BIN": str(bed / "clone" / "scripts" / "ap-pg")},
            stdout=open(bed / "service.log", "a")).returncode
        if holder is not None:
            try:
                holder.wait(timeout=2)
            except subprocess.TimeoutExpired:
                holder.terminate()
                holder.wait(timeout=5)
        sys.exit(rc)
elif me == "ont":
    store = Path(argv[1])
    marker = json.loads((store / "backend.json").read_text()) if (store / "backend.json").exists() else None
    if argv[2:] == ["backup"]:
        if flag("backup-fails"):
            say({"status": "refused", "code": "store_failure"}, 2)
        stamp, files = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime()), []
        (store / "backup").mkdir(exist_ok=True)
        for source in sorted(store.glob("*.sqlite")):
            name = source.stem + "-" + stamp + ".sqlite"
            n = 2
            while (store / "backup" / name).exists():
                name, n = f"{source.stem}-{stamp}-{n}.sqlite", n + 1
            to = store / "backup" / name
            a, b = sqlite3.connect(source), sqlite3.connect(to)
            a.backup(b)
            if source.stem == "academy_memory" and flag("backup-loses-a-row"):
                b.execute("DELETE FROM action_log WHERE seq = (SELECT max(seq) FROM action_log)")
                b.commit()
            a.close(), b.close()
            files.append({"domain": source.stem, "path": str(to), "sha256": hashlib.sha256(to.read_bytes()).hexdigest()})
        say({"status": "ok", "result": {"files": files, "retention_failure": None}})
    if argv[2] == "describe":
        if marker and marker["database"] != "academy" and not flag("old-engine"):
            say({"status": "refused", "code": "backend_marker_invalid"}, 2)
        if marker and marker["database"] != "academy":
            sys.exit("store_failure@invented")
        if flag("describe-fails"):
            say({"status": "refused", "code": "store_failure"}, 2)
        say({"status": "ok", "result": {"domains": [] if flag("no-schema") else [{"domain": "academy_memory", "version": 6}]}})
    if argv[2] == "fn":
        if flag("kill-at-read") if marker else False:
            os.kill(os.getppid(), 9)
            time.sleep(1)
        if marker and flag("opened-late"):
            # Somebody has opened the SQLite file after the last look before the marker.
            late = subprocess.Popen(["sleep", "60"], stdin=open(store / "academy_memory.sqlite"),
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            (bed / "late.pid").write_text(str(late.pid))
        if not marker and flag("opened-home"):
            # Somebody has found SQLite after `back` took the marker away.
            late = subprocess.Popen(["sleep", "60"], stdin=open(store / "academy_memory.sqlite"),
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            (bed / "late.pid").write_text(str(late.pid))
        if marker and flag("read-fails"):
            say({"status": "refused", "code": "store_failure"}, 2)
        answer = ids(bed / "database.sqlite" if marker else store / "academy_memory.sqlite")
        say({"answer": answer + (["other"] if marker and flag("read-differs") else [])})
    if argv[2:4] == ["pg", "reconcile-indexes"]:
        say({"status": "ok"})
    sys.exit(9)
elif me == "ont-pg-corpus":
    base = bed / "database.sqlite"
    if argv[0] == "sync-and-bench":
        source = Path(argv[argv.index("--sqlite-dir") + 1]) / "academy_memory.sqlite"
        shutil.copyfile(source, base)
        say({"ok": not flag("copy-differs"), "copy": {"rows": {}}, "functions": {"f": {"equal": True}}})
    if argv[0] == "export":
        to = Path(argv[argv.index("--to") + 1])
        shutil.copyfile(base, to)
        c = sqlite3.connect(to)
        rows = {t: c.execute(f"SELECT count(*) FROM {t}").fetchone()[0] for t in TABLES}
        say({"ok": not flag("export-differs"), "rows": rows})
    sys.exit(9)
'''.replace("PYTHON", sys.executable, 1).replace("in TABLES", f"in {TABLES}")

# The parts of ap-pg that the script calls, as a program and as a module.
FAKE_AP_PG = r'''#!PYTHON
import json, os, re, sqlite3, sys, time
from pathlib import Path
SOCKET_DIR, PORT, PRIVATE_DB, PRIVATE_ROLE = "socket", 5432, "academy", "academy_engine"
PRIVATE_DUMP_NAME = re.compile(r"^ap-pg-academy-\d{8}T\d{6}Z\.dump$")
bed = Path(os.environ["BED"])
base, made, role = bed / "database.sqlite", bed / "database-made", bed / "role-made"

def copies(owner=""):
    """The scratch databases: a line each, with the role that owns what lies in it."""
    lines = (bed / "copies").read_text().splitlines() if (bed / "copies").exists() else []
    return [l.split()[0] for l in lines if l.endswith(owner)]

class Fail(Exception):
    def __init__(self, code, detail=None):
        super().__init__(code)
        self.code, self.detail = code, detail

def run_dir():
    return str(bed / "run")

def pg_dir():
    return str(bed / "pg")

def private_dumps_dir():
    return str(bed / "pg" / "dumps-academy")

def psql(sql, db="postgres", timeout=0):
    with open(bed / "log", "a") as fh:
        fh.write("psql " + db + ": " + sql)
    if (bed / "server-down").exists():
        raise Fail("psql_failed", "container is not running")
    if "pg_stat_activity" in sql and "xact_start" not in sql:
        return (bed / "connected").read_text() if (bed / "connected").exists() else "0\n"
    if "pg_stat_activity" in sql:
        return (bed / "transactions").read_text() if (bed / "transactions").exists() else "0\n"
    if "FROM pg_namespace" in sql:
        return "%d\n" % base.exists()
    if "action_id FROM" in sql:
        return "".join(r[0] + "\n" for r in sqlite3.connect(base).execute("SELECT action_id FROM action_log"))
    if "LIKE 'rehearse" in sql:
        return "".join(n + "\n" for n in copies())
    if "FROM pg_shdepend" in sql:
        return "".join(n + "\n" for n in sorted([PRIVATE_DB] * made.exists() + copies(PRIVATE_ROLE)))
    if "FROM pg_database" in sql:
        return "%d\n" % made.exists()
    if sql.startswith("DROP SCHEMA"):
        base.unlink()
    if sql.startswith("DROP DATABASE"):
        if (bed / "sessions").exists():
            raise Fail("psql_failed", "database is being accessed by other users")
        made.unlink()
        base.unlink(missing_ok=True)
    if sql.startswith("DROP ROLE"):
        # As the server: a role that owns something in any database stays.
        if made.exists() or copies(PRIVATE_ROLE):
            raise Fail("psql_failed", "ERROR:  role cannot be dropped because some objects depend on it")
        role.unlink(missing_ok=True)
    return ""

if __name__ == "__main__":
    verb = sys.argv[1]
    with open(bed / "log", "a") as fh:
        fh.write("ap-pg " + " ".join(sys.argv[1:]) + "\n")
    out = {"ok": True, "verb": verb}
    if verb == "private-create":
        out["changed"] = [] if made.exists() else ["database"]
        made.write_text("")
        role.write_text("")
    if verb == "scratch-drop" and (bed / "copies").exists():
        left = [l for l in (bed / "copies").read_text().splitlines(True) if l.split()[0] != sys.argv[2]]
        (bed / "copies").write_text("".join(left))
    if verb == "private-check":
        out.update(role_enters=["academy"], wrong=[])
        if (bed / "door-open").exists():
            out.update(ok=False, wrong=["engine_enters"])
    if verb == "dump-private":
        d = Path(private_dumps_dir())
        d.mkdir(parents=True, exist_ok=True)
        f = d / time.strftime("ap-pg-academy-%Y%m%dT%H%M%SZ.dump", time.gmtime())
        f.write_bytes(base.read_bytes())
        out.update(file=str(f), databases=["academy"], bytes=f.stat().st_size)
        if (bed / "dump-fails").exists():
            out = {"ok": False, "verb": verb, "error": "low_disk"}
    if verb == "restore":
        out["relations"] = 6
    print(json.dumps(out))
    sys.exit(0 if out["ok"] else 1)
'''.replace("PYTHON", sys.executable, 1)

# Fake ap-pupil-terms / ap-live-copy implementing --check-store with bed flags for failure modes.
FAKE_READER = r'''#!PYTHON
import json, os, sqlite3, sys
from pathlib import Path
me, argv = os.path.basename(sys.argv[0]), sys.argv[1:]
bed = Path(os.environ["BED"])
with open(bed / "log", "a") as fh:
    fh.write(" ".join([me, *argv]) + "\n")

def flag(name):
    p = bed / name
    if not p.exists():
        return False
    n = p.read_text().strip()
    if n:
        p.unlink() if n == "1" else p.write_text(str(int(n) - 1))
    return True

def say(value, code=0):
    print(json.dumps(value, separators=(",", ":")))
    sys.exit(code)

if flag(f"{me}-old") or len(argv) != 3 or argv[0] != "--check-store" or argv[1] != "--academy-db":
    print("usage: SECRET_USAGE_DETAIL", file=sys.stderr)
    sys.exit(2)
if flag(f"{me}-fail"):
    print("SECRET_STDERR_DETAIL", file=sys.stderr)
    say({"ok": False, "error": {"code": "store_unreadable"}}, 1)
if flag(f"{me}-bad-json"):
    print("SECRET_RAW_STDOUT")
    sys.exit(0)
store_path = Path(argv[2])
marker = (store_path.parent / "backend.json").exists()
if marker and flag(f"{me}-after-fail"):
    print("SECRET_STDERR_DETAIL", file=sys.stderr)
    say({"ok": False, "error": {"code": "store_unreadable"}}, 1)
store = "sqlite" if marker and flag(f"{me}-after-sqlite") else ("postgresql" if marker else "sqlite")
if flag(f"{me}-pg"):
    store = "postgresql"
db = bed / "database.sqlite" if (store == "postgresql" and (bed / "database.sqlite").exists()) else store_path
c = sqlite3.connect(db)
pupils = c.execute("SELECT count(DISTINCT action_id) FROM action_log").fetchone()[0]
c.close()
if marker and flag(f"{me}-after-plus"):
    pupils += 1
if marker and flag(f"{me}-after-fewer"):
    pupils = max(0, pupils - 1)
if flag(f"{me}-differ") or (marker and flag(f"{me}-after-differ")):
    pupils += 1
if flag(f"{me}-extra"):
    print(json.dumps({"ok": True, "store": store, "pupils": pupils}, separators=(",", ":")))
    print("SECRET_EXTRA_LINE")
    sys.exit(0)
say({"ok": True, "store": store, "pupils": pupils})
'''.replace("PYTHON", sys.executable, 1)

# The script, killed (SIGKILL: no way back runs) just before or after its `put` or `remove` of the file of a name.
KILLED = r'''
import importlib.machinery, importlib.util, os, signal, sys
script, when, function, name, *argv = sys.argv[1:]
loader = importlib.machinery.SourceFileLoader("ap_academy_move", script)
move = importlib.util.module_from_spec(importlib.util.spec_from_loader("ap_academy_move", loader))
loader.exec_module(move)
real = getattr(move, function)
def cut(path, *rest):
    here = os.path.basename(path) == name
    if here and when == "before":
        os.kill(os.getpid(), signal.SIGKILL)
    real(path, *rest)
    if here:
        os.kill(os.getpid(), signal.SIGKILL)
setattr(move, function, cut)
sys.exit(move.main(argv))
'''

# The part of `back --everything` behind the backup, killed just before the effect of a number, counted from 0.
KILLED_DROP = r'''
import importlib.machinery, importlib.util, os, signal, sys
script, at, backup = sys.argv[1], int(sys.argv[2]), sys.argv[3]
loader = importlib.machinery.SourceFileLoader("ap_academy_move", script)
move = importlib.util.module_from_spec(importlib.util.spec_from_loader("ap_academy_move", loader))
loader.exec_module(move)
done = 0
def counted(holder, function, is_effect):
    real = getattr(holder, function)
    def effect(*args, **kw):
        global done
        if is_effect(args):
            if done == at:
                os.kill(os.getpid(), signal.SIGKILL)
            done += 1
        return real(*args, **kw)
    setattr(holder, function, effect)
counted(move.Move, "pg_sql", lambda a: a[1].startswith("DROP"))
counted(move.Move, "ap_pg", lambda a: a[1] == "scratch-drop")
counted(move, "put", lambda a: True)
counted(move, "remove", lambda a: True)
move.emit = lambda obj: None
move.Move().remove_the_rest(backup)
print(done)
'''


class Bed(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.bed = Path(tmp.name).resolve()
        for d in ("bin", "clone/scripts", "installed", "state", "store/backup", "keep", "run", "pg"):
            (self.bed / d).mkdir(parents=True)
        for name in ("ont", "ont-pg-corpus", "systemctl"):
            self.program(self.bed / "bin" / name, FAKE)
        scripts = self.bed / "clone" / "scripts"
        for name in ("ap-academy-move", "backup-store.sh"):
            shutil.copy(ROOT / "scripts" / name, scripts / name)
        self.program(scripts / "ap-pg", FAKE_AP_PG)
        for name in ("ap-pupil-terms", "ap-live-copy"):
            self.program(scripts / name, FAKE_READER)
        self.program(scripts / "ap-academy-rehearse", "import json, os, sys\n"
                     "ok = not os.path.exists(os.environ['BED'] + '/rehearsal-fails')\n"
                     "assert os.environ['AP_REHEARSE_BACKUP_DIR'].endswith('/store/backup')\n"
                     "print(json.dumps({'ok': ok, 'stand_still_ms': 1, 'error': None if ok else {'step': 'compare'}}))\n"
                     "sys.exit(0 if ok else 2)\n")
        self.program(self.bed / "installed" / "backup-store.sh", (ROOT / "scripts" / "backup-store.sh").read_text()
                     + "# the older one\n")
        self.older = (self.bed / "installed" / "backup-store.sh").read_bytes()
        self.store, self.live = self.bed / "store", self.bed / "store" / "academy_memory.sqlite"
        for name in ("academy_memory", "academy_read"):
            with contextlib.closing(sqlite3.connect(self.store / f"{name}.sqlite")) as c:
                c.executescript("PRAGMA journal_mode=WAL; CREATE TABLE action_log(seq INTEGER PRIMARY KEY, action_id TEXT);"
                                + "".join(f"CREATE TABLE {t}(n INTEGER);" for t in TABLES if t != "action_log"))
        (self.store / "roles.json").write_text(json.dumps({"principals": {f"uid:{os.getuid()}": ["academy"]}}))
        (self.store / "roles.json").chmod(0o600)
        (self.bed / "timer").write_text("")
        (self.bed / "config.json").write_text(json.dumps({"store": str(self.store), "state": str(self.bed / "state")}))
        self.env = {"PATH": f"{self.bed / 'bin'}:/usr/local/bin:/usr/bin:/bin", "BED": str(self.bed), "HOME": str(self.bed),
                    "AP_MOVE_CONFIG": str(self.bed / "config.json"), "AP_MOVE_DIR": str(self.bed / "keep"),
                    "AP_MOVE_SCRIPT": str(self.bed / "installed" / "backup-store.sh"),
                    "AP_MOVE_TOOL": str(scripts / "ap-pg"), "AP_MOVE_WAIT": "20", "AP_PG_DIR": str(self.bed / "pg")}
        (self.bed / "log").touch()
        self.assertTrue(self.act("before"))

    @staticmethod
    def program(path, text):
        path.write_text(text)
        path.chmod(0o755)

    def flag(self, name, value=""):
        (self.bed / name).write_text(value)

    def act(self, key):
        """What the engine does with an action: refused while frozen, else into the store that the marker names."""
        if (self.store / "freeze.json").exists():
            return False
        path = self.bed / "database.sqlite" if self.marked() else self.live
        with contextlib.closing(sqlite3.connect(path)) as c:
            c.execute("INSERT INTO action_log(action_id) VALUES (?)", (key,))
            c.commit()
        return True

    def marked(self):
        return (self.store / "backend.json").exists()

    def held(self, path=None):
        with contextlib.closing(sqlite3.connect(path or (self.bed / "database.sqlite" if self.marked() else self.live))) as c:
            return [r[0] for r in c.execute("SELECT action_id FROM action_log ORDER BY seq")]

    def move(self, *args, **env):
        cp = subprocess.run([sys.executable, "-I", "-B", str(self.bed / "clone" / "scripts" / "ap-academy-move"), *args],
                            capture_output=True, text=True, timeout=120, env={**self.env, **env})
        lines = [json.loads(l) for l in cp.stdout.splitlines()]
        self.assertEqual("", cp.stderr if args else "")
        return cp.returncode, lines[-1] if lines else {}, {l["step"]: l for l in lines[:-1]}

    def log(self):
        return (self.bed / "log").read_text().splitlines()

    def moved(self):
        code, last, steps = self.move("install")
        self.assertEqual((code, last), (0, {"ok": True, "verb": "install", "store": "postgresql", "frozen": False}), steps)
        return steps

    def loaded(self):
        """The script as a module, for what happens between two of its lines. Its signal handlers are taken back."""
        loader = importlib.machinery.SourceFileLoader("ap_academy_move",
                                                      str(self.bed / "clone" / "scripts" / "ap-academy-move"))
        script = importlib.util.module_from_spec(importlib.util.spec_from_loader("ap_academy_move", loader))
        for s in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
            self.addCleanup(signal.signal, s, signal.getsignal(s))
        loader.exec_module(script)
        return script

    def cut(self, when, function, name, *args):
        cp = subprocess.run([sys.executable, "-I", "-B", "-c", KILLED,
                             str(self.bed / "clone" / "scripts" / "ap-academy-move"), when, function, name, *args],
                            capture_output=True, text=True, timeout=120, env=self.env)
        self.assertEqual((cp.returncode, self.frozen(), (self.bed / "timer").exists()), (-signal.SIGKILL, True, False),
                         (cp.stdout, cp.stderr))
        self.assertFalse(self.act("while-frozen"))

    def frozen(self):
        return (self.store / "freeze.json").exists()

    def late_one(self):
        pid = int((self.bed / "late.pid").read_text())
        os.kill(pid, signal.SIGKILL)
        return pid

    @contextlib.contextmanager
    def engine(self):
        """An engine that was started on the store and has no file of it open: it may have found PostgreSQL."""
        program = self.bed / "engine" / "ont"
        program.parent.mkdir(exist_ok=True)
        shutil.copy(shutil.which("bash"), program)
        old = subprocess.Popen([str(program), "-c", "echo; read _"], env={"INVENTED_STORE": str(self.store)},
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        old.stdout.read(1)
        try:
            yield old
        finally:
            old.communicate(b"\n")

    def stays_frozen(self, args, cause, first=None, store="sqlite"):
        """The verb stops and leaves the freeze, for somebody still has the other store; the answer names who and `lift`."""
        code, last, steps = self.move(*args, AP_MOVE_WAIT="1")
        error = last.get("error", {})
        self.assertEqual((code, error.get("code"), last["store"], last["frozen"]), (1, "freeze_stays", store, True), (last, steps))
        self.assertTrue(error["detail"].startswith(f"{cause}: "), error)
        self.assertIn("ap-academy-move lift", error["detail"])
        self.assertEqual(error["after"], first or cause)
        self.assertTrue((self.bed / "timer").exists())
        self.assertFalse(self.act("into-the-wrong-store"))
        return steps

    def stopped(self, args, error, store="sqlite", **env):
        """The verb stops with `error`, and leaves a store that takes writes and a timer that runs."""
        code, last, steps = self.move(*args, **env)
        self.assertEqual((code, last.get("error", {}).get("code"), last["store"], last["frozen"]), (1, error, store, False),
                         (last, steps))
        self.assertTrue((self.bed / "timer").exists())
        self.assertTrue(self.act("after-the-stop"))
        return last, steps


class Install(Bed):
    def test_the_whole_way_there_moves_every_action_and_the_timer_runs_again(self):
        steps = self.moved()
        self.assertEqual(list(steps), ["preflight", "names", "script", "database", "rehearsal", "quiet", "freeze", "backup",
                                       "compare", "copy", "cache", "marker", "lift", "indexes", "dump", "timer"])
        self.assertEqual(steps["names"]["store"], "sqlite")
        self.assertEqual(steps["names"]["pupils"], 1)
        self.assertEqual(steps["marker"]["pupils"], 1)
        for name in ("ap-pupil-terms", "ap-live-copy"):
            calls = [l for l in self.log() if l.startswith(f"{name} ")]
            self.assertEqual(len(calls), 2, (name, calls))
        self.assertEqual(self.held(), ["before"])
        self.assertGreater(steps["backup"]["at"], steps["freeze"]["at"], "whole seconds: the same one proves nothing")
        self.assertGreater(steps["dump"]["at"], steps["backup"]["at"])
        self.assertTrue((self.bed / "timer").exists())
        self.assertTrue((self.bed / "store-read" / "academy_read.sqlite").exists())
        self.assertFalse((self.bed / "store-read" / "backend.json").exists())
        # A host that is being recovered gets the marker by hand, from the runbook.
        written = re.search(r"```json\n(\{\"backend\".*?)\n```", (ROOT / "docs/runbooks/ap-pg.md").read_text())
        self.assertEqual({**json.loads((self.store / "backend.json").read_text()), "socket_dir": "/run/ap-pg/socket"},
                         json.loads(written.group(1)))
        self.assertEqual((self.bed / "keep" / "backup-store.sh.before").read_bytes(), self.older)
        self.assertEqual((self.bed / "installed" / "backup-store.sh").read_bytes(),
                         (ROOT / "scripts" / "backup-store.sh").read_bytes())
        self.assertFalse((self.bed / "keep" / "copy").exists(), "no copy of the store is left behind")
        self.assertTrue(any(l.startswith("ap-pg scratch-drop rehearse_first_") for l in self.log()))

    def test_until_rehearsal_touches_neither_the_store_nor_the_timer(self):
        before = self.live.read_bytes()
        code, last, steps = self.move("install", "--until", "rehearsal")
        self.assertEqual((code, last["store"], list(steps)[-1]), (0, "sqlite", "rehearsal"))
        self.assertEqual(self.live.read_bytes(), before)
        self.assertFalse(any(l.startswith("systemctl") for l in self.log()))

    # The finding: a run that began before the freeze still holds the lock.
    def test_a_start_that_was_busy_is_no_backup_and_the_file_of_the_earlier_run_is_not_taken(self):
        subprocess.run([str(self.bed / "bin" / "systemctl"), "start", "ont-backup-academy.service"], env=self.env, check=True)
        self.act("acknowledged-after-that-run")
        self.flag("by-hand", "1")
        steps = self.moved()
        self.assertIn("backup: busy", (self.bed / "service.log").read_text())
        self.assertEqual(self.held(), ["before", "acknowledged-after-that-run"])
        self.assertGreater(steps["backup"]["at"], steps["freeze"]["at"])

    def test_a_backup_that_never_becomes_later_than_the_freeze_stops_and_unfreezes(self):
        self.program(self.bed / "clone" / "scripts" / "backup-store.sh", "#!/bin/sh\necho 'backup: busy'\n")
        (self.bed / "state" / "last.json").write_text(json.dumps({"at": "2026-11-01T00:00:00Z", "code": None}))
        last, _ = self.stopped(["install"], "backup_not_proven")
        self.assertIn("2026-11-01T00:00:00Z", last["error"]["detail"])

    def test_the_file_is_the_one_the_record_names_and_not_the_last_by_name(self):
        decoy = self.store / "backup" / "academy_memory-20991231T235959Z.sqlite"
        shutil.copy(self.live, decoy)
        self.act("later-than-the-decoy")
        steps = self.moved()
        self.assertNotEqual(steps["backup"]["file"], decoy.name)
        self.assertEqual(self.held(), ["before", "later-than-the-decoy"])

    def test_it_waits_for_a_running_service_before_it_freezes(self):
        self.flag("service-runs", "3")
        self.moved()
        lines = self.log()
        asked = [i for i, l in enumerate(lines) if l == "systemctl is-active ont-backup-academy.service"]
        self.assertEqual(len(asked), 4)
        self.assertLess(lines.index("systemctl stop ont-backup-academy.timer"), asked[0])
        self.assertLess(asked[-1], lines.index("systemctl start ont-backup-academy.service"))

    def test_a_service_that_does_not_end_stops_it_before_the_freeze(self):
        self.flag("service-runs")
        _, steps = self.stopped(["install"], "backup_runs", AP_MOVE_WAIT="1")
        self.assertNotIn("freeze", steps)

    def test_a_run_by_hand_that_holds_the_lock_stops_it_before_the_freeze(self):
        hand = subprocess.Popen(["flock", str(self.bed / "state" / "lock"), "sleep", "30"])
        self.addCleanup(hand.wait)
        self.addCleanup(hand.kill)
        while subprocess.run(["flock", "-n", str(self.bed / "state" / "lock"), "true"]).returncode == 0:
            time.sleep(0.02)
        _, steps = self.stopped(["install"], "backup_runs", AP_MOVE_WAIT="1")
        self.assertNotIn("freeze", steps)

    def test_a_failed_backup_a_failed_remote_and_a_lost_row_each_stop_it(self):
        self.flag("backup-fails", "1")
        self.stopped(["install"], "backup_failed")
        (self.bed / "config.json").write_text(json.dumps({"store": str(self.store), "state": str(self.bed / "state"),
                                                          "remote": "nowhere:x"}))
        last, _ = self.stopped(["install"], "backup_failed")
        self.assertIn("recipient_missing", last["error"]["detail"])
        (self.bed / "config.json").write_text(json.dumps({"store": str(self.store), "state": str(self.bed / "state")}))
        self.flag("backup-loses-a-row", "1")
        last, _ = self.stopped(["install"], "backup_differs")
        self.assertIn("action_log", last["error"]["detail"])
        self.assertEqual(self.moved()["compare"]["rows"]["action_log"], 4)

    def test_a_process_that_has_the_store_open_or_an_engine_started_on_it_stops_it(self):
        with open(self.live, "rb"):
            last, _ = self.stopped(["install"], "store_in_use", AP_MOVE_WAIT="1")
        self.assertIn(f"({os.getpid()})", last["error"]["detail"])
        engine = self.bed / "engine" / "ont"
        engine.parent.mkdir()
        # A shell that waits in a builtin: `sleep` may be one program of many, which runs under its own name only.
        shutil.copy(shutil.which("bash"), engine)
        for env, stops in (({"INVENTED_STORE": str(self.store)}, True), ({"INVENTED_STORE": f"{self.store}-read"}, False)):
            old = subprocess.Popen([str(engine), "-c", "echo; read _"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
            old.stdout.read(1)
            try:
                if stops:
                    last, _ = self.stopped(["install"], "store_in_use", AP_MOVE_WAIT="1")
                    self.assertIn(f"ont ({old.pid})", last["error"]["detail"])
                else:
                    self.moved()
            finally:
                old.communicate(b"\n")

    def test_who_opened_the_old_store_after_the_last_look_stops_the_move_before_the_lift(self):
        self.flag("opened-late", "1")
        last, steps = self.stopped(["install"], "store_in_use", AP_MOVE_WAIT="1")
        self.assertIn(f"sleep ({self.late_one()})", last["error"]["detail"])
        self.assertEqual((steps["lift"]["ok"], steps["return"]["store"]), (False, "sqlite"))
        self.assertEqual(self.held(), ["before", "after-the-stop"])
        # The same on the way that goes on after a kill between the marker and the lift.
        self.flag("kill-at-read", "1")
        self.assertEqual(self.move("install")[0], -signal.SIGKILL)
        self.flag("opened-late", "1")
        self.stopped(["install"], "store_in_use", AP_MOVE_WAIT="1")
        self.late_one()
        self.moved()
        self.assertEqual(self.held(), ["before", "after-the-stop", "after-the-stop"], "the way back lost nothing")

    def test_an_engine_started_before_the_marker_stops_the_move_and_one_started_after_it_does_not(self):
        engine = self.bed / "engine" / "ont"
        engine.parent.mkdir()
        shutil.copy(shutil.which("bash"), engine)
        for early in (True, False):
            with self.subTest(early=early), mock.patch.dict(os.environ, {**self.env, "AP_MOVE_WAIT": "1"}, clear=True):
                script, running = self.loaded(), []
                put, roster = script.put, script.Move.roster

                def start():
                    running.append(subprocess.Popen([str(engine), "-c", "echo; read _"], stdin=subprocess.PIPE,
                                                    stdout=subprocess.PIPE, env={"INVENTED_STORE": str(self.store)}))
                    running[-1].stdout.read(1)

                def before(path, *rest):
                    if early and path == str(self.store / "backend.json"):
                        start()
                        time.sleep(0.05)  # the kernel counts the start of a process in hundredths of a second
                    put(path, *rest)

                def after(move, store):
                    if not early and store == str(self.store):
                        time.sleep(0.05)
                        start()
                    return roster(move, store)

                with mock.patch.object(script, "put", before), mock.patch.object(script.Move, "roster", after), \
                        mock.patch.object(script, "emit", lambda obj: None):
                    try:
                        if early:
                            with self.assertRaises(script.Stop) as ctx:
                                script.Move().install(False)
                            self.assertEqual(ctx.exception.code, "store_in_use")
                            self.assertIn(f"ont ({running[0].pid})", ctx.exception.detail)
                        else:
                            script.Move().install(False)
                    finally:
                        for old in running:
                            old.communicate(b"\n")
                self.assertEqual((len(running), self.marked(), (self.store / "freeze.json").exists()), (1, not early, False))

    def test_until_rehearsal_is_refused_once_the_marker_is_set_and_changes_nothing(self):
        self.flag("kill-at-read", "1")
        self.assertEqual(self.move("install")[0], -signal.SIGKILL)
        code, last, steps = self.move("install", "--until", "rehearsal")
        self.assertEqual((code, last["error"]["code"], last["store"], last["frozen"], list(steps)),
                         (1, "marker_set", "postgresql", True, ["preflight"]))
        self.moved()
        code, last, steps = self.move("install", "--until", "rehearsal")
        self.assertEqual((code, last["error"]["code"], last["frozen"], list(steps)), (1, "marker_set", False, ["preflight"]))

    def test_a_copy_a_read_or_a_door_that_is_wrong_leaves_the_store_on_sqlite(self):
        for flag, error in (("copy-differs", "sync_failed"), ("read-fails", "read_failed"), ("read-differs", "read_differs")):
            with self.subTest(flag):
                self.flag(flag, "1")
                self.stopped(["install"], error)
        for flag, error in (("door-open", "ap_pg_failed"), ("rehearsal-fails", "rehearsal_failed")):
            with self.subTest(flag):
                self.flag(flag)
                _, steps = self.stopped(["install"], error)
                self.assertNotIn("quiet", steps)
                (self.bed / flag).unlink()

    def test_a_row_of_the_cache_domain_that_would_lose_its_backup_stops_it(self):
        with contextlib.closing(sqlite3.connect(self.store / "academy_read.sqlite")) as c:
            c.execute("INSERT INTO heads VALUES (1)")
            c.commit()
        last, _ = self.stopped(["install"], "cache_holds_rows")
        self.assertIn("{'heads': 1}", last["error"]["detail"])

    def test_an_old_engine_or_another_ap_pg_in_the_checkout_stops_it_before_anything(self):
        self.flag("old-engine")
        _, steps = self.stopped(["install"], "engine_old")
        self.assertEqual(list(steps), ["preflight"])
        (self.bed / "old-engine").unlink()
        self.program(self.bed / "other-ap-pg", FAKE_AP_PG + "\n")
        self.stopped(["install"], "tool_differs", AP_MOVE_TOOL=str(self.bed / "other-ap-pg"))
        self.assertEqual((self.bed / "installed" / "backup-store.sh").read_bytes(), self.older)

    def test_a_marker_or_a_freeze_of_somebody_else_is_left_as_it_is(self):
        for name, text, error in (("backend.json", '{"backend":"sqlite"}', "marker_foreign"),
                                  ("freeze.json", '{"reason":"cutover"}', "freeze_foreign"), ("freeze.json", "{}", "freeze_foreign")):
            (self.store / name).write_text(text)
            for args in (["install"], ["back"], ["back", "--everything"]):
                code, last, steps = self.move(*args)
                self.assertEqual((code, last["error"]["code"], list(steps)), (1, error, ["preflight"]))
            self.assertEqual((self.store / name).read_text(), text)
            (self.store / name).unlink()

    def test_two_at_once_are_refused(self):
        held = subprocess.Popen(["flock", str(self.bed / "keep" / "lock"), "sleep", "30"])
        self.addCleanup(held.wait)
        self.addCleanup(held.kill)
        while subprocess.run(["flock", "-n", str(self.bed / "keep" / "lock"), "true"]).returncode == 0:
            time.sleep(0.02)
        self.stopped(["install"], "already_running")

    # Again after a stop.
    def test_a_kill_while_frozen_is_mended_by_the_next_run_before_and_after_the_marker(self):
        (self.store / "freeze.json").write_text('{"reason":"ap-academy-move","for":"install"}')
        (self.bed / "timer").unlink()
        self.moved()
        self.act("on-postgresql")
        self.assertEqual(self.held(), ["before", "on-postgresql"])

        self.setUp()
        self.flag("kill-at-read", "1")
        code, last, steps = self.move("install")
        self.assertEqual((code, self.marked(), (self.store / "freeze.json").exists()), (-signal.SIGKILL, True, True), steps)
        self.assertFalse(self.act("while-frozen"))
        self.assertFalse((self.bed / "timer").exists())
        steps = self.moved()
        self.assertNotIn("copy", steps, "the marker stands: the copy is not made a second time")
        self.assertTrue((self.bed / "timer").exists())

    def test_a_dump_that_fails_after_the_lift_leaves_postgresql_and_the_next_run_ends_it(self):
        self.flag("dump-fails")
        self.stopped(["install"], "backup_failed", store="postgresql")
        (self.bed / "dump-fails").unlink()
        steps = self.moved()
        self.assertEqual(list(steps), ["preflight", "indexes", "dump", "timer"])
        self.assertEqual(self.held(), ["before", "after-the-stop"], "an install on PostgreSQL never copies again")

    def test_a_signal_while_frozen_puts_the_store_back(self):
        self.flag("service-runs", "")
        proc = subprocess.Popen([sys.executable, "-I", "-B", str(self.bed / "clone" / "scripts" / "ap-academy-move"), "install"],
                                stdout=subprocess.PIPE, text=True, env=self.env)
        deadline = time.monotonic() + 60
        while "systemctl stop ont-backup-academy.timer" not in "\n".join(self.log()) and time.monotonic() < deadline:
            time.sleep(0.05)
        (self.bed / "service-runs").unlink()
        self.flag("service-runs", "1")
        while not (self.store / "freeze.json").exists() and time.monotonic() < deadline:
            time.sleep(0.005)
        proc.terminate()
        out = [json.loads(l) for l in proc.communicate(timeout=60)[0].splitlines()]
        self.assertEqual((proc.returncode, out[-1]["error"]["code"], out[-1]["store"], out[-1]["frozen"]),
                         (1, "signal", "sqlite", False), out)
        self.assertTrue((self.bed / "timer").exists())

    def test_a_signal_while_a_reader_is_asked_ends_with_signal_before_the_freeze(self):
        ready = self.bed / "reader-started"
        self.program(self.bed / "clone" / "scripts" / "ap-pupil-terms",
                     f"import pathlib, time\npathlib.Path({str(ready)!r}).write_text('')\ntime.sleep(60)\n")
        proc = subprocess.Popen([sys.executable, "-I", "-B", str(self.bed / "clone" / "scripts" / "ap-academy-move"),
                                 "install"], stdout=subprocess.PIPE, text=True, env=self.env)
        deadline = time.monotonic() + 20
        while not ready.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        try:
            self.assertTrue(ready.exists(), "reader did not start")
        finally:
            proc.terminate()
        out = [json.loads(l) for l in proc.communicate(timeout=20)[0].splitlines()]
        self.assertEqual((proc.returncode, out[-1]["error"]["code"], out[-1]["store"], out[-1]["frozen"]),
                         (1, "signal", "sqlite", False), out)
        self.assertEqual([l["step"] for l in out[:-1]], ["preflight", "names"])
        self.assertEqual(out[-2]["error"], "signal")
        self.assertFalse(self.frozen())
        self.assertTrue((self.bed / "timer").exists())

    def test_a_failure_after_the_freeze_is_gone_never_moves_the_store_again(self):
        """The freeze is lifted, somebody writes, and only then the step fails (its line cannot be printed): the action
        lies where the marker points, so the marker stays, there and on the way back."""
        def cut(obj):
            if obj.get("step") == "lift":
                self.assertTrue(self.act(f"just-after-the-lift-{self.marked()}"))
                raise BrokenPipeError

        with mock.patch.dict(os.environ, self.env, clear=True):
            script = self.loaded()
            with mock.patch.object(script, "emit", cut):
                for verb, on_postgresql in ((lambda m: m.install(False), True), (lambda m: m.back(False), False)):
                    with self.assertRaises(BrokenPipeError):
                        verb(script.Move())
                    self.assertEqual((self.marked(), (self.store / "freeze.json").exists()), (on_postgresql, False))
                    self.assertIn(f"just-after-the-lift-{on_postgresql}", self.held())
                    self.assertTrue((self.bed / "timer").exists())
        self.assertIn("just-after-the-lift-True", self.held(), "what PostgreSQL took came back")

    def test_a_timer_that_does_not_start_is_a_failure_and_does_not_hide_the_first_one(self):
        self.flag("timer-broken")
        self.flag("copy-differs", "1")
        code, last, _ = self.move("install")
        self.assertEqual((code, last["error"]["code"], last["error"]["after"]), (1, "timer_stopped", "sync_failed"))

    def test_names_refuses_before_the_freeze_and_uses_the_readers_beside_the_tool(self):
        scripts = self.bed / "clone" / "scripts"
        # Move the tool and working readers to a separate checkout dir while removing readers beside ap-academy-move.
        other = self.bed / "host-checkout" / "scripts"
        other.mkdir(parents=True)
        shutil.copy2(scripts / "ap-pg", other / "ap-pg")
        for name in ("ap-pupil-terms", "ap-live-copy"):
            shutil.copy2(scripts / name, other / name)
            (scripts / name).unlink()
        code, last, steps = self.move("install", "--until", "rehearsal", AP_MOVE_TOOL=str(other / "ap-pg"))
        self.assertEqual((code, last["store"], steps["names"]["ok"]), (0, "sqlite", True), (last, steps))
        (self.bed / "database-made").unlink(missing_ok=True)
        (self.bed / "role-made").unlink(missing_ok=True)
        # Missing reader beside AP_MOVE_TOOL fails even if a reader exists beside ap-academy-move.
        for name in ("ap-pupil-terms", "ap-live-copy"):
            self.program(scripts / name, FAKE_READER)
        (other / "ap-live-copy").unlink()
        last, steps = self.stopped(["install"], "names_unread", AP_MOVE_TOOL=str(other / "ap-pg"))
        self.assertEqual((list(steps), self.marked(), (self.bed / "database-made").exists()),
                         (["preflight", "names"], False, False))
        self.assertEqual(last["error"]["detail"], "ap-live-copy: no answer")
        # ok:false, unknown option, bad JSON, extra line, wrong store, and mismatched counts before freeze.
        cases = (
            ("ap-pupil-terms-fail", "ap-pupil-terms: store_unreadable"),
            ("ap-live-copy-old", "ap-live-copy: no answer"),
            ("ap-pupil-terms-bad-json", "ap-pupil-terms: no answer"),
            ("ap-live-copy-extra", "ap-live-copy: no answer"),
            ("ap-pupil-terms-pg", "ap-pupil-terms: store is postgresql, expected sqlite"),
            ("ap-live-copy-differ", "ap-live-copy: 2 != 1"),
        )
        for flag_name, expected_detail in cases:
            with self.subTest(flag_name):
                self.setUp()
                self.flag(flag_name, "1")
                last, steps = self.stopped(["install"], "names_unread")
                self.assertEqual((list(steps), self.marked(), self.frozen(), (self.bed / "database-made").exists()),
                                 (["preflight", "names"], False, False, False))
                self.assertEqual(last["error"]["detail"], expected_detail)
                self.assertNotIn("SECRET_", json.dumps(last))
        # Also checked with --until rehearsal.
        self.setUp()
        self.flag("ap-live-copy-fail", "1")
        last, steps = self.stopped(["install", "--until", "rehearsal"], "names_unread")
        self.assertEqual((list(steps), last["error"]["detail"], (self.bed / "database-made").exists()),
                         (["preflight", "names"], "ap-live-copy: store_unreadable", False))

    def test_names_failure_after_the_marker_returns_the_store_to_sqlite(self):
        cases = (
            ("ap-pupil-terms-after-sqlite", "names_unread", "ap-pupil-terms: store is sqlite, expected postgresql"),
            ("ap-live-copy-after-fail", "names_unread", "ap-live-copy: store_unreadable"),
            ("ap-pupil-terms-after-differ", "names_differ", "ap-live-copy: 1 != 2"),
        )
        for flag_name, expected_code, expected_detail in cases:
            with self.subTest(flag_name):
                self.setUp()
                self.flag(flag_name, "1")
                last, steps = self.stopped(["install"], expected_code)
                self.assertEqual((self.marked(), self.frozen(), steps["marker"]["ok"], steps["return"]["store"]),
                                 (False, False, False, "sqlite"))
                self.assertEqual(last["error"]["detail"], expected_detail)
                self.assertNotIn("SECRET_", json.dumps(last))
                self.assertEqual(self.held(), ["before", "after-the-stop"])

    def test_names_after_marker_allows_more_pupils_and_rejects_fewer_or_mismatch(self):
        # One more pupil in both readers passes.
        self.flag("ap-pupil-terms-after-plus", "1")
        self.flag("ap-live-copy-after-plus", "1")
        steps = self.moved()
        self.assertEqual((steps["names"]["pupils"], steps["marker"]["pupils"]), (1, 2))

        # One fewer pupil in both readers stops and returns to SQLite.
        self.setUp()
        self.flag("ap-pupil-terms-after-fewer", "1")
        self.flag("ap-live-copy-after-fewer", "1")
        last, steps = self.stopped(["install"], "names_differ")
        self.assertEqual((self.marked(), self.frozen(), steps["marker"]["ok"], steps["return"]["store"]),
                         (False, False, False, "sqlite"))
        self.assertEqual(last["error"]["detail"], "ap-pupil-terms: 0 < 1")
        self.assertEqual(self.held(), ["before", "after-the-stop"])

        # Two different numbers (both >= before) stop and return to SQLite.
        self.setUp()
        self.flag("ap-pupil-terms-after-plus", "1")
        last, steps = self.stopped(["install"], "names_differ")
        self.assertEqual((self.marked(), self.frozen(), steps["marker"]["ok"], steps["return"]["store"]),
                         (False, False, False, "sqlite"))
        self.assertEqual(last["error"]["detail"], "ap-live-copy: 1 != 2")
        self.assertEqual(self.held(), ["before", "after-the-stop"])

    def test_killed_run_with_marker_requires_both_readers_to_agree(self):
        self.flag("kill-at-read", "1")
        self.assertEqual(self.move("install")[0], -signal.SIGKILL)
        self.assertTrue(self.marked() and self.frozen())
        self.flag("ap-live-copy-differ", "1")
        last, steps = self.stopped(["install"], "names_differ")
        self.assertEqual((self.marked(), self.frozen(), steps["marker"]["ok"], steps["return"]["store"]),
                         (False, False, False, "sqlite"))
        self.assertEqual(last["error"]["detail"], "ap-live-copy: 2 != 1")
        self.assertEqual(self.held(), ["before", "after-the-stop"])

    def test_back_and_lift_work_when_both_readers_refuse(self):
        self.moved()
        self.act("on-postgresql")
        self.flag("ap-pupil-terms-fail")
        self.flag("ap-live-copy-fail")
        (self.store / "freeze.json").write_text('{"reason":"ap-academy-move","for":"install"}')
        code, last, steps = self.move("lift")
        self.assertEqual((code, last), (0, {"ok": True, "verb": "lift", "store": "postgresql", "frozen": False}), steps)
        code, last, steps = self.move("status")
        self.assertEqual((code, last["store"]), (0, "postgresql"), steps)
        code, last, steps = self.move("back")
        self.assertEqual((code, last), (0, {"ok": True, "verb": "back", "store": "sqlite", "frozen": False}), steps)
        self.assertEqual(self.held(), ["before", "on-postgresql"])


class Back(Bed):
    def test_the_way_back_brings_every_action_since_the_move_and_keeps_the_older_file(self):
        self.moved()
        self.act("on-postgresql")
        code, last, steps = self.move("back")
        self.assertEqual((code, last), (0, {"ok": True, "verb": "back", "store": "sqlite", "frozen": False}), steps)
        self.assertEqual(list(steps), ["preflight", "quiet", "freeze", "export", "swap", "marker", "lift", "backup", "timer"])
        self.assertEqual(self.held(), ["before", "on-postgresql"])
        self.assertEqual(self.held(steps["swap"]["kept"]), ["before"])
        self.assertGreater(steps["backup"]["at"], steps["freeze"]["at"])
        self.assertTrue(self.act("home"))
        # And there again: the copy of the first move is an earlier state of this store, and is replaced.
        self.assertTrue(self.moved()["copy"]["earlier_copy_removed"])
        self.assertEqual(self.held(), ["before", "on-postgresql", "home"])

    def test_a_stop_on_the_way_back_leaves_postgresql_with_every_action(self):
        self.moved()
        self.act("on-postgresql")
        self.flag("export-differs", "1")
        self.stopped(["back"], "export_failed", store="postgresql")
        (self.bed / "transactions").write_text("1\n")
        self.stopped(["back"], "transaction_open", store="postgresql", AP_MOVE_WAIT="1")
        (self.bed / "transactions").unlink()
        self.assertEqual(self.held(), ["before", "on-postgresql", "after-the-stop", "after-the-stop"])

    def test_who_is_still_connected_to_the_database_stops_the_way_back_before_the_lift(self):
        self.moved()
        self.act("on-postgresql")
        self.flag("connected", "1\n")
        _, steps = self.stopped(["back"], "database_in_use", store="postgresql", AP_MOVE_WAIT="1")
        self.assertEqual((steps["lift"]["ok"], steps["return"]["store"]), (False, "postgresql"))
        (self.bed / "connected").unlink()
        self.assertEqual(self.move("back")[0], 0)
        self.assertEqual(self.held(), ["before", "on-postgresql", "after-the-stop"])

    def test_a_kill_on_the_way_back_is_ended_by_back_and_not_by_install(self):
        self.moved()
        self.act("on-postgresql")
        (self.store / "freeze.json").write_text('{"reason":"ap-academy-move","for":"back"}')
        code, last, _ = self.move("install")
        self.assertEqual((code, last["error"]["code"], last["frozen"]), (1, "way_back_begun", True))
        self.assertEqual(self.move("back")[0], 0)
        self.assertEqual(self.held(), ["before", "on-postgresql"])

    def test_the_way_back_works_when_the_old_file_is_gone(self):
        self.moved()
        self.live.unlink()
        self.assertEqual(self.move("back")[0], 0)
        self.assertEqual(self.held(), ["before"])

    def test_an_action_that_only_the_database_holds_is_never_dropped(self):
        self.moved()
        self.act("only-there")
        (self.store / "backend.json").unlink()  # by hand, without the way back
        self.stopped(["install"], "database_is_newer")
        self.stopped(["back", "--everything"], "database_is_newer")
        self.assertIn("only-there", self.held(self.bed / "database.sqlite"))

    def test_everything_drops_the_database_after_a_proven_backup_and_puts_the_script_back(self):
        self.moved()
        self.act("on-postgresql")
        (self.bed / "sessions").write_text("")
        self.stopped(["back", "--everything"], "psql_failed")
        self.assertTrue((self.bed / "database-made").exists())
        (self.bed / "sessions").unlink()
        for again in (False, True):
            code, last, steps = self.move("back", "--everything")
            self.assertEqual((code, last["store"], steps["drop"]["database"]), (0, "sqlite", not again), steps)
        self.assertLess(list(steps).index("backup"), list(steps).index("drop"))
        self.assertFalse((self.bed / "database-made").exists())
        self.assertEqual((self.bed / "installed" / "backup-store.sh").read_bytes(), self.older)
        self.assertEqual(self.held(), ["before", "on-postgresql", "after-the-stop"])


class Lift(Bed):
    """A cut verb leaves a freeze, and nobody is there to run it again."""

    def picture(self):
        """Every file of the bed and what it holds; the side files of SQLite come and go with a reader."""
        return {str(p.relative_to(self.bed)): p.read_bytes() for p in self.bed.rglob("*")
                if p.is_file() and p.name not in ("log", "lock") and not p.name.endswith(("-wal", "-shm"))}

    def lifts(self, store):
        """The freeze goes, the timer runs, and no other file is another one."""
        before = self.picture()
        code, last, steps = self.move("lift")
        self.assertEqual((code, last), (0, {"ok": True, "verb": "lift", "store": store, "frozen": False}), steps)
        self.assertEqual((list(steps), steps["whole"]["schema_version"]), (["whole", "timer", "lift"], 6))
        before.pop("store/freeze.json")
        self.assertEqual(self.picture(), {**before, "timer": b""})

    def stays(self, cause):
        """The freeze stays, and nothing at all is changed."""
        before = self.picture()
        code, last, steps = self.move("lift", AP_MOVE_WAIT="1")
        self.assertEqual((code, last["error"]["code"], last["frozen"], list(steps)), (1, "freeze_stays", True, ["whole"]), last)
        self.assertEqual(steps["whole"]["error"], cause)
        self.assertTrue(last["error"]["detail"].startswith(f"{cause}: "), last)
        self.assertEqual(self.picture(), before)
        return last["error"]["detail"]

    def ends(self, verb, store, *held):
        """The cut verb again, to its end, with a note that was written in between."""
        self.assertTrue(self.act("in-between"))
        code, last, steps = self.move("status")
        self.assertEqual((code, last["frozen"], steps["status"]["frozen_for"]), (0, False, None))
        code, last, steps = self.move(verb)
        self.assertEqual((code, last), (0, {"ok": True, "verb": verb, "store": store, "frozen": False}), steps)
        self.assertEqual(self.held(), [*held, "in-between"])
        self.assertTrue(self.act("after"))
        self.assertTrue((self.bed / "timer").exists())
        return steps

    def test_install_cut_before_the_marker_is_lifted_on_sqlite_and_then_begins_anew(self):
        self.cut("after", "put", "freeze.json", "install")
        self.lifts("sqlite")
        self.assertIn("copy", self.ends("install", "postgresql", "before"))

    def test_install_cut_between_marker_and_lift_is_lifted_on_postgresql_and_copies_nothing_again(self):
        self.cut("before", "remove", "freeze.json", "install")
        self.lifts("postgresql")
        self.assertEqual(list(self.ends("install", "postgresql", "before")), ["preflight", "indexes", "dump", "timer"])

    def test_back_cut_after_its_freeze_is_lifted_on_postgresql(self):
        self.moved()
        self.act("on-postgresql")
        self.cut("after", "put", "freeze.json", "back")
        self.lifts("postgresql")
        self.ends("back", "sqlite", "before", "on-postgresql")

    def test_back_cut_in_its_swap_is_lifted_on_postgresql_and_exports_again(self):
        for when in ("before", "after"):  # the export takes the place of the older file
            with self.subTest(when):
                self.setUp()
                self.moved()
                self.act("on-postgresql")
                self.cut(when, "put", "academy_memory.sqlite", "back")
                self.lifts("postgresql")
                self.ends("back", "sqlite", "before", "on-postgresql")

    def test_back_cut_after_the_marker_is_gone_is_lifted_on_sqlite(self):
        self.moved()
        self.act("on-postgresql")
        self.cut("after", "remove", "backend.json", "back")
        self.lifts("sqlite")
        self.assertNotIn("export", self.ends("back", "sqlite", "before", "on-postgresql"))

    def test_a_store_that_does_not_answer_stays_frozen_until_it_does(self):
        self.cut("before", "remove", "freeze.json", "install")
        for flag in ("describe-fails", "no-schema", "read-fails"):
            self.flag(flag)
            self.stays("read_failed")
            (self.bed / flag).unlink()
        self.lifts("postgresql")
        self.setUp()
        self.cut("after", "put", "freeze.json", "install")
        whole = self.live.read_bytes()
        self.live.write_bytes(b"cut short")
        self.stays("read_failed")
        self.live.write_bytes(whole)
        self.lifts("sqlite")

    def test_a_transaction_from_before_keeps_the_freeze_in_both_stores(self):
        self.cut("after", "put", "freeze.json", "install")
        # Of a process of its own: this one reads the file in `picture`, and closing it would drop its locks.
        writer = subprocess.Popen([sys.executable, "-I", "-c", "import sqlite3, sys\n"
                                   "c = sqlite3.connect(sys.argv[1], isolation_level=None)\n"
                                   "c.execute('BEGIN IMMEDIATE'); print(flush=True); sys.stdin.read()", str(self.live)],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        writer.stdout.read(1)
        try:
            self.stays("store_locked")
        finally:
            writer.communicate()
        self.lifts("sqlite")
        self.moved()
        self.cut("after", "put", "freeze.json", "back")
        self.flag("transactions", "1\n")
        self.stays("transaction_open")
        (self.bed / "transactions").unlink()
        self.lifts("postgresql")

    def test_who_would_go_on_writing_into_the_old_sqlite_store_keeps_the_freeze(self):
        self.cut("before", "remove", "freeze.json", "install")
        with open(self.live, "rb"):
            self.assertIn(f"({os.getpid()})", self.stays("store_in_use"))
        engine = self.bed / "engine" / "ont"
        engine.parent.mkdir()
        shutil.copy(shutil.which("bash"), engine)
        time.sleep(1.1)  # the second in which the marker was set counts as before it
        old = subprocess.Popen([str(engine), "-c", "echo; read _"], env={"INVENTED_STORE": str(self.store)},
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        old.stdout.read(1)
        try:
            marker = (self.store / "backend.json").read_bytes()
            (self.store / "backend.json").unlink()
            (self.store / "backend.json").write_bytes(marker)  # set after that engine was started
            self.assertIn(f"ont ({old.pid})", self.stays("store_in_use"))
        finally:
            old.communicate(b"\n")
        time.sleep(1.1)
        new = subprocess.Popen([str(engine), "-c", "echo; read _"], env={"INVENTED_STORE": str(self.store)},
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        new.stdout.read(1)
        try:
            self.lifts("postgresql")  # it has found PostgreSQL
        finally:
            new.communicate(b"\n")

    def test_who_is_still_connected_to_the_database_keeps_the_freeze_on_sqlite(self):
        self.moved()
        self.cut("after", "remove", "backend.json", "back")
        self.flag("connected", "1\n")
        self.stays("database_in_use")
        (self.bed / "connected").unlink()
        self.lifts("sqlite")

    def test_with_the_database_down_only_an_engine_that_may_have_found_it_keeps_sqlite_frozen(self):
        self.cut("after", "put", "freeze.json", "install")
        self.flag("server-down")
        with self.engine() as old:
            self.assertIn(f"ont ({old.pid})", self.stays("database_in_use"))
        with open(self.live, "rb"):  # whoever has the SQLite file open has found the right store
            self.lifts("sqlite")

    def test_a_freeze_or_a_marker_of_somebody_else_stays(self):
        (self.bed / "timer").unlink()
        for text in ('{"reason":"cutover"}', "{}", '{"reason":"ap-academy-move","for":"lift"}'):
            (self.store / "freeze.json").write_text(text)
            before = self.picture()
            code, last, steps = self.move("lift")
            self.assertEqual((code, last["error"]["code"], last["frozen"], list(steps)), (1, "freeze_foreign", True, ["whole"]))
            self.assertEqual(self.picture(), before)
        (self.store / "freeze.json").write_text('{"reason":"ap-academy-move","for":"install"}')
        (self.store / "backend.json").write_text('{"backend":"closed"}')
        self.stays("marker_foreign")

    def test_without_a_freeze_and_a_second_time_it_answers_ok_and_changes_nothing(self):
        self.cut("before", "remove", "freeze.json", "install")
        self.lifts("postgresql")
        (self.bed / "timer").unlink()  # somebody has stopped it since
        for _ in range(2):
            before, log = self.picture(), self.log()
            code, last, steps = self.move("lift")
            self.assertEqual((code, last), (0, {"ok": True, "verb": "lift", "store": "postgresql", "frozen": False}))
            self.assertEqual((list(steps), steps["whole"]["frozen_for"]), (["whole"], None))
            self.assertEqual((self.picture(), self.log()), (before, log))

    def test_a_lift_that_is_cut_itself_is_ended_by_the_next_one(self):
        self.cut("before", "remove", "freeze.json", "install")
        cp = subprocess.run([sys.executable, "-I", "-B", "-c", KILLED, str(self.bed / "clone" / "scripts" / "ap-academy-move"),
                             "before", "remove", "freeze.json", "lift"], capture_output=True, timeout=120, env=self.env)
        self.assertEqual((cp.returncode, self.frozen(), (self.bed / "timer").exists()), (-signal.SIGKILL, True, True),
                         "a timer that is started last would stay stopped for good")
        self.lifts("postgresql")

    def test_somebody_who_comes_between_the_two_looks_of_lift_keeps_the_freeze(self):
        self.cut("before", "remove", "freeze.json", "install")
        with mock.patch.dict(os.environ, {**self.env, "AP_MOVE_WAIT": "1"}, clear=True), contextlib.ExitStack() as held:
            script = self.loaded()
            start = script.Move.start_timer

            def and_come(move):
                start(move)
                old = held.enter_context(subprocess.Popen(["sleep", "60"], stdin=held.enter_context(open(self.live, "rb"))))
                held.callback(old.kill)

            with mock.patch.object(script.Move, "start_timer", and_come), mock.patch.object(script, "emit", lambda obj: None):
                with self.assertRaises(script.Stop) as ctx:
                    script.Move().end_freeze()
        self.assertEqual((ctx.exception.code, self.frozen()), ("freeze_stays", True))
        self.assertTrue(ctx.exception.detail.startswith("store_in_use: "), ctx.exception.detail)

    def test_a_timer_that_does_not_start_is_told_and_keeps_nobody_from_writing(self):
        self.cut("before", "remove", "freeze.json", "install")
        self.flag("timer-broken")
        code, last, steps = self.move("lift")
        self.assertEqual((code, last["error"]["code"], last["frozen"], steps["lift"]["ok"]), (1, "timer_stopped", False, True))
        self.assertTrue(self.act("written"))

    def test_a_timer_that_does_not_start_either_does_not_hide_who_keeps_the_store_frozen(self):
        self.moved()
        self.cut("after", "remove", "backend.json", "back")
        self.flag("connected", "1\n")
        self.flag("timer-broken")
        code, last, _ = self.move("back", AP_MOVE_WAIT="1")
        error = last["error"]
        self.assertEqual((code, error["code"], error["after"], last["frozen"]), (1, "timer_stopped", "freeze_stays", True))
        self.assertIn("database_in_use: 1 sessions in academy", error["after_detail"])
        self.assertIn("ap-academy-move lift", error["after_detail"])

    def test_it_never_runs_beside_another_verb(self):
        self.cut("before", "remove", "freeze.json", "install")
        with open(self.bed / "keep" / "lock", "ab") as fh:
            fcntl.flock(fh, fcntl.LOCK_EX)
            code, last, steps = self.move("lift")
        self.assertEqual((code, last["error"]["code"], last["frozen"], steps), (1, "already_running", True, {}))


class Asked(Bed):
    """No way takes the freeze away without asking who still has the store that is left and would go on writing there."""

    def home_again(self):
        self.moved()
        self.act("on-postgresql")
        self.cut("after", "remove", "backend.json", "back")

    def test_one_place_takes_the_freeze_away_and_it_asks_first(self):
        script = (ROOT / "scripts" / "ap-academy-move").read_text()
        self.assertEqual(script.count("remove(self.path(FROZEN))"), 1)
        self.assertIn("self.nobody_elsewhere()\n        remove(self.path(FROZEN))", script)

    def test_back_again_after_its_marker_is_gone_asks_who_is_still_connected(self):
        self.home_again()
        self.flag("connected", "1\n")
        for _ in range(2):
            steps = self.stays_frozen(["back"], "database_in_use")
            self.assertEqual((steps["lift"]["ok"], steps["return"]["ok"]), (False, False))
        (self.bed / "connected").unlink()
        self.assertEqual(self.move("back")[:2], (0, {"ok": True, "verb": "back", "store": "sqlite", "frozen": False}))
        self.assertEqual(self.held(), ["before", "on-postgresql"])

    def test_back_again_ends_with_the_database_down_unless_an_engine_may_have_found_it(self):
        self.home_again()
        self.flag("server-down")
        with self.engine():
            self.stays_frozen(["back"], "database_in_use")
        with open(self.live, "rb"):
            self.assertEqual(self.move("back")[:2], (0, {"ok": True, "verb": "back", "store": "sqlite", "frozen": False}))

    def test_back_again_ends_with_the_database_dropped(self):
        self.home_again()
        (self.bed / "database-made").unlink()
        (self.bed / "database.sqlite").unlink()
        code, last, steps = self.move("back", "--everything")
        self.assertEqual((code, last["store"], last["frozen"], steps["drop"]["database"]), (0, "sqlite", False, False), steps)
        self.assertEqual(self.held(), ["before", "on-postgresql"])

    def test_a_stop_of_install_with_somebody_connected_stays_frozen_and_so_does_the_next_install(self):
        self.flag("connected", "1\n")
        self.flag("read-differs", "1")
        self.stays_frozen(["install"], "database_in_use", first="read_differs")
        steps = self.stays_frozen(["install"], "database_in_use")
        self.assertNotIn("rehearsal", steps, "it asks before it begins anew")
        self.assertEqual(self.move("lift", AP_MOVE_WAIT="1")[1]["error"]["code"], "freeze_stays")
        (self.bed / "connected").unlink()
        self.assertEqual(self.move("lift")[0], 0)
        self.moved()
        self.assertEqual(self.held(), ["before"])

    def test_install_cut_on_its_way_back_asks_when_it_is_run_again(self):
        self.flag("read-differs", "1")
        self.cut("after", "remove", "backend.json", "install")
        self.flag("connected", "1\n")
        self.stays_frozen(["install"], "database_in_use")
        (self.bed / "connected").unlink()
        self.moved()

    def test_a_stop_of_back_with_the_sqlite_store_open_stays_frozen_on_postgresql(self):
        self.moved()
        self.act("on-postgresql")
        with open(self.live, "rb"):
            self.stays_frozen(["back"], "store_in_use", store="postgresql")
        self.assertEqual(self.move("lift")[1]["frozen"], False)
        # Somebody who came in while `back` waited for the last session of the database.
        self.flag("connected", "1\n")
        self.flag("opened-home", "1")
        self.stays_frozen(["back"], "store_in_use", first="database_in_use", store="postgresql")
        self.late_one()
        (self.bed / "connected").unlink()
        self.assertEqual(self.move("lift")[1]["store"], "postgresql")
        self.assertEqual(self.move("back")[0], 0)
        self.assertEqual(self.held(), ["before", "on-postgresql"])

    def test_an_engine_that_has_long_been_on_postgresql_does_not_keep_a_stopped_back_frozen(self):
        self.moved()
        time.sleep(1.1)  # the second in which the marker was set counts as before it
        self.flag("export-differs", "1")
        with self.engine():
            self.stopped(["back"], "export_failed", store="postgresql", AP_MOVE_WAIT="1")


class Copies(Bed):
    """A scratch database with the Academy's rows does not outlive what made it."""

    LEFT = ("rehearse_drill_academy_20261201t000000z academy_engine\nrehearse_first_dump academy_engine\n"
            "rehearse_drill_20261201t000000z ont_engine\nrehearse_other ont_engine\n")

    def left(self):
        """What `back --everything` takes away: the database, its role, the script kept from before, the copies."""
        return [n for n in ("database-made", "role-made", "keep/backup-store.sh.before") if (self.bed / n).exists()] + [
            l.split()[0] for l in (self.bed / "copies").read_text().splitlines() if l.endswith("academy_engine")]

    def nothing_dropped(self, code, *args, **env):
        before = self.left()
        self.assertEqual(len(before), 5)
        last, _ = self.stopped(["back", "--everything"], code, **env)
        self.assertEqual(self.left(), before)
        return last["error"]["detail"]

    # The finding: the role owns what lies in a restored copy, so the server keeps it while one stands.
    def test_everything_killed_between_any_two_of_its_effects_is_ended_by_the_next_run(self):
        self.moved()
        self.assertEqual(self.move("back")[0], 0)
        backup = sorted((self.store / "backup").glob("academy_memory-*.sqlite"))[-1]
        self.flag("copies", self.LEFT)
        names = ("database-made", "role-made", "database.sqlite", "copies", "installed/backup-store.sh",
                 "keep/backup-store.sh.before")
        kept = {n: (self.bed / n).read_bytes() for n in names}
        left = []
        for at in range(1, 7):  # the database, two copies, the role, the script put back, the kept one removed
            for name, data in kept.items():
                (self.bed / name).write_bytes(data)
            cp = subprocess.run([sys.executable, "-I", "-B", "-c", KILLED_DROP,
                                 str(self.bed / "clone" / "scripts" / "ap-academy-move"), str(at), str(backup)],
                                capture_output=True, text=True, timeout=120, env=self.env)
            self.assertEqual((cp.returncode, cp.stdout), (-signal.SIGKILL, "") if at < 6 else (0, "6\n"), cp.stderr)
            left.append(len(self.left()))
            code, last, steps = self.move("back", "--everything")
            self.assertEqual((at, code, last["store"], last["frozen"]), (at, 0, "sqlite", False), steps)
            self.assertEqual(self.left(), [])
            self.assertEqual((self.bed / "installed" / "backup-store.sh").read_bytes(), self.older)
        self.assertEqual(left, [4, 3, 2, 1, 1, 0], "each kill came one effect later")
        self.assertEqual(self.held(), ["before"])

    def test_a_copy_that_somebody_made_by_hand_is_named_and_stays(self):
        self.moved()
        self.flag("copies", "rehearse_by_hand academy_engine\n")
        last, _ = self.stopped(["back", "--everything"], "role_in_use")
        self.assertIn("rehearse_by_hand", last["error"]["detail"])
        self.assertEqual(self.left(), ["role-made", "keep/backup-store.sh.before", "rehearse_by_hand"])
        self.flag("copies")
        self.assertEqual((self.move("back", "--everything")[0], self.left()), (0, []))

    def test_a_drill_that_runs_keeps_its_copy_and_so_does_one_that_cannot_be_asked(self):
        self.moved()
        self.flag("copies", self.LEFT)
        self.flag("drill-runs")
        self.assertIn("ap-restore-drill-academy.service is activating", self.nothing_dropped("drill_runs", AP_MOVE_WAIT="1"))
        (self.bed / "drill-runs").unlink()
        lock = self.bed / "pg" / "restore-drill-academy.lock"
        with open(lock, "ab") as fh:  # a drill by hand, of which systemd knows nothing
            fcntl.flock(fh, fcntl.LOCK_EX)
            self.assertIn(str(lock), self.nothing_dropped("drill_runs", AP_MOVE_WAIT="1"))
        lock.unlink()
        lock.mkdir()
        self.assertIn("cannot be read", self.nothing_dropped("drill_unknown"))
        lock.rmdir()
        self.flag("drill-runs", "2")  # it ends while the verb waits
        self.assertEqual((self.move("back", "--everything")[0], self.left()), (0, []))

    def test_everything_drops_the_copies_that_killed_runs_left_and_no_other(self):
        self.moved()
        self.flag("copies", self.LEFT)
        code, _, steps = self.move("back", "--everything")
        self.assertEqual((code, steps["drop"].get("copies")), (0, 2), steps)
        self.assertFalse((self.bed / "role-made").exists())
        dropped = [l.split()[-1] for l in self.log() if l.startswith("ap-pg scratch-drop")]
        self.assertEqual(dropped[-2:], ["rehearse_drill_academy_20261201t000000z", "rehearse_first_dump"])
        self.assertFalse({"rehearse_drill_20261201t000000z", "rehearse_other"} & set(dropped))

    def test_the_proof_of_the_first_dump_drops_what_a_killed_one_left(self):
        self.moved()
        proof = [l for l in self.log() if "rehearse_first_" in l]
        self.assertEqual([l.split()[1] for l in proof], ["scratch-drop", "restore", "scratch-drop"])
        self.assertEqual(len({l.split()[-1] for l in proof}), 1, "one name for every run, so the next one finds it")


class Answers(Bed):
    def test_status_changes_nothing_and_usage_exits_2(self):
        before = sorted(p.relative_to(self.bed) for p in self.bed.rglob("*") if p.name != "log")
        code, last, steps = self.move("status")
        self.assertEqual((code, last["store"], steps["status"]["timer"], steps["status"]["script_current"]),
                         (0, "sqlite", "active", False))
        self.assertEqual(sorted(p.relative_to(self.bed) for p in self.bed.rglob("*") if p.name != "log"), before)
        for args in ([], ["install", "--until"], ["install", "now"], ["back", "--all"], ["status", "x"], ["lift", "now"]):
            cp = subprocess.run([sys.executable, "-I", "-B", str(ROOT / "scripts" / "ap-academy-move"), *args],
                                capture_output=True, text=True, timeout=30, env=self.env)
            self.assertEqual((cp.returncode, json.loads(cp.stdout)["error"]), (2, "usage"), args)


if __name__ == "__main__":
    unittest.main()
