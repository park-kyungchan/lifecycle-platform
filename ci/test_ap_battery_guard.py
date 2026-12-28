"""Unit tests for scripts/ap-battery-guard and deploy/ap-battery-guard.service.

Run: python3 -I -B -m unittest discover -s ci -p test_ap_battery_guard.py
"""
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-battery-guard"
UNIT = REPO / "deploy" / "ap-battery-guard.service"
README = REPO / "deploy" / "README.md"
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
        self.state_dir = self.tmp / "state"
        self.log_file = self.state_dir / "battery.log"
        self.lock_file = self.state_dir / "guard.lock"
        self._env_patch = mock.patch.dict(
            os.environ,
            {
                "AP_BATTERY_STATE_DIR": str(self.state_dir),
                "AP_BATTERY_LOG": str(self.log_file),
                "AP_BATTERY_LOCK": str(self.lock_file),
            },
            clear=False,
        )
        self._env_patch.start()
        self.addCleanup(self._env_patch.stop)

    def _write_policy_and_target(self, target_content, target_mode=0o600, symlink=False):
        target = self.tmp / "win-target.json"
        if target.is_symlink() or target.exists():
            target.unlink()
        if symlink:
            real = self.tmp / "win-target-real.json"
            if real.is_symlink() or real.exists():
                real.unlink()
            real.write_bytes(target_content if isinstance(target_content, bytes) else target_content.encode("utf-8"))
            os.chmod(real, target_mode)
            os.symlink(real, target)
        else:
            target.write_bytes(target_content if isinstance(target_content, bytes) else target_content.encode("utf-8"))
            os.chmod(target, target_mode)
        policy = self.tmp / "policy.json"
        policy.write_text(json.dumps({"hosts": {"pc": {"windows": {"target": str(target)}}}}), encoding="utf-8")
        return policy, target

    def test_two_reading_limit_logic(self):
        low, trig = self.mod.update_low_streak((0, 10, 1, 10, 1), 0, 10)
        self.assertEqual((low, trig), (1, False))
        low, trig = self.mod.update_low_streak((0, 9, 1, 10, 1), low, 10)
        self.assertEqual((low, trig), (2, True))
        # Mains returning or capacity above limit resets the streak.
        self.assertEqual(self.mod.update_low_streak((1, 5, 1, 10, 0), 1, 10), (0, False))
        self.assertEqual(self.mod.update_low_streak((0, 11, 2, 10, 1), 1, 10), (0, False))
        self.assertEqual(self.mod.update_low_streak(None, 1, 10), (0, False))
        self.assertEqual(self.mod.update_low_streak((2, 5, 1, 10, 1), 1, 10), (0, False))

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
        explicit = self.mod.build_hold_body("apply", request_id="pc-battery-hold-fixed")
        self.assertEqual(explicit["request_id"], "pc-battery-hold-fixed")

    # FAULT 3: fail-closed pane exclusion
    def test_pane_exclusion_filter_is_fail_closed_and_skips_excluded_and_non_agy(self):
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
                    {"pane_id": "p7", "agent": "agy"},
                    {"pane_id": "p8", "agent": "agy", "cwd": None, "foreground_cwd": ""},
                    {"pane_id": "p9", "agent": "agy", "cwd": 123, "foreground_cwd": "   "},
                    {"pane_id": "p10", "agent": "agy", "cwd": "/root/workspace/work/ws-agy-lead", "foreground_cwd": None},
                ]
            },
        }
        self.assertEqual(self.mod.parse_herdr_panes(json.dumps(payload)), ["p6", "p10"])
        self.assertTrue(self.mod.is_excluded_pane({}))
        self.assertTrue(self.mod.is_excluded_pane({"cwd": None, "foreground_cwd": ""}))
        self.assertFalse(self.mod.is_excluded_pane({"cwd": "/tmp/safe"}))

    # FAULT 6: strict pane_id validation
    def test_pane_id_validation_rejects_option_like_whitespace_and_control_chars(self):
        good = ["p1", "tab:0.1", "pane_2-a", "A9.b:c"]
        bad = ["", "-f", "--help", "p1 ", " p1", "p1\n", "p1\r", "p1 p2", "p1\x00", "p1/foo", "-"]
        for pid in good:
            self.assertTrue(self.mod.pane_id_ok(pid), f"expected valid: {pid!r}")
        for pid in bad:
            self.assertFalse(self.mod.pane_id_ok(pid), f"expected invalid: {pid!r}")

        payload = {
            "panes": [
                {"pane_id": "-p", "agent": "agy", "cwd": "/tmp/safe"},
                {"pane_id": "p 1", "agent": "agy", "cwd": "/tmp/safe"},
                {"pane_id": "p2\n", "agent": "agy", "cwd": "/tmp/safe"},
                {"pane_id": "ok:1.2", "agent": "agy", "cwd": "/tmp/safe"},
            ]
        }
        self.assertEqual(self.mod.parse_herdr_panes(json.dumps(payload)), ["ok:1.2"])

        buf = io.StringIO()
        with mock.patch.object(self.mod.subprocess, "run") as run_mock, redirect_stdout(buf):
            run_mock.return_value = subprocess.CompletedProcess([], 0, "", "")
            self.mod.notify_panes(["--bad", "bad id", "good:1"], "msg")
        run_mock.assert_called_once_with(
            ["herdr", "agent", "prompt", "good:1", "msg"],
            capture_output=True,
            text=True,
            timeout=20,
        )

    # FAULT 1: never shut down on None; keep polling in cancel loop on transient None
    def test_never_shuts_down_when_battery_unreadable_after_notify(self):
        readings = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
        ] + [None] * self.mod.CONFIRM_POLLS
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=[]), \
                mock.patch.object(self.mod, "windows") as win_mock, \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            rc = self.mod.main([])
        self.assertEqual(rc, 0)
        win_mock.assert_not_called()
        self.assertFalse((self.state_dir / "state.json").exists())

    def test_cancel_loop_tolerates_transient_none_and_cancels_on_mains_return(self):
        readings = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
            (0, 9, 1, 10, 1),  # confirmed mains off before /s
            None,
            None,
            (1, 9, 1, 10, 0),  # mains returns after transient None
        ]
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=[]), \
                mock.patch.object(self.mod, "windows", return_value=0) as win_mock, \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            rc = self.mod.main([])
        self.assertEqual(rc, 0)
        self.assertEqual(len(win_mock.call_args_list), 2)
        self.assertTrue(win_mock.call_args_list[0][0][0].startswith("/s /t 120"))
        self.assertEqual(win_mock.call_args_list[1][0][0], "/a")
        self.assertFalse((self.state_dir / "state.json").exists())

    # FAULT 2: flock prevents double run and exits cleanly
    def test_flock_exits_zero_when_already_locked(self):
        fd = self.mod.acquire_lock()
        self.assertIsNotNone(fd)
        try:
            buf = io.StringIO()
            with mock.patch.object(self.mod, "read_battery") as rb_mock, redirect_stdout(buf):
                rc = self.mod.main([])
            self.assertEqual(rc, 0)
            rb_mock.assert_not_called()
            self.assertIn("another instance holds the lock", buf.getvalue())
        finally:
            os.close(fd)

    # FAULT 4: persisted state.json resumes cancel loop without re-firing actions
    def test_restart_resumes_cancel_loop_without_refiring_actions(self):
        active_state = {
            "request_id": "pc-battery-hold-99999",
            "started_at": 99999,
            "limit": 10,
            "capacity": 8,
            "hold_done": True,
            "hold_rc": 0,
            "killed": True,
            "notified": True,
            "shutdown_asked": True,
            "shutdown_rc": 0,
        }
        self.mod.save_state(active_state)
        self.assertEqual(self.mod.load_state(), active_state)

        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=[None, (1, 10, 1, 10, 0)]), \
                mock.patch.object(self.mod, "hold") as hold_mock, \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod, "windows", return_value=0) as win_mock, \
                mock.patch.object(self.mod.subprocess, "run") as run_mock, \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            rc = self.mod.main([])
        self.assertEqual(rc, 0)
        hold_mock.assert_not_called()
        notify_mock.assert_not_called()
        run_mock.assert_not_called()
        win_mock.assert_called_once_with("/a")
        self.assertFalse((self.state_dir / "state.json").exists())

    def test_state_persists_deterministic_request_id_on_mid_incident_crash(self):
        readings = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
        ]
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")) as hold_mock, \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=["p1"]), \
                mock.patch.object(self.mod, "notify_panes", side_effect=RuntimeError("boom")), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(RuntimeError):
                self.mod.main([])
        saved = self.mod.load_state()
        self.assertIsNotNone(saved)
        self.assertTrue(saved["hold_done"])
        self.assertTrue(saved["killed"])
        self.assertFalse(saved["notified"])
        self.assertEqual(hold_mock.call_args.kwargs["request_id"], saved["request_id"])

    # FAULT 5: strict target validation matching scripts/ap-pc-memory
    def test_windows_target_validation_rejects_unsafe_files_and_hosts(self):
        secret_host = "secretuser@secret-host.example"
        secret_key = "/root/.ssh/secret_key_name"

        # Symlink target rejected
        policy, _ = self._write_policy_and_target(json.dumps({"ssh": secret_host, "identity": secret_key}), symlink=True)
        buf = io.StringIO()
        with mock.patch.object(self.mod.subprocess, "run") as run_mock, redirect_stdout(buf):
            rc = self.mod.windows("/a", policy_path=str(policy))
        self.assertEqual(rc, 1)
        run_mock.assert_not_called()
        self.assertIn("target_unsafe", buf.getvalue())
        self.assertNotIn(secret_host, buf.getvalue())
        self.assertNotIn(secret_key, buf.getvalue())

        # Group/world permission bits rejected
        policy, _ = self._write_policy_and_target(json.dumps({"ssh": secret_host, "identity": secret_key}), target_mode=0o644)
        buf = io.StringIO()
        with mock.patch.object(self.mod.subprocess, "run") as run_mock, redirect_stdout(buf):
            rc = self.mod.windows("/a", policy_path=str(policy))
        self.assertEqual(rc, 1)
        run_mock.assert_not_called()
        self.assertIn("target_unsafe", buf.getvalue())

        # Oversized target rejected
        policy, _ = self._write_policy_and_target(" " * (self.mod.MAX_TARGET_BYTES + 1))
        buf = io.StringIO()
        with mock.patch.object(self.mod.subprocess, "run") as run_mock, redirect_stdout(buf):
            rc = self.mod.windows("/a", policy_path=str(policy))
        self.assertEqual(rc, 1)
        run_mock.assert_not_called()
        self.assertIn("target_invalid", buf.getvalue())

        # Leading-dash ssh user rejected
        bad_ssh = "-oProxyCommand=id@host"
        policy, _ = self._write_policy_and_target(json.dumps({"ssh": bad_ssh, "identity": secret_key}))
        buf = io.StringIO()
        with mock.patch.object(self.mod.subprocess, "run") as run_mock, redirect_stdout(buf):
            rc = self.mod.windows("/a", policy_path=str(policy))
        self.assertEqual(rc, 1)
        run_mock.assert_not_called()
        self.assertIn("target_invalid", buf.getvalue())
        self.assertNotIn(bad_ssh, buf.getvalue())

        # Relative or control-char identity rejected
        for bad_id in ("relative/key", "/root/\x07key"):
            policy, _ = self._write_policy_and_target(json.dumps({"ssh": secret_host, "identity": bad_id}))
            buf = io.StringIO()
            with mock.patch.object(self.mod.subprocess, "run") as run_mock, redirect_stdout(buf):
                rc = self.mod.windows("/a", policy_path=str(policy))
            self.assertEqual(rc, 1)
            run_mock.assert_not_called()
            self.assertIn("target_invalid", buf.getvalue())

        # Wrong owner rejected
        policy, _ = self._write_policy_and_target(json.dumps({"ssh": secret_host, "identity": secret_key}))
        buf = io.StringIO()
        with mock.patch.object(self.mod.os, "geteuid", return_value=os.geteuid() + 1), \
                mock.patch.object(self.mod.subprocess, "run") as run_mock, \
                redirect_stdout(buf):
            rc = self.mod.windows("/a", policy_path=str(policy))
        self.assertEqual(rc, 1)
        run_mock.assert_not_called()
        self.assertIn("target_unsafe", buf.getvalue())

        # Valid target passes `--` before ssh target
        policy, _ = self._write_policy_and_target(json.dumps({"ssh": "winuser@winhost.local", "identity": "/root/.ssh/id_win"}))
        buf = io.StringIO()
        with mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, b"", b"")) as run_mock, \
                redirect_stdout(buf):
            rc = self.mod.windows("/a", policy_path=str(policy))
        self.assertEqual(rc, 0)
        cmd = run_mock.call_args[0][0]
        sep_idx = cmd.index("--")
        self.assertEqual(cmd[sep_idx + 1], "winuser@winhost.local")

        # Subprocess error logs only short error kind, never host/identity/stderr
        buf = io.StringIO()
        with mock.patch.object(self.mod.subprocess, "run", side_effect=OSError("secret details")), \
                redirect_stdout(buf):
            rc = self.mod.windows("/a", policy_path=str(policy))
        self.assertEqual(rc, 1)
        self.assertIn("OSError", buf.getvalue())
        self.assertNotIn("secret details", buf.getvalue())
        self.assertNotIn("winuser@winhost.local", buf.getvalue())

    # FAULT 7: notify_panes message reflects hold("apply") rc
    def test_notify_message_reflects_hold_failure(self):
        ok_msg = self.mod.build_notify_message(0)
        self.assertIn("the PC is held", ok_msg)
        fail_msg = self.mod.build_notify_message(2)
        self.assertNotIn("the PC is held and", fail_msg)
        self.assertIn("failed or was refused (rc=2)", fail_msg)

        readings = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
            (1, 10, 1, 10, 0),
        ]
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(2, "refused")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=["p1"]), \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            rc = self.mod.main([])
        self.assertEqual(rc, 0)
        sent_msg = notify_mock.call_args[0][1]
        self.assertIn("failed or was refused (rc=2)", sent_msg)
        self.assertIn("Do not assume the PC is held", sent_msg)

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
        self.assertIn("ConditionPathExists=!/run/systemd/transient/lead-battery-guard.service", lines)
        self.assertIn("StateDirectory=agent-platform/battery-guard", lines)
        self.assertIn("ReadWritePaths=/var/lib/agent-platform/battery-guard", lines)
        self.assertIn("Restart=on-failure", lines)
        self.assertIn("RestartSec=30", lines)
        self.assertIn('Environment="HOME=/root"', lines)
        self.assertIn("Environment=ONT_ROLE=lead", lines)
        self.assertIn(
            "ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-battery-guard",
            lines,
        )
        readme = README.read_text(encoding="utf-8")
        self.assertIn("systemctl stop lead-battery-guard.service && systemctl start ap-battery-guard.service", readme)


if __name__ == "__main__":
    unittest.main()
