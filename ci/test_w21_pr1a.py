"""Hermetic verification suite for Wave 21 PR-1a (Design v8 + §0.3 + §0.3.1 R9-E1/R9-E2).

Covers:
- Local clean skip for `./check python-pg` and `./check engine-pg`
- Local external `ONT_PG_TEST_*` rejection (including empty values via variable presence, R9-E2c)
- `AP_REQUIRE_PG_TESTS=1` without `--ci-ephemeral-pg` rejection for BOTH modes (R9-E2a)
- Direct Python `tests/test_kcpalantir_feed.py` 3-state truth table (R9-E1, R9-E2b, 0 psql calls)
- CI `--ci-ephemeral-pg` negative fixtures (missing/mismatched run_attempt, run_id, job, symlink,
  non-0600 mode, ONT_PG_TEST_DSN, URI/keyword DB, bad host, has_nonce=f, has_prod_dbs=t)
- Independent `PG*` scrub proofs in both Bash `./check --ci-ephemeral-pg` and Python `setUpClass`
- MF-5 3-condition `Test NO` negative control (fetch-depth 0 vs depth-2 SHA checkout)
- E2E-7 dispatch draft/null-metadata/SHA-mismatch + PR-body fetch failure guards
- R3-MF-2 unified `push` `BASE_SHA` for multi-commit `main`, multi-commit `train/**`, and brand-new `train/**`
- E2E-9 effective lane selection (`run_rust_tests` emitted for `scripts/**` and `tests/**`)
- SF-2 dual concurrent `./check python` worker isolation
"""
from __future__ import annotations

import importlib.util
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import yaml

REPO = Path(__file__).resolve().parent.parent
CHECK = REPO / "check"
WORKFLOW = REPO / ".github" / "workflows" / "rust.yml"
FEED_TEST = REPO / "tests" / "test_kcpalantir_feed.py"
RESOLVE_SCOPE = REPO / "ci" / "resolve-scope.py"


def _load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


def _clean_env(**overrides: str) -> dict[str, str]:
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("PG", "ONT_PG_TEST_", "GITHUB_", "RUNNER_"))
        and k not in ("AP_REQUIRE_PG_TESTS", "CHECK_SKIPS", "CHECK_SKIPS_KEEP")
    }
    env.update(overrides)
    return env


def _write_meta(runner_temp: Path, fields: dict[str, str], mode: int = 0o600) -> Path:
    meta = runner_temp / "ont-pg-ci-provisioner.meta"
    body = "".join(f"{k}={v}\n" for k, v in fields.items())
    meta.write_text(body, encoding="utf-8")
    os.chmod(meta, mode)
    return meta


def _make_fake_psql(bin_dir: Path, log_file: Path, response: str = "t|f") -> Path:
    psql = bin_dir / "psql"
    psql.write_text(
        f"""#!/usr/bin/env python3
import json, os, sys
record = {{
    "argv": sys.argv[1:],
    "pg_env": sorted(k for k in os.environ if k.startswith("PG")),
    "pgoptions": os.environ.get("PGOPTIONS"),
    "has_pw": "PGPASSWORD" in os.environ,
    "stdin": "" if "-c" in sys.argv[1:] else sys.stdin.read(),
}}
with open({str(log_file)!r}, "a", encoding="utf-8") as f:
    f.write(json.dumps(record) + "\\n")
print({response!r})
""",
        encoding="utf-8",
    )
    psql.chmod(0o755)
    return psql


class CheckPgModesTest(unittest.TestCase):
    def test_local_clean_skip_both_modes(self) -> None:
        for mode, skip_id in (("python-pg", "python-pg-ci-only"), ("engine-pg", "engine-pg-ci-only")):
            with self.subTest(mode=mode):
                cp = subprocess.run(
                    ["bash", str(CHECK), mode],
                    cwd=REPO,
                    env=_clean_env(),
                    capture_output=True,
                    text=True,
                    timeout=30,
                )
                self.assertEqual(cp.returncode, 0, cp.stdout + cp.stderr)
                first = json.loads(cp.stdout.splitlines()[0])
                self.assertEqual(
                    first,
                    {"mode": mode, "skipped": True, "reason": "ci_ephemeral_pg_container_required"},
                )
                self.assertIn(f"check: skipped {skip_id}", cp.stdout)
                self.assertEqual(cp.stdout.splitlines()[-1], f"check: ok ({mode})")

    def test_local_rejects_external_ont_pg_test_vars_including_empty(self) -> None:
        # R9-E2(c): empty string values must still trigger exit 2 via variable presence!
        for mode in ("python-pg", "engine-pg"):
            for var, val in (
                ("ONT_PG_TEST_HOST", "127.0.0.1"),
                ("ONT_PG_TEST_HOST", ""),
                ("ONT_PG_TEST_DB", ""),
                ("ONT_PG_TEST_DSN", ""),
                ("ONT_PG_TEST_CI_MODE", "1"),
            ):
                with self.subTest(mode=mode, var=var, val=val):
                    cp = subprocess.run(
                        ["bash", str(CHECK), mode],
                        cwd=REPO,
                        env=_clean_env(**{var: val}),
                        capture_output=True,
                        text=True,
                        timeout=30,
                    )
                    self.assertEqual(cp.returncode, 2, cp.stdout + cp.stderr)
                    self.assertIn("pg_test_external_env_forbidden@check", cp.stderr)

    def test_local_rejects_ap_require_pg_tests_without_ci_flag(self) -> None:
        # R9-E2(a): must exit 2 for BOTH python-pg AND engine-pg!
        for mode in ("python-pg", "engine-pg"):
            with self.subTest(mode=mode):
                cp = subprocess.run(
                    ["bash", str(CHECK), mode],
                    cwd=REPO,
                    env=_clean_env(AP_REQUIRE_PG_TESTS="1"),
                    capture_output=True,
                    text=True,
                    timeout=30,
                )
                self.assertEqual(cp.returncode, 2, cp.stdout + cp.stderr)
                self.assertIn("pg_test_ci_ephemeral_flag_required@check", cp.stderr)

    def test_ci_ephemeral_flag_rejected_on_other_modes(self) -> None:
        for mode in ("python", "content", "lint", "engine", "all"):
            with self.subTest(mode=mode):
                cp = subprocess.run(
                    ["bash", str(CHECK), mode, "--ci-ephemeral-pg"],
                    cwd=REPO,
                    env=_clean_env(),
                    capture_output=True,
                    text=True,
                    timeout=30,
                )
                self.assertEqual(cp.returncode, 2, cp.stdout + cp.stderr)

    def test_ci_ephemeral_negative_fixtures_and_pg_scrub(self) -> None:
        nonce = "a" * 32
        with tempfile.TemporaryDirectory(prefix="w21-ci-pg.") as td:
            root = Path(td)
            runner_temp = root / "runner_temp"
            runner_temp.mkdir()
            bin_dir = root / "bin"
            bin_dir.mkdir()
            log_file = root / "psql.log"
            _make_fake_psql(bin_dir, log_file, response="t|f")

            base_meta = {
                "run_id": "12345",
                "run_attempt": "2",
                "job": "python-pg",
                "host": "127.0.0.1",
                "port": "5432",
                "nonce": nonce,
            }
            base_env = _clean_env(
                PATH=f"{bin_dir}:{os.environ['PATH']}",
                GITHUB_ACTIONS="true",
                GITHUB_RUN_ID="12345",
                GITHUB_RUN_ATTEMPT="2",
                GITHUB_JOB="python-pg",
                RUNNER_TEMP=str(runner_temp),
                ONT_PG_TEST_HOST="127.0.0.1",
                ONT_PG_TEST_PORT="5432",
                ONT_PG_TEST_USER="postgres",
                ONT_PG_TEST_PASSWORD="throwaway-password",
                ONT_PG_TEST_DB="postgres",
                ONT_PG_TEST_NONCE=nonce,
                AP_REQUIRE_PG_TESTS="1",
            )

            cases = [
                ("mismatched_run_attempt", {"GITHUB_RUN_ATTEMPT": "3"}, base_meta, 0o600, "t|f", "pg_test_ci_provenance_failed"),
                ("mismatched_run_id", {"GITHUB_RUN_ID": "99999"}, base_meta, 0o600, "t|f", "pg_test_ci_provenance_failed"),
                ("mismatched_job", {"GITHUB_JOB": "other"}, base_meta, 0o600, "t|f", "pg_test_ci_provenance_failed"),
                ("bad_meta_mode", {}, base_meta, 0o644, "t|f", "pg_test_ci_provenance_failed"),
                ("setuid_meta_mode", {}, base_meta, 0o4600, "t|f", "pg_test_ci_provenance_failed"),
                ("oversized_meta", {}, {**base_meta, "pad": "x" * 9000}, 0o600, "t|f", "exceeds 8192"),
                ("dsn_set", {"ONT_PG_TEST_DSN": "postgresql://127.0.0.1/x"}, base_meta, 0o600, "t|f", "pg_test_dsn_unsupported"),
                ("uri_db", {"ONT_PG_TEST_DB": "postgresql://127.0.0.1/postgres"}, base_meta, 0o600, "t|f", "pg_test_config_invalid"),
                ("kw_db", {"ONT_PG_TEST_DB": "host=127.0.0.1"}, base_meta, 0o600, "t|f", "pg_test_config_invalid"),
                ("prod_db_name", {"ONT_PG_TEST_DB": "work"}, base_meta, 0o600, "t|f", "pg_test_config_invalid"),
                ("bad_host", {"ONT_PG_TEST_HOST": "10.0.0.5"}, {**base_meta, "host": "10.0.0.5"}, 0o600, "t|f", "pg_test_config_invalid"),
                ("has_nonce_false", {}, base_meta, 0o600, "f|f", "pg_test_cluster_nonce_failed"),
                ("has_prod_dbs_true", {}, base_meta, 0o600, "t|t", "pg_test_cluster_nonce_failed"),
            ]
            for label, env_over, meta_fields, mode, resp, expected_err in cases:
                with self.subTest(case=label):
                    log_file.unlink(missing_ok=True)
                    _make_fake_psql(bin_dir, log_file, response=resp)
                    _write_meta(runner_temp, meta_fields, mode=mode)
                    env = dict(base_env, **env_over)
                    cp = subprocess.run(
                        ["bash", str(CHECK), "python-pg", "--ci-ephemeral-pg"],
                        cwd=REPO,
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=30,
                    )
                    self.assertEqual(cp.returncode, 2, cp.stdout + cp.stderr)
                    self.assertIn(expected_err, cp.stderr)

            # Symlinked metadata file must be rejected (O_NOFOLLOW).
            with self.subTest(case="symlink_meta"):
                real_meta = root / "real.meta"
                real_meta.write_text("".join(f"{k}={v}\n" for k, v in base_meta.items()), encoding="utf-8")
                os.chmod(real_meta, 0o600)
                meta_path = runner_temp / "ont-pg-ci-provisioner.meta"
                meta_path.unlink(missing_ok=True)
                meta_path.symlink_to(real_meta)
                cp = subprocess.run(
                    ["bash", str(CHECK), "python-pg", "--ci-ephemeral-pg"],
                    cwd=REPO,
                    env=base_env,
                    capture_output=True,
                    text=True,
                    timeout=30,
                )
                self.assertEqual(cp.returncode, 2, cp.stdout + cp.stderr)
                self.assertIn("pg_test_ci_provenance_failed", cp.stderr)
                meta_path.unlink()

            # Bash PG* scrub proof: poisoned PGHOSTADDR/PGPASSFILE/PGSERVICE never reach fake psql.
            with self.subTest(case="bash_pg_scrub"):
                log_file.unlink(missing_ok=True)
                _make_fake_psql(bin_dir, log_file, response="f|f")
                _write_meta(runner_temp, base_meta, mode=0o600)
                poison = dict(
                    base_env,
                    PGHOSTADDR="10.99.99.99",
                    PGPASSFILE="/nonexistent/passfile",
                    PGSERVICE="poison",
                )
                cp = subprocess.run(
                    ["bash", str(CHECK), "python-pg", "--ci-ephemeral-pg"],
                    cwd=REPO,
                    env=poison,
                    capture_output=True,
                    text=True,
                    timeout=30,
                )
                self.assertEqual(cp.returncode, 2)
                self.assertIn("pg_test_cluster_nonce_failed", cp.stderr)
                rec = json.loads(log_file.read_text(encoding="utf-8").splitlines()[0])
                self.assertEqual(rec["pg_env"], ["PGOPTIONS", "PGPASSWORD"])
                self.assertEqual(rec["pgoptions"], "")
                self.assertTrue(rec["has_pw"])


class PythonFeedDefenseInDepthTest(unittest.TestCase):
    def setUp(self) -> None:
        self.mod = _load_module("test_kcpalantir_feed_w21", FEED_TEST)

    def test_r9_e1_absent_with_require_raises_before_psql(self) -> None:
        # R9-E2(b): zero psql calls when ONT_PG_TEST_* absent and AP_REQUIRE_PG_TESTS=1.
        with mock.patch.dict(os.environ, _clean_env(AP_REQUIRE_PG_TESTS="1"), clear=True), \
             mock.patch.object(self.mod, "_psql") as m_psql:
            with self.assertRaisesRegex(AssertionError, "ONT_PG_TEST_\\* configuration is absent"):
                self.mod.KcPalantirFeedPg17Test.setUpClass()
            m_psql.assert_not_called()

    def test_r9_e1_absent_without_require_skips(self) -> None:
        with mock.patch.dict(os.environ, _clean_env(), clear=True), \
             mock.patch.object(self.mod, "_psql") as m_psql:
            with self.assertRaises(unittest.SkipTest):
                self.mod.KcPalantirFeedPg17Test.setUpClass()
            m_psql.assert_not_called()

    def test_r9_e1_empty_var_raises_never_skips(self) -> None:
        with mock.patch.dict(os.environ, _clean_env(ONT_PG_TEST_HOST=""), clear=True), \
             mock.patch.object(self.mod, "_psql") as m_psql:
            with self.assertRaisesRegex(AssertionError, "ONT_PG_TEST_CI_MODE=1 required"):
                self.mod.KcPalantirFeedPg17Test.setUpClass()
            m_psql.assert_not_called()

    def test_python_in_process_pg_scrub(self) -> None:
        nonce = "b" * 32
        with tempfile.TemporaryDirectory(prefix="w21-py-scrub.") as td:
            rt = Path(td)
            meta = {
                "run_id": "7",
                "run_attempt": "1",
                "job": "python-pg",
                "host": "127.0.0.1",
                "port": "5432",
                "nonce": nonce,
            }
            _write_meta(rt, meta)
            poison = _clean_env(
                PGHOSTADDR="10.99.99.99",
                PGPASSFILE="/nonexistent/passfile",
                PGSERVICE="poison",
                ONT_PG_TEST_CI_MODE="1",
                ONT_PG_TEST_HOST="127.0.0.1",
                ONT_PG_TEST_PORT="5432",
                ONT_PG_TEST_USER="postgres",
                ONT_PG_TEST_PASSWORD="throwaway-password",
                ONT_PG_TEST_DB="postgres",
                ONT_PG_TEST_NONCE=nonce,
                GITHUB_ACTIONS="true",
                GITHUB_RUN_ID="7",
                GITHUB_RUN_ATTEMPT="1",
                GITHUB_JOB="python-pg",
                RUNNER_TEMP=str(rt),
            )
            seen_envs: list[list[str]] = []

            def fake_run(cmd, **kw):
                seen_envs.append(sorted(k for k in kw["env"] if k.startswith("PG")))
                return subprocess.CompletedProcess(cmd, 0, stdout="f|f\n", stderr="")

            with mock.patch.dict(os.environ, poison, clear=True), \
                 mock.patch.object(shutil, "which", return_value="/usr/bin/psql"), \
                 mock.patch.object(subprocess, "run", side_effect=fake_run):
                with self.assertRaisesRegex(AssertionError, "pg_test_cluster_nonce_failed"):
                    self.mod.KcPalantirFeedPg17Test.setUpClass()
                # Verify in-process scrub removed poisoned PG* from os.environ AND subprocess env.
                self.assertEqual([k for k in os.environ if k.startswith("PG")], [])
                self.assertEqual(seen_envs, [["PGOPTIONS", "PGPASSWORD"]])


class SeamEliminationWorkflowTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.wf = yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))
        cls.resolver = _load_module("resolve_scope_w21", RESOLVE_SCOPE)

    def test_e2e_9_python_scripts_bucket_emits_run_rust_tests(self) -> None:
        cfg = self.resolver.load_config(REPO / "ci" / "job-inputs.json")
        for path in ("scripts/foo.py", "tests/test_foo.py"):
            with self.subTest(path=path):
                res = self.resolver.resolve_paths([path], cfg)
                self.assertTrue(res["flags"]["run_rust_tests"], res)
                self.assertIn("python_scripts", res["matched_buckets"])

    def test_mf5_three_condition_test_no_negative_control(self) -> None:
        with tempfile.TemporaryDirectory(prefix="w21-mf5.") as td:
            root = Path(td)
            origin = root / "origin.git"
            seed = root / "seed"
            git_env = {
                "PATH": os.environ["PATH"],
                "HOME": str(root),
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": "/dev/null",
            }

            def git(cwd: Path, *args: str, check: bool = True):
                return subprocess.run(
                    ["git", *args], cwd=cwd, env=git_env, check=check, capture_output=True, text=True
                )

            git(root, "init", "--bare", "-b", "main", str(origin))
            seed.mkdir()
            git(seed, "init", "-b", "main")
            (seed / "a.txt").write_text("v1\n", encoding="utf-8")
            git(seed, "add", "a.txt")
            git(seed, "-c", "user.name=t", "-c", "user.email=t@e", "commit", "-m", "c1")
            (seed / "a.txt").write_text("v2\n", encoding="utf-8")
            git(seed, "-c", "user.name=t", "-c", "user.email=t@e", "commit", "-am", "c2")
            tip = git(seed, "rev-parse", "HEAD").stdout.strip()
            git(seed, "remote", "add", "origin", str(origin))
            git(seed, "push", "origin", "main")

            # Condition 1: full clone populates refs/remotes/origin/main -> ambient origin/main test PASSES.
            full = root / "full"
            git(root, "clone", str(origin), str(full))
            self.assertEqual(git(full, "rev-parse", "--verify", "refs/remotes/origin/main", check=False).returncode, 0)

            # Condition 2: depth-2 SHA checkout leaves refs/remotes/origin/main ABSENT -> ambient test FAILS.
            sha_co = root / "sha_co"
            sha_co.mkdir()
            git(sha_co, "init")
            git(sha_co, "remote", "add", "origin", str(origin))
            git(sha_co, "fetch", "--no-tags", "--depth=2", "origin", tip)
            git(sha_co, "checkout", "--detach", tip)
            self.assertNotEqual(git(sha_co, "rev-parse", "--verify", "refs/remotes/origin/main", check=False).returncode, 0)

            # Condition 3: hermetic HEAD^1 comparison PASSES under both checkouts.
            self.assertEqual(git(full, "rev-parse", "--verify", "HEAD^1", check=False).returncode, 0)
            self.assertEqual(git(sha_co, "rev-parse", "--verify", "HEAD^1", check=False).returncode, 0)

    def test_e2e_7_dispatch_concurrency_and_draft_and_pr_body_guards(self) -> None:
        conc = self.wf["concurrency"]["group"]
        self.assertIn("rust-dispatch-{0}-{1}", conc)

        scope_steps = {s.get("name"): s for s in self.wf["jobs"]["scope"]["steps"]}
        id_script = scope_steps["Check the head identity of the dispatched run"]["run"]
        self.assertIn("(.draft | tostring)", id_script)
        self.assertIn("draft_pr_disallowed@", id_script)

        py_steps = {s.get("name"): s for s in self.wf["jobs"]["python"]["steps"]}
        g_script = py_steps["Ontology Gates 1-3 (fail-closed)"]["run"]
        self.assertIn('workflow_dispatch', g_script)
        self.assertIn('pr_body_unread@', g_script)

        with tempfile.TemporaryDirectory(prefix="w21-e2e7.") as td:
            root = Path(td)
            repo = root / "repo"
            repo.mkdir()
            bin_dir = root / "bin"
            bin_dir.mkdir()
            git_env = {"PATH": os.environ["PATH"], "HOME": str(root), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}

            def git(*args: str):
                return subprocess.run(["git", *args], cwd=repo, env=git_env, check=True, capture_output=True, text=True).stdout.strip()

            git("init", "-q", "-b", "main")
            (repo / "a").write_text("base\n")
            git("add", "a")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "base")
            git("checkout", "-q", "-b", "feat")
            (repo / "b").write_text("head\n")
            git("add", "b")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "head")
            head = git("rev-parse", "HEAD")
            git("checkout", "-q", "main")
            git("-c", "user.name=t", "-c", "user.email=t@e", "merge", "--no-ff", "-qm", "merge", head)

            gh = bin_dir / "gh"
            gh.write_text('#!/bin/sh\necho "$FAKE_GH"\n', encoding="utf-8")
            gh.chmod(0o755)

            for fake, expected_rc, needle in (
                (f"{head}\ttrue\ttrue", 1, "draft_pr_disallowed"),
                (f"{head}\ttrue\tnull", 1, "head_unread"),
                (f"{head}\tnull\tfalse", 1, "head_unread"),
                (f"{head}\tfalse\tfalse", 1, "merge_conflict"),
                (f"{head}\ttrue\tfalse", 0, ""),
            ):
                with self.subTest(fake=fake):
                    env = dict(
                        git_env,
                        PATH=f"{bin_dir}:{os.environ['PATH']}",
                        FAKE_GH=fake,
                        GITHUB_REPOSITORY="o/r",
                        GITHUB_SHA=head,
                        INPUT_PULL_REQUEST="5",
                        INPUT_HEAD=head,
                    )
                    cp = subprocess.run(["bash", "-c", id_script], cwd=repo, env=env, capture_output=True, text=True)
                    self.assertEqual(cp.returncode, expected_rc, cp.stderr)
                    if needle:
                        self.assertIn(needle, cp.stderr)

    def test_r3_mf2_unified_push_base_sha_for_main_and_train(self) -> None:
        scope_steps = {s.get("name"): s for s in self.wf["jobs"]["scope"]["steps"]}
        script = scope_steps["Classify changed paths"]["run"]
        self.assertNotIn('refs/heads/train/*', script)

        with tempfile.TemporaryDirectory(prefix="w21-r3mf2.") as td:
            root = Path(td)
            origin = root / "origin.git"
            work = root / "work"
            bin_dir = root / "bin"
            bin_dir.mkdir()
            git_env = {"PATH": f"{bin_dir}:{os.environ['PATH']}", "HOME": str(root), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}

            def git(cwd: Path, *args: str):
                return subprocess.run(["git", *args], cwd=cwd, env=git_env, check=True, capture_output=True, text=True).stdout.strip()

            git(root, "init", "--bare", "-b", "main", str(origin))
            work.mkdir()
            git(work, "init", "-b", "main")
            (work / "ci").mkdir()
            shutil.copy2(REPO / "ci" / "job-inputs.json", work / "ci" / "job-inputs.json")
            git(work, "add", "ci/job-inputs.json")
            git(work, "-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "base")
            c0 = git(work, "rev-parse", "HEAD")
            (work / "ontology").mkdir()
            (work / "ontology" / "x.txt").write_text("schema\n")
            git(work, "add", "ontology/x.txt")
            git(work, "-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "c1")
            (work / "docs").mkdir()
            (work / "docs" / "note.md").write_text("doc\n")
            git(work, "add", "docs/note.md")
            git(work, "-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "c2")
            c2 = git(work, "rev-parse", "HEAD")
            git(work, "remote", "add", "origin", str(origin))
            git(work, "push", "origin", "main")

            # Shallow depth=2 checkout omits c0 locally so scope must exact-SHA fetch it.
            shallow = root / "shallow"
            shallow.mkdir()
            git(shallow, "init")
            git(shallow, "remote", "add", "origin", str(origin))
            git(shallow, "fetch", "--no-tags", "--depth=2", "origin", c2)
            git(shallow, "checkout", "--detach", c2)

            gh = bin_dir / "gh"
            gh.write_text(f'#!/bin/sh\necho "{c0}"\n', encoding="utf-8")
            gh.chmod(0o755)

            for label, ref, before in (
                ("multi_commit_main", "refs/heads/main", c0),
                ("multi_commit_train", "refs/heads/train/t1", c0),
                ("new_train_branch", "refs/heads/train/new", "0" * 40),
            ):
                with self.subTest(case=label):
                    out = root / f"out-{label}"
                    env = dict(
                        git_env,
                        BASE_SHA=before,
                        HEAD_SHA=c2,
                        GITHUB_EVENT_NAME="push",
                        GITHUB_REF=ref,
                        GITHUB_REPOSITORY="o/r",
                        GITHUB_OUTPUT=str(out),
                    )
                    cp = subprocess.run(["bash", "-c", script], cwd=shallow, env=env, capture_output=True, text=True)
                    self.assertEqual(cp.returncode, 0, cp.stderr)
                    kv = dict(line.split("=", 1) for line in out.read_text().splitlines() if "=" in line)
                    self.assertEqual(kv["base_sha"], c0)
                    self.assertEqual(kv["run_rust"], "true")
                    self.assertEqual(kv["engine_changed"], "true")
                    # Exact-SHA fetch must NOT create refs/remotes/origin/main.
                    rc = subprocess.run(
                        ["git", "rev-parse", "--verify", "refs/remotes/origin/main"],
                        cwd=shallow,
                        env=git_env,
                        capture_output=True,
                    ).returncode
                    self.assertNotEqual(rc, 0)

    def test_m3_gate3_dispatch_pr_body_fetch_and_failure(self) -> None:
        py_steps = {s.get("name"): s for s in self.wf["jobs"]["python"]["steps"]}
        script = py_steps["Ontology Gates 1-3 (fail-closed)"]["run"]
        with tempfile.TemporaryDirectory(prefix="w21-m3.") as td:
            root = Path(td)
            repo = root / "repo"
            bin_dir = root / "bin"
            (repo / "ci").mkdir(parents=True)
            (repo / "ontology").mkdir()
            bin_dir.mkdir()
            git_env = {"PATH": f"{bin_dir}:{os.environ['PATH']}", "HOME": str(root), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}

            def git(*args: str):
                return subprocess.run(["git", *args], cwd=repo, env=git_env, check=True, capture_output=True, text=True).stdout.strip()

            git("init", "-q", "-b", "main")
            for stub in (
                "check-schema-use.py",
                "check-schema-design.py",
                "check-schema-downgrade.py",
                "check-schema-criteria.py",
                "check-policy-model-lists.py",
            ):
                (repo / "ci" / stub).write_text("import sys; sys.exit(0)\n", encoding="utf-8")
            (repo / "ci" / "check-ontology-pr.py").write_text(
                "import os, sys\nprint('PR_BODY_SEEN=' + os.environ.get('PR_BODY', ''))\nsys.exit(0)\n",
                encoding="utf-8",
            )
            (repo / "ontology" / "work.schema.json").write_text("{}\n", encoding="utf-8")
            git("add", ".")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "base")
            base = git("rev-parse", "HEAD")
            (repo / "ontology" / "work.schema.json").write_text('{"v":2}\n', encoding="utf-8")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qam", "change")

            gh = bin_dir / "gh"
            gh.write_text('#!/bin/sh\nif [ "$FAKE_GH_FAIL" = "1" ]; then exit 1; fi\nprintf "mock-pr-body\\n"\n', encoding="utf-8")
            gh.chmod(0o755)

            # Empty BASE_SHA on workflow_dispatch must fail closed (H1).
            cp_empty = subprocess.run(
                ["bash", "-c", script],
                cwd=repo,
                env=dict(git_env, GITHUB_EVENT_NAME="workflow_dispatch", BASE_SHA="", INPUT_PULL_REQUEST="9", GITHUB_REPOSITORY="o/r", FAKE_GH_FAIL="0"),
                capture_output=True,
                text=True,
            )
            self.assertEqual(cp_empty.returncode, 1)
            self.assertIn("base_sha_missing@", cp_empty.stderr)

            # Successful PR body fetch invokes check-ontology-pr.py with fetched body.
            cp_ok = subprocess.run(
                ["bash", "-c", script],
                cwd=repo,
                env=dict(git_env, GITHUB_EVENT_NAME="workflow_dispatch", BASE_SHA=base, INPUT_PULL_REQUEST="9", GITHUB_REPOSITORY="o/r", FAKE_GH_FAIL="0"),
                capture_output=True,
                text=True,
            )
            self.assertEqual(cp_ok.returncode, 0, cp_ok.stderr)
            self.assertIn("PR_BODY_SEEN=mock-pr-body", cp_ok.stdout)

            # Failed PR body fetch exits 1 with pr_body_unread@.
            cp_fail = subprocess.run(
                ["bash", "-c", script],
                cwd=repo,
                env=dict(git_env, GITHUB_EVENT_NAME="workflow_dispatch", BASE_SHA=base, INPUT_PULL_REQUEST="9", GITHUB_REPOSITORY="o/r", FAKE_GH_FAIL="1"),
                capture_output=True,
                text=True,
            )
            self.assertEqual(cp_fail.returncode, 1)
            self.assertIn("pr_body_unread@", cp_fail.stderr)

    def test_sf2_dual_concurrent_default_jobs4_tmpdir_isolation(self) -> None:
        with tempfile.TemporaryDirectory(prefix="w21-sf2.") as td:
            root = Path(td)
            tmp_base = root / "tmp"
            tmp_base.mkdir()
            repo = root / "repo"
            for d in ("ci", "scripts", "tests", "github", "host/scripts"):
                (repo / d).mkdir(parents=True)
            shutil.copy2(CHECK, repo / "check")
            (repo / "ci" / "quarantine.py").write_text("", encoding="utf-8")
            log_file = root / "invocations.log"
            stub = f"""import fcntl, json, os, sys, time
rec = {{"run": os.environ["RUN_ID"], "tmpdir": os.environ.get("TMPDIR", ""), "pid": os.getpid(), "ts": time.monotonic()}}
with open({str(log_file)!r}, "a", encoding="utf-8") as f:
    fcntl.flock(f, fcntl.LOCK_EX)
    f.write(json.dumps(rec) + "\\n")
time.sleep(0.25)
"""
            for name in ("check-content", "check-host", "check-policy-model-lists", "check-map", "check-spec-trace", "check-citations", "check-schema-use", "check-schema-design", "skips"):
                (repo / "ci" / f"{name}.py").write_text(stub, encoding="utf-8")
            (repo / "scripts" / "test-ap-adhoc-run.py").write_text(stub, encoding="utf-8")
            (repo / "tests" / "test_a.py").write_text(
                stub + "\nimport unittest\nclass T(unittest.TestCase):\n    def test_ok(self): pass\n",
                encoding="utf-8",
            )
            (repo / "github" / "test_gh.py").write_text(
                stub + "\nimport unittest\nclass T(unittest.TestCase):\n    def test_ok(self): pass\n",
                encoding="utf-8",
            )
            (repo / "ci" / "test_ci.py").write_text(
                stub + "\nimport unittest\nclass T(unittest.TestCase):\n    def test_ok(self): pass\n",
                encoding="utf-8",
            )
            env_a = _clean_env(TMPDIR=str(tmp_base), RUN_ID="A")
            env_b = _clean_env(TMPDIR=str(tmp_base), RUN_ID="B")
            p_a = subprocess.Popen(["bash", str(repo / "check"), "python"], cwd=repo, env=env_a, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            p_b = subprocess.Popen(["bash", str(repo / "check"), "python"], cwd=repo, env=env_b, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            out_a, err_a = p_a.communicate(timeout=60)
            out_b, err_b = p_b.communicate(timeout=60)
            self.assertEqual(p_a.returncode, 0, out_a + err_a)
            self.assertEqual(p_b.returncode, 0, out_b + err_b)
            rows = [json.loads(ln) for ln in log_file.read_text(encoding="utf-8").splitlines() if ln.strip()]
            tmpdirs = [r["tmpdir"] for r in rows]
            self.assertEqual(len(tmpdirs), len(set(tmpdirs)), "every step across both runs must have a unique TMPDIR")
            roots_a = {str(Path(r["tmpdir"]).parent) for r in rows if r["run"] == "A"}
            roots_b = {str(Path(r["tmpdir"]).parent) for r in rows if r["run"] == "B"}
            self.assertEqual(len(roots_a), 1)
            self.assertEqual(len(roots_b), 1)
            self.assertNotEqual(roots_a, roots_b)
            # Zero leftover ap-check-python.* directories after both exit.
            leftovers = [p.name for p in tmp_base.iterdir() if p.name.startswith("ap-check-python.")]
            self.assertEqual(leftovers, [])


if __name__ == "__main__":
    unittest.main()
