#!/usr/bin/env python3
"""Tests for R60 held-paths.json in scripts/ap-archive. Scratch dirs only, no network, no real paths."""
import datetime
import gzip
import hashlib
import importlib.machinery
import importlib.util
import inspect
import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import unittest
import urllib.parse
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
TOOL = os.path.join(REPO, "scripts", "ap-archive")
NOW_ISO = "2026-12-20T08:00:00Z"
NOW = datetime.datetime(2026, 12, 20, 8, 0, 0, tzinfo=datetime.timezone.utc)
OLD_TS = int(datetime.datetime(2026, 12, 1, 0, 0, tzinfo=datetime.timezone.utc).timestamp())
UUID_A = "11111111-1111-4111-8111-111111111111"
UUID_B = "22222222-2222-4222-8222-222222222222"


def _load_mod(name, path):
    loader = importlib.machinery.SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


ap = _load_mod("ap_archive_held_mod", TOOL)
policy_t = _load_mod("test_ap_archive_policy_for_held", os.path.join(HERE, "test_ap_archive_policy.py"))
keeps_t = _load_mod("test_ap_archive_keeps_for_held", os.path.join(HERE, "test_ap_archive_keeps.py"))


def _varint(n):
    out = bytearray()
    while n >= 0x80:
        out.append((n & 0x7f) | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def _write_old(path, data=b"x\n", mode=0o600):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)
    os.chmod(path, mode)
    os.utime(path, (OLD_TS, OLD_TS))
    return path


def _make_agy_db(path, uri):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    conn = sqlite3.connect(path)
    conn.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)")
    b = uri.encode("utf-8")
    conn.execute("INSERT INTO trajectory_metadata_blob (data) VALUES (?)", (_varint(len(b)) + b,))
    conn.commit()
    conn.close()
    os.utime(path, (OLD_TS, OLD_TS))


def _set_held(state_dir, obj, mode=0o600):
    p = os.path.join(state_dir, "held-paths.json")
    if os.path.lexists(p):
        os.unlink(p)
    raw = obj if isinstance(obj, bytes) else json.dumps(obj).encode("utf-8")
    with open(p, "wb") as f:
        f.write(raw)
    os.chmod(p, mode)
    return p


class HeldPathsTest(unittest.TestCase):
    # spec: specs/ap/archive.md#R60
    def setUp(self):
        self._td = tempfile.TemporaryDirectory(prefix="ap-held-")
        self.tmp = self._td.name
        self.bin = os.path.join(self.tmp, "bin")
        self.state = os.path.join(self.tmp, "state")
        self.proc = os.path.join(self.tmp, "proc")
        self.roots = os.path.join(self.tmp, "roots")
        self.work = os.path.join(self.tmp, "work")
        self.agy = os.path.join(self.tmp, "agy")
        self.remote = os.path.join(self.tmp, "remote")
        self.private = os.path.join(self.tmp, "private")
        for d in (self.bin, self.state, self.proc, self.roots, self.work, self.agy, self.remote, self.private):
            os.makedirs(d, mode=0o700, exist_ok=True)
        self.rclone_log = os.path.join(self.tmp, "rclone.log")
        self.rcp = _write_old(os.path.join(self.tmp, "rcp.pub"), b"PUB\n")
        self.cfg = _write_old(os.path.join(self.tmp, "cfg.json"),
                              json.dumps({"remote": "r:vps-store-backup-enc", "recipient": self.rcp}).encode())
        rclone = os.path.join(self.bin, "rclone")
        with open(rclone, "w", encoding="utf-8") as f:
            f.write(
                "#!/usr/bin/env bash\n"
                'echo "$*" >> "$RCLONE_LOG"\n'
                'verb=$1; dir() { printf \'%s/%s\' "$REMOTE_DIR" "${1/:/\\/}"; }\n'
                'case "$verb" in\n'
                '  lsjson)\n'
                '    d=$(dir "${!#}"); mkdir -p "$d"\n'
                '    python3 -I -c \'\n'
                'import hashlib, json, os, sys\n'
                'd = sys.argv[1]; out = []\n'
                'for n in sorted(os.listdir(d)):\n'
                '    data = open(os.path.join(d, n), "rb").read()\n'
                '    out.append({"Path": n, "Name": n, "Size": len(data), "MimeType": "application/octet-stream",\n'
                '                "ModTime": "2026-12-20T00:00:00Z", "IsDir": False,\n'
                '                "Hashes": {"md5": hashlib.md5(data).hexdigest()}, "ID": "id-" + n})\n'
                'print(json.dumps(out))\n'
                '\' "$d" ;;\n'
                '  rcat) f=$(dir "$2"); mkdir -p "${f%/*}"; cat > "$f" ;;\n'
                '  *) exit 9 ;;\n'
                'esac\n'
            )
        os.chmod(rclone, 0o755)
        gpg = os.path.join(self.bin, "gpg")
        with open(gpg, "w", encoding="utf-8") as f:
            f.write(
                "#!/usr/bin/env bash\n"
                'if [ "$1" = "--version" ]; then echo "gpg 2.4"; exit 0; fi\n'
                'printf "\\205\\000\\014FAKEPGP\\n"; cat\n'
            )
        os.chmod(gpg, 0o755)
        gpgconf = os.path.join(self.bin, "gpgconf")
        with open(gpgconf, "w", encoding="utf-8") as f:
            f.write("#!/usr/bin/env bash\nexit 0\n")
        os.chmod(gpgconf, 0o755)
        if shutil.which("zstd") is None:
            zstd = os.path.join(self.bin, "zstd")
            with open(zstd, "w", encoding="utf-8") as f:
                f.write("#!/usr/bin/env bash\n"
                        'if [ "$1" = "--version" ]; then echo "zstd 1.5"; exit 0; fi\n'
                        'cat\n')
            os.chmod(zstd, 0o755)
        _set_held(self.state, {"schema_version": 1, "held": []})

    def tearDown(self):
        self._td.cleanup()

    def _env(self, extra=None):
        e = {k: v for k, v in os.environ.items() if not k.startswith("AP_ARCHIVE_") and not k.startswith("GIT_")}
        e.update({
            "LC_ALL": "C",
            "PATH": f"{self.bin}:{e.get('PATH', '/usr/bin:/bin')}",
            "RCLONE_LOG": self.rclone_log,
            "REMOTE_DIR": self.remote,
            "AP_BACKUP_CONFIG": self.cfg,
            "AP_ARCHIVE_STATE": self.state,
            "AP_ARCHIVE_PROC": self.proc,
            "AP_ARCHIVE_ROOTS": self.roots,
            "AP_ARCHIVE_WORK": self.work,
            "AP_ARCHIVE_AGY_ACCOUNTS": self.agy,
            "AP_ARCHIVE_PRIVATE": self.private,
            "AP_ARCHIVE_NOW": NOW_ISO,
            "AP_ARCHIVE_RECORD": "0",
        })
        if extra:
            e.update(extra)
        return e

    def _cli(self, *args, extra_env=None):
        p = subprocess.run(["python3", "-I", "-B", TOOL, *args], capture_output=True, text=True,
                           env=self._env(extra_env))
        return p.returncode, p.stdout.strip(), p.stderr.strip()

    def _rclone_calls(self):
        if not os.path.exists(self.rclone_log):
            return []
        with open(self.rclone_log, encoding="utf-8") as f:
            return [l for l in f.read().splitlines() if l.strip()]

    # spec: specs/ap/archive.md#R60
    def test_invalid_held_lists_refused_before_rclone(self):
        cases = [
            ("missing", None, 0o600),
            ("broken_json", b"{not json", 0o600),
            ("extra_member", {"schema_version": 1, "held": [], "extra": 1}, 0o600),
            ("wrong_version", {"schema_version": 2, "held": []}, 0o600),
            ("relative_path", {"schema_version": 1, "held": ["w/alpha-x"]}, 0o600),
            ("root_path", {"schema_version": 1, "held": ["/"]}, 0o600),
            ("one_component", {"schema_version": 1, "held": ["/w"]}, 0o600),
            ("dotdot", {"schema_version": 1, "held": ["/w/a/../b"]}, 0o600),
            ("trailing_slash", {"schema_version": 1, "held": ["/w/alpha-x/"]}, 0o600),
            ("empty_component", {"schema_version": 1, "held": ["/w//alpha-x"]}, 0o600),
            ("group_writable", {"schema_version": 1, "held": []}, 0o620),
            ("world_writable", {"schema_version": 1, "held": []}, 0o602),
            ("too_many", {"schema_version": 1, "held": [f"/w/d{i}" for i in range(201)]}, 0o600),
            ("oversized", b'{"schema_version":1,"held":["/w/' + b"a" * 65600 + b'"]}', 0o600),
        ]
        for label, payload, mode in cases:
            with self.subTest(case=label):
                hp = os.path.join(self.state, "held-paths.json")
                if os.path.lexists(hp):
                    os.unlink(hp)
                if os.path.exists(self.rclone_log):
                    os.unlink(self.rclone_log)
                if payload is not None:
                    _set_held(self.state, payload, mode=mode)
                for verb in ("plan", "upload"):
                    rc, out, err = self._cli(verb, "session-records")
                    self.assertEqual((rc, out, err), (2, "", '{"error":{"code":"held_paths_unreadable"}}'),
                                     f"{label} {verb}")
                    self.assertEqual(self._rclone_calls(), [], f"{label} {verb} called rclone")
        # Symlink in place of held-paths.json.
        target = _write_old(os.path.join(self.tmp, "real-held.json"),
                            json.dumps({"schema_version": 1, "held": []}).encode(), mode=0o600)
        hp = os.path.join(self.state, "held-paths.json")
        if os.path.lexists(hp):
            os.unlink(hp)
        os.symlink(target, hp)
        for verb in ("plan", "upload"):
            rc, out, err = self._cli(verb, "session-records")
            self.assertEqual((rc, out, err), (2, "", '{"error":{"code":"held_paths_unreadable"}}'))
            self.assertEqual(self._rclone_calls(), [])

    # spec: specs/ap/archive.md#R60
    def test_pg_dumps_old_and_list_read_before_ont_gpg_rclone(self):
        spy_bin = os.path.join(self.tmp, "spy-bin")
        os.makedirs(spy_bin, mode=0o700, exist_ok=True)
        ont_log = os.path.join(self.tmp, "spy-ont.log")
        gpg_log = os.path.join(self.tmp, "spy-gpg.log")
        rclone_log = os.path.join(self.tmp, "spy-rclone.log")
        for name, log_path in (("ont", ont_log), ("gpg", gpg_log), ("rclone", rclone_log)):
            p = os.path.join(spy_bin, name)
            with open(p, "w", encoding="utf-8") as f:
                f.write(f'#!/usr/bin/env bash\necho "$*" >> "{log_path}"\nexit 9\n')
            os.chmod(p, 0o755)
        dumps = os.path.join(self.tmp, "pg-dumps")
        _write_old(os.path.join(dumps, "ap-pg-20261201T000000Z.dump"), b"dump")
        env = {
            "PATH": f"{spy_bin}:{self._env()['PATH']}",
            "AP_ARCHIVE_PG_DUMPS": dumps,
        }
        hp = os.path.join(self.state, "held-paths.json")
        for payload in (None, b"{not json"):
            if os.path.lexists(hp):
                os.unlink(hp)
            if payload is not None:
                _set_held(self.state, payload, mode=0o600)
            for args in (
                ("plan", "pg-dumps-old"),
                ("plan", "task-dirs"),
                ("upload", "session-records"),
                ("judge", "no-such-id"),
                ("prune", "no-such-id", "--owner-word", "w", "--client", "c", "--agent", "a", "--session", "s"),
                ("prune", "no-such-id", "--policy", "p", "--client", "c", "--agent", "a", "--session", "s"),
            ):
                rc, out, err = self._cli(*args, extra_env=env)
                self.assertEqual((rc, out, err), (2, "", '{"error":{"code":"held_paths_unreadable"}}'),
                                 (payload, args))
        for log_path in (ont_log, gpg_log, rclone_log):
            self.assertFalse(os.path.exists(log_path), f"unexpected call logged in {log_path}")

    # spec: specs/ap/archive.md#R60
    def test_other_verbs_do_not_read_held_list(self):
        hp = os.path.join(self.state, "held-paths.json")
        os.unlink(hp)
        # judge and prune refuse held_paths_unreadable.
        for args in (
            ("judge", "no-such-id"),
            ("prune", "no-such-id", "--owner-word", "w", "--client", "c", "--agent", "a", "--session", "s"),
            ("prune", "no-such-id", "--policy", "p", "--client", "c", "--agent", "a", "--session", "s"),
        ):
            rc, out, err = self._cli(*args)
            self.assertEqual((rc, out, err), (2, "", '{"error":{"code":"held_paths_unreadable"}}'), args)
        # prove, upload --verify, check-restore, close do not read held-paths.json.
        key = _write_old(os.path.join(self.tmp, "key.asc"), b"KEY\n")
        for args in (
            ("prove", "no-such-id"),
            ("upload", "--verify", "no-such-id"),
            ("check-restore", "no-such-id", "--key-file", key),
            ("close", "no-such-id", "--client", "c", "--agent", "a", "--session", "s"),
        ):
            rc, _, err = self._cli(*args)
            self.assertNotEqual(err, '{"error":{"code":"held_paths_unreadable"}}', args)
            self.assertEqual(rc, 2, args)

    # spec: specs/ap/archive.md#R60
    def test_empty_list_omits_kept_held_and_rule1_direct_and_realpath(self):
        real_held = os.path.join(self.tmp, "real-held-dir")
        os.makedirs(real_held)
        f_held = _write_old(os.path.join(real_held, "a.txt"), b"held")
        f_link_dir = os.path.join(self.tmp, "evals", "suite", "sym")
        os.makedirs(os.path.dirname(f_link_dir), exist_ok=True)
        # Neighbor file and held file under evals-gt7d.
        ev_root = os.path.join(self.tmp, "evals")
        _write_old(os.path.join(ev_root, "suite", "keep", "a.txt"), b"hold")
        _write_old(os.path.join(ev_root, "suite", "keep-xy", "b.txt"), b"send")
        os.utime(os.path.join(ev_root, "suite", "keep"), (OLD_TS, OLD_TS))
        os.utime(os.path.join(ev_root, "suite", "keep-xy"), (OLD_TS, OLD_TS))
        os.utime(os.path.join(ev_root, "suite"), (OLD_TS, OLD_TS))
        # Empty list: kept_held absent.
        _set_held(self.state, {"schema_version": 1, "held": []})
        rc, out, err = self._cli("plan", "evals-gt7d", extra_env={"AP_ARCHIVE_EVALS": ev_root})
        self.assertEqual(rc, 0, err)
        plan_empty = json.loads(out)
        self.assertEqual(plan_empty["sessions"], 2)
        self.assertNotIn("kept_held", plan_empty)
        # Hold suite/keep via a symlink path pointing at it: rule 1 matches by real path.
        held_alias = os.path.join(self.tmp, "alias-keep")
        os.symlink(os.path.join(ev_root, "suite", "keep"), held_alias)
        _set_held(self.state, {"schema_version": 1, "held": [held_alias]})
        rc, out, err = self._cli("plan", "evals-gt7d", extra_env={"AP_ARCHIVE_EVALS": ev_root})
        self.assertEqual(rc, 0, err)
        plan_held = json.loads(out)
        self.assertEqual(plan_held["sessions"], 1)
        self.assertEqual(plan_held["kept_held"], 1)
        # Direct hold of /tmp/.../real-held-dir matches unit_held directly.
        _set_held(self.state, {"schema_version": 1, "held": [real_held]})
        with mock.patch.dict(os.environ, self._env(), clear=True):
            held = ap.load_held_paths(ap.State())
            self.assertTrue(ap.unit_held("evals-gt7d", None, [{"path": ap.rel(f_held)}], held))
            self.assertFalse(ap.unit_held("evals-gt7d", None, [{"path": ap.rel(os.path.join(ev_root, "suite", "keep-xy", "b.txt"))}], held))
        # Ensure kept_held is never in closed store params.
        self.assertNotIn("kept_held", ap.RECORD_OFFLOAD_PARAMS)
        sample_rec = {
            "id": "session-records-older-2d-20261220T080000Z-12345678",
            "class": "session-records", "state": "uploaded", "kept_held": 3,
        }
        self.assertNotIn("kept_held", ap.archive_params_from_rec(sample_rec, include_post_prune=False))
        self.assertNotIn("kept_held", ap.archive_params_from_rec(sample_rec, include_post_prune=True))

    # spec: specs/ap/archive.md#R60
    def test_rule2_session_coded_name_dash_vs_neighbour(self):
        neutral = os.path.join(self.tmp, "neutral-cwd")
        os.makedirs(neutral)
        # Held entry "/w/alpha-x" -> coded name "-w-alpha-x".
        line = json.dumps({"cwd": neutral}).encode() + b"\n"
        _write_old(os.path.join(self.roots, "projects", "-w-alpha-x", "s1.jsonl"), line)
        _write_old(os.path.join(self.roots, "projects", "-w-alpha-x-sub", "s2.jsonl"), line)
        _write_old(os.path.join(self.roots, "projects", "-w-alpha-xy", "s3.jsonl"), line)
        _set_held(self.state, {"schema_version": 1, "held": ["/w/alpha-x"]})
        rc, out, err = self._cli("plan", "session-records")
        self.assertEqual(rc, 0, err)
        plan = json.loads(out)
        self.assertEqual(plan["sessions"], 1)
        self.assertEqual(plan["kept_held"], 2)
        rc, out, err = self._cli("upload", "session-records")
        self.assertEqual(rc, 0, err)
        rec = json.loads(out)
        self.assertEqual(rec["sessions"], 1)
        self.assertEqual(rec["kept_held"], 2)

    # spec: specs/ap/archive.md#R60
    def test_rule3_session_cwd_and_agy_db_uri_and_unreadable_fallback(self):
        held_dir = os.path.join(self.tmp, "w", "alpha-x")
        neighbour = os.path.join(self.tmp, "w", "alpha-xy")
        os.makedirs(os.path.join(held_dir, "sub"))
        os.makedirs(neighbour)
        # Another project dir whose .jsonl cwd lies below held_dir -> held; neighbour -> sent.
        _write_old(os.path.join(self.roots, "projects", "-other-proj", "s-held.jsonl"),
                   json.dumps({"cwd": os.path.join(held_dir, "sub")}).encode() + b"\n")
        _write_old(os.path.join(self.roots, "projects", "-other-proj", "s-ok.jsonl"),
                   json.dumps({"cwd": neighbour}).encode() + b"\n")
        # Broken JSON .jsonl without any cwd in a non-matching project dir -> held (cannot establish cwd).
        _write_old(os.path.join(self.roots, "projects", "-other-proj", "s-bad.jsonl"), b"{broken\n")
        _set_held(self.state, {"schema_version": 1, "held": [held_dir]})
        rc, out, err = self._cli("plan", "session-records")
        self.assertEqual(rc, 0, err)
        plan = json.loads(out)
        self.assertEqual(plan["sessions"], 1)
        self.assertEqual(plan["kept_held"], 2)
        # Point 3 cost guard: empty list never calls _session_cwds_held.
        _set_held(self.state, {"schema_version": 1, "held": []})
        with mock.patch.dict(os.environ, self._env(), clear=True), \
             mock.patch.object(ap, "_session_cwds_held", side_effect=AssertionError("must not read")):
            p = ap.do_plan("session-records", NOW)
        self.assertEqual(p["sessions"], 2)
        self.assertEqual(p["kept_judged"], 1)
        self.assertNotIn("kept_held", p)
        # agy-sessions: DB address below held_dir is held; neighbour is sent.
        cli = os.path.join(self.agy, "acct1", ".gemini", "antigravity-cli")
        _make_agy_db(os.path.join(cli, "conversations", f"{UUID_A}.db"), f"file://{held_dir}/sub")
        _make_agy_db(os.path.join(cli, "conversations", f"{UUID_B}.db"), f"file://{neighbour}")
        _set_held(self.state, {"schema_version": 1, "held": [held_dir]})
        rc, out, err = self._cli("plan", "agy-sessions")
        self.assertEqual(rc, 0, err)
        agy_plan = json.loads(out)
        self.assertEqual(agy_plan["sessions"], 1)
        self.assertEqual(agy_plan["kept_held"], 1)

    # spec: specs/ap/archive.md#R60
    def test_rule4_task_dirs_subpath_held_keeps_whole_dir(self):
        td_held = os.path.join(self.work, "task-held")
        td_ok = os.path.join(self.work, "task-ok")
        _write_old(os.path.join(td_held, "top.txt"), b"top")
        _write_old(os.path.join(td_ok, "top.txt"), b"ok")
        _set_held(self.state, {"schema_version": 1, "held": [os.path.join(td_held, "sub", "part")]})
        with mock.patch.dict(os.environ, self._env(), clear=True), \
             mock.patch.object(ap, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}):
            plan = ap.do_plan("task-dirs", NOW)
        self.assertEqual(plan["sessions"], 1)
        self.assertEqual(plan["kept_held"], 1)

    # spec: specs/ap/archive.md#R60
    def test_proved_archive_held_later_stays_at_judge_and_prune(self):
        # Policy judge + policy prune across session-records.
        td1 = tempfile.TemporaryDirectory(prefix="ap-held-pol-")
        try:
            env = policy_t.PolicyEnv(td1.name)
            j_held, p_held = env.make_session("-w-alpha-x", "s1", [{"cwd": env.neutral}])
            j_ok, p_ok = env.make_session("-w-alpha-xy", "s2", [{"cwd": env.neutral}])
            rec = env.make_record("session-records", p_held + p_ok)
            rid = rec["id"]
            _set_held(env.state, {"schema_version": 1, "held": ["/w/alpha-x"]})
            rc, out, err = env.run("judge", rid)
            self.assertEqual(rc, 0, err)
            res = json.loads(out) if isinstance(out, str) else out
            self.assertEqual(res["decisions"]["kept_protected"]["units"], 1)
            self.assertEqual(res["decisions"]["go"]["units"], 1)
            self.assertEqual(res["kept_held"], 1)
            with open(res["path"], encoding="utf-8") as f:
                verdicts = [json.loads(l) for l in f if l.strip()]
            by_key = {os.path.basename(os.path.dirname(v["key"])): v for v in verdicts}
            self.assertEqual((by_key["-w-alpha-x"]["decision"], by_key["-w-alpha-x"]["reason"]),
                             ("kept_protected", "held"))
            self.assertEqual(by_key["-w-alpha-xy"]["decision"], "go")
            rc, out, err = env.prune(rid)
            self.assertEqual(rc, 0, err)
            prec = json.loads(out) if isinstance(out, str) else out
            self.assertEqual(prec["kept_protected"], 1)
            self.assertEqual(prec["kept_held"], 1)
            self.assertTrue(os.path.exists(j_held))
            self.assertFalse(os.path.exists(j_ok))
        finally:
            td1.cleanup()
        # Owner-word prune on task-dirs held after archive.
        td2 = tempfile.TemporaryDirectory(prefix="ap-held-ow-")
        try:
            e = keeps_t.ArchiveEnv(td2.name)
            f_held = _write_old(os.path.join(e.work, "t-held", "a.txt"), b"held")
            f_ok = _write_old(os.path.join(e.work, "t-ok", "b.txt"), b"ok")
            rid = e.upload_and_verify("task-dirs")
            _set_held(e.state, {"schema_version": 1, "held": [os.path.join(e.work, "t-held", "nested")]})
            rc, rec, err = e.prune_record(rid, cls="task-dirs")
            self.assertEqual(rc, 0, err)
            self.assertEqual(rec["kept_with_session"], 1)
            self.assertEqual(rec["kept_held"], 1)
            self.assertEqual(rec["deleted"], 1)
            self.assertTrue(os.path.exists(f_held))
            self.assertFalse(os.path.exists(f_ok))
        finally:
            td2.cleanup()

    # spec: specs/ap/archive.md#R60
    def test_archive_held_later_stays_at_prune(self):
        # Set up fake rclone (with cat), gpg (with decrypt), and ont (use_owner_word + empty intent/hold search).
        rclone = os.path.join(self.bin, "rclone")
        with open(rclone, "w", encoding="utf-8") as f:
            f.write(
                "#!/usr/bin/env bash\n"
                'echo "$*" >> "$RCLONE_LOG"\n'
                'verb=$1; dir() { printf \'%s/%s\' "$REMOTE_DIR" "${1/:/\\/}"; }\n'
                'case "$verb" in\n'
                '  lsjson)\n'
                '    d=$(dir "${!#}"); mkdir -p "$d"\n'
                '    python3 -I -c \'\n'
                'import hashlib, json, os, sys\n'
                'd = sys.argv[1]; out = []\n'
                'for n in sorted(os.listdir(d)):\n'
                '    data = open(os.path.join(d, n), "rb").read()\n'
                '    out.append({"Path": n, "Name": n, "Size": len(data), "MimeType": "application/octet-stream",\n'
                '                "ModTime": "2026-12-20T00:00:00Z", "IsDir": False,\n'
                '                "Hashes": {"md5": hashlib.md5(data).hexdigest()}, "ID": "id-" + n})\n'
                'print(json.dumps(out))\n'
                '\' "$d" ;;\n'
                '  rcat) f=$(dir "$2"); mkdir -p "${f%/*}"; cat > "$f" ;;\n'
                '  cat) cat -- "$(dir "$2")" ;;\n'
                '  *) exit 9 ;;\n'
                'esac\n'
            )
        os.chmod(rclone, 0o755)
        gpg = os.path.join(self.bin, "gpg")
        with open(gpg, "w", encoding="utf-8") as f:
            f.write(
                "#!/usr/bin/env bash\n"
                'mode=""\n'
                'for a in "$@"; do\n'
                '  case "$a" in --version) echo "gpg 2.4"; exit 0 ;; --encrypt) mode=enc ;; --decrypt) mode=dec ;; --import) mode=imp ;; esac\n'
                'done\n'
                'case "$mode" in\n'
                '  enc) printf "\\205\\000\\014FAKEPGP\\n"; cat ;;\n'
                '  imp) exit 0 ;;\n'
                '  dec) python3 -I -c \'import sys; d = sys.stdin.buffer.read(); i = d.find(b"FAKEPGP\\n"); sys.exit(2) if i < 0 else sys.stdout.buffer.write(d[i+8:])\' ;;\n'
                '  *) exit 9 ;;\n'
                'esac\n'
            )
        os.chmod(gpg, 0o755)
        words_file = os.path.join(self.tmp, "words.json")
        applied_file = os.path.join(self.tmp, "applied.json")
        _write_old(words_file, b"[]")
        _write_old(applied_file, b"{}")
        ont = os.path.join(self.bin, "ont")
        with open(ont, "w", encoding="utf-8") as f:
            f.write(
                "#!/usr/bin/env -S python3 -I\n"
                "import json, os, sys\n"
                "args = sys.argv[1:]\n"
                "body = json.loads(sys.stdin.read())\n"
                'NS = {"instance": "vps://palantirkc", "account": "root"}\n'
                'wp, ap = os.environ["WORDS_FILE"], os.environ["APPLIED_FILE"]\n'
                "words = json.load(open(wp))\n"
                'def ident(k): return {"object_type": "owner_word", "namespace": NS, "native_key": k}\n'
                'def fields(w):\n'
                '    v = lambda x: {"kind": "value", "value": x} if x is not None else {"kind": "absent"}\n'
                '    return {"status": v(w["status"]), "act_class": v(w["act_class"]), "target": v(w.get("target")), "request": v(None)}\n'
                'def ans(r): print(json.dumps({"status": "ok", "result": r})); sys.exit(0)\n'
                'def ref(c): print(json.dumps({"status": "refused", "code": c, "hint": "h"})); sys.exit(2)\n'
                'if args == ["search"]:\n'
                '    if body.get("object_type") in ("intent", "hold"):\n'
                '        ans({"objects": [], "basis": {"qualified": True}, "continuation": None})\n'
                '    ans({"objects": [{"id": ident(w["key"]), "title": w["act_class"], "head": {"revision": "r1", "fields": fields(w)}} for w in words], "basis": {"qualified": True}, "continuation": None})\n'
                'if args == ["get"]:\n'
                '    found = [w for w in words if body["id"] == ident(w["key"])]\n'
                '    if not found: ref("unavailable")\n'
                '    ans({"objects": [{"id": body["id"], "head": "r1", "observations": [{"revision": "r1", "fields": fields(found[0])}]}]})\n'
                'if args[:2] in (["action", "validate"], ["action", "apply"]):\n'
                '    p = body["parameters"]\n'
                '    w = next((w for w in words if p["owner_word"] == ident(w["key"])), None)\n'
                '    if args[1] == "validate":\n'
                '        ok = w is not None and w["status"] == "granted" and w["act_class"] == p["act_class"] and w.get("target") == p["target"]\n'
                '        ans({"valid": ok, "criteria": [{"code": "word_not_granted", "passed": ok}], "basis": [], "edits": []})\n'
                '    applied = json.load(open(ap))\n'
                '    rk = body["request_id"]\n'
                '    if rk in applied: ans({"outcome": "already_applied", "action_id": applied[rk], "edits": []})\n'
                '    w["status"] = "used"; json.dump(words, open(wp, "w"))\n'
                '    applied[rk] = "act-1"; json.dump(applied, open(ap, "w"))\n'
                '    ans({"outcome": "applied", "action_id": "act-1", "edits": []})\n'
                'ref("invalid_request")\n'
            )
        os.chmod(ont, 0o755)
        key = _write_old(os.path.join(self.tmp, "key.asc"), b"KEY\n")
        extra = {"WORDS_FILE": words_file, "APPLIED_FILE": applied_file, "AP_ARCHIVE_PROC": self.proc}

        # 1. session-records uploaded before held entry exists; kept whole as kept_with_session at prune.
        neutral = os.path.join(self.tmp, "neutral-cwd")
        os.makedirs(neutral, exist_ok=True)
        line = json.dumps({"cwd": neutral}).encode() + b"\n"
        j_held = _write_old(os.path.join(self.roots, "projects", "-w-alpha-x", "s1.jsonl"), line)
        f_held_sub = _write_old(os.path.join(self.roots, "projects", "-w-alpha-x", "s1", "sub.txt"), b"sub")
        j_ok = _write_old(os.path.join(self.roots, "projects", "-w-alpha-xy", "s2.jsonl"), line)
        _set_held(self.state, {"schema_version": 1, "held": []})
        rc, out, err = self._cli("upload", "session-records", extra_env=extra)
        self.assertEqual(rc, 0, err)
        rid = json.loads(out)["id"]
        rc, out, err = self._cli("check-restore", rid, "--key-file", key, extra_env=extra)
        self.assertEqual(rc, 0, err)
        self.assertEqual(json.loads(out)["state"], "restorable")
        with open(words_file, "w", encoding="utf-8") as f:
            json.dump([{"key": "w-sess", "status": "granted", "act_class": "deletion",
                        "target": f"ap-archive:session-records:{rid}"}], f)
        _set_held(self.state, {"schema_version": 1, "held": ["/w/alpha-x"]})
        rc, out, err = self._cli("prune", rid, "--owner-word", "w-sess",
                                 "--client", "c", "--agent", "a", "--session", "s", extra_env=extra)
        self.assertEqual(rc, 0, err)
        rec = json.loads(out)
        self.assertEqual(rec["kept_with_session"], 2)
        self.assertEqual(rec["kept_held"], 2)
        self.assertEqual(rec["deleted"], 1)
        self.assertTrue(os.path.exists(j_held))
        self.assertTrue(os.path.exists(f_held_sub))
        self.assertFalse(os.path.exists(j_ok))

        # 2. task-dirs uploaded before held subpath entry exists; kept whole as kept_with_session at prune.
        f_held = _write_old(os.path.join(self.work, "t-held", "a.txt"), b"held")
        f_ok = _write_old(os.path.join(self.work, "t-ok", "b.txt"), b"ok")
        _set_held(self.state, {"schema_version": 1, "held": []})
        rc, out, err = self._cli("upload", "task-dirs", extra_env=extra)
        self.assertEqual(rc, 0, err)
        tid = json.loads(out)["id"]
        rc, out, err = self._cli("check-restore", tid, "--key-file", key, extra_env=extra)
        self.assertEqual(rc, 0, err)
        self.assertEqual(json.loads(out)["state"], "restorable")
        with open(words_file, encoding="utf-8") as f:
            words = json.load(f)
        words.append({"key": "w-td", "status": "granted", "act_class": "deletion",
                      "target": f"ap-archive:task-dirs:{tid}"})
        with open(words_file, "w", encoding="utf-8") as f:
            json.dump(words, f)
        _set_held(self.state, {"schema_version": 1, "held": [os.path.join(self.work, "t-held", "nested")]})
        rc, out, err = self._cli("prune", tid, "--owner-word", "w-td",
                                 "--client", "c", "--agent", "a", "--session", "s", extra_env=extra)
        self.assertEqual(rc, 0, err)
        trec = json.loads(out)
        self.assertEqual(trec["kept_with_session"], 1)
        self.assertEqual(trec["kept_held"], 1)
        self.assertEqual(trec["deleted"], 1)
        self.assertTrue(os.path.exists(f_held))
        self.assertFalse(os.path.exists(f_ok))

    # spec: specs/ap/archive.md#R60
    def _make_prune_env(self):
        rclone = os.path.join(self.bin, "rclone")
        with open(rclone, "w", encoding="utf-8") as f:
            f.write(
                "#!/usr/bin/env bash\n"
                'echo "$*" >> "$RCLONE_LOG"\n'
                'verb=$1; dir() { printf \'%s/%s\' "$REMOTE_DIR" "${1/:/\\/}"; }\n'
                'case "$verb" in\n'
                '  lsjson)\n'
                '    d=$(dir "${!#}"); mkdir -p "$d"\n'
                '    python3 -I -c \'\n'
                'import hashlib, json, os, sys\n'
                'd = sys.argv[1]; out = []\n'
                'for n in sorted(os.listdir(d)):\n'
                '    data = open(os.path.join(d, n), "rb").read()\n'
                '    out.append({"Path": n, "Name": n, "Size": len(data), "MimeType": "application/octet-stream",\n'
                '                "ModTime": "2026-12-20T00:00:00Z", "IsDir": False,\n'
                '                "Hashes": {"md5": hashlib.md5(data).hexdigest()}, "ID": "id-" + n})\n'
                'print(json.dumps(out))\n'
                '\' "$d" ;;\n'
                '  rcat) f=$(dir "$2"); mkdir -p "${f%/*}"; cat > "$f" ;;\n'
                '  cat) cat -- "$(dir "$2")" ;;\n'
                '  *) exit 9 ;;\n'
                'esac\n'
            )
        os.chmod(rclone, 0o755)
        gpg = os.path.join(self.bin, "gpg")
        with open(gpg, "w", encoding="utf-8") as f:
            f.write(
                "#!/usr/bin/env bash\n"
                'mode=""\n'
                'for a in "$@"; do\n'
                '  case "$a" in --version) echo "gpg 2.4"; exit 0 ;; --encrypt) mode=enc ;; --decrypt) mode=dec ;; --import) mode=imp ;; esac\n'
                'done\n'
                'case "$mode" in\n'
                '  enc) printf "\\205\\000\\014FAKEPGP\\n"; cat ;;\n'
                '  imp) exit 0 ;;\n'
                '  dec) python3 -I -c \'import sys; d = sys.stdin.buffer.read(); i = d.find(b"FAKEPGP\\n"); sys.exit(2) if i < 0 else sys.stdout.buffer.write(d[i+8:])\' ;;\n'
                '  *) exit 9 ;;\n'
                'esac\n'
            )
        os.chmod(gpg, 0o755)
        words_file = os.path.join(self.tmp, "words-r60.json")
        applied_file = os.path.join(self.tmp, "applied-r60.json")
        _write_old(words_file, b"[]")
        _write_old(applied_file, b"{}")
        ont = os.path.join(self.bin, "ont")
        with open(ont, "w", encoding="utf-8") as f:
            f.write(
                "#!/usr/bin/env -S python3 -I\n"
                "import json, os, sys\n"
                "args = sys.argv[1:]\n"
                "body = json.loads(sys.stdin.read())\n"
                'NS = {"instance": "vps://palantirkc", "account": "root"}\n'
                'wp, ap = os.environ["WORDS_FILE"], os.environ["APPLIED_FILE"]\n'
                "words = json.load(open(wp))\n"
                'def ident(k): return {"object_type": "owner_word", "namespace": NS, "native_key": k}\n'
                'def fields(w):\n'
                '    v = lambda x: {"kind": "value", "value": x} if x is not None else {"kind": "absent"}\n'
                '    return {"status": v(w["status"]), "act_class": v(w["act_class"]), "target": v(w.get("target")), "request": v(None)}\n'
                'def ans(r): print(json.dumps({"status": "ok", "result": r})); sys.exit(0)\n'
                'def ref(c): print(json.dumps({"status": "refused", "code": c, "hint": "h"})); sys.exit(2)\n'
                'if args == ["search"]:\n'
                '    if body.get("object_type") in ("intent", "hold"):\n'
                '        ans({"objects": [], "basis": {"qualified": True}, "continuation": None})\n'
                '    ans({"objects": [{"id": ident(w["key"]), "title": w["act_class"], "head": {"revision": "r1", "fields": fields(w)}} for w in words], "basis": {"qualified": True}, "continuation": None})\n'
                'if args == ["get"]:\n'
                '    found = [w for w in words if body["id"] == ident(w["key"])]\n'
                '    if not found: ref("unavailable")\n'
                '    ans({"objects": [{"id": body["id"], "head": "r1", "observations": [{"revision": "r1", "fields": fields(found[0])}]}]})\n'
                'if args[:2] in (["action", "validate"], ["action", "apply"]):\n'
                '    p = body["parameters"]\n'
                '    w = next((w for w in words if p["owner_word"] == ident(w["key"])), None)\n'
                '    if args[1] == "validate":\n'
                '        ok = w is not None and w["status"] == "granted" and w["act_class"] == p["act_class"] and w.get("target") == p["target"]\n'
                '        ans({"valid": ok, "criteria": [{"code": "word_not_granted", "passed": ok}], "basis": [], "edits": []})\n'
                '    applied = json.load(open(ap))\n'
                '    rk = body["request_id"]\n'
                '    if rk in applied: ans({"outcome": "already_applied", "action_id": applied[rk], "edits": []})\n'
                '    w["status"] = "used"; json.dump(words, open(wp, "w"))\n'
                '    applied[rk] = "act-1"; json.dump(applied, open(ap, "w"))\n'
                '    ans({"outcome": "applied", "action_id": "act-1", "edits": []})\n'
                'ref("invalid_request")\n'
            )
        os.chmod(ont, 0o755)
        key = _write_old(os.path.join(self.tmp, "key-r60.asc"), b"KEY\n")
        return words_file, key, {"WORDS_FILE": words_file, "APPLIED_FILE": applied_file, "AP_ARCHIVE_PROC": self.proc}

    # spec: specs/ap/archive.md#R60
    def test_session_raw_cwd_cases(self):
        held_dir = os.path.join(self.tmp, "h", "alpha-x")
        other_dir = os.path.join(self.tmp, "h", "alpha-ok")
        link_to_held = os.path.join(self.tmp, "link-to-held")
        os.makedirs(os.path.join(held_dir, "sub"))
        os.makedirs(other_dir)
        os.symlink(held_dir, link_to_held)
        _set_held(self.state, {"schema_version": 1, "held": [held_dir]})
        proj = os.path.join(self.roots, "projects", "-other-proj")

        held_cases = {
            "nested_after_relative": (
                f'{{"cwd":"{held_dir}/sub","message":{{"input":{{"cwd":"src"}}}}}}\n'.encode("utf-8")
            ),
            "null_beside_held": (
                f'{{"cwd": null, "next": {{"cwd": "{held_dir}/sub"}}}}\n'.encode("utf-8")
            ),
            "blank_line": (
                f'\n\n{{"cwd":"{held_dir}/sub"}}\n'.encode("utf-8")
            ),
            "cut_last_line": (
                f'{{"cwd":"{held_dir}/sub","msg":"trun'.encode("utf-8")
            ),
            "symlink_realpath": (
                f'{{"cwd":"{link_to_held}/sub"}}\n'.encode("utf-8")
            ),
        }
        for name, content in held_cases.items():
            with self.subTest(case=name):
                pdir = os.path.join(self.roots, "projects", f"-p-{name}")
                _write_old(os.path.join(pdir, f"{name}.jsonl"), content)
                with mock.patch.dict(os.environ, self._env(), clear=True):
                    held = ap.load_held_paths(ap.State())
                    self.assertTrue(ap.unit_held("session-records", ap.rel(os.path.join(pdir, name)),
                                                 [{"path": ap.rel(os.path.join(pdir, f"{name}.jsonl"))}], held), name)

        # Escaped "cwd":"<H>" inside a JSON string is NOT held.
        esc_path = os.path.join(proj, "escaped.jsonl")
        esc_line = json.dumps({"msg": f'mention "cwd":"{held_dir}/sub" here', "cwd": other_dir}).encode("utf-8") + b"\n"
        _write_old(esc_path, esc_line)
        with mock.patch.dict(os.environ, self._env(), clear=True):
            held = ap.load_held_paths(ap.State())
            self.assertFalse(ap.unit_held("session-records", ap.rel(os.path.join(proj, "escaped")),
                                          [{"path": ap.rel(esc_path)}], held))

        # A .jsonl that is a symlink is held.
        target = _write_old(os.path.join(self.tmp, "real-sess.jsonl"),
                            json.dumps({"cwd": other_dir}).encode("utf-8") + b"\n")
        sym_path = os.path.join(proj, "sym.jsonl")
        os.symlink(target, sym_path)
        with mock.patch.dict(os.environ, self._env(), clear=True):
            held = ap.load_held_paths(ap.State())
            self.assertTrue(ap.unit_held("session-records", ap.rel(os.path.join(proj, "sym")),
                                         [{"path": ap.rel(sym_path)}], held))

        # Confirm plan omits all 6 held sessions (5 content cases + symlink) and selects only escaped.jsonl.
        rc, out, err = self._cli("plan", "session-records")
        self.assertEqual(rc, 0, err)
        plan = json.loads(out)
        self.assertEqual(plan["sessions"], 1)
        self.assertEqual(plan["kept_held"], 5)

    # spec: specs/ap/archive.md#R60
    def test_unreadable_jsonl_held_at_upload_and_kept_at_prune(self):
        held_dir = os.path.join(self.tmp, "h", "alpha-x")
        other_dir = os.path.join(self.tmp, "h", "alpha-ok")
        os.makedirs(held_dir)
        os.makedirs(other_dir)
        words_file, key, extra = self._make_prune_env()
        proj = os.path.join(self.roots, "projects", "-other-proj")
        j_unr = _write_old(os.path.join(proj, "unr.jsonl"),
                           json.dumps({"cwd": other_dir}).encode("utf-8") + b"\n")
        j_ok = _write_old(os.path.join(proj, "ok.jsonl"),
                          json.dumps({"cwd": other_dir}).encode("utf-8") + b"\n")
        _set_held(self.state, {"schema_version": 1, "held": [held_dir]})

        # At upload: unr.jsonl raises PermissionError in unit_held's os.open -> held (omitted, kept_held=1); ok.jsonl uploaded.
        # (Unconditioned os.open denial also refuses mount_root_unverified before any upload.)
        orig_open = os.open

        def deny_unr(path, flags, *args, **kwargs):
            if path == "unr.jsonl":
                raise PermissionError(13, "Permission denied", path)
            return orig_open(path, flags, *args, **kwargs)

        with mock.patch.dict(os.environ, self._env(extra), clear=True), \
             mock.patch("os.open", side_effect=deny_unr):
            held = ap.load_held_paths(ap.State())
            self.assertTrue(ap.unit_held("session-records", ap.rel(os.path.join(proj, "unr")),
                                         [{"path": ap.rel(j_unr)}], held))
            with self.assertRaises(ap.Stop) as ctx:
                ap.do_upload("session-records", NOW)
            self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "mount_root_unverified"))

        def deny_unr_in_held(path, flags, *args, **kwargs):
            if path == "unr.jsonl" and any(f.function == "_open_regular_nofollow" for f in inspect.stack()[1:5]):
                raise PermissionError(13, "Permission denied", path)
            return orig_open(path, flags, *args, **kwargs)

        st1 = os.path.join(self.tmp, "state-unr-upload")
        os.makedirs(st1, mode=0o700, exist_ok=True)
        _set_held(st1, {"schema_version": 1, "held": [held_dir]})
        extra1 = dict(extra, AP_ARCHIVE_STATE=st1)
        with mock.patch.dict(os.environ, self._env(extra1), clear=True), \
             mock.patch("os.open", side_effect=deny_unr_in_held):
            rec = ap.do_upload("session-records", NOW)
        self.assertEqual(rec["sessions"], 1)
        self.assertEqual(rec["kept_held"], 1)

        # Upload both with an empty held list, mark restorable, then set held list and fail os.open on unr.jsonl at prune.
        st2 = os.path.join(self.tmp, "state-unr-prune")
        os.makedirs(st2, mode=0o700, exist_ok=True)
        _set_held(st2, {"schema_version": 1, "held": []})
        extra2 = dict(extra, AP_ARCHIVE_STATE=st2)
        rc, out, err = self._cli("upload", "session-records", extra_env=extra2)
        self.assertEqual(rc, 0, err)
        rid = json.loads(out)["id"]
        rc, out, err = self._cli("check-restore", rid, "--key-file", key, extra_env=extra2)
        self.assertEqual(rc, 0, err)
        with open(words_file, "w", encoding="utf-8") as f:
            json.dump([{"key": "w-unr", "status": "granted", "act_class": "deletion",
                        "target": f"ap-archive:session-records:{rid}"}], f)
        _set_held(st2, {"schema_version": 1, "held": [held_dir]})
        with mock.patch.dict(os.environ, self._env(extra2), clear=True), \
             mock.patch("os.open", side_effect=deny_unr):
            prec = ap.do_prune(rid, {"--owner-word": "w-unr", "--client": "c", "--agent": "a", "--session": "s"})
        self.assertEqual(prec["kept_with_session"], 1)
        self.assertEqual(prec["kept_held"], 1)
        self.assertEqual(prec["deleted"], 1)
        self.assertTrue(os.path.exists(j_unr))
        self.assertFalse(os.path.exists(j_ok))

    # spec: specs/ap/archive.md#R60
    def test_agy_malformed_beside_held_and_wal_only(self):
        held_dir = os.path.join(self.tmp, "h", "alpha-x")
        other_dir = os.path.join(self.tmp, "h", "alpha-ok")
        os.makedirs(held_dir)
        os.makedirs(other_dir)
        cli = os.path.join(self.agy, "acct1", ".gemini", "antigravity-cli", "conversations")
        os.makedirs(cli, exist_ok=True)

        # 1. Valid held address beside a malformed file:// address in the same blob.
        db1 = os.path.join(cli, f"{UUID_A}.db")
        good_uri = f"file://{held_dir}/sub".encode("utf-8")
        bad_uri = b"file://bad uri\x00"
        blob = _varint(len(bad_uri)) + bad_uri + b"\x01" + _varint(len(good_uri)) + good_uri
        uris, had_malformed = ap._extract_proto_file_uris(blob)
        self.assertTrue(had_malformed)
        self.assertEqual(uris, [good_uri])
        conn = sqlite3.connect(db1)
        conn.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)")
        conn.execute("INSERT INTO trajectory_metadata_blob (data) VALUES (?)", (blob,))
        conn.commit()
        conn.close()
        os.utime(db1, (OLD_TS, OLD_TS))

        # 2. Address that stands only in the -wal file (db itself holds only other_dir).
        db2 = os.path.join(cli, f"{UUID_B}.db")
        _make_agy_db(db2, f"file://{other_dir}")
        wal2 = db2 + "-wal"
        _write_old(wal2, f"raw sqlite wal bytes file://{urllib.parse.quote(held_dir, safe='/')}/sub\n".encode("utf-8"))

        _set_held(self.state, {"schema_version": 1, "held": [held_dir]})
        rc, out, err = self._cli("plan", "agy-sessions")
        self.assertEqual(rc, 0, err)
        plan = json.loads(out)
        self.assertEqual(plan["sessions"], 0)
        self.assertEqual(plan["kept_held"], 2)

    # spec: specs/ap/archive.md#R60
    def test_default_hold_cases_and_empty_list_sends_all(self):
        uuid_pb = "33333333-3333-4333-8333-333333333333"
        uuid_wal = "44444444-4444-4444-8444-444444444444"
        uuid_sym = "55555555-5555-4555-8555-555555555555"
        uuid_wal_link = "66666666-6666-4666-8666-666666666666"
        uuid_corrupt = "77777777-7777-4777-8777-777777777777"
        uuid_bad_row = "88888888-8888-4888-8888-888888888888"

        real_held = os.path.join(self.tmp, "real", "alpha-x")
        other_dir = os.path.join(self.tmp, "real", "alpha-ok")
        link_to_held = os.path.join(self.tmp, "alias-held")
        os.makedirs(os.path.join(real_held, "sub"))
        os.makedirs(other_dir)
        os.symlink(real_held, link_to_held)

        # Build the 5 agy-sessions units under acct1.
        cli = os.path.join(self.agy, "acct1", ".gemini", "antigravity-cli")
        conv = os.path.join(cli, "conversations")
        brain = os.path.join(cli, "brain")
        os.makedirs(conv, exist_ok=True)
        os.makedirs(brain, exist_ok=True)

        # 1. .pb + brain directory (no .db).
        _write_old(os.path.join(conv, f"{uuid_pb}.pb"), b"pb-bytes")
        _write_old(os.path.join(brain, uuid_pb, "note.txt"), b"brain-pb")
        os.utime(os.path.join(brain, uuid_pb), (OLD_TS, OLD_TS))

        # 2. Lone -wal (no .db).
        _write_old(os.path.join(conv, f"{uuid_wal}.db-wal"), b"wal-only-bytes")

        # 3. .db is a symlink + brain directory.
        sym_target = os.path.join(self.tmp, "outside-db.db")
        _make_agy_db(sym_target, f"file://{other_dir}")
        os.symlink(sym_target, os.path.join(conv, f"{uuid_sym}.db"))
        _write_old(os.path.join(brain, uuid_sym, "note.txt"), b"brain-sym")
        os.utime(os.path.join(brain, uuid_sym), (OLD_TS, OLD_TS))

        # 4. Valid .db whose -wal holds an address through a symlink to held_dir.
        _make_agy_db(os.path.join(conv, f"{uuid_wal_link}.db"), f"file://{other_dir}")
        _write_old(
            os.path.join(conv, f"{uuid_wal_link}.db-wal"),
            f"wal file://{urllib.parse.quote(link_to_held, safe='/')}/sub\n".encode("utf-8"),
        )

        # 5. Corrupt .db that SQLite cannot read.
        _write_old(os.path.join(conv, f"{uuid_corrupt}.db"), b"not a sqlite database")

        # Build the 3 session-records units under projects/.
        # 6. cwd cut off before its closing quote.
        _write_old(
            os.path.join(self.roots, "projects", "-p-cut", "cut.jsonl"),
            f'{{"cwd":"{real_held}/su'.encode("utf-8"),
        )
        # 7. session without any cwd (including an escaped \"cwd\": mention that must not count).
        _write_old(
            os.path.join(self.roots, "projects", "-p-nocwd", "nocwd.jsonl"),
            b'{"msg":"mention \\"cwd\\":\\"/tmp/ok\\" here"}\n',
        )
        # 8. coded name of the real path (held entry is link_to_held, dir is slug of real_held).
        real_slug = ap._claude_project_slug(real_held)
        _write_old(
            os.path.join(self.roots, "projects", real_slug, "byreal.jsonl"),
            json.dumps({"cwd": other_dir}).encode("utf-8") + b"\n",
        )
        # Escaped \"cwd\": alongside a valid real cwd IS allowed (not counted as a cwd key).
        _write_old(
            os.path.join(self.roots, "projects", "-p-esc-ok", "esc-ok.jsonl"),
            json.dumps({"msg": f'mention "cwd":"{real_held}/sub" here', "cwd": other_dir}).encode("utf-8") + b"\n",
        )

        # Hold via the symlink alias so rule 2 tests coded name of real path AND agy tests link in -wal.
        _set_held(self.state, {"schema_version": 1, "held": [link_to_held]})

        # Non-empty held list: all 5 agy units held.
        rc, out, err = self._cli("plan", "agy-sessions")
        self.assertEqual(rc, 0, err)
        agy_held = json.loads(out)
        self.assertEqual((agy_held["sessions"], agy_held["kept_held"]), (0, 5), agy_held)

        # Non-empty held list: bad rows in agy-sessions are held too.
        with mock.patch.dict(os.environ, self._env(), clear=True):
            held = ap.load_held_paths(ap.State())
            self.assertTrue(ap._candidate_held(
                "agy-sessions", [(os.path.join(conv, "not-a-uuid.db"), 10)], held))
            # Prune rule: all files gone -> already absent (False); .db gone with other file left -> held (True).
            gone_rows = [
                {"path": ap.rel(os.path.join(conv, f"{uuid_bad_row}.db"))},
                {"path": ap.rel(os.path.join(brain, uuid_bad_row, "gone.txt"))},
            ]
            self.assertFalse(ap.unit_held(
                "agy-sessions", ap.rel(os.path.join(cli, uuid_bad_row)), gone_rows, held,
                db_rel=gone_rows[0]["path"], allow_absent=True))
            left_rows = [
                {"path": ap.rel(os.path.join(conv, f"{uuid_pb}.db"))},
                {"path": ap.rel(os.path.join(brain, uuid_pb, "note.txt"))},
            ]
            self.assertTrue(ap.unit_held(
                "agy-sessions", ap.rel(os.path.join(cli, uuid_pb)), left_rows, held,
                db_rel=left_rows[0]["path"], allow_absent=True))

        # Non-empty held list: cut cwd, no cwd (only escaped), and real-path slug are all held; esc-ok is sent.
        rc, out, err = self._cli("plan", "session-records")
        self.assertEqual(rc, 0, err)
        sess_held = json.loads(out)
        self.assertEqual((sess_held["sessions"], sess_held["kept_held"]), (1, 3), sess_held)

        # Non-empty held list with lone surrogate -> held_paths_unreadable (exit 2), no traceback.
        raw_surrogate = b'{"schema_version":1,"held":["/tmp/\\ud800x"]}'
        _set_held(self.state, raw_surrogate)
        rc, out, err = self._cli("plan", "session-records")
        self.assertEqual((rc, out, err), (2, "", '{"error":{"code":"held_paths_unreadable"}}'))
        self.assertNotIn("Traceback", err)

        # Empty list: unjudgable/bad agy and session units stay kept_judged (no kept_held).
        _set_held(self.state, {"schema_version": 1, "held": []})
        rc, out, err = self._cli("plan", "agy-sessions")
        self.assertEqual(rc, 0, err)
        agy_empty = json.loads(out)
        self.assertEqual((agy_empty["sessions"], agy_empty["kept_judged"]), (0, 5), agy_empty)
        self.assertNotIn("kept_held", agy_empty)

        rc, out, err = self._cli("plan", "session-records")
        self.assertEqual(rc, 0, err)
        sess_empty = json.loads(out)
        self.assertEqual((sess_empty["sessions"], sess_empty["kept_judged"]), (2, 2), sess_empty)
        self.assertNotIn("kept_held", sess_empty)

        # Confirm _held_raw_needles and held_raw_needles were removed.
        self.assertFalse(hasattr(ap, "_held_raw_needles"))
        self.assertFalse(hasattr(ap, "held_raw_needles"))

    # spec: specs/ap/archive.md#R26
    # spec: specs/ap/archive.md#R57
    # spec: specs/ap/archive.md#R59
    def test_session_with_repo_and_cut_mark_parity(self):
        def setup_policy(td):
            env = policy_t.PolicyEnv(td)
            j_repo, p_repo = env.make_session("-tmp-p", "s-repo", [{"cwd": env.neutral}], extra={"a.txt": "1"})
            os.makedirs(os.path.join(env.roots, "projects", "-tmp-p", "s-repo", ".git"))
            j_cut, p_cut = env.make_session("-tmp-p", "s-cut", [{"cwd": env.neutral}],
                                            extra={"sub.jsonl": json.dumps({"cwd": env.neutral}) + "\n", "note.txt": "x"})
            sub_cut = os.path.join(env.roots, "projects", "-tmp-p", "s-cut", "sub.jsonl")
            j_nomark, p_nomark = env.make_session("-tmp-p", "s-nomark", [{"cwd": env.neutral}],
                                                  extra={"sub.jsonl": json.dumps({"cwd": env.neutral}) + "\n", "note.txt": "y"})
            sub_nomark = os.path.join(env.roots, "projects", "-tmp-p", "s-nomark", "sub.jsonl")
            rec = env.make_record("session-records", p_repo + p_cut + p_nomark)
            os.unlink(sub_cut)
            os.unlink(sub_nomark)
            cut_key = ap.rel(os.path.join(env.roots, "projects", "-tmp-p", "s-cut"))
            mark = os.path.join(env.state, f"{rec['id']}.started.jsonl")
            _write_old(mark, (json.dumps(cut_key) + "\n").encode("utf-8"))
            return env, rec["id"], j_repo, j_cut, j_nomark, mark

        # 1. judge
        td_j = tempfile.TemporaryDirectory(prefix="ap-par-j-")
        try:
            env, rid, j_repo, j_cut, j_nomark, mark = setup_policy(td_j.name)
            mark_before = open(mark, "rb").read()
            rc, out, err = env.run("judge", rid)
            self.assertEqual(rc, 0, err)
            with open(out["path"], encoding="utf-8") as f:
                by_sid = {os.path.basename(v["key"]): (v["decision"], v["reason"]) for v in (json.loads(l) for l in f if l.strip())}
            self.assertEqual(by_sid["s-repo"], ("kept_protected", "repository"))
            self.assertEqual(by_sid["s-cut"], ("go", "ok"))
            self.assertEqual(by_sid["s-nomark"], ("kept_protected", "cwd"))
            self.assertEqual(open(mark, "rb").read(), mark_before)
            for p in (j_repo, j_cut, j_nomark):
                self.assertTrue(os.path.exists(p), p)
        finally:
            td_j.cleanup()

        # 2. prune --policy
        td_p = tempfile.TemporaryDirectory(prefix="ap-par-p-")
        try:
            env, rid, j_repo, j_cut, j_nomark, mark = setup_policy(td_p.name)
            rc, out, err = env.prune(rid)
            self.assertEqual(rc, 0, err)
            self.assertEqual(out["state"], "closed")
            self.assertEqual((out["deleted"], out["already_absent"], out["kept_protected"]), (2, 2, 4), out)
            self.assertTrue(os.path.exists(j_repo))
            self.assertFalse(os.path.exists(j_cut))
            self.assertTrue(os.path.exists(j_nomark))
            self.assertFalse(os.path.exists(mark))
        finally:
            td_p.cleanup()

        # 3. prune --owner-word
        td_o = tempfile.TemporaryDirectory(prefix="ap-par-o-")
        try:
            e = keeps_t.ArchiveEnv(td_o.name)
            cwd = os.path.join(td_o.name, "neutral-cwd")
            os.makedirs(cwd)
            j_repo = e.make_session("-tmp-p", "s-repo", [{"cwd": cwd}], extra_files={"a.txt": "1"})
            j_cut = e.make_session("-tmp-p", "s-cut", [{"cwd": cwd}],
                                   extra_files={"sub.jsonl": json.dumps({"cwd": cwd}) + "\n", "note.txt": "x"})
            j_nomark = e.make_session("-tmp-p", "s-nomark", [{"cwd": cwd}],
                                      extra_files={"sub.jsonl": json.dumps({"cwd": cwd}) + "\n", "note.txt": "y"})
            rid = e.upload_and_verify("session-records")
            os.makedirs(os.path.join(e.root_a, "projects", "-tmp-p", "s-repo", ".git"))
            os.unlink(os.path.join(e.root_a, "projects", "-tmp-p", "s-cut", "sub.jsonl"))
            os.unlink(os.path.join(e.root_a, "projects", "-tmp-p", "s-nomark", "sub.jsonl"))
            cut_key = ap.rel(os.path.join(e.root_a, "projects", "-tmp-p", "s-cut"))
            mark = os.path.join(e.state, f"{rid}.started.jsonl")
            _write_old(mark, (json.dumps(cut_key) + "\n").encode("utf-8"))
            rc, out, err = e.prune_record(rid)
            self.assertEqual(rc, 0, err)
            self.assertEqual(out["state"], "closed")
            self.assertEqual((out["deleted"], out["already_absent"], out["kept_protected"]), (2, 2, 4), out)
            self.assertTrue(os.path.exists(j_repo))
            self.assertFalse(os.path.exists(j_cut))
            self.assertTrue(os.path.exists(j_nomark))
            self.assertFalse(os.path.exists(mark))
        finally:
            td_o.cleanup()


if __name__ == "__main__":
    unittest.main()
