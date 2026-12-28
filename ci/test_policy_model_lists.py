"""Tests of ci/check-policy-model-lists.py on scratch files and scratch repositories: an unchanged guarded member passes,
a changed owner list needs an owner request, a changed qualification list an eval run too, and the --git form of ./check
reads its citations from the commit messages and the added lines.

Run: python3 -I -B -m unittest discover -s ci -p test_policy_model_lists.py
"""
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "ci" / "check-policy-model-lists.py"
GIT = ["git", "-c", "user.name=t", "-c", "user.email=t@e", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"]
SOURCE = "host/etc/agent-platform/policy.json"
REQUEST = "act-rq-0123456789abcdef0123456789abcdef"
EVAL_RUN = "act-evolve-1-2"


def policy(**members):
    p = {
        "models": {"allowed": ["opus", "sonnet"], "never": ["muse-*"]},
        "accounts": {"claude": ["/root/.claude"]},
        "quota": {"slice": "agents.slice"},
    }
    p.update(members)
    return p


def environment():
    env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "GITHUB_"))}
    env.update(GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
    return env


class Files(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="policy-model-lists-test."))
        self.addCleanup(shutil.rmtree, self.root, True)

    def run_guard(self, base, head, *words, text=False):
        b, h = self.root / "base.json", self.root / "head.json"
        b.write_text(base if text else json.dumps(base, indent=2))
        h.write_text(head if text else json.dumps(head))
        p = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "--base", str(b), "--head", str(h), *words],
            capture_output=True,
            text=True,
            env=environment(),
        )
        out = json.loads(p.stdout) if p.returncode == 0 else json.loads(p.stderr)
        return p.returncode, out

    # spec: specs/ap/policy.md#R26
    def test_unchanged_members_pass_whatever_else_changed(self):
        base = policy(routing={"map": {"default": {"small": {"implementer": ["claude", "opus"]}}}, "large_lines": 1})
        head = json.loads(json.dumps(base))
        head["quota"] = {"slice": "other.slice"}
        head["work"] = {"slots": 4}
        head["routing"]["large_lines"] = 400
        head["models"] = {"never": ["muse-*"], "allowed": ["opus", "sonnet"]}  # another order, the same JSON
        rc, out = self.run_guard(base, head)
        self.assertEqual((rc, out["changed"]), (0, []))

    # spec: specs/ap/policy.md#R26
    def test_each_owner_list_needs_an_owner_request(self):
        cases = [
            ("models.allowed", {"models": {"allowed": ["opus"], "never": ["muse-*"]}}),
            ("models.never", {"models": {"allowed": ["opus", "sonnet"], "never": []}}),
            ("routing.map", {"routing": {"map": {}}}),
            ("quota_routing.tiers", {"quota_routing": {"tiers": {"large": []}}}),
            ("reviews.models", {"reviews": {"models": ["opus"]}}),
            ("reviews.rank", {"reviews": {"rank": [["opus"]]}}),
            ("reviews.same_family_pairs", {"reviews": {"same_family_pairs": [["opus", "opus"]]}}),
            ("front_end", {"front_end": {"writers": ["opus"], "paths": ["**/*.css"]}}),
            ("lead_planners", {"lead_planners": {"agy": {"models": ["gemini-4-neon-high"]}}}),
        ]
        for member, change in cases:
            with self.subTest(member=member):
                head = policy(**change)
                rc, out = self.run_guard(policy(), head)
                self.assertEqual(rc, 2)
                self.assertEqual(out["error"]["code"], "model_list_requires_owner_request")
                self.assertEqual(out["error"]["field"], "request")
                self.assertEqual(out["error"]["detail"]["changed"], [member])
                rc, out = self.run_guard(policy(), head, "--request", REQUEST)
                self.assertEqual((rc, out["changed"], out["requests"]), (0, [member], [REQUEST]))

    # spec: specs/ap/policy.md#R26
    def test_lead_planners_extra_members_need_an_owner_request(self):
        base = policy(lead_planners={"agy": {"models": ["gemini-4-neon-high"]}})
        for extra in (
            {"agy": {"models": ["gemini-4-neon-high"]}, "claude": {"models": ["opus"]}},
            {"agy": {"models": ["gemini-4-neon-high"], "extra": 1}},
        ):
            with self.subTest(extra=extra):
                head = policy(lead_planners=extra)
                rc, out = self.run_guard(base, head)
                self.assertEqual(rc, 2)
                self.assertEqual(out["error"]["code"], "model_list_requires_owner_request")
                self.assertEqual(out["error"]["field"], "request")
                self.assertEqual(out["error"]["detail"]["changed"], ["lead_planners"])
                rc, out = self.run_guard(base, head, "--request", REQUEST)
                self.assertEqual((rc, out["changed"], out["requests"]), (0, ["lead_planners"], [REQUEST]))

    # spec: specs/ap/policy.md#R26
    def test_a_qualification_list_needs_an_eval_run_too(self):
        for member, head in [
            ("ontology.qualified", policy(ontology={"qualified": [["claude", "opus"]]})),
            ("ontology.suite", policy(ontology={"suite": "oec-design-briefs"})),
            ("ontology.bar_bps", policy(ontology={"bar_bps": 8000})),
            ("ontology.evidence", policy(ontology={"evidence": []})),
            ("roles.program_lead.models", policy(roles={"program_lead": {"models": [["agy", "sonnet"]]}})),
        ]:
            with self.subTest(member=member):
                rc, out = self.run_guard(policy(), head)
                self.assertEqual((rc, out["error"]["code"]), (2, "model_list_requires_owner_request"))
                rc, out = self.run_guard(policy(), head, "--request", REQUEST)
                self.assertEqual((rc, out["error"]["code"]), (2, "qualification_requires_eval_run"))
                self.assertEqual(out["error"]["field"], "eval_run")
                self.assertEqual(out["error"]["detail"]["changed"], [member])
                rc, out = self.run_guard(policy(), head, "--eval-run", EVAL_RUN, "--request", REQUEST)
                self.assertEqual((rc, out["changed"], out["eval_runs"]), (0, [member], [EVAL_RUN]))
        # A role removed is a change of its models; a role whose models stay is none.
        base = policy(roles={"program_lead": {"models": [["claude", "opus"]], "effort": "low"}, "exception_lead": {}})
        head = policy(roles={"program_lead": {"models": [["claude", "opus"]], "effort": "high"}})
        rc, out = self.run_guard(base, head)
        self.assertEqual((rc, out["changed"]), (0, []))
        head = policy(roles={"exception_lead": {}})
        rc, out = self.run_guard(base, head, "--request", REQUEST)
        self.assertEqual(out["error"]["detail"]["changed"], ["roles.program_lead.models"])

    # spec: specs/ap/policy.md#R26
    def test_forms_refused(self):
        rc, out = self.run_guard("not json", "{}", text=True)
        self.assertEqual((rc, out["error"]["code"], out["error"]["field"]), (2, "policy_invalid", "base"))
        rc, out = self.run_guard("{}", "[]", text=True)
        self.assertEqual((rc, out["error"]["code"], out["error"]["field"]), (2, "policy_invalid", "head"))
        for words in (["--request", "rq-1"], ["--eval-run", "act-"], ["--other", "x"], ["--request"]):
            rc, out = self.run_guard(policy(), policy(), *words)
            self.assertEqual((rc, out["error"]["code"]), (2, "usage"), words)

    # spec: specs/ap/policy.md#R26
    def test_citations(self):
        spec = importlib.util.spec_from_file_location("policy_model_lists", SCRIPT)
        guard = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(guard)
        text = (
            f"Owner request {REQUEST}. Again ({REQUEST}); xact-rq-1 is no citation.\n"
            "eval_run act-evr-1, eval_run: `act-evr-2`. eval_run keys act-evr-3 and record_eval_run act-x-1;\n"
            "eval_runs act-no-1; eval_run key\nact-evr-4."
        )
        self.assertEqual(
            guard.citations(text), ([REQUEST], ["act-evr-1", "act-evr-2", "act-evr-3", "act-evr-4"])
        )


class GitForm(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="policy-model-lists-git."))
        self.addCleanup(shutil.rmtree, self.root, True)
        self.git("init", "-q", "-b", "main")
        self.commit(policy(), "base")
        self.base = self.git("rev-parse", "HEAD").strip()

    def git(self, *words):
        return subprocess.run(GIT + ["-C", str(self.root), *words], capture_output=True, text=True, check=True, env=environment()).stdout

    def commit(self, p, message, extra=None):
        path = self.root / SOURCE
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(p, indent=2) + "\n")
        if extra:
            (self.root / extra[0]).write_text(extra[1])
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)

    def run_git_form(self, *words, env=None):
        e = environment()
        e.update(env or {})
        p = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "--git", *words], capture_output=True, text=True, cwd=self.root, env=e
        )
        out = json.loads(p.stdout) if p.returncode == 0 else json.loads(p.stderr)
        return p.returncode, out

    # spec: specs/ap/policy.md#R27
    def test_without_a_base_nothing_is_compared(self):
        self.commit(policy(models={"allowed": ["opus"], "never": []}), "narrow the models")
        rc, out = self.run_git_form()  # no refs/remotes/origin/main
        self.assertEqual((rc, out["base"]), (0, None))
        rc, out = self.run_git_form(env={"GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "push"})
        self.assertEqual((rc, out["base"]), (0, None))
        rc, out = self.run_git_form("--base-commit", "f" * 40)
        self.assertEqual((rc, out["base"]), (0, None))

    # spec: specs/ap/policy.md#R27
    def test_a_change_of_a_guarded_list_needs_its_citations(self):
        self.commit(policy(models={"allowed": ["opus"], "never": []}), "narrow the models")
        rc, out = self.run_git_form("--base-commit", self.base)
        self.assertEqual((rc, out["error"]["code"]), (2, "model_list_requires_owner_request"))
        self.git("update-ref", "refs/remotes/origin/main", self.base)
        rc, out = self.run_git_form()
        self.assertEqual((rc, out["error"]["code"]), (2, "model_list_requires_owner_request"))
        self.commit(policy(models={"allowed": ["opus"], "never": []}, x=1), f"cite the owner request {REQUEST}")
        rc, out = self.run_git_form()
        self.assertEqual((rc, out["base"], out["requests"]), (0, self.base, [REQUEST]))
        # The base of a pull request in GitHub Actions comes from the event.
        event = self.root.parent / (self.root.name + ".event.json")
        self.addCleanup(lambda: event.unlink(missing_ok=True))
        event.write_text(json.dumps({"pull_request": {"base": {"sha": self.base}}}))
        rc, out = self.run_git_form(
            env={"GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "pull_request", "GITHUB_EVENT_PATH": str(event)}
        )
        self.assertEqual((rc, out["base"]), (0, self.base))

    # spec: specs/ap/policy.md#R27
    def test_a_qualification_list_cites_an_eval_run_in_an_added_line(self):
        self.git("update-ref", "refs/remotes/origin/main", self.base)
        qualified = policy(ontology={"qualified": [["claude", "opus"]]})
        self.commit(qualified, f"qualify opus, owner request {REQUEST}")
        rc, out = self.run_git_form()
        self.assertEqual((rc, out["error"]["code"]), (2, "qualification_requires_eval_run"))
        self.commit(qualified, "the record", extra=("QUALIFIED.md", f"eval_run {EVAL_RUN}\n"))
        rc, out = self.run_git_form()
        self.assertEqual((rc, out["changed"], out["eval_runs"]), (0, ["ontology.qualified"], [EVAL_RUN]))

    # spec: specs/ap/policy.md#R27
    def test_lead_planners_change_needs_an_owner_request_in_git(self):
        self.git("update-ref", "refs/remotes/origin/main", self.base)
        added = policy(lead_planners={"agy": {"models": ["gemini-4-neon-high"]}})
        self.commit(added, "admit neon as agy lead planner")
        rc, out = self.run_git_form()
        self.assertEqual((rc, out["error"]["code"]), (2, "model_list_requires_owner_request"))
        self.assertEqual(out["error"]["detail"]["changed"], ["lead_planners"])
        self.commit(added, f"cite the owner request {REQUEST}", extra=("NOTE.md", "ok\n"))
        rc, out = self.run_git_form()
        self.assertEqual((rc, out["base"], out["changed"], out["requests"]), (0, self.base, ["lead_planners"], [REQUEST]))

    # spec: specs/ap/policy.md#R27
    def test_other_changes_of_the_policy_pass(self):
        self.git("update-ref", "refs/remotes/origin/main", self.base)
        self.commit(policy(quota={"slice": "other.slice"}, work={"slots": 2}), "a quota change")
        rc, out = self.run_git_form()
        self.assertEqual((rc, out["changed"]), (0, []))


class Wiring(unittest.TestCase):
    # spec: specs/ap/policy.md#R27
    def test_check_runs_the_guard(self):
        text = (REPO / "check").read_text()
        self.assertIn("python3 -I -B ci/check-policy-model-lists.py --git", text)


if __name__ == "__main__":
    unittest.main()
