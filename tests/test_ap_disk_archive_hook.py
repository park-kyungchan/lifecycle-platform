"""Wave 12 tests for scripts/ap-disk-archive-hook (hook.lock, R11 --reconcile-only, killpg, F2, F10, F11)."""
import fcntl
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
HOOK = REPO / "scripts" / "ap-disk-archive-hook"


class ApDiskArchiveHookTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="w12-hook-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.state = self.tmp / "state"
        self.state.mkdir(mode=0o700)
        self.cfg = self.tmp / "backup.json"
        self.cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:enc", "recipient": str(self.tmp / "r.asc")}))

    def _run_hook(self, fake_arch, extra_args=()):
        return subprocess.run(
            [
                sys.executable, "-I", "-B", str(HOOK),
                "--config", str(self.cfg),
                "--state", str(self.state),
                "--ap-archive", str(fake_arch),
                *extra_args,
            ],
            capture_output=True, text=True, timeout=60,
        )

    def test_cycle_wide_hook_lock_refuses_busy(self):
        fake = self.tmp / "fake.py"
        fake.write_text("#!/usr/bin/env python3\nimport sys\nsys.exit(0)\n")
        os.chmod(fake, 0o755)
        lfd = os.open(self.state / "hook.lock", os.O_CREAT | os.O_RDWR, 0o600)
        fcntl.flock(lfd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        try:
            cp = self._run_hook(fake)
        finally:
            os.close(lfd)
        self.assertEqual(cp.returncode, 0)
        self.assertEqual(json.loads(cp.stdout)["status"], "hook_busy")
        self.assertFalse((self.state / "hook-last.json").exists())

    # 2-cycle R11 reconciliation + config/state propagation + F10 0644 status file mode
    def test_reconcile_only_two_cycle_and_env_propagation(self):
        rid = "evals-gt7d-older-7d-20261218T000000Z-abcdef01"
        (self.state / "log.jsonl").write_text(json.dumps({
            "id": rid, "class": "evals-gt7d", "state": "uploading",
        }) + "\n")
        seen = self.tmp / "seen.jsonl"
        fake = self.tmp / "fake.py"
        fake.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            f"with open({str(seen)!r}, 'a') as f:\n"
            "    f.write(json.dumps({'argv': sys.argv[1:], 'cfg': os.environ.get('AP_BACKUP_CONFIG'), 'st': os.environ.get('AP_ARCHIVE_STATE')}) + '\\n')\n"
            "if sys.argv[1:3] == ['upload', '--reconcile-only']:\n"
            "    st = os.environ['AP_ARCHIVE_STATE']\n"
            f"    open(os.path.join(st, 'log.jsonl'), 'a').write(json.dumps({{'id': {rid!r}, 'class': 'evals-gt7d', 'state': 'abandoned'}}) + '\\n')\n"
            "    print(json.dumps({'state': 'reconciled', 'class': sys.argv[3]}))\n"
            "    sys.exit(0)\n"
            "if sys.argv[1] == 'plan':\n"
            "    print(json.dumps({'class': sys.argv[2], 'bytes': 0}))\n"
            "    sys.exit(0)\n"
            "sys.exit(0)\n"
        )
        os.chmod(fake, 0o755)
        cp1 = self._run_hook(fake, ["--free-bytes", str(50 * (1 << 30))])
        self.assertEqual(cp1.returncode, 0, cp1.stderr)
        st1 = json.loads((self.state / "hook-last.json").read_text())
        self.assertEqual(st1["reconciled"], ["evals-gt7d"])
        self.assertEqual(stat.S_IMODE((self.state / "hook-last.json").lstat().st_mode), 0o644)
        self.assertEqual(st1["status"], "skipped")
        self.assertEqual(st1["skip_reason"], "threshold_unmet")
        calls = [json.loads(l) for l in seen.read_text().splitlines()]
        self.assertTrue(all(c["cfg"] == str(self.cfg) and c["st"] == str(self.state) for c in calls))

        # Cycle 2: no longer in uploading, so --reconcile-only is NOT called again
        seen.write_text("")
        cp2 = self._run_hook(fake, ["--free-bytes", str(50 * (1 << 30))])
        self.assertEqual(cp2.returncode, 0)
        st2 = json.loads((self.state / "hook-last.json").read_text())
        self.assertEqual(st2["reconciled"], [])

    # Orphan descendant cleanup via os.killpg even when immediate child exits early
    def test_descendant_killpg_cleanup(self):
        desc_pid_file = self.tmp / "desc.pid"
        fake = self.tmp / "fake.py"
        fake.write_text(
            "#!/usr/bin/env python3\n"
            "import subprocess, sys\n"
            "if sys.argv[1] == 'plan':\n"
            f"    p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'])\n"
            f"    open({str(desc_pid_file)!r}, 'w').write(str(p.pid))\n"
            "    print('{\"class\":\"' + sys.argv[2] + '\",\"bytes\":0}')\n"
            "    sys.exit(0)\n"
            "sys.exit(0)\n"
        )
        os.chmod(fake, 0o755)
        cp = self._run_hook(fake, ["--free-bytes", str(50 * (1 << 30)), "--term-grace", "0.5"])
        self.assertEqual(cp.returncode, 0)
        self.assertTrue(desc_pid_file.exists())
        dpid = int(desc_pid_file.read_text().strip())
        dead = False
        for _ in range(20):
            try:
                os.kill(dpid, 0)
                time.sleep(0.05)
            except ProcessLookupError:
                dead = True
                break
        self.assertTrue(dead, f"descendant pid {dpid} survived hook cleanup")

    # Pre-first-op deadline exhaustion is degraded; corrupt prior status resets counter safely
    def test_pre_first_op_deadline_degraded_and_corrupt_prior(self):
        (self.state / "hook-last.json").write_text("{corrupt")
        fake = self.tmp / "fake.py"
        fake.write_text("#!/usr/bin/env python3\nimport sys\nsys.exit(0)\n")
        os.chmod(fake, 0o755)
        cp = self._run_hook(fake, ["--global-timeout", "10", "--term-grace", "35"])
        self.assertEqual(cp.returncode, 0)
        st = json.loads((self.state / "hook-last.json").read_text())
        self.assertEqual(st["status"], "degraded")
        self.assertEqual(st["skip_reason"], "deadline_exceeded")
        self.assertTrue(st["prior_status_invalid"])
        self.assertEqual(st["consecutive_degraded_cycles"], 1)

    # F2 + F11: store_record_failed and output_truncated are preserved in ALLOWED_ERROR_CODES
    def test_f2_f11_error_codes_and_truncation(self):
        fake = self.tmp / "fake.py"
        fake.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "if sys.argv[1:3] == ['plan', 'evals-gt7d']:\n"
            "    sys.stdout.write('A' * 300000)\n"
            "    sys.exit(0)\n"
            "if sys.argv[1:3] == ['plan', 'pg-dumps-old']:\n"
            "    print('{\"error\":{\"code\":\"store_record_failed\"}}', file=sys.stderr)\n"
            "    sys.exit(3)\n"
            "print('{\"class\":\"' + sys.argv[2] + '\",\"bytes\":0}')\n"
        )
        os.chmod(fake, 0o755)
        cp = self._run_hook(fake, ["--free-bytes", str(50 * (1 << 30))])
        self.assertEqual(cp.returncode, 0)
        st = json.loads((self.state / "hook-last.json").read_text())
        self.assertEqual(st["status"], "degraded")
        by_cls = {e["class"]: e["error_code"] for e in st["plan_errors"]}
        self.assertEqual(by_cls["evals-gt7d"], "output_truncated")
        self.assertEqual(by_cls["pg-dumps-old"], "store_record_failed")

    # spec: specs/ap/archive.md#R60
    def test_held_paths_unreadable_recorded_in_plan_and_upload(self):
        uploads_log = self.tmp / "uploads.log"
        fake = self.tmp / "fake.py"
        fake.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "if sys.argv[1] == 'plan':\n"
            "    if sys.argv[2] == 'task-dirs':\n"
            "        print('{\"class\":\"task-dirs\",\"bytes\":2000000000}')\n"
            "        sys.exit(0)\n"
            "    if sys.argv[2] == 'session-records':\n"
            "        print('{\"error\":{\"code\":\"held_paths_unreadable\"}}', file=sys.stderr)\n"
            "        sys.exit(2)\n"
            "    print('{\"class\":\"' + sys.argv[2] + '\",\"bytes\":0}')\n"
            "    sys.exit(0)\n"
            "if sys.argv[1] == 'upload':\n"
            f"    with open({str(uploads_log)!r}, 'a') as f:\n"
            "        f.write(sys.argv[2] + '\\n')\n"
            "    print('{\"error\":{\"code\":\"held_paths_unreadable\"}}', file=sys.stderr)\n"
            "    sys.exit(2)\n"
            "sys.exit(0)\n"
        )
        os.chmod(fake, 0o755)
        cp = self._run_hook(fake, ["--free-bytes", str(50 * (1 << 30))])
        self.assertEqual(cp.returncode, 0, cp.stderr)
        st = json.loads((self.state / "hook-last.json").read_text())
        self.assertEqual(st["status"], "degraded")
        self.assertEqual(st["uploaded"], [])
        self.assertEqual(st["plan_errors"], [
            {"class": "session-records", "rc": 2, "error_code": "held_paths_unreadable"},
        ])
        self.assertEqual(st["upload_errors"], [
            {"class": "task-dirs", "rc": 2, "error_code": "held_paths_unreadable", "reconcile_action": "no_record_no_retry"},
        ])
        self.assertEqual(uploads_log.read_text().splitlines(), ["task-dirs"])

        # When every plan refuses held_paths_unreadable, no upload is attempted at all.
        uploads_log.unlink()
        fake_all = self.tmp / "fake_all.py"
        fake_all.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "if sys.argv[1] == 'upload':\n"
            f"    with open({str(uploads_log)!r}, 'a') as f:\n"
            "        f.write(sys.argv[2] + '\\n')\n"
            "print('{\"error\":{\"code\":\"held_paths_unreadable\"}}', file=sys.stderr)\n"
            "sys.exit(2)\n"
        )
        os.chmod(fake_all, 0o755)
        cp2 = self._run_hook(fake_all, ["--free-bytes", str(50 * (1 << 30))])
        self.assertEqual(cp2.returncode, 0, cp2.stderr)
        st2 = json.loads((self.state / "hook-last.json").read_text())
        self.assertEqual(st2["status"], "degraded")
        self.assertEqual(st2["uploaded"], [])
        self.assertEqual(st2["upload_errors"], [])
        self.assertFalse(uploads_log.exists())
        self.assertEqual(len(st2["plan_errors"]), 9)
        self.assertTrue(all(e["error_code"] == "held_paths_unreadable" and e["rc"] == 2 for e in st2["plan_errors"]))

    def test_retired_pg_hot_dumps_old_still_maintained_not_planned_or_uploaded(self):
        rid_uploading = "pg-hot-dumps-old-older-1d-20261218T000000Z-aaaa1111"
        rid_uploaded = "pg-hot-dumps-old-older-1d-20261218T010000Z-bbbb2222"
        rid_verified_corrupt = "pg-hot-dumps-old-older-1d-20261218T020000Z-cccc3333"
        (self.state / f"{rid_verified_corrupt}.manifest.gz").write_bytes(b"not-gzip")
        (self.state / "log.jsonl").write_text(
            "\n".join([
                json.dumps({"id": rid_uploading, "class": "pg-hot-dumps-old", "state": "uploading"}),
                json.dumps({"id": rid_uploaded, "class": "pg-hot-dumps-old", "state": "uploaded"}),
                json.dumps({"id": rid_verified_corrupt, "class": "pg-hot-dumps-old", "state": "verified", "sha256": "0" * 64}),
            ]) + "\n"
        )
        seen = self.tmp / "seen.jsonl"
        fake = self.tmp / "fake.py"
        fake.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            f"with open({str(seen)!r}, 'a') as f:\n"
            "    f.write(json.dumps(sys.argv[1:]) + '\\n')\n"
            "if sys.argv[1:3] == ['upload', '--reconcile-only']:\n"
            "    print(json.dumps({'state': 'reconciled', 'class': sys.argv[3]}))\n"
            "    sys.exit(0)\n"
            "if sys.argv[1:3] == ['upload', '--verify']:\n"
            "    print(json.dumps({'state': 'verified', 'id': sys.argv[3]}))\n"
            "    sys.exit(0)\n"
            "if sys.argv[1] == 'plan':\n"
            "    print(json.dumps({'class': sys.argv[2], 'bytes': 0}))\n"
            "    sys.exit(0)\n"
            "sys.exit(0)\n"
        )
        os.chmod(fake, 0o755)
        cp = self._run_hook(fake, ["--free-bytes", str(50 * (1 << 30))])
        self.assertEqual(cp.returncode, 0, cp.stderr)
        st = json.loads((self.state / "hook-last.json").read_text())
        calls = [json.loads(l) for l in seen.read_text().splitlines()]
        self.assertEqual(st["reconciled"], ["pg-hot-dumps-old"])
        self.assertIn(["upload", "--reconcile-only", "pg-hot-dumps-old"], calls)
        self.assertEqual(st["verified_tried"], [rid_uploaded])
        self.assertIn(["upload", "--verify", rid_uploaded], calls)
        self.assertEqual(st["manifest_corrupt_archives"], [rid_verified_corrupt])
        self.assertEqual(st["status"], "degraded")
        self.assertEqual(st["skip_reason"], "manifest_corrupt")
        self.assertFalse(any(c[0] == "plan" and c[1] == "pg-hot-dumps-old" for c in calls))
        self.assertFalse(any(c[0] == "upload" and len(c) == 2 and c[1] == "pg-hot-dumps-old" for c in calls))
        self.assertNotIn("pg-hot-dumps-old", st["skipped_cap"])
        self.assertNotIn("pg-hot-dumps-old", st["skipped_cadence"])
        self.assertNotIn("pg-hot-dumps-old", st["skipped_pending"])


if __name__ == "__main__":
    unittest.main()
