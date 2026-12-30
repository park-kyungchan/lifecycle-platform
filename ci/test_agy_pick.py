"""Tests of content/skills/agy-print/scripts/agy-pick with a fake agy and a fake policy."""
import json, os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PICK = ROOT / "content" / "skills" / "agy-print" / "scripts" / "agy-pick"


def answer(homes, quota, stale=()):
    """What `ap status --quota` prints for the shares of `quota`: {"tok-a": {"gemini": [weekly, 5h], "other": [...]}, ...}."""
    def windows(pool, weekly, five):
        percent = lambda share: share * 100 if isinstance(share, (int, float)) and 0 <= share <= 1 else None
        out = [{"pool": pool, "window": "weekly", "remaining_percent": percent(weekly),
                "resets_at": "2040-01-02T00:00:00Z", "disabled": False}]
        if five is not None:
            out.append({"pool": pool, "window": "5h", "remaining_percent": percent(five),
                        "resets_at": "2040-01-01T05:00:00Z", "disabled": five == "disabled"})
        return out
    rows = [{"runtime": "claude", "account": "/claude", "status": "live", "read_at": "2039-12-31T00:00:00Z", "windows": []}]
    for name, home in zip("ab", homes):
        q = quota.get("tok-" + name)
        rows.append({"runtime": "agy", "account": home, "reason": "live_quota_unavailable" if name in stale else None,
                     "status": "stale" if name in stale else "live" if q else "unavailable",
                     "read_at": "2039-12-31T00:00:00Z",
                     "windows": windows("Gemini Models", *q["gemini"]) + windows("Claude and GPT models", *q["other"]) if q else []})
    return json.dumps({"accounts": rows})


class AgyPick(unittest.TestCase):
    def setUp(self):
        self.t = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.t, True)
        self.homes = []
        for name in ("a", "b"):
            self.homes.append(str(self.t / "accounts" / name))
        (self.t / "policy.json").write_text(json.dumps({
            "models": {"allowed": [
                "gemini-4-hydrogen-high",
                "gemini-4-carbon-low", "gemini-4-carbon-medium", "gemini-4-carbon-high",
                "gemini-helium-low", "gemini-helium-medium", "gemini-helium-high",
                "claude-opus-5-5-high",
            ]},
            "accounts": {"agy": self.homes}}))

    def run_pick(self, quota, *args, min_weekly=None, min_5h=None, stale=()):
        env = dict(os.environ, AGY_PICK_POLICY=str(self.t / "policy.json"), AGY_PICK_QUOTA=answer(self.homes, quota, stale))
        if min_weekly is not None:
            env["AGY_PICK_MIN_WEEKLY"] = str(min_weekly)
        if min_5h is not None:
            env["AGY_PICK_MIN_5H"] = str(min_5h)
        r = subprocess.run(["python3", "-I", str(PICK), *args], env=env, capture_output=True, text=True)
        return r.returncode, json.loads(r.stdout)

    def _load_mod(self):
        import importlib.machinery, importlib.util
        loader = importlib.machinery.SourceFileLoader("agy_pick_mod", str(PICK))
        spec = importlib.util.spec_from_loader("agy_pick_mod", loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        return mod

    def _call_injected(self, mod, quota, policy, argv):
        import contextlib, io, unittest.mock
        buf = io.StringIO()
        code = 0
        with contextlib.redirect_stdout(buf), unittest.mock.patch.dict(os.environ, AGY_PICK_QUOTA=answer(self.homes, quota)):
            try:
                mod.main(argv, policy=policy)
            except SystemExit as exc:
                code = exc.code if isinstance(exc.code, int) else 1
        return code, json.loads(buf.getvalue())

    def test_picks_the_account_with_quota_in_the_model_group(self):
        code, out = self.run_pick({"tok-a": {"gemini": [0, None], "other": [0.4, 0.9]},
                                   "tok-b": {"gemini": [0.8, 0.2], "other": [0.6, 1]}}, "gemini-helium-medium")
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
                                   "tok-b": {"gemini": [0.1, 0.5], "other": [1, 1]}}, "gemini-helium-medium")
        self.assertEqual(out["account"], "b")

    def test_default_floor_is_zero_and_explicit_floor_enforced(self):
        q_zero = {"tok-a": {"gemini": [0.0, 0.8], "other": [1, 1]},
                  "tok-b": {"gemini": [0.0, 0.8], "other": [1, 1]}}
        code, out = self.run_pick(q_zero, "--task", "bounded")
        self.assertEqual((code, out["status"], out["min_weekly"]), (3, "exhausted", 0.0))
        self.assertNotIn("account", out)
        q_tiny = {"tok-a": {"gemini": [0.001, 0.8], "other": [1, 1]},
                  "tok-b": {"gemini": [0.0, 0.8], "other": [1, 1]}}
        code, out = self.run_pick(q_tiny, "--task", "bounded")
        self.assertEqual((code, out["status"], out["account"], out["min_weekly"]), (0, "ok", "a", 0.0))
        # Explicit env floor and CLI --floor override (auto and forced)
        q = {"tok-a": {"gemini": [0.02, 0.8], "other": [1, 1]},
             "tok-b": {"gemini": [0.01, 0.8], "other": [1, 1]}}
        code, out = self.run_pick(q, "--task", "bounded", min_weekly="0.02")
        self.assertEqual((code, out["status"]), (3, "exhausted"))
        code, out = self.run_pick(q, "--task", "bounded", "--floor", "0.02")
        self.assertEqual((code, out["status"]), (3, "exhausted"))
        code, out = self.run_pick(q, "--task", "bounded", "--floor", "0.02", "--account", "a")
        self.assertEqual((code, out["status"], out["account"]), (3, "exhausted", "a"))
        q_ok = {"tok-a": {"gemini": [0.021, 0.8], "other": [1, 1]},
                "tok-b": {"gemini": [0.01, 0.8], "other": [1, 1]}}
        code, out = self.run_pick(q_ok, "--task", "bounded", "--floor", "0.02")
        self.assertEqual((code, out["status"], out["account"]), (0, "ok", "a"))
        # CLI --floor overrides AGY_PICK_MIN_WEEKLY
        code, out = self.run_pick(q, "--task", "bounded", "--floor", "0.0", min_weekly="0.05")
        self.assertEqual((code, out["status"], out["account"], out["min_weekly"]), (0, "ok", "a", 0.0))

    def test_task_class_routing_separates_family_and_effort(self):
        q = {"tok-a": {"gemini": [0.8, 0.5], "other": [1, 1]}, "tok-b": {"gemini": [0.2, 0.5], "other": [1, 1]}}
        for task, model, family, effort in (
            ("extract", "gemini-helium-low", "helium", "low"),
            ("bounded", "gemini-helium-medium", "helium", "medium"),
            ("debug", "gemini-helium-high", "helium", "high"),
        ):
            code, out = self.run_pick(q, "--task", task)
            self.assertEqual((code, out["model"], out["family"], out["effort"], out["task"], out["account"]),
                             (0, model, family, effort, task, "a"))
        for removed in ("review", "design"):
            code, out = self.run_pick(q, "--task", removed)
            self.assertEqual((code, out["code"]), (2, "usage"), removed)
        code, out = self.run_pick(q, "--task", "debug", "--family", "neon")
        self.assertEqual((code, out["code"]), (2, "model_not_allowed"))
        code, out = self.run_pick(q, "--task", "debug", "--family", "carbon")
        self.assertEqual((code, out["model"], out["family"], out["effort"]),
                         (0, "gemini-4-carbon-high", "carbon", "high"))
        code, out = self.run_pick(q, "--task", "debug", "--family", "helium", "--effort", "medium")
        self.assertEqual((code, out["model"], out["family"], out["effort"]),
                         (0, "gemini-helium-medium", "helium", "medium"))
        # xhigh is parsed as an effort level and gated by policy.json (never silently downgraded)
        code, out = self.run_pick(q, "--task", "debug", "--effort", "xhigh")
        self.assertEqual((code, out["code"], out["detail"]), (2, "model_not_allowed", "gemini-helium-xhigh"))

    def test_agy_pick_family_neon_bounded_and_debug(self):
        mod = self._load_mod()
        pol = {
            "models": {
                "allowed": ["gemini-helium-low", "gemini-helium-medium", "gemini-helium-high",
                            "gemini-4-neon-low", "gemini-4-neon-medium", "gemini-4-neon-high"],
                "never": ["*-contributor", "*-xhigh", "*-max"],
            },
            "accounts": {"agy": self.homes},
        }
        q = {"tok-a": {"gemini": [0.8, 0.5], "other": [1, 1]}, "tok-b": {"gemini": [0.2, 0.5], "other": [1, 1]}}
        for task, model, effort in (
            ("bounded", "gemini-4-neon-medium", "medium"),
            ("debug", "gemini-4-neon-high", "high"),
        ):
            code, out = self._call_injected(mod, q, pol, ["--task", task, "--family", "neon"])
            self.assertEqual((code, out["status"], out["model"], out["family"], out["effort"], out["account"]),
                             (0, "ok", model, "neon", effort, "a"), task)
        # Default TASK_ROUTES stay on helium unless --family neon is passed
        code, out = self._call_injected(mod, q, pol, ["--task", "bounded"])
        self.assertEqual((code, out["model"], out["family"]), (0, "gemini-helium-medium", "helium"))

    def test_agy_pick_rejects_neon_xhigh_and_review_design(self):
        mod = self._load_mod()
        pol = {
            "models": {
                "allowed": ["gemini-4-neon-low", "gemini-4-neon-medium", "gemini-4-neon-high"],
                "never": ["*-contributor", "*-xhigh", "*-max"],
            },
            "accounts": {"agy": self.homes},
        }
        q = {"tok-a": {"gemini": [0.8, 0.5], "other": [1, 1]}, "tok-b": {"gemini": [0.2, 0.5], "other": [1, 1]}}
        for task in ("review", "design"):
            code, out = self._call_injected(mod, q, pol, ["--task", task, "--family", "neon"])
            self.assertEqual((code, out["code"]), (2, "usage"), task)
        code, out = self._call_injected(mod, q, pol, ["--task", "debug", "--family", "neon", "--effort", "xhigh"])
        self.assertEqual((code, out["code"]), (2, "model_never_allowed"))
        self.assertEqual(out["detail"], "gemini-4-neon-xhigh matches *-xhigh")
        code, out = self._call_injected(mod, q, pol, ["--task", "debug", "--family", "neon", "--effort", "max"])
        self.assertEqual((code, out["code"]), (2, "usage"))

    def test_retired_hydrogen_and_refusals(self):
        q = {"tok-a": {"gemini": [1, 1], "other": [1, 1]}, "tok-b": {"gemini": [1, 1], "other": [1, 1]}}
        code, out = self.run_pick(q, "gemini-4-hydrogen-high")
        self.assertEqual((code, out["code"]), (2, "model_retired"))
        self.assertEqual(self.run_pick(q, "gemini-4-neon-high")[1]["code"], "model_not_allowed")
        self.assertEqual(self.run_pick(q, "gemini-9")[1]["code"], "model_not_allowed")
        self.assertEqual(self.run_pick(q, "gemini-helium-medium", "--account", "z")[1]["code"], "account_unknown")
        self.assertEqual(self.run_pick(q)[1]["code"], "usage")
        self.assertEqual(self.run_pick(q, "--task", "bogus")[1]["code"], "usage")
        for bad in ("abc", "-0.1", "nan", "inf", "1.0"):
            code, out = self.run_pick(q, "--task", "bounded", min_weekly=bad)
            self.assertEqual((code, out["code"]), (2, "invalid_min_weekly"), bad)
            code, out = self.run_pick(q, "--task", "bounded", "--floor", bad)
            self.assertEqual((code, out["code"]), (2, "invalid_min_weekly"), bad)

    def test_an_account_without_a_reading_is_the_only_one_marked(self):
        code, out = self.run_pick({"tok-b": {"gemini": [0.5, 0.5], "other": [1, 1]}}, "gemini-helium-medium")
        self.assertEqual(out["account"], "b")
        self.assertEqual(out["accounts"][0]["error"], "agy_usage_unavailable")
        self.assertEqual((out["accounts"][1]["reading"], out["accounts"][1]["read_at"]), ("live", "2039-12-31T00:00:00Z"))

    def test_a_stale_reading_is_taken_only_when_no_live_account_has_room_and_then_it_is_said(self):
        room, less, spent = {"gemini": [0.9, 0.9], "other": [1, 1]}, {"gemini": [0.5, 0.5], "other": [1, 1]}, {"gemini": [0, 1], "other": [1, 1]}
        code, out = self.run_pick({"tok-a": room, "tok-b": less}, "--task", "debug", stale=("a",))
        self.assertEqual((code, out["account"], out["stale"]), (0, "b", False))
        code, out = self.run_pick({"tok-a": room, "tok-b": spent}, "--task", "debug", stale=("a",))
        self.assertEqual((code, out["account"], out["stale"]), (0, "a", True))
        self.assertIn("no live account has room", out["reason"])
        self.assertIn("2039-12-31T00:00:00Z", out["reason"])
        code, out = self.run_pick({"tok-a": spent, "tok-b": spent}, "--task", "debug", stale=("a", "b"))
        self.assertEqual((code, out["status"]), (3, "exhausted"))
        # An account the user names is taken, and its stale reading is said.
        code, out = self.run_pick({"tok-a": room, "tok-b": less}, "--task", "debug", "--account", "a", stale=("a",))
        self.assertEqual((code, out["account"], out["stale"]), (0, "a", True))
        self.assertIn("stale", out["reason"])

    def test_a_disabled_five_hour_window_counts_as_spent_and_a_bad_policy_is_refused(self):
        code, out = self.run_pick({"tok-a": {"gemini": [0.9, "disabled"], "other": [1, 1]},
                                   "tok-b": {"gemini": [0.2, 0.5], "other": [1, 1]}}, "gemini-helium-medium")
        self.assertEqual(out["account"], "b")
        (self.t / "policy.json").write_text("[]")
        self.assertEqual(self.run_pick({}, "gemini-helium-medium")[1]["code"], "policy_unreadable")

    def test_one_call_of_the_shared_reading_serves_both_accounts(self):
        ap = self.t / "ap"
        ap.write_text(f'#!/bin/sh\necho "$@" >> {self.t}/calls\ncat {self.t}/answer\n')
        ap.chmod(0o755)
        full = {"gemini": [1, 1], "other": [1, 1]}
        (self.t / "answer").write_text(answer(self.homes, {"tok-a": full, "tok-b": full}))
        env = dict(os.environ, AGY_PICK_POLICY=str(self.t / "policy.json"), PATH=f"{self.t}:{os.environ['PATH']}")
        run = lambda: subprocess.run(["python3", "-I", str(PICK), "gemini-helium-medium"], env=env, capture_output=True, text=True)
        self.assertEqual(json.loads(run().stdout)["account"], "a")
        self.assertEqual((self.t / "calls").read_text(), "status --quota\n")
        # No answer: no account is picked, and nothing falls back to a read of its own.
        (self.t / "answer").write_text("{")
        r = run()
        self.assertEqual((r.returncode, json.loads(r.stdout)["status"]), (3, "exhausted"))

    def test_models_never_globs_enforced(self):
        pol = {
            "models": {
                "allowed": ["gemini-helium-high", "gemini-helium-xhigh", "gemini-4-carbon-contributor"],
                "never": ["*-contributor", "*-xhigh"],
            },
            "accounts": {"agy": self.homes},
        }
        (self.t / "policy.json").write_text(json.dumps(pol))
        q = {"tok-a": {"gemini": [0.8, 0.8], "other": [1, 1]}, "tok-b": {"gemini": [0.2, 0.2], "other": [1, 1]}}
        code, out = self.run_pick(q, "--task", "debug")
        self.assertEqual((code, out["status"], out["model"]), (0, "ok", "gemini-helium-high"))
        for bad in ("gemini-helium-xhigh", "gemini-4-carbon-contributor"):
            code, out = self.run_pick(q, bad)
            self.assertEqual((code, out["code"]), (2, "model_never_allowed"), bad)
        code, out = self.run_pick(q, "--task", "debug", "--effort", "xhigh")
        self.assertEqual((code, out["code"]), (2, "model_never_allowed"))
        pol["models"]["never"] = ["agy/gemini-helium-xhigh"]
        (self.t / "policy.json").write_text(json.dumps(pol))
        code, out = self.run_pick(q, "--task", "debug", "--effort", "xhigh")
        self.assertEqual((code, out["code"]), (2, "model_never_allowed"))
        for bad_never in (False, "", {}, [123], [""]):
            pol["models"]["never"] = bad_never
            (self.t / "policy.json").write_text(json.dumps(pol))
            code, out = self.run_pick(q, "--task", "debug")
            self.assertEqual((code, out["code"]), (2, "policy_unreadable"), bad_never)

    def test_capacity_weighted_routing_and_five_hour_floor(self):
        mod = self._load_mod()
        pol = {
            "models": {"allowed": ["gemini-helium-high"]},
            "accounts": {"agy": self.homes},
            "quota_routing": {
                "min_remaining_percent": 15,
                "capacity": {self.homes[0]: 20, self.homes[1]: 1},
            },
        }
        # Raw 0.0177 (1.77%) 5h excluded despite 20x capacity -> picks b
        code, out = self._call_injected(
            mod,
            {"tok-a": {"gemini": [0.727, 0.0177], "other": [1, 1]},
             "tok-b": {"gemini": [0.988, 1.0], "other": [1, 1]}},
            pol, ["--task", "debug"],
        )
        self.assertEqual((code, out["status"], out["account"], out["min_weekly"], out["five_hour_floor"]),
                         (0, "ok", "b", 0.15, 0.05))
        self.assertEqual((out["capacity"], out["capacity_source"]), (1.0, "policy"))
        # Above 5h floor: 0.279 * 20 = 5.58 beats 1.0 * 1 = 1.0 -> picks a
        code, out = self._call_injected(
            mod,
            {"tok-a": {"gemini": [0.279, 0.10], "other": [1, 1]},
             "tok-b": {"gemini": [1.0, 1.0], "other": [1, 1]}},
            pol, ["--task", "debug"],
        )
        self.assertEqual((code, out["status"], out["account"], out["capacity"], out["capacity_source"]),
                         (0, "ok", "a", 20.0, "policy"))
        self.assertAlmostEqual(out["weighted_weekly"], 5.58, places=6)
        self.assertIn("capacity-weighted", out["reason"])
        # Exact weighted tie preserves input order (0.20*5 == 1.0*1 -> picks a)
        tie_pol = dict(pol, quota_routing={"min_remaining_percent": 15, "capacity": {self.homes[0]: 5, self.homes[1]: 1}})
        code, out = self._call_injected(
            mod,
            {"tok-a": {"gemini": [0.20, 0.5], "other": [1, 1]},
             "tok-b": {"gemini": [1.0, 0.5], "other": [1, 1]}},
            tie_pol, ["--task", "debug"],
        )
        self.assertEqual((code, out["account"]), (0, "a"))
        # Missing capacity defaults to 1.0 with capacity_source == "default"
        def_pol = dict(pol, quota_routing={"min_remaining_percent": 15, "capacity": {self.homes[1]: 1}})
        code, out = self._call_injected(
            mod,
            {"tok-a": {"gemini": [0.9, 0.5], "other": [1, 1]},
             "tok-b": {"gemini": [0.5, 0.5], "other": [1, 1]}},
            def_pol, ["--task", "debug"],
        )
        self.assertEqual((code, out["account"], out["capacity"], out["capacity_source"]), (0, "a", 1.0, "default"))
        # Forced --account bypasses weighted ranking
        code, out = self._call_injected(
            mod,
            {"tok-a": {"gemini": [0.8, 0.8], "other": [1, 1]},
             "tok-b": {"gemini": [0.5, 0.8], "other": [1, 1]}},
            pol, ["--task", "debug", "--account", "b"],
        )
        self.assertEqual((code, out["account"], out["reason"]), (0, "b", "named by the user"))
        # weekly=None is ineligible (no TypeError); five_hour=None is eligible
        code, out = self._call_injected(
            mod,
            {"tok-a": {"gemini": [None, 1.0], "other": [1, 1]},
             "tok-b": {"gemini": [0.5, None], "other": [1, 1]}},
            pol, ["--task", "debug"],
        )
        self.assertEqual((code, out["status"], out["account"]), (0, "ok", "b"))
        self.assertFalse(out["accounts"][0]["usable"])
        # All exhausted below floors
        code, out = self._call_injected(
            mod,
            {"tok-a": {"gemini": [0.10, 0.8], "other": [1, 1]},
             "tok-b": {"gemini": [0.80, 0.04], "other": [1, 1]}},
            pol, ["--task", "debug"],
        )
        self.assertEqual((code, out["status"]), (3, "exhausted"))

    def test_capacity_and_min_5h_fail_closed(self):
        mod = self._load_mod()
        base_q = {"tok-a": {"gemini": [0.8, 0.8], "other": [1, 1]}, "tok-b": {"gemini": [0.8, 0.8], "other": [1, 1]}}
        base_pol = {"models": {"allowed": ["gemini-helium-high"]}, "accounts": {"agy": self.homes}}
        for bad_qr in ([], "bad", 123, True, None):
            code, out = self._call_injected(mod, base_q, dict(base_pol, quota_routing=bad_qr), ["--task", "debug"])
            self.assertEqual((code, out["code"]), (2, "policy_unreadable"), bad_qr)
        for bad_cap in ([], "bad", 123, True, None):
            code, out = self._call_injected(mod, base_q, dict(base_pol, quota_routing={"capacity": bad_cap}), ["--task", "debug"])
            self.assertEqual((code, out["code"]), (2, "policy_unreadable"), bad_cap)
        for bad_v in (True, False, 0, -2, float("nan"), float("inf"), float("-inf"), "20", None, 10**400):
            pol = dict(base_pol, quota_routing={"capacity": {self.homes[0]: bad_v}})
            code, out = self._call_injected(mod, base_q, pol, ["--task", "debug"])
            self.assertEqual((code, out["code"]), (2, "policy_unreadable"), repr(bad_v))
            self.assertEqual(out["detail"], "invalid_capacity")
        for bad_mrp in (True, -1, 100, float("nan"), float("inf"), "15", None):
            pol = dict(base_pol, quota_routing={"min_remaining_percent": bad_mrp})
            code, out = self._call_injected(mod, base_q, pol, ["--task", "debug"])
            self.assertEqual((code, out["code"]), (2, "policy_unreadable"), repr(bad_mrp))
        # Out-of-range or malformed 5h fraction fails closed (0.0), not None bypass
        code, out = self._call_injected(
            mod,
            {"tok-a": {"gemini": [0.9, 1.5], "other": [1, 1]},
             "tok-b": {"gemini": [0.5, 0.5], "other": [1, 1]}},
            base_pol, ["--task", "debug"],
        )
        self.assertEqual((code, out["account"]), (0, "b"))
        self.assertEqual(out["accounts"][0]["five_hour"], 0.0)
        code, out = self._call_injected(
            mod,
            {"tok-a": {"gemini": [0.9, "bad"], "other": [1, 1]},
             "tok-b": {"gemini": [0.5, 0.5], "other": [1, 1]}},
            base_pol, ["--task", "debug"],
        )
        self.assertEqual((code, out["account"]), (0, "b"))
        self.assertEqual(out["accounts"][0]["five_hour"], 0.0)
        for bad_5h in ("abc", "-0.1", "1.1", "nan", "inf"):
            code, out = self.run_pick(base_q, "--task", "debug", "--min-5h", bad_5h)
            self.assertEqual((code, out["code"]), (2, "invalid_min_5h"), bad_5h)
            code, out = self.run_pick(base_q, "--task", "debug", min_5h=bad_5h)
            self.assertEqual((code, out["code"]), (2, "invalid_min_5h"), bad_5h)
        # Even with --min-5h 0, exhausted (0.0), disabled, or malformed 5h remain ineligible
        for bad_fh in (0.0, "disabled", "bad", 1.5):
            code, out = self.run_pick(
                {"tok-a": {"gemini": [0.9, bad_fh], "other": [1, 1]},
                 "tok-b": {"gemini": [0.5, 0.5], "other": [1, 1]}},
                "--task", "debug", "--min-5h", "0",
            )
            self.assertEqual((code, out["account"]), (0, "b"), repr(bad_fh))


if __name__ == "__main__":
    unittest.main()
