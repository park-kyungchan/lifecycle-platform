#!/usr/bin/env python3
"""Deciding tests for Order B: policy-based prune of agy-sessions (R64 of the archive rules).

Scratch directories and fake ont/rclone only; no real host paths, no network.
"""
import datetime
import errno
import fcntl
import gzip
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
TOOL = os.path.join(REPO, "scripts", "ap-archive")
NOW = datetime.datetime(2026, 12, 20, 8, 0, 0, tzinfo=datetime.timezone.utc)
NOW_ISO = "2026-12-20T08:00:00Z"
FUTURE_ISO = "2027-01-20T08:00:00Z"
PAST_ISO = "2026-12-19T08:00:00Z"
DAY = 86400
OLD_TS = int(NOW.timestamp()) - 10 * DAY

ALL_PROTECTED_WORDS = ("edu", "phone", "acad", "academy", "education", "studio", "music")
PLACES = ("address", "realpath", "remote", "held")
MUTATIONS = (
    "content",
    "size",
    "mtime",
    "inode",
    "ctime_same_mtime",
    "second_link",
    "symlink_file",
    "symlink_parent",
    "db_open",
    "active_id",
    "wal_bytes",
    "stray_conv",
    "proc_none",
)
MOMENTS = ("before_run", "after_verdict_before_unlink", "after_first_before_db")
BAD_POLICIES = ("missing", "dry_run", "revoked", "expired", "other_class", "other_profile", "no_expiry")
POLICY_MOMENTS = ("before_run", "between_units", "after_last_unlink_before_store")
STORE_STAGES = ("gate", "prune_action", "close_action")
STORE_MODES = ("refused", "unreadable")
DRIVE_FAULTS = ("gone", "other_size", "other_md5")

UUID_1 = "11111111-1111-4111-8111-111111111111"
UUID_2 = "22222222-2222-4222-8222-222222222222"
UUID_3 = "33333333-3333-4333-8333-333333333333"
UUID_N = "99999999-9999-4999-8999-999999999999"


def _load_ap():
    loader = importlib.machinery.SourceFileLoader("ap_archive_agy_prune_mod", TOOL)
    spec = importlib.util.spec_from_loader("ap_archive_agy_prune_mod", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _varint(n):
    out = bytearray()
    while n >= 0x80:
        out.append((n & 0x7F) | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def _write_ts(path, data, ts=OLD_TS, mode=0o600):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)
    os.chmod(path, mode)
    os.utime(path, (ts, ts))
    return path


def _make_db(path, uris, ts=OLD_TS):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    if os.path.lexists(path):
        os.unlink(path)
    conn = sqlite3.connect(path)
    conn.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)")
    for u in uris:
        b = u.encode("utf-8")
        conn.execute("INSERT INTO trajectory_metadata_blob (data) VALUES (?)", (_varint(len(b)) + b,))
    conn.commit()
    conn.close()
    os.chmod(path, 0o600)
    os.utime(path, (ts, ts))
    return path


def _make_git_repo(path, remote_url):
    os.makedirs(path, exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    subprocess.run(["git", "init", "-q", path], check=True, env=env, stdin=subprocess.DEVNULL)
    subprocess.run(["git", "-C", path, "remote", "add", "origin", remote_url],
                   check=True, env=env, stdin=subprocess.DEVNULL)


def _manifest_row(path):
    st = os.lstat(path)
    with open(path, "rb") as f:
        data = f.read()
    return {
        "path": path[1:] if path.startswith("/") else path,
        "size": st.st_size,
        "mtime_ns": st.st_mtime_ns,
        "st_ino": st.st_ino,
        "ctime_ns": st.st_ctime_ns,
        "sha256": hashlib.sha256(data).hexdigest(),
    }


def _policy_obj(key="pol-ok", status="active", mode="enforce", profile="v3_host_restore",
                classes=("agy-sessions",), expires_at=FUTURE_ISO):
    fields = {
        "policy_key": {"kind": "value", "value": key},
        "status": {"kind": "value", "value": status},
        "mode": {"kind": "value", "value": mode},
        "verification_profile": {"kind": "value", "value": profile},
        "classes": {"kind": "value", "value": list(classes)},
    }
    if expires_at is not None:
        fields["expires_at"] = {"kind": "value", "value": expires_at}
    return {
        "id": {
            "object_type": "standing_prune_policy",
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "native_key": key,
        },
        "head": 1,
        "observations": [{"revision": 1, "fields": fields}],
    }


def _bad_policy_obj(kind, key="pol-bad"):
    if kind == "missing":
        return None
    if kind == "dry_run":
        return _policy_obj(key=key, mode="dry_run")
    if kind == "revoked":
        return _policy_obj(key=key, status="revoked")
    if kind == "expired":
        return _policy_obj(key=key, expires_at=PAST_ISO)
    if kind == "other_class":
        return _policy_obj(key=key, classes=("evals-gt7d",))
    if kind == "other_profile":
        return _policy_obj(key=key, profile="v2_pc_decrypt_attest")
    if kind == "no_expiry":
        return _policy_obj(key=key, expires_at=None)
    raise AssertionError(kind)


def _snapshot_tree(root):
    snap = {}
    for cur, dirs, files in os.walk(root, followlinks=False):
        dirs.sort()
        files.sort()
        rel_cur = os.path.relpath(cur, root)
        st = os.lstat(cur)
        snap[("d", rel_cur)] = (st.st_mode, sorted(dirs), sorted(files))
        for name in files:
            p = os.path.join(cur, name)
            rel_p = os.path.relpath(p, root)
            fst = os.lstat(p)
            if os.path.islink(p):
                data = os.readlink(p).encode()
            else:
                with open(p, "rb") as f:
                    data = f.read()
            snap[("f", rel_p)] = (fst.st_mode, fst.st_size, data)
    return snap


class Harness:
    def __init__(self, ap, root, units, rid="agy-sessions-older-1d-20261220T080000Z-abcdef01", state="restorable",
                 extra_rec=None):
        self.ap = ap
        self.root = root
        self.rid = rid
        self.state = os.path.join(root, "state")
        self.proc = os.path.join(root, "proc")
        self.agy = os.path.join(root, "agy")
        self.neutral = os.path.join(root, "work", "neutral-proj")
        os.makedirs(self.state, mode=0o700, exist_ok=True)
        os.makedirs(self.proc, exist_ok=True)
        os.makedirs(self.neutral, exist_ok=True)
        self.recip = os.path.join(root, "recip.asc")
        _write_ts(self.recip, b"FAKE-KEY")
        self.cfg = os.path.join(root, "backup.json")
        _write_ts(self.cfg, json.dumps({"recipient": self.recip, "remote": "testremote:enc"}).encode())
        self.set_held([])

        self.unit_files = {}
        rows = []
        for sid, uris, body in units:
            cli = os.path.join(self.agy, "acct1", ".gemini", "antigravity-cli")
            db = os.path.join(cli, "conversations", f"{sid}.db")
            brain = os.path.join(cli, "brain", sid)
            note = os.path.join(brain, "sub", "note.txt")
            _make_db(db, uris)
            _write_ts(note, body)
            os.utime(os.path.dirname(note), (OLD_TS, OLD_TS))
            os.utime(brain, (OLD_TS, OLD_TS))
            self.unit_files[sid] = {"db": db, "note": note, "brain": brain}
            rows.append(_manifest_row(note))
            rows.append(_manifest_row(db))
        rows.sort(key=lambda r: r["path"])
        self.rows = rows
        man_bytes = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
        self.sha = hashlib.sha256(man_bytes).hexdigest()
        with gzip.open(os.path.join(self.state, f"{rid}.manifest.gz"), "wb") as gz:
            gz.write(man_bytes)
        os.chmod(os.path.join(self.state, f"{rid}.manifest.gz"), 0o600)

        self.rec = {
            "id": rid,
            "class": "agy-sessions",
            "state": state,
            "cutoff": "2026-12-19T08:00:00Z",
            "sessions": len(units),
            "files": len(rows),
            "bytes": sum(r["size"] for r in rows),
            "links_skipped": 0,
            "remote": f"testremote:vps-agy-sessions-enc/{rid}.tar.zst.gpg",
            "remote_id": "drive-id-1",
            "md5": "0123456789abcdef0123456789abcdef",
            "remote_bytes": 1234,
            "sha256": self.sha,
            "recipient_sha256": "deadbeef",
        }
        if extra_rec:
            self.rec.update(extra_rec)
        self.write_log([self.rec])

        self.policies = {"pol-ok": _policy_obj("pol-ok")}
        self.gate_result = ("ok", "ok")
        self.live_state = state
        self.live_prune_policy_id = extra_rec.get("prune_policy_id") if extra_rec else None
        self.applied = []
        self.calls = []
        self.listing = [{
            "Name": f"{rid}.tar.zst.gpg",
            "ID": "drive-id-1",
            "Size": 1234,
            "Hashes": {"md5": "0123456789abcdef0123456789abcdef"},
        }]
        self.on_apply = None
        self.on_get_policy = None

    def set_held(self, held_list):
        _write_ts(os.path.join(self.state, "held-paths.json"),
                  json.dumps({"schema_version": 1, "held": held_list}).encode())

    def write_log(self, recs):
        p = os.path.join(self.state, "log.jsonl")
        with open(p, "w", encoding="utf-8") as f:
            for r in recs:
                f.write(json.dumps(r, separators=(",", ":")) + "\n")
        os.chmod(p, 0o600)

    def read_log(self):
        with open(os.path.join(self.state, "log.jsonl"), encoding="utf-8") as f:
            return [json.loads(line) for line in f if line.strip()]

    def last_rec(self):
        return self.read_log()[-1]

    def env(self):
        return {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "AP_ARCHIVE_STATE": self.state,
            "AP_BACKUP_CONFIG": self.cfg,
            "AP_ARCHIVE_PROC": self.proc,
            "AP_ARCHIVE_AGY_ACCOUNTS": self.agy,
            "AP_ARCHIVE_NOW": NOW_ISO,
        }

    def opts(self, policy="pol-ok", client="c1", agent="a1", session="s1", dry_run=False):
        o = {"--policy": policy, "--client": client, "--agent": agent, "--session": session}
        if dry_run:
            o["--dry-run"] = True
        return o

    def fake_raw_envelope(self, args, body, role_env=None):
        oid = body.get("id") or {}
        if args == ["get"] and oid.get("object_type") == "standing_prune_policy":
            pk = oid["native_key"]
            self.calls.append(("policy_get", pk))
            if self.on_get_policy:
                self.on_get_policy(pk)
            obj = self.policies.get(pk)
            if obj is None:
                return "refused", {"status": "refused", "code": "unavailable"}
            return "ok", {"status": "ok", "schema": {"work": {"version": 62}}, "result": {"objects": [obj]}}
        if args == ["get"] and oid.get("object_type") == "offload_archive":
            self.calls.append(("archive_get", oid.get("native_key")))
            fields = {"state": {"kind": "value", "value": self.live_state}}
            if self.live_prune_policy_id is not None:
                fields["prune_policy_id"] = {"kind": "value", "value": self.live_prune_policy_id}
            return "ok", {
                "status": "ok",
                "schema": {"work": {"version": 62}},
                "result": {"objects": [{
                    "id": oid,
                    "head": 1,
                    "observations": [{"revision": 1, "fields": fields}],
                }]},
            }
        raise AssertionError((args, body))

    def fake_ont_fn(self, name, parameters, role_env=None):
        self.calls.append(("ont_fn", name, parameters))
        if name == "sql_auto_prune_gate_ok":
            return self.gate_result
        raise AssertionError((name, parameters))

    def fake_ont(self, args, body, role_env=None):
        at = body.get("action_type")
        self.calls.append(("ont_apply", at, body.get("parameters", {})))
        if self.on_apply:
            res = self.on_apply(at, body)
            if res is not None:
                return res
        self.applied.append((args, body, role_env))
        if at == "auto_prune_offload_archive":
            self.live_state = "pruned"
            self.live_prune_policy_id = body.get("parameters", {}).get("policy_key")
        elif at == "close_offload_archive":
            self.live_state = "closed"
        return "ok", {"outcome": "applied"}

    def fake_list_remote(self, remote, directory):
        self.calls.append(("list_remote", remote, directory))
        return list(self.listing)

    def run(self, policy="pol-ok", client="c1", agent="a1", session="s1", dry_run=False,
            mono_fn=None, verdict_hook=None, unlink_spy=None):
        ap = self.ap
        patches = [
            mock.patch.dict(os.environ, self.env(), clear=True),
            mock.patch.object(ap, "ont_raw_envelope", side_effect=self.fake_raw_envelope),
            mock.patch.object(ap, "ont_fn", side_effect=self.fake_ont_fn),
            mock.patch.object(ap, "ont", side_effect=self.fake_ont),
            mock.patch.object(ap, "list_remote", side_effect=self.fake_list_remote),
        ]
        if mono_fn is not None:
            patches.append(mock.patch.object(ap.time, "monotonic", side_effect=mono_fn))
        if verdict_hook is not None:
            orig_verdict = ap.agy_unit_verdict

            def wrapped(*a, **kw):
                res = orig_verdict(*a, **kw)
                verdict_hook(a, res)
                return res

            patches.append(mock.patch.object(ap, "agy_unit_verdict", side_effect=wrapped))
        if unlink_spy is not None:
            orig_unlink = os.unlink

            def spy(path, *a, **kw):
                unlink_spy(path, kw.get("dir_fd"))
                return orig_unlink(path, *a, **kw)

            patches.append(mock.patch.object(ap.os, "unlink", side_effect=spy))

        saved_states = []
        orig_lock = ap.State.lock

        def track_lock(st_self):
            orig_lock(st_self)
            saved_states.append(st_self)

        patches.append(mock.patch.object(ap.State, "lock", track_lock))
        try:
            for p in patches:
                p.start()
            return ap.do_prune_policy(self.rid, self.opts(policy, client, agent, session, dry_run))
        finally:
            for p in reversed(patches):
                p.stop()
            for s in saved_states:
                s.unlock()


class AgyPrunePolicyTests(unittest.TestCase):
    def setUp(self):
        self.ap = _load_ap()
        self.tmp = tempfile.TemporaryDirectory(prefix="ap-agy-prune-")
        self.addCleanup(self.tmp.cleanup)

    def _subroot(self, name):
        p = os.path.join(self.tmp.name, name)
        os.makedirs(p, exist_ok=True)
        return p

    # spec: specs/ap/archive.md#R64
    def test_cli_parse_args_table(self):
        base = ["prune", "rec1", "--client", "c", "--agent", "a", "--session", "s"]
        cases = [
            (base + ["--policy", "pol1"], ("prune", "rec1", {"--client": "c", "--agent": "a", "--session": "s", "--policy": "pol1"})),
            (base + ["--policy", "pol1", "--dry-run"], ("prune", "rec1", {"--client": "c", "--agent": "a", "--session": "s", "--policy": "pol1", "--dry-run": True})),
            (["prune", "--dry-run", "rec1", "--policy", "pol1", "--client", "c", "--agent", "a", "--session", "s"], ("prune", "rec1", {"--client": "c", "--agent": "a", "--session": "s", "--policy": "pol1", "--dry-run": True})),
            (base + ["--owner-word", "w1"], ("prune", "rec1", {"--client": "c", "--agent": "a", "--session": "s", "--owner-word": "w1"})),
            (base + ["--policy", "pol1", "--owner-word", "w1"], None),
            (base, None),
            (base + ["--owner-word", "w1", "--dry-run"], None),
            (base + ["--policy", "pol1", "--dry-run", "--dry-run"], None),
            (["prune", "rec1", "--policy", "pol1", "--client", "c", "--agent", "a"], None),
            (["prune", "rec1", "--policy", "--client", "c", "--agent", "a", "--session", "s"], None),
            (["prune", "rec1", "--policy", "", "--client", "c", "--agent", "a", "--session", "s"], None),
            (["prune", "rec1", "--dry-run", "--client", "c", "--agent", "a", "--session", "s"], None),
        ]
        self.assertEqual(len(cases), 12)
        for argv, want in cases:
            with self.subTest(argv=argv):
                self.assertEqual(self.ap.parse_args(argv), want)

    def test_non_agy_class_refused_and_pre_unlink_order(self):
        non_agy = sorted(k for k in self.ap.CLASSES if k != "agy-sessions")
        self.assertGreaterEqual(len(non_agy), 10)
        for cls in non_agy:
            with self.subTest(cls=cls):
                h = Harness(self.ap, self._subroot(f"cls-{cls}"), [])
                h.rec["class"] = cls
                h.write_log([h.rec])
                with self.assertRaises(self.ap.Stop) as ctx:
                    h.run()
                self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "upload_only_class"))
                self.assertEqual(h.calls, [])

        # Unknown record
        h = Harness(self.ap, self._subroot("unknown"), [])
        with mock.patch.dict(os.environ, h.env(), clear=True):
            with self.assertRaises(self.ap.Stop) as ctx:
                self.ap.do_prune_policy("no-such-id", h.opts())
        self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "unknown_record"))

        # Owner-word pruned record (no prune_policy_id) refused record_not_restorable
        h = Harness(self.ap, self._subroot("ow-pruned"), [], state="pruned")
        with self.assertRaises(self.ap.Stop) as ctx:
            h.run()
        self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "record_not_restorable"))
        self.assertEqual(h.calls, [])

        # Exact order: record -> policy -> gate -> Drive
        h = Harness(self.ap, self._subroot("order"), [(UUID_1, ["file:///work/ok"], b"ok")])
        h.rec["state"] = "verified"
        h.write_log([h.rec])
        with self.assertRaises(self.ap.Stop) as ctx:
            h.run()
        self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "record_not_restorable"))
        self.assertEqual(h.calls, [])

        h.rec["state"] = "restorable"
        h.write_log([h.rec])
        h.policies["pol-ok"] = _bad_policy_obj("revoked", "pol-ok")
        with self.assertRaises(self.ap.Stop):
            h.run()
        self.assertEqual([c[0] for c in h.calls], ["policy_get"])

        h.calls.clear()
        h.policies["pol-ok"] = _policy_obj("pol-ok")
        h.gate_result = ("ok", "grace_not_elapsed")
        with self.assertRaises(self.ap.Stop) as ctx:
            h.run()
        self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "grace_not_elapsed"))
        self.assertEqual([c[0] for c in h.calls], ["policy_get", "ont_fn"])

        h.calls.clear()
        h.gate_result = ("ok", "ok")
        h.listing = []
        with self.assertRaises(self.ap.Stop) as ctx:
            h.run()
        self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "readback_mismatch"))
        self.assertEqual([c[0] for c in h.calls], ["policy_get", "ont_fn", "list_remote"])

    def _apply_mutation(self, kind, target_note, aux_dir):
        st = os.lstat(target_note)
        with open(target_note, "rb") as f:
            data = f.read()
        if kind == "content":
            new_data = bytes([data[0] ^ 0xFF]) + data[1:]
            with open(target_note, "r+b") as f:
                f.write(new_data)
            os.utime(target_note, ns=(st.st_atime_ns, st.st_mtime_ns))
        elif kind == "size":
            with open(target_note, "ab") as f:
                f.write(b"X")
            os.utime(target_note, ns=(st.st_atime_ns, st.st_mtime_ns))
        elif kind == "mtime":
            os.utime(target_note, ns=(st.st_atime_ns, st.st_mtime_ns - 1_000_000_000))
        elif kind == "inode":
            tmp_f = target_note + ".tmp"
            with open(tmp_f, "wb") as f:
                f.write(data)
            os.chmod(tmp_f, st.st_mode & 0o777)
            os.utime(tmp_f, ns=(st.st_atime_ns, st.st_mtime_ns))
            os.replace(tmp_f, target_note)
        elif kind == "ctime_same_mtime":
            os.chmod(target_note, 0o640)
            os.utime(target_note, ns=(st.st_atime_ns, st.st_mtime_ns))
        elif kind == "second_link":
            os.link(target_note, os.path.join(aux_dir, "hardlink"))
        elif kind == "symlink_file":
            moved = os.path.join(aux_dir, "real-note")
            os.rename(target_note, moved)
            os.symlink(moved, target_note)
        elif kind == "symlink_parent":
            parent = os.path.dirname(target_note)
            moved = os.path.join(aux_dir, "real-sub")
            os.rename(parent, moved)
            os.symlink(moved, parent)
        else:
            raise AssertionError(kind)

    def _apply_recheck_mutation(self, kind, h, sid):
        db = h.unit_files[sid]["db"]
        if kind == "db_open":
            fd_dir = os.path.join(h.proc, "999", "fd")
            os.makedirs(fd_dir, exist_ok=True)
            os.symlink(db, os.path.join(fd_dir, "3"))
        elif kind == "active_id":
            pdir = os.path.join(h.proc, "999")
            os.makedirs(os.path.join(pdir, "fd"), exist_ok=True)
            with open(os.path.join(pdir, "cmdline"), "wb") as f:
                f.write(f"agy --session {sid}\x00".encode())
        elif kind == "wal_bytes":
            _write_ts(db + "-wal", b"wal-bytes")
        elif kind == "stray_conv":
            _write_ts(db[:-3] + ".x", b"stray")
        elif kind == "proc_none":
            return True
        else:
            raise AssertionError(kind)
        return False

    def test_mutation_table(self):
        recheck_kinds = ("db_open", "active_id", "wal_bytes", "stray_conv", "proc_none")
        cells = [(m, mom) for m in MUTATIONS for mom in MOMENTS if not (m in recheck_kinds and mom == "before_run") and not (m not in recheck_kinds and mom == "after_first_before_db")]
        self.assertEqual(len(cells), 26)
        for kind, moment in cells:
            with self.subTest(change=kind, moment=moment):
                r = self._subroot(f"mut-{kind}-{moment}")
                neutral_dir = os.path.join(r, "work", "neutral-proj")
                os.makedirs(neutral_dir, exist_ok=True)
                aux_dir = os.path.join(r, "aux")
                os.makedirs(aux_dir, exist_ok=True)
                h = Harness(self.ap, r, [
                    (UUID_1, [f"file://{neutral_dir}"], b"target-bytes"),
                    (UUID_N, [f"file://{neutral_dir}"], b"neutral-bytes"),
                ])
                t = h.unit_files[UUID_1]
                n = h.unit_files[UUID_N]
                hook, unlink_spy = None, None
                fail_proc_once = [False]
                fired = [False]
                orig_open = self.ap.open_inodes

                def trigger():
                    if fired[0]:
                        return
                    fired[0] = True
                    if kind in recheck_kinds:
                        if self._apply_recheck_mutation(kind, h, UUID_1):
                            fail_proc_once[0] = True
                    else:
                        self._apply_mutation(kind, t["note"], aux_dir)

                if moment == "before_run":
                    self._apply_mutation(kind, t["note"], aux_dir)
                elif moment == "after_verdict_before_unlink":
                    hook = lambda args, res: trigger() if args[1] == UUID_1 and res == "go" else None
                else:
                    def unlink_spy(name, _fd):
                        if name == "note.txt" and not fired[0]:
                            trigger()

                def patched_open():
                    if fail_proc_once[0]:
                        fail_proc_once[0] = False
                        return None
                    return orig_open()

                with mock.patch.object(self.ap, "open_inodes", side_effect=patched_open):
                    out = h.run(verdict_hook=hook, unlink_spy=unlink_spy)
                self.assertEqual(out["state"], "closed")
                # In every cell the db stays.
                self.assertTrue(os.path.lexists(t["db"]), f"{kind}/{moment} deleted target db")
                if moment != "after_first_before_db":
                    self.assertTrue(os.path.lexists(t["note"]), f"{kind}/{moment} deleted target note")
                    self.assertEqual(out["deleted"], 2)
                else:
                    self.assertFalse(os.path.lexists(t["note"]), f"{kind}/{moment} expected note deleted first")
                    self.assertEqual(out["deleted"], 3)
                # Neutral neighbour goes
                self.assertFalse(os.path.lexists(n["note"]))
                self.assertFalse(os.path.lexists(n["db"]))

    def test_manifest_missing_inode_or_ctime_stays(self):
        for field in ("st_ino", "ctime_ns"):
            with self.subTest(missing=field):
                r = self._subroot(f"noid-{field}")
                neutral_dir = os.path.join(r, "work", "neutral-proj")
                os.makedirs(neutral_dir, exist_ok=True)
                h = Harness(self.ap, r, [
                    (UUID_1, [f"file://{neutral_dir}"], b"no-id"),
                    (UUID_N, [f"file://{neutral_dir}"], b"good"),
                ])
                for row in h.rows:
                    if UUID_1 in row["path"] and row["path"].endswith("note.txt"):
                        row.pop(field)
                man_bytes = "".join(json.dumps(x, separators=(",", ":")) + "\n" for x in h.rows).encode()
                with gzip.open(os.path.join(h.state, f"{h.rid}.manifest.gz"), "wb") as gz:
                    gz.write(man_bytes)
                h.rec["sha256"] = hashlib.sha256(man_bytes).hexdigest()
                h.write_log([h.rec])
                out = h.run()
                self.assertEqual(out["state"], "closed")
                self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["note"]))
                self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]))
                self.assertFalse(os.path.lexists(h.unit_files[UUID_N]["db"]))

    def test_protected_words_and_places_after_upload_table(self):
        cells = [(w, p) for w in ALL_PROTECTED_WORDS for p in PLACES]
        self.assertEqual(len(cells), 28)
        for idx, (word, place) in enumerate(cells):
            with self.subTest(word=word, place=place):
                r = self._subroot(f"p-{idx}")
                neutral_dir = os.path.join(r, "work", "plain-proj")
                target_dir = os.path.join(r, "work", "slot-proj")
                os.makedirs(neutral_dir, exist_ok=True)
                os.makedirs(target_dir, exist_ok=True)
                # Initially uploaded while neutral!
                h = Harness(self.ap, r, [
                    (UUID_1, [f"file://{target_dir}"], b"target"),
                    (UUID_N, [f"file://{neutral_dir}"], b"neutral"),
                ])
                if place == "address":
                    # Update DB URI after upload? No, that changes ctime; instead place a protected word via
                    # a matching symlink/dir/remote/held, OR update manifest? For address, place the word in URI
                    # by re-creating db with protected URI and syncing manifest (simulates upload before rule).
                    prot_dir = os.path.join(r, "work", f"p-{word}-x")
                    os.makedirs(prot_dir, exist_ok=True)
                    _make_db(h.unit_files[UUID_1]["db"], [f"file://{prot_dir}"])
                    for row in h.rows:
                        if row["path"].endswith(f"{UUID_1}.db"):
                            row.update(_manifest_row(h.unit_files[UUID_1]["db"]))
                    man_bytes = "".join(json.dumps(x, separators=(",", ":")) + "\n" for x in h.rows).encode()
                    with gzip.open(os.path.join(h.state, f"{h.rid}.manifest.gz"), "wb") as gz:
                        gz.write(man_bytes)
                    h.rec["sha256"] = hashlib.sha256(man_bytes).hexdigest()
                    h.write_log([h.rec])
                elif place == "realpath":
                    real_prot = os.path.join(r, "real", f"dir-{word}-z")
                    os.makedirs(real_prot, exist_ok=True)
                    os.rmdir(target_dir)
                    os.symlink(real_prot, target_dir)
                elif place == "remote":
                    _make_git_repo(target_dir, f"https://example.invalid/org/{word}-repo.git")
                elif place == "held":
                    h.set_held([target_dir])
                out = h.run()
                self.assertEqual(out["state"], "closed")
                self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]), f"{word}/{place} deleted db")
                self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["note"]), f"{word}/{place} deleted note")
                self.assertFalse(os.path.lexists(h.unit_files[UUID_N]["db"]), f"{word}/{place} kept neutral")

    def test_extra_file_db_last_empty_dirs_and_mid_unit_change(self):
        # Extra file and extra symlink keep unit whole; clean unit removes empty brain/<sid>; DB goes last.
        r = self._subroot("extra")
        nd = os.path.join(r, "work", "plain")
        os.makedirs(nd, exist_ok=True)
        h = Harness(self.ap, r, [
            (UUID_1, [f"file://{nd}"], b"one"),
            (UUID_2, [f"file://{nd}"], b"two"),
            (UUID_N, [f"file://{nd}"], b"three"),
        ])
        _write_ts(os.path.join(h.unit_files[UUID_1]["brain"], "extra.txt"), b"x")
        os.symlink("/nonexistent", os.path.join(h.unit_files[UUID_2]["brain"], "extra.lnk"))
        unlinked = []
        out = h.run(unlink_spy=lambda name, _fd: unlinked.append(name))
        self.assertEqual(out["state"], "closed")
        self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]))
        self.assertTrue(os.path.lexists(h.unit_files[UUID_2]["db"]))
        self.assertEqual(unlinked, ["note.txt", f"{UUID_N}.db"])
        self.assertFalse(os.path.lexists(h.unit_files[UUID_N]["brain"]))

        # Mid-unit change: note.txt unlinked, db changed before its unlink -> unit stops, db stays, brain stays.
        r2 = self._subroot("mid")
        nd2 = os.path.join(r2, "work", "plain")
        os.makedirs(nd2, exist_ok=True)
        h2 = Harness(self.ap, r2, [(UUID_1, [f"file://{nd2}"], b"one")])
        db1 = h2.unit_files[UUID_1]["db"]

        def mutate_db_after_note(name, _fd):
            if name == "note.txt":
                st = os.lstat(db1)
                os.chmod(db1, 0o640)
                os.utime(db1, ns=(st.st_atime_ns, st.st_mtime_ns))

        out2 = h2.run(unlink_spy=mutate_db_after_note)
        self.assertEqual(out2["state"], "closed")
        self.assertFalse(os.path.lexists(h2.unit_files[UUID_1]["note"]))
        self.assertTrue(os.path.lexists(db1))
        self.assertTrue(os.path.lexists(h2.unit_files[UUID_1]["brain"]))
        self.assertEqual(out2["deleted"], 1)
        self.assertEqual(out2["kept_changed"], 1)

    def test_policy_table(self):
        cells = [(p, m) for p in BAD_POLICIES for m in POLICY_MOMENTS]
        self.assertEqual(len(cells), 21)
        for bad_kind, moment in cells:
            with self.subTest(policy=bad_kind, moment=moment):
                r = self._subroot(f"pol-{bad_kind}-{moment}")
                nd = os.path.join(r, "work", "plain")
                os.makedirs(nd, exist_ok=True)
                h = Harness(self.ap, r, [
                    (UUID_1, [f"file://{nd}"], b"one"),
                    (UUID_2, [f"file://{nd}"], b"two"),
                ])
                if moment == "before_run":
                    h.policies["pol-bad"] = _bad_policy_obj(bad_kind, "pol-bad")
                    if bad_kind == "missing":
                        h.policies.pop("pol-bad", None)
                    with self.assertRaises(self.ap.Stop) as ctx:
                        h.run(policy="pol-bad")
                    self.assertEqual(ctx.exception.exit_code, 2)
                    self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]))
                    self.assertTrue(os.path.lexists(h.unit_files[UUID_2]["db"]))
                    self.assertEqual(len(h.read_log()), 1)
                elif moment == "between_units":
                    h.policies["pol-t"] = _policy_obj("pol-t", expires_at="2026-12-20T08:00:05Z"
                                                      if bad_kind == "expired" else FUTURE_ISO)
                    clock = [100.0]

                    def mono():
                        return clock[0]

                    def after_first_db(name, _fd):
                        if name == f"{UUID_1}.db":
                            clock[0] = 106.0  # > 5 s elapsed
                            if bad_kind == "missing":
                                h.policies.pop("pol-t", None)
                            elif bad_kind != "expired":
                                h.policies["pol-t"] = _bad_policy_obj(bad_kind, "pol-t")

                    with self.assertRaises(self.ap.Stop) as ctx:
                        h.run(policy="pol-t", mono_fn=mono, unlink_spy=after_first_db)
                    self.assertEqual(ctx.exception.exit_code, 3)
                    self.assertFalse(os.path.lexists(h.unit_files[UUID_1]["db"]))
                    self.assertTrue(os.path.lexists(h.unit_files[UUID_2]["db"]))
                    last = h.last_rec()
                    self.assertEqual(last["state"], "restorable")
                    u1_bytes = sum(row["size"] for row in h.rows if UUID_1 in row["path"])
                    self.assertEqual(last["deleted"], 2)
                    self.assertEqual(last["bytes_freed"], u1_bytes)
                else:
                    # after_last_unlink_before_store: store fails at auto_prune, then a NEW valid policy closes!
                    h.policies["pol-t"] = _policy_obj("pol-t")
                    orig_on_apply = lambda at, _b: ("refused", "auto_prune_gate_refused") if at == "auto_prune_offload_archive" else None
                    h.on_apply = orig_on_apply
                    with self.assertRaises(self.ap.Stop) as ctx:
                        h.run(policy="pol-t")
                    self.assertEqual(ctx.exception.exit_code, 3)
                    mid = h.last_rec()
                    self.assertEqual(mid["state"], "pruned")
                    self.assertEqual(mid["prune_policy_id"], "pol-t")
                    self.assertEqual(mid["deleted"], 4)
                    self.assertEqual(mid["bytes_freed"], sum(row["size"] for row in h.rows))

                    # Now close with a NEW valid policy; nothing unlinked, sum preserved, new key recorded!
                    h.on_apply = None
                    h.policies["pol-new"] = _policy_obj("pol-new")
                    unlinked2 = []
                    closed = h.run(policy="pol-new", unlink_spy=lambda p, _f: unlinked2.append(p))
                    self.assertEqual(unlinked2, [])
                    self.assertEqual(closed["state"], "closed")
                    self.assertEqual(closed["prune_policy_id"], "pol-new")
                    self.assertEqual(closed["deleted"], 4)
                    self.assertEqual(closed["bytes_freed"], sum(row["size"] for row in h.rows))

    def test_finding3_pruned_finished_by_any_valid_policy(self):
        r = self._subroot("finding3")
        nd = os.path.join(r, "work", "plain")
        os.makedirs(nd, exist_ok=True)
        h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"one")], state="pruned",
                    extra_rec={"prune_policy_id": "pol-old", "deleted": 2, "bytes_freed": 500,
                               "client": "old-c", "agent": "old-a"})
        h.live_state = "restorable"
        h.policies["pol-new"] = _policy_obj("pol-new")
        unlinked = []
        out = h.run(policy="pol-new", client="new-c", agent="new-a", session="new-s",
                    unlink_spy=lambda p, _f: unlinked.append(p))
        self.assertEqual(unlinked, [])
        self.assertEqual(out["state"], "closed")
        self.assertEqual(out["prune_policy_id"], "pol-new")
        self.assertEqual(out["deleted"], 2)
        self.assertEqual(out["bytes_freed"], 500)
        # Verify policy & gate re-asked and both store actions applied with pol-new
        self.assertIn(("policy_get", "pol-new"), h.calls)
        self.assertTrue(any(c[0] == "ont_fn" and c[2]["policy_key"] == "pol-new" for c in h.calls))
        apply_pks = [
            (at, b["parameters"].get("policy_key") or b["parameters"].get("prune_policy_id"))
            for _, b, _ in h.applied for at in (b["action_type"],)
        ]
        self.assertEqual(apply_pks, [
            ("auto_prune_offload_archive", "pol-new"),
            ("close_offload_archive", "pol-new"),
        ])

    def test_store_refuses_or_unreadable_table(self):
        cells = [(s, m) for s in STORE_STAGES for m in STORE_MODES]
        self.assertEqual(len(cells), 6)
        for stage, mode in cells:
            with self.subTest(stage=stage, mode=mode):
                r = self._subroot(f"store-{stage}-{mode}")
                nd = os.path.join(r, "work", "plain")
                os.makedirs(nd, exist_ok=True)
                h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"payload")])
                want_res = ("refused", "store_boom") if mode == "refused" else ("unreadable", None)
                if stage == "gate":
                    h.gate_result = want_res
                    with self.assertRaises(self.ap.Stop) as ctx:
                        h.run()
                    self.assertEqual(ctx.exception.exit_code, 2)
                    self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]))
                    h.gate_result = ("ok", "ok")
                elif stage == "prune_action":
                    h.on_apply = lambda at, _b: want_res if at == "auto_prune_offload_archive" else None
                    with self.assertRaises(self.ap.Stop) as ctx:
                        h.run()
                    self.assertEqual(ctx.exception.exit_code, 3)
                    self.assertEqual(h.last_rec()["state"], "pruned")
                    h.on_apply = None
                else:
                    h.on_apply = lambda at, _b: want_res if at == "close_offload_archive" else None
                    with self.assertRaises(self.ap.Stop) as ctx:
                        h.run()
                    self.assertEqual(ctx.exception.exit_code, 3)
                    self.assertEqual(h.last_rec()["state"], "pruned")
                    h.on_apply = None

                closed = h.run()
                self.assertEqual(closed["state"], "closed")
                self.assertEqual(closed["deleted"], 2)
                self.assertEqual(closed["bytes_freed"], sum(row["size"] for row in h.rows))

    def test_stop_sigterm_and_killed_after_unlink_resume(self):
        # STOP between two units
        r = self._subroot("stop")
        nd = os.path.join(r, "work", "plain")
        os.makedirs(nd, exist_ok=True)
        h = Harness(self.ap, r, [
            (UUID_1, [f"file://{nd}"], b"first"),
            (UUID_2, [f"file://{nd}"], b"second"),
        ])
        stop_file = os.path.join(h.state, "STOP")

        def write_stop(name, _fd):
            if name == f"{UUID_1}.db":
                _write_ts(stop_file, b"")

        with self.assertRaises(self.ap.Stop) as ctx:
            h.run(unlink_spy=write_stop)
        self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (3, "stopped"))
        mid = h.last_rec()
        u1_bytes = sum(row["size"] for row in h.rows if UUID_1 in row["path"])
        self.assertEqual((mid["state"], mid["deleted"], mid["bytes_freed"]), ("restorable", 2, u1_bytes))
        os.unlink(stop_file)
        done = h.run()
        self.assertEqual(done["state"], "closed")
        self.assertEqual(done["deleted"], 4)
        self.assertEqual(done["already_absent"], 2)
        self.assertEqual(done["bytes_freed"], sum(row["size"] for row in h.rows))

        # SIGTERM between two units
        r2 = self._subroot("sigterm")
        nd2 = os.path.join(r2, "work", "plain")
        os.makedirs(nd2, exist_ok=True)
        h2 = Harness(self.ap, r2, [
            (UUID_1, [f"file://{nd2}"], b"first"),
            (UUID_2, [f"file://{nd2}"], b"second"),
        ])

        def raise_sigterm(args, _res):
            if args[1] == UUID_2:
                raise SystemExit(128 + signal.SIGTERM)

        with self.assertRaises(SystemExit) as sctx:
            h2.run(verdict_hook=raise_sigterm)
        self.assertEqual(sctx.exception.code, 128 + signal.SIGTERM)
        mid2 = h2.last_rec()
        self.assertEqual((mid2["state"], mid2["deleted"], mid2["bytes_freed"]), ("restorable", 2, u1_bytes))
        done2 = h2.run()
        self.assertEqual(done2["state"], "closed")
        self.assertEqual(done2["deleted"], 4)
        self.assertEqual(done2["already_absent"], 2)
        self.assertEqual(done2["bytes_freed"], sum(row["size"] for row in h2.rows))

        # Killed after an unlink of note.txt (no partial saved) -> rerun counts note absent, deletes db, closes.
        r3 = self._subroot("killed-after-unlink")
        nd3 = os.path.join(r3, "work", "plain")
        os.makedirs(nd3, exist_ok=True)
        h3 = Harness(self.ap, r3, [(UUID_1, [f"file://{nd3}"], b"first")])
        os.unlink(h3.unit_files[UUID_1]["note"])
        db_bytes = next(row["size"] for row in h3.rows if row["path"].endswith(f"{UUID_1}.db"))
        done3 = h3.run()
        self.assertEqual(done3["state"], "closed")
        self.assertEqual(done3["already_absent"], 1)
        self.assertEqual(done3["deleted"], 1)
        self.assertEqual(done3["bytes_freed"], db_bytes)
        self.assertFalse(os.path.lexists(h3.unit_files[UUID_1]["brain"]))

    # spec: specs/ap/archive.md#R60
    # spec: specs/ap/archive.md#R64
    def test_held_empty_brain_dir_keeps_db_unit_whole(self):
        # Order G Walk 2 seed=37: unit with no brain/ files in manifest whose brain/<sid> dir is held.
        r = self._subroot("held-empty-brain")
        nd = os.path.join(r, "work", "plain")
        os.makedirs(nd, exist_ok=True)
        h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"ignored")])
        os.unlink(h.unit_files[UUID_1]["note"])
        os.rmdir(os.path.dirname(h.unit_files[UUID_1]["note"]))
        h.rows = [row for row in h.rows if row["path"].endswith(f"{UUID_1}.db")]
        man_bytes = "".join(json.dumps(row, separators=(",", ":")) + "\n" for row in h.rows).encode()
        h.sha = hashlib.sha256(man_bytes).hexdigest()
        with gzip.open(os.path.join(h.state, f"{h.rid}.manifest.gz"), "wb") as gz:
            gz.write(man_bytes)
        os.chmod(os.path.join(h.state, f"{h.rid}.manifest.gz"), 0o600)
        h.rec["files"] = len(h.rows)
        h.rec["bytes"] = sum(row["size"] for row in h.rows)
        h.rec["sha256"] = h.sha
        h.write_log([h.rec])
        h.set_held([h.unit_files[UUID_1]["brain"]])
        out = h.run()
        self.assertEqual(out["state"], "closed")
        self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]))
        self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["brain"]))
        self.assertEqual(out["deleted"], 0)
        self.assertEqual(out["kept_held"], 1)

    # spec: specs/ap/archive.md#R64
    def test_reopened_mid_delete_stops_after_two_files(self):
        for kind in ("active_id", "wal_bytes", "db_open"):
            with self.subTest(kind=kind):
                r = self._subroot(f"reopen-{kind}")
                nd = os.path.join(r, "work", "plain")
                os.makedirs(nd, exist_ok=True)
                h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"f0")])
                brain = h.unit_files[UUID_1]["brain"]
                sub = os.path.dirname(h.unit_files[UUID_1]["note"])
                extra_files = [h.unit_files[UUID_1]["note"]]
                for i in range(1, 6):
                    extra_files.append(_write_ts(os.path.join(sub, f"f{i}.txt"), f"file-{i}".encode()))
                os.utime(sub, (OLD_TS, OLD_TS))
                os.utime(brain, (OLD_TS, OLD_TS))
                h.rows = [_manifest_row(p) for p in extra_files + [h.unit_files[UUID_1]["db"]]]
                h.rows.sort(key=lambda row: row["path"])
                self.assertEqual(len(h.rows), 7)
                man_bytes = "".join(json.dumps(row, separators=(",", ":")) + "\n" for row in h.rows).encode()
                h.sha = hashlib.sha256(man_bytes).hexdigest()
                with gzip.open(os.path.join(h.state, f"{h.rid}.manifest.gz"), "wb") as gz:
                    gz.write(man_bytes)
                os.chmod(os.path.join(h.state, f"{h.rid}.manifest.gz"), 0o600)
                h.rec.update(files=len(h.rows), bytes=sum(row["size"] for row in h.rows), sha256=h.sha)
                h.write_log([h.rec])

                clock, holder, unlinked, fired = [100.0], [], [], [False]

                def spy(name, _fd):
                    unlinked.append(name)
                    if len(unlinked) == 2 and not fired[0]:
                        fired[0] = True
                        if kind == "db_open":
                            p = subprocess.Popen([sys.executable, "-c", "import os,sys; fd=os.open(sys.argv[1],os.O_RDONLY); print('r',flush=True); sys.stdin.readline()", h.unit_files[UUID_1]["db"]], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
                            assert p.stdout.readline().strip() == "r"
                            holder.append(p)
                        else:
                            self._apply_recheck_mutation(kind, h, UUID_1)
                        if kind == "active_id":
                            clock[0] += 1.0

                try:
                    out = h.run(mono_fn=lambda: clock[0], unlink_spy=spy)
                finally:
                    for p in holder:
                        p.stdin.close(); p.stdout.close(); p.wait(timeout=5)
                all_paths = extra_files + [h.unit_files[UUID_1]["db"]]
                gone = [p for p in all_paths if not os.path.lexists(p)]
                kept = [p for p in all_paths if os.path.lexists(p)]
                self.assertEqual(out["state"], "closed")
                self.assertEqual(out["deleted"], 2, f"{kind}: unlinked={unlinked}")
                self.assertEqual(len(gone), 2, f"{kind}: gone={gone}")
                self.assertEqual(len(kept), 5, f"{kind}: kept={kept}")
                self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]))
                if kind in ("active_id", "db_open"):
                    self.assertEqual(out["kept_protected"], 5)
                    self.assertEqual(out.get("kept_held", 0), 0)
                else:
                    self.assertEqual(out["kept_with_session"], 5)
                    self.assertEqual(out.get("kept_held", 0), 5)

    # spec: specs/ap/archive.md#R60
    # spec: specs/ap/archive.md#R64
    def test_held_empty_dir_left_when_files_already_gone(self):
        r = self._subroot("held-empty-absent")
        nd = os.path.join(r, "work", "plain")
        os.makedirs(nd, exist_ok=True)
        h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"gone")])
        brain = h.unit_files[UUID_1]["brain"]
        held_sub = os.path.join(brain, "held-sub")
        other_sub = os.path.join(brain, "other-sub")
        os.makedirs(held_sub)
        os.makedirs(other_sub)
        os.unlink(h.unit_files[UUID_1]["note"])
        os.unlink(h.unit_files[UUID_1]["db"])
        h.set_held([held_sub])
        out = h.run()
        self.assertEqual(out["state"], "closed")
        self.assertEqual(out["deleted"], 0)
        self.assertEqual(out["already_absent"], 2)
        self.assertTrue(os.path.lexists(held_sub))
        self.assertTrue(os.path.lexists(brain))
        self.assertFalse(os.path.lexists(other_sub))

    def test_drive_object_table(self):
        self.assertEqual(len(DRIVE_FAULTS), 3)
        for fault in DRIVE_FAULTS:
            with self.subTest(fault=fault):
                r = self._subroot(f"drv-{fault}")
                nd = os.path.join(r, "work", "plain")
                os.makedirs(nd, exist_ok=True)
                h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"one")])
                if fault == "gone":
                    h.listing = []
                elif fault == "other_size":
                    h.listing[0]["Size"] = 9999
                elif fault == "other_md5":
                    h.listing[0]["Hashes"]["md5"] = "ff" * 16
                with self.assertRaises(self.ap.Stop) as ctx:
                    h.run()
                self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "readback_mismatch"))
                self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]))
                self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["note"]))

    def test_dry_run_writes_nothing(self):
        r = self._subroot("dry-run")
        nd = os.path.join(r, "work", "plain")
        os.makedirs(nd, exist_ok=True)
        h = Harness(self.ap, r, [
            (UUID_1, [f"file://{nd}"], b"goes"),
            (UUID_2, [f"file://{nd}"], b"changed"),
            (UUID_3, [f"file://{nd}"], b"extra"),
        ])
        st = os.lstat(h.unit_files[UUID_2]["note"])
        os.chmod(h.unit_files[UUID_2]["note"], 0o640)
        os.utime(h.unit_files[UUID_2]["note"], ns=(st.st_atime_ns, st.st_mtime_ns))
        _write_ts(os.path.join(h.unit_files[UUID_3]["brain"], "stray.txt"), b"x")

        before_state = _snapshot_tree(h.state)
        before_agy = _snapshot_tree(h.agy)
        out = h.run(dry_run=True)
        self.assertEqual(_snapshot_tree(h.state), before_state)
        self.assertEqual(_snapshot_tree(h.agy), before_agy)
        self.assertEqual(h.applied, [])
        self.assertTrue(out["dry_run"])
        self.assertEqual(out["units"], 1)
        self.assertEqual(out["files"], 2)
        self.assertEqual(out["bytes"], sum(row["size"] for row in h.rows if UUID_1 in row["path"]))
        self.assertGreater(out["reasons"].get("changed", 0), 0)
        self.assertGreater(out["reasons"].get("extra_file", 0), 0)

    # spec: specs/ap/archive.md#R64
    def test_prune_never_deletes_outside_the_conversations(self):
        def rewrite_manifest(h, rows):
            rows = sorted(rows, key=lambda row: row["path"])
            h.rows = rows
            man_bytes = "".join(json.dumps(row, separators=(",", ":")) + "\n" for row in rows).encode()
            h.sha = hashlib.sha256(man_bytes).hexdigest()
            with gzip.open(os.path.join(h.state, f"{h.rid}.manifest.gz"), "wb") as gz:
                gz.write(man_bytes)
            os.chmod(os.path.join(h.state, f"{h.rid}.manifest.gz"), 0o600)
            h.rec.update(files=len(rows), bytes=sum(row["size"] for row in rows), sha256=h.sha)
            h.write_log([h.rec])

        def read_bytes(path):
            self.assertTrue(os.path.lexists(path), f"missing {path}")
            self.assertFalse(os.path.islink(path), f"unexpected symlink {path}")
            with open(path, "rb") as f:
                return f.read()

        with self.subTest(cell="a_outside_rows_beside_good_conversation"):
            r = self._subroot("outside-a")
            nd = os.path.join(r, "work", "plain")
            os.makedirs(nd, exist_ok=True)
            protected = [
                (".claude-api/x", b"claude-api-bytes"),
                (".hindsight-recovery/x", b"hindsight-bytes"),
                ("platforms/agent-vps-operations/AGENTS.md", b"agents-md-bytes"),
                (".gemini/other/x", b"gemini-other-bytes"),
                (".gemini/antigravity-cli/settings.json", b'{"settings":true}'),
            ]
            prot_files = [(_write_ts(os.path.join(r, rel_p), body), body) for rel_p, body in protected]
            h = Harness(self.ap, r, [(UUID_N, [f"file://{nd}"], b"good-bytes")])
            rewrite_manifest(h, h.rows + [_manifest_row(p) for p, _ in prot_files])

            out = h.run()
            self.assertEqual(out["state"], "closed")
            for p, body in prot_files:
                self.assertEqual(read_bytes(p), body, f"outside file altered or missing: {p}")
            self.assertFalse(os.path.lexists(h.unit_files[UUID_N]["note"]))
            self.assertFalse(os.path.lexists(h.unit_files[UUID_N]["db"]))
            self.assertFalse(os.path.lexists(h.unit_files[UUID_N]["brain"]))
            self.assertEqual(out["deleted"], 2)
            self.assertEqual(out["kept_protected"], len(prot_files))

        with self.subTest(cell="b_dotdot_row_from_conversation"):
            r = self._subroot("outside-b")
            nd = os.path.join(r, "work", "plain")
            os.makedirs(nd, exist_ok=True)
            target_body = b"outside-dotdot-target"
            target = _write_ts(os.path.join(r, ".hindsight-recovery", "target.txt"), target_body)
            h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"unit-note")])
            brain = h.unit_files[UUID_1]["brain"]
            rel_up = os.path.relpath(target, brain)
            self.assertIn("..", rel_up.split("/"))
            dotdot_path = f"{brain.lstrip('/')}/{rel_up}"
            self.assertEqual(os.path.normpath("/" + dotdot_path), os.path.normpath(target))
            dotdot_row = _manifest_row(target)
            dotdot_row["path"] = dotdot_path
            rewrite_manifest(h, h.rows + [dotdot_row])

            out = h.run()
            self.assertEqual(out["state"], "closed")
            self.assertEqual(read_bytes(target), target_body)
            self.assertEqual(out["deleted"], 0)
            self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]))
            self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["note"]))

        with self.subTest(cell="c_brain_dir_replaced_by_symlink"):
            r = self._subroot("outside-c")
            nd = os.path.join(r, "work", "plain")
            os.makedirs(nd, exist_ok=True)
            note_body = b"behind-symlink-bytes"
            h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], note_body)])
            brain = h.unit_files[UUID_1]["brain"]
            orig_note_row = next(row for row in h.rows if row["path"].endswith("note.txt"))
            outside_dir = os.path.join(r, ".hindsight-recovery", "moved-brain")
            os.makedirs(os.path.dirname(outside_dir), exist_ok=True)
            os.rename(brain, outside_dir)
            os.symlink(outside_dir, brain)
            outside_note = os.path.join(outside_dir, "sub", "note.txt")
            st_after = os.lstat(outside_note)
            self.assertEqual(
                (st_after.st_ino, st_after.st_size, st_after.st_mtime_ns, st_after.st_ctime_ns),
                (orig_note_row["st_ino"], orig_note_row["size"], orig_note_row["mtime_ns"], orig_note_row["ctime_ns"]),
            )

            out = h.run()
            self.assertEqual(out["state"], "closed")
            self.assertEqual(read_bytes(outside_note), note_body)
            self.assertTrue(os.path.islink(brain))
            self.assertEqual(out["deleted"], 0)
            self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]))

        with self.subTest(cell="d_second_hard_link_in_hindsight_recovery"):
            r = self._subroot("outside-d")
            nd = os.path.join(r, "work", "plain")
            os.makedirs(nd, exist_ok=True)
            note_body = b"hardlinked-bytes"
            h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], note_body)])
            note = h.unit_files[UUID_1]["note"]
            second = os.path.join(r, ".hindsight-recovery", "linked-note.txt")
            os.makedirs(os.path.dirname(second), exist_ok=True)
            os.link(note, second)
            rewrite_manifest(h, [_manifest_row(note), _manifest_row(h.unit_files[UUID_1]["db"])])
            self.assertEqual(os.lstat(note).st_nlink, 2)
            self.assertEqual(os.lstat(note).st_ino, os.lstat(second).st_ino)

            out = h.run()
            self.assertEqual(out["state"], "closed")
            self.assertEqual(read_bytes(note), note_body)
            self.assertEqual(read_bytes(second), note_body)
            self.assertEqual(out["deleted"], 0)
            self.assertTrue(os.path.lexists(h.unit_files[UUID_1]["db"]))


import re as _re

_REQ_ID_RE = _re.compile(r"^[A-Za-z0-9._-]{1,64}$")
B2_STORE_STATES = ("restorable", "pruned_old", "pruned_new", "closed", "unreadable")
B2_POLICIES = ("same_valid", "same_expired", "new_valid", "none_valid")


class SchemaFakeStore:
    """Fake store implementing the three rules from ontology/work.schema.json and action.md R9-R11."""

    def __init__(self, state, prune_policy_id=None, policies=None, archive_class="agy-sessions",
                 gate_override=None, readable=True):
        self.state = state
        self.prune_policy_id = prune_policy_id
        self.policies = dict(policies or {})
        self.archive_class = archive_class
        self.gate_override = gate_override
        self.readable = readable
        self.action_log = {}  # action_id -> (action_type, canonical_params)
        self.calls = []
        self.applied = []

    def _head_val(self, obj, name):
        return obj["observations"][0]["fields"].get(name, {}).get("value")

    def _action_id(self, client, agent, req_id):
        parts = [client or "", agent or "", req_id]
        raw = b"".join(f"{len(p.encode())}:".encode() + p.encode() for p in parts)
        return "act-rq-" + hashlib.sha256(raw).hexdigest()[:32]

    def _gate_ok(self, policy_key):
        pol = self.policies.get(policy_key)
        if pol is None:
            return "policy_or_archive_missing"
        if self._head_val(pol, "status") != "active":
            return "policy_not_active"
        if self._head_val(pol, "mode") != "enforce":
            return "policy_not_enforced"
        exp = self._head_val(pol, "expires_at")
        if not exp or exp <= NOW_ISO:
            return "policy_expired"
        if self.archive_class not in (self._head_val(pol, "classes") or []):
            return "class_not_in_policy"
        if self.state != "restorable":
            return "archive_state_invalid"
        if self.gate_override:
            return self.gate_override
        return "ok"

    def _check_replay(self, client, agent, req_id, action_type, params):
        if not isinstance(req_id, str) or not _REQ_ID_RE.match(req_id):
            return ("refused", "invalid_request"), None
        aid = self._action_id(client, agent, req_id)
        canon = json.dumps(params, sort_keys=True, separators=(",", ":"))
        prev = self.action_log.get(aid)
        if prev is not None:
            if prev == (action_type, canon):
                return ("ok", {"outcome": "already_applied"}), aid
            return ("refused", "request_id_reused"), aid
        return None, (aid, action_type, canon)

    def raw_envelope(self, args, body, role_env=None):
        oid = body.get("id") or {}
        ot = oid.get("object_type")
        if args == ["get"] and ot == "standing_prune_policy":
            pk = oid["native_key"]
            self.calls.append(("policy_get", pk))
            obj = self.policies.get(pk)
            if obj is None:
                return "refused", {"status": "refused", "code": "unavailable"}
            return "ok", {"status": "ok", "schema": {"work": {"version": 62}}, "result": {"objects": [obj]}}
        if args == ["get"] and ot == "offload_archive":
            self.calls.append(("archive_get", oid.get("native_key")))
            if not self.readable:
                return "unreadable", None
            fields = {"state": {"kind": "value", "value": self.state}}
            if self.prune_policy_id is not None:
                fields["prune_policy_id"] = {"kind": "value", "value": self.prune_policy_id}
            return "ok", {
                "status": "ok",
                "schema": {"work": {"version": 62}},
                "result": {"objects": [{
                    "id": oid,
                    "head": 1,
                    "observations": [{"revision": 1, "fields": fields}],
                }]},
            }
        raise AssertionError((args, body))

    def ont_fn(self, name, parameters, role_env=None):
        self.calls.append(("ont_fn", name, dict(parameters)))
        if not self.readable:
            return "unreadable", None
        if name == "sql_auto_prune_gate_ok":
            return "ok", self._gate_ok(parameters.get("policy_key"))
        raise AssertionError((name, parameters))

    def ont(self, args, body, role_env=None):
        at = body.get("action_type")
        params = body.get("parameters") or {}
        req_id = body.get("request_id")
        client = args[args.index("--client") + 1] if "--client" in args else "cli"
        agent = body.get("agent", "")
        self.calls.append(("ont_apply", at, req_id, dict(params)))
        replay, entry = self._check_replay(client, agent, req_id, at, params)
        if replay is not None:
            return replay
        if at == "auto_prune_offload_archive":
            pk = params.get("policy_key")
            pol = self.policies.get(pk)
            if pol is None or self._head_val(pol, "policy_key") != pk or self._gate_ok(pk) != "ok":
                return "refused", "auto_prune_gate_refused"
            self.state = "pruned"
            self.prune_policy_id = pk
        elif at == "close_offload_archive":
            pk = params.get("prune_policy_id")
            if self.state != "pruned":
                return "refused", "archive_close_precondition"
            if not pk or "owner_word" in params or not self.prune_policy_id or self.prune_policy_id != pk:
                return "refused", "archive_close_owner_word"
            self.state = "closed"
        else:
            return "refused", "unknown_action"
        aid, at_, canon = entry
        self.action_log[aid] = (at_, canon)
        self.applied.append((at, req_id, dict(params)))
        return "ok", {"outcome": "applied"}


class PrunedFinishOrderB2Tests(unittest.TestCase):
    def setUp(self):
        self.ap = _load_ap()
        self.tmp = tempfile.TemporaryDirectory(prefix="ap-b2-pruned-")
        self.addCleanup(self.tmp.cleanup)

    def _setup_case(self, name, store_state, policy_case, extra_rec=None, rid=None, gate_override=None):
        r = os.path.join(self.tmp.name, name)
        nd = os.path.join(r, "work", "plain")
        os.makedirs(nd, exist_ok=True)
        rec_extra = {"prune_policy_id": "pol-old", "deleted": 2, "bytes_freed": 500,
                     "client": "old-c", "agent": "old-a"}
        if extra_rec:
            rec_extra.update(extra_rec)
        kwargs = {"state": "pruned", "extra_rec": rec_extra}
        if rid is not None:
            kwargs["rid"] = rid
        h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"keep-me")], **kwargs)
        policies = {
            "same_valid": ("pol-old", {"pol-old": _policy_obj("pol-old")}),
            "same_expired": ("pol-old", {"pol-old": _policy_obj("pol-old", expires_at=PAST_ISO)}),
            "new_valid": ("pol-new", {
                "pol-old": _policy_obj("pol-old", expires_at=PAST_ISO),
                "pol-new": _policy_obj("pol-new"),
            }),
            "none_valid": ("pol-missing", {"pol-old": _policy_obj("pol-old", expires_at=PAST_ISO)}),
        }
        cli_key, pol_map = policies[policy_case]
        st_map = {
            "restorable": ("restorable", None, True),
            "pruned_old": ("pruned", "pol-old", True),
            "pruned_new": ("pruned", "pol-new", True),
            "closed": ("closed", "pol-old", True),
            "unreadable": (None, None, False),
        }
        st, spk, readable = st_map[store_state]
        store = SchemaFakeStore(st, prune_policy_id=spk, policies=pol_map,
                                gate_override=gate_override, readable=readable)
        return h, store, cli_key

    def _run_with_store(self, h, store, cli_key, client="c1", agent="a1", session="s1", dry_run=False):
        unlinked = []
        ap = self.ap
        orig_unlink = os.unlink
        saved_states = []
        orig_lock = ap.State.lock

        def spy(path, *a, **kw):
            unlinked.append(path)
            return orig_unlink(path, *a, **kw)

        def track_lock(st_self):
            orig_lock(st_self)
            saved_states.append(st_self)

        patches = [
            mock.patch.dict(os.environ, h.env(), clear=True),
            mock.patch.object(ap, "ont_raw_envelope", side_effect=store.raw_envelope),
            mock.patch.object(ap, "ont_fn", side_effect=store.ont_fn),
            mock.patch.object(ap, "ont", side_effect=store.ont),
            mock.patch.object(ap, "list_remote", side_effect=h.fake_list_remote),
            mock.patch.object(ap.os, "unlink", side_effect=spy),
            mock.patch.object(ap.State, "lock", track_lock),
        ]
        try:
            for p in patches:
                p.start()
            try:
                out = ap.do_prune_policy(h.rid, h.opts(cli_key, client, agent, session, dry_run))
                return "ok", out, unlinked
            except ap.Stop as s:
                return "stop", s, unlinked
        finally:
            for p in reversed(patches):
                p.stop()
            for s in saved_states:
                s.unlock()

    def test_pruned_finish_matrix(self):
        cells = [(s, p) for s in B2_STORE_STATES for p in B2_POLICIES]
        self.assertEqual(len(cells), 20)
        for store_state, policy_case in cells:
            with self.subTest(store=store_state, policy=policy_case):
                h, store, cli_key = self._setup_case(f"m-{store_state}-{policy_case}", store_state, policy_case)
                files_before = _snapshot_tree(h.agy)
                log_before = h.read_log()

                kind, res, unlinked = self._run_with_store(h, store, cli_key)
                self.assertEqual(unlinked, [])
                self.assertEqual(_snapshot_tree(h.agy), files_before)
                last = h.last_rec()
                self.assertEqual((last["deleted"], last["bytes_freed"]), (2, 500))
                self.assertTrue(store.calls and store.calls[0][0] == "archive_get", store.calls)

                if store_state == "restorable":
                    if policy_case in ("same_valid", "new_valid"):
                        self.assertEqual(kind, "ok")
                        self.assertEqual(res["state"], "closed")
                        self.assertEqual(res["prune_policy_id"], cli_key)
                        self.assertEqual([(a[0], a[2].get("policy_key") or a[2].get("prune_policy_id")) for a in store.applied], [
                            ("auto_prune_offload_archive", cli_key),
                            ("close_offload_archive", cli_key),
                        ])
                        self.assertEqual(store.state, "closed")
                    else:
                        want_code = "policy_expired" if policy_case == "same_expired" else "policy_missing"
                        self.assertEqual(kind, "stop")
                        self.assertEqual((res.exit_code, res.code), (2, want_code))
                        self.assertEqual(store.applied, [])
                        self.assertEqual(h.read_log(), log_before)
                elif store_state in ("pruned_old", "pruned_new"):
                    want_key = "pol-old" if store_state == "pruned_old" else "pol-new"
                    self.assertEqual(kind, "ok")
                    self.assertEqual(res["state"], "closed")
                    self.assertEqual(res["prune_policy_id"], want_key)
                    self.assertFalse(any(c[0] in ("policy_get", "ont_fn") for c in store.calls), store.calls)
                    self.assertEqual([(a[0], a[2].get("prune_policy_id")) for a in store.applied], [
                        ("close_offload_archive", want_key),
                    ])
                    self.assertEqual(store.state, "closed")
                elif store_state == "closed":
                    self.assertEqual(kind, "ok")
                    self.assertEqual(res["state"], "closed")
                    self.assertEqual(res["prune_policy_id"], "pol-old")
                    self.assertFalse(any(c[0] in ("policy_get", "ont_fn") for c in store.calls), store.calls)
                    self.assertEqual(store.applied, [])
                    self.assertEqual(store.state, "closed")
                else:  # unreadable
                    self.assertEqual(kind, "stop")
                    self.assertEqual((res.exit_code, res.code), (2, "store_unreadable"))
                    self.assertFalse(any(c[0] in ("policy_get", "ont_fn") for c in store.calls), store.calls)
                    self.assertEqual(store.applied, [])
                    self.assertEqual(h.read_log(), log_before)

                # Second call afterwards changes nothing.
                log_after_1 = h.read_log()
                applied_after_1 = list(store.applied)
                state_after_1 = store.state
                kind2, res2, unlinked2 = self._run_with_store(h, store, cli_key)
                self.assertEqual(unlinked2, [])
                self.assertEqual(_snapshot_tree(h.agy), files_before)
                self.assertEqual(h.read_log(), log_after_1)
                self.assertEqual(store.applied, applied_after_1)
                self.assertEqual(store.state, state_after_1)
                self.assertEqual(kind2, "stop")
                self.assertEqual(res2.exit_code, 2)

    def test_pruned_other_store_state_and_missing_store_policy(self):
        for bad_state in ("uploaded", "verified", "uploading", "abandoned", None):
            with self.subTest(store_state=bad_state):
                h, store, cli_key = self._setup_case(f"other-{bad_state}", "restorable", "same_valid")
                store.state = bad_state
                files_before = _snapshot_tree(h.agy)
                log_before = h.read_log()
                kind, res, unlinked = self._run_with_store(h, store, cli_key)
                self.assertEqual((kind, unlinked), ("stop", []))
                self.assertEqual((res.exit_code, res.code), (2, "archive_state_invalid"))
                self.assertEqual([c[0] for c in store.calls], ["archive_get"])
                self.assertEqual(store.applied, [])
                self.assertEqual(h.read_log(), log_before)
                self.assertEqual(_snapshot_tree(h.agy), files_before)

        # Store says pruned without prune_policy_id
        h, store, cli_key = self._setup_case("pruned-no-key", "pruned_old", "same_valid")
        store.prune_policy_id = None
        log_before = h.read_log()
        kind, res, unlinked = self._run_with_store(h, store, cli_key)
        self.assertEqual((kind, unlinked), ("stop", []))
        self.assertEqual((res.exit_code, res.code), (2, "archive_state_invalid"))
        self.assertEqual([c[0] for c in store.calls], ["archive_get"])
        self.assertEqual(store.applied, [])
        self.assertEqual(h.read_log(), log_before)

    def test_pruned_gate_refusal_exits_2_and_later_run_finishes(self):
        for word in ("grace_not_elapsed", "bytes_day_exceeded", "bytes_cycle_exceeded", "active_hold_blocks_prune"):
            with self.subTest(gate_word=word):
                h, store, cli_key = self._setup_case(f"gate-{word}", "restorable", "same_valid", gate_override=word)
                files_before = _snapshot_tree(h.agy)
                log_before = h.read_log()
                kind, res, unlinked = self._run_with_store(h, store, cli_key)
                self.assertEqual((kind, unlinked), ("stop", []))
                self.assertEqual((res.exit_code, res.code), (2, word))
                self.assertEqual(h.last_rec()["state"], "pruned")
                self.assertEqual(h.read_log(), log_before)
                self.assertEqual(_snapshot_tree(h.agy), files_before)
                self.assertEqual(store.applied, [])

                # Gate clears -> later run finishes to closed
                store.gate_override = None
                kind2, res2, unlinked2 = self._run_with_store(h, store, cli_key)
                self.assertEqual((kind2, unlinked2), ("ok", []))
                self.assertEqual(res2["state"], "closed")
                self.assertEqual((res2["deleted"], res2["bytes_freed"]), (2, 500))
                self.assertEqual(_snapshot_tree(h.agy), files_before)

    def test_request_id_distinct_across_policies_and_bounded(self):
        for label, rid in (
            ("normal", "agy-sessions-older-1d-20261220T080000Z-abcdef01"),
            ("long", "agy-sessions-older-1d-20261220T080000Z-" + "a" * 50),
        ):
            with self.subTest(rid_kind=label):
                h, store, _ = self._setup_case(f"reqid-{label}", "restorable", "new_valid", rid=rid)
                store.policies["pol-old"] = _policy_obj("pol-old")
                # First policy applied on the archive (same client="c1", agent="a1")
                b1 = self.ap._policy_action_body(
                    "auto_prune_offload_archive", "-auto-prune",
                    dict(h.last_rec(), client="c1"), "pol-old", "a1", "s1",
                )
                self.assertRegex(b1["request_id"], _REQ_ID_RE)
                k1, g1 = store.ont(["action", "apply", "--client", "c1"], b1, role_env="prune_runner")
                self.assertEqual((k1, g1), ("ok", {"outcome": "applied"}))

                # Suppose the archive is restorable again while action_log keeps the pol-old entry.
                store.state = "restorable"
                store.prune_policy_id = None
                kind, res, unlinked = self._run_with_store(h, store, "pol-new", client="c1", agent="a1", session="s1")
                self.assertEqual((kind, unlinked), ("ok", []))
                self.assertEqual(res["state"], "closed")
                self.assertEqual(res["prune_policy_id"], "pol-new")
                self.assertEqual(store.state, "closed")
                # Second policy's auto_prune and close were both applied with distinct valid request_ids.
                self.assertEqual([a[0] for a in store.applied], [
                    "auto_prune_offload_archive",
                    "auto_prune_offload_archive",
                    "close_offload_archive",
                ])
                r_old, r_new, r_close = [a[1] for a in store.applied]
                for rq in (r_old, r_new, r_close):
                    self.assertRegex(rq, _REQ_ID_RE)
                self.assertNotEqual(r_old, r_new)
                self.assertNotEqual(r_new, r_close)
                self.assertNotEqual(r_old, r_close)

                # Retry same policy body is idempotent already_applied
                b2_again = self.ap._policy_action_body(
                    "auto_prune_offload_archive", "-auto-prune",
                    dict(h.rec, client="c1"), "pol-new", "a1", "s1",
                )
                self.assertEqual(b2_again["request_id"], r_new)
                k_rep, g_rep = store.ont(["action", "apply", "--client", "c1"], b2_again, role_env="prune_runner")
                self.assertEqual((k_rep, g_rep), ("ok", {"outcome": "already_applied"}))

    def test_prove_restorable_heals_store_behind_without_download_or_log_write(self):
        cases = (
            ("store_verified_crash_before_send", "verified", True, None, "applied"),
            ("store_verified_crash_after_apply", "verified", True, None, "already_applied"),
            ("store_already_restorable", "restorable", True, None, None),
            ("store_uploaded", "uploaded", True, (2, "archive_state_invalid"), None),
            ("store_closed", "closed", True, (2, "archive_state_invalid"), None),
            ("store_unreadable", "verified", False, (2, "store_unreadable"), None),
        )
        for name, live_st, live_ok, want_err, outcome in cases:
            with self.subTest(case=name):
                r = os.path.join(self.tmp.name, f"prove-heal-{name}")
                os.makedirs(r, exist_ok=True)
                h = Harness(self.ap, r, [], state="restorable")
                log_before = (h.state + "/log.jsonl")
                with open(log_before, "rb") as f:
                    raw_before = f.read()
                sent = []
                store_state = [live_st]

                def fake_ont(args, body, role_env=None):
                    sent.append((args, body, role_env))
                    store_state[0] = "restorable"
                    return "ok", {"outcome": outcome or "applied"}

                def fake_live(_rec):
                    return (store_state[0], None, live_ok)

                env = dict(h.env(), AP_ARCHIVE_RECORD="1")
                saved_states = []
                orig_lock = self.ap.State.lock

                def track_lock(st_self):
                    orig_lock(st_self)
                    saved_states.append(st_self)

                with mock.patch.dict(os.environ, env, clear=True), \
                     mock.patch.object(self.ap, "_live_archive_info", side_effect=fake_live), \
                     mock.patch.object(self.ap, "ont", side_effect=fake_ont), \
                     mock.patch.object(self.ap, "fetch_prove_key", side_effect=AssertionError("must not fetch key")), \
                     mock.patch.object(self.ap, "read_back", side_effect=AssertionError("must not download")), \
                     mock.patch.object(self.ap.State, "lock", track_lock):
                    try:
                        if want_err is not None:
                            with self.assertRaises(self.ap.Stop) as ctx:
                                self.ap.do_prove(h.rid)
                            self.assertEqual((ctx.exception.exit_code, ctx.exception.code), want_err)
                            self.assertEqual(sent, [])
                        else:
                            out = self.ap.do_prove(h.rid)
                            self.assertEqual(out["id"], h.rid)
                            self.assertEqual(out["state"], "restorable")
                            if live_st == "verified":
                                self.assertEqual(len(sent), 1)
                                body = sent[0][1]
                                self.assertEqual(body["action_type"], "record_offload_archive")
                                self.assertEqual(body["request_id"], self.ap._bounded_req_id("ar-", h.rid, "-restorable"))
                                self.assertEqual(body["parameters"]["state"], "restorable")
                            else:
                                self.assertEqual(sent, [])
                    finally:
                        for s in saved_states:
                            s.unlock()
                with open(log_before, "rb") as f:
                    self.assertEqual(f.read(), raw_before)

    # spec: specs/ap/archive.md#R64
    def _setup_restorable(self, name):
        r = os.path.join(self.tmp.name, name)
        nd = os.path.join(r, "work", "plain")
        os.makedirs(nd, exist_ok=True)
        h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"delete-me")], state="restorable")
        store = SchemaFakeStore("restorable", prune_policy_id=None, policies={"pol-ok": _policy_obj("pol-ok")})
        return h, store, "pol-ok"

    def _run_restorable(self, h, store, cli_key, unlink_hook=None, dry_run=False, append_hook=None):
        ap = self.ap
        orig_unlink = os.unlink
        orig_append = ap.State.append
        unlinked, saved_states = [], []

        def spy_unlink(path, *a, **kw):
            if unlink_hook is not None:
                unlink_hook(path, unlinked)
            unlinked.append(path)
            return orig_unlink(path, *a, **kw)

        def spy_append(st_self, rec):
            if append_hook is not None:
                return append_hook(st_self, rec, orig_append)
            return orig_append(st_self, rec)

        def track_lock(st_self):
            orig_lock = ap.State.lock.__wrapped__ if hasattr(ap.State.lock, "__wrapped__") else orig_state_lock
            orig_lock(st_self)
            saved_states.append(st_self)

        orig_state_lock = ap.State.lock
        patches = [
            mock.patch.dict(os.environ, h.env(), clear=True),
            mock.patch.object(ap, "ont_raw_envelope", side_effect=store.raw_envelope),
            mock.patch.object(ap, "ont_fn", side_effect=store.ont_fn),
            mock.patch.object(ap, "ont", side_effect=store.ont),
            mock.patch.object(ap, "list_remote", side_effect=h.fake_list_remote),
            mock.patch.object(ap.os, "unlink", side_effect=spy_unlink),
            mock.patch.object(ap.State, "append", spy_append),
            mock.patch.object(ap.State, "lock", track_lock),
        ]
        try:
            for p in patches:
                p.start()
            try:
                out = ap.do_prune_policy(h.rid, h.opts(cli_key, "c1", "a1", "s1", dry_run))
                return "ok", out, unlinked
            except ap.Stop as s:
                return "stop", s, unlinked
        finally:
            for p in reversed(patches):
                p.stop()
            for s in saved_states:
                s.unlock()

    def test_prune_begun_mark_lifecycle(self):
        # 1) Mark is in log.jsonl at the moment of the first unlink
        h, store, cli_key = self._setup_restorable("mark-first-unlink")
        seen_at_first = []

        def check_first(_path, unlinked):
            if not unlinked:
                seen_at_first.append(h.last_rec())

        kind, res, _ = self._run_restorable(h, store, cli_key, unlink_hook=check_first)
        self.assertEqual(kind, "ok")
        self.assertEqual(res["state"], "closed")
        self.assertEqual(res.get("prune_begun"), cli_key)
        self.assertEqual(len(seen_at_first), 1)
        self.assertEqual((seen_at_first[0]["state"], seen_at_first[0].get("prune_begun")), ("restorable", cli_key))

        # 2) SystemExit(143) right after first unlink: mark stays, follow-up finishes to closed
        h2, store2, cli_key2 = self._setup_restorable("mark-sig-after-unlink")
        real_unlink = os.unlink
        hit = []

        def sig_after_first(path, *a, **kw):
            real_unlink(path, *a, **kw)
            if not hit:
                hit.append(path)
                raise SystemExit(143)

        orig_state_lock = self.ap.State.lock
        saved2 = []
        with mock.patch.dict(os.environ, h2.env(), clear=True), \
             mock.patch.object(self.ap, "ont_raw_envelope", side_effect=store2.raw_envelope), \
             mock.patch.object(self.ap, "ont_fn", side_effect=store2.ont_fn), \
             mock.patch.object(self.ap, "ont", side_effect=store2.ont), \
             mock.patch.object(self.ap, "list_remote", side_effect=h2.fake_list_remote), \
             mock.patch.object(self.ap.os, "unlink", side_effect=sig_after_first), \
             mock.patch.object(self.ap.State, "lock", lambda s: (orig_state_lock(s), saved2.append(s))):
            try:
                with self.assertRaises(SystemExit) as ctx:
                    self.ap.do_prune_policy(h2.rid, h2.opts(cli_key2, "c1", "a1", "s1"))
            finally:
                for s in saved2:
                    s.unlock()
        self.assertEqual(ctx.exception.code, 143)
        after_kill = h2.last_rec()
        self.assertEqual((after_kill["state"], after_kill.get("prune_begun")), ("restorable", cli_key2))
        kind_f, res_f, _ = self._run_restorable(h2, store2, cli_key2)
        self.assertEqual((kind_f, res_f["state"], res_f.get("prune_begun")), ("ok", "closed", cli_key2))

        # 3) SystemExit(143) between end of loop and "pruned" line: mark stays
        h3, store3, cli_key3 = self._setup_restorable("mark-sig-before-pruned")

        def sig_before_pruned(st_self, rec, orig_append):
            if rec.get("state") == "pruned":
                raise SystemExit(143)
            return orig_append(st_self, rec)

        with self.assertRaises(SystemExit) as ctx:
            self._run_restorable(h3, store3, cli_key3, append_hook=sig_before_pruned)
        self.assertEqual(ctx.exception.code, 143)
        self.assertEqual((h3.last_rec()["state"], h3.last_rec().get("prune_begun")), ("restorable", cli_key3))

        # 4) delete_failed on the very first file: no mark afterwards, record as before
        h4, store4, cli_key4 = self._setup_restorable("mark-delete-failed-first")
        orig_rec4 = dict(h4.last_rec())

        def fail_first_unlink(_path, _unlinked):
            raise OSError(13, "permission denied")

        kind4, res4, _ = self._run_restorable(h4, store4, cli_key4, unlink_hook=fail_first_unlink)
        self.assertEqual((kind4, res4.exit_code, res4.code), ("stop", 3, "delete_failed"))
        self.assertEqual(h4.last_rec(), orig_rec4)
        self.assertNotIn("prune_begun", h4.last_rec())

        # 5) Same with a mark from an earlier run: it stays
        h5, store5, cli_key5 = self._setup_restorable("mark-prior-stays")
        prior_rec = dict(h5.last_rec(), prune_begun="pol-earlier")
        h5.write_log([prior_rec])
        kind5, res5, _ = self._run_restorable(h5, store5, cli_key5, unlink_hook=fail_first_unlink)
        self.assertEqual((kind5, res5.exit_code, res5.code), ("stop", 3, "delete_failed"))
        self.assertEqual(h5.last_rec().get("prune_begun"), "pol-earlier")

        # 6) Append of the mark failing: no file deleted
        h6, store6, cli_key6 = self._setup_restorable("mark-append-fails")

        def fail_mark_append(st_self, rec, orig_append):
            if rec.get("prune_begun"):
                raise OSError(28, "no space")
            return orig_append(st_self, rec)

        with self.assertRaises(OSError):
            self._run_restorable(h6, store6, cli_key6, append_hook=fail_mark_append)
        self.assertNotIn("prune_begun", h6.last_rec())
        for uf in h6.unit_files.values():
            self.assertTrue(os.path.exists(uf["note"]))
            self.assertTrue(os.path.exists(uf["db"]))

        # 7) Torn last line: mark is readable (newline prepended)
        h7, store7, cli_key7 = self._setup_restorable("mark-torn-line")
        log7 = os.path.join(h7.state, "log.jsonl")
        torn = b'{"id":"torn","state":"restor'
        with open(log7, "ab") as f:
            f.write(torn)
        kind7, res7, _ = self._run_restorable(h7, store7, cli_key7)
        self.assertEqual((kind7, res7["state"], res7.get("prune_begun")), ("ok", "closed", cli_key7))
        with open(log7, "rb") as f:
            lines = f.read().splitlines()
        self.assertEqual(json.loads(lines[-1]).get("prune_begun"), cli_key7)
        self.assertIn(torn, lines)
        st7 = self.ap.State()
        st7.dir = h7.state
        st7.log = log7
        self.assertEqual(st7.records().get(h7.rid, {}).get("prune_begun"), cli_key7)
        self.assertTrue(any(json.loads(l).get("prune_begun") == cli_key7 for l in lines if l.startswith(b'{"id":"agy-')))

        # 8) Dry run: log is byte for byte the same
        h8, store8, cli_key8 = self._setup_restorable("mark-dry-run")
        log8 = os.path.join(h8.state, "log.jsonl")
        with open(log8, "rb") as f:
            raw8 = f.read()
        kind8, res8, unlinked8 = self._run_restorable(h8, store8, cli_key8, dry_run=True)
        self.assertEqual((kind8, unlinked8, res8["dry_run"]), ("ok", [], True))
        with open(log8, "rb") as f:
            self.assertEqual(f.read(), raw8)

        # 9) Short write in State.append raises OSError
        h9, _, _ = self._setup_restorable("mark-short-write")
        st9 = self.ap.State()
        st9.dir = h9.state
        st9.log = os.path.join(h9.state, "log.jsonl")
        with mock.patch.object(self.ap.os, "write", return_value=1):
            with self.assertRaises(OSError):
                st9.append({"id": "short", "state": "restorable"})

    # spec: specs/ap/archive.md#R64
    def test_k8_cell_a_file_rewritten_during_mark_write_stays(self):
        r = os.path.join(self.tmp.name, "k8-cell-a")
        nd = os.path.join(r, "work", "plain")
        os.makedirs(nd, exist_ok=True)
        h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"orig")], state="restorable")
        brain = h.unit_files[UUID_1]["brain"]
        note = h.unit_files[UUID_1]["note"]
        db = h.unit_files[UUID_1]["db"]
        first_file = _write_ts(os.path.join(brain, "aaa.txt"), b"first-before-note", ts=OLD_TS)
        os.utime(brain, (OLD_TS, OLD_TS))
        h.rows.append(_manifest_row(first_file))
        h.rows.sort(key=lambda row: row["path"])
        man_bytes = "".join(json.dumps(row, separators=(",", ":")) + "\n" for row in h.rows).encode()
        h.sha = hashlib.sha256(man_bytes).hexdigest()
        with gzip.open(os.path.join(h.state, f"{h.rid}.manifest.gz"), "wb") as gz:
            gz.write(man_bytes)
        os.chmod(os.path.join(h.state, f"{h.rid}.manifest.gz"), 0o600)
        h.rec.update(files=len(h.rows), bytes=sum(row["size"] for row in h.rows), sha256=h.sha)
        h.write_log([h.rec])
        store = SchemaFakeStore("restorable", prune_policy_id=None, policies={"pol-ok": _policy_obj("pol-ok")})
        new_bytes = b"rewritten-much-longer-payload"
        fired = [False]

        def rewrite_on_mark(st_self, rec, orig_append):
            res = orig_append(st_self, rec)
            if rec.get("prune_begun") and not fired[0]:
                fired[0] = True
                _write_ts(note, new_bytes, ts=OLD_TS + 100)
            return res

        kind, out, _ = self._run_restorable(h, store, "pol-ok", append_hook=rewrite_on_mark)
        self.assertTrue(fired[0])
        self.assertEqual(kind, "ok")
        self.assertTrue(os.path.exists(first_file))
        self.assertTrue(os.path.exists(note))
        with open(note, "rb") as f:
            self.assertEqual(f.read(), new_bytes)
        self.assertTrue(os.path.exists(db))
        self.assertEqual(out["deleted"], 0)

    # spec: specs/ap/archive.md#R64
    def test_k8_cell_b_active_or_wal_during_mark_write_stays(self):
        for mode in ("active", "wal"):
            with self.subTest(mode=mode):
                r = os.path.join(self.tmp.name, f"k8-cell-b-{mode}")
                nd = os.path.join(r, "work", "plain")
                os.makedirs(nd, exist_ok=True)
                h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"orig")], state="restorable")
                store = SchemaFakeStore("restorable", prune_policy_id=None, policies={"pol-ok": _policy_obj("pol-ok")})
                note = h.unit_files[UUID_1]["note"]
                db = h.unit_files[UUID_1]["db"]
                fired = [False]

                def live_on_mark(st_self, rec, orig_append):
                    res = orig_append(st_self, rec)
                    if rec.get("prune_begun") and not fired[0]:
                        fired[0] = True
                        if mode == "active":
                            pdir = os.path.join(h.proc, "777")
                            os.makedirs(os.path.join(pdir, "fd"), exist_ok=True)
                            with open(os.path.join(pdir, "cmdline"), "wb") as f:
                                f.write(f"agy --session {UUID_1}\x00".encode())
                        else:
                            _write_ts(db + "-wal", b"wal-grew", ts=OLD_TS + 100)
                    return res

                kind, out, _ = self._run_restorable(h, store, "pol-ok", append_hook=live_on_mark)
                self.assertTrue(fired[0])
                self.assertEqual(kind, "ok")
                self.assertTrue(os.path.exists(note))
                self.assertTrue(os.path.exists(db))
                self.assertEqual(out["deleted"], 0)

    # spec: specs/ap/archive.md#R64
    def test_k8_cell_c_killed_runs_count_all_deleted_bytes(self):
        class SilentKill(BaseException):
            pass

        def setup_two(name):
            r = os.path.join(self.tmp.name, name)
            nd = os.path.join(r, "work", "plain")
            os.makedirs(nd, exist_ok=True)
            h = Harness(self.ap, r, [
                (UUID_1, [f"file://{nd}"], b"first-bytes"),
                (UUID_2, [f"file://{nd}"], b"second-bytes"),
            ], state="restorable")
            store = SchemaFakeStore("restorable", prune_policy_id=None, policies={"pol-ok": _policy_obj("pol-ok")})
            total = sum(row["size"] for row in h.rows)
            return h, store, total

        def run_raw_unlink(h, store, on_unlink=None, append_hook=None):
            ap = self.ap
            real_unlink = os.unlink
            orig_append = ap.State.append
            orig_lock = ap.State.lock
            saved = []

            def spy_unlink(path, *a, **kw):
                ret = real_unlink(path, *a, **kw)
                if on_unlink is not None:
                    on_unlink(path)
                return ret

            def spy_append(st_self, rec):
                if append_hook is not None:
                    return append_hook(st_self, rec, orig_append)
                return orig_append(st_self, rec)

            with mock.patch.dict(os.environ, h.env(), clear=True), \
                 mock.patch.object(ap, "ont_raw_envelope", side_effect=store.raw_envelope), \
                 mock.patch.object(ap, "ont_fn", side_effect=store.ont_fn), \
                 mock.patch.object(ap, "ont", side_effect=store.ont), \
                 mock.patch.object(ap, "list_remote", side_effect=h.fake_list_remote), \
                 mock.patch.object(ap.os, "unlink", side_effect=spy_unlink), \
                 mock.patch.object(ap.State, "append", spy_append), \
                 mock.patch.object(ap.State, "lock", lambda s: (orig_lock(s), saved.append(s))):
                try:
                    return ap.do_prune_policy(h.rid, h.opts("pol-ok", "c1", "a1", "s1"))
                finally:
                    for s in saved:
                        s.unlock()

        # c1: SystemExit(143) after first unlink before anything is counted
        h1, store1, total1 = setup_two("k8-cell-c1")
        hit1 = []
        with self.assertRaises(SystemExit) as ctx1:
            run_raw_unlink(h1, store1, on_unlink=lambda p: (hit1.append(p), (_ for _ in ()).throw(SystemExit(143))) if not hit1 else None)
        self.assertEqual(ctx1.exception.code, 143)
        self.assertEqual(h1.last_rec().get("prune_begun"), "pol-ok")
        out1 = run_raw_unlink(h1, store1)
        self.assertEqual(out1["state"], "closed")
        self.assertEqual(out1["bytes_freed"], total1)
        self.assertEqual(out1["deleted"], 4)

        # c2: SystemExit(143) between end of loop and pruned
        h2, store2, total2 = setup_two("k8-cell-c2")
        def sig_before_pruned(st_self, rec, orig_append):
            if rec.get("state") == "pruned":
                raise SystemExit(143)
            return orig_append(st_self, rec)
        with self.assertRaises(SystemExit) as ctx2:
            run_raw_unlink(h2, store2, append_hook=sig_before_pruned)
        self.assertEqual(ctx2.exception.code, 143)
        out2 = run_raw_unlink(h2, store2)
        self.assertEqual(out2["state"], "closed")
        self.assertEqual(out2["bytes_freed"], total2)
        self.assertEqual(out2["deleted"], 4)

        # c3: BaseException kill at second unlink with State.append failing in _save_partial
        h3, store3, total3 = setup_two("k8-cell-c3")
        hit3, append_failed3 = [], []
        def kill_on_second(p):
            hit3.append(p)
            if len(hit3) == 2:
                raise SilentKill("kill")
        def fail_append_after_mark(st_self, rec, orig_append):
            if hit3:
                append_failed3.append(rec)
                raise OSError(28, "no space")
            return orig_append(st_self, rec)
        with self.assertRaises(OSError):
            run_raw_unlink(
                h3, store3,
                on_unlink=kill_on_second,
                append_hook=fail_append_after_mark,
            )
        self.assertEqual(len(hit3), 2)
        self.assertEqual(len(append_failed3), 1)
        self.assertEqual(h3.last_rec().get("prune_begun"), "pol-ok")
        self.assertIsNone(h3.last_rec().get("bytes_freed"))
        out3 = run_raw_unlink(h3, store3)
        self.assertEqual(out3["state"], "closed")
        self.assertEqual(out3["bytes_freed"], total3)
        self.assertEqual(out3["deleted"], 4)

        # c4: raised counts are saved when cut before deleting anything more
        h4, store4, _ = setup_two("k8-cell-c4")
        u1_note = h4.unit_files[UUID_1]["note"]
        u1_note_size = next(row["size"] for row in h4.rows if row["path"].endswith(f"{UUID_1}/sub/note.txt"))
        os.unlink(u1_note)
        h4.write_log([dict(h4.last_rec(), prune_begun="pol-ok")])
        _write_ts(os.path.join(h4.state, "STOP"), b"")
        kind4, res4, _ = self._run_restorable(h4, store4, "pol-ok")
        self.assertEqual((kind4, res4.exit_code, res4.code), ("stop", 3, "stopped"))
        self.assertEqual(h4.last_rec().get("deleted"), 1)
        self.assertEqual(h4.last_rec().get("bytes_freed"), u1_note_size)

    # spec: specs/ap/archive.md#R64
    def test_k8_cell_d_stop_before_first_unlink_and_after_one_deleted(self):
        # d1: STOP between mark and first unlink -> last record is as before the run
        r1 = os.path.join(self.tmp.name, "k8-cell-d1")
        nd1 = os.path.join(r1, "work", "plain")
        os.makedirs(nd1, exist_ok=True)
        h1 = Harness(self.ap, r1, [(UUID_1, [f"file://{nd1}"], b"one")], state="restorable")
        store1 = SchemaFakeStore("restorable", prune_policy_id=None, policies={"pol-ok": _policy_obj("pol-ok")})
        orig_rec1 = dict(h1.last_rec())

        def stop_before_unlink(_path, _unlinked):
            raise self.ap.Stop(3, "stopped")

        kind1, res1, unlinked1 = self._run_restorable(h1, store1, "pol-ok", unlink_hook=stop_before_unlink)
        self.assertEqual((kind1, res1.exit_code, res1.code), ("stop", 3, "stopped"))
        self.assertEqual(unlinked1, [])
        self.assertEqual(h1.last_rec(), orig_rec1)
        self.assertNotIn("prune_begun", h1.last_rec())

        # d1b: real STOP file on unit 2 after unit 1 set mark and skipped (0 deleted)
        r1b = os.path.join(self.tmp.name, "k8-cell-d1b")
        nd1b = os.path.join(r1b, "work", "plain")
        os.makedirs(nd1b, exist_ok=True)
        h1b = Harness(self.ap, r1b, [
            (UUID_1, [f"file://{nd1b}"], b"one"),
            (UUID_2, [f"file://{nd1b}"], b"two"),
        ], state="restorable")
        store1b = SchemaFakeStore("restorable", prune_policy_id=None, policies={"pol-ok": _policy_obj("pol-ok")})
        orig_rec1b = dict(h1b.last_rec())
        stop_file = os.path.join(h1b.state, "STOP")
        fired1b = [False]

        def skip_u1_and_stop(st_self, rec, orig_append):
            res = orig_append(st_self, rec)
            if rec.get("prune_begun") and not fired1b[0]:
                fired1b[0] = True
                _write_ts(h1b.unit_files[UUID_1]["note"], b"changed-during-mark", ts=OLD_TS + 50)
                _write_ts(stop_file, b"")
            return res

        kind1b, res1b, unlinked1b = self._run_restorable(h1b, store1b, "pol-ok", append_hook=skip_u1_and_stop)
        self.assertEqual((kind1b, res1b.exit_code, res1b.code), ("stop", 3, "stopped"))
        self.assertEqual(unlinked1b, [])
        self.assertEqual(h1b.last_rec(), orig_rec1b)
        self.assertNotIn("prune_begun", h1b.last_rec())

        # d2: STOP after one deleted file -> mark stays
        r2 = os.path.join(self.tmp.name, "k8-cell-d2")
        nd2 = os.path.join(r2, "work", "plain")
        os.makedirs(nd2, exist_ok=True)
        h2 = Harness(self.ap, r2, [(UUID_1, [f"file://{nd2}"], b"one")], state="restorable")
        store2 = SchemaFakeStore("restorable", prune_policy_id=None, policies={"pol-ok": _policy_obj("pol-ok")})

        def stop_on_second(_path, unlinked):
            if len(unlinked) == 1:
                raise self.ap.Stop(3, "stopped")

        kind2, res2, unlinked2 = self._run_restorable(h2, store2, "pol-ok", unlink_hook=stop_on_second)
        self.assertEqual((kind2, res2.exit_code, res2.code), ("stop", 3, "stopped"))
        self.assertEqual(len(unlinked2), 1)
        self.assertEqual(h2.last_rec().get("prune_begun"), "pol-ok")
        self.assertEqual(h2.last_rec().get("deleted"), 1)

    # spec: specs/ap/archive.md#R64
    def test_k8_cell_e_partial_record_not_counted_twice(self):
        r = os.path.join(self.tmp.name, "k8-cell-e")
        nd = os.path.join(r, "work", "plain")
        os.makedirs(nd, exist_ok=True)
        h = Harness(self.ap, r, [
            (UUID_1, [f"file://{nd}"], b"first-bytes"),
            (UUID_2, [f"file://{nd}"], b"second-bytes"),
        ], state="restorable")
        store = SchemaFakeStore("restorable", prune_policy_id=None, policies={"pol-ok": _policy_obj("pol-ok")})
        total = sum(row["size"] for row in h.rows)
        u1_bytes = sum(row["size"] for row in h.rows if UUID_1 in row["path"])
        stop_file = os.path.join(h.state, "STOP")

        def stop_after_u1(_path, unlinked):
            if len(unlinked) == 1:
                _write_ts(stop_file, b"")

        kind1, res1, _ = self._run_restorable(h, store, "pol-ok", unlink_hook=stop_after_u1)
        self.assertEqual((kind1, res1.exit_code, res1.code), ("stop", 3, "stopped"))
        mid = h.last_rec()
        self.assertEqual((mid["prune_begun"], mid["deleted"], mid["bytes_freed"]), ("pol-ok", 2, u1_bytes))
        os.unlink(stop_file)
        kind2, out2, _ = self._run_restorable(h, store, "pol-ok")
        self.assertEqual(kind2, "ok")
        self.assertEqual(out2["state"], "closed")
        self.assertEqual(out2["deleted"], 4)
        self.assertEqual(out2["bytes_freed"], total)
        self.assertEqual(out2["already_absent"], 2)

    # spec: specs/ap/archive.md#R64
    def test_delete_loop_lease_blocks_late_open_and_error_and_bounds_scans(self):
        def _prep(name, extra_count):
            r = os.path.join(self.tmp.name, name); nd = os.path.join(r, "work", "plain"); os.makedirs(nd, exist_ok=True)
            h = Harness(self.ap, r, [(UUID_1, [f"file://{nd}"], b"b000")], state="restorable")
            brain, sub = h.unit_files[UUID_1]["brain"], os.path.dirname(h.unit_files[UUID_1]["note"])
            h.rows.extend(_manifest_row(_write_ts(os.path.join(sub, f"extra{i:03d}.txt"), f"b{i:03d}".encode())) for i in range(1, extra_count))
            os.utime(sub, (OLD_TS, OLD_TS)); os.utime(brain, (OLD_TS, OLD_TS)); h.rows.sort(key=lambda x: x["path"])
            man = "".join(json.dumps(x, separators=(",", ":")) + "\n" for x in h.rows).encode()
            h.sha = hashlib.sha256(man).hexdigest()
            with gzip.open(os.path.join(h.state, f"{h.rid}.manifest.gz"), "wb") as gz: gz.write(man)
            h.rec.update(files=len(h.rows), bytes=sum(x["size"] for x in h.rows), sha256=h.sha); h.write_log([h.rec])
            return h
        for mode in ("reader", "mmap", "error"):
            with self.subTest(mode=mode):
                h = _prep(f"lease-{mode}", 2)
                target = h.unit_files[UUID_1]["note"]
                holder, unlinks, orig_probe, orig_fcntl = [], [0], self.ap.probe, fcntl.fcntl
                def spy_probe(row, held, **kw):
                    res = orig_probe(row, held, **kw)
                    if kw.get("delete") and res == "deleted":
                        unlinks[0] += 1
                        if mode != "error" and unlinks[0] == 1:
                            p = subprocess.Popen([sys.executable, "-c", "import mmap,os,sys; fd=os.open(sys.argv[1],os.O_RDONLY); " + ("m=mmap.mmap(fd,0,access=mmap.ACCESS_READ); os.close(fd); " if mode == "mmap" else "") + "print('r',flush=True); sys.stdin.readline()", target], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
                            assert p.stdout.readline().strip() == "r"; holder.append(p)
                    return res
                def spy_fcntl(fd, cmd, arg=0):
                    if mode == "error" and cmd == fcntl.F_SETLEASE: raise OSError(errno.EOPNOTSUPP, "no lease")
                    return orig_fcntl(fd, cmd, arg)
                try:
                    with mock.patch.object(self.ap, "probe", side_effect=spy_probe), mock.patch.object(self.ap.fcntl, "fcntl", side_effect=spy_fcntl): out = h.run()
                finally:
                    for p in holder: p.stdin.close(); p.stdout.close(); p.wait(timeout=5)
                self.assertTrue(os.path.lexists(target) and os.path.lexists(h.unit_files[UUID_1]["db"]), out)
                self.assertEqual((out["deleted"], out["kept_open"], out["kept_with_session"], out["kept_protected"]), (0, 0, 0, 3) if mode == "error" else (1, 1, 1, 0), out)
        h, scans, orig_open = _prep("proc-scan-300", 299), [0], self.ap.open_inodes
        with mock.patch.object(self.ap, "open_inodes", side_effect=lambda: (scans.__setitem__(0, scans[0] + 1) or orig_open())): out = h.run(mono_fn=lambda: 100.0)
        self.assertEqual((out["deleted"], scans[0]), (300, 3), out)


if __name__ == "__main__":
    unittest.main()
