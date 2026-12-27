#!/usr/bin/env python3
"""Tests for Order F: session-records (Claude sessions) verdict, 3-day send, and standing-policy prune (R63-R65).

Scratch directories and fake store/Drive/proc only; never reads real sessions or store.
"""
import datetime
import gzip
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
TOOL = os.path.join(REPO, "scripts", "ap-archive")
NOW = datetime.datetime(2026, 12, 20, 8, 0, 0, tzinfo=datetime.timezone.utc)
NOW_ISO = "2026-12-20T08:00:00Z"
DAY = 86400
OLD_TS = int(NOW.timestamp()) - 10 * DAY
MD5 = "0123456789abcdef0123456789abcdef"


def _load(name, path):
    loader = importlib.machinery.SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


ap = _load("ap_archive_session_prune_mod", TOOL)


def _write_ts(path, data, ts=OLD_TS, mode=0o600):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    if isinstance(data, str):
        data = data.encode("utf-8")
    with open(path, "wb") as f:
        f.write(data)
    os.chmod(path, mode)
    os.utime(path, (ts, ts))
    return path


def _proc_stat(pid, comm="claude", starttime=1000):
    # 19 fields after state+ppid: index 19 after ')' is starttime (field 22 overall).
    rest = ["S", "1"] + ["0"] * 17 + [str(starttime)] + ["0"] * 5
    return f"{pid} ({comm}) " + " ".join(rest) + "\n"


def _make_proc(proc_dir, pid, comm="claude", starttime=1000, cmdline=None, fds=()):
    pdir = os.path.join(proc_dir, str(pid))
    os.makedirs(os.path.join(pdir, "fd"), exist_ok=True)
    with open(os.path.join(pdir, "stat"), "w", encoding="utf-8") as f:
        f.write(_proc_stat(pid, comm=comm, starttime=starttime))
    if cmdline is not None:
        with open(os.path.join(pdir, "cmdline"), "wb") as f:
            f.write(b"\x00".join(a.encode("utf-8") for a in cmdline) + b"\x00")
    for i, target in enumerate(fds):
        os.symlink(target, os.path.join(pdir, "fd", str(i)))


def _make_session(root, proj, sid, lines, extra_files=None, ts=OLD_TS):
    pdir = os.path.join(root, "projects", proj)
    body = "".join((ln if isinstance(ln, str) else json.dumps(ln)) + "\n" for ln in lines)
    jpath = _write_ts(os.path.join(pdir, f"{sid}.jsonl"), body, ts=ts)
    files = [jpath]
    for rpath, content in (extra_files or {}).items():
        fp = os.path.join(pdir, sid, rpath)
        if isinstance(content, (list, tuple)):
            content = "".join((ln if isinstance(ln, str) else json.dumps(ln)) + "\n" for ln in content)
        files.append(_write_ts(fp, content, ts=ts))
    sdir = os.path.join(pdir, sid)
    if os.path.isdir(sdir):
        for dp, dns, _ in os.walk(sdir):
            os.utime(dp, (ts, ts))
        os.utime(sdir, (ts, ts))
    return jpath, sdir, files


def _pol_obj(key="pol-1", status="active", mode="enforce", classes=("session-records", "agy-sessions")):
    return {
        "id": {"object_type": "standing_prune_policy",
               "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key},
        "head": 1,
        "observations": [{"revision": 1, "fields": {
            "policy_key": {"kind": "value", "value": key},
            "status": {"kind": "value", "value": status},
            "mode": {"kind": "value", "value": mode},
            "verification_profile": {"kind": "value", "value": "v3_host_restore"},
            "classes": {"kind": "value", "value": list(classes)},
            "expires_at": {"kind": "value", "value": "2027-01-20T08:00:00Z"},
        }}],
    }


def _arch_obj(oid, state="restorable", store_pk=None):
    fields = {"state": {"kind": "value", "value": state}}
    if store_pk is not None:
        fields["prune_policy_id"] = {"kind": "value", "value": store_pk}
    return {"id": oid, "head": 1, "observations": [{"revision": 1, "fields": fields}]}


class SessionEnv:
    def __init__(self, root):
        self.root = root
        self.claude = os.path.join(root, "claude")
        self.state = os.path.join(root, "state")
        self.proc = os.path.join(root, "proc")
        self.priv = os.path.join(root, "priv")
        self.neutral = os.path.join(root, "neutral-work")
        self.cfg = os.path.join(root, "backup.json")
        self.rcp = os.path.join(root, "rcp.pub")
        for d in (self.claude, self.state, self.proc, self.priv, self.neutral):
            os.makedirs(d, mode=0o700, exist_ok=True)
        _write_ts(self.rcp, b"PUB\n")
        _write_ts(self.cfg, json.dumps({"remote": "r:vps-store-backup-enc", "recipient": self.rcp}))
        self.set_held([])
        self.policies = {"pol-1": _pol_obj()}
        self.store_state = "restorable"
        self.store_pk = None
        self.store_unreadable = False
        self.gate_answer = "ok"
        self.applied = []

    def set_held(self, paths):
        _write_ts(os.path.join(self.state, "held-paths.json"),
                  json.dumps({"schema_version": 1, "held": list(paths)}) + "\n")

    def env(self, roots=None):
        return {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": self.root,
            "AP_BACKUP_CONFIG": self.cfg,
            "AP_ARCHIVE_STATE": self.state,
            "AP_ARCHIVE_ROOTS": self.claude if roots is None else roots,
            "AP_ARCHIVE_PROC": self.proc,
            "AP_ARCHIVE_PRIVATE": self.priv,
            "AP_ARCHIVE_NOW": NOW_ISO,
            "AP_ARCHIVE_RECORD": "0",
            "LC_ALL": "C",
        }

    def seed_record(self, files, rid="session-records-older-3d-20261220T080000Z-12345678", state="restorable", **extra):
        rows = []
        for p in files:
            st = os.lstat(p)
            with open(p, "rb") as f:
                data = f.read()
            rows.append({"path": ap.rel(p), "size": st.st_size, "mtime_ns": st.st_mtime_ns,
                         "st_ino": st.st_ino, "ctime_ns": st.st_ctime_ns,
                         "sha256": hashlib.sha256(data).hexdigest()})
        rows.sort(key=lambda r: r["path"])
        man = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
        with gzip.open(os.path.join(self.state, f"{rid}.manifest.gz"), "wb") as gz:
            gz.write(man)
        os.chmod(os.path.join(self.state, f"{rid}.manifest.gz"), 0o600)
        rec = {
            "id": rid, "class": "session-records", "state": state, "cutoff": "2026-12-17T08:00:00Z",
            "sessions": 1, "files": len(rows), "bytes": sum(r["size"] for r in rows), "links_skipped": 0,
            "remote": f"r:vps-session-records-enc/{rid}.tar.zst.gpg", "remote_id": "id-1",
            "md5": MD5, "remote_bytes": 100, "sha256": hashlib.sha256(man).hexdigest(), "recipient_sha256": "aa",
        }
        rec.update(extra)
        with open(os.path.join(self.state, "log.jsonl"), "w", encoding="utf-8") as f:
            f.write(json.dumps(rec) + "\n")
        os.chmod(os.path.join(self.state, "log.jsonl"), 0o600)
        return rid, rec, rows

    def run_policy(self, rid, dry_run=False, policy="pol-1", roots=None, before_unlink=None, extra_patches=()):
        def fake_env(args, body, role_env=None):
            if self.store_unreadable:
                return "unreadable", None
            oid = body.get("id") or {}
            if oid.get("object_type") == "standing_prune_policy":
                p = self.policies.get(oid.get("native_key"))
                if p is None:
                    return "refused", {"code": "unavailable"}
                return "ok", {"status": "ok", "schema": {"work": {"version": 62}}, "result": {"objects": [p]}}
            return "ok", {"status": "ok", "schema": {"work": {"version": 62}},
                          "result": {"objects": [_arch_obj(oid, self.store_state, self.store_pk)]}}

        def fake_ont(args, body, role_env=None):
            self.applied.append(body)
            return "ok", {"outcome": "applied"}

        saved = []
        orig_lock = ap.State.lock

        def track_lock(s):
            orig_lock(s)
            saved.append(s)

        opts = {"--policy": policy, "--client": "c", "--agent": "a", "--session": "s"}
        if dry_run:
            opts["--dry-run"] = True
        with mock.patch.dict(os.environ, self.env(roots=roots), clear=True), \
             mock.patch.object(ap, "ont_raw_envelope", side_effect=fake_env), \
             mock.patch.object(ap, "ont_fn", return_value=("ok", self.gate_answer)), \
             mock.patch.object(ap, "ont", side_effect=fake_ont), \
             mock.patch.object(ap, "list_remote", return_value=[{
                 "Name": f"{rid}.tar.zst.gpg", "ID": "id-1", "Size": 100, "Hashes": {"md5": MD5},
             }]), \
             mock.patch.object(ap.State, "lock", track_lock):
            try:
                return ap.do_prune_policy(rid, opts)
            finally:
                for s in saved:
                    s.unlock()


class SessionVerdictAndSendTest(unittest.TestCase):
    # spec: specs/ap/archive.md#R63
    def test_living_pid_dead_pid_reused_pid_and_uncomparable_procstart(self):
        cases = (
            ("living_10d_old", "match", True, "active"),
            ("dead_pid_10d_old", "dead", False, "go"),
            ("reused_pid_other_program", "reused", False, "go"),
            ("uncomparable_procstart", "uncomparable", True, "active"),
        )
        for name, mode, want_kept, want_verdict in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory(prefix="ap-sp-pid-") as tmp:
                e = SessionEnv(tmp)
                j, sdir, files = _make_session(e.claude, "-root-w-ok", "sess-1", [{"cwd": e.neutral}])
                pid_file = os.path.join(e.claude, "sessions", "4242.json")
                ps = 1000
                if mode == "match":
                    _make_proc(e.proc, 4242, comm="claude", starttime=1000)
                elif mode == "reused":
                    _make_proc(e.proc, 4242, comm="python3", starttime=9999)
                elif mode == "uncomparable":
                    _make_proc(e.proc, 4242, comm="claude", starttime=1000)
                    ps = "2026-12-10T08:00:00Z"
                _write_ts(pid_file, json.dumps({"pid": 4242, "procStart": ps, "sessionId": "sess-1"}))
                with mock.patch.dict(os.environ, e.env(), clear=True):
                    act = ap._active_claude_session_ids()
                    self.assertIsNotNone(act)
                    key = ap.rel(sdir)
                    rows = [{"path": ap.rel(p)} for p in files]
                    v = ap.session_unit_verdict(key, rows, (), act, set(), {"parents": {}})
                    self.assertEqual(v, want_verdict)
                    plan = ap.do_plan("session-records", NOW)
                    self.assertEqual(plan["sessions"], 0 if want_kept else 1)
                    if want_kept:
                        self.assertEqual(plan.get("kept_judged"), 1)
                    else:
                        self.assertNotIn("kept_judged", plan)

    # spec: specs/ap/archive.md#R63
    def test_unreadable_sessions_list_keeps_all_and_missing_dir_means_none(self):
        with tempfile.TemporaryDirectory(prefix="ap-sp-list-") as tmp:
            e = SessionEnv(tmp)
            _, sdir, files = _make_session(e.claude, "-root-w-ok", "sess-1", [{"cwd": e.neutral}])
            # Missing <root>/sessions directory -> None active, session is go.
            with mock.patch.dict(os.environ, e.env(), clear=True):
                self.assertEqual(ap._active_claude_session_ids(), set())
                self.assertEqual(ap.do_plan("session-records", NOW)["sessions"], 1)
            # File without sessionId -> whole answer is None, keeps every session.
            pf = _write_ts(os.path.join(e.claude, "sessions", "111.json"), json.dumps({"pid": 111, "procStart": 10}))
            with mock.patch.dict(os.environ, e.env(), clear=True):
                self.assertIsNone(ap._active_claude_session_ids())
                plan = ap.do_plan("session-records", NOW)
                self.assertEqual((plan["sessions"], plan.get("kept_judged")), (0, 1))
            # Bad JSON -> None
            _write_ts(pf, "{not json")
            with mock.patch.dict(os.environ, e.env(), clear=True):
                self.assertIsNone(ap._active_claude_session_ids())
            # Unreadable sessions dir -> None
            os.unlink(pf)
            sdir_list = os.path.join(e.claude, "sessions")
            orig_scandir = os.scandir

            def deny_scandir(p):
                if os.path.normpath(p) == os.path.normpath(sdir_list):
                    raise PermissionError("denied")
                return orig_scandir(p)

            with mock.patch.dict(os.environ, e.env(), clear=True), \
                 mock.patch.object(os, "scandir", side_effect=deny_scandir):
                self.assertIsNone(ap._active_claude_session_ids())
                plan = ap.do_plan("session-records", NOW)
                self.assertEqual((plan["sessions"], plan.get("kept_judged")), (0, 1))

    # spec: specs/ap/archive.md#R63
    def test_claude_cmdline_resume_and_session_id(self):
        with tempfile.TemporaryDirectory(prefix="ap-sp-cmd-") as tmp:
            e = SessionEnv(tmp)
            _make_session(e.claude, "-root-w-ok", "s-res", [{"cwd": e.neutral}])
            _make_session(e.claude, "-root-w-ok", "s-sid", [{"cwd": e.neutral}])
            _make_session(e.claude, "-root-w-ok", "s-eq", [{"cwd": e.neutral}])
            _make_session(e.claude, "-root-w-ok", "s-free", [{"cwd": e.neutral}])
            _make_proc(e.proc, 10, comm="claude", cmdline=["/usr/bin/claude", "--resume", "s-res"])
            _make_proc(e.proc, 11, comm="claude", cmdline=["claude", "--session-id", "s-sid"])
            _make_proc(e.proc, 12, comm="node", cmdline=["node", "/opt/bin/claude", "--resume=s-eq"])
            _make_proc(e.proc, 13, comm="python3", cmdline=["python3", "script.py", "--resume", "s-free"])
            with mock.patch.dict(os.environ, e.env(), clear=True):
                act = ap._active_claude_session_ids()
                self.assertEqual(act, {"s-res", "s-sid", "s-eq"})
                plan = ap.do_plan("session-records", NOW)
                self.assertEqual((plan["sessions"], plan.get("kept_judged")), (1, 3))

    # spec: specs/ap/archive.md#R63
    def test_claude_process_that_no_list_names_keeps_every_session(self):
        # A process that has just started stands in /proc before its sessions file exists.
        cases = (
            ("just_started", ["claude", "--model", "opus"], None, True),
            ("just_started_continue", ["claude", "--continue"], None, True),
            ("just_started_by_node", ["node", "/opt/bin/claude", "-p"], None, True),
            ("stale_file_of_reused_pid", ["claude"], {"pid": 77, "procStart": 5, "sessionId": "old"}, True),
            ("file_of_another_pid", ["claude"], {"pid": 78, "procStart": 1000, "sessionId": "other"}, True),
            ("listed", ["claude"], {"pid": 77, "procStart": 1000, "sessionId": "other"}, False),
            ("named_on_its_line", ["claude", "--resume", "other"], None, False),
            ("not_claude", ["python3", "claude-report.py"], None, False),
        )
        for name, cmdline, listed, keeps in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory(prefix="ap-sp-new-") as tmp:
                e = SessionEnv(tmp)
                _make_session(e.claude, "-root-w-ok", "sess-1", [{"cwd": e.neutral}])
                _make_proc(e.proc, 77, comm="claude", starttime=1000, cmdline=cmdline)
                if listed:
                    _write_ts(os.path.join(e.claude, "sessions", f"{listed['pid']}.json"), json.dumps(listed))
                with mock.patch.dict(os.environ, e.env(), clear=True):
                    act = ap._active_claude_session_ids()
                    plan = ap.do_plan("session-records", NOW)
                if keeps:
                    self.assertIsNone(act)
                    self.assertEqual((plan["sessions"], plan.get("kept_judged")), (0, 1))
                else:
                    self.assertIsNotNone(act)
                    self.assertEqual(plan["sessions"], 1)

    # spec: specs/ap/archive.md#R63
    def test_subagent_protected_cwd_keeps_whole_session(self):
        with tempfile.TemporaryDirectory(prefix="ap-sp-sub-") as tmp:
            e = SessionEnv(tmp)
            edu_dir = os.path.join(tmp, "edu-lesson")
            os.makedirs(edu_dir)
            _make_session(e.claude, "-root-w-ok", "s-sub", [{"cwd": e.neutral}],
                          extra_files={"subagents/agent-1.jsonl": [{"cwd": edu_dir}]})
            with mock.patch.dict(os.environ, e.env(), clear=True):
                plan = ap.do_plan("session-records", NOW)
                self.assertEqual((plan["sessions"], plan.get("kept_judged")), (0, 1))

    # spec: specs/ap/archive.md#R63
    def test_headless_home_active_and_idle(self):
        with tempfile.TemporaryDirectory(prefix="ap-sp-home-") as tmp:
            e = SessionEnv(tmp)
            home1 = os.path.join(e.claude, "homes", "stage-a")
            _make_session(home1, "-root-w-ok", "s-live", [{"cwd": e.neutral}])
            _make_session(home1, "-root-w-ok", "s-idle", [{"cwd": e.neutral}])
            _make_proc(e.proc, 555, comm="claude", starttime=77)
            _write_ts(os.path.join(home1, "sessions", "555.json"),
                      json.dumps({"pid": 555, "procStart": 77, "sessionId": "s-live"}))
            with mock.patch.dict(os.environ, e.env(roots=""), clear=True), \
                 mock.patch.object(ap, "DEFAULT_HOME", e.claude):
                self.assertIn(home1, ap.roots())
                plan = ap.do_plan("session-records", NOW)
                self.assertEqual((plan["sessions"], plan.get("kept_judged")), (1, 1))

    # spec: specs/ap/archive.md#R5
    # spec: specs/ap/archive.md#R63
    def test_age_3_days_and_bounds_oldest_first(self):
        self.assertEqual(ap.CLASSES["session-records"]["days"], 3)
        with tempfile.TemporaryDirectory(prefix="ap-sp-age-") as tmp:
            e = SessionEnv(tmp)
            t_now = int(NOW.timestamp())
            _make_session(e.claude, "-p", "s-new", [{"cwd": e.neutral}], ts=t_now - 3 * DAY + 1)
            _make_session(e.claude, "-p", "s-exact", [{"cwd": e.neutral}], ts=t_now - 3 * DAY)
            _make_session(e.claude, "-p", "s-old1", [{"cwd": e.neutral}], ts=t_now - 5 * DAY)
            _make_session(e.claude, "-p", "s-old2", [{"cwd": e.neutral}], ts=t_now - 4 * DAY)
            with mock.patch.dict(os.environ, e.env(), clear=True):
                plan = ap.do_plan("session-records", NOW)
                self.assertEqual(plan["cutoff"], "2026-12-17T08:00:00Z")
                self.assertEqual(plan["sessions"], 2)
                one_size = os.path.getsize(os.path.join(e.claude, "projects", "-p", "s-old1.jsonl"))
                with mock.patch.object(ap, "archive_bounds", return_value=(one_size, 100)):
                    pb = ap.do_plan("session-records", NOW)
                    self.assertEqual((pb["sessions"], pb["left_sessions"], pb["left_bytes"]), (1, 1, one_size))


class SessionPolicyPruneTest(unittest.TestCase):
    # spec: specs/ap/archive.md#R64
    def test_resumed_between_verdict_and_delete(self):
        for kind in ("new_line_first", "new_line_last", "opened_last", "new_pid_file_last"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory(prefix=f"ap-sp-res-{kind}-") as tmp:
                e = SessionEnv(tmp)
                jpath, sdir, files = _make_session(
                    e.claude, "-p", "s-res", [{"cwd": e.neutral}],
                    extra_files={"subagents/a1.jsonl": [{"cwd": e.neutral}]},
                )
                sub_path = os.path.join(sdir, "subagents", "a1.jsonl")
                rid, _, _ = e.seed_record(files)
                orig_probe = ap.probe
                fired = [False]

                def hook_probe(row, held, delete=False, **kw):
                    if delete and not fired[0]:
                        if kind == "new_line_first" and row["path"] == ap.rel(sub_path):
                            fired[0] = True
                            with open(jpath, "a", encoding="utf-8") as f:
                                f.write(json.dumps({"cwd": e.neutral, "late": 1}) + "\n")
                        elif kind != "new_line_first" and row["path"] == ap.rel(jpath):
                            fired[0] = True
                            if kind == "new_line_last":
                                with open(jpath, "a", encoding="utf-8") as f:
                                    f.write(json.dumps({"cwd": e.neutral, "late": 2}) + "\n")
                            elif kind == "opened_last":
                                _make_proc(e.proc, 888, comm="claude", fds=(jpath,))
                            elif kind == "new_pid_file_last":
                                _make_proc(e.proc, 889, comm="claude", starttime=55)
                                _write_ts(os.path.join(e.claude, "sessions", "889.json"),
                                          json.dumps({"pid": 889, "procStart": 55, "sessionId": "s-res"}))
                    return orig_probe(row, held, delete=delete, **kw)

                # Wait: inject right before _live_block on last file by patching open_inodes on 2nd/last call
                if kind == "new_line_first":
                    orig_live_pre = ap.open_inodes
                    calls = [0]

                    def hook_oi():
                        calls[0] += 1
                        if calls[0] == 2:
                            with open(jpath, "a", encoding="utf-8") as f:
                                f.write(json.dumps({"cwd": e.neutral, "late": 1}) + "\n")
                        return orig_live_pre()

                    with mock.patch.object(ap, "open_inodes", side_effect=hook_oi):
                        out = e.run_policy(rid)
                    self.assertEqual(out["deleted"], 0)
                    self.assertTrue(os.path.lexists(jpath))
                    self.assertTrue(os.path.lexists(sub_path))
                else:
                    orig_oi = ap.open_inodes
                    calls = [0]

                    def hook_oi():
                        calls[0] += 1
                        # 1: unit scan, 2: pre-delete, 3: before 2nd file (own .jsonl)
                        if calls[0] == 3 and not fired[0]:
                            fired[0] = True
                            if kind == "new_line_last":
                                with open(jpath, "a", encoding="utf-8") as f:
                                    f.write(json.dumps({"cwd": e.neutral, "late": 2}) + "\n")
                            elif kind == "opened_last":
                                _make_proc(e.proc, 888, comm="claude", fds=(jpath,))
                            elif kind == "new_pid_file_last":
                                _make_proc(e.proc, 889, comm="claude", starttime=55)
                                _write_ts(os.path.join(e.claude, "sessions", "889.json"),
                                          json.dumps({"pid": 889, "procStart": 55, "sessionId": "s-res"}))
                        return orig_oi()

                    marks = []
                    orig_app = ap.State.append_started
                    def track_mark(st_s, r_id, key):
                        marks.append(key)
                        return orig_app(st_s, r_id, key)
                    with mock.patch.object(ap, "open_inodes", side_effect=hook_oi), \
                         mock.patch.object(ap.State, "append_started", track_mark):
                        out = e.run_policy(rid)
                    self.assertTrue(fired[0])
                    self.assertEqual(marks, [ap.rel(sdir)])
                    self.assertEqual(out["deleted"], 1)
                    self.assertFalse(os.path.lexists(sub_path))
                    self.assertTrue(os.path.lexists(jpath))
                    self.assertFalse(os.path.lexists(os.path.join(e.state, f"{rid}.started.jsonl")))

    # spec: specs/ap/archive.md#R64
    def test_dry_run_order_marks_finish_and_partial_resume(self):
        with tempfile.TemporaryDirectory(prefix="ap-sp-pol-") as tmp:
            e = SessionEnv(tmp)
            j1, s1, f1 = _make_session(e.claude, "-p", "s1", [{"cwd": e.neutral}],
                                       extra_files={"sub/a.txt": "aaa", "sub/b.txt": "bbb"})
            j2, s2, f2 = _make_session(e.claude, "-p", "s2", [{"cwd": e.neutral}])
            rid, _, _ = e.seed_record(f1 + f2)
            # dry-run writes nothing
            before = sorted(os.listdir(e.state))
            dry = e.run_policy(rid, dry_run=True)
            self.assertEqual((dry["dry_run"], dry["units"], dry["files"]), (True, 2, 4))
            self.assertEqual(sorted(os.listdir(e.state)), before)
            self.assertTrue(all(os.path.lexists(p) for p in f1 + f2))

            # delete order: own .jsonl last; started mark removed on close
            deleted = []
            orig_unlink = os.unlink

            def rec_unlink(p, dir_fd=None):
                deleted.append(p)
                return orig_unlink(p, dir_fd=dir_fd)

            with mock.patch.object(os, "unlink", side_effect=rec_unlink):
                out = e.run_policy(rid)
            self.assertEqual((out["state"], out["deleted"], out["prune_policy_id"]), ("closed", 4, "pol-1"))
            self.assertTrue(all(not os.path.lexists(p) for p in f1 + f2))
            self.assertFalse(os.path.lexists(s1))
            self.assertFalse(os.path.lexists(os.path.join(e.state, f"{rid}.started.jsonl")))
            self.assertLess(deleted.index("a.txt"), deleted.index("s1.jsonl"))
            self.assertLess(deleted.index("b.txt"), deleted.index("s1.jsonl"))

    # spec: specs/ap/archive.md#R64
    def test_started_mark_absent_nested_and_stop_resume_and_unwritable_mark(self):
        with tempfile.TemporaryDirectory(prefix="ap-sp-mark-") as tmp:
            e = SessionEnv(tmp)
            j1, s1, f1 = _make_session(e.claude, "-p", "s1", [{"cwd": e.neutral}],
                                       extra_files={"subagents/a1.jsonl": [{"cwd": e.neutral}]})
            sub1 = os.path.join(s1, "subagents", "a1.jsonl")
            rid, _, _ = e.seed_record(f1)
            # Without started mark, absent nested manifest .jsonl keeps session!
            os.unlink(sub1)
            dry1 = e.run_policy(rid, dry_run=True)
            self.assertEqual((dry1["units"], dry1["files"]), (0, 0))
            # With started mark, resumed run deletes remaining own .jsonl and cleans mark on close!
            _write_ts(os.path.join(e.state, f"{rid}.started.jsonl"), json.dumps(ap.rel(s1)) + "\n")
            out = e.run_policy(rid)
            self.assertEqual((out["state"], out["deleted"], out["already_absent"]), ("closed", 1, 1))
            self.assertFalse(os.path.lexists(j1))
            self.assertFalse(os.path.lexists(os.path.join(e.state, f"{rid}.started.jsonl")))

        # Unwritable started mark refuses exit 2 before any effect.
        with tempfile.TemporaryDirectory(prefix="ap-sp-unw-") as tmp:
            e = SessionEnv(tmp)
            j1, s1, f1 = _make_session(e.claude, "-p", "s1", [{"cwd": e.neutral}])
            rid, _, _ = e.seed_record(f1)
            os.makedirs(os.path.join(e.state, f"{rid}.started.jsonl"))
            with self.assertRaises(ap.Stop) as ctx:
                e.run_policy(rid)
            self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "state_write_failed"))
            self.assertTrue(os.path.lexists(j1))

        # STOP between two sessions saves partial counts and leaves restorable.
        with tempfile.TemporaryDirectory(prefix="ap-sp-stop-") as tmp:
            e = SessionEnv(tmp)
            j1, _, f1 = _make_session(e.claude, "-p", "s1", [{"cwd": e.neutral}])
            j2, _, f2 = _make_session(e.claude, "-p", "s2", [{"cwd": e.neutral}])
            rid, _, _ = e.seed_record(f1 + f2)
            stop_p = os.path.join(e.state, "STOP")
            orig_probe = ap.probe

            def stop_after_s1(row, held, delete=False, **kw):
                res = orig_probe(row, held, delete=delete, **kw)
                if res == "deleted" and row["path"] == ap.rel(j1):
                    _write_ts(stop_p, "")
                return res

            with mock.patch.object(ap, "probe", side_effect=stop_after_s1):
                with self.assertRaises(ap.Stop) as ctx:
                    e.run_policy(rid)
            self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (3, "stopped"))
            self.assertEqual((ctx.exception.line["state"], ctx.exception.line["deleted"]), ("restorable", 1))
            os.unlink(stop_p)
            out2 = e.run_policy(rid)
            self.assertEqual((out2["state"], out2["deleted"], out2["already_absent"]), ("closed", 2, 1))

    # spec: specs/ap/archive.md#R64
    def test_finish_policy_prune_and_policy_table_dispatch(self):
        self.assertEqual(set(ap.POLICY_PRUNE_CLASSES), {"agy-sessions", "session-records"})
        with tempfile.TemporaryDirectory(prefix="ap-sp-fin-") as tmp:
            e = SessionEnv(tmp)
            _, _, f1 = _make_session(e.claude, "-p", "s1", [{"cwd": e.neutral}])
            rid, _, _ = e.seed_record(f1, state="pruned", prune_policy_id="pol-old", deleted=1, bytes_freed=10)
            _write_ts(os.path.join(e.state, f"{rid}.started.jsonl"), json.dumps("x") + "\n")
            e.store_state = "pruned"
            e.store_pk = "pol-old"
            out = e.run_policy(rid)
            self.assertEqual((out["state"], out["prune_policy_id"]), ("closed", "pol-old"))
            self.assertFalse(os.path.lexists(os.path.join(e.state, f"{rid}.started.jsonl")))

    # spec: specs/ap/archive.md#R64
    def test_resumed_after_second_delete_keeps_rest_and_jsonl(self):
        with tempfile.TemporaryDirectory(prefix="ap-sp-mid-") as tmp:
            e = SessionEnv(tmp)
            extras = {f"sub/f{i}.txt": f"payload-{i}" for i in range(6)}
            jpath, sdir, files = _make_session(e.claude, "-p", "s-mid", [{"cwd": e.neutral}], extra_files=extras)
            extra_paths = sorted(p for p in files if p != jpath)
            rid, _, _ = e.seed_record(files)
            orig_probe = ap.probe
            deleted_n = [0]

            def hook_probe(row, held, delete=False, **kw):
                res = orig_probe(row, held, delete=delete, **kw)
                if res == "deleted":
                    deleted_n[0] += 1
                    if deleted_n[0] == 2:
                        _make_proc(e.proc, 901, comm="claude", starttime=77, cmdline=["claude", "--resume", "s-mid"])
                        _write_ts(os.path.join(e.claude, "sessions", "901.json"),
                                  json.dumps({"pid": 901, "procStart": 77, "sessionId": "s-mid"}))
                return res

            with mock.patch.object(ap, "probe", side_effect=hook_probe):
                out = e.run_policy(rid)
            self.assertEqual(out["deleted"], 2)
            self.assertEqual(out["kept_protected"], 5)
            for p in extra_paths[:2]:
                self.assertFalse(os.path.lexists(p))
            for p in extra_paths[2:] + [jpath]:
                self.assertTrue(os.path.lexists(p), f"resumed session lost {p}")


if __name__ == "__main__":
    unittest.main()
