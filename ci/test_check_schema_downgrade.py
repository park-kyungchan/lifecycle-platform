"""Hermetic unit and CLI tests for ci/check-schema-downgrade.py."""
from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
GUARD = REPO / "ci" / "check-schema-downgrade.py"


def _load_guard():
    spec = importlib.util.spec_from_file_location("check_schema_downgrade", str(GUARD))
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class CheckSchemaDowngradeTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name) / "schema_repo"
        self.schema = self.repo / "ontology" / "work.schema.json"
        self.schema.parent.mkdir(parents=True)
        self.git_env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        self._git("init")
        self._git("config", "user.name", "test")
        self._git("config", "user.email", "test@example.com")

    def _git(self, *args: str):
        return subprocess.run(
            ["git", "-C", str(self.repo), *args],
            check=True,
            capture_output=True,
            text=True,
            env=self.git_env,
        )

    def _commit_version(self, version: int):
        self.schema.write_text(f'{{"version": {version}}}\n', encoding="utf-8")
        self._git("add", "ontology/work.schema.json")
        self._git("commit", "-m", f"v{version}")

    # spec: specs/ap/archive.md#R49
    def test_forward_equal_and_downgrade_versions(self):
        mod = _load_guard()
        self._commit_version(58)
        self._commit_version(59)

        # Forward 58 -> 59 passes.
        ok, msg = mod.check(self.repo, "HEAD~1")
        self.assertTrue(ok, msg)

        # Equal 59 -> 59 passes.
        ok_eq, msg_eq = mod.check(self.repo, "HEAD")
        self.assertTrue(ok_eq, msg_eq)

        # Working-tree downgrade 58 -> 57 is refused via both API and CLI.
        self.schema.write_text('{"version": 57}\n', encoding="utf-8")
        ok_down, msg_down = mod.check(self.repo, "HEAD~1")
        self.assertFalse(ok_down, msg_down)
        self.assertIn("REFUSED downgrade", msg_down)

        cli_down = subprocess.run(
            [sys.executable, "-I", "-B", str(GUARD), "--base-ref", "HEAD~1", str(self.repo)],
            capture_output=True,
            text=True,
            env=self.git_env,
        )
        self.assertEqual(cli_down.returncode, 1, cli_down.stdout + cli_down.stderr)
        self.assertIn("REFUSED downgrade", cli_down.stdout)

    # spec: specs/ap/archive.md#R49
    def test_cli_requires_base_ref_and_fails_closed_on_invalid_ref(self):
        self._commit_version(58)

        missing = subprocess.run(
            [sys.executable, "-I", "-B", str(GUARD), str(self.repo)],
            capture_output=True,
            text=True,
            env=self.git_env,
        )
        self.assertNotEqual(missing.returncode, 0, missing.stdout + missing.stderr)

        bad_ref = subprocess.run(
            [sys.executable, "-I", "-B", str(GUARD), "--base-ref", "nonexistent-ref", str(self.repo)],
            capture_output=True,
            text=True,
            env=self.git_env,
        )
        self.assertEqual(bad_ref.returncode, 2, bad_ref.stdout + bad_ref.stderr)

        flag_ref = subprocess.run(
            [sys.executable, "-I", "-B", str(GUARD), "--base-ref", "--help", str(self.repo)],
            capture_output=True,
            text=True,
            env=self.git_env,
        )
        self.assertEqual(flag_ref.returncode, 2, flag_ref.stdout + flag_ref.stderr)

    # spec: specs/ap/archive.md#R49
    def test_absent_schema_at_base_ref_passes(self):
        mod = _load_guard()
        (self.repo / "README.md").write_text("init\n", encoding="utf-8")
        self._git("add", "README.md")
        self._git("commit", "-m", "init without schema")
        self._commit_version(58)

        ok, msg = mod.check(self.repo, "HEAD~1")
        self.assertTrue(ok, msg)


if __name__ == "__main__":
    unittest.main()
