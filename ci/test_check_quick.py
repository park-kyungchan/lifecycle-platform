"""Tests of `./check quick` and `./check touched` (specs/ap/check.md R54, R55) on scratch repositories, with fakes of
the static checks, of cargo and of the engine."""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
STATIC = ("check-content", "check-host", "check-policy-model-lists", "check-map", "check-spec-trace", "check-citations",
          "check-schema-use", "skips")
LISTS = ("test_gate_files.py", "test_ci_lists.py", "test_workflow_hygiene.py", "test_observatory_units.py")
STEP = """import os, sys
with open(os.environ["STEP_LOG"], "a") as log:
    log.write(" ".join(["%s", *sys.argv[1:2]]) + "\\n")
sys.exit("broken@%s" if os.environ.get("BREAK") == "%s" else 0)
"""
UNIT = """import os, unittest
class T(unittest.TestCase):
    def test_gate_files_list_is_valid_and_whole(self): self.note()
    def test_shards_cover_every_ap_test_binary_once_and_match_workflow(self): self.note()
    def test_no_rust_source_reads_a_path_in_the_no_test_set(self): self.note()
    def note(self):
        with open(os.environ["STEP_LOG"], "a") as log:
            log.write("%s\\n")
"""
CARGO = """#!/bin/sh
echo "cargo in $(basename "$PWD"), engine ${ONT_BIN:-none}: $*" >> "$STEP_LOG"
[ "${BREAK:-}" != "$1" ]
"""


class CheckQuickTest(unittest.TestCase):
    def setUp(self):
        top = Path(tempfile.mkdtemp(prefix="check-quick-test."))
        self.addCleanup(shutil.rmtree, top, True)
        self.repo, self.log, bin_dir = top / "repo", top / "log", top / "bin"
        bin_dir.mkdir()
        (bin_dir / "cargo").write_text(CARGO)
        (bin_dir / "cargo").chmod(0o755)
        self.env = {"PATH": f"{bin_dir}:{os.environ['PATH']}", "HOME": str(top), "STEP_LOG": str(self.log), "CI": "true",
                    "TMPDIR": str(top), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}
        files = {f"ci/{n}.py": STEP % (n, n, n) for n in STATIC}
        files |= {f"ci/{n}": UNIT % n for n in LISTS}
        files |= {"ci/engine.sh": "echo /fake/ont\n", "ci/test_ap_academy_move.py": "", "tests/test_x.py": UNIT % "x",
                  "crates/ap/src/run.rs": "", "crates/ap/tests/run.rs": "", "crates/ap/tests/roles.rs": "",
                  "crates/ap/tests/scope.rs": "", "engine/src/lib.rs": "", "ontology/work.schema.json": "{}"}
        self.put(files)
        shutil.copy2(REPO / "check", self.repo / "check")
        self.git("init", "-q", "-b", "main")
        self.commit()
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")

    def put(self, files):
        for rel, text in files.items():
            (self.repo / rel).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / rel).write_text(text)

    def git(self, *words):
        return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *words], cwd=self.repo,
                              env=self.env, check=True, capture_output=True, text=True).stdout.strip()

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "x")

    def check(self, mode, **more):
        self.log.write_text("")
        p = subprocess.run(["./check", mode], cwd=self.repo, env={**self.env, **more}, capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr, self.log.read_text().splitlines()

    def noted(self):
        note = self.repo / ".git" / "quick-ok"
        return note.read_text().split() if note.exists() else []

    # spec: specs/ap/check.md#R54
    def test_quick_wraps_first_runs_the_static_checks_and_the_lists_and_notes_the_green_tree(self):
        code, out, steps = self.check("quick")
        self.assertEqual((code, out.splitlines()[-1]), (0, "check: ok (quick)"), out)
        self.assertEqual(steps[0], "check-spec-trace --wrap")
        self.assertEqual({s.split()[0] for s in steps}, {*STATIC, *LISTS})
        self.assertEqual(self.noted(), [self.git("rev-parse", "HEAD^{tree}")])
        self.assertNotIn("next", out)

    # spec: specs/ap/check.md#R54
    def test_quick_notes_no_tree_that_failed_or_is_not_staged(self):
        code, out, _ = self.check("quick", BREAK="check-host")
        self.assertEqual((code, self.noted()), (1, []), out)
        self.assertIn("python_step_failed@check: python3 -I -B ci/check-host.py", out)
        self.put({"crates/ap/src/run.rs": "// more\n", "ontology/work.schema.json": "{ }"})
        code, out, _ = self.check("quick")
        self.assertEqual((code, self.noted()), (0, []), out)
        self.assertIn("not noted for the push", out)
        # What only the PC or the pull request can show is named.
        self.assertIn("ap check . -- ./check touched", out)
        self.assertIn("ontology/try", out)
        self.commit()
        self.check("quick")
        self.assertEqual(self.noted(), [self.git("rev-parse", "HEAD^{tree}")])

    # spec: specs/ap/check.md#R54
    def test_quick_notes_no_tree_with_untracked_files_and_names_them(self):
        self.put({"crates/ap/tests/foo.rs": "// untracked\n", "docs/note.md": "untracked\n"})
        code, out, steps = self.check("quick")
        self.assertEqual((code, out.splitlines()[-1]), (0, "check: ok (quick)"), out)
        self.assertEqual({s.split()[0] for s in steps}, {*STATIC, *LISTS})
        self.assertEqual(self.noted(), [], out)
        self.assertIn("crates/ap/tests/foo.rs", out)
        self.assertIn("docs/note.md", out)

    # spec: specs/ap/check.md#R54
    def test_quick_notes_no_tree_when_a_file_is_staged_during_the_run(self):
        self.put({
            "ci/check-host.py": (
                "import os, subprocess\n"
                "with open(os.environ['STEP_LOG'], 'a') as log:\n"
                "    log.write('check-host\\n')\n"
                "open('crates/ap/src/run.rs', 'w').write('// staged mid-run\\n')\n"
                "subprocess.run(['git', 'add', 'crates/ap/src/run.rs'], check=True)\n"
            ),
        })
        self.commit()
        code, out, _ = self.check("quick")
        self.assertEqual((code, self.noted()), (0, []), out)
        self.assertIn("index changed", out)

    # spec: specs/ap/check.md#R54
    def test_quick_exits_nonzero_and_notes_nothing_when_step_list_fails(self):
        (self.repo / "ci" / "test_ap_academy_move.py").unlink()
        self.commit()
        code, out, _ = self.check("quick")
        self.assertNotEqual(code, 0, out)
        self.assertEqual(self.noted(), [], out)
        self.assertIn("split_test_missing@check", out)
        self.assertNotIn("check: ok (quick)", out)

    # spec: specs/ap/check.md#R55
    def test_touched_runs_clippy_before_the_tests_that_the_change_touches(self):
        self.assertEqual(self.check("touched")[::2], (0, []))
        self.put({"crates/ap/src/run.rs": "// more\n", "engine/src/lib.rs": "// more\n", "tests/test_x.py": UNIT % "y",
                  "ci/test_question_set.py": "raise SystemExit(1)\n"})
        code, out, steps = self.check("touched")
        self.assertEqual(code, 0, out)
        self.assertEqual(steps, [
            "cargo in engine, engine none: clippy --workspace --all-targets --locked",
            "cargo in repo, engine /fake/ont: clippy --workspace --all-targets --locked",
            "cargo in repo, engine /fake/ont: test --locked -p ap --no-fail-fast --test roles --test run --test scope", "y", "y", "y"])
        self.assertIn("left to the hosted check: ci/test_question_set.py", out)
        # One compile error ends it.
        code, out, steps = self.check("touched", BREAK="clippy")
        self.assertEqual((code, len(steps)), (1, 1), out)
        self.git("update-ref", "-d", "refs/remotes/origin/main")
        code, out, steps = self.check("touched")
        self.assertEqual((code, steps), (2, []))
        self.assertIn("no_base@check", out)

    # spec: specs/ap/check.md#R55
    def test_touched_exits_nonzero_when_git_diff_fails(self):
        real_git = shutil.which("git")
        fake_dir = self.repo.parent / "git-fail-bin"
        fake_dir.mkdir()
        fake_git = fake_dir / "git"
        fake_git.write_text(f'#!/bin/sh\nfor a in "$@"; do [ "$a" = diff ] && exit 128; done\nexec {real_git} "$@"\n')
        fake_git.chmod(0o755)
        code, out, _ = self.check("touched", PATH=f"{fake_dir}:{self.env['PATH']}")
        self.assertNotEqual(code, 0, out)
        self.assertNotIn("check: ok (touched)", out)


if __name__ == "__main__":
    unittest.main()
