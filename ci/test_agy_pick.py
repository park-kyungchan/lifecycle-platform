"""Tests of content/skills/agy-print/scripts/agy-pick with a fake agy and a fake policy."""
import json, os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PICK = ROOT / "content" / "skills" / "agy-print" / "scripts" / "agy-pick"
TOKEN = Path(".gemini") / "antigravity-cli" / "antigravity-oauth-token"

FAKE = """#!/usr/bin/env python3
import json, os, sys
home = os.environ["HOME"]
tok = open(os.path.join(home, ".gemini/antigravity-cli/antigravity-oauth-token")).read().strip()
q = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "quota.json")))[tok]
def g(name, wk, fh):
    b = [{"window": "weekly", "remaining_fraction": wk, "reset_time": "2040-01-02T00:00:00Z"}]
    if fh == "disabled":
        b.append({"window": "5h", "disabled": True})
    else:
        b.append({"window": "5h"} if fh is None else {"window": "5h", "remaining_fraction": fh, "reset_time": "2040-01-01T05:00:00Z"})
    return {"name": name, "buckets": b}
print(json.dumps({"command": {"data": {"groups": [g("Gemini Models", *q["gemini"]), g("Claude and GPT models", *q["other"])]}}}))
"""


class AgyPick(unittest.TestCase):
    def setUp(self):
        self.t = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.t, True)
        self.homes = []
        for name in ("a", "b"):
            h = self.t / "accounts" / name
            (h / TOKEN).parent.mkdir(parents=True)
            (h / TOKEN).write_text("tok-" + name)
            self.homes.append(str(h))
        (self.t / "policy.json").write_text(json.dumps({
            "models": {"allowed": ["gemini-4-neon-low", "gemini-4-neon-medium", "gemini-4-neon-high", "gemini-helium-low", "gemini-helium-medium", "gemini-helium-high", "claude-opus-5-5-high"]},
            "accounts": {"agy": self.homes}}))
        agy = self.t / "agy"
        agy.write_text(FAKE)
        agy.chmod(0o755)

    def run_pick(self, quota, *args):
        (self.t / "quota.json").write_text(json.dumps(quota))
        env = dict(os.environ, AGY_PICK_POLICY=str(self.t / "policy.json"), AGY_PICK_AGY=str(self.t / "agy"),
                   FAKE_QUOTA=str(self.t / "quota.json"))
        r = subprocess.run(["python3", "-I", str(PICK), *args], env=env, capture_output=True, text=True)
        return r.returncode, json.loads(r.stdout)

    def test_picks_the_account_with_quota_in_the_model_group(self):
        code, out = self.run_pick({"tok-a": {"gemini": [0, None], "other": [0.4, 0.9]},
                                   "tok-b": {"gemini": [0.8, 0.2], "other": [0.6, 1]}}, "gemini-4-neon-medium")
        self.assertEqual((code, out["status"], out["account"]), (0, "ok", "b"))
        self.assertEqual(out["group"], "Gemini Models")

    def test_larger_weekly_share_wins_and_ties_go_to_policy_order(self):
        code, out = self.run_pick({"tok-a": {"gemini": [0.5, 0.5], "other": [0.9, 1]},
                                   "tok-b": {"gemini": [0.5, 0.9], "other": [0.6, 1]}}, "claude-opus-5-5-high")
        self.assertEqual(out["account"], "a")
        code, out = self.run_pick({"tok-a": {"gemini": [0.5, 0.5], "other": [0.6, 1]},
                                   "tok-b": {"gemini": [0.5, 0.9], "other": [0.6, 1]}}, "claude-opus-5-5-high")
        self.assertEqual(out["account"], "a")

    def test_a_spent_five_hour_window_makes_an_account_unusable(self):
        code, out = self.run_pick({"tok-a": {"gemini": [0.9, 0], "other": [1, 1]},
                                   "tok-b": {"gemini": [0.1, 0.5], "other": [1, 1]}}, "gemini-4-neon-medium")
        self.assertEqual(out["account"], "b")

    def test_exhausted_runs_nothing(self):
        code, out = self.run_pick({"tok-a": {"gemini": [0, None], "other": [1, 1]},
                                   "tok-b": {"gemini": [0.3, 0], "other": [1, 1]}}, "gemini-4-neon-medium")
        self.assertEqual((code, out["status"]), (3, "exhausted"))
        self.assertNotIn("account", out)

    def test_named_account_is_used_with_a_warning_when_spent(self):
        code, out = self.run_pick({"tok-a": {"gemini": [0, None], "other": [1, 1]},
                                   "tok-b": {"gemini": [0.8, 0.8], "other": [1, 1]}}, "gemini-4-neon-medium", "--account", "a")
        self.assertEqual((code, out["account"], out["reason"]), (0, "a", "named by the user"))
        self.assertIn("warning", out)

    def test_refusals(self):
        q = {"tok-a": {"gemini": [1, 1], "other": [1, 1]}, "tok-b": {"gemini": [1, 1], "other": [1, 1]}}
        self.assertEqual(self.run_pick(q, "gemini-9")[1]["code"], "model_not_allowed")
        self.assertEqual(self.run_pick(q, "gemini-4-neon-medium", "--account", "z")[1]["code"], "account_unknown")
        self.assertEqual(self.run_pick(q)[1]["code"], "usage")

    def test_a_missing_token_marks_only_that_account(self):
        os.unlink(Path(self.homes[0]) / TOKEN)
        code, out = self.run_pick({"tok-b": {"gemini": [0.5, 0.5], "other": [1, 1]}}, "gemini-4-neon-medium")
        self.assertEqual(out["account"], "b")
        self.assertEqual(out["accounts"][0]["error"], "agy_token_missing")

    def test_a_disabled_five_hour_window_counts_as_spent_and_a_bad_policy_is_refused(self):
        code, out = self.run_pick({"tok-a": {"gemini": [0.9, "disabled"], "other": [1, 1]},
                                   "tok-b": {"gemini": [0.2, 0.5], "other": [1, 1]}}, "gemini-4-neon-medium")
        self.assertEqual(out["account"], "b")
        (self.t / "policy.json").write_text("[]")
        self.assertEqual(self.run_pick({}, "gemini-4-neon-medium")[1]["code"], "policy_unreadable")

    def test_the_token_never_reaches_the_answer(self):
        code, out = self.run_pick({"tok-a": {"gemini": [1, 1], "other": [1, 1]},
                                   "tok-b": {"gemini": [1, 1], "other": [1, 1]}}, "gemini-4-neon-medium")
        self.assertNotIn("tok-", json.dumps(out))



    def test_tier_routing_helium_default_and_neon_family(self):
        q = {"tok-a": {"gemini": [0.8, 0.5], "other": [1, 1]}, "tok-b": {"gemini": [0.2, 0.5], "other": [1, 1]}}
        code, out = self.run_pick(q, "--tier", "low")
        self.assertEqual((code, out["model"], out["effort"], out["family"], out["tier"], out["account"]),
                         (0, "gemini-helium-low", "low", "helium", "low", "a"))
        code, out = self.run_pick(q, "--tier", "medium")
        self.assertEqual((code, out["model"], out["effort"], out["family"]),
                         (0, "gemini-helium-medium", "medium", "helium"))
        code, out = self.run_pick(q, "--tier", "high")
        self.assertEqual((code, out["model"], out["effort"], out["family"]),
                         (0, "gemini-helium-high", "high", "helium"))
        code, out = self.run_pick(q, "--tier", "hard", "--family", "neon")
        self.assertEqual((code, out["model"], out["effort"], out["family"]),
                         (0, "gemini-4-neon-high", "high", "neon"))
        self.assertEqual(self.run_pick(q, "--tier", "bogus")[1]["code"], "usage")
        self.assertEqual(self.run_pick(q, "--tier", "low", "--family", "hydrogen")[1]["code"], "usage")

if __name__ == "__main__":
    unittest.main()
