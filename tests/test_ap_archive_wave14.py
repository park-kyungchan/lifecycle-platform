"""Wave 14 tests (W14-T01..W14-T23, MF-R2-1..4, SF-R2-1..9) for work@58 cold offload."""
import datetime
import errno
import fcntl
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
AP_ARCHIVE = REPO / "scripts" / "ap-archive"
HOOK = REPO / "scripts" / "ap-disk-archive-hook"
AUDIT = REPO / "scripts" / "ap-storage-audit"
WORK_SCHEMA = REPO / "ontology" / "work.schema.json"

# Exact literal 33-code allowlist (29 existing Wave 12 codes + 4 new Wave 14 ap-archive codes).
# Note: Design v3 §9 wrote "30 existing"; live scripts/ap-disk-archive-hook lines 66-94 hold 29 strings.
EXPECTED_HOOK_ERROR_CODES = frozenset({
    "unknown_class",
    "recipient_missing",
    "remote_missing",
    "remote_failed",
    "stream_failed",
    "verify_failed",
    "dump_busy",
    "corpus_busy",
    "corpus_current_unreadable",
    "proc_unreadable",
    "store_unqualified",
    "store_unreadable",
    "store_record_failed",
    "holds_unresolved",
    "source_changed",
    "unsafe_hardlink",
    "mount_boundary_crossed",
    "clock_or_mtime_invalid",
    "lock_busy",
    "busy",
    "lock_budget_exceeded",
    "readback_mismatch",
    "output_truncated",
    "timeout",
    "invalid_json",
    "invalid_plan_payload",
    "deadline_exceeded",
    "spawn_failed",
    "unknown_error",
    # 4 new Wave 14 ap-archive codes:
    "mount_root_unverified",
    "wal_nonzero_refused",
    "frozen_preconditions_unmet",
    "source_in_use",
})

HEALTHY_MOUNTINFO = (
    "22 1 0:21 / /proc rw,nosuid,nodev,noexec,relatime shared:1 - proc proc rw\n"
)
HIDEPID_MOUNTINFO = (
    "22 1 0:21 / /proc rw,nosuid,nodev,noexec,relatime,hidepid=2 shared:1 - proc proc rw,hidepid=2\n"
)


def _load(name, path):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _make_unix_socket(sock_path):
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.bind(str(sock_path))
    return sock


def _write_valid_backend_json(v2_dir, sock_dir, port=5432, domains=None):
    if domains is None:
        domains = [{"name": "work", "pg_schema": "work"}]
    data = {
        "backend": "postgresql",
        "socket_dir": str(sock_dir),
        "port": port,
        "database": "corpus",
        "user": "ont_engine",
        "domains": domains,
    }
    (v2_dir / "backend.json").write_text(json.dumps(data), encoding="utf-8")


def _schema_validate_params(schema, params):
    action = schema["action_types"]["record_offload_archive"]
    decl_params = action["parameters"]
    class_enum = set(schema["value_types"]["archive_class_kind"]["enum"])
    extra = set(params.keys()) - set(decl_params.keys())
    if extra:
        raise AssertionError(f"undeclared params sent to PG17: {sorted(extra)}")
    assert params["archive_class"] in class_enum


class ApArchiveWave14Tests(unittest.TestCase):
    def setUp(self):
        self.mod = _load("ap_archive_w14", AP_ARCHIVE)
        self.hook = _load("ap_hook_w14", HOOK)
        self.audit = _load("ap_audit_w14", AUDIT)
        self.schema = json.loads(WORK_SCHEMA.read_text(encoding="utf-8"))
        self.tmp = Path(tempfile.mkdtemp(prefix="w14-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.state_dir = self.tmp / "state"
        self.state_dir.mkdir(mode=0o700)
        self.recip = self.tmp / "recipient.asc"
        self.recip.write_bytes(b"FAKE-PUBKEY")
        self.cfg = self.tmp / "backup.json"
        self.cfg.write_text(json.dumps({"recipient": str(self.recip), "remote": "testremote:enc"}))
        self.proc_dir = self.tmp / "proc"
        self.proc_dir.mkdir()
        self.sock_dir = self.tmp / "sock"
        self.sock_dir.mkdir()
        self.sock_path = self.sock_dir / ".s.PGSQL.5432"
        self.sock = _make_unix_socket(self.sock_path)
        self.addCleanup(self.sock.close)
        self.old_env = dict(os.environ)
        os.environ["AP_ARCHIVE_STATE"] = str(self.state_dir)
        os.environ["AP_BACKUP_CONFIG"] = str(self.cfg)
        os.environ["AP_ARCHIVE_PROC"] = str(self.proc_dir)
        os.environ["AP_ARCHIVE_RECORD"] = "1"
        self._install_healthy_di()

    def tearDown(self):
        os.environ.clear()
        os.environ.update(self.old_env)

    def _install_healthy_di(self):
        self.mod._SYSTEMCTL_SHOW_FN = lambda _u: {"LoadState": "loaded", "ActiveState": "inactive"}
        self.mod._GETEUID_FN = lambda: 0
        self.mod._READ_MOUNTINFO_FN = lambda: HEALTHY_MOUNTINFO
        self.mod._READLINK_NS_FN = lambda _p: "pid:[4026531836]"
        self.mod._LIST_PROC_PIDS_FN = lambda: []
        self.mod._LIST_PROC_FDS_FN = None
        self.mod._STAT_PROC_ENTRY_FN = None
        self.mod._LIST_MAP_FILES_FN = None
        self.mod._READ_MAPS_FN = None

    def _run_upload_releasing_lock(self, cls, now):
        """Run in-process `do_upload` while releasing its `State` lock afterward (preserving F3 in prod!)."""
        held_states = []
        orig_lock = self.mod.State.lock
        def tracked_lock(state_self):
            orig_lock(state_self)
            held_states.append(state_self)
        self.mod.State.lock = tracked_lock
        try:
            return self.mod.do_upload(cls, now)
        finally:
            self.mod.State.lock = orig_lock
            for s in held_states:
                s.unlock()

    def _build_ont_v2(self):
        v2 = self.tmp / "ont-v2"
        (v2 / "backup").mkdir(parents=True)
        (v2 / "work.sqlite").write_bytes(b"WORK-SQLITE-DATA")
        (v2 / "work.sqlite-wal").write_bytes(b"")  # 0-byte WAL passes
        (v2 / "work.sqlite-shm").write_bytes(b"\x00" * 32768)  # 32K shm tolerated when WAL is 0-byte
        (v2 / "archive.jsonl").write_bytes(b'{"ev":1}\n')
        (v2 / "backup" / "work-20261219T050000Z.sqlite").write_bytes(b"BKUP-WORK")
        (v2 / "backup" / "work-20261219T050000Z.sqlite-wal").write_bytes(b"")
        (v2 / "backup" / "work-install.sqlite").write_bytes(b"SHOULD-BE-EXCLUDED")
        # Live Academy files + non-zero WAL must be excluded and non-blocking
        (v2 / "academy_memory.sqlite").write_bytes(b"LIVE-ACADEMY")
        (v2 / "academy_memory.sqlite-wal").write_bytes(b"X" * 4096)
        (v2 / "academy_read.sqlite").write_bytes(b"LIVE-READ")
        (v2 / "backup" / "academy_memory-20261219T050000Z.sqlite").write_bytes(b"BKUP-ACADEMY")
        (v2 / "roles.json").write_bytes(b"{}")
        _write_valid_backend_json(v2, self.sock_dir)
        os.environ["AP_ARCHIVE_ONT_V2"] = str(v2)
        return v2

    def _setup_fake_upload(self, remote_listing=None, fail_stream=False):
        seen_ont = []
        uploaded_objs = []
        listing_state = list(remote_listing or [])

        def fake_ont(args, body, role_env=None):
            seen_ont.append(body)
            _schema_validate_params(self.schema, body["parameters"])
            return "ok", {"outcome": "applied"}

        def fake_list_remote(_remote, _rdir):
            return list(listing_state)

        def fake_stream(manifest, rows, mtime, recipient, dest, lock_fd=None, metas=None, open_fds=None, allow_unlinked=True):
            if fail_stream:
                return False, "", 0, "stream_failed"
            # Consume bytes via write_tar into /dev/null to exercise ExactHashingReader
            import io
            buf = io.BytesIO()
            self.mod.write_tar(buf, manifest, rows, mtime, metas=metas, open_fds=open_fds, allow_unlinked=allow_unlinked)
            data = buf.getvalue()
            md5 = hashlib.md5(data).hexdigest()
            name = dest.rsplit("/", 1)[-1]
            uploaded_objs.append((name, data))
            listing_state.append({"Name": name, "ID": f"id-{len(listing_state)+1}", "Size": len(data), "Hashes": {"md5": md5}})
            return True, md5, len(data), None

        self.mod.ont = fake_ont
        self.mod.list_remote = fake_list_remote
        self.mod.stream = fake_stream
        return seen_ont, uploaded_objs, listing_state

    # W14-T01: schema work@58 enum contract
    def test_w14_t01_schema_work58_enum(self):
        self.assertGreaterEqual(self.schema["version"], 58)
        vt = self.schema["value_types"]["archive_class_kind"]
        self.assertEqual(vt["base"], "string")
        self.assertGreaterEqual(len(vt["enum"]), 11)
        self.assertIn("ont-v2-frozen", vt["enum"])
        self.assertIn("pg-hot-dumps-old", vt["enum"])
        self.assertEqual(self.mod.CLASSES["ont-v2-frozen"]["upload_only"], True)
        self.assertEqual(self.mod.CLASSES["pg-hot-dumps-old"]["upload_only"], True)

    # W14-T02, W14-T03, W14-T20, W14-T22: ont-v2-frozen positive, academy exclusion, days:0, idempotency
    def test_w14_t02_t03_t20_t22_ont_v2_frozen_positive_and_idempotent(self):
        v2 = self._build_ont_v2()
        # Fresh mtime (+0.5s) tests days:0 structural gate bypassing mtime cutoff (W14-T20)
        now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
        future_ts = now.timestamp() + 0.5
        os.utime(v2 / "work.sqlite", (future_ts, future_ts))

        plan = self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(plan["class"], "ont-v2-frozen")
        self.assertEqual(plan["files"], 3)
        expected_bytes = len(b"WORK-SQLITE-DATA") + len(b'{"ev":1}\n') + len(b"BKUP-WORK")
        self.assertEqual(plan["bytes"], expected_bytes)

        seen_ont, uploaded_objs, _ = self._setup_fake_upload()
        rec = self._run_upload_releasing_lock("ont-v2-frozen", now)
        self.assertEqual(rec["state"], "verified")
        self.assertEqual(rec["class"], "ont-v2-frozen")
        self.assertEqual(rec["files"], 3)
        self.assertEqual(len(uploaded_objs), 1)
        self.assertGreaterEqual(len(seen_ont), 3)
        # Ensure zero Academy or work-install.sqlite leaked into tar manifest
        mp = self.state_dir / f"{rec['id']}.manifest.gz"
        import gzip
        manifest_text = gzip.decompress(mp.read_bytes()).decode("utf-8")
        self.assertNotIn("academy_", manifest_text)
        self.assertNotIn("roles.json", manifest_text)
        self.assertNotIn("backend.json", manifest_text)
        self.assertNotIn("work-install.sqlite", manifest_text)
        self.assertNotIn("-wal", manifest_text)
        self.assertNotIn("-shm", manifest_text)
        self.assertIn("work.sqlite", manifest_text)
        self.assertIn("archive.jsonl", manifest_text)
        self.assertIn("backup/work-20261219T050000Z.sqlite", manifest_text)

        # W14-T22: Repeat upload short-circuits via _dedup_match (0 B uploaded)
        with self.assertRaises(self.mod.Stop) as ctx:
            self._run_upload_releasing_lock("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.exit_code, 0)
        self.assertEqual(ctx.exception.line.get("reason"), "manifest_already_verified")
        self.assertEqual(len(uploaded_objs), 1)

    # W14-T04 & W14-T05: non-zero WAL / journal / symlink WAL refused `wal_nonzero_refused`
    def test_w14_t04_t05_wal_nonzero_and_symlink_refused(self):
        v2 = self._build_ont_v2()
        now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
        for bad_path, mode in [
            (v2 / "work.sqlite-wal", "bytes1"),
            (v2 / "work.sqlite-wal", "bytes4k"),
            (v2 / "backup" / "work-20261219T050000Z.sqlite-wal", "bytes1"),
            (v2 / "work.sqlite-journal", "bytes1"),
            (v2 / "work.sqlite-wal", "symlink"),
        ]:
            # Reset clean companions
            for p in (v2 / "work.sqlite-wal", v2 / "work.sqlite-journal", v2 / "backup" / "work-20261219T050000Z.sqlite-wal"):
                if p.exists() or p.is_symlink():
                    p.unlink()
            if mode == "bytes1":
                bad_path.write_bytes(b"\x01")
            elif mode == "bytes4k":
                bad_path.write_bytes(b"\x01" * 4096)
            elif mode == "symlink":
                target = self.tmp / "empty-target"
                target.write_bytes(b"")
                bad_path.symlink_to(target)
            with self.assertRaises(self.mod.Stop) as ctx:
                self.mod.do_plan("ont-v2-frozen", now)
            self.assertEqual(ctx.exception.code, "wal_nonzero_refused", f"failed for {bad_path} {mode}")

    # W14-T06 & W14-T07: backend.json missing work domain, active service/timer, schema-freeze.json
    def test_w14_t06_t07_preconditions_unmet(self):
        v2 = self._build_ont_v2()
        now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
        # Missing work domain
        _write_valid_backend_json(v2, self.sock_dir, domains=[{"name": "academy_memory", "pg_schema": "am"}])
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "frozen_preconditions_unmet")
        _write_valid_backend_json(v2, self.sock_dir)

        # Active timer refuses
        self.mod._SYSTEMCTL_SHOW_FN = lambda u: {"LoadState": "loaded", "ActiveState": "active" if u.endswith(".timer") else "inactive"}
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "frozen_preconditions_unmet")

        # Active service (active and failed) refuses
        self.mod._SYSTEMCTL_SHOW_FN = lambda u: {"LoadState": "loaded", "ActiveState": "active" if u.endswith(".service") else "inactive"}
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "frozen_preconditions_unmet")
        self.mod._SYSTEMCTL_SHOW_FN = lambda u: {"LoadState": "loaded", "ActiveState": "failed" if u.endswith(".service") else "inactive"}
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "frozen_preconditions_unmet")

        # F1: LoadState=not-found with ActiveState=active (deleted running unit) MUST refuse!
        self.mod._SYSTEMCTL_SHOW_FN = lambda _u: {"LoadState": "not-found", "ActiveState": "active"}
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "frozen_preconditions_unmet")

        # not-found + inactive accepted
        self.mod._SYSTEMCTL_SHOW_FN = lambda _u: {"LoadState": "not-found", "ActiveState": "inactive"}
        self.assertEqual(self.mod.do_plan("ont-v2-frozen", now)["files"], 3)

        # schema-freeze.json present refuses
        (v2 / "schema-freeze.json").write_text("{}")
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "frozen_preconditions_unmet")

    # W14-T08: Gate 5 FD, map_files, ENOENT-only maps fallback (MF-R2-4), EACCES fail-closed, hidepid, ns mismatch
    def test_w14_t08_gate5_proc_and_mmap_checks(self):
        v2 = self._build_ont_v2()
        now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
        # 5a: non-root
        self.mod._GETEUID_FN = lambda: 1000
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "proc_unreadable")
        self.mod._GETEUID_FN = lambda: 0

        # 5b: hidepid
        self.mod._READ_MOUNTINFO_FN = lambda: HIDEPID_MOUNTINFO
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "proc_unreadable")
        self.mod._READ_MOUNTINFO_FN = lambda: HEALTHY_MOUNTINFO

        # 5c: PID ns mismatch
        self.mod._READLINK_NS_FN = lambda p: "pid:[1]" if "self" in p else "pid:[2]"
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "proc_unreadable")
        self.mod._READLINK_NS_FN = lambda _p: "pid:[4026531836]"

        # In-process proc DI (B1: Gate 5 never honors AP_ARCHIVE_PROC!)
        self.mod._LIST_PROC_PIDS_FN = lambda: ["99999"]
        self.mod._LIST_PROC_FDS_FN = lambda _pid: ["3"]
        shm_st = os.lstat(v2 / "work.sqlite-shm")
        work_st = os.lstat(v2 / "work.sqlite")
        self.mod._STAT_PROC_ENTRY_FN = lambda p: shm_st if p.endswith("/fd/3") else work_st
        # FD holding work.sqlite-shm -> source_in_use
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "source_in_use")

        # fd dir EACCES -> proc_unreadable
        def raise_fd_eacces(_pid):
            raise PermissionError(errno.EACCES, "denied")
        self.mod._LIST_PROC_FDS_FN = raise_fd_eacces
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "proc_unreadable")

        # Clear FD match, test map_files holding work.sqlite -> source_in_use
        self.mod._LIST_PROC_FDS_FN = lambda _pid: []
        self.mod._LIST_MAP_FILES_FN = lambda _pid: ["1000-2000"]
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "source_in_use")

        # MF-R2-4: EACCES on map_files MUST fail closed `proc_unreadable` (never fall back!)
        def raise_eacces(_pid):
            raise PermissionError(errno.EACCES, "denied")
        self.mod._LIST_MAP_FILES_FN = raise_eacces
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "proc_unreadable")

        # MF-R2-4: ENOENT on map_files falls back to maps matching on inode ONLY (even with different dev!)
        work_ino = work_st.st_ino
        def raise_enoent(_pid):
            raise FileNotFoundError(errno.ENOENT, "missing")
        self.mod._LIST_MAP_FILES_FN = raise_enoent
        self.mod._READ_MAPS_FN = lambda _pid: f"7f00-7f01 r--p 00000000 ff:fe {work_ino} /fake\n"
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "source_in_use")

        # ENOENT on map_files followed by EACCES on maps -> proc_unreadable
        def raise_maps_eacces(_pid):
            raise PermissionError(errno.EACCES, "denied")
        self.mod._READ_MAPS_FN = raise_maps_eacces
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "proc_unreadable")
        self.mod._LIST_PROC_PIDS_FN = lambda: []
        self.mod._LIST_PROC_FDS_FN = None
        self.mod._STAT_PROC_ENTRY_FN = None
        self.mod._LIST_MAP_FILES_FN = None
        self.mod._READ_MAPS_FN = None

    # W14-T09 & MF-R2-2: symlink below root -> frozen_preconditions_unmet; hardlink -> unsafe_hardlink; unlink mid-stream -> source_changed
    def test_w14_t09_symlink_below_root_hardlink_and_unlink(self):
        v2 = self._build_ont_v2()
        now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
        # Hardlink on work.sqlite -> unsafe_hardlink
        hl = self.tmp / "hl-work.sqlite"
        os.link(v2 / "work.sqlite", hl)
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "unsafe_hardlink")
        hl.unlink()

        # Symlink below root (backup/work-*.sqlite) -> frozen_preconditions_unmet (never skipped!)
        bk = v2 / "backup" / "work-20261219T050000Z.sqlite"
        real_bk = self.tmp / "real-bk.sqlite"
        bk.rename(real_bk)
        bk.symlink_to(real_bk)
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "frozen_preconditions_unmet")
        bk.unlink()
        real_bk.rename(bk)

        # Unlink during stream -> source_changed (zero st_nlink == 0 tolerance for ont-v2-frozen!)
        self._setup_fake_upload()
        def tamper_stream(manifest, rows, mtime, recipient, dest, lock_fd=None, metas=None, open_fds=None, allow_unlinked=True):
            self.assertFalse(allow_unlinked)
            (v2 / "archive.jsonl").unlink()
            return True, "0" * 32, 10, None
        self.mod.stream = tamper_stream
        with self.assertRaises(self.mod.Stop) as ctx:
            self._run_upload_releasing_lock("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "source_changed")

    # W14-T10 & SF-R2-2 & MF-5 & S4: filename-UTC ranking, distinguishing counterexamples, and future-date exclusion
    def test_w14_t10_pg_hot_dumps_filename_utc_selection(self):
        dumps = self.tmp / "dumps"
        dumps.mkdir(mode=0o700)
        os.environ["AP_ARCHIVE_PG_DUMPS"] = str(dumps)
        now = datetime.datetime(2026, 12, 20, 4, 0, 0, tzinfo=datetime.timezone.utc)
        # 16 files 2h apart (2h..32h ago): 12 newest (2h..24h <=24h), 4 outside newest 12 & >24h (26h..32h)
        for h in range(1, 17):
            ts = now - datetime.timedelta(hours=h * 2)  # 2h..32h ago
            name = f"ap-pg-hot-{ts.strftime('%Y%m%dT%H%M%SZ')}.dump"
            p = dumps / name
            p.write_bytes(b"HOTDATA")
            if h >= 13:
                # Set mtime to RIGHT NOW to verify filename UTC overrides mtime (SF-R2-2)
                future_ts = now.timestamp()
                os.utime(p, (future_ts, future_ts))
        # S4: future-dated filenames must NOT steal newest-12 keep slots!
        # Two future files would push h=13 (26h > 24h) into candidates if not excluded.
        for fh in (2, 4):
            fut = now + datetime.timedelta(hours=fh)
            (dumps / f"ap-pg-hot-{fut.strftime('%Y%m%dT%H%M%SZ')}.dump").write_bytes(b"FUTURE")
        # Daily dump + .tmp must be ignored
        (dumps / "ap-pg-20261215T000000Z.dump").write_bytes(b"DAILY")
        (dumps / "ap-pg-hot-20261210T000000Z.dump.tmp").write_bytes(b"TMP")

        plan = self.mod.do_plan("pg-hot-dumps-old", now)
        self.assertEqual(plan["class"], "pg-hot-dumps-old")
        self.assertEqual(plan["files"], 4)
        self.assertEqual(plan["bytes"], 4 * len(b"HOTDATA"))

        self._setup_fake_upload()
        rec = self._run_upload_releasing_lock("pg-hot-dumps-old", now)
        self.assertEqual(rec["state"], "verified")
        self.assertEqual(rec["files"], 4)

        # S4 distinguishing fixture: 11 recent (2h..22h) + 5 old (26h..34h) + 2 future (+2h, +4h).
        # With S4 (future excluded): keep-12 holds 11 recent + 1 old -> 4 selected.
        # Without S4 (future included): keep-12 holds 2 future + 10 recent -> 5 selected!
        dumps_s4 = self.tmp / "dumps-s4"
        dumps_s4.mkdir(mode=0o700)
        os.environ["AP_ARCHIVE_PG_DUMPS"] = str(dumps_s4)
        for h in list(range(2, 24, 2)) + [26, 28, 30, 32, 34]:
            ts = now - datetime.timedelta(hours=h)
            (dumps_s4 / f"ap-pg-hot-{ts.strftime('%Y%m%dT%H%M%SZ')}.dump").write_bytes(b"S4")
        for fh in (2, 4):
            fut = now + datetime.timedelta(hours=fh)
            (dumps_s4 / f"ap-pg-hot-{fut.strftime('%Y%m%dT%H%M%SZ')}.dump").write_bytes(b"FUT")
        self.assertEqual(self.mod.do_plan("pg-hot-dumps-old", now)["files"], 4)

        # MF-5 counterexample (a): 16 files 1h apart (outside newest 12, ALL < 24h) -> expect 0!
        dumps_a = self.tmp / "dumps-mf5a"
        dumps_a.mkdir(mode=0o700)
        os.environ["AP_ARCHIVE_PG_DUMPS"] = str(dumps_a)
        for h in range(1, 17):
            ts = now - datetime.timedelta(hours=h)
            (dumps_a / f"ap-pg-hot-{ts.strftime('%Y%m%dT%H%M%SZ')}.dump").write_bytes(b"A")
        self.assertEqual(self.mod.do_plan("pg-hot-dumps-old", now)["files"], 0)

        # MF-5 counterexample (b): 10 files ALL > 24h (all inside newest 12) -> expect 0!
        dumps_b = self.tmp / "dumps-mf5b"
        dumps_b.mkdir(mode=0o700)
        os.environ["AP_ARCHIVE_PG_DUMPS"] = str(dumps_b)
        for h in range(30, 40):
            ts = now - datetime.timedelta(hours=h)
            (dumps_b / f"ap-pg-hot-{ts.strftime('%Y%m%dT%H%M%SZ')}.dump").write_bytes(b"B")
        self.assertEqual(self.mod.do_plan("pg-hot-dumps-old", now)["files"], 0)

    # W14-T11: .dump-hot.lock read-only plan (never O_CREAT), isolation from .dump-daily.lock, 5.0s budget
    def test_w14_t11_pg_hot_lock_isolation_and_budget(self):
        dumps = self.tmp / "dumps-lock"
        dumps.mkdir(mode=0o700)
        os.environ["AP_ARCHIVE_PG_DUMPS"] = str(dumps)
        now = datetime.datetime(2026, 12, 20, 4, 0, 0, tzinfo=datetime.timezone.utc)
        for h in range(1, 15):
            ts = now - datetime.timedelta(hours=h * 2)
            (dumps / f"ap-pg-hot-{ts.strftime('%Y%m%dT%H%M%SZ')}.dump").write_bytes(b"HD")

        # (a) plan MUST NOT create .dump-hot.lock
        plan = self.mod.do_plan("pg-hot-dumps-old", now)
        self.assertEqual(plan["files"], 2)
        self.assertFalse((dumps / ".dump-hot.lock").exists())

        # (b) Holding .dump-daily.lock does NOT block pg-hot-dumps-old
        dfd = os.open(dumps / ".dump-daily.lock", os.O_CREAT | os.O_RDWR, 0o600)
        fcntl.flock(dfd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        try:
            self.assertEqual(self.mod.do_plan("pg-hot-dumps-old", now)["files"], 2)
        finally:
            os.close(dfd)

        # (c) Holding .dump-hot.lock refuses `dump_busy`
        hfd = os.open(dumps / ".dump-hot.lock", os.O_CREAT | os.O_RDWR, 0o600)
        fcntl.flock(hfd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        try:
            with self.assertRaises(self.mod.Stop) as ctx:
                self.mod.do_plan("pg-hot-dumps-old", now)
            self.assertEqual(ctx.exception.code, "dump_busy")
        finally:
            os.close(hfd)

        # (d) Symlinked .dump-hot.lock refuses `dump_busy`
        (dumps / ".dump-hot.lock").unlink()
        (dumps / ".dump-hot.lock").symlink_to(self.tmp / "nonexistent")
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("pg-hot-dumps-old", now)
        self.assertEqual(ctx.exception.code, "dump_busy")
        (dumps / ".dump-hot.lock").unlink()

        # (e) Budget exceeded -> lock_budget_exceeded
        sel = self.mod.select_pg_hot_dumps_old(int((now - datetime.timedelta(days=1)).timestamp()) * 10**9)
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod._open_pg_dumps_under_lock(sel, ".dump-hot.lock", -1.0)
        self.assertEqual(ctx.exception.code, "lock_budget_exceeded")

    # W14-T12: pg-hot-dumps-old rotation tolerance (st_nlink == 0) + local-only flag stripped before PG17
    def test_w14_t12_pg_hot_rotation_tolerance(self):
        dumps = self.tmp / "dumps-rot"
        dumps.mkdir(mode=0o700)
        os.environ["AP_ARCHIVE_PG_DUMPS"] = str(dumps)
        now = datetime.datetime(2026, 12, 20, 4, 0, 0, tzinfo=datetime.timezone.utc)
        for h in range(1, 14):
            ts = now - datetime.timedelta(hours=h * 3)
            (dumps / f"ap-pg-hot-{ts.strftime('%Y%m%dT%H%M%SZ')}.dump").write_bytes(b"ROT")

        seen_ont, _, listing_state = self._setup_fake_upload()
        def rot_stream(manifest, rows, mtime, recipient, dest, lock_fd=None, metas=None, open_fds=None, allow_unlinked=True):
            self.assertTrue(allow_unlinked)
            import io
            buf = io.BytesIO()
            self.mod.write_tar(buf, manifest, rows, mtime, metas=metas, open_fds=open_fds, allow_unlinked=True)
            # Simulate ap-pg rotating/unlinking the aged file mid-stream!
            for r in rows:
                os.unlink("/" + r["path"])
            data = buf.getvalue()
            md5 = hashlib.md5(data).hexdigest()
            name = dest.rsplit("/", 1)[-1]
            listing_state.append({"Name": name, "ID": "rot-1", "Size": len(data), "Hashes": {"md5": md5}})
            return True, md5, len(data), None
        self.mod.stream = rot_stream
        rec = self._run_upload_releasing_lock("pg-hot-dumps-old", now)
        self.assertEqual(rec["state"], "verified")
        self.assertTrue(rec.get("rotated_during_stream"))
        for call in seen_ont:
            self.assertNotIn("rotated_during_stream", call["parameters"])
            self.assertNotIn("stable_stream", call["parameters"])

    # W14-T13 & W14-T14 (MF-R2-1, MF-R2-2, B3, MF-2): S1 FD mount identity in BOTH plan and upload
    def test_w14_t13_t14_s1_mount_checks_in_plan_and_upload(self):
        v2 = self._build_ont_v2()
        now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
        # Symlinked ont-v2 root -> mount_root_unverified (MF-R2-2)
        sym_v2 = self.tmp / "sym-v2"
        sym_v2.symlink_to(v2)
        os.environ["AP_ARCHIVE_ONT_V2"] = str(sym_v2)
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "mount_root_unverified")

        # B3: Symlinked ancestor above ont-v2 root -> mount_root_unverified
        os.environ["AP_ARCHIVE_ONT_V2"] = str(sym_v2 / "backup")
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "mount_root_unverified")
        os.environ["AP_ARCHIVE_ONT_V2"] = str(v2)

        # Unreadable mnt_id -> mount_root_unverified
        self.mod._FD_MOUNT_ID_FN = lambda _fd: None
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "mount_root_unverified")

        # MF-R2-1 & MF-2: Root-vs-file FD aware mismatch in BOTH plan AND upload!
        import stat as _stat
        def root_vs_file_mnt(fd):
            st = os.fstat(fd)
            return 100 if _stat.S_ISDIR(st.st_mode) else 999
        self.mod._FD_MOUNT_ID_FN = root_vs_file_mnt
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.do_plan("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "mount_boundary_crossed")
        self._setup_fake_upload()
        with self.assertRaises(self.mod.Stop) as ctx:
            self._run_upload_releasing_lock("ont-v2-frozen", now)
        self.assertEqual(ctx.exception.code, "mount_boundary_crossed")

        # MF-2: pg-hot-dumps-old upload path also enforces S1 FD mount identity
        dumps = self.tmp / "dumps-s1"
        dumps.mkdir(mode=0o700)
        os.environ["AP_ARCHIVE_PG_DUMPS"] = str(dumps)
        now_pg = datetime.datetime(2026, 12, 20, 4, 0, 0, tzinfo=datetime.timezone.utc)
        for h in range(1, 14):
            ts = now_pg - datetime.timedelta(hours=h * 3)
            (dumps / f"ap-pg-hot-{ts.strftime('%Y%m%dT%H%M%SZ')}.dump").write_bytes(b"S1")
        with self.assertRaises(self.mod.Stop) as ctx:
            self._run_upload_releasing_lock("pg-hot-dumps-old", now_pg)
        self.assertEqual(ctx.exception.code, "mount_boundary_crossed")
        self.mod._FD_MOUNT_ID_FN = None

    # W14-T15 (S2, SF-8, SF-R2-3): git < 2.31, unsafe filter, .gitmodules, GIT_CONFIG_COUNT, dubious ownership
    def test_w14_t15_s2_git_hardening(self):
        wt = self.tmp / "git-repo"
        wt.mkdir()
        subprocess.run(["git", "-C", str(wt), "init", "-b", "main"], check=True, capture_output=True)
        subprocess.run(["git", "-C", str(wt), "config", "user.name", "t"], check=True)
        subprocess.run(["git", "-C", str(wt), "config", "user.email", "t@e"], check=True)
        (wt / ".gitattributes").write_text("*.dat filter=my.dotted.name\n")
        (wt / "f.dat").write_text("hello\n")
        subprocess.run(["git", "-C", str(wt), "add", "-A"], check=True)
        sentinel = self.tmp / "GIT_FILTER_RAN"
        subprocess.run(["git", "-C", str(wt), "config", "filter.my.dotted.name.clean", f"touch {sentinel}; cat"], check=True)
        subprocess.run(["git", "-C", str(wt), "config", "filter.my.dotted.name.required", "true"], check=True)
        (wt / "f.dat").write_text("changed\n")

        # MF-3: same-size edit + bumped mtime forces git to run filter.clean (racy check bypassed)
        (wt / "f.dat").write_text("HELLO\n")
        bumped = time.time() + 10
        os.utime(wt / "f.dat", (bumped, bumped))

        # git < 2.31 fails closed
        self.audit._GIT_VERSION_FN = lambda: (2, 30)
        rc, _, cfg_ok = self.audit._run_git(str(wt), ["status", "--porcelain=v2"])
        self.assertFalse(cfg_ok)
        self.assertIsNone(rc)
        self.audit._GIT_VERSION_FN = None

        # Ambient GIT_DIR / GIT_CONFIG_* excluded from allowlist env
        os.environ["GIT_DIR"] = "/nonexistent/evil"
        os.environ["GIT_CONFIG_PARAMETERS"] = "'core.pager=evil'"
        env = self.audit._git_config_count_env(["my.dotted.name"])
        self.assertNotIn("GIT_DIR", env)
        self.assertNotIn("GIT_CONFIG_PARAMETERS", env)
        self.assertEqual(env["HOME"], "/nonexistent")
        self.assertEqual(env["GIT_CONFIG_NOSYSTEM"], "1")
        self.assertEqual(env["GIT_CONFIG_GLOBAL"], "/dev/null")
        self.assertEqual(env["GIT_OPTIONAL_LOCKS"], "0")
        self.assertIn("GIT_CONFIG_COUNT", env)
        vals = {env[f"GIT_CONFIG_KEY_{i}"]: env[f"GIT_CONFIG_VALUE_{i}"] for i in range(int(env["GIT_CONFIG_COUNT"]))}
        self.assertEqual(vals["core.fsmonitor"], "false")
        self.assertEqual(vals["filter.my.dotted.name.process"], "")
        self.assertEqual(vals["filter.my.dotted.name.clean"], "")
        self.assertEqual(vals["filter.my.dotted.name.smudge"], "")
        self.assertEqual(vals["filter.my.dotted.name.required"], "false")
        self.assertEqual(vals["status.showUntrackedFiles"], "all")

        # Real status succeeds with dotted filter + required=true without firing sentinel!
        rc, _, cfg_ok = self.audit._run_git(str(wt), ["status", "--porcelain=v2", "--ignored=matching", "--untracked-files=all"])
        self.assertTrue(cfg_ok)
        self.assertEqual(rc, 0)
        self.assertFalse(sentinel.exists())

        # Unsafe filter name check
        self.assertFalse(self.audit._is_safe_git_filter_name("bad=name"))
        self.assertFalse(self.audit._is_safe_git_filter_name("bad\nname"))
        self.assertFalse(self.audit._is_safe_git_filter_name("bad\x1bname"))
        self.assertTrue(self.audit._is_safe_git_filter_name("my.dotted name"))

        # .gitmodules fails closed (SF-R2-3)
        (wt / ".gitmodules").write_text("[submodule \"sub\"]\n  path = sub\n  url = https://example/sub\n")
        _, _, cfg_ok = self.audit._run_git(str(wt), ["status"])
        self.assertFalse(cfg_ok)
        (wt / ".gitmodules").unlink()

        # Dubious ownership exit 128 maps strictly to cfg_ok=False (SF-R2-3)
        orig_run = subprocess.run
        def fake_run(cmd, *a, **k):
            if cmd and cmd[-1] == "--version":
                return subprocess.CompletedProcess(cmd, 0, b"git version 2.43.0\n", b"")
            if "config" in cmd:
                return subprocess.CompletedProcess(cmd, 0, b"", b"")
            return subprocess.CompletedProcess(cmd, 128, b"", b"fatal: detected dubious ownership in repository")
        self.audit.subprocess.run = fake_run
        try:
            rc, _, cfg_ok = self.audit._run_git(str(wt), ["status"])
            self.assertFalse(cfg_ok)
            self.assertIsNone(rc)
        finally:
            self.audit.subprocess.run = orig_run

    # W14-T16 (S3): reconcile-only outage tag + RECORD_OFFLOAD_PARAMS strips local-only keys + hook degraded
    def test_w14_t16_s3_reconcile_only_outage_tag_and_hook_degraded(self):
        rid = "ont-v2-frozen-older-0d-20261219T000000Z-abcdef01"
        (self.state_dir / "log.jsonl").write_text(json.dumps({
            "id": rid, "class": "ont-v2-frozen", "state": "uploading",
            "cutoff": "2026-12-19T00:00:00Z", "sessions": 1, "files": 1, "bytes": 10,
            "links_skipped": 0, "remote": f"testremote:vps-ont-v2-frozen-enc/{rid}.tar.zst.gpg",
            "remote_id": "", "md5": "", "remote_bytes": None, "sha256": "a" * 64,
            "recipient_sha256": "b" * 64,
        }) + "\n")
        seen_ont = []
        self.mod.ont = lambda args, body, role_env=None: (seen_ont.append(body), ("ok", {}))[1]
        self.mod.list_remote = lambda _r, _d: None  # Drive unreachable
        res = self.mod.do_reconcile_only("ont-v2-frozen")
        self.assertEqual(res["remote_listing"], "unavailable")
        self.assertFalse(res["listing_ok"])
        self.assertEqual(res["abandoned"], [rid])
        last_line = json.loads((self.state_dir / "log.jsonl").read_text().splitlines()[-1])
        self.assertEqual(last_line["remote_listing"], "unavailable")
        for call in seen_ont:
            self.assertNotIn("remote_listing", call["parameters"])
            self.assertNotIn("stable_stream", call["parameters"])

        # Verify hook flags degraded on reconcile-only remote_listing == "unavailable"
        hstate = self.tmp / "hstate"
        hstate.mkdir(mode=0o700)
        (hstate / "log.jsonl").write_text(json.dumps({"id": rid, "class": "ont-v2-frozen", "state": "uploading"}) + "\n")
        hcfg = self.tmp / "hcfg.json"
        hcfg.write_text(json.dumps({"remote": "gdrive-lifecycle:enc", "recipient": str(self.recip)}))
        fake = self.tmp / "fake_arch.py"
        fake.write_text(
            "#!/usr/bin/env python3\nimport json, sys\n"
            "if sys.argv[1:3] == ['upload', '--reconcile-only']:\n"
            "    print(json.dumps({'state': 'reconciled', 'class': sys.argv[3], 'abandoned': [], 'listing_ok': False, 'remote_listing': 'unavailable'}))\n"
            "elif sys.argv[1] == 'plan':\n"
            "    print(json.dumps({'class': sys.argv[2], 'bytes': 0}))\n"
        )
        os.chmod(fake, 0o755)
        cp = subprocess.run(
            [sys.executable, "-I", "-B", str(HOOK), "--config", str(hcfg), "--state", str(hstate), "--ap-archive", str(fake), "--free-bytes", str(50 * (1 << 30))],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(cp.returncode, 0, cp.stderr)
        hst = json.loads((hstate / "hook-last.json").read_text())
        self.assertEqual(hst["status"], "degraded")
        self.assertEqual(hst["reconcile_degraded"], [{"class": "ont-v2-frozen", "remote_listing": "unavailable"}])

    # W14-T17 (MF-R2-3, MF-1): exact allowlist child env + audit 0-byte WAL & filename-UTC alignment
    def test_w14_t17_hook_allowlist_child_env(self):
        os.environ["AP_ARCHIVE_ONT_V2"] = "/evil/v2"
        os.environ["AP_ARCHIVE_PG_DUMPS"] = "/evil/dumps"
        os.environ["GNUPGHOME"] = "/evil/gnupg"
        os.environ["LD_PRELOAD"] = "/evil/preload.so"
        os.environ["PYTHONPATH"] = "/evil/py"
        os.environ["AP_ARCHIVE_TEST_SENTINEL"] = "1"
        env = self.hook._child_env(str(self.cfg), str(self.state_dir))
        allowed_keys = {"PATH", "HOME", "TZ", "LANG", "LC_ALL", "AP_RCLONE_CONFIG", "RCLONE_CONFIG", "AP_BACKUP_CONFIG", "AP_ARCHIVE_STATE"}
        self.assertTrue(set(env.keys()).issubset(allowed_keys), f"unexpected keys: {set(env.keys()) - allowed_keys}")
        for forbidden in ("AP_ARCHIVE_PROC", "AP_ARCHIVE_RECORD", "AP_ARCHIVE_ONT_V2", "AP_ARCHIVE_PG_DUMPS", "GNUPGHOME", "LD_PRELOAD", "PYTHONPATH", "AP_ARCHIVE_TEST_SENTINEL"):
            self.assertNotIn(forbidden, env)
        self.assertEqual(env["AP_BACKUP_CONFIG"], os.path.abspath(str(self.cfg)))
        self.assertEqual(env["AP_ARCHIVE_STATE"], os.path.abspath(str(self.state_dir)))
        self.assertEqual(len(self.hook.CLASSES), 10)
        self.assertIn("ont-v2-frozen", self.hook.UPLOAD_ONLY_CLASSES)
        self.assertIn("pg-hot-dumps-old", self.hook.UPLOAD_ONLY_CLASSES)

        # Audit 0-byte WAL rule & filename-UTC alignment
        v2 = self._build_ont_v2()
        dumps = self.tmp / "dumps-audit"
        dumps.mkdir()
        now_dt = datetime.datetime(2026, 12, 20, 4, 0, 0, tzinfo=datetime.timezone.utc)
        now_ns = int(now_dt.timestamp()) * 10**9
        for h in range(1, 15):
            ts = now_dt - datetime.timedelta(hours=h * 2)
            p = dumps / f"ap-pg-hot-{ts.strftime('%Y%m%dT%H%M%SZ')}.dump"
            p.write_bytes(b"A")
            os.utime(p, (now_dt.timestamp(), now_dt.timestamp()))
        orig_svc = self.audit._service_inactive
        self.audit._service_inactive = lambda _u: True
        try:
            cands = self.audit.audit_deferred_work58_candidates(str(v2), str(dumps), now_ns)
        finally:
            self.audit._service_inactive = orig_svc
        by_name = {c["name"]: c for c in cands}
        self.assertTrue(by_name["ont-v2-frozen"]["frozen_preconditions_met"])
        self.assertEqual(by_name["ont-v2-frozen"]["wal_nonzero"], [])
        self.assertEqual(by_name["pg-hot-dumps-old"]["older_than_24h_candidates"], 2)

    # W14-T18 (M4, SF-R2-1): prune refuses upload_only_class via real CLI stderr JSON; scoped deletion spy
    def test_w14_t18_prune_refused_and_scoped_deletion_spy(self):
        for cls in ("ont-v2-frozen", "pg-hot-dumps-old"):
            rid = f"{cls}-older-0d-20261219T000000Z-abcdef01"
            (self.state_dir / "log.jsonl").write_text(json.dumps({
                "id": rid, "class": cls, "state": "restorable", "sha256": "a" * 64,
            }) + "\n")
            cp = subprocess.run(
                [
                    sys.executable, "-I", "-B", str(AP_ARCHIVE), "prune", rid,
                    "--owner-word", "w1", "--client", "c", "--agent", "a", "--session", "s",
                ],
                capture_output=True, text=True, timeout=30, env=dict(os.environ),
            )
            self.assertEqual(cp.returncode, 2, cp.stderr)
            err = json.loads(cp.stderr.strip())
            self.assertEqual(err["error"]["code"], "upload_only_class")

        # MF-4: Scoped deletion spy strictly under class root resolving `dir_fd` + spying `builtins.open`
        import builtins
        v2 = self._build_ont_v2()
        v2_str = str(v2)
        orig_unlink, orig_remove = os.unlink, os.remove
        orig_rename, orig_replace = os.rename, os.replace
        orig_rmdir, orig_rmtree = os.rmdir, shutil.rmtree
        orig_trunc, orig_open, orig_bopen = os.truncate, os.open, builtins.open
        violations = []

        def _is_under_root(p, dir_fd=None):
            if isinstance(p, int):
                try:
                    sp = os.readlink(f"/proc/self/fd/{p}")
                except OSError:
                    return False
                return sp == v2_str or sp.startswith(v2_str + "/")
            try:
                sp = os.fspath(p)
            except TypeError:
                return False
            if isinstance(sp, bytes):
                sp = sp.decode("utf-8", "replace")
            if dir_fd is not None and not os.path.isabs(sp):
                try:
                    base = os.readlink(f"/proc/self/fd/{dir_fd}")
                    sp = os.path.normpath(os.path.join(base, sp))
                except OSError:
                    return True
            return sp == v2_str or sp.startswith(v2_str + "/")

        os.unlink = lambda p, *a, dir_fd=None, **k: (violations.append(("unlink", p, dir_fd)) if _is_under_root(p, dir_fd) else None, orig_unlink(p, *a, dir_fd=dir_fd, **k))[1]
        os.remove = lambda p, *a, dir_fd=None, **k: (violations.append(("remove", p, dir_fd)) if _is_under_root(p, dir_fd) else None, orig_remove(p, *a, dir_fd=dir_fd, **k))[1]
        os.rename = lambda s, d, *a, src_dir_fd=None, dst_dir_fd=None, **k: (violations.append(("rename", s, d)) if (_is_under_root(s, src_dir_fd) or _is_under_root(d, dst_dir_fd)) else None, orig_rename(s, d, *a, src_dir_fd=src_dir_fd, dst_dir_fd=dst_dir_fd, **k))[1]
        os.replace = lambda s, d, *a, src_dir_fd=None, dst_dir_fd=None, **k: (violations.append(("replace", s, d)) if (_is_under_root(s, src_dir_fd) or _is_under_root(d, dst_dir_fd)) else None, orig_replace(s, d, *a, src_dir_fd=src_dir_fd, dst_dir_fd=dst_dir_fd, **k))[1]
        os.rmdir = lambda p, *a, dir_fd=None, **k: (violations.append(("rmdir", p, dir_fd)) if _is_under_root(p, dir_fd) else None, orig_rmdir(p, *a, dir_fd=dir_fd, **k))[1]
        shutil.rmtree = lambda p, *a, **k: (violations.append(("rmtree", p)) if _is_under_root(p) else None, orig_rmtree(p, *a, **k))[1]
        os.truncate = lambda p, *a, **k: (violations.append(("truncate", p)) if _is_under_root(p) else None, orig_trunc(p, *a, **k))[1]
        def spy_open(p, flags, *a, dir_fd=None, **k):
            if _is_under_root(p, dir_fd) and (flags & (os.O_WRONLY | os.O_RDWR | os.O_TRUNC | os.O_CREAT)):
                violations.append(("open_write", p, flags, dir_fd))
            return orig_open(p, flags, *a, dir_fd=dir_fd, **k)
        def spy_bopen(file, mode="r", *a, **k):
            if any(ch in mode for ch in ("w", "a", "+", "x")) and _is_under_root(file):
                violations.append(("bopen_write", file, mode))
            return orig_bopen(file, mode, *a, **k)
        os.open = spy_open
        builtins.open = spy_bopen
        try:
            now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
            self._setup_fake_upload()
            self.mod.do_plan("ont-v2-frozen", now)
            self._run_upload_releasing_lock("ont-v2-frozen", now)
        finally:
            os.unlink, os.remove = orig_unlink, orig_remove
            os.rename, os.replace = orig_rename, orig_replace
            os.rmdir, shutil.rmtree = orig_rmdir, orig_rmtree
            os.truncate, os.open, builtins.open = orig_trunc, orig_open, orig_bopen
        self.assertEqual(violations, [], f"unexpected mutations under class root: {violations}")

    # W14-T21 (SF-R2-7): exact literal ALLOWED_ERROR_CODES check (excludes protected_git_config_unverified)
    def test_w14_t21_hook_allowed_error_codes_exact_set(self):
        self.assertEqual(self.hook.ALLOWED_ERROR_CODES, EXPECTED_HOOK_ERROR_CODES)
        self.assertEqual(len(self.hook.ALLOWED_ERROR_CODES), 33)
        self.assertNotIn("protected_git_config_unverified", self.hook.ALLOWED_ERROR_CODES)
        self.assertNotIn("hardlink_refused", self.hook.ALLOWED_ERROR_CODES)
        self.assertNotIn("cross_mount_refused", self.hook.ALLOWED_ERROR_CODES)

    # W14-T23: rollback compatibility (original 9 enum values intact + deliver.rs schema_differs guard)
    def test_w14_t23_scripts_only_rollback_compatibility(self):
        enum_vals = set(self.schema["value_types"]["archive_class_kind"]["enum"])
        original_9 = {
            "session-records", "task-dirs", "rebuildable", "evals-gt7d", "units-closed-gt7d",
            "corpus-releases-old", "archive-cold", "pg-dumps-old", "agy-sessions",
        }
        self.assertTrue(original_9.issubset(enum_vals))
        deliver_rs = (REPO / "crates" / "ap" / "src" / "deliver.rs").read_text(encoding="utf-8")
        self.assertIn("schema_differs", deliver_rs)


if __name__ == "__main__":
    unittest.main()
