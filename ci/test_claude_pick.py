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
            "models": {"allowed": ["opus", "haiku"]},
            "accounts": {
                "claude/opus": ["/root/.claude", "/root/.claude-api"],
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

    def test_complexity_routing_excludes_api_key_accounts(self):
        code, out = self.run_pick(self.quota(9.0), "low")
        self.assertEqual((code, out["model"], out["effort"], out["account"]), (0, "haiku", "low", ".claude"))
        code, out = self.run_pick(self.quota(9.0), "medium")
        self.assertEqual((code, out["model"], out["effort"], out["account"]), (0, "opus", "medium", ".claude"))
        code, out = self.run_pick(self.quota(9.0), "design")
        self.assertEqual((code, out["model"], out["effort"], out["account"]), (0, "opus", "high", ".claude"))

    def test_exhausted_at_or_below_two_percent_weekly_floor(self):
        code, out = self.run_pick(self.quota(2.0), "design")
        self.assertEqual((code, out["status"]), (3, "exhausted"))
        code, out = self.run_pick(self.quota(2.1), "design")
        self.assertEqual((code, out["status"]), (0, "ok"))

    def test_refusals(self):
        self.assertEqual(self.run_pick(self.quota(20.0))[1]["code"], "usage")
        self.assertEqual(self.run_pick(self.quota(20.0), "design", "--model", "sonnet")[1]["code"], "usage")
        self.assertEqual(self.run_pick(self.quota(20.0), "design", "--account", ".claude-missing")[1]["code"], "account_unknown")
        code, out = self.run_pick(self.quota(20.0), "design", "--account", ".claude-api")
        self.assertEqual((code, out["code"]), (2, "api_key_account_excluded"))
        code, out = self.run_pick(self.quota(2.0), "design", "--account", ".claude")
        self.assertEqual((code, out["status"]), (3, "exhausted"))
        for bad in ("abc", "-0.1", "nan", "inf", "1.0"):
            code, out = self.run_pick(self.quota(20.0), "design", min_weekly=bad)
            self.assertEqual((code, out["code"]), (2, "invalid_min_weekly"), bad)
        for bad_quota in ([], {"accounts": "oops"}, {"accounts": [1]}, {"accounts": [{"runtime": "claude", "account": "/root/.claude", "windows": "bad"}]}):
            code, out = self.run_pick(bad_quota, "design")
            self.assertEqual((code, out["code"]), (2, "quota_unreadable"), bad_quota)


if __name__ == "__main__":
    unittest.main()
