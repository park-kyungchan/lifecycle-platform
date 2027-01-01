"""Unit tests for scripts/ap-battery-guard and deploy/ap-battery-guard.service.

Run: python3 -I -B -m unittest discover -s ci -p test_ap_battery_guard.py
"""
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import shutil
import stat
import subprocess
import tempfile
import time
import types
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


class _ReturnedToMonitor(Exception):
    pass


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

    # FAULT 1: never shut down on None; return to normal monitoring if still unreadable after confirm
    def test_never_shuts_down_when_battery_unreadable_after_notify(self):
        class _ReturnedToMonitor(Exception):
            pass

        readings = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
        ] + [None] * self.mod.CONFIRM_POLLS + [_ReturnedToMonitor()]
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows") as win_mock, \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        win_mock.assert_not_called()
        self.assertFalse((self.state_dir / "state.json").exists())
        self.assertIn("returning to normal monitoring", buf.getvalue())

    def test_cancel_loop_tolerates_transient_none_and_cancels_on_mains_return(self):
        readings = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
            (0, 9, 1, 10, 1),  # confirmed mains off before /s
            None,
            None,
            (1, 9, 1, 10, 0),  # mains returns after transient None
            _ReturnedToMonitor(),
        ]
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows", return_value=0) as win_mock, \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(len(win_mock.call_args_list), 2)
        self.assertTrue(win_mock.call_args_list[0][0][0].startswith("/s /t 120"))
        self.assertEqual(win_mock.call_args_list[1][0][0], "/a")
        self.assertFalse((self.state_dir / "state.json").exists())
        self.assertIn("returning to normal monitoring", buf.getvalue())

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
            "started_at": int(time.time()),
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
        with mock.patch.object(self.mod, "read_battery", side_effect=[None, (1, 10, 1, 10, 0), _ReturnedToMonitor()]), \
                mock.patch.object(self.mod, "hold") as hold_mock, \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod, "windows", return_value=0) as win_mock, \
                mock.patch.object(self.mod.subprocess, "run") as run_mock, \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        hold_mock.assert_not_called()
        notify_mock.assert_not_called()
        run_mock.assert_not_called()
        win_mock.assert_called_once_with("/a")
        self.assertFalse((self.state_dir / "state.json").exists())
        self.assertIn("returning to normal monitoring", buf.getvalue())

    def test_state_persists_deterministic_request_id_on_mid_incident_crash(self):
        readings = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
        ]
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")) as hold_mock, \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=(["p1"], True)), \
                mock.patch.object(self.mod, "notify_panes", side_effect=RuntimeError("boom")), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "0\n", "")), \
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
            _ReturnedToMonitor(),
        ]
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(2, "refused")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=(["p1"], True)), \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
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
        self.assertIn("Environment=ONT_ROLE=watch", lines)
        self.assertIn(
            "Environment=PATH=/root/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            lines,
        )
        self.assertIn(
            "ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-battery-guard",
            lines,
        )
        readme = README.read_text(encoding="utf-8")
        self.assertIn("systemctl stop lead-battery-guard.service && systemctl start ap-battery-guard.service", readme)

    # Wave 3 FAULT 1: pre-exec target errors vs post-exec SSH ambiguity
    def test_windows_timeout_and_exit_255_enter_cancel_loop(self):
        policy, _ = self._write_policy_and_target(
            json.dumps({"ssh": "winuser@winhost.local", "identity": "/root/.ssh/id_win"})
        )
        # Direct check: TimeoutExpired returns -1
        buf = io.StringIO()
        with mock.patch.object(
            self.mod.subprocess, "run", side_effect=subprocess.TimeoutExpired(["ssh"], 40)
        ), redirect_stdout(buf):
            rc = self.mod.windows("/s /t 120", policy_path=str(policy))
        self.assertEqual(rc, -1)
        self.assertIn("TimeoutExpired", buf.getvalue())

        for mode in ("timeout", "exit255"):
            with self.subTest(mode=mode):
                if (self.state_dir / "state.json").exists():
                    (self.state_dir / "state.json").unlink()
                readings = [
                    (0, 10, 1, 10, 1),
                    (0, 9, 1, 10, 1),
                    (0, 9, 1, 10, 1),  # confirmed mains off before /s
                    (1, 9, 1, 10, 0),  # mains returns during cancel loop
                    _ReturnedToMonitor(),
                ]
                win_cmds = []
                saved_snapshots = []
                real_save = self.mod.save_state

                def capture_save(st, path=None):
                    saved_snapshots.append(dict(st))
                    real_save(st, path=path)

                def fake_run(cmd, **kwargs):
                    if cmd and cmd[0] == "ssh" and "--" in cmd:
                        win_cmds.append(cmd[-1])
                        if "/s " in cmd[-1]:
                            if mode == "timeout":
                                raise subprocess.TimeoutExpired(cmd, 40)
                            return subprocess.CompletedProcess(cmd, 255, b"", b"lost")
                        return subprocess.CompletedProcess(cmd, 0, b"", b"")
                    return subprocess.CompletedProcess(cmd, 0, "0\n", "")

                buf = io.StringIO()
                with mock.patch.dict(os.environ, {"AP_POLICY_FILE": str(policy)}), \
                        mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                        mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                        mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                        mock.patch.object(self.mod, "save_state", side_effect=capture_save), \
                        mock.patch.object(self.mod.subprocess, "run", side_effect=fake_run), \
                        mock.patch.object(self.mod.time, "sleep"), \
                        redirect_stdout(buf):
                    with self.assertRaises(_ReturnedToMonitor):
                        self.mod.main([])
                self.assertEqual(len(win_cmds), 2)
                self.assertIn("/s /t 120", win_cmds[0])
                self.assertTrue(win_cmds[1].endswith("/a"))
                expected_rc = -1 if mode == "timeout" else 255
                self.assertTrue(
                    any(s.get("shutdown_asked") is True and s.get("shutdown_rc") == expected_rc for s in saved_snapshots)
                )
                self.assertIn("entering cancel loop", buf.getvalue())
                self.assertFalse((self.state_dir / "state.json").exists())

    def test_windows_pre_exec_target_error_clears_state_without_cancel_loop(self):
        missing_target = self.tmp / "does-not-exist.json"
        policy = self.tmp / "policy-missing.json"
        policy.write_text(json.dumps({"hosts": {"pc": {"windows": {"target": str(missing_target)}}}}), encoding="utf-8")
        readings = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
            (0, 9, 1, 10, 1),
            _ReturnedToMonitor(),
        ]
        win_cmds = []

        def fake_run(cmd, **kwargs):
            if cmd and cmd[0] == "ssh" and "--" in cmd:
                win_cmds.append(cmd[-1])
            return subprocess.CompletedProcess(cmd, 0, "0\n", "")

        buf = io.StringIO()
        with mock.patch.dict(os.environ, {"AP_POLICY_FILE": str(policy)}), \
                mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod.subprocess, "run", side_effect=fake_run), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(win_cmds, [])
        self.assertIn("target_missing", buf.getvalue())
        self.assertIn("not entering cancel loop", buf.getvalue())
        self.assertIn("returning to normal monitoring", buf.getvalue())
        self.assertFalse((self.state_dir / "state.json").exists())

    # Wave 3 FAULT 2: fail-closed load_state()
    def test_load_state_fails_closed_except_file_not_found(self):
        self.state_dir.mkdir(parents=True, exist_ok=True)
        st_file = self.state_dir / "state.json"

        # Absent -> None
        self.assertIsNone(self.mod.load_state())

        # Symlink (valid target) -> raises ValueError
        real = self.tmp / "real-state.json"
        real.write_text(json.dumps({"request_id": "pc-battery-hold-1"}), encoding="utf-8")
        os.symlink(real, st_file)
        buf = io.StringIO()
        with redirect_stdout(buf):
            with self.assertRaises(ValueError):
                self.mod.load_state()
        st_file.unlink()

        # Dangling symlink -> raises ValueError
        os.symlink(self.tmp / "nope.json", st_file)
        with redirect_stdout(io.StringIO()):
            with self.assertRaises(ValueError):
                self.mod.load_state()
        st_file.unlink()

        # Non-regular (directory) -> raises ValueError
        st_file.mkdir()
        with redirect_stdout(io.StringIO()):
            with self.assertRaises(ValueError):
                self.mod.load_state()
        st_file.rmdir()

        bad_payloads = [
            b" " * (self.mod.MAX_STATE_BYTES + 1),
            b"\xff\xfe",
            b"{invalid json",
            b"[]",
            b'{"request_id": "   "}',
            b"{}",
        ]
        for payload in bad_payloads:
            with self.subTest(payload=payload[:32]):
                st_file.write_bytes(payload)
                with redirect_stdout(io.StringIO()):
                    with self.assertRaises(ValueError):
                        self.mod.load_state()

        # Unreadable (EACCES) -> raises ValueError
        st_file.write_text(json.dumps({"request_id": "pc-battery-hold-1"}), encoding="utf-8")
        with mock.patch.object(self.mod.os, "open", side_effect=PermissionError("denied")), \
                redirect_stdout(io.StringIO()):
            with self.assertRaises(ValueError):
                self.mod.load_state()

        # main() exits non-zero on corrupt state without starting a duplicate incident
        st_file.write_text("{corrupt", encoding="utf-8")
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery") as rb_mock, \
                mock.patch.object(self.mod, "hold") as hold_mock, \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod, "windows") as win_mock, \
                redirect_stdout(buf):
            rc = self.mod.main([])
        self.assertEqual(rc, 1)
        rb_mock.assert_not_called()
        hold_mock.assert_not_called()
        notify_mock.assert_not_called()
        win_mock.assert_not_called()
        self.assertTrue(st_file.exists())

    # Wave 3 FAULT 3: read_battery() bounds capacity to 0..100
    def test_read_battery_bounds_capacity_to_0_100(self):
        with mock.patch.object(
            self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0 0 0 1000 0\n", "")
        ):
            self.assertEqual(self.mod.read_battery(), (0, 0, 0, 1000, 0))
        with mock.patch.object(
            self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "1 100 1000 1000 0\n", "")
        ):
            self.assertEqual(self.mod.read_battery(), (1, 100, 1000, 1000, 0))
        for bad_out in (
            "0 -1 0 1000 0\n",
            "0 101 0 1000 0\n",
            "0 -50 0 1000 0\n",
            "0 250 0 1000 0\n",
            "2 50 500 1000 0\n",
        ):
            with self.subTest(stdout=bad_out.strip()):
                with mock.patch.object(
                    self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, bad_out, "")
                ):
                    self.assertIsNone(self.mod.read_battery())

    # Wave 3 FAULT 4: is_excluded_pane() fails closed on non-str, non-None cwd/foreground_cwd
    def test_is_excluded_pane_fails_closed_on_malformed_cwd_fields(self):
        malformed_panes = [
            {"cwd": "/root/workspace/work/ws-lead", "foreground_cwd": 123},
            {"cwd": "/root/workspace/work/ws-lead", "foreground_cwd": ["edu-example"]},
            {"cwd": 123, "foreground_cwd": "/root/workspace/work/ws-lead"},
            {"cwd": True, "foreground_cwd": "/root/workspace/work/ws-lead"},
            {"cwd": "/root/workspace/work/ws-lead", "foreground_cwd": {}},
        ]
        for pane in malformed_panes:
            with self.subTest(pane=pane):
                self.assertTrue(self.mod.is_excluded_pane(pane))
        self.assertFalse(self.mod.is_excluded_pane({"cwd": "/root/workspace/work/ws-lead", "foreground_cwd": None}))
        self.assertFalse(self.mod.is_excluded_pane({"cwd": "/root/workspace/work/ws-lead", "foreground_cwd": "   "}))
        payload = {
            "panes": [
                {"pane_id": "p1", "agent": "agy", "cwd": "/root/workspace/work/ws-lead", "foreground_cwd": 123},
                {"pane_id": "p2", "agent": "agy", "cwd": "/root/workspace/work/ws-lead", "foreground_cwd": None},
            ]
        }
        self.assertEqual(self.mod.parse_herdr_panes(json.dumps(payload)), ["p2"])

    # Wave 3 FAULT 5: hold_done=True only when hold("apply") returns rc == 0
    def test_hold_failure_keeps_hold_done_false_and_retries_same_request_id(self):
        for label, first_hold in (
            ("exception", subprocess.TimeoutExpired(["ont"], 60)),
            ("nonzero", (2, "refused")),
        ):
            with self.subTest(case=label):
                st_file = self.state_dir / "state.json"
                if st_file.exists():
                    st_file.unlink()
                readings = [(0, 10, 1, 10, 1), (0, 9, 1, 10, 1)]
                with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                        mock.patch.object(self.mod, "hold", side_effect=[first_hold]), \
                        mock.patch.object(self.mod, "discover_agy_panes", return_value=(["p1"], True)), \
                        mock.patch.object(self.mod, "notify_panes", side_effect=RuntimeError("crash")), \
                        mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                        mock.patch.object(self.mod.time, "sleep"), \
                        redirect_stdout(io.StringIO()):
                    with self.assertRaises(RuntimeError):
                        self.mod.main([])

                saved = self.mod.load_state()
                self.assertIsNotNone(saved)
                self.assertFalse(saved["hold_done"])
                self.assertEqual(saved["hold_rc"], -1 if label == "exception" else 2)
                req_id = saved["request_id"]

                # Restart retries hold("apply") with the exact same request_id
                saved_snapshots = []
                real_save = self.mod.save_state

                def capture_save(st, path=None):
                    saved_snapshots.append(dict(st))
                    real_save(st, path=path)

                with mock.patch.object(self.mod, "read_battery", side_effect=[(0, 9, 1, 10, 1), (1, 10, 1, 10, 0), _ReturnedToMonitor()]), \
                        mock.patch.object(self.mod, "hold", return_value=(0, "ok")) as hold_mock, \
                        mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                        mock.patch.object(self.mod, "save_state", side_effect=capture_save), \
                        mock.patch.object(self.mod.time, "sleep"), \
                        redirect_stdout(io.StringIO()):
                    with self.assertRaises(_ReturnedToMonitor):
                        self.mod.main([])
                hold_mock.assert_called_once_with("apply", request_id=req_id)
                self.assertTrue(any(s.get("hold_done") is True and s.get("hold_rc") == 0 for s in saved_snapshots))
                self.assertFalse(st_file.exists())

    # Wave 3 FAULT 6: acquire_lock() verifies lstat matches fstat (st_ino, st_dev)
    def test_acquire_lock_retries_on_replaced_lock_and_fails_closed(self):
        real_lstat = os.lstat
        calls = [0]

        def replace_once(path, *args, **kwargs):
            calls[0] += 1
            if calls[0] == 1 and str(path) == str(self.lock_file):
                replacement = self.state_dir / "guard.lock.new"
                replacement.write_bytes(b"")
                os.replace(replacement, path)
            return real_lstat(path, *args, **kwargs)

        with mock.patch.object(self.mod.os, "lstat", side_effect=replace_once):
            fd = self.mod.acquire_lock()
        self.assertIsNotNone(fd)
        try:
            self.assertEqual(calls[0], 2)
            fd_st = os.fstat(fd)
            path_st = os.lstat(self.lock_file)
            self.assertEqual((fd_st.st_dev, fd_st.st_ino), (path_st.st_dev, path_st.st_ino))
            self.assertIsNone(self.mod.acquire_lock())
        finally:
            os.close(fd)

        # Unlinked every attempt -> fails closed with ValueError("lock_replaced")
        with mock.patch.object(self.mod.os, "lstat", side_effect=FileNotFoundError()) as lstat_mock:
            with self.assertRaises(ValueError) as ctx:
                self.mod.acquire_lock()
        self.assertEqual(str(ctx.exception), "lock_replaced")
        self.assertEqual(lstat_mock.call_count, self.mod.MAX_LOCK_ATTEMPTS)

        # Persistent inode mismatch -> fails closed with ValueError("lock_replaced")
        fake_other = types.SimpleNamespace(st_mode=stat.S_IFREG | 0o600, st_ino=999999999, st_dev=999999999)
        with mock.patch.object(self.mod.os, "lstat", return_value=fake_other) as lstat_mock:
            with self.assertRaises(ValueError) as ctx:
                self.mod.acquire_lock()
        self.assertEqual(str(ctx.exception), "lock_replaced")
        self.assertEqual(lstat_mock.call_count, self.mod.MAX_LOCK_ATTEMPTS)

        # Symlink swapped in at lock path -> fails closed with ValueError("lock_replaced")
        fake_link = types.SimpleNamespace(st_mode=stat.S_IFLNK | 0o777, st_ino=1, st_dev=1)
        with mock.patch.object(self.mod.os, "lstat", return_value=fake_link) as lstat_mock:
            with self.assertRaises(ValueError) as ctx:
                self.mod.acquire_lock()
        self.assertEqual(str(ctx.exception), "lock_replaced")
        self.assertEqual(lstat_mock.call_count, self.mod.MAX_LOCK_ATTEMPTS)

    # Wave 4 FAULT 1: cancel loop retries /a on transient -1 or 255
    def test_cancel_loop_retries_transient_cancel_failures(self):
        # Transient -1, then 255, then 0 -> stays in loop until rc == 0
        readings = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
            (0, 9, 1, 10, 1),  # confirmed mains off before /s
            (1, 9, 1, 10, 0),
            (1, 10, 1, 10, 0),
            (1, 10, 1, 10, 0),
            _ReturnedToMonitor(),
        ]
        state_during_retry = []

        win_rcs = iter([0, -1, 255, 0])
        win_calls = []

        def fake_windows(arg):
            win_calls.append(arg)
            rc = next(win_rcs)
            if arg == "/a" and rc in (-1, 255):
                state_during_retry.append((self.state_dir / "state.json").exists())
            return rc

        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows", side_effect=fake_windows), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(len(win_calls), 4)
        self.assertTrue(win_calls[0].startswith("/s /t 120"))
        self.assertEqual(win_calls[1:], ["/a", "/a", "/a"])
        self.assertEqual(state_during_retry, [True, True])
        self.assertFalse((self.state_dir / "state.json").exists())
        self.assertIn("retrying", buf.getvalue())

        # Persistent 255 across all CANCEL_POLLS -> retries every poll, then final post-wait attempt and clears state
        readings_all = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
            (0, 9, 1, 10, 1),
        ] + [(1, 10, 1, 10, 0)] * (self.mod.CANCEL_POLLS + 1) + [_ReturnedToMonitor()]
        win_calls2 = []

        def fake_windows_always_255(arg):
            win_calls2.append(arg)
            return 0 if arg.startswith("/s ") else 255

        buf2 = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings_all), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows", side_effect=fake_windows_always_255), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf2):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(win_calls2.count("/a"), self.mod.CANCEL_POLLS + 1)
        self.assertFalse((self.state_dir / "state.json").exists())

        # Non-transient failure (rc=1) -> clears state and returns to normal monitoring immediately without retry
        readings_perm = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
            (0, 9, 1, 10, 1),
            (1, 10, 1, 10, 0),
            _ReturnedToMonitor(),
        ]
        win_calls3 = []

        def fake_windows_rc1(arg):
            win_calls3.append(arg)
            return 0 if arg.startswith("/s ") else 1

        buf_rc1 = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings_perm), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows", side_effect=fake_windows_rc1), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "0\n", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf_rc1):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(win_calls3.count("/a"), 1)
        self.assertFalse((self.state_dir / "state.json").exists())
        self.assertIn("cancel shutdown failed, rc=1", buf_rc1.getvalue())
        self.assertIn("returning to normal monitoring", buf_rc1.getvalue())
        self.assertNotIn("shutdown called off", buf_rc1.getvalue())

    # Wave 4 FAULT 2: pkill rc checked and passed as killed_ok to build_notify_message()
    def test_pkill_rc_controls_killed_state_and_notify_message(self):
        # Message checks for killed_ok=False
        for hrc in (0, 2):
            msg_fail = self.mod.build_notify_message(hrc, killed_ok=False)
            self.assertNotIn("checks there were ended", msg_fail)
            self.assertIn("could not be confirmed", msg_fail)
            msg_ok = self.mod.build_notify_message(hrc, killed_ok=True)
            self.assertIn("checks there were ended", msg_ok)

        # pgrep -c exits 1 when zero matching bwrap processes remain -> killed=True
        st_file = self.state_dir / "state.json"
        if st_file.exists():
            st_file.unlink()
        saved_snapshots = []
        real_save = self.mod.save_state

        def capture(st, path=None):
            saved_snapshots.append(dict(st))
            real_save(st, path=path)

        with mock.patch.object(self.mod, "read_battery", side_effect=[(0, 10, 1, 10, 1), (0, 9, 1, 10, 1), (1, 10, 1, 10, 0), _ReturnedToMonitor()]), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=(["p1"], True)), \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod, "save_state", side_effect=capture), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(io.StringIO()):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertTrue(any(s.get("killed") is True for s in saved_snapshots))
        self.assertIn("checks there were ended", notify_mock.call_args[0][1])

        # pgrep -c exits 0 when bwrap processes are still running, and 255 / other / exception -> killed=False
        for label, effect in (
            ("rc0_still_running", subprocess.CompletedProcess([], 0, "2\n", "")),
            ("rc255", subprocess.CompletedProcess([], 255, "", "ssh lost")),
            ("rc2", subprocess.CompletedProcess([], 2, "", "err")),
            ("timeout", subprocess.TimeoutExpired(["ssh"], 60)),
            ("oserror", OSError("boom")),
        ):
            with self.subTest(case=label):
                st_file = self.state_dir / "state.json"
                if st_file.exists():
                    st_file.unlink()
                saved_snapshots = []
                real_save = self.mod.save_state

                def capture(st, path=None):
                    saved_snapshots.append(dict(st))
                    real_save(st, path=path)

                run_kwargs = {"side_effect": effect} if isinstance(effect, Exception) else {"return_value": effect}
                with mock.patch.object(self.mod, "read_battery", side_effect=[(0, 10, 1, 10, 1), (0, 9, 1, 10, 1), (1, 10, 1, 10, 0), _ReturnedToMonitor()]), \
                        mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                        mock.patch.object(self.mod, "discover_agy_panes", return_value=(["p1"], True)), \
                        mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                        mock.patch.object(self.mod, "save_state", side_effect=capture), \
                        mock.patch.object(self.mod.subprocess, "run", **run_kwargs), \
                        mock.patch.object(self.mod.time, "sleep"), \
                        redirect_stdout(io.StringIO()):
                    with self.assertRaises(_ReturnedToMonitor):
                        self.mod.main([])
                self.assertTrue(all(s.get("killed") is False for s in saved_snapshots))
                sent_msg = notify_mock.call_args[0][1]
                self.assertNotIn("checks there were ended", sent_msg)
                self.assertIn("could not be confirmed", sent_msg)

    # Wave 4 FAULT 3: load_state() validates limit (int, not bool, 1..100) and safe request_id
    def test_load_state_validates_limit_and_request_id(self):
        self.state_dir.mkdir(parents=True, exist_ok=True)
        st_file = self.state_dir / "state.json"

        # Valid without limit, and valid boundary limits
        for obj in (
            {"request_id": "pc-battery-hold-1"},
            {"request_id": "pc.hold_2-A", "limit": 1},
            {"request_id": "pc-battery-hold-3", "limit": 100},
        ):
            st_file.write_text(json.dumps(obj), encoding="utf-8")
            self.assertEqual(self.mod.load_state(), obj)

        # Invalid limit values
        for bad_limit in ('10"; id #', None, True, False, 0, -1, 101, 10.5, [], {}):
            with self.subTest(bad_limit=bad_limit):
                st_file.write_text(json.dumps({"request_id": "pc-battery-hold-1", "limit": bad_limit}), encoding="utf-8")
                with redirect_stdout(io.StringIO()):
                    with self.assertRaises(ValueError) as ctx:
                        self.mod.load_state()
                self.assertEqual(str(ctx.exception), "state_invalid_limit")

        # Invalid request_id values
        for bad_req in ("pc;id", "pc hold", "pc-hold\n", "../bad", 'a"b', "pc/1", "가나다"):
            with self.subTest(bad_req=bad_req):
                st_file.write_text(json.dumps({"request_id": bad_req, "limit": 10}), encoding="utf-8")
                with redirect_stdout(io.StringIO()):
                    with self.assertRaises(ValueError) as ctx:
                        self.mod.load_state()
                self.assertEqual(str(ctx.exception), "state_invalid_request_id")

        # main() fails closed before any SSH/windows call on injected limit
        st_file.write_text(json.dumps({"request_id": "pc-battery-hold-1", "limit": '10"; id #'}), encoding="utf-8")
        with mock.patch.object(self.mod, "read_battery") as rb_mock, \
                mock.patch.object(self.mod, "windows") as win_mock, \
                redirect_stdout(io.StringIO()):
            rc = self.mod.main([])
        self.assertEqual(rc, 1)
        rb_mock.assert_not_called()
        win_mock.assert_not_called()

    # Wave 4 FAULT 4: discover_agy_panes() returns (panes, ok); notified stays False on failure
    def test_discover_agy_panes_ok_flag_and_notified_retry(self):
        # Failures return ([], False)
        for label, run_kwargs in (
            ("nonzero", {"return_value": subprocess.CompletedProcess([], 1, "", "err")}),
            ("timeout", {"side_effect": subprocess.TimeoutExpired(["herdr"], 20)}),
            ("oserror", {"side_effect": OSError("missing")}),
            ("bad_json", {"return_value": subprocess.CompletedProcess([], 0, "{bad", "")}),
            ("null_json", {"return_value": subprocess.CompletedProcess([], 0, "null", "")}),
            ("missing_panes_key", {"return_value": subprocess.CompletedProcess([], 0, '{"error":"busy"}', "")}),
        ):
            with self.subTest(case=label):
                with mock.patch.object(self.mod.subprocess, "run", **run_kwargs), redirect_stdout(io.StringIO()):
                    self.assertEqual(self.mod.discover_agy_panes(), ([], False))

        # Success with empty or populated list returns (panes, True)
        with mock.patch.object(
            self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, '{"panes":[]}', "")
        ):
            self.assertEqual(self.mod.discover_agy_panes(), ([], True))

        # main() keeps notified=False when discover_agy_panes() returns ([], False), and retries on restart
        active_state = {
            "request_id": "pc-battery-hold-55555",
            "started_at": int(time.time()),
            "limit": 10,
            "capacity": 9,
            "hold_done": True,
            "hold_rc": 0,
            "killed": True,
            "notified": False,
            "shutdown_asked": False,
            "shutdown_rc": None,
        }
        self.mod.save_state(active_state)
        saved_fail = []
        real_save = self.mod.save_state

        def capture_fail(st, path=None):
            saved_fail.append(dict(st))
            real_save(st, path=path)

        with mock.patch.object(self.mod, "read_battery", side_effect=[(0, 9, 1, 10, 1), (0, 9, 1, 10, 1)]), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], False)), \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod, "windows", side_effect=RuntimeError("crash")), \
                mock.patch.object(self.mod, "save_state", side_effect=capture_fail), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(io.StringIO()):
            with self.assertRaises(RuntimeError):
                self.mod.main([])
        notify_mock.assert_not_called()
        self.assertTrue(all(s.get("notified") is False for s in saved_fail))
        self.assertFalse(self.mod.load_state()["notified"])

        # Restart after herdr recovers -> retries discovery, notifies, and sets notified=True
        saved_ok = []

        def capture_ok(st, path=None):
            saved_ok.append(dict(st))
            real_save(st, path=path)

        with mock.patch.object(self.mod, "read_battery", side_effect=[(1, 10, 1, 10, 0), _ReturnedToMonitor()]), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=(["p9"], True)), \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod, "windows", return_value=0) as win_mock, \
                mock.patch.object(self.mod, "save_state", side_effect=capture_ok), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(io.StringIO()):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        notify_mock.assert_called_once()
        self.assertEqual(notify_mock.call_args[0][0], ["p9"])
        win_mock.assert_called_once_with("/a")
        self.assertTrue(any(s.get("notified") is True for s in saved_ok))
        self.assertFalse((self.state_dir / "state.json").exists())

    # Opus blocking fix: resumed state.json validates started_at age and fresh capacity <= effective limit
    def test_resumed_incident_with_high_capacity_clears_state_without_shutdown(self):
        class _ReturnedToMonitor(Exception):
            pass

        active_state = {
            "request_id": "pc-battery-hold-fresh",
            "started_at": int(time.time()),
            "limit": 10,
            "capacity": 9,
            "hold_done": True,
            "hold_rc": 0,
            "killed": True,
            "notified": True,
            "shutdown_asked": False,
            "shutdown_rc": None,
        }
        self.mod.save_state(active_state)
        buf = io.StringIO()
        with mock.patch.object(
            self.mod, "read_battery", side_effect=[(0, 95, 95, 100, 1), _ReturnedToMonitor()]
        ) as rb_mock, \
                mock.patch.object(self.mod, "hold") as hold_mock, \
                mock.patch.object(self.mod, "windows") as win_mock, \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(rb_mock.call_count, 2)
        hold_mock.assert_not_called()
        win_mock.assert_not_called()
        self.assertFalse((self.state_dir / "state.json").exists())
        self.assertIn("above limit", buf.getvalue())

    def test_resumed_incident_with_stale_or_invalid_started_at_clears_state_without_shutdown(self):
        class _ReturnedToMonitor(Exception):
            pass

        now = 1_800_000_000
        self.assertTrue(self.mod.incident_age_ok({"started_at": now}, now=now))
        self.assertTrue(self.mod.incident_age_ok({"started_at": now - self.mod.MAX_INCIDENT_AGE_SECONDS}, now=now))
        self.assertTrue(self.mod.incident_age_ok({"started_at": now + self.mod.MAX_FUTURE_SKEW_SECONDS}, now=now))
        for bad_state in (
            {},
            {"started_at": None},
            {"started_at": True},
            {"started_at": False},
            {"started_at": "1800000000"},
            {"started_at": float("nan")},
            {"started_at": float("inf")},
            {"started_at": now + self.mod.MAX_FUTURE_SKEW_SECONDS + 1},
            {"started_at": now - self.mod.MAX_INCIDENT_AGE_SECONDS - 1},
        ):
            with self.subTest(bad_state=bad_state):
                self.assertFalse(self.mod.incident_age_ok(bad_state, now=now))

        stale_state = {
            "request_id": "pc-battery-hold-stale",
            "started_at": int(time.time()) - self.mod.MAX_INCIDENT_AGE_SECONDS - 1,
            "limit": 10,
            "capacity": 9,
            "hold_done": True,
            "hold_rc": 0,
            "killed": True,
            "notified": True,
            "shutdown_asked": False,
            "shutdown_rc": None,
        }
        self.mod.save_state(stale_state)
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=[_ReturnedToMonitor()]) as rb_mock, \
                mock.patch.object(self.mod, "hold") as hold_mock, \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod, "windows") as win_mock, \
                mock.patch.object(self.mod.subprocess, "run") as run_mock, \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        rb_mock.assert_called_once()
        hold_mock.assert_not_called()
        notify_mock.assert_not_called()
        win_mock.assert_not_called()
        run_mock.assert_not_called()
        self.assertFalse((self.state_dir / "state.json").exists())
        self.assertIn("stale or invalid incident", buf.getvalue())

    # Opus #1239 r3 Note 1: resumed incident checks fresh mains before hold/kill/notify
    def test_resumed_incident_with_mains_back_skips_hold_kill_notify(self):
        class _ReturnedToMonitor(Exception):
            pass

        active_state = {
            "request_id": "pc-battery-hold-mains-back",
            "started_at": int(time.time()),
            "limit": 10,
            "capacity": 8,
            "hold_done": False,
            "hold_rc": None,
            "killed": False,
            "notified": False,
            "shutdown_asked": False,
            "shutdown_rc": None,
        }
        self.mod.save_state(active_state)
        buf = io.StringIO()
        with mock.patch.object(
            self.mod, "read_battery", side_effect=[(1, 8, 8, 100, 0), _ReturnedToMonitor()]
        ) as rb_mock, \
                mock.patch.object(self.mod, "hold") as hold_mock, \
                mock.patch.object(self.mod, "discover_agy_panes") as disc_mock, \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod, "windows") as win_mock, \
                mock.patch.object(self.mod.subprocess, "run") as run_mock, \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(rb_mock.call_count, 2)
        hold_mock.assert_not_called()
        disc_mock.assert_not_called()
        notify_mock.assert_not_called()
        win_mock.assert_not_called()
        run_mock.assert_not_called()
        self.assertFalse((self.state_dir / "state.json").exists())
        self.assertIn("mains is back on resumed incident", buf.getvalue())

    # Opus #1239 r3 Note 2: duplicate_active_hold counts as held without false warning
    def test_duplicate_active_hold_treated_as_held(self):
        dup_json = json.dumps({"status": "error", "code": "submission_criteria", "failed": ["duplicate_active_hold"]})
        self.assertTrue(self.mod.is_duplicate_active_hold(dup_json))
        self.assertFalse(
            self.mod.is_duplicate_active_hold(
                json.dumps({"code": "submission_criteria", "failed": ["duplicate_active_hold", "unknown_subject"]})
            )
        )
        self.assertFalse(self.mod.is_duplicate_active_hold("refused"))

        # hold() preserves duplicate_active_hold even when stdout exceeds 500 bytes.
        long_dup = json.dumps(
            {"status": "error", "code": "submission_criteria", "failed": ["duplicate_active_hold"], "message": "x" * 600}
        )
        with mock.patch.object(
            self.mod.subprocess, "run", return_value=subprocess.CompletedProcess(["ont"], 2, long_dup, "")
        ):
            rc, detail = self.mod.hold("apply", request_id="pc-battery-hold-dup")
        self.assertEqual(rc, 2)
        self.assertTrue(self.mod.is_duplicate_active_hold(detail))

        saved_snapshots = []
        real_save = self.mod.save_state

        def capture(st, path=None):
            saved_snapshots.append(dict(st))
            real_save(st, path=path)

        buf = io.StringIO()
        with mock.patch.object(
            self.mod, "read_battery", side_effect=[(0, 10, 1, 10, 1), (0, 9, 1, 10, 1), (1, 10, 1, 10, 0), _ReturnedToMonitor()]
        ), \
                mock.patch.object(self.mod, "hold", return_value=(2, dup_json)), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=(["p1"], True)), \
                mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                mock.patch.object(self.mod, "save_state", side_effect=capture), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertTrue(any(s.get("hold_done") is True for s in saved_snapshots))
        sent_msg = notify_mock.call_args[0][1]
        self.assertIn("the PC is held", sent_msg)
        self.assertNotIn("Do not assume the PC is held", sent_msg)

    # Opus #1239 r3 Note 3: post-shutdown wait logs failure when windows("/a") returns non-zero
    def test_post_shutdown_cancel_failure_log_wording(self):
        readings = [
            (0, 10, 1, 10, 1),
            (0, 9, 1, 10, 1),
            (0, 9, 1, 10, 1),
        ] + [(0, 9, 1, 10, 1)] * self.mod.CANCEL_POLLS + [(1, 9, 1, 10, 0), _ReturnedToMonitor()]
        win_rcs = iter([0, 1])

        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows", side_effect=lambda _arg: next(win_rcs)), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertIn("cancel shutdown failed, rc=1", buf.getvalue())
        self.assertIn("returning to normal monitoring", buf.getvalue())
        self.assertNotIn("shutdown called off", buf.getvalue())

    def test_all_five_ends_return_to_watch_and_start_second_incident(self):
        low = (0, 9, 1, 10, 1)
        mains = (1, 10, 1, 10, 0)
        now = [1000.0]

        def fake_sleep(secs):
            now[0] += secs

        cases = [
            (
                "mains_back_at_confirm",
                [low, low, mains, low, low, mains, _ReturnedToMonitor()],
                [0],
                "mains is back: power stays on; returning to normal monitoring",
                0,
            ),
            (
                "shutdown_failed_on_battery",
                [low, low, low] + [low] * 2 + [low, low, mains, _ReturnedToMonitor()],
                [1],
                "shutdown command failed; not entering cancel loop; cooling down 120 s; returning to normal monitoring",
                1,
            ),
            (
                "cancel_succeeded",
                [low, low, low, mains, low, low, mains, _ReturnedToMonitor()],
                [0, 0],
                "mains is back: shutdown called off, rc=0; returning to normal monitoring",
                2,
            ),
            (
                "cancel_failed_for_good",
                [low, low, low, mains, low, low, mains, _ReturnedToMonitor()],
                [0, 1],
                "mains is back: cancel shutdown failed, rc=1; returning to normal monitoring",
                2,
            ),
            (
                "pc_still_answers_after_wait",
                [low, low, low] + [low] * self.mod.CANCEL_POLLS + [low] + [low] * 10 + [low, low, mains, _ReturnedToMonitor()],
                [0],
                "PC still answers; cooling down 600 s; returning to normal monitoring",
                1,
            ),
            (
                "pc_went_off_as_asked",
                [low, low, low] + [low] * self.mod.CANCEL_POLLS + [None] * self.mod.OFF_CONFIRM_READS + [low, low, mains, _ReturnedToMonitor()],
                [0],
                "PC is off; returning to normal monitoring",
                1,
            ),
        ]

        for name, readings, win_rcs, expected_log, expected_win_calls in cases:
            with self.subTest(end=name):
                now[0] = 1000.0
                if (self.state_dir / "state.json").exists():
                    (self.state_dir / "state.json").unlink()
                win_iter = iter(win_rcs)
                buf = io.StringIO()
                with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                        mock.patch.object(self.mod, "hold", return_value=(0, "ok")) as hold_mock, \
                        mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                        mock.patch.object(self.mod, "windows", side_effect=lambda _a: next(win_iter)) as win_mock, \
                        mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")), \
                        mock.patch.object(self.mod.time, "monotonic", side_effect=lambda: now[0]), \
                        mock.patch.object(self.mod.time, "sleep", side_effect=fake_sleep), \
                        redirect_stdout(buf):
                    with self.assertRaises(_ReturnedToMonitor):
                        self.mod.main([])
                self.assertEqual(hold_mock.call_count, 2)
                self.assertEqual(win_mock.call_count, expected_win_calls)
                self.assertIn(expected_log, buf.getvalue())
                self.assertFalse((self.state_dir / "state.json").exists())

    def test_cooldown_requires_ten_minutes_or_mains_seen_and_two_fresh_readings(self):
        low = (0, 9, 1, 10, 1)
        mains = (1, 10, 1, 10, 0)
        self.assertEqual(self.mod.INCIDENT_COOLDOWN_SECONDS, 600)

        self.assertEqual(self.mod.SHUTDOWN_RETRY_SECONDS, 120)

        # (a) After shutdown failure, a 2 min cooldown blocks repeated low readings and then needs 2 fresh low readings.
        now = [0.0]
        def tick(secs):
            now[0] += secs

        # 1st incident fails at t=20 -> cooldown until t=140.
        # At t=140 (exact boundary), 1st fresh low reading (low=1), t=160 2nd fresh low reading triggers 2nd incident.
        readings_time = [low, low, low] + [low] * 2 + [low, low, mains, _ReturnedToMonitor()]
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings_time), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")) as hold_mock, \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows", return_value=1), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")), \
                mock.patch.object(self.mod.time, "monotonic", side_effect=lambda: now[0]), \
                mock.patch.object(self.mod.time, "sleep", side_effect=tick), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(hold_mock.call_count, 2)
        self.assertIn("incident cooldown active", buf.getvalue())

        # (b) Seeing mains during cooldown clears it immediately; still needs 2 fresh low readings.
        now[0] = 0.0
        readings_mains = [low, low, low, low, mains, low, low, mains, _ReturnedToMonitor()]
        buf2 = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings_mains), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")) as hold_mock2, \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows", return_value=1), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")), \
                mock.patch.object(self.mod.time, "monotonic", side_effect=lambda: now[0]), \
                mock.patch.object(self.mod.time, "sleep", side_effect=tick), \
                redirect_stdout(buf2):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(hold_mock2.call_count, 2)
        self.assertIn("clearing incident cooldown", buf2.getvalue())

    def test_resume_after_crash_between_shutdown_asked_and_shutdown_rc(self):
        low = (0, 9, 1, 10, 1)
        mains = (1, 10, 1, 10, 0)
        high = (0, 50, 50, 100, 1)

        def make_state():
            return {
                "request_id": "pc-battery-hold-crash",
                "started_at": int(time.time()),
                "limit": 10,
                "capacity": 9,
                "hold_done": True,
                "hold_rc": 0,
                "killed": True,
                "notified": True,
                "shutdown_asked": True,
                "shutdown_rc": None,
            }

        # Still low and on battery -> sends shutdown again; handles 0, 166 (WSL 1190), 1190, and permanent failure.
        for label, s_rc, expect_cancel, expect_log in (
            ("rc_0", 0, True, "shutdown called off"),
            ("wsl_166_already_pending", 166, True, "shutdown already pending (rc=166)"),
            ("native_1190_already_pending", 1190, True, "shutdown already pending (rc=1190)"),
            ("rc_1_failed", 1, False, "shutdown command failed"),
        ):
            with self.subTest(case=label):
                self.mod.save_state(make_state())
                win_calls = []

                def fake_win(arg):
                    win_calls.append(arg)
                    return s_rc if arg.startswith("/s ") else 0

                readings = [low, mains, _ReturnedToMonitor()] if expect_cancel else [low, _ReturnedToMonitor()]
                buf = io.StringIO()
                with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                        mock.patch.object(self.mod, "hold") as hold_mock, \
                        mock.patch.object(self.mod, "notify_panes") as notify_mock, \
                        mock.patch.object(self.mod, "windows", side_effect=fake_win), \
                        mock.patch.object(self.mod.time, "sleep"), \
                        redirect_stdout(buf):
                    with self.assertRaises(_ReturnedToMonitor):
                        self.mod.main([])
                hold_mock.assert_not_called()
                notify_mock.assert_not_called()
                self.assertTrue(win_calls[0].startswith("/s /t 120"))
                if expect_cancel:
                    self.assertEqual(win_calls[1:], ["/a"])
                else:
                    self.assertEqual(len(win_calls), 1)
                self.assertIn("resuming shutdown request without saved result", buf.getvalue())
                self.assertIn(expect_log, buf.getvalue())
                self.assertFalse((self.state_dir / "state.json").exists())

        # Unreadable after resume -> waits through the full 150 s window without sending shutdown, then returns to watching.
        self.mod.save_state(make_state())
        buf_none = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=[None] * self.mod.RESUME_CANCEL_POLLS + [_ReturnedToMonitor()]), \
                mock.patch.object(self.mod, "windows") as win_mock, \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf_none):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        win_mock.assert_not_called()
        self.assertIn("assuming shutdown window passed", buf_none.getvalue())
        self.assertFalse((self.state_dir / "state.json").exists())

        # Above limit on battery after resume -> cancels possibly-pending shutdown and returns to normal monitoring.
        self.mod.save_state(make_state())
        buf_high = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=[high, _ReturnedToMonitor()]), \
                mock.patch.object(self.mod, "windows", return_value=0) as win_mock, \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf_high):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        win_mock.assert_called_once_with("/a")
        self.assertIn("above limit", buf_high.getvalue())
        self.assertFalse((self.state_dir / "state.json").exists())

        # Mains back after resume -> cancels possibly-pending shutdown and returns to normal monitoring.
        self.mod.save_state(make_state())
        buf_mains = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=[mains, _ReturnedToMonitor()]), \
                mock.patch.object(self.mod, "windows", return_value=0) as win_mock, \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf_mains):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        win_mock.assert_called_once_with("/a")
        self.assertIn("shutdown called off", buf_mains.getvalue())
        self.assertFalse((self.state_dir / "state.json").exists())

    def test_readme_states_no_manual_rearm_needed(self):
        readme = README.read_text(encoding="utf-8")
        self.assertIn("no re-arm by hand is needed", readme)
        self.assertNotIn("run `systemctl start ap-battery-guard.service` to re-arm it", readme)

    def test_resumed_unknown_shutdown_retries_cancel_255_then_0(self):
        mains = (1, 10, 1, 10, 0)
        high = (0, 50, 50, 100, 1)

        def make_state():
            return {
                "request_id": "pc-battery-hold-resume-retry",
                "started_at": int(time.time()),
                "limit": 10,
                "capacity": 9,
                "hold_done": True,
                "hold_rc": 0,
                "killed": True,
                "notified": True,
                "shutdown_asked": True,
                "shutdown_rc": None,
            }

        cases = [
            ("resumed_on_mains", [mains, _ReturnedToMonitor()], [255, 0], ["/a", "/a"], "shutdown called off, rc=0"),
            ("resumed_above_limit", [high, _ReturnedToMonitor()], [255, 0], ["/a", "/a"], "shutdown called off, rc=0"),
            (
                "resumed_unreadable_then_mains",
                [None] * self.mod.CONFIRM_POLLS + [mains, _ReturnedToMonitor()],
                [255, 0],
                ["/a", "/a"],
                "shutdown called off, rc=0",
            ),
            (
                "resumed_unreadable_then_above_limit",
                [None] * self.mod.CONFIRM_POLLS + [high, _ReturnedToMonitor()],
                [255, 0],
                ["/a", "/a"],
                "shutdown called off, rc=0",
            ),
            ("resumed_no_shutdown_pending_1116", [mains, _ReturnedToMonitor()], [1116], ["/a"], "no shutdown pending, rc=1116"),
            ("resumed_no_shutdown_pending_92", [mains, _ReturnedToMonitor()], [92], ["/a"], "no shutdown pending, rc=92"),
        ]
        for label, readings, win_rcs, expected_calls, expected_log in cases:
            with self.subTest(case=label):
                self.mod.save_state(make_state())
                now = [1000.0]
                win_calls = []
                rc_iter = iter(win_rcs)

                def fake_win(arg):
                    win_calls.append(arg)
                    return next(rc_iter)

                def fake_sleep(secs):
                    now[0] += secs

                buf = io.StringIO()
                with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                        mock.patch.object(self.mod, "windows", side_effect=fake_win), \
                        mock.patch.object(self.mod.time, "monotonic", side_effect=lambda: now[0]), \
                        mock.patch.object(self.mod.time, "sleep", side_effect=fake_sleep), \
                        redirect_stdout(buf):
                    with self.assertRaises(_ReturnedToMonitor):
                        self.mod.main([])
                self.assertEqual(win_calls, expected_calls)
                self.assertIn(expected_log, buf.getvalue())
                self.assertFalse((self.state_dir / "state.json").exists())

        # Persistent 255 with advancing clock stops at 150 s deadline without hanging.
        self.mod.save_state(make_state())
        now = [1000.0]
        win_calls = []

        def fake_sleep_adv(secs):
            now[0] += secs

        buf_to = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=[mains, _ReturnedToMonitor()]), \
                mock.patch.object(self.mod, "windows", side_effect=lambda a: (win_calls.append(a) or 255)), \
                mock.patch.object(self.mod.time, "monotonic", side_effect=lambda: now[0]), \
                mock.patch.object(self.mod.time, "sleep", side_effect=fake_sleep_adv), \
                redirect_stdout(buf_to):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(len(win_calls), self.mod.RESUME_CANCEL_POLLS)
        self.assertEqual(now[0], 1000.0 + self.mod.RESUME_SHUTDOWN_WAIT_SECONDS)
        self.assertIn("cancel shutdown failed, rc=255", buf_to.getvalue())
        self.assertFalse((self.state_dir / "state.json").exists())

        # Persistent 255 with no-op sleep is still bounded by RESUME_CANCEL_POLLS.
        self.mod.save_state(make_state())
        win_calls_noop = []
        with mock.patch.object(self.mod, "read_battery", side_effect=[mains, _ReturnedToMonitor()]), \
                mock.patch.object(self.mod, "windows", side_effect=lambda a: (win_calls_noop.append(a) or 255)), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(io.StringIO()):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(len(win_calls_noop), self.mod.RESUME_CANCEL_POLLS)
        self.assertFalse((self.state_dir / "state.json").exists())

    def test_post_shutdown_single_none_then_low_holds_ten_minute_cooldown(self):
        low = (0, 9, 1, 10, 1)
        mains = (1, 10, 1, 10, 0)

        for label, tail in (
            ("single_none_then_low", [None, low]),
            ("three_nones_over_40s_then_low", [None, None, None, low]),
        ):
            with self.subTest(case=label):
                now = [1000.0]

                def fake_sleep(secs):
                    now[0] += secs

                # After cooldown starts, feed 10 minutes of low readings, then 2 fresh low readings + mains.
                readings = (
                    [low, low, low]
                    + [low] * self.mod.CANCEL_POLLS
                    + tail
                    + [low] * 10
                    + [low, low, mains, _ReturnedToMonitor()]
                )
                buf = io.StringIO()
                with mock.patch.object(self.mod, "read_battery", side_effect=readings), \
                        mock.patch.object(self.mod, "hold", return_value=(0, "ok")) as hold_mock, \
                        mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                        mock.patch.object(self.mod, "windows", return_value=0) as win_mock, \
                        mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")), \
                        mock.patch.object(self.mod.time, "monotonic", side_effect=lambda: now[0]), \
                        mock.patch.object(self.mod.time, "sleep", side_effect=fake_sleep), \
                        redirect_stdout(buf):
                    with self.assertRaises(_ReturnedToMonitor):
                        self.mod.main([])
                self.assertEqual(hold_mock.call_count, 2)
                self.assertEqual(win_mock.call_count, 1)
                self.assertNotIn("PC is off", buf.getvalue())
                self.assertIn("PC still answers; cooling down 600 s", buf.getvalue())
                self.assertIn("incident cooldown active", buf.getvalue())
                self.assertFalse((self.state_dir / "state.json").exists())

        # All OFF_CONFIRM_READS returning None with no-op sleep (elapsed < 60 s) holds 10-minute cooldown.
        readings_fast = (
            [low, low, low]
            + [low] * self.mod.CANCEL_POLLS
            + [None] * self.mod.OFF_CONFIRM_READS
            + [_ReturnedToMonitor()]
        )
        buf_fast = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings_fast), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows", return_value=0), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf_fast):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertNotIn("PC is off", buf_fast.getvalue())
        self.assertIn("cooling down 600 s", buf_fast.getvalue())
        self.assertTrue((self.state_dir / "state.json").exists())
        saved = self.mod.load_state()
        self.assertIn("cooldown_until", saved)
        self.assertNotIn("request_id", saved)

        # Transient None followed by mains during off-check cancels with retries.
        (self.state_dir / "state.json").unlink()
        readings_mains = (
            [low, low, low]
            + [low] * self.mod.CANCEL_POLLS
            + [None, mains, _ReturnedToMonitor()]
        )
        win_rcs = iter([0, 255, 0])
        buf_m = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=readings_mains), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows", side_effect=lambda _a: next(win_rcs)) as win_mock, \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")), \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf_m):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual([c[0][0] for c in win_mock.call_args_list][1:], ["/a", "/a"])
        self.assertIn("shutdown called off, rc=0", buf_m.getvalue())
        self.assertFalse((self.state_dir / "state.json").exists())

    def test_persisted_cooldown_survives_restart_and_damaged_cooldown_continues(self):
        low = (0, 9, 1, 10, 1)
        mains = (1, 10, 1, 10, 0)
        st_file = self.state_dir / "state.json"

        # Valid cooldown_until persisted in state.json blocks a fresh incident after restart.
        self.mod.save_state({"cooldown_until": time.time() + 300})
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=[low, low, mains, _ReturnedToMonitor()]), \
                mock.patch.object(self.mod, "hold") as hold_mock, \
                mock.patch.object(self.mod.time, "sleep"), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        hold_mock.assert_not_called()
        self.assertIn("incident cooldown active", buf.getvalue())
        self.assertIn("clearing incident cooldown", buf.getvalue())
        self.assertFalse(st_file.exists())

        # Damaged cooldown_until values never stop the watch.
        for bad_cd in ("bad", None, True, False, "12345"):
            with self.subTest(bad_cooldown=bad_cd):
                self.mod.save_state({"cooldown_until": bad_cd})
                buf_bad = io.StringIO()
                with mock.patch.object(self.mod, "read_battery", side_effect=[_ReturnedToMonitor()]), \
                        redirect_stdout(buf_bad):
                    with self.assertRaises(_ReturnedToMonitor):
                        self.mod.main([])
                self.assertIn("state invalid cooldown_until", buf_bad.getvalue())
                self.assertFalse(st_file.exists())

        # Non-finite and oversized future cooldown_until values are handled safely.
        with redirect_stdout(io.StringIO()):
            self.assertIsNone(self.mod.parse_cooldown_state({"cooldown_until": float("nan")}, now=1000.0, mono=0.0))
            self.assertIsNone(self.mod.parse_cooldown_state({"cooldown_until": float("inf")}, now=1000.0, mono=0.0))
        self.assertEqual(
            self.mod.parse_cooldown_state({"cooldown_until": 1000.0 + 999999}, now=1000.0, mono=10.0),
            10.0 + self.mod.INCIDENT_COOLDOWN_SECONDS,
        )

    def test_cancel_retries_when_read_battery_exhausts_initial_deadline(self):
        low = (0, 9, 1, 10, 1)
        mains = (1, 10, 1, 10, 0)

        # (a) Resumed unknown shutdown: read_battery() hits resume_deadline before returning mains.
        active_state = {
            "request_id": "pc-battery-hold-late-resume",
            "started_at": int(time.time()),
            "limit": 10,
            "capacity": 9,
            "hold_done": True,
            "hold_rc": 0,
            "killed": True,
            "notified": True,
            "shutdown_asked": True,
            "shutdown_rc": None,
        }
        self.mod.save_state(active_state)
        now = [1000.0]
        rb_step = [0]

        def slow_resume_read():
            rb_step[0] += 1
            if rb_step[0] == 1:
                now[0] = 1000.0 + self.mod.RESUME_SHUTDOWN_WAIT_SECONDS - 1
                return None
            if rb_step[0] == 2:
                return mains
            raise _ReturnedToMonitor()

        win_calls = []
        win_rcs = iter([255, 0])
        buf = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=slow_resume_read), \
                mock.patch.object(self.mod, "windows", side_effect=lambda a: (win_calls.append(a) or next(win_rcs))), \
                mock.patch.object(self.mod.time, "monotonic", side_effect=lambda: now[0]), \
                mock.patch.object(self.mod.time, "sleep", side_effect=lambda s: now.__setitem__(0, now[0] + s)), \
                redirect_stdout(buf):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(win_calls, ["/a", "/a"])
        self.assertIn("shutdown called off, rc=0", buf.getvalue())
        self.assertFalse((self.state_dir / "state.json").exists())

        # (b) Cancel poll loop: slow reads pass cancel_deadline before mains is seen.
        now[0] = 2000.0
        rb_step[0] = 0

        def slow_cancel_read():
            rb_step[0] += 1
            if rb_step[0] <= 3:
                return low
            if rb_step[0] == 4:
                now[0] += self.mod.RESUME_SHUTDOWN_WAIT_SECONDS
                return None
            if rb_step[0] == 5:
                return mains
            raise _ReturnedToMonitor()

        win_calls2 = []
        win_rcs2 = iter([0, 255, 0])
        buf2 = io.StringIO()
        with mock.patch.object(self.mod, "read_battery", side_effect=slow_cancel_read), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")), \
                mock.patch.object(self.mod, "discover_agy_panes", return_value=([], True)), \
                mock.patch.object(self.mod, "windows", side_effect=lambda a: (win_calls2.append(a) or next(win_rcs2))), \
                mock.patch.object(self.mod.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")), \
                mock.patch.object(self.mod.time, "monotonic", side_effect=lambda: now[0]), \
                mock.patch.object(self.mod.time, "sleep", side_effect=lambda s: now.__setitem__(0, now[0] + s)), \
                redirect_stdout(buf2):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        self.assertEqual(win_calls2[1:], ["/a", "/a"])
        self.assertIn("shutdown called off, rc=0", buf2.getvalue())
        self.assertFalse((self.state_dir / "state.json").exists())

    def test_load_state_rejects_damaged_incident_with_cooldown_until(self):
        st_file = self.state_dir / "state.json"
        self.mod.save_state({"cooldown_until": time.time() + 300, "shutdown_asked": True})
        with redirect_stdout(io.StringIO()):
            with self.assertRaises(ValueError) as ctx:
                self.mod.load_state()
        self.assertEqual(str(ctx.exception), "state_missing_request_id")

        with mock.patch.object(self.mod, "read_battery") as rb_mock, \
                mock.patch.object(self.mod, "hold") as hold_mock, \
                mock.patch.object(self.mod, "windows") as win_mock, \
                redirect_stdout(io.StringIO()):
            rc = self.mod.main([])
        self.assertEqual(rc, 1)
        rb_mock.assert_not_called()
        hold_mock.assert_not_called()
        win_mock.assert_not_called()
        self.assertTrue(st_file.exists())


class ContactTests(unittest.TestCase):
    """contact.json: when the PC was last asked, when it last answered, and its last absence."""

    BOOT = "0c1f0000-0000-4000-8000-00000000000a"
    OTHER = "0c1f0000-0000-4000-8000-00000000000b"
    START = 1798718850  # 2026-12-31T12:07:30Z

    def setUp(self):
        self.mod = load_module()
        self.tmp = Path(tempfile.mkdtemp(prefix="battery-guard-contact."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.state_dir = self.tmp / "state"
        env = mock.patch.dict(
            os.environ,
            {
                "AP_BATTERY_STATE_DIR": str(self.state_dir),
                "AP_BATTERY_LOG": str(self.state_dir / "battery.log"),
                "AP_BATTERY_LOCK": str(self.state_dir / "guard.lock"),
            },
        )
        env.start()
        self.addCleanup(env.stop)
        self.out = io.StringIO()
        out = redirect_stdout(self.out)
        out.__enter__()
        self.addCleanup(out.__exit__, None, None, None)

    def watch(self, answers, start=None, step=60):
        """Run the guard over `answers` (the PC's text, None for silence), one each `step` seconds; its file after."""
        now = [self.START if start is None else start]
        replies = list(answers)

        def ssh(*_args, **_kwargs):
            if not replies:
                raise _ReturnedToMonitor
            text = replies.pop(0)
            return subprocess.CompletedProcess([], 255 if text is None else 0, text or "", "")

        def sleep(_seconds):
            now[0] += step

        with mock.patch.object(self.mod.subprocess, "run", side_effect=ssh), \
                mock.patch.object(self.mod.time, "time", side_effect=lambda: now[0]), \
                mock.patch.object(self.mod.time, "sleep", side_effect=sleep):
            with self.assertRaises(_ReturnedToMonitor):
                self.mod.main([])
        return self.contact()

    def contact(self):
        return json.loads((self.state_dir / "contact.json").read_text(encoding="utf-8"))

    def answer(self, boot=BOOT, mains=1, percent=61):
        return f"{mains}\n{percent}\n30\n50\n0\n" + (f"{boot}\n" if boot else "")

    def test_an_absence_of_44_minutes_is_written_down_with_the_restart(self):
        for boot, restarted in ((self.OTHER, True), (self.BOOT, False), (None, None)):
            with self.subTest(restarted=restarted):
                shutil.rmtree(self.state_dir, True)
                self.mod = load_module()
                contact = self.watch([self.answer()] + [None] * 43 + [self.answer(boot, 0, 58)])
                self.assertEqual(
                    contact,
                    {
                        "asked_at": "2026-12-31T12:51:30Z",
                        "watching_since": "2026-12-31T12:07:30Z",
                        "answered_at": "2026-12-31T12:51:30Z",
                        "boot_id": boot,
                        "battery": 58,
                        "mains": False,
                        "last_gap": {
                            "from": "2026-12-31T12:07:30Z",
                            "to": "2026-12-31T12:51:30Z",
                            "restarted": restarted,
                        },
                    },
                )
                self.assertEqual(stat.S_IMODE((self.state_dir / "contact.json").stat().st_mode), 0o600)

    def test_a_silence_changes_only_when_it_was_asked_and_a_short_one_is_no_gap(self):
        contact = self.watch([self.answer(), None, None])
        self.assertEqual(contact["asked_at"], "2026-12-31T12:09:30Z")
        self.assertEqual(contact["answered_at"], "2026-12-31T12:07:30Z")
        self.assertEqual((contact["boot_id"], contact["battery"], contact["mains"]), (self.BOOT, 61, True))
        self.mod = load_module()
        contact = self.watch([self.answer(self.OTHER)], start=self.START + 180)
        self.assertIsNone(contact["last_gap"])

    def test_the_file_is_gone_on_from_and_a_stopped_guard_is_no_absence(self):
        self.watch([self.answer()] + [None] * 9 + [self.answer()])
        gap = self.contact()["last_gap"]
        self.assertEqual(gap["to"], "2026-12-31T12:17:30Z")
        # Started again within the bound: the same watch goes on.
        self.mod = load_module()
        contact = self.watch([self.answer()], start=self.START + 660)
        self.assertEqual((contact["watching_since"], contact["last_gap"]), ("2026-12-31T12:07:30Z", gap))
        # Stopped for an hour: nobody asked, so the PC is not called away, and the watch begins anew.
        self.mod = load_module()
        contact = self.watch([self.answer()], start=self.START + 4260)
        self.assertEqual((contact["watching_since"], contact["last_gap"]), ("2026-12-31T13:18:30Z", gap))
        # A silence that began unwatched is counted from the first question.
        self.mod = load_module()
        contact = self.watch([None] * 10 + [self.answer()], start=self.START + 8000)
        self.assertEqual(contact["last_gap"]["from"], contact["watching_since"])

    def test_a_missing_or_broken_file_is_a_fresh_start(self):
        for text in ("{", "[]", "[" * 16000, '{"asked_at": 5, "answered_at": [], "last_gap": "x"}'):
            with self.subTest(text=text[:60]):
                self.state_dir.mkdir(parents=True, exist_ok=True)
                (self.state_dir / "contact.json").write_text(text, encoding="utf-8")
                self.mod = load_module()
                contact = self.watch([self.answer()])
                self.assertEqual(contact["watching_since"], "2026-12-31T12:07:30Z")
                self.assertIsNone(contact["last_gap"])

    def test_a_file_too_deep_for_the_reader_is_replaced(self):
        # Python 3.12, which runs the guard, answers such a file with RecursionError; 3.14 reads it or refuses it.
        self.state_dir.mkdir(parents=True)
        (self.state_dir / "contact.json").write_text("[" * 16000, encoding="utf-8")
        with mock.patch.object(self.mod.json, "loads", side_effect=RecursionError):
            self.assertEqual(self.mod.heard((1, 61, 30, 50, 0)), (1, 61, 30, 50, 0))
        self.assertEqual(self.contact()["battery"], 61)
        self.assertEqual(self.out.getvalue(), "")

    def test_a_failure_to_write_is_said_once_and_changes_no_reading(self):
        with mock.patch.object(self.mod, "write_whole", side_effect=OSError("disk")):
            for reading in ((1, 61, 30, 50, 0), None, (0, 9, 1, 10, 1)):
                self.assertEqual(self.mod.heard(reading), reading)
        self.assertEqual(self.out.getvalue().count("contact not written: OSError"), 1)
        with mock.patch.object(self.mod, "write_whole", side_effect=OSError("disk")), \
                mock.patch.object(self.mod, "say", side_effect=OSError("disk")):
            self.mod._contact_failed = False
            self.assertEqual(self.mod.heard((1, 61, 30, 50, 0)), (1, 61, 30, 50, 0))

    def test_the_sixth_line_is_a_boot_id_or_nothing(self):
        def read(text):
            done = subprocess.CompletedProcess([], 0, text, "")
            with mock.patch.object(self.mod.subprocess, "run", return_value=done):
                return self.mod.read_battery(), self.mod._boot_id

        five = (1, 61, 30, 50, 0)
        self.assertEqual(read(self.answer()), (five, self.BOOT))
        self.assertEqual(read(self.answer(None)), (five, None))
        # As before, an answer with more than the five numbers is none.
        self.assertEqual(read(self.answer("7")), (None, None))
        # The command succeeds without a boot id and fails without a number.
        command = self.mod.READ_CMD
        for battery, boot, lines in ((True, True, 6), (True, False, 5), (False, True, None)):
            with self.subTest(battery=battery, boot=boot):
                files = self.tmp / f"{battery}-{boot}"
                files.mkdir()
                text = command
                for name in re.findall(r"/(?:sys|proc)/\S+", command):
                    there = boot if name.startswith("/proc/") else battery
                    copy = files / name.replace("/", "_")
                    if there:
                        copy.write_text(f"{self.BOOT}\n" if name.startswith("/proc/") else "1\n", encoding="utf-8")
                    text = text.replace(name, str(copy))
                done = subprocess.run(["sh", "-c", text], capture_output=True, text=True, timeout=20)
                self.assertEqual(done.returncode == 0, lines is not None)
                if lines is not None:
                    self.assertEqual(len(done.stdout.split()), lines)

    def test_the_verb_check_writes_no_file(self):
        done = subprocess.CompletedProcess([], 0, self.answer(), "")
        with mock.patch.object(self.mod.subprocess, "run", return_value=done), \
                mock.patch.object(self.mod, "hold", return_value=(0, "ok")):
            self.assertEqual(self.mod.main(["check"]), 0)
        self.assertFalse(self.state_dir.exists())


if __name__ == "__main__":
    unittest.main()
