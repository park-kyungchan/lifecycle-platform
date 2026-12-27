"""Wave 12 tests for scripts/ap-archive (F1, F2, F3, F4, F7, F11, F12, dedup, ExactHashingReader)."""
import datetime
import fcntl
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
AP_ARCHIVE = REPO / "scripts" / "ap-archive"
WORK_SCHEMA = REPO / "ontology" / "work.schema.json"


def _load_ap_archive():
    loader = importlib.machinery.SourceFileLoader("ap_archive_w12", str(AP_ARCHIVE))
    spec = importlib.util.spec_from_loader("ap_archive_w12", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _schema_validate_record_offload(schema, params, prior_state=None):
    """Validate `record_offload_archive` payload strictly against real ontology/work.schema.json."""
    action = schema["action_types"]["record_offload_archive"]
    decl_params = action["parameters"]
    class_enum = set(schema["value_types"]["archive_class_kind"]["enum"])
    state_enum = set(schema["value_types"]["archive_state"]["enum"])

    extra = set(params.keys()) - set(decl_params.keys())
    if extra:
        raise AssertionError(f"undeclared parameters sent to record_offload_archive: {sorted(extra)}")
    for k, spec in decl_params.items():
        if spec.get("required") and k not in params:
            raise AssertionError(f"missing required parameter: {k}")
        if k not in params:
            continue
        v = params[k]
        t = spec["type"]
        if t == "string":
            assert isinstance(v, str), f"{k} must be str"
            if "max_bytes" in spec:
                assert len(v.encode("utf-8")) <= spec["max_bytes"], f"{k} exceeds max_bytes"
        elif t == "integer":
            assert type(v) is int, f"{k} must be int"
        elif isinstance(t, dict) and t.get("value_type") == "archive_class_kind":
            assert v in class_enum, f"{k}={v!r} not in work.schema.json archive_class_kind"
        elif isinstance(t, dict) and t.get("value_type") == "archive_state":
            assert v in state_enum, f"{k}={v!r} not in work.schema.json archive_state"
    # Submission criteria invariants
    st = params["state"]
    assert st in {"uploading", "abandoned", "uploaded", "verified", "restorable", "planned"}
    if st == "planned":
        assert params["archive_class"] == "rebuildable"
    if st in {"verified", "restorable"}:
        assert params.get("remote_id") and params.get("md5") and (params.get("remote_bytes") or 0) > 0
    if prior_state is not None:
        assert prior_state not in {"pruned", "closed", "abandoned"}, f"terminal state mutated: {prior_state} -> {st}"
        if st == "abandoned":
            assert prior_state == "uploading", f"abandoned only allowed from uploading, got {prior_state}"
        if prior_state == "uploaded":
            assert st not in {"uploading", "planned"}
        if prior_state == "verified":
            assert st not in {"uploading", "uploaded", "planned"}
        if prior_state == "restorable":
            assert st not in {"uploading", "uploaded", "verified", "planned"}


class ApArchiveWave12Tests(unittest.TestCase):
    def setUp(self):
        self.mod = _load_ap_archive()
        self.schema = json.loads(WORK_SCHEMA.read_text(encoding="utf-8"))
        self.tmp = Path(tempfile.mkdtemp(prefix="w12-arch-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.state_dir = self.tmp / "state"
        self.state_dir.mkdir(mode=0o700)
        (self.state_dir / "held-paths.json").write_text('{"schema_version":1,"held":[]}\n', encoding="utf-8")
        os.chmod(self.state_dir / "held-paths.json", 0o600)
        self.recip = self.tmp / "recipient.asc"
        self.recip.write_bytes(b"FAKE-PUBKEY")
        self.cfg = self.tmp / "backup.json"
        self.cfg.write_text(json.dumps({"recipient": str(self.recip), "remote": "testremote:enc"}))
        self.old_env = dict(os.environ)
        os.environ["AP_ARCHIVE_STATE"] = str(self.state_dir)
        os.environ["AP_BACKUP_CONFIG"] = str(self.cfg)
        os.environ["AP_ARCHIVE_RECORD"] = "1"

    def tearDown(self):
        os.environ.clear()
        os.environ.update(self.old_env)

    # F1 + F2: real work.schema.json validation across ALL 8 cold classes + stable_stream excluded from store payload
    def test_f1_f2_all_8_classes_validate_against_real_work_schema(self):
        seen_calls = []

        def fake_ont(args, body, role_env=None):
            seen_calls.append(body)
            prior = None
            for prev in reversed(seen_calls[:-1]):
                if prev["parameters"]["archive"]["native_key"] == body["parameters"]["archive"]["native_key"]:
                    prior = prev["parameters"]["state"]
                    break
            _schema_validate_record_offload(self.schema, body["parameters"], prior_state=prior)
            return "ok", {"outcome": "applied"}

        self.mod.ont = fake_ont
        now_str = "2026-12-19T00:00:00Z"
        rsha = hashlib.sha256(b"FAKE-PUBKEY").hexdigest()
        sha = "a" * 64
        md5 = "b" * 32
        for cls, row in self.mod.CLASSES.items():
            rid = f"{cls}-older-{row['days']}d-20261219T000000Z-{sha[:8]}"
            rec_up = {
                "id": rid, "class": cls, "cutoff": now_str, "sessions": 1, "files": 1, "bytes": 100,
                "links_skipped": 0, "remote": f"testremote:{row['dir']}/{rid}.tar.zst.gpg",
                "remote_id": "", "md5": "", "remote_bytes": None, "sha256": sha,
                "recipient_sha256": rsha, "state": "uploading",
            }
            ok, err = self.mod.record_offload_archive(rec_up)
            self.assertEqual((ok, err), (True, None))
            rec_u = dict(rec_up, state="uploaded", md5=md5, remote_bytes=200, stable_stream=True)
            ok, err = self.mod.record_offload_archive(rec_u)
            self.assertEqual((ok, err), (True, None))
            rec_v = dict(rec_u, state="verified", remote_id="rid-123")
            ok, err = self.mod.record_offload_archive(rec_v)
            self.assertEqual((ok, err), (True, None))
            # Verify stable_stream was NEVER sent to record_offload_archive (both pre- and post-prune paths)
            self.assertNotIn("stable_stream", seen_calls[-1]["parameters"])
            pp_params = self.mod.archive_params_from_rec(rec_v, include_post_prune=True)
            self.assertNotIn("stable_stream", pp_params)
            # Verify uploading -> abandoned transition on a separate record
            rid2 = f"{cls}-older-{row['days']}d-20261219T000001Z-{sha[:8]}"
            rec2 = dict(rec_up, id=rid2)
            self.assertEqual(self.mod.record_offload_archive(rec2), (True, None))
            self.assertEqual(self.mod.record_offload_archive(dict(rec2, state="abandoned")), (True, None))

        self.assertEqual(len(seen_calls), len(self.mod.CLASSES) * 5)

    # F2: store failures are surfaced as store_record_failed (never silently discarded)
    def test_f2_store_failure_surfaces_store_record_failed(self):
        self.mod.ont = lambda args, body, role_env=None: ("refused", "schema_rejected")
        rec = {
            "id": "pg-dumps-old-older-2d-20261219T000000Z-deadbeef",
            "class": "pg-dumps-old", "state": "uploading",
        }
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod._record_store_or_fail(rec)
        self.assertEqual(ctx.exception.exit_code, 3)
        self.assertEqual(ctx.exception.code, "store_record_failed")

    # spec: specs/ap/archive.md#R5
    # F4: --reconcile-only deterministically transitions uploading -> abandoned without deleting remote objects
    def test_f4_reconcile_only_deterministic_abandoned(self):
        state_enum = set(self.schema["value_types"]["archive_state"]["enum"])
        self.assertIn("abandoned", state_enum)
        self.assertNotIn("failed", state_enum)
        rid = "evals-gt7d-older-7d-20261218T000000Z-11223344"
        rec = {
            "id": rid, "class": "evals-gt7d", "cutoff": "2026-12-11T00:00:00Z", "sessions": 1, "files": 1,
            "bytes": 10, "links_skipped": 0, "remote": f"testremote:vps-evals-enc/{rid}.tar.zst.gpg",
            "remote_id": "", "md5": "", "remote_bytes": None, "sha256": "a" * 64,
            "recipient_sha256": "b" * 64, "state": "uploading",
        }
        (self.state_dir / "log.jsonl").write_text(json.dumps(rec) + "\n")
        store_calls = []
        self.mod.ont = lambda args, body, role_env=None: (
            _schema_validate_record_offload(self.schema, body["parameters"], prior_state="uploading"),
            store_calls.append(body),
            ("ok", {"outcome": "applied"}),
        )[2]
        self.mod.list_remote = lambda remote, directory: [{"Name": f"{rid}.tar.zst.gpg", "Size": 5}]
        out = self.mod.do_reconcile_only("evals-gt7d")
        self.assertEqual(out, {"state": "reconciled", "class": "evals-gt7d", "abandoned": [rid], "listing_ok": True})
        self.assertEqual(len(store_calls), 1)
        self.assertEqual(store_calls[0]["parameters"]["state"], "abandoned")
        self.assertEqual(store_calls[0]["parameters"]["remote_name"], f"{rid}.tar.zst.gpg")
        # Second call is a clean no-op
        out2 = self.mod.do_reconcile_only("evals-gt7d")
        self.assertEqual(out2["state"], "nothing_to_reconcile")

    # F3 helper: lock FD inheritance keeps AP_ARCHIVE_STATE/lock held after SIGKILL of parent while orphan rclone lives
    def _run_f3_orphan_rclone_holds_lock(self, workdir, *, force_fake_zstd=False):
        workdir.mkdir(parents=True)
        state_dir = workdir / "state"
        state_dir.mkdir(mode=0o700)
        (state_dir / "held-paths.json").write_text('{"schema_version":1,"held":[]}\n', encoding="utf-8")
        os.chmod(state_dir / "held-paths.json", 0o600)
        fake_bin = workdir / "bin"
        fake_bin.mkdir()
        fifo = workdir / "rclone.fifo"
        os.mkfifo(fifo)
        (fake_bin / "rclone").write_text(
            "#!/usr/bin/env python3\n"
            "import os, signal, sys\n"
            "if sys.argv[1] == 'lsjson':\n"
            "    print('[]'); sys.exit(0)\n"
            "if sys.argv[1] == 'rcat':\n"
            "    sys.stdin.buffer.read()\n"
            f"    fd = os.open({str(fifo)!r}, os.O_WRONLY)\n"
            "    try:\n"
            "        os.write(fd, f'{os.getpid()}\\n'.encode())\n"
            "    finally:\n"
            "        os.close(fd)\n"
            "    signal.alarm(60)\n"
            "    signal.pause()\n"
        )
        os.chmod(fake_bin / "rclone", 0o755)
        (fake_bin / "gpg").write_text(
            "#!/usr/bin/env python3\nimport sys\n"
            "if '--list-packets' in sys.argv:\n"
            "    sys.stdout.write('[GNUPG:] ENC_TO 330F0AEBAEE46756 1 0\\n'); sys.exit(2)\n"
            "if '--version' in sys.argv:\n"
            "    sys.stdout.write('gpg (GnuPG) 2.4.4-fake\\n'); sys.exit(0)\n"
            "hdr = b'\\x85\\x00\\x0c\\x03\\x33\\x0f\\x0a\\xeb\\xae\\xe4\\x67\\x56\\x01\\x00\\x00\\xd2\\xe0\\x01'\n"
            "sys.stdout.buffer.write(hdr + b'X'*4096); sys.stdout.buffer.flush()\n"
        )
        os.chmod(fake_bin / "gpg", 0o755)
        (fake_bin / "gpgconf").write_text("#!/bin/sh\nexit 0\n")
        os.chmod(fake_bin / "gpgconf", 0o755)
        if force_fake_zstd or shutil.which("zstd") is None:
            (fake_bin / "zstd").write_text("#!/bin/sh\nexec cat\n")
            os.chmod(fake_bin / "zstd", 0o755)

        neutral_cwd = workdir / "neutral-cwd"
        neutral_cwd.mkdir(parents=True)
        root = workdir / "claude" / "projects" / "p1"
        root.mkdir(parents=True)
        sf = root / "s1.jsonl"
        sf.write_text(json.dumps({"cwd": str(neutral_cwd)}) + "\n")
        old_ts = 1_700_000_000
        os.utime(sf, (old_ts, old_ts))

        env = dict(os.environ)
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '/usr/bin:/bin')}"
        env["AP_ARCHIVE_STATE"] = str(state_dir)
        env["AP_ARCHIVE_ROOTS"] = str(workdir / "claude")
        env["AP_ARCHIVE_RECORD"] = "0"
        proc_dir = workdir / "proc"
        proc_dir.mkdir(exist_ok=True)
        env["AP_ARCHIVE_PROC"] = str(proc_dir)

        fifo_fd = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
        proc = None
        rclone_pid = None
        pidfd = None
        try:
            proc = subprocess.Popen(
                [sys.executable, "-I", "-B", str(AP_ARCHIVE), "upload", "session-records"],
                env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            )
            buf = b""
            while b"\n" not in buf:
                readable, _, _ = select.select([fifo_fd], [], [], 10.0)
                self.assertTrue(readable, "fake rclone never signaled readiness via FIFO")
                chunk = os.read(fifo_fd, 64)
                if not chunk:
                    break
                buf += chunk
            self.assertTrue(buf.strip(), "fake rclone closed FIFO without writing pid")
            rclone_pid = int(buf.strip())
            # Acquire pidfd before sending SIGKILL to either process to avoid PID reuse races.
            pidfd = os.pidfd_open(rclone_pid, 0)
            # SIGKILL ap-archive parent while fake rclone is paused after stdin EOF.
            os.kill(proc.pid, signal.SIGKILL)
            proc.wait(timeout=5)
            proc.stdout.close()
            proc.stderr.close()
            proc = None
            # Because rclone inherited state.lock_fd and zstd/gpg already exited, lock must STILL be held -> busy
            reconcile = subprocess.run(
                [sys.executable, "-I", "-B", str(AP_ARCHIVE), "upload", "--reconcile-only", "session-records"],
                env=env, capture_output=True, text=True, timeout=5,
            )
            self.assertEqual(reconcile.returncode, 2, reconcile.stderr)
            self.assertIn('"busy"', reconcile.stderr)
            # SIGKILL orphan fake rclone and wait on pidfd until kernel closes its fds.
            os.kill(rclone_pid, signal.SIGKILL)
            exited, _, _ = select.select([pidfd], [], [], 5.0)
            self.assertTrue(exited, "orphan fake rclone did not exit after SIGKILL")
            os.close(pidfd)
            pidfd = None
            rclone_pid = None
        finally:
            if proc is not None:
                if proc.poll() is None:
                    try:
                        os.kill(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    proc.wait(timeout=5)
                if proc.stdout is not None:
                    proc.stdout.close()
                if proc.stderr is not None:
                    proc.stderr.close()
            if pidfd is not None:
                try:
                    try:
                        signal.pidfd_send_signal(pidfd, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    select.select([pidfd], [], [], 5.0)
                finally:
                    os.close(pidfd)
            elif rclone_pid is not None:
                try:
                    os.kill(rclone_pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            os.close(fifo_fd)
        r2 = subprocess.run(
            [sys.executable, "-I", "-B", str(AP_ARCHIVE), "upload", "--reconcile-only", "session-records"],
            env=env, capture_output=True, text=True, timeout=5,
        )
        self.assertEqual(r2.returncode, 0, r2.stderr)

    # spec: specs/ap/archive.md#R14
    # F3: lock FD inheritance keeps AP_ARCHIVE_STATE/lock held after SIGKILL of parent while orphan rclone lives
    def test_f3_orphan_rclone_holds_lock_after_parent_sigkill(self):
        if shutil.which("zstd") is not None:
            with self.subTest(zstd="system"):
                self._run_f3_orphan_rclone_holds_lock(self.tmp / "system", force_fake_zstd=False)
            with self.subTest(zstd="fake_shim"):
                self._run_f3_orphan_rclone_holds_lock(self.tmp / "fake_shim", force_fake_zstd=True)
        else:
            self._run_f3_orphan_rclone_holds_lock(self.tmp / "fallback")

    # ExactHashingReader rejects shortened files (no zero-fill padding) and mismatched sha256
    def test_exact_hashing_reader_rejects_shortened_and_mismatch(self):
        p = self.tmp / "f.bin"
        p.write_bytes(b"hello")
        fd = os.open(p, os.O_RDONLY)
        try:
            r = self.mod.ExactHashingReader(fd, 10, hashlib.sha256(b"hello").hexdigest())
            with self.assertRaisesRegex(RuntimeError, "source_changed"):
                while r.read(10):
                    pass
        finally:
            os.close(fd)
        fd = os.open(p, os.O_RDONLY)
        try:
            r = self.mod.ExactHashingReader(fd, 5, "0" * 64)
            with self.assertRaisesRegex(RuntimeError, "source_changed"):
                r.read(5)
        finally:
            os.close(fd)

    # spec: specs/ap/archive.md#R13
    # F7: strict single-link classes reject st_nlink > 1; internal-hardlink classes allow unchanged internal hardlink
    def test_f7_hardlink_policy(self):
        d = self.tmp / "hl"
        d.mkdir()
        a = d / "a.txt"
        b = d / "b.txt"
        a.write_bytes(b"abc")
        os.link(a, b)
        os.utime(a, (1_700_000_000, 1_700_000_000))
        cutoff_ns = 1_750_000_000 * 10**9
        rm = self.mod._mount_for_path(str(d), None)
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.read_session([(str(a), 3)], cutoff_ns, strict_hardlinks=True, root_mount=rm)
        self.assertEqual(ctx.exception.code, "unsafe_hardlink")
        rows, metas = self.mod.read_session([(str(a), 3)], cutoff_ns, strict_hardlinks=False, root_mount=rm)
        self.assertEqual(len(rows), 1)
        # Wave 19A (R13/R43): manifest rows include st_ino and ctime_ns for delta & swap detection.
        self.assertEqual(set(rows[0].keys()), {"path", "size", "mtime_ns", "st_ino", "ctime_ns", "sha256"})
        self.assertEqual(metas[rows[0]["path"]]["st_nlink"], 2)

    # Dedup requires stable_stream == True (or restorable), exact remote, recipient_sha256, remote_id, md5, size
    def test_dedup_requires_stable_stream_or_restorable(self):
        sha = "c" * 64
        rsha = "d" * 64
        md5 = "e" * 32
        rid = f"pg-dumps-old-older-2d-20261218T000000Z-{sha[:8]}"
        obj_name = f"{rid}.tar.zst.gpg"
        listing = {obj_name: {"Name": obj_name, "ID": "r1", "Size": 123, "Hashes": {"md5": md5}}}
        base = {
            "id": rid, "class": "pg-dumps-old", "state": "verified", "sha256": sha,
            "remote": f"testremote:vps-pg-dumps-enc/{obj_name}", "recipient_sha256": rsha,
            "remote_id": "r1", "md5": md5, "remote_bytes": 123,
        }
        # Historical verified record WITHOUT stable_stream -> excluded
        self.assertIsNone(self.mod._dedup_match({rid: base}, "pg-dumps-old", sha, "testremote", "vps-pg-dumps-enc", rsha, listing))
        # With stable_stream=True -> matched
        good = dict(base, stable_stream=True)
        self.assertEqual(
            self.mod._dedup_match({rid: good}, "pg-dumps-old", sha, "testremote", "vps-pg-dumps-enc", rsha, listing)["id"],
            rid,
        )
        # Restorable without stable_stream -> matched
        rest = dict(base, state="restorable")
        self.assertIsNotNone(self.mod._dedup_match({rid: rest}, "pg-dumps-old", sha, "testremote", "vps-pg-dumps-enc", rsha, listing))

    # spec: specs/ap/archive.md#R6
    # F12: test-remote override refused when either config or state is host default
    def test_f12_default_paths_require_prod_remote(self):
        os.environ["AP_ARCHIVE_STATE"] = self.mod.DEFAULT_STATE
        with self.assertRaises(self.mod.Stop) as ctx:
            self.mod.bind_remote_and_recipient()
        self.assertEqual(ctx.exception.code, "remote_missing")


if __name__ == "__main__":
    unittest.main()
