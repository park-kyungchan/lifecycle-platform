"""Tests of ci/tree-checked.sh and .github/workflows/rust.yml (no network, no PyYAML)."""
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "ci" / "tree-checked.sh"
WORKFLOW = REPO / ".github" / "workflows" / "rust.yml"

FAKE_GH = r"""#!/usr/bin/env python3
import json
import os
import sys

calls_file = os.environ["FAKE_GH_CALLS"]
with open(calls_file, "a", encoding="utf-8") as f:
    f.write(json.dumps({"token": os.environ.get("GH_TOKEN", ""), "args": sys.argv[1:]}) + "\n")

args = sys.argv[1:]
if len(args) < 2 or args[0] != "api":
    sys.exit(2)

endpoint = args[1]
with open(os.environ["FAKE_GH_RESPONSES"], encoding="utf-8") as f:
    responses = json.load(f)

def suite_of(sha):
    return int(sha[:8], 16)


parts = endpoint.split("?", 1)[0].split("/")
query = endpoint.split("?", 1)[1] if "?" in endpoint else ""

# repos/<owner>/<name>/actions/runs?check_suite_id=<id>: by default one push run of main whose
# head_sha is the sha that owns the suite; responses["suites"][<id>] overrides the answer.
if len(parts) == 5 and parts[0] == "repos" and parts[3:] == ["actions", "runs"]:
    sid = query.split("check_suite_id=", 1)[1]
    suites = responses.get("suites", {})
    if sid in suites:
        entry = suites[sid]
    else:
        owners = [k for k in responses if k not in ("suites", "lint") and suite_of(k) == int(sid)]
        runs = [{"event": "push", "head_branch": "main", "head_sha": owners[0], "check_suite_id": int(sid)}] if owners else []
        entry = {"total_count": len(runs), "workflow_runs": runs}
# repos/<owner>/<name>/check-suites/<id>/check-runs?check_name=lint...: by default one successful
# lint of GitHub Actions in that suite; responses["lint"][<id>] overrides the answer.
elif len(parts) == 6 and parts[0] == "repos" and parts[3] == "check-suites" and parts[5] == "check-runs":
    sid = parts[4]
    lints = responses.get("lint", {})
    if sid in lints:
        entry = lints[sid]
    else:
        entry = {"total_count": 1, "check_runs": [{
            "id": 9, "name": "lint", "status": "completed", "conclusion": "success",
            "app": {"id": 15368, "slug": "github-actions"}, "check_suite": {"id": int(sid)},
        }]}
else:
    # Match repos/<owner>/<name>/commits/<sha>/check-runs?...
    if len(parts) < 6 or parts[0] != "repos" or parts[3] != "commits" or parts[5] != "check-runs":
        sys.exit(2)
    sha = parts[4]
    entry = responses.get(sha, {"total_count": 0, "check_runs": []})
    if isinstance(entry, dict):
        for run in entry.get("check_runs", []):
            if isinstance(run, dict) and "check_suite" not in run:
                run["check_suite"] = {"id": suite_of(sha)}
if entry == "fail":
    sys.stderr.write("fake gh error\n")
    sys.exit(1)
if entry == "bad_json":
    sys.stdout.write("{not-json\n")
    sys.exit(0)
sys.stdout.write(json.dumps(entry) + "\n")
"""


def suite_id(sha):
    """The check suite id the fake gh gives a check run of `sha` (see FAKE_GH)."""
    return int(sha[:8], 16)


def runs_of(*runs):
    return {"total_count": len(runs), "workflow_runs": list(runs)}


def wf_run(sha, event="push", branch="main", suite=None):
    return {
        "event": event,
        "head_branch": branch,
        "head_sha": sha,
        "check_suite_id": suite_id(sha) if suite is None else suite,
    }


def lint_run(suite, status="completed", conclusion="success", app_id=15368, run_id=9):
    return {
        "id": run_id,
        "name": "lint",
        "status": status,
        "conclusion": conclusion,
        "app": {"id": app_id, "slug": "github-actions"},
        "check_suite": {"id": suite},
    }


def git(cwd, *args):
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": str(cwd),
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": "/dev/null",
    }
    return subprocess.run(
        ["git", *args], cwd=cwd, env=env, check=True, capture_output=True, text=True
    ).stdout.strip()


def commit_file(repo, rel, content, message="commit"):
    path = repo / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    git(repo, "add", rel)
    git(repo, "-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", message)
    return git(repo, "rev-parse", "HEAD")


def check_run(name="rust", status="completed", conclusion="success", app_id=15368, slug="github-actions", run_id=1):
    app = {"slug": slug}
    if app_id is not None:
        app["id"] = app_id
    return {
        "id": run_id,
        "name": name,
        "status": status,
        "conclusion": conclusion,
        "app": app,
    }


def workflow_jobs(text):
    """Split rust.yml into top-level sections and per-job line lists without PyYAML."""
    jobs, name, below = {}, None, False
    for line in text.split("\n"):
        if line == "jobs:":
            below = True
            continue
        if not below:
            continue
        head = line[2:-1] if line.startswith("  ") and line.endswith(":") else ""
        if head and head[0] not in " -" and " " not in head and ":" not in head:
            name = head
            jobs[name] = []
        elif name is not None:
            jobs[name].append(line)
    return jobs


def top_section(text, key):
    """Lines belonging to a top-level YAML key before the next top-level key."""
    lines, active = [], False
    for line in text.split("\n"):
        if line == f"{key}:":
            active = True
            continue
        if active:
            if line and not line.startswith(" "):
                break
            lines.append(line)
    return lines


def job_steps(job_lines):
    """Split a job's `steps:` block into individual step line lists."""
    steps, current, in_steps = [], None, False
    for line in job_lines:
        if line == "    steps:":
            in_steps = True
            continue
        if not in_steps:
            continue
        if line.startswith("      - "):
            if current is not None:
                steps.append(current)
            current = [line]
        elif current is not None:
            current.append(line)
    if current is not None:
        steps.append(current)
    return steps


# spec: specs/ap/ci.md#R1
class TreeCheckedScriptTest(unittest.TestCase):
    """ci/tree-checked.sh skips only when HEAD or an equal-tree second parent passed GitHub Actions `rust` and no cache-exempt input changed."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tree-checked-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        (self.tmp / "bin").mkdir()
        self.repo = self.tmp / "repo"
        self.repo.mkdir()
        git(self.repo, "init", "-q", "-b", "main")
        self.base = commit_file(self.repo, "README.md", "base\n", "base")

        self.calls = self.tmp / "gh.calls"
        self.responses = self.tmp / "gh.responses.json"
        self.responses.write_text("{}", encoding="utf-8")

        gh = self.tmp / "bin" / "gh"
        gh.write_text(FAKE_GH, encoding="utf-8")
        gh.chmod(0o755)

    def run_script(self, responses=None, cwd=None, repo_slug="owner/repo", token="tok-123"):
        if responses is not None:
            self.responses.write_text(json.dumps(responses), encoding="utf-8")
        env = {
            "PATH": f"{self.tmp}/bin:/usr/bin:/bin",
            "HOME": str(self.tmp),
            "FAKE_GH_CALLS": str(self.calls),
            "FAKE_GH_RESPONSES": str(self.responses),
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
        }
        if repo_slug is not None:
            env["GITHUB_REPOSITORY"] = repo_slug
        if token is not None:
            env["GH_TOKEN"] = token
        return subprocess.run(
            ["bash", str(SCRIPT)],
            cwd=cwd or self.repo,
            env=env,
            capture_output=True,
            text=True,
        )

    def gh_calls(self):
        if not self.calls.exists():
            return []
        return [json.loads(line) for line in self.calls.read_text(encoding="utf-8").splitlines()]

    def test_direct_commit_with_passed_rust_skips(self):
        head = commit_file(self.repo, "crates/ap/src/lib.rs", "fn a() {}\n", "feat")
        r = self.run_script({head: {"check_runs": [check_run()]}})
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, f"checked {head}\n", ""))
        calls = self.gh_calls()
        self.assertEqual(len(calls), 3)
        self.assertEqual(calls[0]["token"], "tok-123")
        self.assertEqual(
            calls[0]["args"],
            ["api", f"repos/owner/repo/commits/{head}/check-runs?check_name=rust&filter=latest"],
        )
        self.assertEqual(
            calls[1]["args"], ["api", f"repos/owner/repo/actions/runs?check_suite_id={suite_id(head)}"]
        )
        self.assertEqual(
            calls[2]["args"],
            ["api", f"repos/owner/repo/check-suites/{suite_id(head)}/check-runs?check_name=lint&filter=latest"],
        )

    def test_two_parent_equal_tree_uses_second_parent_check(self):
        git(self.repo, "checkout", "-q", "-b", "feature")
        p2 = commit_file(self.repo, "src.txt", "hello\n", "pr head")
        git(self.repo, "checkout", "-q", "main")
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@e", "merge", "--no-ff", "-qm", "merge", "feature")
        head = git(self.repo, "rev-parse", "HEAD")
        self.assertEqual(git(self.repo, "rev-parse", f"{head}^{{tree}}"), git(self.repo, "rev-parse", f"{p2}^{{tree}}"))

        r = self.run_script({
            head: {"check_runs": []},
            p2: {"check_runs": [check_run()]},
        })
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, f"checked {p2}\n", ""))
        self.assertEqual(len(self.gh_calls()), 4)

    def test_two_parent_differing_tree_checks_head_only(self):
        git(self.repo, "checkout", "-q", "-b", "feature")
        p2 = commit_file(self.repo, "a.txt", "from pr\n", "pr head")
        git(self.repo, "checkout", "-q", "main")
        commit_file(self.repo, "b.txt", "from main\n", "main move")
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@e", "merge", "--no-ff", "-qm", "merge", "feature")
        head = git(self.repo, "rev-parse", "HEAD")
        self.assertNotEqual(git(self.repo, "rev-parse", f"{head}^{{tree}}"), git(self.repo, "rev-parse", f"{p2}^{{tree}}"))

        # Without a passed check on head itself, p2's check does not suffice.
        r1 = self.run_script({head: {"check_runs": []}, p2: {"check_runs": [check_run()]}})
        self.assertEqual(r1.returncode, 0)
        self.assertEqual(r1.stdout, "not_checked tree_differs\n")

        # When head itself passed (e.g. a train candidate fast-forwarded to main), it skips.
        r2 = self.run_script({head: {"check_runs": [check_run()]}})
        self.assertEqual(r2.returncode, 0)
        self.assertEqual(r2.stdout, f"checked {head}\n")

    def test_latest_run_order_failed_then_success_and_reverse(self):
        head = commit_file(self.repo, "src.txt", "v1\n", "v1")
        r_pass = self.run_script({
            head: {
                "check_runs": [
                    check_run(conclusion="failure", run_id=10),
                    check_run(conclusion="success", run_id=11),
                ]
            }
        })
        self.assertEqual((r_pass.returncode, r_pass.stdout), (0, f"checked {head}\n"))

        r_fail = self.run_script({
            head: {
                "check_runs": [
                    check_run(conclusion="success", run_id=10),
                    check_run(conclusion="failure", run_id=11),
                ]
            }
        })
        self.assertEqual(r_fail.returncode, 0)
        self.assertTrue(r_fail.stdout.startswith("not_checked "), r_fail.stdout)

    def test_non_actions_creator_and_non_success_states_run_full(self):
        head = commit_file(self.repo, "src.txt", "v1\n", "v1")
        cases = [
            [check_run(app_id=5863852, slug="lead-review", conclusion="success")],
            [check_run(app_id=99999, slug="github-actions", conclusion="success")],
            [check_run(name="lint", conclusion="success")],
            [check_run(status="in_progress", conclusion=None)],
            [check_run(status="completed", conclusion="cancelled")],
            [check_run(status="completed", conclusion="skipped")],
        ]
        for runs in cases:
            with self.subTest(runs=runs):
                r = self.run_script({head: {"check_runs": runs}})
                self.assertEqual(r.returncode, 0)
                self.assertTrue(r.stdout.startswith("not_checked "), r.stdout)

    def test_failed_read_bad_json_missing_repo_and_shallow_depths(self):
        head = commit_file(self.repo, "src.txt", "v1\n", "v1")
        for resp in ("fail", "bad_json"):
            with self.subTest(resp=resp):
                r = self.run_script({head: resp})
                self.assertEqual((r.returncode, r.stdout), (0, "not_checked read_failed\n"))

        self.calls.unlink(missing_ok=True)
        r_norepo = self.run_script({head: {"check_runs": [check_run()]}}, repo_slug=None)
        self.assertEqual((r_norepo.returncode, r_norepo.stdout), (0, "not_checked missing_repository\n"))
        self.assertEqual(self.gh_calls(), [])

        # Single-commit repo (no HEAD^1) runs in full.
        single = self.tmp / "single"
        single.mkdir()
        git(single, "init", "-q", "-b", "main")
        s_head = commit_file(single, "a.txt", "x\n", "init")
        r_single = self.run_script({s_head: {"check_runs": [check_run()]}}, cwd=single)
        self.assertEqual((r_single.returncode, r_single.stdout), (0, "not_checked missing_base\n"))

        # Depth 1 vs depth 2 on a two-parent up-to-date merge commit.
        git(self.repo, "checkout", "-q", "-b", "feature")
        p2 = commit_file(self.repo, "pr.txt", "pr\n", "pr")
        git(self.repo, "checkout", "-q", "main")
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@e", "merge", "--no-ff", "-qm", "merge", "feature")
        m_head = git(self.repo, "rev-parse", "HEAD")

        depth1 = self.tmp / "depth1"
        git(self.tmp, "clone", "-q", "--depth=1", f"file://{self.repo}", str(depth1))
        r_d1 = self.run_script({m_head: {"check_runs": [check_run()]}}, cwd=depth1)
        self.assertEqual((r_d1.returncode, r_d1.stdout), (0, "not_checked missing_base\n"))

        depth2 = self.tmp / "depth2"
        git(self.tmp, "clone", "-q", "--depth=2", f"file://{self.repo}", str(depth2))
        r_d2 = self.run_script({m_head: {"check_runs": []}, p2: {"check_runs": [check_run()]}}, cwd=depth2)
        self.assertEqual((r_d2.returncode, r_d2.stdout), (0, f"checked {p2}\n"))

    def test_cache_exemptions_always_run_in_full(self):
        exempt_paths = [
            "Cargo.lock",
            "rust-toolchain.toml",
            "engine/Cargo.toml",
            "engine/crates/ont/src/lib.rs",
            "Cargo.toml",
            "crates/ap/Cargo.toml",
            ".cargo/config.toml",
        ]
        for idx, rel in enumerate(exempt_paths):
            with self.subTest(path=rel):
                sub = self.tmp / f"exempt-{idx}"
                sub.mkdir()
                git(sub, "init", "-q", "-b", "main")
                commit_file(sub, "README.md", "base\n", "base")
                head = commit_file(sub, rel, f"v{idx}\n", f"touch {rel}")
                self.calls.unlink(missing_ok=True)
                r = self.run_script({head: {"check_runs": [check_run()]}}, cwd=sub)
                self.assertEqual((r.returncode, r.stdout), (0, "not_checked cache_exempt\n"))
                self.assertEqual(self.gh_calls(), [])

        # A non-exempt file does not trigger the exemption.
        head_ok = commit_file(self.repo, "docs/Cargo.lock.md", "note\n", "doc")
        r_ok = self.run_script({head_ok: {"check_runs": [check_run()]}})
        self.assertEqual((r_ok.returncode, r_ok.stdout), (0, f"checked {head_ok}\n"))

    def merge_with_equal_tree(self):
        git(self.repo, "checkout", "-q", "-b", "feature")
        p2 = commit_file(self.repo, "src.txt", "hello\n", "pr head")
        git(self.repo, "checkout", "-q", "main")
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@e", "merge", "--no-ff", "-qm", "merge", "feature")
        return git(self.repo, "rev-parse", "HEAD"), p2

    def test_parent_success_from_pull_request_run_is_not_evidence(self):
        head, p2 = self.merge_with_equal_tree()
        r = self.run_script({
            head: {"check_runs": []},
            p2: {"check_runs": [check_run()]},
            "suites": {str(suite_id(p2)): runs_of(wf_run(p2, event="pull_request", branch="feature"))},
        })
        self.assertEqual((r.returncode, r.stdout), (0, "not_checked parent_not_passed\n"))

    def test_parent_success_from_push_of_train_branch_is_evidence(self):
        head, p2 = self.merge_with_equal_tree()
        r = self.run_script({
            head: {"check_runs": []},
            p2: {"check_runs": [check_run()]},
            "suites": {str(suite_id(p2)): runs_of(wf_run(p2, branch="train/x"))},
        })
        self.assertEqual((r.returncode, r.stdout), (0, f"checked {p2}\n"))

    def test_parent_success_from_push_of_other_branch_is_not_evidence(self):
        head, p2 = self.merge_with_equal_tree()
        for branch in ("feature", "trains/x", "train", "maintenance"):
            with self.subTest(branch=branch):
                r = self.run_script({
                    head: {"check_runs": []},
                    p2: {"check_runs": [check_run()]},
                    "suites": {str(suite_id(p2)): runs_of(wf_run(p2, branch=branch))},
                })
                self.assertEqual((r.returncode, r.stdout), (0, "not_checked parent_not_passed\n"))

    def test_runs_lookup_failure_or_empty_answer_never_passes(self):
        head, p2 = self.merge_with_equal_tree()
        cases = [
            ("fail", "not_checked read_failed\n"),
            ("bad_json", "not_checked read_failed\n"),
            ({"workflow_runs": "x"}, "not_checked read_failed\n"),
            ({"total_count": 0, "workflow_runs": []}, "not_checked parent_not_passed\n"),
            ({"workflow_runs": []}, "not_checked read_failed\n"),
            ({"total_count": True, "workflow_runs": [wf_run(p2)]}, "not_checked read_failed\n"),
            ({"total_count": "1", "workflow_runs": [wf_run(p2)]}, "not_checked read_failed\n"),
            ({"total_count": 2, "workflow_runs": [wf_run(p2)]}, "not_checked parent_not_passed\n"),
            ({"total_count": 1, "workflow_runs": []}, "not_checked parent_not_passed\n"),
            ({}, "not_checked read_failed\n"),
        ]
        for answer, expected in cases:
            with self.subTest(answer=answer):
                r = self.run_script({
                    head: {"check_runs": []},
                    p2: {"check_runs": [check_run()]},
                    "suites": {str(suite_id(p2)): answer},
                })
                self.assertEqual((r.returncode, r.stdout), (0, expected))

    def test_several_workflow_runs_never_pass(self):
        head, p2 = self.merge_with_equal_tree()
        r = self.run_script({
            head: {"check_runs": []},
            p2: {"check_runs": [check_run()]},
            "suites": {str(suite_id(p2)): runs_of(wf_run(p2), wf_run(p2))},
        })
        self.assertEqual((r.returncode, r.stdout), (0, "not_checked parent_not_passed\n"))

    def test_run_of_another_sha_or_missing_suite_never_passes(self):
        head, p2 = self.merge_with_equal_tree()
        r = self.run_script({
            head: {"check_runs": []},
            p2: {"check_runs": [check_run()]},
            "suites": {str(suite_id(p2)): runs_of(wf_run(head))},
        })
        self.assertEqual((r.returncode, r.stdout), (0, "not_checked parent_not_passed\n"))
        r = self.run_script({head: {"check_runs": []}, p2: {"check_runs": [check_run() | {"check_suite": None}]}})
        self.assertEqual((r.returncode, r.stdout), (0, "not_checked read_failed\n"))

    def test_run_of_another_suite_or_without_suite_never_passes(self):
        head, p2 = self.merge_with_equal_tree()
        other = dict(wf_run(p2, suite=suite_id(p2) + 1))
        missing = {k: v for k, v in wf_run(p2).items() if k != "check_suite_id"}
        for run in (other, missing, wf_run(p2, suite=True), wf_run(p2, suite=suite_id(p2) + 0.0000000001), wf_run(p2, suite=float(suite_id(p2)))):
            with self.subTest(run=run):
                r = self.run_script({
                    head: {"check_runs": []},
                    p2: {"check_runs": [check_run()]},
                    "suites": {str(suite_id(p2)): runs_of(run)},
                })
                self.assertEqual((r.returncode, r.stdout), (0, "not_checked parent_not_passed\n"))

    def test_rust_in_progress_or_float_ids_never_pass(self):
        head = commit_file(self.repo, "src.txt", "v1\n", "v1")
        cases = [
            [check_run(run_id=1) | {"completed_at": "2026-01-01T00:10:00Z"},
             check_run(status="in_progress", conclusion=None, run_id=2) | {"started_at": "2026-01-02T00:00:00Z"}],
            [check_run(app_id=15368.0)],
            [check_run() | {"check_suite": {"id": float(suite_id(head))}}],
        ]
        for runs in cases:
            with self.subTest(runs=runs):
                r = self.run_script({head: {"check_runs": runs}})
                self.assertEqual(r.returncode, 0)
                self.assertIn(r.stdout, ("not_checked not_passed\n", "not_checked read_failed\n"))

    def test_push_run_that_itself_skipped_is_not_evidence(self):
        # A push success whose own run skipped the tree (no successful lint in its suite) never
        # carries a skip on: only a run that tested the tree is evidence.
        head, p2 = self.merge_with_equal_tree()
        s = suite_id(p2)
        cases = [
            ({"total_count": 0, "check_runs": []}, "not_checked parent_not_passed\n"),
            ({"total_count": 1, "check_runs": [lint_run(s, conclusion="skipped")]}, "not_checked parent_not_passed\n"),
            ({"total_count": 1, "check_runs": [lint_run(s, conclusion="failure")]}, "not_checked parent_not_passed\n"),
            ({"total_count": 1, "check_runs": [lint_run(s, status="in_progress", conclusion=None)]}, "not_checked parent_not_passed\n"),
            ({"total_count": 1, "check_runs": [lint_run(s + 1)]}, "not_checked parent_not_passed\n"),
            ({"total_count": 1, "check_runs": [lint_run(s, app_id=1)]}, "not_checked parent_not_passed\n"),
            ({"total_count": 1, "check_runs": [lint_run(s, app_id=15368.0)]}, "not_checked parent_not_passed\n"),
            ({"total_count": 1, "check_runs": [lint_run(float(s))]}, "not_checked parent_not_passed\n"),
            ({"total_count": 2, "check_runs": [
                lint_run(s, run_id=1) | {"started_at": "2026-01-01T00:00:00Z", "completed_at": "2026-01-01T00:10:00Z"},
                lint_run(s, status="in_progress", conclusion=None, run_id=2) | {"started_at": "2026-01-02T00:00:00Z"},
            ]}, "not_checked parent_not_passed\n"),
            ({"total_count": 2, "check_runs": [
                lint_run(s, run_id=1) | {"completed_at": "2026-01-01T00:00:00Z"},
                lint_run(s, conclusion="failure", run_id=2) | {"completed_at": "2026-01-02T00:00:00Z"},
            ]}, "not_checked parent_not_passed\n"),
            ({"total_count": 2, "check_runs": [
                lint_run(s, conclusion="failure", run_id=1) | {"completed_at": "2026-01-01T00:00:00Z"},
                lint_run(s, run_id=2) | {"completed_at": "2026-01-02T00:00:00Z"},
            ]}, f"checked {p2}\n"),
            ("fail", "not_checked read_failed\n"),
            ("bad_json", "not_checked read_failed\n"),
            ({"check_runs": "x"}, "not_checked read_failed\n"),
        ]
        for answer, expected in cases:
            with self.subTest(answer=answer):
                r = self.run_script({
                    head: {"check_runs": []},
                    p2: {"check_runs": [check_run()]},
                    "lint": {str(s): answer},
                })
                self.assertEqual((r.returncode, r.stdout), (0, expected))

    def test_head_success_from_pull_request_run_is_not_checked(self):
        head = commit_file(self.repo, "src.txt", "v1\n", "v1")
        r = self.run_script({
            head: {"check_runs": [check_run()]},
            "suites": {str(suite_id(head)): runs_of(wf_run(head, event="pull_request", branch="feature"))},
        })
        self.assertEqual((r.returncode, r.stdout), (0, "not_checked not_passed\n"))
        r = self.run_script({
            head: {"check_runs": [check_run()]},
            "suites": {str(suite_id(head)): runs_of(wf_run(head, event="workflow_dispatch"))},
        })
        self.assertEqual((r.returncode, r.stdout), (0, "not_checked not_passed\n"))


class WorkflowTextTest(unittest.TestCase):
    """Text-level checks of .github/workflows/rust.yml against R1, R5 and R6 (no PyYAML)."""

    def setUp(self):
        self.text = WORKFLOW.read_text(encoding="utf-8")
        self.jobs = workflow_jobs(self.text)

    # spec: specs/ap/ci.md#R1
    def test_r1_permissions_schedule_secrets_and_step_gating(self):
        self.assertNotIn("secrets.", self.text)

        perms = "\n".join(top_section(self.text, "permissions"))
        self.assertIn("contents: read", perms)
        self.assertIn("checks: read", perms)
        self.assertIn("pull-requests: read", perms)
        self.assertIn("actions: read", perms)
        self.assertNotIn(": write", perms)

        on_block = "\n".join(top_section(self.text, "on"))
        self.assertIn("schedule:", on_block)
        cron_match = re.search(r"^\s*-\s*cron:\s*['\"]([^'\"]+)['\"]", on_block, re.MULTILINE)
        self.assertIsNotNone(cron_match, "missing cron: entry under on.schedule")
        self.assertEqual(cron_match.group(1), "0 3 * * 1")
        self.assertEqual(self.text.count("ci/tree-checked.sh"), 1)
        scope = "\n".join(self.jobs["scope"])
        self.assertEqual(
            self.text.count("fetch-depth: ${{ github.event_name != 'pull_request' && github.event_name != 'workflow_dispatch' && 2 || 0 }}"), 8
        )
        self.assertNotIn("fetch-depth: ${{ github.event_name != 'pull_request' && 2 || 0 }}", self.text)
        self.assertIn('[[ "$GITHUB_EVENT_NAME" == push && "$GITHUB_REF" == refs/heads/main ]]', scope)
        self.assertIn("GH_TOKEN: ${{ github.token }}", scope)
        for name in ("python", "python-pg", "lint", "test", "engine", "engine-tree", "engine-pg"):
            with self.subTest(job=name):
                job_text = "\n".join(self.jobs[name])
                self.assertRegex(job_text, r"(?m)^    needs: .*scope")
                self.assertRegex(job_text, r"(?m)^    if: .*needs.scope.outputs.skip == 'false'")

    # spec: specs/ap/ci.md#R1
    def test_r1_scope_asks_tree_checked_only_for_a_push_to_main_and_no_other_event_skips(self):
        step = next(s for s in job_steps(self.jobs["scope"]) if "        id: tree-checked" in s)
        script = "\n".join(line[10:] for line in step[step.index("        run: |") + 1:])
        with tempfile.TemporaryDirectory(prefix="scope-tree-checked.") as td:
            root = Path(td)
            (root / "ci").mkdir()
            # A stand-in that always answers `checked` and records its arguments.
            (root / "ci" / "tree-checked.sh").write_text('echo "$*" >> calls.log\necho "checked HEAD"\n', encoding="utf-8")
            cases = [
                ("push", "refs/heads/main", [""], "true"),
                ("push", "refs/heads/train/m1", None, "false"),  # a train candidate is never skipped
                ("push", "refs/heads/other", None, "false"),
                ("pull_request", "refs/pull/7/merge", None, "false"),
                ("workflow_dispatch", "refs/heads/feature", None, "false"),
                ("schedule", "refs/heads/main", None, "false"),
            ]
            for event, ref, called, skip in cases:
                with self.subTest(event=event, ref=ref):
                    (root / "calls.log").unlink(missing_ok=True)
                    out = root / "out"
                    out.unlink(missing_ok=True)
                    env = dict(os.environ, GITHUB_EVENT_NAME=event, GITHUB_REF=ref, GITHUB_SHA="2" * 40, GITHUB_OUTPUT=str(out))
                    r = subprocess.run(["bash", "-c", script], cwd=root, env=env, capture_output=True, text=True)
                    self.assertEqual(r.returncode, 0, r.stderr)
                    logged = (root / "calls.log").read_text().splitlines() if (root / "calls.log").exists() else None
                    self.assertEqual(logged, called)
                    self.assertEqual(out.read_text(), f"skip={skip}\n")

    # spec: specs/ap/ci.md#R5
    def test_r5_aggregate_requires_exact_scope_results(self):
        rust = self.jobs["rust"]
        rust_text = "\n".join(rust)
        self.assertIn("    name: rust", rust)
        self.assertIn("    needs: [scope, engine-tree, python, python-pg, lint, test, engine, engine-pg]", rust)
        self.assertIn(
            "    if: always() && (github.event_name != 'pull_request' || github.event.pull_request.draft == false)", rust
        )
        step = job_steps(rust)[0]
        script = "\n".join(line[10:] for line in step[step.index("        run: |") + 1:])
        jobs = ("SCOPE", "ENGINE_TREE", "PYTHON", "PYTHON_PG", "LINT", "TEST", "ENGINE", "ENGINE_PG")
        scenarios = [
            ("true", "", "", ("success", "skipped", "skipped", "skipped", "skipped", "skipped", "skipped", "skipped")),
            ("false", "false", "false", ("success", "skipped", "skipped", "skipped", "success", "skipped", "skipped", "skipped")),
            ("false", "true", "false", ("success", "success", "success", "success", "success", "success", "skipped", "skipped")),
            ("false", "true", "true", ("success",) * 8),
        ]
        for skip, run_rust, engine_changed, results in scenarios:
            env = dict(os.environ, SKIP=skip, RUN_RUST=run_rust, ENGINE_CHANGED=engine_changed, COMMIT="3" * 40)
            env.update({job + "_RESULT": result for job, result in zip(jobs, results)})
            def run(overrides):
                return subprocess.run(["bash", "-c", script], env=dict(env, **overrides), capture_output=True, text=True)
            self.assertEqual(run({}).returncode, 0)
            for job, expected in zip(jobs, results):
                for wrong in {"success", "skipped", "failure", "cancelled", ""} - {expected}:
                    with self.subTest(skip=skip, run_rust=run_rust, engine_changed=engine_changed, job=job, result=wrong):
                        self.assertNotEqual(run({job + "_RESULT": wrong}).returncode, 0)
            self.assertNotEqual(run({"SKIP": ""}).returncode, 0)
            # A run that did not skip needs the commit scope pinned; a run that skipped does not.
            for commit in ("", "3" * 39, "G" * 40, "3" * 40 + "0"):
                self.assertEqual(run({"COMMIT": commit}).returncode == 0, skip == "true", (skip, commit))
            if skip == "false":
                self.assertNotEqual(run({"RUN_RUST": ""}).returncode, 0)
                self.assertNotEqual(run({"ENGINE_CHANGED": ""}).returncode, 0)

    # spec: specs/ap/ci.md#R6
    def test_r6_train_branches_and_head_parent_base(self):
        on_block = "\n".join(top_section(self.text, "on"))
        branches_line = [ln for ln in on_block.splitlines() if "branches:" in ln]
        self.assertEqual(len(branches_line), 1)
        self.assertIn("main", branches_line[0])
        self.assertIn("train/**", branches_line[0])

        scope = "\n".join(self.jobs["scope"])
        self.assertIn("refs/heads/train/*", scope)
        self.assertIn("HEAD^1", scope)
        self.assertIn("git cat-file -e", scope)


if __name__ == "__main__":
    unittest.main()
