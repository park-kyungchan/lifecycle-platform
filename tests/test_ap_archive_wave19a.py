"""Wave 19A hermetic tests for ap_storage_denylist, ap-archive, ap-disk-archive-hook, and ap-storage-check."""
from __future__ import annotations

import datetime as dt
import gzip
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPTS = REPO / "scripts"


def _load_script(name: str):
    path = SCRIPTS / name
    loader = importlib.machinery.SourceFileLoader(name.replace("-", "_"), str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class Wave19AArchiveTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="w19a-arch-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.mod = _load_script("ap-archive")
        self.hook = _load_script("ap-disk-archive-hook")
        self.check = _load_script("ap-storage-check")
    def _old_time(self, days=10):
        t = (dt.datetime.now(dt.timezone.utc) - dt.timedelta(days=days)).timestamp()
        return t

    # spec: specs/ap/archive.md#R47
    # spec: specs/ap/archive.md#R38
    # R47 / R38: zero remote deletion commands across all Wave 19A scripts
    def test_r38_zero_remote_delete_grep(self):
        forbidden = re.compile(r"rclone\s+(?:delete|purge|moveto|deletefile|rmdir)\b|\b[\"'](?:delete|purge|moveto|deletefile|rmdir)[\"']")
        for fname in ("ap-archive", "ap-disk-archive-hook"):
            txt = (SCRIPTS / fname).read_text(encoding="utf-8")
            # Check specifically for rclone delete/purge/moveto/deletefile/rmdir invocations
            rclone_hits = re.findall(r"rclone[^\n]{0,80}", txt)
            for hit in rclone_hits:
                self.assertIsNone(
                    re.search(r"\b(?:delete|purge|moveto|deletefile|rmdir)\b", hit),
                    f"forbidden remote deletion in {fname}: {hit!r}",
                )
            self.assertNotIn('"purge"', txt, f"purge literal in {fname}")
            self.assertNotIn('"moveto"', txt, f"moveto literal in {fname}")
            self.assertNotIn('"deletefile"', txt, f"deletefile literal in {fname}")

    # spec: specs/ap/archive.md#R13
    # R13: 1 hardlinked session is excluded while clean st_nlink==1 session succeeds in the same run
    def test_r13_session_level_hardlink_exclusion_continues_run(self):
        roots = self.tmp / "roots"
        proj = roots / "projects" / "p1"
        proj.mkdir(parents=True)
        hl_s = proj / "hl-session.jsonl"
        hl_other = self.tmp / "hl-target.jsonl"
        hl_s.write_text('{"id":"hl"}\n')
        os.link(hl_s, hl_other)
        clean_s = proj / "clean-session.jsonl"
        clean_s.write_text('{"id":"clean"}\n')
        old_t = self._old_time(10)
        os.utime(hl_s, (old_t, old_t))
        os.utime(clean_s, (old_t, old_t))

        state_dir = self.tmp / "state"
        state_dir.mkdir(mode=0o700)
        cfg = self.tmp / "backup.json"
        rcp = self.tmp / "rcp.asc"
        rcp.write_bytes(b"PUB")
        cfg.write_text(json.dumps({"remote": "testremote:enc", "recipient": str(rcp)}))

        # Test plan excludes only hardlinked session
        env = {
            "AP_ARCHIVE_ROOTS": str(roots),
            "AP_ARCHIVE_STATE": str(state_dir),
            "AP_BACKUP_CONFIG": str(cfg),
            "AP_ARCHIVE_RECORD": "0",
        }
        with mock.patch.dict(os.environ, env, clear=False):
            now = dt.datetime.now(dt.timezone.utc).replace(microsecond=0)
            plan = self.mod.do_plan("session-records", now)
            self.assertEqual(plan["sessions"], 1)
            self.assertEqual(plan["excluded_unsafe_hardlink"], 1)

            # Test upload excludes only hardlinked session and succeeds for clean session
            def fake_stream(manifest, rows, mtime, recipient, dest, lock_fd=None, metas=None, open_fds=None, allow_unlinked=True):
                self.mod._LAST_STREAM_META = {
                    "ciphertext_sha256": "a" * 64,
                }
                return True, "0" * 32, 123, None

            def fake_list(remote, d):
                recs = self.mod.State().records()
                out = []
                for rid, r in recs.items():
                    if r.get("state") == "uploaded":
                        out.append({
                            "Name": f"{rid}.tar.zst.gpg",
                            "Size": r["remote_bytes"],
                            "Hashes": {"md5": r["md5"]},
                            "ID": f"id-{rid}",
                        })
                return out

            with mock.patch.object(self.mod, "stream", side_effect=fake_stream), \
                 mock.patch.object(self.mod, "list_remote", side_effect=fake_list):
                rec = self.mod.do_upload("session-records", now)
        self.assertEqual(rec["state"], "verified")
        self.assertEqual(rec["sessions"], 1)
        self.assertEqual(rec["excluded_unsafe_hardlink"], 1)
        self.assertEqual(rec["ciphertext_sha256"], "a" * 64)
        # On work@59, RECORD_OFFLOAD_PARAMS forwards Wave 19A tee metadata to record_offload_archive
        params = self.mod.archive_params_from_rec(rec)
        self.assertEqual(params.get("ciphertext_sha256"), "a" * 64)

    # spec: specs/ap/archive.md#R43
    # spec: specs/ap/archive.md#R48
    # R43 / MF-1: delta coverage + legacy manifest uncovered + per-archive manifest_corrupt isolation
    def test_delta_coverage_legacy_and_corrupt_isolation(self):
        state_dir = self.tmp / "state"
        state_dir.mkdir(mode=0o700)
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_STATE": str(state_dir)}, clear=False):
            st = self.mod.State()
            # 1) Intact Wave 19A manifest (with st_ino & ctime_ns)
            r1 = {"path": "a/b.jsonl", "size": 5, "mtime_ns": 100, "st_ino": 42, "ctime_ns": 200, "sha256": "1" * 64}
            m1 = (json.dumps(r1, separators=(",", ":")) + "\n").encode()
            id1 = "session-records-older-7d-20261219T000000Z-11111111"
            st.write_manifest(id1, m1)
            st.append({"id": id1, "class": "session-records", "state": "verified", "sha256": hashlib.sha256(m1).hexdigest()})
            # 2) Legacy manifest (missing st_ino & ctime_ns) -> uncovered for delta
            r2 = {"path": "old/leg.jsonl", "size": 9, "mtime_ns": 100, "sha256": "2" * 64}
            m2 = (json.dumps(r2, separators=(",", ":")) + "\n").encode()
            id2 = "session-records-older-14d-20261218T000000Z-22222222"
            st.write_manifest(id2, m2)
            st.append({"id": id2, "class": "session-records", "state": "verified", "sha256": hashlib.sha256(m2).hexdigest()})
            # 3) Corrupt manifest -> isolated, never blocks intact manifest
            id3 = "session-records-older-7d-20261217T000000Z-33333333"
            (state_dir / f"{id3}.manifest.gz").write_bytes(gzip.compress(b"corrupt"))
            st.append({"id": id3, "class": "session-records", "state": "verified", "sha256": "f" * 64})

            covered, corrupt = self.mod.load_covered_entries(st, "session-records")
            self.assertEqual(covered, {("a/b.jsonl", 42, 5, 100, 200)})
            self.assertEqual(corrupt, [id3])
            # Verify manifest_rows() handles BOTH legacy and Wave 19A manifests cleanly (restore/check-restore)
            self.assertIsNotNone(self.mod.manifest_rows(st, {"id": id1, "sha256": hashlib.sha256(m1).hexdigest()}))
            self.assertIsNotNone(self.mod.manifest_rows(st, {"id": id2, "sha256": hashlib.sha256(m2).hexdigest()}))
            self.assertIsNone(self.mod.manifest_rows(st, {"id": id3, "sha256": "f" * 64}))

    # spec: specs/ap/archive.md#R43
    # MF-5: skipped_cap & manifest_corrupt mark hook degraded AND trigger ap-storage-check alerts
    def test_mf5_skipped_cap_and_manifest_corrupt_alerts(self):
        self.assertEqual(self.hook.PRUNABLE_PENDING_STATES, frozenset({"uploaded"}))
        self.assertEqual(self.hook.MAX_OPEN_VERIFIED_PER_CLASS, 8)
        self.assertEqual(self.hook.CLASS_UPLOAD_CADENCE_SECONDS, 86400)

        state_dir = self.tmp / "hook-state"
        state_dir.mkdir(mode=0o700)
        cfg = self.tmp / "backup.json"
        cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:enc", "recipient": str(self.tmp / "r.asc")}))
        # Seed 8 open verified archives for session-records (one with corrupt manifest)
        lines = []
        for i in range(8):
            rid = f"session-records-older-7d-2026120{i+1}T000000Z-{i:08x}"
            if i == 0:
                (state_dir / f"{rid}.manifest.gz").write_bytes(gzip.compress(b"bad"))
                sha = "0" * 64
            else:
                m = b'{"path":"x"}\n'
                (state_dir / f"{rid}.manifest.gz").write_bytes(gzip.compress(m))
                sha = hashlib.sha256(m).hexdigest()
            lines.append(json.dumps({"id": rid, "class": "session-records", "state": "verified", "sha256": sha}))
        (state_dir / "log.jsonl").write_text("\n".join(lines) + "\n")

        fake_arch = self.tmp / "fake-arch"
        fake_arch.write_text("#!/usr/bin/env python3\nimport sys\nprint('{\"class\":\"' + sys.argv[2] + '\",\"bytes\":0}')\n")
        os.chmod(fake_arch, 0o755)
        cp = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPTS / "ap-disk-archive-hook"),
             "--config", str(cfg), "--state", str(state_dir), "--ap-archive", str(fake_arch),
             "--free-bytes", str(50 * (1 << 30))],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(cp.returncode, 0, cp.stderr)
        hstatus = json.loads((state_dir / "hook-last.json").read_text())
        self.assertEqual(hstatus["status"], "degraded")
        self.assertIn("session-records", hstatus["skipped_cap"])
        self.assertEqual(len(hstatus["manifest_corrupt_archives"]), 1)

        # Feed that exact hook-last.json into ap-storage-check and assert real triggers fire!
        now_dt = dt.datetime.now(dt.timezone.utc)
        summary, mf, tr = self.check.inspect_archive_hook(state_dir, cfg, 48.0, 1, now_dt)
        self.assertEqual(mf, [])
        metrics = {e["metric"] for e in tr}
        self.assertIn("archive_hook_degraded", metrics)
        self.assertIn("archive_hook_skipped_cap", metrics)
        self.assertIn("archive_hook_manifest_corrupt", metrics)
        self.assertEqual(summary["skipped_cap"], ["session-records"])


if __name__ == "__main__":
    unittest.main()
