"""Tests of the scope merge-conflict precheck in .github/workflows/rust.yml (specs/ap/ci.md#R10)."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

try:
    import yaml
except ImportError:  # pragma: no cover - optional in bare environments
    yaml = None

REPO = Path(__file__).resolve().parent.parent
WORKFLOW = REPO / ".github" / "workflows" / "rust.yml"


def _load_workflow():
    text = WORKFLOW.read_text(encoding="utf-8")
    if yaml is None:
        raise unittest.SkipTest("PyYAML not installed")
    return text, yaml.safe_load(text)


def _find_step(data, job_name, step_name):
    for step in data["jobs"][job_name]["steps"]:
        if step.get("name") == step_name:
            return step
    raise AssertionError(f"missing step {step_name!r} in job {job_name!r}")


class ScopeConflictPrecheckTest(unittest.TestCase):
    # spec: specs/ap/ci.md#R10
    def test_workflow_structure_permissions_and_no_secrets(self):
        text, data = _load_workflow()
        self.assertEqual(
            data["permissions"],
            {"contents": "read", "checks": "read", "pull-requests": "read", "actions": "read"},
        )
        self.assertIn("concurrency", data)
        self.assertIn("cancel-in-progress", data["concurrency"])
        for needle in ("secrets.", "vars.", "secrets[", "vars["):
            self.assertNotIn(needle, text)

        pr_step = _find_step(data, "scope", "Check whether the pull request has conflicts")
        self.assertEqual(pr_step.get("if"), "github.event_name == 'pull_request'")
        self.assertEqual(pr_step.get("env", {}).get("GH_TOKEN"), "${{ github.token }}")
        self.assertEqual(pr_step.get("env", {}).get("PR_NUMBER"), "${{ github.event.pull_request.number }}")
        self.assertNotIn("${{", pr_step["run"])
        self.assertEqual(pr_step["run"].count("gh api"), 1)

        dispatch_step = _find_step(data, "scope", "Check the head identity of the dispatched run")
        self.assertEqual(dispatch_step.get("if"), "github.event_name == 'workflow_dispatch'")
        self.assertEqual(dispatch_step.get("env", {}).get("GH_TOKEN"), "${{ github.token }}")
        self.assertNotIn("${{", dispatch_step["run"])
        self.assertEqual(dispatch_step["run"].count("gh api"), 1)
        self.assertIn(".head.sha", dispatch_step["run"])
        self.assertIn(".mergeable", dispatch_step["run"])

    # spec: specs/ap/ci.md#R10
    def test_pull_request_conflict_precheck_behavior(self):
        _, data = _load_workflow()
        script = _find_step(data, "scope", "Check whether the pull request has conflicts")["run"]

        with tempfile.TemporaryDirectory(prefix="pr-conflict.") as td:
            root = Path(td)
            (root / "bin").mkdir()
            gh = root / "bin" / "gh"
            gh.write_text(
                '#!/bin/sh\necho "$*" >> "$FAKE_GH_CALLS"\ncase "$FAKE_GH" in\n  fail) exit 1 ;;\n  fail_false) printf "false\\n"; exit 1 ;;\n  *) printf "%s\\n" "$FAKE_GH" ;;\nesac\n',
                encoding="utf-8",
            )
            gh.chmod(0o755)

            def run_case(fake_gh):
                calls = root / "calls"
                calls.unlink(missing_ok=True)
                env = dict(
                    os.environ,
                    PATH=f"{root}/bin:" + os.environ["PATH"],
                    FAKE_GH=fake_gh,
                    FAKE_GH_CALLS=str(calls),
                    GITHUB_REPOSITORY="owner/repo",
                    PR_NUMBER="42",
                )
                r = subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)
                recorded = calls.read_text().splitlines() if calls.exists() else []
                return r, recorded

            r, calls = run_case("false")
            self.assertEqual(r.returncode, 1)
            self.assertIn("merge_conflict@.github/workflows/rust.yml: pull request 42 has conflicts", r.stderr)
            self.assertEqual(calls, ["api repos/owner/repo/pulls/42 --jq .mergeable"])

            for ok_val in ("true", "null", "fail", "fail_false", ""):
                with self.subTest(fake_gh=ok_val):
                    r, calls = run_case(ok_val)
                    self.assertEqual((r.returncode, r.stderr), (0, ""))
                    self.assertEqual(calls, ["api repos/owner/repo/pulls/42 --jq .mergeable"])

    # spec: specs/ap/ci.md#R10
    def test_workflow_dispatch_conflict_precheck_single_api_call(self):
        _, data = _load_workflow()
        script = _find_step(data, "scope", "Check the head identity of the dispatched run")["run"]

        with tempfile.TemporaryDirectory(prefix="dispatch-conflict.") as td:
            root = Path(td)
            repo = root / "repo"
            repo.mkdir()
            (root / "bin").mkdir()
            gh = root / "bin" / "gh"
            gh.write_text(
                '#!/bin/sh\necho "$*" >> "$FAKE_GH_CALLS"\ncase "$FAKE_GH" in\n  fail) exit 1 ;;\n  fail_false) printf "false\\n"; exit 1 ;;\n  *) printf "%s\\n" "$FAKE_GH" ;;\nesac\n',
                encoding="utf-8",
            )
            gh.chmod(0o755)
            git_env = {"PATH": os.environ["PATH"], "HOME": str(root), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}

            def git(*args):
                return subprocess.run(["git", *args], cwd=repo, env=git_env, check=True, capture_output=True, text=True).stdout.strip()

            git("init", "-q", "-b", "main")
            (repo / "a.txt").write_text("base\n", encoding="utf-8")
            git("add", "a.txt")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "base")
            git("checkout", "-q", "-b", "feature")
            (repo / "b.txt").write_text("head\n", encoding="utf-8")
            git("add", "b.txt")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "head")
            head = git("rev-parse", "HEAD")
            git("checkout", "-q", "main")
            git("-c", "user.name=t", "-c", "user.email=t@e", "merge", "--no-ff", "-qm", "merge", head)

            def run_case(fake_gh):
                calls = root / "calls"
                calls.unlink(missing_ok=True)
                env = dict(
                    os.environ,
                    PATH=f"{root}/bin:" + os.environ["PATH"],
                    FAKE_GH=fake_gh,
                    FAKE_GH_CALLS=str(calls),
                    GITHUB_REPOSITORY="owner/repo",
                    GITHUB_SHA=head,
                    INPUT_PULL_REQUEST="9",
                    INPUT_HEAD=head,
                )
                r = subprocess.run(["bash", "-c", script], cwd=repo, env=env, capture_output=True, text=True)
                recorded = calls.read_text().splitlines() if calls.exists() else []
                return r, recorded

            r, calls = run_case(f"{head}\tfalse\tfalse")
            self.assertEqual(r.returncode, 1)
            self.assertIn("merge_conflict@.github/workflows/rust.yml: pull request 9 has conflicts", r.stderr)
            self.assertEqual(len(calls), 1)

            r, calls = run_case(f"{head}\ttrue\tfalse")
            self.assertEqual((r.returncode, r.stderr), (0, ""))
            self.assertEqual(len(calls), 1)

            r, calls = run_case(f"{head}\tnull\tfalse")
            self.assertEqual(r.returncode, 1)
            self.assertIn("head_unread@.github/workflows/rust.yml", r.stderr)
            self.assertEqual(len(calls), 1)

            r, calls = run_case(f"{head}\ttrue\ttrue")
            self.assertEqual(r.returncode, 1)
            self.assertIn("draft_pr_disallowed@.github/workflows/rust.yml", r.stderr)
            self.assertEqual(len(calls), 1)

            r, calls = run_case("fail_false")
            self.assertEqual(r.returncode, 1)
            self.assertIn("head_unread@.github/workflows/rust.yml", r.stderr)
            self.assertNotIn("merge_conflict", r.stderr)
            self.assertEqual(len(calls), 1)

            r, calls = run_case("fail")
            self.assertEqual(r.returncode, 1)
            self.assertIn("head_unread@.github/workflows/rust.yml", r.stderr)
            self.assertEqual(len(calls), 1)


if __name__ == "__main__":
    unittest.main()
