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
        (state_dir / "held-paths.json").write_text('{"schema_version":1,"held":[]}\n', encoding="utf-8")
        os.chmod(state_dir / "held-paths.json", 0o600)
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
        self.assertEqual(self.hook.CLASS_UPLOAD_CADENCE_SECONDS, 72000)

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

    # spec: specs/ap/archive.md#R43
    def test_r43_daily_pass_uploads_full_dump_every_day(self):
        """Two daily passes 24 hours apart must both upload pg-dumps-old even when the first upload is stamped three minutes after its check."""
        state_dir = self.tmp / "cadence-state"
        state_dir.mkdir(mode=0o700)
        cfg = self.tmp / "backup.json"
        cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:enc", "recipient": str(self.tmp / "r.asc")}))
        stamp_file = self.tmp / "stamp.txt"
        calls_file = self.tmp / "calls.log"
        fake_arch = self.tmp / "fake-arch-cadence"
        fake_arch.write_text(
            "#!/usr/bin/env python3\n"
            "import gzip, hashlib, json, os, sys\n"
            f"stamp_file = {str(stamp_file)!r}\n"
            f"calls_file = {str(calls_file)!r}\n"
            f"state_dir = {str(state_dir)!r}\n"
            "args = sys.argv[1:]\n"
            "with open(calls_file, 'a') as f:\n"
            "    f.write(' '.join(args) + '\\n')\n"
            "if args[0] == 'plan':\n"
            "    b = 1024 if args[1] == 'pg-dumps-old' else 0\n"
            "    print(json.dumps({'class': args[1], 'bytes': b}))\n"
            "    sys.exit(0)\n"
            "if args[0] == 'upload' and len(args) == 2:\n"
            "    cls = args[1]\n"
            "    stamp = open(stamp_file).read().strip()\n"
            "    m = (json.dumps({'path': f'dump/{stamp}.dump'}) + '\\n').encode()\n"
            "    sha = hashlib.sha256(m).hexdigest()\n"
            "    rid = f'{cls}-older-2d-{stamp}-{sha[:8]}'\n"
            "    with open(os.path.join(state_dir, f'{rid}.manifest.gz'), 'wb') as mf:\n"
            "        mf.write(gzip.compress(m))\n"
            "    rec = {'id': rid, 'class': cls, 'state': 'verified', 'sha256': sha}\n"
            "    with open(os.path.join(state_dir, 'log.jsonl'), 'a') as lf:\n"
            "        lf.write(json.dumps(rec) + '\\n')\n"
            "    print(json.dumps(rec))\n"
            "    sys.exit(0)\n"
            "sys.exit(2)\n",
            encoding="utf-8",
        )
        os.chmod(fake_arch, 0o755)

        t0 = dt.datetime(2026, 12, 21, 2, 4, 10, tzinfo=dt.timezone.utc)
        t0_upload = t0 + dt.timedelta(minutes=3)
        t1 = t0 + dt.timedelta(hours=24)
        t1_upload = t1 + dt.timedelta(minutes=3)
        t2_too_soon = t1 + dt.timedelta(hours=1)
        argv = [
            "--config", str(cfg),
            "--state", str(state_dir),
            "--ap-archive", str(fake_arch),
            "--free-bytes", str(10 * (1 << 30)),
        ]

        # Pass 1 at T0: uploads pg-dumps-old and stamps the archive at T0 + 3 min.
        stamp_file.write_text(t0_upload.strftime("%Y%m%dT%H%M%SZ"), encoding="utf-8")
        with mock.patch.object(self.hook.time, "time", return_value=t0.timestamp()):
            self.assertEqual(self.hook.main(argv), 0)
        h1 = json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))
        self.assertEqual(h1["status"], "ok")
        self.assertEqual([u["class"] for u in h1["uploaded"]], ["pg-dumps-old"])

        # Pass 2 at T0 + 24 h (86,220 s after the prior upload stamp): must upload again.
        stamp_file.write_text(t1_upload.strftime("%Y%m%dT%H%M%SZ"), encoding="utf-8")
        with mock.patch.object(self.hook.time, "time", return_value=t1.timestamp()):
            self.assertEqual(self.hook.main(argv), 0)
        h2 = json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))
        self.assertEqual(h2["status"], "ok")
        self.assertNotIn("pg-dumps-old", h2["skipped_cadence"])
        self.assertEqual([u["class"] for u in h2["uploaded"]], ["pg-dumps-old"])

        # Pass 3 at T1 + 1 h (well under 72,000 s): must be skipped by cadence.
        with mock.patch.object(self.hook.time, "time", return_value=t2_too_soon.timestamp()):
            self.assertEqual(self.hook.main(argv), 0)
        h3 = json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))
        self.assertIn("pg-dumps-old", h3["skipped_cadence"])
        self.assertEqual(h3["uploaded"], [])
        uploads = [l for l in calls_file.read_text(encoding="utf-8").splitlines() if l == "upload pg-dumps-old"]
        self.assertEqual(len(uploads), 2)

    # spec: specs/ap/archive.md#R43
    # spec: specs/ap/archive.md#R48
    def test_r43_pg_dumps_old_continues_daily_uploads_past_open_cap(self):
        """pg-dumps-old is upload-only and locally rotated by ap-pg dump, so >= 8 open verified/restorable records must not cap daily uploads."""
        state_dir = self.tmp / "pg-dumps-cap-state"
        state_dir.mkdir(mode=0o700)
        cfg = self.tmp / "backup.json"
        cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:enc", "recipient": str(self.tmp / "r.asc")}))
        stamp_file = self.tmp / "pg-cap-stamp.txt"
        calls_file = self.tmp / "pg-cap-calls.log"
        fake_arch = self.tmp / "fake-arch-pg-cap"
        fake_arch.write_text(
            "#!/usr/bin/env python3\n"
            "import gzip, hashlib, json, os, sys\n"
            f"stamp_file = {str(stamp_file)!r}\n"
            f"calls_file = {str(calls_file)!r}\n"
            f"state_dir = {str(state_dir)!r}\n"
            "args = sys.argv[1:]\n"
            "with open(calls_file, 'a') as f:\n"
            "    f.write(' '.join(args) + '\\n')\n"
            "if args[0] == 'plan':\n"
            "    b = 2048 if args[1] == 'pg-dumps-old' else 0\n"
            "    print(json.dumps({'class': args[1], 'bytes': b}))\n"
            "    sys.exit(0)\n"
            "if args[0] == 'upload' and len(args) == 2:\n"
            "    cls = args[1]\n"
            "    stamp = open(stamp_file).read().strip()\n"
            "    m = (json.dumps({'path': f'dump/{stamp}.dump'}) + '\\n').encode()\n"
            "    sha = hashlib.sha256(m).hexdigest()\n"
            "    rid = f'{cls}-older-2d-{stamp}-{sha[:8]}'\n"
            "    with open(os.path.join(state_dir, f'{rid}.manifest.gz'), 'wb') as mf:\n"
            "        mf.write(gzip.compress(m))\n"
            "    rec = {'id': rid, 'class': cls, 'state': 'verified', 'sha256': sha}\n"
            "    with open(os.path.join(state_dir, 'log.jsonl'), 'a') as lf:\n"
            "        lf.write(json.dumps(rec) + '\\n')\n"
            "    print(json.dumps(rec))\n"
            "    sys.exit(0)\n"
            "sys.exit(2)\n",
            encoding="utf-8",
        )
        os.chmod(fake_arch, 0o755)

        # Seed 8 open pg-dumps-old records (4 restorable + 4 verified), ending on 2026-12-20 02:07:10Z.
        seed_lines = []
        base = dt.datetime(2026, 12, 13, 2, 7, 10, tzinfo=dt.timezone.utc)
        for i in range(8):
            stamp = (base + dt.timedelta(days=i)).strftime("%Y%m%dT%H%M%SZ")
            m = (json.dumps({"path": f"dump/seed-{i}.dump"}) + "\n").encode()
            sha = hashlib.sha256(m).hexdigest()
            rid = f"pg-dumps-old-older-2d-{stamp}-{sha[:8]}"
            (state_dir / f"{rid}.manifest.gz").write_bytes(gzip.compress(m))
            st = "restorable" if i < 4 else "verified"
            seed_lines.append(json.dumps({"id": rid, "class": "pg-dumps-old", "state": st, "sha256": sha}))
        (state_dir / "log.jsonl").write_text("\n".join(seed_lines) + "\n", encoding="utf-8")

        t0 = dt.datetime(2026, 12, 21, 2, 4, 10, tzinfo=dt.timezone.utc)
        t1 = t0 + dt.timedelta(hours=24)
        t2_soon = t1 + dt.timedelta(hours=1)
        argv = [
            "--config", str(cfg),
            "--state", str(state_dir),
            "--ap-archive", str(fake_arch),
            "--free-bytes", str(10 * (1 << 30)),
        ]

        # Pass 1 with 8 open records: must upload 9th archive cleanly.
        stamp_file.write_text((t0 + dt.timedelta(minutes=3)).strftime("%Y%m%dT%H%M%SZ"), encoding="utf-8")
        with mock.patch.object(self.hook.time, "time", return_value=t0.timestamp()):
            self.assertEqual(self.hook.main(argv), 0)
        h1 = json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))
        self.assertEqual(h1["status"], "ok")
        self.assertNotIn("pg-dumps-old", h1["skipped_cap"])
        self.assertEqual([u["class"] for u in h1["uploaded"]], ["pg-dumps-old"])

        # Pass 2 with 9 open records: must upload 10th archive cleanly.
        stamp_file.write_text((t1 + dt.timedelta(minutes=3)).strftime("%Y%m%dT%H%M%SZ"), encoding="utf-8")
        with mock.patch.object(self.hook.time, "time", return_value=t1.timestamp()):
            self.assertEqual(self.hook.main(argv), 0)
        h2 = json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))
        self.assertEqual(h2["status"], "ok")
        self.assertNotIn("pg-dumps-old", h2["skipped_cap"])
        self.assertEqual([u["class"] for u in h2["uploaded"]], ["pg-dumps-old"])

        # Pass 3 at T1 + 1 h: still governed by the 20h cadence floor.
        with mock.patch.object(self.hook.time, "time", return_value=t2_soon.timestamp()):
            self.assertEqual(self.hook.main(argv), 0)
        h3 = json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))
        self.assertNotIn("pg-dumps-old", h3["skipped_cap"])
        self.assertIn("pg-dumps-old", h3["skipped_cadence"])
        self.assertEqual(h3["uploaded"], [])
        uploads = [l for l in calls_file.read_text(encoding="utf-8").splitlines() if l == "upload pg-dumps-old"]
        self.assertEqual(len(uploads), 2)

    # spec: specs/ap/archive.md#R43
    # spec: specs/ap/archive.md#R48
    def test_r43_pg_dumps_old_uploads_above_free_floor_with_zero_reclaimable_and_first(self):
        """pg-dumps-old must upload even when free >= 30 GiB and reclaimable == 0 (including when prunable classes are capped), and upload before other classes."""
        state_dir = self.tmp / "pg-dumps-gate-state"
        state_dir.mkdir(mode=0o700)
        cfg = self.tmp / "backup.json"
        cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:enc", "recipient": str(self.tmp / "r.asc")}))
        plan_cfg_file = self.tmp / "pg-gate-plan.json"
        stamp_file = self.tmp / "pg-gate-stamp.txt"
        calls_file = self.tmp / "pg-gate-calls.log"
        fake_arch = self.tmp / "fake-arch-pg-gate"
        fake_arch.write_text(
            "#!/usr/bin/env python3\n"
            "import gzip, hashlib, json, os, sys\n"
            f"plan_cfg_file = {str(plan_cfg_file)!r}\n"
            f"stamp_file = {str(stamp_file)!r}\n"
            f"calls_file = {str(calls_file)!r}\n"
            f"state_dir = {str(state_dir)!r}\n"
            "args = sys.argv[1:]\n"
            "with open(calls_file, 'a') as f:\n"
            "    f.write(' '.join(args) + '\\n')\n"
            "plan_map = json.loads(open(plan_cfg_file).read())\n"
            "if args[0] == 'plan':\n"
            "    print(json.dumps({'class': args[1], 'bytes': int(plan_map.get(args[1], 0))}))\n"
            "    sys.exit(0)\n"
            "if args[0] == 'upload' and len(args) == 2:\n"
            "    cls = args[1]\n"
            "    stamp = open(stamp_file).read().strip()\n"
            "    m = (json.dumps({'path': f'{cls}/{stamp}.dat'}) + '\\n').encode()\n"
            "    sha = hashlib.sha256(m).hexdigest()\n"
            "    rid = f'{cls}-older-2d-{stamp}-{sha[:8]}'\n"
            "    with open(os.path.join(state_dir, f'{rid}.manifest.gz'), 'wb') as mf:\n"
            "        mf.write(gzip.compress(m))\n"
            "    rec = {'id': rid, 'class': cls, 'state': 'verified', 'sha256': sha}\n"
            "    with open(os.path.join(state_dir, 'log.jsonl'), 'a') as lf:\n"
            "        lf.write(json.dumps(rec) + '\\n')\n"
            "    print(json.dumps(rec))\n"
            "    sys.exit(0)\n"
            "sys.exit(2)\n",
            encoding="utf-8",
        )
        os.chmod(fake_arch, 0o755)

        t0 = dt.datetime(2026, 12, 21, 2, 4, 10, tzinfo=dt.timezone.utc)
        high_free = str(35 * (1 << 30))

        # Case 1: free >= 30 GiB, 0 reclaimable bytes (session-records/task-dirs empty), evals-gt7d non-empty,
        # pg-dumps-old non-empty -> ONLY pg-dumps-old uploads; other classes stay gated.
        plan_cfg_file.write_text(json.dumps({"pg-dumps-old": 4096, "evals-gt7d": 8192}), encoding="utf-8")
        stamp_file.write_text((t0 + dt.timedelta(minutes=2)).strftime("%Y%m%dT%H%M%SZ"), encoding="utf-8")
        argv_high = ["--config", str(cfg), "--state", str(state_dir), "--ap-archive", str(fake_arch), "--free-bytes", high_free]
        with mock.patch.object(self.hook.time, "time", return_value=t0.timestamp()):
            self.assertEqual(self.hook.main(argv_high), 0)
        h1 = json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))
        self.assertEqual(h1["status"], "ok")
        self.assertIsNone(h1["skip_reason"])
        self.assertEqual([u["class"] for u in h1["uploaded"]], ["pg-dumps-old"])

        # Case 2: free >= 30 GiB, BOTH prunable classes capped at 8 (so total_reclaimable == 0) AND pg-dumps-old
        # has 8 open records -> pg-dumps-old still uploads past cap and above the free-space floor.
        seed_lines = []
        base = dt.datetime(2026, 12, 13, 2, 7, 10, tzinfo=dt.timezone.utc)
        for cls in ("session-records", "task-dirs", "pg-dumps-old"):
            for i in range(8):
                stamp = (base + dt.timedelta(days=i)).strftime("%Y%m%dT%H%M%SZ")
                m = (json.dumps({"path": f"{cls}/seed-{i}.dat"}) + "\n").encode()
                sha = hashlib.sha256(m).hexdigest()
                rid = f"{cls}-older-2d-{stamp}-{sha[:8]}"
                (state_dir / f"{rid}.manifest.gz").write_bytes(gzip.compress(m))
                seed_lines.append(json.dumps({"id": rid, "class": cls, "state": "verified", "sha256": sha}))
        (state_dir / "log.jsonl").write_text("\n".join(seed_lines) + "\n", encoding="utf-8")
        calls_file.write_text("", encoding="utf-8")
        t1 = t0 + dt.timedelta(hours=24)
        stamp_file.write_text((t1 + dt.timedelta(minutes=2)).strftime("%Y%m%dT%H%M%SZ"), encoding="utf-8")
        with mock.patch.object(self.hook.time, "time", return_value=t1.timestamp()):
            self.assertEqual(self.hook.main(argv_high), 0)
        h2 = json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))
        self.assertEqual(h2["status"], "degraded")
        self.assertEqual(h2["skip_reason"], "skipped_cap")
        self.assertIn("session-records", h2["skipped_cap"])
        self.assertIn("task-dirs", h2["skipped_cap"])
        self.assertNotIn("pg-dumps-old", h2["skipped_cap"])
        self.assertEqual([u["class"] for u in h2["uploaded"]], ["pg-dumps-old"])

        # Case 3: free >= 30 GiB, reclaimable < 1 GiB, pg-dumps-old == 0 -> threshold_unmet (0 uploads).
        (state_dir / "log.jsonl").write_text("", encoding="utf-8")
        plan_cfg_file.write_text(json.dumps({"session-records": 1000, "task-dirs": 1000, "pg-dumps-old": 0}), encoding="utf-8")
        calls_file.write_text("", encoding="utf-8")
        with mock.patch.object(self.hook.time, "time", return_value=t1.timestamp()):
            self.assertEqual(self.hook.main(argv_high), 0)
        h3 = json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))
        self.assertEqual(h3["status"], "skipped")
        self.assertEqual(h3["skip_reason"], "threshold_unmet")
        self.assertEqual(h3["uploaded"], [])

        # Case 4: gate open (free < 30 GiB) with multiple classes ready -> pg-dumps-old uploads FIRST.
        plan_cfg_file.write_text(
            json.dumps({"session-records": 1024, "evals-gt7d": 2048, "pg-dumps-old": 4096}),
            encoding="utf-8",
        )
        calls_file.write_text("", encoding="utf-8")
        t2 = t1 + dt.timedelta(hours=24)
        stamp_file.write_text((t2 + dt.timedelta(minutes=2)).strftime("%Y%m%dT%H%M%SZ"), encoding="utf-8")
        argv_low = [
            "--config", str(cfg), "--state", str(state_dir),
            "--ap-archive", str(fake_arch), "--free-bytes", str(10 * (1 << 30)),
        ]
        with mock.patch.object(self.hook.time, "time", return_value=t2.timestamp()):
            self.assertEqual(self.hook.main(argv_low), 0)
        h4 = json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))
        self.assertEqual(h4["status"], "ok")
        self.assertEqual([u["class"] for u in h4["uploaded"]], ["pg-dumps-old", "session-records", "evals-gt7d"])
        upload_calls = [l for l in calls_file.read_text(encoding="utf-8").splitlines() if l.startswith("upload ")]
        self.assertEqual(upload_calls, ["upload pg-dumps-old", "upload session-records", "upload evals-gt7d"])

    def _run_eight_open_verified(self, cls, age, path_prefix):
        state_dir = self.tmp / f"{cls}-cap-state"
        state_dir.mkdir(mode=0o700)
        cfg = self.tmp / f"{cls}-backup.json"
        cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:enc", "recipient": str(self.tmp / "r.asc")}))
        seed_lines = []
        base = dt.datetime(2026, 12, 13, 2, 7, 10, tzinfo=dt.timezone.utc)
        for i in range(8):
            stamp = (base + dt.timedelta(days=i)).strftime("%Y%m%dT%H%M%SZ")
            m = (json.dumps({"path": f"{path_prefix}/seed-{i}.dat"}) + "\n").encode()
            sha = hashlib.sha256(m).hexdigest()
            rid = f"{cls}-older-{age}-{stamp}-{sha[:8]}"
            (state_dir / f"{rid}.manifest.gz").write_bytes(gzip.compress(m))
            seed_lines.append(json.dumps({"id": rid, "class": cls, "state": "verified", "sha256": sha}))
        (state_dir / "log.jsonl").write_text("\n".join(seed_lines) + "\n", encoding="utf-8")
        fake_arch = self.tmp / f"fake-arch-{cls}"
        fake_arch.write_text("#!/usr/bin/env python3\nimport json, sys\nprint(json.dumps({'class': sys.argv[2], 'bytes': 0}))\n")
        os.chmod(fake_arch, 0o755)
        now = dt.datetime(2026, 12, 22, 2, 4, 10, tzinfo=dt.timezone.utc)
        argv = ["--config", str(cfg), "--state", str(state_dir), "--ap-archive", str(fake_arch), "--free-bytes", str(50 * (1 << 30))]
        with mock.patch.object(self.hook.time, "time", return_value=now.timestamp()):
            self.assertEqual(self.hook.main(argv), 0)
        return json.loads((state_dir / "hook-last.json").read_text(encoding="utf-8"))

    # spec: specs/ap/archive.md#R43
    def test_r43_upload_only_classes_not_capped_at_eight(self):
        """Unpruned upload-only classes must not set skipped_cap or degraded at 8 open verified records."""
        h = self._run_eight_open_verified("evals-gt7d", "7d", "evals")
        self.assertNotIn("evals-gt7d", h["skipped_cap"])
        self.assertNotEqual(h["status"], "degraded")

    # spec: specs/ap/archive.md#R43
    def test_r43_agy_sessions_still_capped_at_eight(self):
        """agy-sessions is pruned under policy (R64), so 8 open verified records must still emit skipped_cap and degraded."""
        h = self._run_eight_open_verified("agy-sessions", "1d", "agy")
        self.assertIn("agy-sessions", h["skipped_cap"])
        self.assertEqual(h["status"], "degraded")


if __name__ == "__main__":
    unittest.main()
