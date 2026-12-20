"""Wave 12 tests for scripts/ap-storage-check (backup.json fail-closed, hook-last.json, independent / check)."""
import datetime as dt
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
CHECK = REPO / "scripts" / "ap-storage-check"


class ApStorageCheckTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="w12-sc-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.store = self.tmp / "store"
        self.store.mkdir()
        self.arch = self.tmp / "archive"
        self.arch.mkdir(mode=0o700)
        self.cfg = self.tmp / "backup.json"
        self.cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:enc"}))
        self.fake_ont = self.tmp / "fake-ont"
        self.fake_ont.write_text(
            "#!/usr/bin/env python3\n"
            "import json\n"
            "print(json.dumps({'status':'ok','result':{'domains':[]}}))\n"
        )
        os.chmod(self.fake_ont, 0o755)

    def _run(self, extra=()):
        return subprocess.run(
            [
                sys.executable, "-I", "-B", str(CHECK),
                "--store-dir", str(self.store),
                "--corpus-releases-dir", str(self.tmp / "no-corpus"),
                "--ont", str(self.fake_ont),
                "--archive-state", str(self.arch),
                "--backup-config", str(self.cfg),
                "--fail-on-measurement-failure",
                *extra,
            ],
            capture_output=True, text=True, timeout=30,
        )

    def _write_hook(self, age_hours=1.0, status="ok", remote_ok=True, consec=0):
        obs = (dt.datetime.now(dt.timezone.utc) - dt.timedelta(hours=age_hours)).strftime("%Y-%m-%dT%H:%M:%SZ")
        (self.arch / "hook-last.json").write_text(json.dumps({
            "schema_version": 1,
            "cycle_id": "hk-1234",
            "observed_at": obs,
            "status": status,
            "remote_ok": remote_ok,
            "consecutive_degraded_cycles": consec,
            "skip_reason": None,
        }))

    def test_healthy_hook_and_root_exits_0(self):
        self._write_hook()
        cp = self._run(["--root-free-bytes", str(40 * (1 << 30))])
        self.assertEqual(cp.returncode, 0, cp.stderr)
        d = json.loads(cp.stdout)
        self.assertEqual(d["status"], "ok")
        self.assertEqual(d["measurement_failed"], [])
        self.assertEqual(d["stage3_triggers"], [])
        self.assertEqual(d["archive_hook"]["status"], "ok")

    def test_missing_hook_and_independent_root_critical_trigger(self):
        cp = self._run(["--root-free-bytes", str(10 * (1 << 30))])
        self.assertEqual(cp.returncode, 1)  # measurement_failed -> ap-watch services detector
        d = json.loads(cp.stdout)
        self.assertTrue(any(m["metric"] == "archive_hook_status" for m in d["measurement_failed"]))
        self.assertTrue(any(t["metric"] == "root_free_gib_critical" for t in d["stage3_triggers"]))

    def test_degraded_hook_emits_stage3_trigger_exit_0(self):
        self._write_hook(status="degraded", consec=2)
        cp = self._run(["--root-free-bytes", str(40 * (1 << 30))])
        self.assertEqual(cp.returncode, 0)  # stage3_triggers only -> ap-watch storage detector
        d = json.loads(cp.stdout)
        self.assertEqual(d["status"], "warn")
        self.assertEqual(d["measurement_failed"], [])
        tr = [t for t in d["stage3_triggers"] if t["metric"] == "archive_hook_degraded"]
        self.assertEqual(len(tr), 1)
        # Contract check matching crates/ap/src/watch/storage.rs
        self.assertIn("at", d)
        self.assertIsInstance(d["stage3_triggers"], list)
        self.assertTrue(tr[0]["metric"])

    def test_invalid_or_changed_backup_config_fails_closed(self):
        self._write_hook()
        self.cfg.write_text(json.dumps({"remote": "other:enc"}))
        cp = self._run(["--root-free-bytes", str(40 * (1 << 30))])
        self.assertEqual(cp.returncode, 1)
        d = json.loads(cp.stdout)
        self.assertTrue(any(m["metric"] == "archive_hook_config" for m in d["measurement_failed"]))


if __name__ == "__main__":
    unittest.main()
