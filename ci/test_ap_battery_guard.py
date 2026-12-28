"""Unit tests for scripts/ap-battery-guard and deploy/ap-battery-guard.service.

Run: python3 -I -B -m unittest discover -s ci -p test_ap_battery_guard.py
"""
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-battery-guard"
UNIT = REPO / "deploy" / "ap-battery-guard.service"
R52_LINES = (
    "NoNewPrivileges=yes",
    "ProtectKernelModules=yes",
    "ProtectKernelLogs=yes",
    "ProtectKernelTunables=yes",
    "ProtectControlGroups=yes",
    "ProtectHostname=yes",
    "LockPersonality=yes",
    "RestrictRealtime=yes",
    "RestrictSUIDSGID=yes",
    "SystemCallArchitectures=native",
    "ProtectSystem=full",
)


def load_module():
    loader = importlib.machinery.SourceFileLoader("ap_battery_guard", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class BatteryGuardTests(unittest.TestCase):
    def setUp(self):
        self.mod = load_module()
        self.tmp = Path(tempfile.mkdtemp(prefix="battery-guard-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_two_reading_limit_logic(self):
        low, trig = self.mod.update_low_streak((0, 10, 1, 10, 1), 0, 10)
        self.assertEqual((low, trig), (1, False))
        low, trig = self.mod.update_low_streak((0, 9, 1, 10, 1), low, 10)
        self.assertEqual((low, trig), (2, True))
        # Mains returning or capacity above limit resets the streak.
        self.assertEqual(self.mod.update_low_streak((1, 5, 1, 10, 0), 1, 10), (0, False))
        self.assertEqual(self.mod.update_low_streak((0, 11, 2, 10, 1), 1, 10), (0, False))
        self.assertEqual(self.mod.update_low_streak(None, 1, 10), (0, False))

    def test_battery_limit_env_override_and_validation(self):
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("AP_BATTERY_LIMIT", None)
            self.assertEqual(self.mod.battery_limit(), 10)
        with mock.patch.dict(os.environ, {"AP_BATTERY_LIMIT": "15"}):
            self.assertEqual(self.mod.battery_limit(), 15)
        for bad in ("0", "101", "abc"):
            with mock.patch.dict(os.environ, {"AP_BATTERY_LIMIT": bad}):
                with self.assertRaises(ValueError):
                    self.mod.battery_limit()

    def test_hold_body_uses_ap_battery_guard_actor(self):
        body = self.mod.build_hold_body("validate")
        self.assertEqual(body["agent"], "ap-battery-guard")
        self.assertEqual(body["session"], "ap-battery-guard")
        self.assertEqual(body["role"], "lead")
        self.assertNotIn("request_id", body)
        applied = self.mod.build_hold_body("apply", now=123456)
        self.assertEqual(applied["request_id"], "pc-battery-hold-123456")

    def test_pane_exclusion_filter_skips_excluded_and_non_agy(self):
        payload = {
            "id": "cli:pane:list",
            "result": {
                "panes": [
                    {"pane_id": "p1", "agent": "agy", "cwd": "/root/workspace/work/edu-example", "foreground_cwd": "/tmp"},
                    {"pane_id": "p2", "agent": "agy", "cwd": "/tmp", "foreground_cwd": "/root/workspace/work/academy-example"},
                    {"pane_id": "p3", "agent": "agy", "cwd": "/root/workspace/work/studio-example", "foreground_cwd": "/tmp"},
                    {"pane_id": "p4", "agent": "agy", "cwd": "/root/workspace/work/phone-example", "foreground_cwd": "/tmp"},
                    {"pane_id": "p5", "agent": "claude", "cwd": "/root/workspace/work/ws-agy-lead", "foreground_cwd": "/root/workspace/work/ws-agy-lead"},
                    {"pane_id": "p6", "agent": "agy", "cwd": "/root/workspace/work/ws-agy-lead", "foreground_cwd": "/root/workspace/work/ws-agy-lead"},
                ]
            },
        }
        self.assertEqual(self.mod.parse_herdr_panes(json.dumps(payload)), ["p6"])

    def test_say_creates_parent_directory(self):
        target = self.tmp / "nested" / "dir" / "battery.log"
        buf = io.StringIO()
        with mock.patch.dict(os.environ, {"AP_BATTERY_LOG": str(target)}), redirect_stdout(buf):
            self.mod.say("hello")
        self.assertTrue(target.is_file())
        self.assertIn("hello", target.read_text(encoding="utf-8"))

    def test_check_mode_reads_and_validates_without_apply(self):
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", return_value=(1, 80, 40, 50, 0)), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")) as hold_mock, \
                redirect_stdout(buf):
            rc = self.mod.main(["check"])
        self.assertEqual(rc, 0)
        hold_mock.assert_called_once_with("validate")
        self.assertIn("(1, 80, 40, 50, 0)", buf.getvalue())

    def test_systemd_unit_has_all_r52_lines_and_required_directives(self):
        text = UNIT.read_text(encoding="utf-8")
        lines = [line.strip() for line in text.splitlines() if line.strip() and not line.strip().startswith("#")]
        for req in R52_LINES:
            self.assertEqual(lines.count(req), 1, f"missing or duplicated R52 line: {req}")
        self.assertIn("Restart=on-failure", lines)
        self.assertIn("RestartSec=30", lines)
        self.assertIn('Environment="HOME=/root"', lines)
        self.assertIn("Environment=ONT_ROLE=lead", lines)
        self.assertIn(
            "ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-battery-guard",
            lines,
        )


if __name__ == "__main__":
    unittest.main()
