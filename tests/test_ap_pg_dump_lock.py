"""Wave 12 tests for scripts/ap-pg lock separation (F5, F6), stderr sanitization, and retention invariance."""
import datetime
import fcntl
import importlib.machinery
import importlib.util
import json
import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
AP_PG = REPO / "scripts" / "ap-pg"
AP_ARCHIVE = REPO / "scripts" / "ap-archive"


def _load(name, path):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class ApPgDumpLockTests(unittest.TestCase):
    def setUp(self):
        self.pg = _load("ap_pg_w12", AP_PG)
        self.arch = _load("ap_arch_pg_w12", AP_ARCHIVE)
        self.tmp = Path(tempfile.mkdtemp(prefix="w12-pg-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.dumps = self.tmp / "dumps"
        self.dumps.mkdir(mode=0o700)
        self.old_env = dict(os.environ)

    def tearDown(self):
        os.environ.clear()
        os.environ.update(self.old_env)

    def test_retention_constants_unchanged(self):
        self.assertEqual(self.pg.KEEP, 3)
        self.assertEqual(self.pg.KEEP_RECENT, 8)
        self.assertEqual(self.pg.KEEP_HOURLY, 24)
        self.assertEqual(self.pg.KEEP_DAILY, 3)
        self.assertEqual(self.pg.HOT_KEEP_RECENT, 4)
        self.assertEqual(self.pg.HOT_KEEP_HOURLY, 6)
        self.assertEqual(self.pg.HOT_KEEP_DAILY, 2)

    # F5: daily dump lock and hot dump lock are separate (daily dump never blocks dump-hot)
    def test_f5_daily_and_hot_locks_do_not_block_each_other(self):
        with self.pg.dump_daily_lock(str(self.dumps)):
            with self.pg.dump_hot_lock(str(self.dumps)):
                self.assertTrue((self.dumps / ".dump-daily.lock").exists())
                self.assertTrue((self.dumps / ".dump-hot.lock").exists())
                self.assertEqual(stat.S_IMODE((self.dumps / ".dump-daily.lock").lstat().st_mode), 0o600)
                self.assertEqual(stat.S_IMODE((self.dumps / ".dump-hot.lock").lstat().st_mode), 0o600)

    # F5: holding .dump-hot.lock does NOT block ap-archive pg-dumps-old selection
    def test_f5_hot_lock_does_not_block_pg_dumps_old(self):
        os.environ["AP_ARCHIVE_PG_DUMPS"] = str(self.dumps)
        for i, day in enumerate(("14", "15", "16")):
            p = self.dumps / f"ap-pg-202612{day}T034000Z.dump"
            p.write_bytes(b"dumpdata")
            ts = datetime.datetime(2026, 12, int(day), 3, 40, tzinfo=datetime.timezone.utc).timestamp()
            os.utime(p, (ts, ts))
        with self.pg.dump_hot_lock(str(self.dumps)):
            cutoff_ns = int(datetime.datetime(2026, 12, 16, 12, 0, tzinfo=datetime.timezone.utc).timestamp()) * 10**9
            sel = self.arch.select_pg_dumps_old(cutoff_ns, owns_dump_lock=False)
            self.assertEqual(len(sel), 1)
            self.assertIn("20261214", sel[0][0][0][0])

    # spec: specs/ap/archive.md#R38
    # F5 + F6: open FDs under .dump-daily.lock and RELEASE lock immediately before network streaming
    def test_f6_daily_lock_released_after_opening_fds(self):
        os.environ["AP_ARCHIVE_PG_DUMPS"] = str(self.dumps)
        empty_proc = self.tmp / "proc-empty"
        empty_proc.mkdir()
        os.environ["AP_ARCHIVE_PROC"] = str(empty_proc)
        p = self.dumps / "ap-pg-20261214T034000Z.dump"
        p.write_bytes(b"dump-content")
        selected = [([(str(p), len(b"dump-content"))], 0)]
        open_fds = self.arch._open_pg_dumps_under_daily_lock(selected)
        try:
            self.assertIn(str(p), open_fds)
            # Lock must already be uncontended right after _open_pg_dumps_under_daily_lock returns!
            lfd = os.open(self.dumps / ".dump-daily.lock", os.O_RDWR)
            try:
                fcntl.flock(lfd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                fcntl.flock(lfd, fcntl.LOCK_UN)
            finally:
                os.close(lfd)
        finally:
            for fd in open_fds.values():
                os.close(fd)

    # Lock symlink rejection
    def test_symlink_lock_file_rejected(self):
        target = self.tmp / "target"
        target.write_bytes(b"")
        (self.dumps / ".dump-daily.lock").symlink_to(target)
        with self.assertRaises(OSError):
            with self.pg.dump_daily_lock(str(self.dumps)):
                pass

    # stderr sanitization on pg_dump failure
    def test_pg_dump_stderr_sanitized(self):
        import contextlib

        @contextlib.contextmanager
        def fake_snap(_db, _excluded):
            yield "snap-1", lambda: {'"work"."heads"': 1}

        orig_run = self.pg.run
        orig_container = self.pg.container
        orig_snap = self.pg._snapshot_session
        try:
            self.pg.container = lambda: "fake-pg"
            self.pg._snapshot_session = fake_snap
            cp = subprocess.CompletedProcess(args=[], returncode=7, stdout=b"", stderr=b"SECRET_PASSWORD_LEAK")
            self.pg.run = lambda *a, **k: cp
            with self.assertRaises(self.pg.Fail) as ctx:
                self.pg._write_dump_archive(str(self.dumps), ["corpus"], "ap-pg")
            self.assertEqual(ctx.exception.code, "pg_dump_failed")
            self.assertNotIn("SECRET_PASSWORD_LEAK", ctx.exception.detail)
            self.assertIn("exit status 7", ctx.exception.detail)
        finally:
            self.pg.run = orig_run
            self.pg.container = orig_container
            self.pg._snapshot_session = orig_snap

    def test_lock_wait_sec_default_nonblocking_and_bounded_wait(self):
        import threading
        import time

        # Default lock_wait_sec=0 fails immediately with lock_busy when held
        with self.pg.dump_hot_lock(str(self.dumps), lock_wait_sec=0):
            with self.assertRaises(self.pg.Fail) as ctx:
                with self.pg.dump_hot_lock(str(self.dumps), lock_wait_sec=0):
                    pass
            self.assertEqual(ctx.exception.code, "lock_busy")

        # lock_wait_sec=1 times out cleanly when lock remains held
        with self.pg.dump_hot_lock(str(self.dumps), lock_wait_sec=0):
            t0 = time.monotonic()
            with self.assertRaises(self.pg.Fail) as ctx:
                with self.pg.dump_hot_lock(str(self.dumps), lock_wait_sec=1):
                    pass
            self.assertEqual(ctx.exception.code, "lock_timeout")
            self.assertGreaterEqual(time.monotonic() - t0, 0.9)

        # lock_wait_sec=3 acquires cleanly once holder releases within timeout
        acquired = []
        lfd = os.open(self.dumps / ".dump-hot.lock", os.O_CREAT | os.O_RDWR, 0o600)
        try:
            fcntl.flock(lfd, fcntl.LOCK_EX)

            def releaser():
                time.sleep(0.35)
                fcntl.flock(lfd, fcntl.LOCK_UN)

            th = threading.Thread(target=releaser)
            th.start()
            with self.pg.dump_hot_lock(str(self.dumps), lock_wait_sec=3):
                acquired.append(True)
            th.join()
        finally:
            os.close(lfd)
        self.assertEqual(acquired, [True])

    def test_parse_lock_wait_sec(self):
        self.assertEqual(self.pg._parse_lock_wait_sec(None), 0)
        self.assertEqual(self.pg._parse_lock_wait_sec("0"), 0)
        self.assertEqual(self.pg._parse_lock_wait_sec("180"), 180)
        for bad in ("-1", "abc", "9999"):
            with self.assertRaises(self.pg.Fail) as ctx:
                self.pg._parse_lock_wait_sec(bad)
            self.assertEqual(ctx.exception.code, "usage")

    def test_deploy_readme_unit_table_matches_hot_retention_4_6_2(self):
        readme = (REPO / "deploy" / "README.md").read_text(encoding="utf-8")
        rows = [ln for ln in readme.splitlines() if ln.startswith("| `ap-pg-dump-hot.service` |")]
        self.assertEqual(len(rows), 1, rows)
        self.assertIn("`4` recent, `6` hourly, `2` daily", rows[0])


if __name__ == "__main__":
    unittest.main()
