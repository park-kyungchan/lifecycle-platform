#!/usr/bin/env python3
"""Regression tests for content/skills/forest-keeper/scripts/fk-sweep.py (fail-closed + PG17 quota probe)."""
from __future__ import annotations

from collections import namedtuple
from datetime import datetime, timezone
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
SWEEP_PATH = REPO_ROOT / "content" / "skills" / "forest-keeper" / "scripts" / "fk-sweep.py"
DiskUsage = namedtuple("DiskUsage", ["total", "used", "free"])


def load_sweep():
    spec = importlib.util.spec_from_file_location("fk_sweep", SWEEP_PATH)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def fresh_ts() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def healthy_pg_payload(quota_pools=None):
    ts = fresh_ts()
    if quota_pools is None:
        quota_pools = [
            {"key": "quota-agy", "provider": "agy", "remaining_pct": 81, "reserve_floor_pct": None, "updated_at": ts},
            {"key": "quota-claude", "provider": "claude", "remaining_pct": 9, "reserve_floor_pct": None, "updated_at": ts},
            {"key": "quota-codex", "provider": "codex", "remaining_pct": 0, "reserve_floor_pct": None, "updated_at": ts},
        ]
    return {
        "agent_sessions": 2,
        "automation_rules": 7,
        "open_act_findings": 0,
        "findings_by_state": {"open": 1},
        "open_findings_by_age": {"lt_24h": 1},
        "unrouted_readings": [],
        "quota_pools": quota_pools,
    }


def make_runner(overrides=None):
    overrides = overrides or {}
    calls = []

    def fake_run(argv, timeout=8):
        calls.append(tuple(argv))
        key = " ".join(argv[:3])
        if key in overrides:
            return overrides[key]
        if argv[:3] == ["ap", "status", "--sql-brief"]:
            return 0, json.dumps({"active_holds": 5, "open_findings": 1, "services_unhealthy": 0, "write_set_overlaps": []}), ""
        if argv[:3] == ["ap", "orchestrate", "status"]:
            return 0, json.dumps({"rules_count": 7, "sessions_count": 1, "inbox_depth": 0, "rules": [{"name": f"rule-{i}", "enabled": True} for i in range(7)]}), ""
        if argv[:2] == ["docker", "exec"]:
            return 0, json.dumps(healthy_pg_payload()), ""
        if argv[:2] == ["ont", "fn"]:
            return 0, json.dumps({"answer": []}), ""
        if argv[:2] == ["ap", "--version"]:
            return 0, "ap 88cf74a4", ""
        if argv[0] == "git":
            return 0, "88cf74a4", ""
        if argv[:3] == ["herdr", "agent", "list"]:
            return 0, json.dumps({"result": {"agents": []}}), ""
        raise AssertionError(f"unexpected subprocess argv: {argv!r}")

    return fake_run, calls


class FkSweepTest(unittest.TestCase):
    def setUp(self):
        self.mod = load_sweep()
        self.td = tempfile.TemporaryDirectory(prefix="test-fk-sweep-")
        self.addCleanup(self.td.cleanup)
        root = Path(self.td.name)
        (root / "adhoc").mkdir()
        (root / "ledger").mkdir()
        (root / "work" / "wt").mkdir(parents=True)
        self.mod.ADHOC_DIR = root / "adhoc"
        self.mod.LEDGER_DIR = root / "ledger"
        self.mod.WORK_DIR = root / "work"
        self.mod.FREEZE_PATH = root / "no-freeze.json"

    def _run_main(self, fake_run, argv=None, *, herdr_env="0", lock_res=None, disk=None):
        buf = io.StringIO()
        lock_res = lock_res or {"exists": True, "free": True}
        disk = disk or DiskUsage(total=100 * 1024**3, used=50 * 1024**3, free=50 * 1024**3)
        with (
            mock.patch.object(self.mod, "run", side_effect=fake_run),
            mock.patch.object(self.mod, "check_lock_free", return_value=lock_res),
            mock.patch.object(self.mod.shutil, "disk_usage", return_value=disk),
            mock.patch.dict(os.environ, {"HERDR_ENV": herdr_env}, clear=False),
            mock.patch("sys.stdout", buf),
        ):
            rc = self.mod.main(argv or [])
        return rc, json.loads(buf.getvalue())

    def test_healthy_fast_and_no_live_quota_subprocess(self):
        fake_run, calls = make_runner()
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        self.assertEqual(out["probe_errors"], [])
        self.assertEqual(out["quota_issues"], [])
        self.assertEqual(out["alerts"], [])
        self.assertLess(out["elapsed_ms"], 2000)
        self.assertTrue(out["parity"]["installed_matches_main"])
        self.assertFalse(any(c[:3] == ("ap", "status", "--quota") for c in calls))
        self.assertEqual(len(out["quota_pools"]), 3)

    def test_brief_timeout_nonzero_and_malformed_json_fail_closed(self):
        for rc_in, out_in, err_in in [(-1, "", "Command timed out"), (2, "", "door refused"), (0, "not-json{", "")]:
            with self.subTest(rc_in=rc_in, out_in=out_in):
                fake_run, _ = make_runner({"ap status --sql-brief": (rc_in, out_in, err_in)})
                rc, out = self._run_main(fake_run, ["--strict"])
                self.assertEqual(rc, 1)
                self.assertTrue(any(e["probe"] == "brief" for e in out["probe_errors"]))
                self.assertTrue(any(a["code"] == "probe_failed" for a in out["alerts"]))

    def test_pg_orch_ont_fn_timeouts_fail_closed(self):
        for key, probe in [
            ("docker exec --user", "pg17"),
            ("ap orchestrate status", "orch"),
            ("ont fn sql_units_owing_use", "ont_fn:sql_units_owing_use"),
        ]:
            with self.subTest(probe=probe):
                fake_run, _ = make_runner({key: (-1, "", "timed out")})
                rc, out = self._run_main(fake_run, ["--strict"])
                self.assertEqual(rc, 1)
                self.assertTrue(any(e["probe"] == probe for e in out["probe_errors"]))
                self.assertTrue(any(a["code"] == "probe_failed" for a in out["alerts"]))

    def test_bad_quota_values_and_staleness_fail_closed(self):
        ts = fresh_ts()
        bad_cases = [
            [],
            [{"key": "quota-agy", "provider": "agy", "remaining_pct": -1, "updated_at": ts}],
            [{"key": "quota-agy", "provider": "agy", "remaining_pct": None, "updated_at": ts}],
            [{"key": "quota-agy", "provider": "agy", "remaining_pct": True, "updated_at": ts}],
            [{"key": "quota-agy", "provider": "agy", "remaining_pct": "80", "updated_at": ts}],
            [{"key": "quota-agy", "provider": "agy", "remaining_pct": 105, "updated_at": ts}],
            [{"key": "quota-agy", "provider": "agy", "remaining_pct": 50, "updated_at": "2020-01-01T00:00:00Z"}],
        ]
        for pools in bad_cases:
            with self.subTest(pools=pools):
                fake_run, _ = make_runner({"docker exec --user": (0, json.dumps(healthy_pg_payload(pools)), "")})
                rc, out = self._run_main(fake_run, ["--strict"])
                self.assertEqual(rc, 1)
                codes = {a["code"] for a in out["alerts"]}
                self.assertIn("quota_probe_unavailable", codes)
                self.assertIn("probe_failed", codes)

    def test_parity_herdr_lock_and_malformed_shapes_fail_closed(self):
        fake_run, _ = make_runner({
            "ap --version": (1, "", "missing ap"),
            "herdr agent list": (0, json.dumps({"result": []}), ""),
        })
        rc, out = self._run_main(fake_run, ["--strict"], herdr_env="1", lock_res={"exists": True, "free": None, "error": "EACCES"})
        self.assertEqual(rc, 1)
        probes = {e["probe"] for e in out["probe_errors"]}
        self.assertIn("parity:ap", probes)
        self.assertIn("herdr", probes)
        self.assertIn("lock:build_lock", probes)
        # Parity probe error yields unknown (None), not false installed_behind_main.
        self.assertIsNone(out["parity"]["installed_matches_main"])
        self.assertNotIn("installed_behind_main", {a["code"] for a in out["alerts"]})

    def test_parity_of_a_source_key_reads_the_deploy_state(self):
        fake_run, _ = make_runner({"ap --version": (0, "ap 0.1.0 " + "5" * 64, "")})
        self.mod.DEPLOY_STATE = Path(self.td.name) / "deploy-state.json"
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 1)
        self.assertIn("parity:ap", {e["probe"] for e in out["probe_errors"]})
        self.assertIsNone(out["parity"]["installed_matches_main"])
        main, other = "88cf74a4" + "0" * 32, "1" * 40
        for state, matches in [("committed", True), ("staging", False)]:
            with self.subTest(state=state):
                self.mod.DEPLOY_STATE.write_text(
                    json.dumps({"state": state, "from_commit": other, "target_commit": main}), encoding="utf-8")
                rc, out = self._run_main(fake_run, ["--strict"])
                self.assertEqual(rc, 0)
                self.assertEqual(out["parity"]["installed_matches_main"], matches)

    def test_freeze_and_ledger_corruption_detected(self):
        self.mod.FREEZE_PATH = Path(self.td.name) / "freeze.json"
        self.mod.FREEZE_PATH.write_text("{bad", encoding="utf-8")
        (self.mod.LEDGER_DIR / "vertex-ledger.jsonl").write_text("{bad\n{\"event\":\"settle\",\"rid\":\"r1\"}\n", encoding="utf-8")
        fake_run, _ = make_runner()
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 1)
        probes = {e["probe"] for e in out["probe_errors"]}
        self.assertIn("freeze", probes)
        self.assertIn("ledger:vertex-ledger.jsonl", probes)

    def test_main_ci_red_alert_fires_only_when_nonempty(self):
        # Empty main_red stays silent.
        empty_pg = healthy_pg_payload()
        empty_pg["main_red"] = []
        fake_run, _ = make_runner({"docker exec --user": (0, json.dumps(empty_pg), "")})
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        self.assertNotIn("main_ci_red", {a["code"] for a in out["alerts"]})
        # Non-empty main_red emits high-severity main_ci_red alert.
        red_rows = [{"key": "watch-checks-abc", "summary": "main red park-kyungchan/lifecycle-platform CI: failure"}]
        red_pg = healthy_pg_payload()
        red_pg["main_red"] = red_rows
        fake_run2, _ = make_runner({"docker exec --user": (0, json.dumps(red_pg), "")})
        rc2, out2 = self._run_main(fake_run2, ["--strict"])
        self.assertEqual(rc2, 0)
        matching = [a for a in out2["alerts"] if a["code"] == "main_ci_red"]
        self.assertEqual(len(matching), 1)
        self.assertEqual(matching[0]["severity"], "high")
        self.assertEqual(matching[0]["detail"], red_rows)

    def test_paused_auto_over_15m_emits_high_alert_and_under_15m_does_not(self):
        from datetime import timedelta

        now = datetime.now(timezone.utc)
        old_ts = (now - timedelta(seconds=1200)).strftime("%Y-%m-%dT%H:%M:%SZ")
        fresh_pa = (now - timedelta(seconds=300)).strftime("%Y-%m-%dT%H:%M:%SZ")
        orch_payload = {
            "rules_count": 3,
            "sessions_count": 1,
            "inbox_depth": 0,
            "rules": [
                {"name": "deliver-run-on-merge", "enabled": False},
                {"name": "unit-used-on-install", "enabled": False},
                {"name": "manual-paused-rule", "enabled": False},
            ],
            "effective_modes": {
                "deliver-run-on-merge": "paused",
                "unit-used-on-install": "muted",
                "manual-paused-rule": "paused",
            },
            "paused_rules": {
                "deliver-run-on-merge": {
                    "rule": "deliver-run-on-merge",
                    "reason": "3x_consecutive:etc_differs",
                    "paused_at": old_ts,
                    "failure_signature": "etc_differs",
                    "consecutive_failures": 3,
                    "manual": False,
                    "mode": "paused",
                },
                "unit-used-on-install": {
                    "rule": "unit-used-on-install",
                    "reason": "fail_rate_24_of_30",
                    "paused_at": fresh_pa,
                    "failure_signature": "busy",
                    "consecutive_failures": 1,
                    "manual": False,
                    "mode": "muted",
                },
                "manual-paused-rule": {
                    "rule": "manual-paused-rule",
                    "reason": "operator_hold",
                    "paused_at": old_ts,
                    "failure_signature": "manual",
                    "consecutive_failures": 0,
                    "manual": True,
                    "mode": "paused",
                },
            },
        }
        fake_run, _ = make_runner({"ap orchestrate status": (0, json.dumps(orch_payload), "")})
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        stale = [a for a in out["alerts"] if a["code"] == "rule_paused_auto_over_15m"]
        self.assertEqual(len(stale), 1)
        self.assertEqual(stale[0]["severity"], "high")
        self.assertEqual(stale[0]["detail"]["rule"], "deliver-run-on-merge")
        # <15m auto-pause and manual pause must NOT trigger rule_paused_auto_over_15m.
        self.assertEqual(len(out["orch"]["paused_auto"]), 2)
        self.assertEqual(len(out["orch"]["paused_auto_over_15m"]), 1)
        self.assertEqual(out["orch"]["effective_modes"]["unit-used-on-install"], "muted")
        self.assertEqual(
            out["orch"]["disabled_rules"],
            ["deliver-run-on-merge", "manual-paused-rule", "unit-used-on-install"],
        )

    def test_owing_use_cutoff_split_surfaced_from_orchestrate_status(self):
        orch_payload = {
            "rules_count": 1,
            "sessions_count": 0,
            "inbox_depth": 0,
            "rules": [{"name": "rule-0", "enabled": True}],
            "effective_modes": {"rule-0": "active"},
            "owing_use": {
                "total": 10,
                "typed_use_check_pending": 2,
                "typed_use_check_units": ["u-t1", "u-t2"],
                "manual_use_text_owing": 8,
                "manual_use_text_units": [],
                "manual_legacy_grandfathered": 5,
                "manual_legacy_grandfathered_units": [],
                "manual_post_cutoff_owing": 3,
                "manual_post_cutoff_units": ["u-p1", "u-p2", "u-p3"],
                "actionable_owing_use": 5,
                "legacy_manual_cutoff": "2026-12-21T00:00:00Z",
                "truncated": False,
            },
        }
        fake_run, _ = make_runner({"ap orchestrate status": (0, json.dumps(orch_payload), "")})
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        self.assertEqual(out["backlog"]["actionable_owing_use"], 5)
        self.assertEqual(out["backlog"]["manual_legacy_grandfathered"], 5)
        self.assertEqual(out["backlog"]["manual_post_cutoff_owing"], 3)
        self.assertEqual(
            out["backlog"]["owing_use_summary"]["legacy_manual_cutoff"],
            "2026-12-21T00:00:00Z",
        )

    def test_owing_unit_names_appear_once_and_only_for_actionable_units(self):
        orch_payload = {
            "rules_count": 1,
            "rules": [{"name": "rule-0", "enabled": True}],
            "owing_use": {
                "typed_use_check_units": ["u-typed"],
                "manual_use_text_units": ["u-legacy", "u-new"],
                "manual_legacy_grandfathered_units": ["u-legacy"],
                "manual_post_cutoff_units": ["u-new"],
                "actionable_owing_use": 2,
            },
        }
        fake_run, _ = make_runner({"ap orchestrate status": (0, json.dumps(orch_payload), "")})
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        text = json.dumps(out)
        self.assertEqual(text.count('"u-typed"'), 1)
        self.assertEqual(text.count('"u-new"'), 1)
        self.assertNotIn("u-legacy", text)
        self.assertEqual(out["backlog"]["owing_use_summary"]["actionable_units"], ["u-typed", "u-new"])

    def test_report_stays_under_the_limit_and_says_what_it_left_out(self):
        pg = healthy_pg_payload()
        pg["active_units"] = [
            {"key": f"u-{i:02d}", "intent": f"i-{i}", "repository": "park-kyungchan/lifecycle-platform",
             "state": "running", "write_set": ["shared/file.py"], "depends_on": []}
            for i in range(30)
        ]
        fake_run, _ = make_runner({"docker exec --user": (0, json.dumps(pg), "")})
        buf = io.StringIO()
        with mock.patch.object(self.mod, "run", side_effect=fake_run), mock.patch("sys.stdout", buf):
            self.mod.main([])
        self.assertLess(len(buf.getvalue().strip().encode()), self.mod.REPORT_LIMIT_BYTES)
        out = json.loads(buf.getvalue())
        self.assertEqual(out["backlog"]["concurrent_write_set_overlaps"], 435)
        self.assertGreater(sum(out["omitted"].values()), 0)
        self.assertIn("concurrent_write_set_overlaps", {a["code"] for a in out["alerts"]})

    def test_a_long_report_keeps_every_probe_error_disabled_rule_and_alert_detail(self):
        pg = healthy_pg_payload()
        pg["active_units"] = [
            {"key": f"u-{i:02d}", "intent": f"i-{i}", "repository": "park-kyungchan/lifecycle-platform",
             "state": "running", "write_set": [f"shared/file-{j}.py" for j in range(8)], "depends_on": []}
            for i in range(30)
        ]
        names = [f"rule-{i:02d}" for i in range(60)]
        orch = {"rules_count": 60, "sessions_count": 1, "inbox_depth": 0,
                "rules": [{"name": name, "enabled": False} for name in names]}
        fake_run, _ = make_runner({
            "docker exec --user": (0, json.dumps(pg), ""),
            "ap orchestrate status": (0, json.dumps(orch), ""),
            "ont fn sql_units_owing_use": (1, "", "down"),
            "ont fn sql_write_set_overlap": (1, "", "down"),
        })
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 1)
        self.assertEqual(len(out["probe_errors"]), 2)
        self.assertEqual(out["orch"]["disabled_rules"], names)
        alerts = {a["code"]: a["detail"] for a in out["alerts"]}
        for code in ("probe_failed", "orchestrate_rules_disabled", "concurrent_write_set_overlaps"):
            self.assertTrue(alerts[code], code)

    def test_rule_name_with_colon_slash_hash_and_length_over_64_accepted(self):
        long_name = "rule:valid-" + ("x" * 80)
        orch_payload = {
            "rules_count": 4,
            "sessions_count": 0,
            "inbox_depth": 0,
            "rules": [
                {"name": "rule:valid", "enabled": True},
                {"name": "rule/valid", "enabled": True},
                {"name": "rule#valid", "enabled": True},
                {"name": long_name, "enabled": False},
            ],
            "effective_modes": {
                "rule:valid": "active",
                "rule/valid": "active",
                "rule#valid": "muted",
                long_name: "paused",
            },
            "paused_rules": {
                long_name: {
                    "rule": long_name,
                    "reason": "operator_hold",
                    "paused_at": fresh_ts(),
                    "failure_signature": "manual",
                    "consecutive_failures": 0,
                    "manual": True,
                    "mode": "paused",
                }
            },
        }
        fake_run, _ = make_runner({"ap orchestrate status": (0, json.dumps(orch_payload), "")})
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        self.assertEqual(out["probe_errors"], [])
        self.assertEqual(out["orch"]["effective_modes"]["rule:valid"], "active")
        self.assertEqual(out["orch"]["effective_modes"]["rule/valid"], "active")
        self.assertEqual(out["orch"]["effective_modes"]["rule#valid"], "muted")
        self.assertEqual(out["orch"]["effective_modes"][long_name], "paused")
        self.assertEqual(out["orch"]["disabled_rules"], ["rule#valid", long_name])

    def test_unbounded_position_51_collision_and_renamed_repos(self):
        # 50 stopped rows + position-51 cross-intent collision must NOT truncate.
        units = [
            {
                "key": f"u-stop-{i:02d}",
                "intent": "i-a",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "stopped",
                "write_set": ["shared/file.py"],
                "depends_on": [],
            }
            for i in range(50)
        ] + [
            {
                "key": "u-pos-51-a",
                "intent": "i-1",
                "repository": "park-kyungchan/agent-platform",
                "state": "draft",
                "write_set": ["crates/ap/**"],
                "depends_on": [],
            },
            {
                "key": "u-pos-51-b",
                "intent": "i-2",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "ready",
                "write_set": ["crates/ap/src/main.rs"],
                "depends_on": [],
            },
            {
                "key": "u-edu-a",
                "intent": "i-3",
                "repository": "park-kyungchan/education-platform",
                "state": "accepted",
                "write_set": ["apps/web/index.ts"],
                "depends_on": [],
            },
            {
                "key": "u-edu-b",
                "intent": "i-4",
                "repository": "park-kyungchan/academy-platform",
                "state": "draft",
                "write_set": ["apps/web/index.ts"],
                "depends_on": [],
            },
            {
                "key": "u-non-hit",
                "intent": "i-5",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "draft",
                "write_set": ["crates/ap-extra/lib.rs"],
                "depends_on": [],
            },
        ]
        pg = healthy_pg_payload()
        pg["active_units"] = units
        fake_run, _ = make_runner({"docker exec --user": (0, json.dumps(pg), "")})
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        pairs = {(r["unit"], r["other_unit"]) for r in out["concurrent_write_set_overlaps"]}
        self.assertEqual(pairs, {("u-pos-51-a", "u-pos-51-b"), ("u-edu-a", "u-edu-b")})
        self.assertEqual(out["planned_dag_overlaps"], [])
        self.assertEqual(out["backlog"]["concurrent_write_set_overlaps"], 2)
        self.assertIn("concurrent_write_set_overlaps", {a["code"] for a in out["alerts"]})

    def test_planned_dag_vs_concurrent_transitive_depends_on(self):
        units = [
            {
                "key": "u-up",
                "intent": "i-a",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "running",
                "write_set": ["scripts/x.py"],
                "depends_on": [],
            },
            {
                "key": "u-mid",
                "intent": "i-a",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "draft",
                "write_set": [],
                "depends_on": [{"native_key": "u-up"}],
            },
            {
                "key": "u-dep-draft",
                "intent": "i-b",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "draft",
                "write_set": ["scripts/x.py"],
                "depends_on": [{"native_key": "u-mid"}],
            },
            {
                "key": "u-dep-ready",
                "intent": "i-c",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "ready",
                "write_set": ["scripts/x.py"],
                "depends_on": ["u-up"],
            },
        ]
        pg = healthy_pg_payload()
        pg["active_units"] = units
        fake_run, _ = make_runner({"docker exec --user": (0, json.dumps(pg), "")})
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        planned_pairs = {(r["unit"], r["other_unit"]) for r in out["planned_dag_overlaps"]}
        conc_pairs = {(r["unit"], r["other_unit"]) for r in out["concurrent_write_set_overlaps"]}
        self.assertIn(("u-dep-draft", "u-up"), planned_pairs)
        self.assertIn(("u-dep-ready", "u-up"), conc_pairs)
        self.assertIn(("u-dep-draft", "u-dep-ready"), conc_pairs)

    def test_accepted_dependent_with_unmerged_upstream_is_planned(self):
        units = [
            {
                "key": "u-up",
                "intent": "i-a",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "running",
                "write_set": ["scripts/y.py"],
                "depends_on": [],
            },
            {
                "key": "u-dep-accepted",
                "intent": "i-b",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "accepted",
                "write_set": ["scripts/y.py"],
                "depends_on": ["u-up"],
            },
        ]
        pg = healthy_pg_payload()
        pg["active_units"] = units
        fake_run, _ = make_runner({"docker exec --user": (0, json.dumps(pg), "")})
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        planned_pairs = {(r["unit"], r["other_unit"]) for r in out["planned_dag_overlaps"]}
        conc_pairs = {(r["unit"], r["other_unit"]) for r in out["concurrent_write_set_overlaps"]}
        self.assertEqual(planned_pairs, {("u-dep-accepted", "u-up")})
        self.assertEqual(conc_pairs, set())
        self.assertEqual(out["planned_dag_overlaps"][0]["reason"], "depends_on")

    def test_deliver_drift_and_quota_window_alerts_and_skill_invariants(self):
        ts = fresh_ts()
        pg = healthy_pg_payload([
            {"key": "quota-codex", "provider": "codex", "remaining_pct": 10, "reserve_floor_pct": 15, "updated_at": ts},
        ])
        pg["deliver_drift"] = [{"key": "watch-delivery-1", "summary": "deliver lag 2h"}]
        fake_run, _ = make_runner({
            "docker exec --user": (0, json.dumps(pg), ""),
            "ap --version": (0, "ap 11111111", ""),
            f"git -C {self.mod.RD}": (0, "22222222", ""),
        })
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        codes = {a["code"] for a in out["alerts"]}
        self.assertIn("deliver_drift_or_lag", codes)
        self.assertIn("quota_window_alert", codes)
        self.assertTrue(out["deliver_drift_or_lag"]["drifted"])
        self.assertEqual(len(out["quota_window_alert"]), 1)

        fk_dir = REPO_ROOT / "content" / "skills" / "forest-keeper"
        for p in fk_dir.rglob("*"):
            if p.is_file():
                self.assertNotIn("--dangerously-skip-permissions", p.read_text(encoding="utf-8"), str(p))

    def test_shared_docs_excluded_matching_overlap_beyond(self):
        policy_path = Path(self.td.name) / "policy.json"
        policy_path.write_text(
            json.dumps(
                {
                    "repositories": {
                        "park-kyungchan/lifecycle-platform": {
                            "shared_docs": ["crates/ap/README.md", "deploy/README.md"],
                        }
                    }
                }
            ),
            encoding="utf-8",
        )
        units = [
            {
                "key": "u-doc-old",
                "intent": "i-1",
                "repository": "park-kyungchan/agent-platform",
                "state": "running",
                "write_set": ["crates/ap/README.md"],
                "depends_on": [],
            },
            {
                "key": "u-doc-new",
                "intent": "i-2",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "ready",
                "write_set": ["crates/ap/README.md"],
                "depends_on": [],
            },
            {
                "key": "u-code-a",
                "intent": "i-3",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "running",
                "write_set": ["crates/ap/README.md", "crates/ap/src/a.rs"],
                "depends_on": [],
            },
            {
                "key": "u-code-b",
                "intent": "i-4",
                "repository": "park-kyungchan/lifecycle-platform",
                "state": "ready",
                "write_set": ["crates/ap/README.md", "crates/ap/**"],
                "depends_on": [],
            },
        ]
        pg = healthy_pg_payload()
        pg["active_units"] = units
        fake_run, _ = make_runner({"docker exec --user": (0, json.dumps(pg), "")})
        with mock.patch.dict(os.environ, {"AP_POLICY_FILE": str(policy_path)}, clear=False):
            rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 0)
        self.assertEqual(out["planned_dag_overlaps"], [])
        # Only u-code-a vs u-code-b on crates/ap/src/a.rs counts; crates/ap/README.md is excluded
        # both against itself (even across renamed repo names) and against crates/ap/**.
        self.assertEqual(len(out["concurrent_write_set_overlaps"]), 1)
        ov = out["concurrent_write_set_overlaps"][0]
        self.assertEqual((ov["unit"], ov["other_unit"]), ("u-code-a", "u-code-b"))
        self.assertEqual(ov["patterns"], ["crates/ap/src/a.rs"])

    def test_orch_disabled_rules_null_returns_bad_rules_schema(self):
        orch_payload = {
            "rules_count": 1,
            "sessions_count": 0,
            "inbox_depth": 0,
            "rules": [{"name": "rule-0", "enabled": True}],
            "disabled_rules": None,
        }
        fake_run, _ = make_runner({"ap orchestrate status": (0, json.dumps(orch_payload), "")})
        rc, out = self._run_main(fake_run, ["--strict"])
        self.assertEqual(rc, 1)
        errs = [e for e in out["probe_errors"] if e["probe"] == "orch"]
        self.assertEqual(len(errs), 1)
        self.assertEqual(errs[0]["code"], "bad_rules_schema")


if __name__ == "__main__":
    unittest.main()
