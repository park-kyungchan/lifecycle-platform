#!/usr/bin/env python3
"""Isolated unit & fixture tests for fk-compact-hook.sh and fk-sweep.py (Wave 11)."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
HOOK = ROOT / "content" / "skills" / "forest-keeper" / "scripts" / "fk-compact-hook.sh"
SWEEP = ROOT / "content" / "skills" / "forest-keeper" / "scripts" / "fk-sweep.py"


def valid_sweep_payload(**overrides):
    base = {
        "observed_at": "2026-12-20T01:00:00Z",
        "parity": {"ap_sha": "f01af09e", "origin_main": "f01af09e", "installed_matches_main": True},
        "disk_root": {"used_pct": 42.1, "free_gib": 50.0, "wt_dirs": 2},
        "locks": {"build_lock": {"exists": True, "free": True}, "archive_lock": {"exists": False, "free": None}},
        "orch": {"rules_count": 7, "sessions_count": 0, "inbox_depth": 0, "disabled_rules_count": 0, "disabled_rules": []},
        "backlog": {"units_owing_use": 3, "write_set_overlaps": 0},
        "brief": {"active_holds": 5, "open_findings": 13, "services_unhealthy": 0, "write_set_overlaps": 0},
        "herdr_agents": [{"name": "SHOULD_NOT_LEAK"}],
        "adhoc": {"secret_log": "SHOULD_NOT_LEAK"},
        "probe_errors": [],
        "alerts": [],
    }
    base.update(overrides)
    return base


class FkCompactHookTest(unittest.TestCase):
    def setUp(self):
        self.t = Path(tempfile.mkdtemp(prefix="test-fk-compact-"))
        self.addCleanup(shutil.rmtree, self.t, True)
        self.mock_sweep = self.t / "mock-sweep.py"
        self.mock_herdr = self.t / "herdr"
        self.ws_dir = Path("/root/workspace/work/ws-work-consolidation")
        if not self.ws_dir.is_dir():
            self.ws_dir = self.t

    def _write_sweep(self, body: str):
        self.mock_sweep.write_text(body, encoding="utf-8")
        self.mock_sweep.chmod(0o755)

    def _write_herdr(self, agents: list[dict]):
        payload = json.dumps({"result": {"agents": agents}})
        self.mock_herdr.write_text(f"#!/usr/bin/env python3\nprint({payload!r})\n", encoding="utf-8")
        self.mock_herdr.chmod(0o755)

    def _run_hook(self, *, args=(), stdin_data=None, env_extra=None):
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "FK_SWEEP_BIN": str(self.mock_sweep),
            "HERDR_BIN": str(self.mock_herdr),
        }
        if env_extra:
            env.update(env_extra)
        return subprocess.run(
            ["sh", str(HOOK), *args],
            input=stdin_data,
            env=env,
            capture_output=True,
            text=True,
            timeout=10,
        )

    def _compact_payload(self, cwd="/root/workspace/work/ws-work-consolidation", **extra):
        obj = {"hook_event_name": "SessionStart", "source": "compact", "cwd": cwd}
        obj.update(extra)
        return json.dumps(obj)

    def test_session_gate_blocks_academy_cwd(self):
        self._write_sweep(f"import json; print(json.dumps({valid_sweep_payload()!r}))")
        r = self._run_hook(
            stdin_data=self._compact_payload(cwd="/root/workspace/work/edu-lessons"),
            env_extra={"AP_FK_SESSION": "1", "AP_FK_ROLE": "forest-keeper"},
        )
        self.assertEqual((r.returncode, r.stdout), (0, ""))

    def test_session_gate_blocks_session_b_in_ws_work_consolidation(self):
        self._write_sweep(f"import json; print(json.dumps({valid_sweep_payload()!r}))")
        self._write_herdr([{"pane_id": "p1", "name": "lead", "cwd": "/root/workspace/work/ws-work-consolidation"}])
        r1 = self._run_hook(
            stdin_data=self._compact_payload(),
            env_extra={"HERDR_ENV": "1", "HERDR_PANE_ID": "p1"},
        )
        self.assertEqual((r1.returncode, r1.stdout), (0, ""))
        r2 = self._run_hook(
            stdin_data=self._compact_payload(),
            env_extra={"AP_FK_SESSION": "1", "AP_FK_ROLE": "lead"},
        )
        self.assertEqual((r2.returncode, r2.stdout), (0, ""))

    def test_session_gate_blocks_ordinary_shell_in_ws_work_consolidation(self):
        self._write_sweep(f"import json; print(json.dumps({valid_sweep_payload()!r}))")
        r = self._run_hook(stdin_data=self._compact_payload())
        self.assertEqual((r.returncode, r.stdout), (0, ""))

    def test_session_gate_blocks_herdr_cwd_mismatch_and_missing_cwd(self):
        self._write_sweep(f"import json; print(json.dumps({valid_sweep_payload()!r}))")
        self._write_herdr([{"pane_id": "p1", "name": "forest-keeper", "cwd": "/root/workspace/work/ws-other"}])
        r1 = self._run_hook(
            stdin_data=self._compact_payload(),
            env_extra={"HERDR_ENV": "1", "HERDR_PANE_ID": "p1"},
        )
        self.assertEqual((r1.returncode, r1.stdout), (0, ""))
        r2 = self._run_hook(
            stdin_data=json.dumps({"hook_event_name": "SessionStart", "source": "compact"}),
            env_extra={"AP_FK_SESSION": "1", "AP_FK_ROLE": "forest-keeper"},
        )
        self.assertEqual((r2.returncode, r2.stdout), (0, ""))

    def test_session_gate_blocks_plan_subagent_any_adhoc_role_and_non_compact(self):
        self._write_sweep(f"import json; print(json.dumps({valid_sweep_payload()!r}))")
        base_env = {"AP_FK_SESSION": "1", "AP_FK_ROLE": "forest-keeper"}
        for payload, extra_env in [
            (self._compact_payload(permission_mode="plan"), base_env),
            (self._compact_payload(permission_mode=123), base_env),
            (self._compact_payload(agent_id="sub-1"), base_env),
            (self._compact_payload(), dict(base_env, AP_ADHOC_ROLE="review")),
            (self._compact_payload(), dict(base_env, AP_ADHOC_ROLE="design")),
            (self._compact_payload(cwd="/tmp"), base_env),
            (self._compact_payload(source="startup"), base_env),
        ]:
            r = self._run_hook(stdin_data=payload, env_extra=extra_env)
            self.assertEqual((r.returncode, r.stdout), (0, ""), f"failed for {payload} / {extra_env}")

    def test_session_gate_allows_verified_herdr_fk_and_projects_safe_fields(self):
        if not Path("/root/workspace/work/ws-work-consolidation").is_dir():
            self.skipTest("host ws-work-consolidation absent")
        self._write_sweep(
            "import json, sys\n"
            "sys.stderr.write('STDERR_SECRET_MUST_NOT_LEAK\\n')\n"
            f"print(json.dumps({valid_sweep_payload()!r}))\n"
        )
        self._write_herdr([{"pane_id": "p-fk", "name": "forest-keeper", "cwd": "/root/workspace/work/ws-work-consolidation"}])
        r = self._run_hook(
            stdin_data=self._compact_payload(),
            env_extra={"HERDR_ENV": "1", "HERDR_PANE_ID": "p-fk"},
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertLessEqual(len(r.stdout.encode("utf-8")), 4096)
        self.assertNotIn("SHOULD_NOT_LEAK", r.stdout)
        self.assertNotIn("STDERR_SECRET_MUST_NOT_LEAK", r.stdout)
        out = json.loads(r.stdout)
        self.assertEqual(out["hook_status"], "ok")
        self.assertEqual(out["brief"]["owing_use"], 3)  # mapped from backlog.units_owing_use (W11-R4-S7)
        self.assertEqual(out["brief"]["overlaps"], 0)

    def test_session_gate_allows_explicit_session_a_env_role_in_ws_dir(self):
        if not Path("/root/workspace/work/ws-work-consolidation").is_dir():
            self.skipTest("host ws-work-consolidation absent")
        self._write_sweep(f"import json; print(json.dumps({valid_sweep_payload()!r}))")
        r = self._run_hook(
            stdin_data=self._compact_payload(),
            env_extra={"AP_FK_SESSION": "1", "AP_FK_ROLE": "forest-keeper"},
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout)["hook_status"], "ok")
        # UTF-16 encoded hook JSON MUST be rejected silently (0 B stdout).
        utf16_env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "FK_SWEEP_BIN": str(self.mock_sweep),
            "HERDR_BIN": str(self.mock_herdr),
            "AP_FK_SESSION": "1",
            "AP_FK_ROLE": "forest-keeper",
        }
        r16 = subprocess.run(
            ["sh", str(HOOK)],
            input=self._compact_payload().encode("utf-16"),
            env=utf16_env,
            capture_output=True,
            timeout=10,
        )
        self.assertEqual((r16.returncode, r16.stdout), (0, b""))

    def test_strict_passes_strict_flag_and_fails_on_probe_errors_with_exit_0(self):
        payload = valid_sweep_payload(
            probe_errors=[{"probe": "orch", "code": "bad_rules_schema", "detail": "raw"}],
            alerts=[{"severity": "high", "code": "probe_failed", "detail": "raw"}],
        )
        self._write_sweep(
            "import json, sys\n"
            "assert '--strict' in sys.argv\n"
            f"print(json.dumps({payload!r}))\n"
        )
        r = self._run_hook(args=["--strict"])
        self.assertEqual(r.returncode, 1)
        out = json.loads(r.stdout)
        self.assertEqual(out["hook_status"], "degraded")

    def test_empty_object_or_missing_required_keys_with_exit_0_invalid_json(self):
        for bad in [{}, {"observed_at": "2026-12-20T00:00:00Z"}, valid_sweep_payload(alerts="not-a-list")]:
            self._write_sweep(f"import json; print(json.dumps({bad!r}))")
            r_strict = self._run_hook(args=["--strict"])
            self.assertEqual(r_strict.returncode, 1)
            self.assertEqual(json.loads(r_strict.stdout)["hook_status"], "invalid_json")
            if Path("/root/workspace/work/ws-work-consolidation").is_dir():
                r_hook = self._run_hook(
                    stdin_data=self._compact_payload(),
                    env_extra={"AP_FK_SESSION": "1", "AP_FK_ROLE": "forest-keeper"},
                )
                self.assertEqual(r_hook.returncode, 0)
                self.assertEqual(json.loads(r_hook.stdout)["hook_status"], "invalid_json")

    def test_malformed_json_with_exit_0_never_ok(self):
        self._write_sweep("print('not-json{')\n")
        r = self._run_hook(args=["--strict"])
        self.assertEqual(r.returncode, 1)
        self.assertEqual(json.loads(r.stdout)["hook_status"], "invalid_json")

    def test_array_reduction_succeeds_without_emergency_envelope(self):
        alerts = [{"severity": "low" if i > 5 else "high", "code": f"한글_alert_{i}", "detail": {"nested": "x" * 200}} for i in range(250)]
        self._write_sweep(f"import json; print(json.dumps({valid_sweep_payload(alerts=alerts)!r}, ensure_ascii=False))")
        for cap in (4096, 768):
            r = self._run_hook(args=["--strict"], env_extra={"FK_COMPACT_MAX_BYTES": str(cap)})
            raw = r.stdout.encode("utf-8")
            self.assertLessEqual(len(raw), cap)
            out = json.loads(raw.decode("utf-8"))
            self.assertTrue(out["truncated"])
            self.assertFalse(out["critical_overflow"])
            self.assertGreater(out["omitted_alerts_count"], 0)

    def test_terminal_emergency_envelope_activates_when_step2_still_exceeds_cap(self):
        # Huge integer values force even the empty-array envelope beyond 512 B? Use huge counters inside brief/orch.
        big_int = int("9" * 250)
        payload = valid_sweep_payload(
            brief={"active_holds": big_int, "open_findings": big_int, "services_unhealthy": 0, "write_set_overlaps": big_int},
            backlog={"units_owing_use": big_int, "write_set_overlaps": big_int},
        )
        self._write_sweep(f"import json; print(json.dumps({payload!r}))")
        r = self._run_hook(args=["--strict"], env_extra={"FK_COMPACT_MAX_BYTES": "512"})
        raw = r.stdout.encode("utf-8")
        self.assertLessEqual(len(raw), 384)
        out = json.loads(raw.decode("utf-8"))
        self.assertTrue(out["critical_overflow"])
        self.assertTrue(out["truncated"])
        self.assertEqual(out["action"], "run_fk_sweep_manually")
        self.assertEqual(out["hook_status"], "degraded")
        self.assertEqual(r.returncode, 1)  # W11-R4-S7: terminal degraded output must exit nonzero in strict mode

    def test_timeout_sigterm_and_sigkill_exit_137(self):
        self._write_sweep("import time; time.sleep(10)\n")
        r1 = self._run_hook(args=["--strict"], env_extra={"FK_COMPACT_TIMEOUT_S": "1"})
        self.assertEqual(r1.returncode, 1)
        self.assertEqual(json.loads(r1.stdout)["hook_status"], "timeout")

        self._write_sweep("import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(10)\n")
        r2 = self._run_hook(args=["--strict"], env_extra={"FK_COMPACT_TIMEOUT_S": "1"})
        self.assertEqual(r2.returncode, 1)
        o2 = json.loads(r2.stdout)
        self.assertEqual((o2["hook_status"], o2["sweep_rc"]), ("killed", 137))

    def test_env_override_clamping_and_in_process_stdout_stderr_overflow(self):
        self._write_sweep("import sys; sys.stdout.write('x' * 1200000); sys.stdout.flush()\n")
        r1 = self._run_hook(
            args=["--strict"],
            env_extra={"FK_COMPACT_TIMEOUT_S": "999", "FK_COMPACT_MAX_BYTES": "99999"},
        )
        self.assertEqual(r1.returncode, 1)
        self.assertEqual(json.loads(r1.stdout)["hook_status"], "capture_overflow")

        self._write_sweep("import sys; sys.stderr.write('e' * 4500000); sys.stderr.flush()\n")
        r2 = self._run_hook(args=["--strict"])
        self.assertEqual(r2.returncode, 1)
        self.assertEqual(json.loads(r2.stdout)["hook_status"], "capture_overflow")

    def _load_sweep_mod(self):
        import types
        mod = types.ModuleType("fk_sweep_mod")
        mod.__file__ = str(SWEEP)
        exec(compile(SWEEP.read_text(encoding="utf-8"), str(SWEEP), "exec"), mod.__dict__)
        return mod

    def test_fk_sweep_orch_detects_disabled_paused_and_auto_paused(self):
        mod = self._load_sweep_mod()
        orig = mod._rj
        mod._rj = lambda p, argv, t: ({
            "rules_count": 3,
            "sessions_count": 0,
            "inbox_depth": 0,
            "rules": [
                {"name": "r1", "enabled": False},
                {"name": "r2", "enabled": True, "state": "paused"},
                {"name": "r3", "enabled": True, "state": "auto_paused"},
            ],
        }, None)
        try:
            oc, err = mod.p_orch()
            self.assertIsNone(err)
            self.assertEqual(oc["disabled_rules_count"], 3)
            self.assertEqual(oc["disabled_rules"], ["r1", "r2", "r3"])
        finally:
            mod._rj = orig

    def test_fk_sweep_orch_contradictory_empty_disabled_rules_still_alerts(self):
        mod = self._load_sweep_mod()
        orig = mod._rj
        mod._rj = lambda p, argv, t: ({
            "rules_count": 1,
            "rules": [{"name": "deliver-run-on-merge", "enabled": False}],
            "disabled_rules": [],
        }, None)
        try:
            oc, err = mod.p_orch()
            self.assertIsNone(err)
            self.assertEqual(oc["disabled_rules"], ["deliver-run-on-merge"])
            self.assertEqual(oc["disabled_rules_count"], 1)
        finally:
            mod._rj = orig

    def test_fk_sweep_orch_positive_disabled_count_with_empty_set_fails_closed(self):
        mod = self._load_sweep_mod()
        orig = mod._rj
        bad_payloads = [
            {"rules_count": 1, "rules": [{"name": "ok", "enabled": True}], "disabled_rules": [], "disabled_rules_count": 2},
            {"rules_count": 1},  # absent rules
            {"rules_count": 2, "rules": [{"name": "ok", "enabled": True}]},  # count mismatch
            {"rules_count": 1, "rules": [{"name": "ok", "enabled": "yes"}]},  # non-bool enabled
            {"rules_count": 1, "rules": [{"name": "bad name!", "enabled": True}]},  # unsafe name
            {"rules_count": 1, "rules": [{"name": "ok\n", "enabled": True}]},  # trailing newline rejected by fullmatch
        ]
        try:
            for payload in bad_payloads:
                mod._rj = lambda p, argv, t, _p=payload: (_p, None)
                oc, err = mod.p_orch()
                self.assertEqual(oc, {})
                self.assertIsNotNone(err)
                self.assertEqual((err["probe"], err["code"]), ("orch", "bad_rules_schema"))
        finally:
            mod._rj = orig

    def test_fk_sweep_orch_healthy_rules_passes_strict(self):
        mod = self._load_sweep_mod()
        orig = mod._rj
        mod._rj = lambda p, argv, t: ({
            "rules_count": 2,
            "sessions_count": 1,
            "inbox_depth": 0,
            "rules": [
                {"name": "rule-a", "enabled": True},
                {"name": "rule-b", "enabled": True},
            ],
        }, None)
        try:
            oc, err = mod.p_orch()
            self.assertIsNone(err)
            self.assertEqual((oc["rules_count"], oc["disabled_rules_count"], oc["disabled_rules"]), (2, 0, []))
        finally:
            mod._rj = orig


if __name__ == "__main__":
    unittest.main()
