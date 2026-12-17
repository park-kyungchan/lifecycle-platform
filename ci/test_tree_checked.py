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

# repos/<owner>/<name>/commits/<sha>/check-runs and repos/o/n/check-runs/<id>/annotations, each with a query;
# the answers are keyed by sha and "annotations:<id>".
parts = endpoint.split("?", 1)[0].split("/")
if len(parts) != 6 or parts[0] != "repos":
    sys.exit(2)
if parts[3] == "commits" and parts[5] == "check-runs":
    key, default = parts[4], {"total_count": 0, "check_runs": []}
elif parts[3] == "check-runs" and parts[5] == "annotations":
    key, default = "annotations:" + parts[4], []
else:
    sys.exit(2)

entry = responses.get(key, default)
if entry == "fail":
    sys.stderr.write("fake gh error\n")
    sys.exit(1)
if entry == "empty":
    sys.exit(0)
if entry == "bad_json":
    sys.stdout.write("{not-json\n")
    sys.exit(0)
sys.stdout.write(json.dumps(entry) + "\n")
"""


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


def check_run(name="rust", status="completed", conclusion="success", app_id=15368, slug="github-actions", run_id=1, completed_at=None, head_sha=None, started_at=None):
    app = {"slug": slug}
    if app_id is not None:
        app["id"] = app_id
    run = {
        "id": run_id,
        "name": name,
        "status": status,
        "conclusion": conclusion,
        "app": app,
    }
    if completed_at is not None:
        run["completed_at"] = completed_at
    if head_sha is not None:
        run["head_sha"] = head_sha
    if started_at is not None:
        run["started_at"] = started_at
    return run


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

    def run_script(self, responses=None, cwd=None, repo_slug="owner/repo", token="tok-123", args=()):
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
            ["bash", str(SCRIPT), *args],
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
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0]["token"], "tok-123")
        self.assertEqual(
            calls[0]["args"],
            ["api", f"repos/owner/repo/commits/{head}/check-runs?check_name=rust&filter=latest"],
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
        self.assertEqual(len(self.gh_calls()), 2)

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

    # The head form (specs/ap/ci.md#R1, R11): the head of a pull request and the tree this run checked out.
    RUST_ID = 4711
    TREE = "7" * 40

    def head_run(self, head, **kw):
        # A run starts when its id says; tests that order runs by time give started_at themselves.
        run_id = kw.get("run_id", 1)
        kw.setdefault("started_at", f"2026-12-17T00:00:{(run_id if isinstance(run_id, int) else 0) % 60:02d}Z")
        return check_run(head_sha=head, **kw)

    @staticmethod
    def listing(runs):
        return {"total_count": len(runs), "check_runs": runs}

    @staticmethod
    def note(message, title="tested-tree", level="notice"):
        return {"title": title, "annotation_level": level, "message": message, "path": ".github", "start_line": 1}

    def evidence(self, head, *, rust=None, notes=None, tree=None):
        """The answers for a head whose earlier runs tested `tree`: the runs, and the annotations of each run."""
        tree = tree or self.TREE
        rust = rust if rust is not None else [self.head_run(head, run_id=self.RUST_ID)]
        notes = notes if notes is not None else [self.note("something else", title="other"), self.note(tree)]
        responses = {head: rust if isinstance(rust, str) else self.listing(rust)}
        if isinstance(rust, list):
            for run in rust:
                if isinstance(run.get("id"), int):
                    responses[f"annotations:{run['id']}"] = notes
        return responses

    def head_form(self, head, responses, tree=None):
        return self.run_script(responses, args=(head, tree or self.TREE))

    def assert_not_checked(self, r, reason):
        self.assertEqual((r.returncode, r.stdout), (0, f"not_checked {reason}\n"), r.stderr)

    def test_head_form_checked_when_the_run_tested_this_very_tree_and_names_the_check_run(self):
        head = commit_file(self.repo, "crates/ap/src/lib.rs", "fn a() {}\n", "feat")
        pr_head = "a" * 40
        r = self.head_form(pr_head, self.evidence(pr_head))
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, f"checked {pr_head} {self.RUST_ID} {self.TREE}\n", ""))
        calls = self.gh_calls()
        self.assertEqual([c["token"] for c in calls], ["tok-123"] * 2)
        self.assertEqual(
            [c["args"] for c in calls],
            [
                ["api", f"repos/owner/repo/commits/{pr_head}/check-runs?check_name=rust&filter=all&per_page=100"],
                ["api", f"repos/owner/repo/check-runs/{self.RUST_ID}/annotations?per_page=100"],
            ],
        )
        self.assertNotIn(head, "".join(str(c) for c in calls))  # the checkout's HEAD is never read

    def test_head_form_the_same_head_with_another_tree_is_not_checked(self):
        pr_head = "a" * 40
        other = "8" * 40
        r = self.head_form(pr_head, self.evidence(pr_head), tree=other)
        self.assert_not_checked(r, "not_passed")
        # and the earlier tree is still the one a run of that tree may skip on
        r = self.head_form(pr_head, self.evidence(pr_head, tree=other), tree=other)
        self.assertEqual(r.stdout, f"checked {pr_head} {self.RUST_ID} {other}\n")

    def test_head_form_needs_exactly_one_tested_tree_notice_of_the_right_level(self):
        pr_head = "a" * 40
        good = self.note(self.TREE)
        for label, notes in {
            "two equal": [good, self.note(self.TREE)],
            "two different": [good, self.note("8" * 40)],
            "none": [self.note("x", title="other")],
            "empty": [],
            "warning level": [self.note(self.TREE, level="warning")],
            "message with more": [self.note(self.TREE + "\n")],
        }.items():
            with self.subTest(notes=label):
                self.assert_not_checked(self.head_form(pr_head, self.evidence(pr_head, notes=notes)), "not_passed")

    def test_head_form_reads_the_annotations_of_the_chosen_rust_run_not_of_a_suite_or_an_older_attempt(self):
        pr_head = "a" * 40
        old, new = "6" * 40, self.TREE
        # an older attempt of the same workflow run (same suite) tested another tree; the newest run tested this one
        runs = [
            self.head_run(pr_head, run_id=3, started_at="2026-12-17T01:00:00Z"),
            self.head_run(pr_head, run_id=9, started_at="2026-12-17T02:00:00Z"),
        ]
        responses = self.evidence(pr_head, rust=runs)
        responses["annotations:3"] = [self.note(new)]
        responses["annotations:9"] = [self.note(old)]
        self.assert_not_checked(self.head_form(pr_head, responses), "not_passed")
        self.assertEqual(self.gh_calls()[-1]["args"][1], "repos/owner/repo/check-runs/9/annotations?per_page=100")
        responses["annotations:9"] = [self.note(new)]
        r = self.head_form(pr_head, responses)
        self.assertEqual(r.stdout, f"checked {pr_head} 9 {new}\n")
        # tied successes: the highest id is the one that is read
        tied = [self.head_run(pr_head, run_id=7, started_at="2026-12-17T05:00:00Z"), self.head_run(pr_head, run_id=8, started_at="2026-12-17T05:00:00Z")]
        responses = self.evidence(pr_head, rust=tied)
        responses["annotations:7"] = [self.note(new)]
        responses["annotations:8"] = [self.note(old)]
        self.assert_not_checked(self.head_form(pr_head, responses), "not_passed")
        # no read of a check suite or of a check run `scope`
        self.assertFalse(any("check-suites" in str(c["args"]) or "scope" in str(c["args"]) for c in self.gh_calls()))

    def test_head_form_not_passed_when_the_newest_non_skipped_run_is_not_a_success(self):
        pr_head = "b" * 40
        t1, t2 = "2026-12-17T01:00:00Z", "2026-12-17T02:00:00Z"
        cases = [
            [],
            [self.head_run(pr_head, conclusion="failure")],
            [self.head_run(pr_head, conclusion="cancelled")],
            [self.head_run(pr_head, status="in_progress", conclusion=None)],
            [self.head_run(pr_head, app_id=5863852, slug="lead-review")],
            [self.head_run(pr_head, app_id=99999)],
            [self.head_run(pr_head, name="lint")],
            # only skipped runs
            [self.head_run(pr_head, conclusion="skipped")],
            [self.head_run(pr_head, conclusion="skipped", run_id=1), self.head_run(pr_head, conclusion="skipped", run_id=2)],
            # the newest non-skipped run failed
            [self.head_run(pr_head, run_id=1, started_at=t1), self.head_run(pr_head, conclusion="failure", run_id=2, started_at=t2)],
            # a rerun still going is the newest, not a pass
            [self.head_run(pr_head, run_id=1, started_at=t1), self.head_run(pr_head, status="queued", conclusion=None, run_id=2, started_at=t2)],
            # a success that names another commit, or none, is no proof for this head
            [check_run(head_sha="f" * 40, started_at=t1)],
            [check_run(started_at=t1)],
        ]
        for runs in cases:
            with self.subTest(runs=runs):
                self.assert_not_checked(self.head_form(pr_head, self.evidence(pr_head, rust=runs)), "not_passed")

    def test_head_form_every_run_tied_at_the_newest_start_must_have_succeeded(self):
        pr_head = "b" * 40
        same = "2026-12-17T05:00:00Z"
        for label, runs in {
            "failure with a lower id": [self.head_run(pr_head, run_id=7, started_at=same), self.head_run(pr_head, conclusion="failure", run_id=8, started_at=same)][::-1],
            "failure with a higher id": [self.head_run(pr_head, conclusion="failure", run_id=7, started_at=same), self.head_run(pr_head, run_id=8, started_at=same)],
            "a tied run still going": [self.head_run(pr_head, run_id=7, started_at=same), self.head_run(pr_head, status="queued", conclusion=None, run_id=8, started_at=same)],
            "the same instant written differently": [self.head_run(pr_head, conclusion="failure", run_id=7, started_at="2026-12-17T05:00:00.000Z"), self.head_run(pr_head, run_id=8, started_at=same)],
        }.items():
            with self.subTest(tied=label):
                self.assert_not_checked(self.head_form(pr_head, self.evidence(pr_head, rust=runs)), "not_passed")
        # tied successes pass, naming the highest id; an older failure does not matter
        runs = [
            self.head_run(pr_head, conclusion="failure", run_id=3, started_at="2026-12-17T04:00:00Z"),
            self.head_run(pr_head, run_id=7, started_at=same),
            self.head_run(pr_head, run_id=8, started_at=same),
        ]
        r = self.head_form(pr_head, self.evidence(pr_head, rust=runs))
        self.assertEqual(r.stdout, f"checked {pr_head} 8 {self.TREE}\n")

    def test_head_form_read_failed_on_error_empty_and_malformed_answers(self):
        pr_head = "c" * 40
        ok = self.head_run(pr_head, run_id=self.RUST_ID)
        good = self.evidence(pr_head)

        def with_rust(resp):
            return dict(good, **{pr_head: resp})

        def bad_start(value):
            run = self.head_run(pr_head)
            run["started_at"] = value
            return self.listing([run])

        def without(run, *keys):
            return {k: v for k, v in run.items() if k not in keys}

        def app_of(value):
            run = dict(ok)
            run["app"] = value
            return self.listing([run])

        bad = {
            "error": "fail",
            "empty": "empty",
            "bad json": "bad_json",
            "no body keys": {},
            "a list": [],
            "check_runs missing": {"total_count": 1},
            "check_runs not a list": {"total_count": 1, "check_runs": "x"},
            "total_count missing": {"check_runs": [ok]},
            "total_count a string": {"total_count": "1", "check_runs": [ok]},
            "total_count a float": {"total_count": 1.0, "check_runs": [ok]},
            "total_count a bool": {"total_count": True, "check_runs": [ok]},
            "total_count null": {"total_count": None, "check_runs": [ok]},
            "total_count 0 with runs": {"total_count": 0, "check_runs": [ok]},
            "total_count negative": {"total_count": -1, "check_runs": [ok]},
            "total_count greater than the runs": {"total_count": 2, "check_runs": [ok]},
            "total_count greater (a hidden page)": {"total_count": 150, "check_runs": [ok]},
            "total_count less than the runs": {"total_count": 1, "check_runs": [ok, dict(ok, id=5)]},
            "total_count positive with no run": {"total_count": 1, "check_runs": []},
            "more than one page": {"total_count": 101, "check_runs": [dict(ok, id=100 + i, name="lint") for i in range(101)]},
            "a member that is no object": {"total_count": 2, "check_runs": [ok, "x"]},
            "rust run without app": self.listing([without(ok, "app")]),
            "rust run with app null": app_of(None),
            "rust run with app a string": app_of("github-actions"),
            "rust run with app without id": app_of({"slug": "github-actions"}),
            "rust run with app id null": app_of({"id": None, "slug": "github-actions"}),
            "rust run with app id a string": app_of({"id": "15368"}),
            "id zero": self.listing([self.head_run(pr_head, run_id=0)]),
            "id a string": self.listing([self.head_run(pr_head, run_id="12")]),
            "started_at missing": self.listing([check_run(head_sha=pr_head)]),
            "started_at null": bad_start(None),
            "started_at empty": bad_start(""),
            "started_at a number": bad_start(1765929600),
            "started_at not RFC 3339": bad_start("2026-12-17 01:00:00"),
            "started_at with an offset": bad_start("2026-12-17T10:00:00+09:00"),
            "started_at without a zone": bad_start("2026-12-17T01:00:00"),
            "started_at impossible": bad_start("2026-13-40T25:61:61Z"),
            "started_at lowercase": bad_start("2026-12-17t01:00:00z"),
        }
        for label, resp in bad.items():
            with self.subTest(runs=label):
                self.assert_not_checked(self.head_form(pr_head, with_rust(resp)), "read_failed")
        # a run of another name or of another app id is ignored (even when it has no app), not a doubt
        other = [dict(without(ok, "app"), name="lint"), self.head_run(pr_head, app_id=99999, run_id=2), ok]
        self.assertTrue(self.head_form(pr_head, with_rust(self.listing(other))).stdout.startswith("checked "))
        # a fractional second is an RFC 3339 UTC time
        run = self.head_run(pr_head, run_id=self.RUST_ID, started_at="2026-12-17T01:00:00.250Z")
        self.assertTrue(self.head_form(pr_head, with_rust(self.listing([run]))).stdout.startswith("checked "))
        # the read of the annotations fails the same way
        key = f"annotations:{self.RUST_ID}"
        for resp in ("fail", "empty", "bad_json"):
            with self.subTest(read=key, resp=resp):
                self.assert_not_checked(self.head_form(pr_head, dict(good, **{key: resp})), "read_failed")
        many = lambda n: [self.note("x", title="o")] * (n - 1) + [self.note(self.TREE)]
        notes_bad = {
            "an object": {"message": self.TREE},
            "a string": "x",
            "a member that is no object": ["x"],
            "50 annotations": many(50),
            "100 annotations": many(100),
        }
        for label, resp in notes_bad.items():
            with self.subTest(annotations=label):
                self.assert_not_checked(self.head_form(pr_head, dict(good, **{key: resp})), "read_failed")
        self.assertTrue(self.head_form(pr_head, dict(good, **{key: many(49)})).stdout.startswith("checked "))

    def test_head_form_a_newer_skipped_run_does_not_hide_an_earlier_success(self):
        pr_head = "d" * 40
        runs = [
            self.head_run(pr_head, run_id=self.RUST_ID, started_at="2026-12-17T01:00:00Z"),
            self.head_run(pr_head, conclusion="skipped", run_id=2, started_at="2026-12-17T02:00:00Z"),
        ]
        for order in (runs, runs[::-1]):
            r = self.head_form(pr_head, self.evidence(pr_head, rust=order))
            self.assertEqual(r.stdout, f"checked {pr_head} {self.RUST_ID} {self.TREE}\n")
        # A skipped run is no evidence of a pass either: success, then failure, then skipped is not a pass.
        runs3 = [
            self.head_run(pr_head, run_id=1, started_at="2026-12-17T01:00:00Z"),
            self.head_run(pr_head, conclusion="failure", run_id=2, started_at="2026-12-17T02:00:00Z"),
            self.head_run(pr_head, conclusion="skipped", run_id=3, started_at="2026-12-17T03:00:00Z"),
        ]
        self.assert_not_checked(self.head_form(pr_head, self.evidence(pr_head, rust=runs3)), "not_passed")

    def test_head_form_orders_runs_by_start_not_by_completion(self):
        pr_head = "9" * 40
        # An earlier-started success that finishes later must not hide a newer-started failure.
        runs = [
            self.head_run(pr_head, run_id=1, started_at="2026-12-17T01:00:00Z", completed_at="2026-12-17T09:00:00Z"),
            self.head_run(pr_head, conclusion="failure", run_id=2, started_at="2026-12-17T02:00:00Z", completed_at="2026-12-17T03:00:00Z"),
        ]
        for order in (runs, runs[::-1]):
            self.assert_not_checked(self.head_form(pr_head, self.evidence(pr_head, rust=order)), "not_passed")
        # The newer-started success after an earlier failure that finished later passes.
        runs = [
            self.head_run(pr_head, conclusion="failure", run_id=1, started_at="2026-12-17T01:00:00Z", completed_at="2026-12-17T09:00:00Z"),
            self.head_run(pr_head, run_id=self.RUST_ID, started_at="2026-12-17T02:00:00Z", completed_at="2026-12-17T03:00:00Z"),
        ]
        r = self.head_form(pr_head, self.evidence(pr_head, rust=runs))
        self.assertEqual(r.stdout, f"checked {pr_head} {self.RUST_ID} {self.TREE}\n")

    def test_head_form_has_no_cache_exemption_and_no_second_parent_rule(self):
        # The commit form exempts a change of Cargo.lock; the head form asks for the evidence of the tested tree only.
        head = commit_file(self.repo, "Cargo.lock", "v1\n", "lock")
        r_commit = self.run_script({head: {"check_runs": [check_run()]}})
        self.assertEqual(r_commit.stdout, "not_checked cache_exempt\n")
        r_head = self.head_form(head, self.evidence(head))
        self.assertEqual(r_head.stdout, f"checked {head} {self.RUST_ID} {self.TREE}\n")

        git(self.repo, "checkout", "-q", "-b", "feature")
        p2 = commit_file(self.repo, "src.txt", "hello\n", "pr head")
        git(self.repo, "checkout", "-q", "main")
        git(self.repo, "-c", "user.name=t", "-c", "user.email=t@e", "merge", "--no-ff", "-qm", "merge", "feature")
        merge = git(self.repo, "rev-parse", "HEAD")
        responses = {merge: {"check_runs": []}, p2: {"check_runs": [check_run()]}}
        self.assertEqual(self.run_script(responses).stdout, f"checked {p2}\n")
        self.assert_not_checked(self.head_form(merge, dict(responses, **{merge: self.listing([])})), "not_passed")

    def test_head_form_needs_no_checkout_and_rejects_a_bad_argument(self):
        pr_head = "e" * 40
        empty = self.tmp / "empty"
        empty.mkdir()
        r = self.run_script(self.evidence(pr_head), cwd=empty, args=(pr_head, self.TREE))
        self.assertEqual((r.returncode, r.stdout), (0, f"checked {pr_head} {self.RUST_ID} {self.TREE}\n"))
        r_norepo = self.run_script(self.evidence(pr_head), repo_slug=None, args=(pr_head, self.TREE))
        self.assertEqual((r_norepo.returncode, r_norepo.stdout), (0, "not_checked missing_repository\n"))
        for args in (("HEAD",), (pr_head,), (pr_head, "T" * 40), (pr_head, "a" * 39), ("A" * 40, self.TREE), (pr_head, self.TREE, pr_head)):
            with self.subTest(args=args):
                r_bad = self.run_script({}, args=args)
                self.assertEqual((r_bad.returncode, r_bad.stdout), (2, ""))
                self.assertIn("usage:", r_bad.stderr)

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
        self.assertNotIn(": write", perms)

        on_block = "\n".join(top_section(self.text, "on"))
        self.assertIn("schedule:", on_block)
        cron_match = re.search(r"^\s*-\s*cron:\s*['\"]([^'\"]+)['\"]", on_block, re.MULTILINE)
        self.assertIsNotNone(cron_match, "missing cron: entry under on.schedule")
        self.assertEqual(cron_match.group(1), "0 3 * * 1")
        scope = "\n".join(self.jobs["scope"])
        self.assertEqual(scope.count("ci/tree-checked.sh"), self.text.count("ci/tree-checked.sh"))
        self.assertEqual(
            [m for m in re.findall(r"bash ci/tree-checked\.sh[^)]*", scope)],
            ["bash ci/tree-checked.sh", 'bash ci/tree-checked.sh "$PR_HEAD_SHA" "$TESTED_TREE"', 'bash ci/tree-checked.sh "$GITHUB_SHA" "$TESTED_TREE"'],
        )
        self.assertEqual(self.text.count("fetch-depth: ${{ github.event_name != 'pull_request' && github.event_name != 'workflow_dispatch' && 2 || 0 }}"), 7)
        self.assertNotIn("fetch-depth: ${{ github.event_name != 'pull_request' && 2 || 0 }}", self.text)
        self.assertIn("PR_HEAD_SHA: ${{ github.event.pull_request.head.sha }}", scope)
        self.assertIn("GH_TOKEN: ${{ github.token }}", scope)
        for name in ("python", "lint", "test", "engine", "engine-tree", "engine-pg"):
            with self.subTest(job=name):
                job_text = "\n".join(self.jobs[name])
                self.assertRegex(job_text, r"(?m)^    needs: .*scope")
                self.assertRegex(job_text, r"(?m)^    if: .*needs.scope.outputs.skip == 'false'")

    # spec: specs/ap/ci.md#R1
    def test_r1_scope_asks_tree_checked_for_the_commit_of_each_event(self):
        step = next(s for s in job_steps(self.jobs["scope"]) if "        id: tree-checked" in s)
        script = "\n".join(line[10:] for line in step[step.index("        run: |") + 1:])
        with tempfile.TemporaryDirectory(prefix="scope-tree-checked.") as td:
            root = Path(td)
            (root / "ci").mkdir()
            # A stand-in that answers `checked <argument or none>` and records its arguments.
            (root / "ci" / "tree-checked.sh").write_text(
                'echo "$*" >> calls.log\nif [ "${FAKE_ANSWER:-checked}" = checked ]; then echo "checked ${1:-HEAD} 4711"; else echo "not_checked not_passed"; fi\n',
                encoding="utf-8",
            )
            pr_head, sha, tree = "1" * 40, "2" * 40, "4" * 40
            cases = [
                # event, ref, called with, skip
                ("push", "refs/heads/main", [""], "true"),
                ("push", "refs/heads/train/m1", None, "false"),  # a train candidate is never skipped
                ("push", "refs/heads/other", None, "false"),
                ("pull_request", "refs/pull/7/merge", [f"{pr_head} {tree}"], "true"),
                ("workflow_dispatch", "refs/heads/feature", [f"{sha} {tree}"], "true"),
                ("schedule", "refs/heads/main", None, "false"),
            ]
            for event, ref, called, skip in cases:
                for answer in ("checked", "no"):
                    with self.subTest(event=event, ref=ref, answer=answer):
                        (root / "calls.log").unlink(missing_ok=True)
                        out = root / "out"
                        out.unlink(missing_ok=True)
                        summary = root / "summary"
                        summary.unlink(missing_ok=True)
                        env = dict(
                            os.environ, GITHUB_EVENT_NAME=event, GITHUB_REF=ref, GITHUB_SHA=sha, GITHUB_STEP_SUMMARY=str(summary), TESTED_TREE=tree,
                            PR_HEAD_SHA=pr_head if event == "pull_request" else "",
                            GITHUB_OUTPUT=str(out), FAKE_ANSWER=answer,
                        )
                        r = subprocess.run(["bash", "-c", script], cwd=root, env=env, capture_output=True, text=True)
                        self.assertEqual(r.returncode, 0, r.stderr)
                        logged = (root / "calls.log").read_text().splitlines() if (root / "calls.log").exists() else None
                        self.assertEqual(logged, called)
                        expected_skip = skip if answer == "checked" else "false"
                        self.assertEqual(out.read_text(), f"skip={expected_skip}\n")

    # spec: specs/ap/ci.md#R5
    def test_r5_aggregate_requires_exact_scope_results(self):
        rust = self.jobs["rust"]
        rust_text = "\n".join(rust)
        self.assertIn("    name: rust", rust)
        self.assertIn("    needs: [scope, engine-tree, python, lint, test, engine, engine-pg]", rust)
        self.assertIn(
            "    if: always() && (github.event_name != 'pull_request' || github.event.pull_request.draft == false)", rust
        )
        step = job_steps(rust)[0]
        script = "\n".join(line[10:] for line in step[step.index("        run: |") + 1:])
        jobs = ("SCOPE", "ENGINE_TREE", "PYTHON", "LINT", "TEST", "ENGINE", "ENGINE_PG")
        scenarios = [
            ("true", "", "", ("success", "skipped", "skipped", "skipped", "skipped", "skipped", "skipped")),
            ("false", "false", "false", ("success", "skipped", "skipped", "success", "skipped", "skipped", "skipped")),
            ("false", "true", "false", ("success", "success", "success", "success", "success", "skipped", "skipped")),
            ("false", "true", "true", ("success",) * 7),
        ]
        for skip, run_rust, engine_changed, results in scenarios:
            env = dict(os.environ, SKIP=skip, RUN_RUST=run_rust, ENGINE_CHANGED=engine_changed, COMMIT="3" * 40, TESTED_TREE="4" * 40)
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
            # The same for the tested tree the aggregate annotates: a run that did not skip needs 40 hex.
            for tree in ("", "4" * 39, "G" * 40, "4" * 40 + "0"):
                self.assertEqual(run({"TESTED_TREE": tree}).returncode == 0, skip == "true", (skip, tree))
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
