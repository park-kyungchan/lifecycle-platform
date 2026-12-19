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

    def test_review_only_default_and_allow_non_review_override(self):
        code, out = self.run_pick(self.quota(9.0), "--task", "review")
        self.assertEqual((code, out["model"], out["effort"], out["task"], out["account"]),
                         (0, "opus", "high", "review", ".claude"))
        for non_rev in ("lookup", "check", "design", "arch"):
            code, out = self.run_pick(self.quota(9.0), "--task", non_rev)
            self.assertEqual((code, out["code"]), (2, "review_only_policy"), non_rev)
        for task, model, effort in (
            ("lookup", "haiku", "low"),
            ("check", "opus", "medium"),
            ("review", "opus", "high"),
            ("design", "opus", "high"),
            ("arch", "opus", "xhigh"),
        ):
            extra = () if task == "review" else ("--allow-non-review",)
            code, out = self.run_pick(self.quota(9.0), "--task", task, *extra)
            self.assertEqual((code, out["model"], out["effort"], out["task"], out["account"]),
                             (0, model, effort, task, ".claude"))
        code, out = self.run_pick(self.quota(9.0), "--task", "review", "--effort", "xhigh")
        self.assertEqual((code, out["model"], out["effort"]), (0, "opus", "xhigh"))
        for locked in ("review", "design", "arch"):
            extra = () if locked == "review" else ("--allow-non-review",)
            code, out = self.run_pick(self.quota(9.0), "--task", locked, *extra, "--model", "haiku")
            self.assertEqual((code, out["code"]), (2, "model_not_allowed_for_task"), locked)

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
        code, out = self.run_pick(self.quota(0.9), "--task", "check", "--allow-non-review", min_weekly="0.009")
        self.assertEqual((code, out["status"]), (3, "exhausted"))
        code, out = self.run_pick(self.quota(0.9), "--task", "check", "--allow-non-review", "--account", ".claude", min_weekly="0.009")
        self.assertEqual((code, out["status"]), (3, "exhausted"))

    def test_refusals(self):
        self.assertEqual(self.run_pick(self.quota(20.0))[1]["code"], "usage")
        self.assertEqual(self.run_pick(self.quota(20.0), "--task", "bogus")[1]["code"], "usage")
        self.assertEqual(self.run_pick(self.quota(20.0), "--task", "design", "--allow-non-review", "--model", "sonnet")[1]["code"], "usage")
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
        self.assertEqual((code, out["status"], out["effort"]), (0, "ok", "high"))
        code, out = self.run_pick(self.quota(20.0), "--task", "arch", "--allow-non-review")
        self.assertEqual((code, out["code"]), (2, "model_never_allowed"))
        code, out = self.run_pick(self.quota(20.0), "--task", "review", "--effort", "xhigh")
        self.assertEqual((code, out["code"]), (2, "model_never_allowed"))
        # Runtime-prefixed pattern and fail-closed on malformed models.never.
        for bad_never in (False, "", {}, [123], [""]):
            pol["models"]["never"] = bad_never
            (self.t / "policy.json").write_text(json.dumps(pol))
            code, out = self.run_pick(self.quota(20.0), "--task", "review")
            self.assertEqual((code, out["code"]), (2, "policy_unreadable"), bad_never)
        pol["models"]["never"] = ["claude/opus-xhigh"]
        (self.t / "policy.json").write_text(json.dumps(pol))
        code, out = self.run_pick(self.quota(20.0), "--task", "review", "--effort", "xhigh")
        self.assertEqual((code, out["code"]), (2, "model_never_allowed"))


if __name__ == "__main__":
    unittest.main()
