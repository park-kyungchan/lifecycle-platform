"""Tests of content/skills/claude-print/scripts/claude-pick with fake policy and quota JSON."""
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PICK = ROOT / "content" / "skills" / "claude-print" / "scripts" / "claude-pick"


class ClaudePickTest(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.t = Path(self.td.name)
        pol = {
            "models": {"allowed": ["opus", "sonnet", "haiku"]},
            "accounts": {
                "claude/opus": ["/root/.claude", "/root/.claude-api"],
                "claude/sonnet": ["/root/.claude"],
                "claude/haiku": ["/root/.claude"],
            },
            "api_key_accounts": ["/root/.claude-api"],
        }
        (self.t / "policy.json").write_text(json.dumps(pol))

    def tearDown(self):
        self.td.cleanup()

    def run_pick(self, quota, *args, min_weekly=None):
        env = dict(os.environ, CLAUDE_PICK_POLICY=str(self.t / "policy.json"), CLAUDE_PICK_QUOTA=json.dumps(quota))
        if min_weekly is not None:
            env["CLAUDE_PICK_MIN_WEEKLY"] = str(min_weekly)
        r = subprocess.run([sys.executable, str(PICK), *args], env=env, capture_output=True, text=True)
        return r.returncode, json.loads(r.stdout)

    def quota(self, wk_pct, fh_pct=50.0, api_wk=99.0):
        return {
            "accounts": [
                {
                    "runtime": "claude",
                    "account": "/root/.claude",
                    "windows": [
                        {"window": "seven_day", "remaining_percent": wk_pct},
                        {"window": "five_hour", "remaining_percent": fh_pct},
                    ],
                },
                {
                    "runtime": "claude",
                    "account": "/root/.claude-api",
                    "windows": [
                        {"window": "seven_day", "remaining_percent": api_wk},
                        {"window": "five_hour", "remaining_percent": 100.0},
                    ],
                },
            ]
        }

    def test_routes_models_and_efforts(self):
        for task, model, effort in (
            ("lookup", "haiku", "low"),
            ("check", "opus", "medium"),
            ("review", "opus", "medium"),
            ("design", "opus", "high"),
            ("author", "opus", "medium"),
        ):
            code, out = self.run_pick(self.quota(9.0), "--task", task)
            self.assertEqual((code, out["model"], out["effort"], out["task"], out["account"]),
                             (0, model, effort, task, ".claude"))
        for model in ("opus", "sonnet"):
            for effort in ("low", "medium", "high"):
                code, out = self.run_pick(self.quota(9.0), "--task", "author", "--model", model, "--effort", effort)
                self.assertEqual((code, out["model"], out["effort"]), (0, model, effort))
        for locked in ("review", "design", "author"):
            code, out = self.run_pick(self.quota(9.0), "--task", locked, "--model", "haiku")
            self.assertEqual((code, out["code"]), (2, "model_not_allowed_for_task"), locked)
        code, out = self.run_pick(self.quota(9.0), "--task", "review", "--effort", "bogus")
        self.assertEqual((code, out["code"]), (2, "usage"))
        host_policy = ROOT / "host" / "etc" / "agent-platform" / "policy.json"
        env_live = dict(os.environ, CLAUDE_PICK_POLICY=str(host_policy), CLAUDE_PICK_QUOTA=json.dumps(self.quota(9.0)))
        r_xhigh = subprocess.run(
            [sys.executable, str(PICK), "--task", "review", "--effort", "xhigh"],
            env=env_live,
            capture_output=True,
            text=True,
        )
        self.assertEqual((r_xhigh.returncode, json.loads(r_xhigh.stdout)["code"]), (2, "model_never_allowed"))

    def test_default_floor_is_zero_and_explicit_floor_enforced(self):
        code, out = self.run_pick(self.quota(0.0), "--task", "review")
        self.assertEqual((code, out["status"], out["min_weekly"]), (3, "exhausted", 0.0))
        code, out = self.run_pick(self.quota(0.1), "--task", "review")
        self.assertEqual((code, out["status"], out["min_weekly"]), (0, "ok", 0.0))
        # Explicit --floor and env override (auto and forced)
        code, out = self.run_pick(self.quota(2.0), "--task", "review", "--floor", "0.02")
        self.assertEqual((code, out["status"]), (3, "exhausted"))
        code, out = self.run_pick(self.quota(2.0), "--task", "review", "--floor", "0.02", "--account", ".claude")
        self.assertEqual((code, out["status"]), (3, "exhausted"))
        code, out = self.run_pick(self.quota(2.1), "--task", "review", "--floor", "0.02")
        self.assertEqual((code, out["status"]), (0, "ok"))
        # CLI --floor overrides CLAUDE_PICK_MIN_WEEKLY
        code, out = self.run_pick(self.quota(2.0), "--task", "review", "--floor", "0.0", min_weekly="0.05")
        self.assertEqual((code, out["status"], out["min_weekly"]), (0, "ok", 0.0))
        # Regression: decimal precision at custom fractional floor (0.9% == 0.009, not > 0.009)
        code, out = self.run_pick(self.quota(0.9), "--task", "check", min_weekly="0.009")
        self.assertEqual((code, out["status"]), (3, "exhausted"))
        code, out = self.run_pick(self.quota(0.9), "--task", "check", "--account", ".claude", min_weekly="0.009")
        self.assertEqual((code, out["status"]), (3, "exhausted"))

    def test_a_reading_that_is_not_live_is_taken_only_when_no_live_account_has_room_and_then_it_is_said(self):
        pol = json.loads((self.t / "policy.json").read_text())
        pol["accounts"]["claude/opus"] = ["/root/.claude", "/root/.claude-b"]
        (self.t / "policy.json").write_text(json.dumps(pol))
        def rows(first, second):
            return {"accounts": [
                {"runtime": "claude", "account": f"/root/{name}", "status": status, "read_at": "2039-12-31T00:00:00Z",
                 "windows": [{"window": "seven_day", "remaining_percent": left}]}
                for name, (status, left) in ((".claude", first), (".claude-b", second))]}
        code, out = self.run_pick(rows(("stale", 90.0), ("live", 20.0)), "--task", "review")
        self.assertEqual((code, out["account"], out["stale"]), (0, ".claude-b", False))
        for status in ("stale", "observed"):
            code, out = self.run_pick(rows((status, 90.0), ("live", 0.0)), "--task", "review")
            self.assertEqual((code, out["account"], out["stale"]), (0, ".claude", True))
            self.assertIn("no live account has room", out["reason"])
            self.assertIn("2039-12-31T00:00:00Z", out["reason"])

    def test_refusals(self):
        self.assertEqual(self.run_pick(self.quota(20.0))[1]["code"], "usage")
        self.assertEqual(self.run_pick(self.quota(20.0), "--task", "bogus")[1]["code"], "usage")
        self.assertEqual(self.run_pick(self.quota(20.0), "--task", "design", "--model", "fable")[1]["code"], "usage")
        self.assertEqual(self.run_pick(self.quota(20.0), "--task", "review", "--account", ".claude-missing")[1]["code"], "account_unknown")
        for acct in (".claude-api", "/root/.claude-api", "/root/.claude-api/"):
            code, out = self.run_pick(self.quota(20.0), "--task", "review", "--account", acct)
            self.assertEqual((code, out["code"]), (2, "api_key_account_excluded"), acct)
        for bad in ("abc", "-0.1", "nan", "inf", "1.0"):
            code, out = self.run_pick(self.quota(20.0), "--task", "review", min_weekly=bad)
            self.assertEqual((code, out["code"]), (2, "invalid_min_weekly"), bad)
            code, out = self.run_pick(self.quota(20.0), "--task", "review", "--floor", bad)
            self.assertEqual((code, out["code"]), (2, "invalid_min_weekly"), bad)
        for bad_quota in ([], {"accounts": "oops"}, {"accounts": [1]}, {"accounts": [{"runtime": "claude", "account": "/root/.claude", "windows": "bad"}]}):
            code, out = self.run_pick(bad_quota, "--task", "review")
            self.assertEqual((code, out["code"]), (2, "quota_unreadable"), bad_quota)

    def test_models_never_globs_enforced(self):
        pol = {
            "models": {"allowed": ["opus", "haiku"], "never": ["*-contributor", "*-xhigh"]},
            "accounts": {"claude/opus": ["/root/.claude"], "claude/haiku": ["/root/.claude"]},
            "api_key_accounts": [],
        }
        (self.t / "policy.json").write_text(json.dumps(pol))
        code, out = self.run_pick(self.quota(20.0), "--task", "review")
        self.assertEqual((code, out["status"], out["effort"]), (0, "ok", "medium"))
        pol["models"]["never"] = ["*-high"]
        (self.t / "policy.json").write_text(json.dumps(pol))
        code, out = self.run_pick(self.quota(20.0), "--task", "review", "--effort", "high")
        self.assertEqual((code, out["code"]), (2, "model_never_allowed"))
        # Runtime-prefixed pattern and fail-closed on malformed models.never.
        for bad_never in (False, "", {}, [123], [""]):
            pol["models"]["never"] = bad_never
            (self.t / "policy.json").write_text(json.dumps(pol))
            code, out = self.run_pick(self.quota(20.0), "--task", "review")
            self.assertEqual((code, out["code"]), (2, "policy_unreadable"), bad_never)
        pol["models"]["never"] = ["claude/opus-high"]
        (self.t / "policy.json").write_text(json.dumps(pol))
        code, out = self.run_pick(self.quota(20.0), "--task", "review", "--effort", "high")
        self.assertEqual((code, out["code"]), (2, "model_never_allowed"))

    # spec: specs/ap/adhoc-run.md#R4
    def test_claude_pick_refuses_opus_xhigh_and_fixture_max_via_composite_models_never(self):
        # 1) Live host/etc/agent-platform/policy.json refuses xhigh via model_never_allowed and max as usage.
        host_policy = ROOT / "host" / "etc" / "agent-platform" / "policy.json"
        env_live = dict(os.environ, CLAUDE_PICK_POLICY=str(host_policy), CLAUDE_PICK_QUOTA=json.dumps(self.quota(20.0)))
        r_live = subprocess.run(
            [sys.executable, str(PICK), "--task", "design", "--model", "opus", "--effort", "xhigh"],
            env=env_live,
            capture_output=True,
            text=True,
        )
        self.assertEqual((r_live.returncode, json.loads(r_live.stdout)["code"]), (2, "model_never_allowed"))
        r_live_max = subprocess.run(
            [sys.executable, str(PICK), "--task", "design", "--model", "opus", "--effort", "max"],
            env=env_live,
            capture_output=True,
            text=True,
        )
        self.assertEqual((r_live_max.returncode, json.loads(r_live_max.stdout)["code"]), (2, "usage"))

        # 2) Unit-test policy fixture with *-max refuses xhigh via policy and max as usage under every policy.
        pol = {
            "models": {"allowed": ["opus", "sonnet", "haiku"], "never": ["*-contributor", "*-xhigh", "*-max"]},
            "accounts": {"claude/opus": ["/root/.claude"], "claude/sonnet": ["/root/.claude"], "claude/haiku": ["/root/.claude"]},
            "api_key_accounts": [],
        }
        (self.t / "policy.json").write_text(json.dumps(pol))
        code, out = self.run_pick(self.quota(20.0), "--task", "design", "--model", "opus", "--effort", "xhigh")
        self.assertEqual((code, out["code"]), (2, "model_never_allowed"))
        code, out = self.run_pick(self.quota(20.0), "--task", "design", "--model", "opus", "--effort", "max")
        self.assertEqual((code, out["code"]), (2, "usage"))
        for eff in ("low", "medium", "high"):
            code, out = self.run_pick(self.quota(20.0), "--task", "design", "--model", "opus", "--effort", eff)
            self.assertEqual((code, out["status"], out["effort"]), (0, "ok", eff), eff)


if __name__ == "__main__":
    unittest.main()
