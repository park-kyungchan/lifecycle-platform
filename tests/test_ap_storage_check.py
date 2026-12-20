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

    def _run(self, extra=(), env_overrides=None, strip_invocation_id=True):
        env = dict(os.environ)
        if strip_invocation_id:
            env.pop("INVOCATION_ID", None)
        if env_overrides:
            env.update(env_overrides)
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
            capture_output=True, text=True, timeout=30, env=env,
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

    def test_fake_disk_json_honored_without_invocation_id_and_refused_with_systemd(self):
        self._write_hook()
        gib = 1 << 30
        low_json = json.dumps({"total": 100 * gib, "used": 90 * gib, "free": 10 * gib})
        # Without INVOCATION_ID: honored and triggers root_free_gib_critical.
        cp = self._run(env_overrides={"AP_STORAGE_FAKE_DISK_JSON": low_json}, strip_invocation_id=True)
        self.assertEqual(cp.returncode, 0, cp.stderr)
        d = json.loads(cp.stdout)
        self.assertEqual(d["root_free_gib"], 10.0)
        self.assertTrue(any(t["metric"] == "root_free_gib_critical" for t in d["stage3_triggers"]))

        # Invalid bounds: recorded in measurement_failed.
        bad_json = json.dumps({"total": 100 * gib, "used": 90 * gib, "free": 20 * gib})
        cp_bad = self._run(env_overrides={"AP_STORAGE_FAKE_DISK_JSON": bad_json}, strip_invocation_id=True)
        self.assertEqual(cp_bad.returncode, 1)
        d_bad = json.loads(cp_bad.stdout)
        self.assertTrue(any(m["metric"] == "root_free_gib" for m in d_bad["measurement_failed"]))

        # With INVOCATION_ID (systemd production guard): refused and warns on stderr.
        live_gib = round(shutil.disk_usage("/").free / gib, 2)
        distinct_gib = 1 if live_gib != 1.0 else 2
        distinct_json = json.dumps({"total": 100 * gib, "used": (100 - distinct_gib) * gib, "free": distinct_gib * gib})
        cp_sysd = self._run(
            env_overrides={"AP_STORAGE_FAKE_DISK_JSON": distinct_json, "INVOCATION_ID": "test-systemd-invocation"},
            strip_invocation_id=False,
        )
        self.assertEqual(cp_sysd.returncode, 0, cp_sysd.stderr)
        self.assertIn("ignoring AP_STORAGE_FAKE_DISK_JSON because INVOCATION_ID is set", cp_sysd.stderr)
        d_sysd = json.loads(cp_sysd.stdout)
        # Must NOT have used the fake distinct_gib value.
        self.assertNotEqual(d_sysd["root_free_gib"], float(distinct_gib))


if __name__ == "__main__":
    unittest.main()
