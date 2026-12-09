"""Tests of ci/check-citations.py (specs/ap/check.md R28-R32).

Run: python3 -I -B -m unittest discover -s ci -p test_check_citations.py
"""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-citations.py")
ENV = {k: v for k, v in os.environ.items() if k != "CHECK_SKIPS"}
GIT = ["git", "-c", "user.name=t", "-c", "user.email=t@e", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"]


class CheckCitationsTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="citations-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.corpus = self.tmp / "corpus"
        self.repo = self.tmp / "repo"
        self.corpus.mkdir()
        self.repo.mkdir()
        self.pin = self._init_corpus(
            {
                "palantir/docs/foundry/a.md": "\n".join(f"line {i}" for i in range(1, 21)) + "\n",
                "palantir/docs/apollo/b.md": "\n".join(f"b {i}" for i in range(1, 201)) + "\n",
                "palantir/writing/post.md": "p1\np2\np3\n",
                "palantir/talks/keynote.md": "t1\nt2\n",
                "palantir/INDEX.md": "idx1\nidx2\n",
                "palantir/map.md": "map1\n",
                "palantir/raw/raw.md": "raw1\n",
            }
        )
        (self.repo / "ci").mkdir()
        (self.repo / "ci" / "corpus-pin.txt").write_text(self.pin + "\n", encoding="utf-8")

    def _init_corpus(self, files):
        subprocess.run([*GIT, "-C", str(self.corpus), "init", "-q", "-b", "main"], check=True, env=ENV)
        for rel, content in files.items():
            p = self.corpus / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content, encoding="utf-8")
        subprocess.run([*GIT, "-C", str(self.corpus), "add", "-A"], check=True, env=ENV)
        subprocess.run([*GIT, "-C", str(self.corpus), "commit", "-q", "-m", "pin"], check=True, env=ENV)
        return subprocess.run(
            [*GIT, "-C", str(self.corpus), "rev-parse", "HEAD"],
            check=True,
            capture_output=True,
            text=True,
            env=ENV,
        ).stdout.strip()

    def write_doc(self, rel, text):
        p = self.repo / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
        return p

    def run_checker(self, *args, env_extra=None):
        env = dict(ENV, **(env_extra or {}))
        return subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), *args],
            cwd=str(self.repo),
            capture_output=True,
            text=True,
            env=env,
        )

    # spec: specs/ap/check.md#R28
    def test_default_paths_and_usage_errors(self):
        self.write_doc("docs/designs/d.md", "See palantir/docs/foundry/a.md:1-5.\n")
        self.write_doc("specs/s.md", "See palantir/writing/post.md:2 and palantir/talks/keynote.md:1-2.\n")
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(r.stdout.strip(), "check-citations: ok (3 citations, 2 files)")

        # Usage errors exit 2.
        for bad in (["--unknown"], ["--corpus"], ["--corpus", str(self.corpus), "no-such-file.md"]):
            r = self.run_checker(*bad)
            self.assertEqual(r.returncode, 2, bad)

    # spec: specs/ap/check.md#R29
    def test_pinned_commit_is_read_never_working_tree_and_unknown_pin_fails(self):
        # Delete the file from the working tree and add a new file in working tree only.
        (self.corpus / "palantir/docs/foundry/a.md").unlink()
        (self.corpus / "palantir/docs/foundry/new.md").write_text("x\n", encoding="utf-8")
        self.write_doc("docs/designs/d.md", "palantir/docs/foundry/a.md:1-20\n")
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(r.stdout.strip(), "check-citations: ok (1 citations, 1 files)")

        self.write_doc("docs/designs/d.md", "palantir/docs/foundry/new.md:1\n")
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(r.stdout.strip(), "citation: docs/designs/d.md:1: palantir/docs/foundry/new.md:1: no_file")

        bad_pin = "0" * 40
        (self.repo / "ci" / "corpus-pin.txt").write_text(bad_pin + "\n", encoding="utf-8")
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(r.stdout.strip(), f"citation: ci/corpus-pin.txt:1: {bad_pin}: pin_unknown")

    # spec: specs/ap/check.md#R30
    def test_continued_range_keeps_the_path(self):
        self.write_doc(
            "docs/designs/d.md",
            "In parens (`palantir/docs/foundry/a.md:1-5`, `:6-10`, :11) and after paren :999.\n"
            "\n"
            "Across lines (palantir/docs/foundry/a.md:2,\n"
            ":3-4) done.\n"
            "- list item palantir/docs/foundry/a.md:1\n"
            "- next item :999\n"
            "| col | palantir/docs/foundry/a.md:1, :2 |\n"
            "| col | :999 |\n",
        )
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(r.stdout.strip(), "check-citations: ok (8 citations, 1 files)")

        # A bad continued range fails against the nearest preceding full citation.
        self.write_doc(
            "docs/designs/d.md",
            "(palantir/docs/apollo/b.md:10, palantir/docs/foundry/a.md:1, `:25`)\n",
        )
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(r.stdout.strip(), "citation: docs/designs/d.md:1: palantir/docs/foundry/a.md:25: range")

    # spec: specs/ap/check.md#R30
    def test_absolute_prefix_and_comma_continuation(self):
        self.write_doc(
            "specs/s.md",
            "Abs `/root/workspace/external/reference-docs/palantir/docs/foundry/a.md:1-5`.\n"
            "Comma `palantir/docs/apollo/b.md:83,173` and `palantir/docs/apollo/b.md:10,20-30`.\n",
        )
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(r.stdout.strip(), "check-citations: ok (5 citations, 1 files)")

        # Out-of-range direct comma continuation fails.
        self.write_doc("specs/s.md", "palantir/docs/foundry/a.md:5,25\n")
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(r.stdout.strip(), "citation: specs/s.md:1: palantir/docs/foundry/a.md:25: range")

    # spec: specs/ap/check.md#R30
    def test_a_path_without_a_line_is_a_mention(self):
        self.write_doc(
            "specs/s.md",
            "Mentions `palantir/INDEX.md`, `palantir/docs/foundry/a.md`, `palantir/docs/missing.md`, `palantir/<path>:a-b`.\n",
        )
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(r.stdout.strip(), "check-citations: ok (0 citations, 1 files)")

    # spec: specs/ap/check.md#R30
    def test_index_and_map_paths_are_refused(self):
        self.write_doc(
            "docs/designs/d.md",
            "palantir/INDEX.md:1\n"
            "palantir/map.md:1\n"
            "palantir/raw/raw.md:1\n"
            "palantir/docs/../INDEX.md:1\n",
        )
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(
            r.stdout.splitlines(),
            [
                "citation: docs/designs/d.md:1: palantir/INDEX.md:1: not_a_copy",
                "citation: docs/designs/d.md:2: palantir/map.md:1: not_a_copy",
                "citation: docs/designs/d.md:3: palantir/raw/raw.md:1: not_a_copy",
                "citation: docs/designs/d.md:4: palantir/docs/../INDEX.md:1: not_a_copy",
            ],
        )

    # spec: specs/ap/check.md#R30
    def test_range_bounds_and_missing_file(self):
        self.write_doc(
            "specs/s.md",
            "palantir/docs/foundry/a.md:0\n"
            "palantir/docs/foundry/a.md:10-5\n"
            "palantir/docs/foundry/a.md:1-21\n"
            "palantir/docs/foundry/absent.md:1\n",
        )
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(
            r.stdout.splitlines(),
            [
                "citation: specs/s.md:1: palantir/docs/foundry/a.md:0: range",
                "citation: specs/s.md:2: palantir/docs/foundry/a.md:10-5: range",
                "citation: specs/s.md:3: palantir/docs/foundry/a.md:1-21: range",
                "citation: specs/s.md:4: palantir/docs/foundry/absent.md:1: no_file",
            ],
        )

    # spec: specs/ap/check.md#R31
    def test_other_roots_and_fenced_code_blocks_are_ignored(self):
        self.write_doc(
            "docs/designs/d.md",
            "Other roots: anthropic/a.md:999, youtube/b.md:999, official/c.md:999.\n"
            "Real: palantir/docs/foundry/a.md:1; anthropic/a.md:1, :999.\n"
            "```markdown\n"
            "palantir/INDEX.md:1\n"
            "palantir/docs/missing.md:1-999\n"
            "```\n"
            "~~~\n"
            "palantir/raw/raw.md:1\n"
            "~~~\n",
        )
        r = self.run_checker("--corpus", str(self.corpus))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(r.stdout.strip(), "check-citations: ok (1 citations, 1 files)")

    # spec: specs/ap/check.md#R32
    def test_absent_corpus_is_a_declared_skip(self):
        skips_file = self.tmp / "skips.txt"
        skips_file.write_text("", encoding="utf-8")
        absent = self.tmp / "no-such-corpus"
        r = self.run_checker("--corpus", str(absent), env_extra={"CHECK_SKIPS": str(skips_file)})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(r.stdout, "")
        self.assertEqual(r.stderr, "")
        self.assertEqual(skips_file.read_text(encoding="utf-8"), "citations-corpus\n")

        # Existing non-git directory also skips.
        not_git = self.tmp / "not-git"
        not_git.mkdir()
        skips_file.write_text("", encoding="utf-8")
        r = self.run_checker("--corpus", str(not_git), env_extra={"CHECK_SKIPS": str(skips_file)})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(r.stdout, "")
        self.assertEqual(r.stderr, "")
        self.assertEqual(skips_file.read_text(encoding="utf-8"), "citations-corpus\n")


if __name__ == "__main__":
    unittest.main()
