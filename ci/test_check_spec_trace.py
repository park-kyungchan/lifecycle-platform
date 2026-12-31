import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-spec-trace.py")
REPO = Path(__file__).resolve().parent.parent

# A planted citation is built from parts here, so that the only one in the literal form is that of R18 below.
WORD = "spec" + ":"


def cite(spec_path, n):
    return f"{WORD} {spec_path}#R{n}"


def run(*args, cwd=None, env=None):
    return subprocess.run(
        [sys.executable, "-I", "-B", str(SCRIPT), *args],
        cwd=str(cwd) if cwd else None,
        env=env,
        capture_output=True,
        text=True,
    )


class CheckSpecTraceTest(unittest.TestCase):
    def make(self, files, untracked=None):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        for rel, content in files.items():
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content)
        subprocess.run(["git", "init", "-q"], cwd=str(root), check=True)
        subprocess.run(["git", "add", "-A"], cwd=str(root), check=True)
        for rel, content in (untracked or {}).items():
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content)
        return root

    def base(self):
        return {
            "specs/ap/a.md": "# A\n\n## Requirements\n\n- R1: one.\n- R2: two.\n",
            "specs/content/c.md": "# C\n\n- R1: content.\n",
            "tests/a.rs": f"// {cite('specs/ap/a.md', 1)}\n// {cite('specs/ap/a.md', 2)}\nfn t() {{}}\n",
        }

    def test_the_repository_passes(self):
        r = run(str(REPO))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        last = r.stdout.splitlines()[-1]
        self.assertRegex(last, r"^spec-trace: [0-9]+ requirements, [0-9]+ citations, 0 errors$")

    def test_a_traced_scratch_repository_passes_and_counts(self):
        root = self.make(self.base())
        r = run(str(root))
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertEqual(r.stdout, "spec-trace: 2 requirements, 2 citations, 0 errors\n")
        # The default root is the current directory.
        r = run(cwd=root)
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_a_requirement_no_file_cites_is_untested(self):
        files = self.base()
        files["tests/a.rs"] = f"// {cite('specs/ap/a.md', 1)}\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(
            r.stdout,
            "requirement_untested@specs/ap/a.md#R2\n"
            "spec-trace: 2 requirements, 1 citations, 1 errors\n",
        )

    def test_a_citation_of_a_missing_id_or_a_missing_file_is_missing_with_its_line(self):
        files = self.base()
        files["tests/b.sh"] = (
            "#!/bin/sh\n"
            f"# {cite('specs/ap/a.md', 9)}\n"
            f"# {cite('specs/ap/none.md', 1)} and {cite('specs/ap/a.md', 1)}\n"
        )
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(
            r.stdout.splitlines(),
            [
                "citation_missing@tests/b.sh:2 specs/ap/a.md#R9",
                "citation_missing@tests/b.sh:3 specs/ap/none.md#R1",
                "spec-trace: 2 requirements, 5 citations, 2 errors",
            ],
        )

    def test_a_retired_requirement_is_never_untested_and_never_cited(self):
        files = self.base()
        files["specs/ap/a.md"] += "- R3: Retired with the runtimes codex and muse.\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertEqual(r.stdout, "spec-trace: 3 requirements, 2 citations, 0 errors\n")
        # A citation of a retired requirement is a fault with its line.
        files["tests/b.rs"] = f"// x\n// {cite('specs/ap/a.md', 3)}\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(
            r.stdout,
            "citation_retired@tests/b.rs:2 specs/ap/a.md#R3\n"
            "spec-trace: 3 requirements, 3 citations, 1 errors\n",
        )
        # Only the one sentence retires: a longer text, or another sentence, is a requirement.
        for text in [
            "Retired with the runtimes codex and muse. Its tests left.",
            "Retired.",
            "retired with the runtimes codex and muse.",
            "The runtime codex. Retired with it.",
        ]:
            files = self.base()
            files["specs/ap/a.md"] += f"- R3: {text}\n"
            root = self.make(files)
            r = run(str(root))
            self.assertEqual(r.returncode, 1, text)
            self.assertEqual(
                r.stdout,
                "requirement_untested@specs/ap/a.md#R3\n"
                "spec-trace: 3 requirements, 2 citations, 1 errors\n",
                text,
            )

    def test_an_id_twice_in_one_file_is_a_duplicate(self):
        files = self.base()
        files["specs/ap/a.md"] += "- R2: two again.\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 1)
        self.assertIn("requirement_duplicate@specs/ap/a.md#R2\n", r.stdout)
        self.assertTrue(r.stdout.endswith(" errors\n"))
        self.assertNotIn(" 0 errors", r.stdout)

    def test_a_draft_requirement_passes_untested_and_activates_when_untagged(self):
        # Pure spec-first PR: a draft requirement in specs/ap/ passes without any test citation.
        files = self.base()
        files["specs/ap/a.md"] += "- R3 [draft]: WHEN X happens, THE SYSTEM SHALL do Y.\n"
        files["specs/ap/new.md"] = "# New\n\n## Requirements\n\n- R1 [draft]: standalone spec.\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertEqual(r.stdout, "spec-trace: 4 requirements, 2 citations, 0 errors\n")
        # A test may cite a draft requirement while implementation is in progress.
        files["tests/a.rs"] += f"// {cite('specs/ap/a.md', 3)}\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertEqual(r.stdout, "spec-trace: 4 requirements, 3 citations, 0 errors\n")
        # Removing [draft] immediately enforces test traceability on that requirement.
        files = self.base()
        files["specs/ap/a.md"] += "- R3: WHEN X happens, THE SYSTEM SHALL do Y.\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(
            r.stdout,
            "requirement_untested@specs/ap/a.md#R3\n"
            "spec-trace: 3 requirements, 2 citations, 1 errors\n",
        )
        # Only exact ` [draft]:` before the colon waives traceability; `[draft]` after the colon is active.
        files = self.base()
        files["specs/ap/a.md"] += "- R3: [draft] still active because tag follows colon.\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(
            r.stdout,
            "requirement_untested@specs/ap/a.md#R3\n"
            "spec-trace: 3 requirements, 2 citations, 1 errors\n",
        )

    def test_duplicate_draft_and_active_ids_fail(self):
        for label, extra in (
            ("active-then-draft", "- R2 [draft]: collides with active R2.\n"),
            ("draft-then-draft", "- R3 [draft]: first.\n- R3 [draft]: second.\n"),
            ("draft-then-active", "- R3 [draft]: first.\n- R3: active duplicate.\n"),
        ):
            with self.subTest(label=label):
                files = self.base()
                files["specs/ap/a.md"] += extra
                root = self.make(files)
                r = run(str(root))
                self.assertEqual(r.returncode, 1, r.stdout)
                rid = "R2" if label == "active-then-draft" else "R3"
                self.assertIn(f"requirement_duplicate@specs/ap/a.md#{rid}\n", r.stdout)

    def test_a_citation_inside_markdown_counts_for_nothing(self):
        files = self.base()
        files["tests/a.rs"] = f"// {cite('specs/ap/a.md', 1)}\n"
        files["notes.md"] = f"{cite('specs/ap/a.md', 2)}\n{cite('specs/ap/none.md', 3)}\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 1)
        self.assertEqual(
            r.stdout,
            "requirement_untested@specs/ap/a.md#R2\n"
            "spec-trace: 2 requirements, 1 citations, 1 errors\n",
        )

    def test_a_citation_of_an_id_outside_specs_ap_passes_and_is_never_untested(self):
        files = self.base()
        files["tests/c.py"] = f"# {cite('specs/content/c.md', 1)}\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertEqual(r.stdout, "spec-trace: 2 requirements, 3 citations, 0 errors\n")
        # specs/content/ ids are checked for existence but are never untested.
        files["tests/c.py"] = f"# {cite('specs/content/c.md', 2)}\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 1)
        self.assertIn("citation_missing@tests/c.py:1 specs/content/c.md#R2\n", r.stdout)

    def test_only_tracked_files_are_read(self):
        files = self.base()
        root = self.make(
            files,
            untracked={
                "specs/ap/new.md": "- R1: untracked.\n",
                "tests/new.rs": f"// {cite('specs/ap/missing.md', 1)}\n",
            },
        )
        r = run(str(root))
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertEqual(r.stdout, "spec-trace: 2 requirements, 2 citations, 0 errors\n")

    def test_every_path_under_engine_is_skipped(self):
        files = self.base()
        files["engine/specs/ap/e.md"] = "- R1: the engine's own.\n"
        files["engine/specs/ont/cli.md"] = "- R1: engine.\n"
        files["engine/tests/e.rs"] = f"// {cite('specs/ont/cli.md', 1)}\n// {cite('specs/ap/a.md', 9)}\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertEqual(r.stdout, "spec-trace: 2 requirements, 2 citations, 0 errors\n")
        # Outside engine/ the same citation is still missing.
        files["tests/e.rs"] = f"// {cite('specs/ont/cli.md', 1)}\n"
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 1)
        self.assertIn("citation_missing@tests/e.rs:1 specs/ont/cli.md#R1\n", r.stdout)

    def test_faults_are_sorted(self):
        files = self.base()
        files["specs/ap/b.md"] = "- R1: b.\n"
        files["tests/a.rs"] = f"// {cite('specs/ap/z.md', 1)}\n"
        root = self.make(files)
        r = run(str(root))
        faults = r.stdout.splitlines()[:-1]
        self.assertEqual(faults, sorted(faults))
        self.assertEqual(len(faults), 4, r.stdout)

    def test_a_specification_that_cites_a_missing_file_or_requirement_is_refused_with_its_line(self):
        files = self.base()
        files["specs/ap/b.md"] = "- R1: b.\n"
        files["tests/b.rs"] = f"// {cite('specs/ap/b.md', 1)}\n"
        # Lines 7 to 11 of a.md, none a requirement.
        files["specs/ap/a.md"] += (
            "See `specs/ap/missing.md`.\n"
            "See `specs/ap/b.md` R2.\n"
            "See specs/ap/b.md#R3.\n"
            "See `specs/ap/b.md` R1 to R9.\n"
            "The engine `specs/ap/b.md` R1.\n"
        )
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertEqual(
            r.stdout,
            "reference_missing@specs/ap/a.md:10 specs/ap/b.md#R9\n"
            "reference_missing@specs/ap/a.md:11 engine/specs/ap/b.md\n"
            "reference_missing@specs/ap/a.md:7 specs/ap/missing.md\n"
            "reference_missing@specs/ap/a.md:8 specs/ap/b.md#R2\n"
            "reference_missing@specs/ap/a.md:9 specs/ap/b.md#R3\n"
            "spec-trace: 3 requirements, 3 citations, 5 errors\n",
        )

    def test_a_reference_to_an_existing_draft_or_retired_requirement_or_an_engine_specification_passes(self):
        files = self.base()
        files["specs/ap/b.md"] = "- R1 [draft]: reserved.\n- R2: Retired with a test.\n- R3: cited.\n"
        files["tests/b.rs"] = f"// {cite('specs/ap/b.md', 3)}\n"
        files["engine/specs/ont/read.md"] = "- R74: read.\n"
        files["specs/evals/ontology.md"] = "# Ontology\n"
        files["specs/ap/a.md"] += (
            "See `specs/ap/b.md` R1, R2 and R3.\n"
            "See specs/ap/b.md#R2.\n"
            "The engine `specs/ont/read.md` R74.\n"
            "Every `specs/ap/*.md`.\n"
            "See specs/evals/ontology.md#R<n>.\n"
        )
        root = self.make(files)
        r = run(str(root))
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertEqual(r.stdout, "spec-trace: 5 requirements, 3 citations, 0 errors\n")

    def test_a_reference_outside_specs_or_under_engine_or_untracked_or_a_pattern_is_not_read(self):
        files = self.base()
        files["notes.md"] = "See `specs/ap/x.md` R1.\n"
        files["engine/specs/x.md"] = "See `specs/ap/x.md` R1.\n"
        files["tests/a.rs"] += "// See `specs/ap/x.md` R1.\n"
        files["specs/ap/a.md"] += "Every `specs/ap/*.md`.\n"
        root = self.make(files, untracked={"specs/ap/new.md": "See `specs/ap/x.md` R1.\n"})
        r = run(str(root))
        self.assertNotIn("reference_missing", r.stdout)
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertEqual(r.stdout, "spec-trace: 2 requirements, 2 citations, 0 errors\n")

    def test_a_bad_argument_or_no_repository_is_unreadable(self):
        r = run("a", "b")
        self.assertEqual(r.returncode, 2)
        self.assertTrue(r.stdout.startswith("spec_trace_unreadable "), r.stdout)
        with tempfile.TemporaryDirectory() as d:
            r = run(str(Path(d) / "absent"))
            self.assertEqual(r.returncode, 2)
            self.assertTrue(r.stdout.startswith("spec_trace_unreadable "), r.stdout)
            r = run(d)
            self.assertEqual(r.returncode, 2)
            self.assertEqual(r.stdout, "spec_trace_unreadable git ls-files failed\n")


SCHEMA = "ontology/work.schema.json"
A = "specs/ap/a.md"
ENGINE_SPEC = "engine/specs/ont/e.md"


# spec: specs/ap/ci.md#R18
class RulesBeforeGuardedCodeTest(unittest.TestCase):
    """A repository of two commits: the base, which refs/remotes/origin/main names, and the change."""

    def git(self, *words):
        p = subprocess.run(
            ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", *words],
            cwd=str(self.root),
            capture_output=True,
            text=True,
            check=True,
        )
        return p.stdout.strip()

    def write(self, files):
        for rel, content in files.items():
            p = self.root / rel
            if content is None:
                p.unlink()
                continue
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content)
        self.git("add", "-A")

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.git("init", "-q", "-b", "main")

    def start(self, rules, more=None):
        """The base: a.md with these rules, and a test file."""
        self.write(
            {
                A: rules,
                "tests/a.rs": "fn t() {}\n",
                SCHEMA: "{}\n",
                "engine/src/lib.rs": "// one\n",
                "host/etc/agent-platform/policy.json": "{}\n",
                **(more or {}),
            }
        )
        self.git("commit", "-q", "-m", "base")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")

    def change(self, files, guarded=SCHEMA):
        """The faults and notices of a change of these files, with a guarded path unless it is None."""
        if guarded:
            files = {guarded: "changed\n", **files}
        self.write(files)
        self.git("commit", "-q", "-m", "change")
        return self.said()

    def said(self, **env):
        clean = {k: v for k, v in os.environ.items() if not k.startswith("GITHUB_")}
        r = run(str(self.root), env={**clean, **env})
        lines = [x for x in r.stdout.splitlines() if "rule_" in x]
        faults = [x for x in lines if not x.startswith("notice: ")]
        # A notice is no fault: it neither counts nor changes the exit status.
        others = [x for x in r.stdout.splitlines()[:-1] if x not in lines]
        self.assertEqual(r.returncode, 1 if faults or others else 0, r.stdout + r.stderr)
        self.assertTrue(r.stdout.endswith(f" {len(faults) + len(others)} errors\n"), r.stdout)
        # A fault of the comparison names the way forward after its place.
        for x in faults:
            if x.startswith(("rule_not_accepted@", "rule_removed@")):
                self.assertRegex(x, r"^\S+ .*(\[draft\]|Retired with)")
        return [x if x.startswith("notice: ") else x.split(" ")[0] for x in lines]

    def test_a_new_active_rule_with_guarded_code_is_not_accepted(self):
        for guarded in (SCHEMA, "engine/src/lib.rs", "host/etc/agent-platform/policy.json"):
            with self.subTest(guarded=guarded):
                self.setUp()
                self.start("- R1: one.\n")
                self.assertEqual(
                    self.change({A: "- R1: one.\n- R2: two.\n"}, guarded), [f"rule_not_accepted@{A}#R2"]
                )

    def test_a_new_rule_of_the_engine_and_of_a_new_file_is_not_accepted(self):
        self.start("- R1: one.\n", {ENGINE_SPEC: "- R1: e.\n"})
        self.assertEqual(
            self.change({ENGINE_SPEC: "- R1: e.\n- R2: f.\n", "specs/ap/new.md": "- R1: n.\n"}, "engine/src/lib.rs"),
            [f"rule_not_accepted@{ENGINE_SPEC}#R2", "rule_not_accepted@specs/ap/new.md#R1"],
        )

    def test_a_draft_reworded_while_it_becomes_active_and_a_retired_number_used_again_are_not_accepted(self):
        self.start("- R1 [draft]: one.\n- R2: Retired with a test.\n")
        self.assertEqual(
            self.change({A: "- R1: one, or not.\n- R2: two.\n"}),
            [f"rule_not_accepted@{A}#R1", f"rule_not_accepted@{A}#R2"],
        )

    def test_a_removed_rule_is_a_fault(self):
        self.start("- R1: one.\n- R2: two.\n- R3 [draft]: three.\n", {"specs/ap/b.md": "- R1: b.\n"})
        self.assertEqual(
            self.change({A: "- R1: one.\n", "specs/ap/b.md": None}),
            [f"rule_removed@{A}#R2", f"rule_removed@{A}#R3", "rule_removed@specs/ap/b.md#R1"],
        )

    def test_an_active_rule_that_becomes_a_draft_of_another_text_is_removed(self):
        self.start("- R1: one.\n")
        self.assertEqual(
            self.change({A: "- R1 [draft]: other.\n"}), [f"rule_not_accepted@{A}#R1", f"rule_removed@{A}#R1"]
        )

    def test_a_draft_the_base_does_not_hold_is_not_accepted(self):
        base = "- R1: one.\n- R2 [draft]: two.\n"
        for label, rules, number in (
            ("new", base + "- R3 [draft]: three.\n", 3),
            ("reworded", base.replace("two.", "two, or not."), 2),
        ):
            with self.subTest(label=label):
                self.setUp()
                self.start(base)
                self.assertEqual(self.change({A: rules}), [f"rule_not_accepted@{A}#R{number}"])

    def test_an_active_rule_whose_place_another_text_takes_is_always_reported(self):
        one = f"notice: rule_rewritten@{A}#R1"
        cases = {
            "an accepted draft in its place": ("- R1: one.\n- R2 [draft]: two.\n", "- R1: two.\n", [one]),
            "renumbered over it": ("- R1: one.\n- R2: two.\n", "- R1: two.\n", [one]),
            "its new text stands twice": ("- R1: one.\n- R2: two.\n", "- R1: two.\n- R2: two.\n", [one]),
            "its old text stood twice": ("- R1: one.\n- R2: one.\n", "- R1: two.\n- R2: one.\n", [one]),
            "its number stands twice": (
                "- R1: one.\n- R2 [draft]: two.\n",
                "- R1: two.\n- R1: Retired with a test.\n",
                [one],
            ),
        }
        for label, (base, rules, said) in cases.items():
            with self.subTest(label=label):
                self.setUp()
                # Outside specs/ap/, so that a number that stands twice is no other fault here.
                path = "specs/x/a.md"
                self.start("- R9: nine.\n", {path: base})
                self.assertEqual(self.change({path: rules}), [x.replace(A, path) for x in said])

    def test_a_new_rule_at_a_number_whose_rule_only_moved_is_not_accepted(self):
        self.start("- R1: one.\n- R2: two.\n")
        self.assertEqual(
            self.change({A: "- R1: new.\n- R2: one.\n- R3: two.\n"}), [f"rule_not_accepted@{A}#R1"]
        )

    def test_a_guarded_path_that_is_gone_is_a_fault(self):
        self.start("- R1 [draft]: one.\n")
        self.write({SCHEMA: None, "ontology/other.json": "{}\n"})
        self.git("commit", "-q", "-m", "rename")
        r = run(str(self.root), env={k: v for k, v in os.environ.items() if not k.startswith("GITHUB_")})
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertEqual([x.split(" ")[0] for x in r.stdout.splitlines()[:-1]], [f"guarded_path_gone@{SCHEMA}"])

    def test_a_rule_in_another_spelling_is_a_fault_in_every_change(self):
        odd = (
            "- R2 `[draft]`: two.", "- R2 [Draft]: two.", "- R2[draft]: two.", "- R2 (draft): two.",
            "- **R2**: two.", "* R2: two.", "  - R2: two.", "-  R2: two.", "- R2 : two.",
        )
        for path in (A, ENGINE_SPEC):
            for line in odd:
                with self.subTest(path=path, line=line):
                    self.setUp()
                    self.start("- R1 [draft]: one.\n")
                    self.assertEqual(
                        self.change({path: f"- R1 [draft]: one.\n{line}\n"}, None), [f"rule_misspelled@{path}:2"]
                    )
        self.setUp()
        prose = "- R1 [draft]: one.\n  - R1 and R2 hold: both.\n\nR1: a word.\n(R3 retired with x: y.)\n"
        self.start("- R1 [draft]: one.\n")
        self.assertEqual(self.change({A: prose}, None), [])

    def test_a_rewritten_active_rule_is_a_notice_also_when_only_a_continuation_line_differs(self):
        self.start("- R1: one.\n- R2: two:\n  - a;\n\n  - b.\n")
        self.assertEqual(
            self.change({A: "- R1: one more.\n- R2: two:\n  - a;\n\n  - c.\n"}),
            [f"notice: rule_rewritten@{A}#R1", f"notice: rule_rewritten@{A}#R2"],
        )

    def test_accepted_cases_say_nothing(self):
        base = "- R1: one\n  and more.\n- R2 [draft]: two.\n- R3: three.\n"
        cases = {
            "a draft becomes active with its text": {A: base.replace(" [draft]", "")},
            "back to a draft, as a revert does": {A: base.replace("R3:", "R3 [draft]:")},
            "a rule retired": {A: base.replace("three.", "Retired with a test.")},
            "a text at another number": {A: base.replace("R3:", "R9:")},
            "a text in another file": {A: base.replace("- R3: three.\n", ""), "specs/ap/b.md": "- R1: three.\n"},
            "only the line breaks differ": {A: base.replace("one\n  and more.", "one and\n  more.")},
            "text outside the rules": {A: "# A\n\n" + base + "\nA sentence.\n"},
            "no specification": {"tests/a.rs": "fn u() {}\n"},
        }
        for label, files in cases.items():
            with self.subTest(label=label):
                self.setUp()
                self.start(base)
                self.assertEqual(self.change(files), [])

    def test_a_change_without_a_guarded_path_says_nothing(self):
        rules = {A: "- R2: two.\n"}
        self.start("- R1: one.\n", {ENGINE_SPEC: "- R1: e.\n"})
        # Markdown under engine/ guards nothing: a pull request of rules alone passes.
        self.assertEqual(self.change({**rules, ENGINE_SPEC: "- R1: e.\n- R2: f.\n"}, None), [])

    def test_without_a_base_nothing_is_compared(self):
        self.start("- R1: one.\n")
        self.git("update-ref", "-d", "refs/remotes/origin/main")
        self.assertEqual(self.change({A: "- R2: two.\n"}), [])
        clean = {k: v for k, v in os.environ.items() if not k.startswith("GITHUB_")}
        r = run(str(self.root), env=clean)
        self.assertIn("left out", r.stderr)
        self.assertEqual(self.said(), [])

    def test_in_github_actions_the_base_is_the_first_parent_of_a_merge(self):
        self.start("- R1: one.\n")
        self.git("checkout", "-q", "-b", "topic")
        self.change({A: "- R1: one.\n- R2: two.\n"})
        ci = {"GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "pull_request", "GITHUB_REF": "refs/pull/1/merge"}
        # The topic's own head has one parent, so it has no base there.
        self.assertEqual(self.said(**ci), [])
        self.git("checkout", "-q", "main")
        self.git("merge", "-q", "--no-ff", "-m", "merge", "topic")
        self.git("update-ref", "-d", "refs/remotes/origin/main")
        fault = [f"rule_not_accepted@{A}#R2"]
        self.assertEqual(self.said(**ci), fault)
        push = {**ci, "GITHUB_EVENT_NAME": "push"}
        self.assertEqual(self.said(**{**push, "GITHUB_REF": "refs/heads/train/x"}), fault)
        # The trunk, the schedule and a manual run compare nothing.
        self.assertEqual(self.said(**{**push, "GITHUB_REF": "refs/heads/main"}), [])
        for event in ("schedule", "workflow_dispatch"):
            self.assertEqual(self.said(**{**ci, "GITHUB_EVENT_NAME": event}), [])
            r = run(str(self.root), env={**ci, "GITHUB_EVENT_NAME": event})
            self.assertEqual(r.stderr, "", r.stdout + r.stderr)

    def test_wrap_preserves_spans_and_is_idempotent(self):
        clause = "clause, " * 40 + "end"
        long_rule = (
            '- R1: First with `a. b; c` and `` ``` `` and "Wait. Inside." and [l](https://x.invalid/a;b). '
            f'Second, e.g. with {clause}; more. "End quote." - Kept.\n'
        )
        numbered = "  5. Item " + ("word " * 60) + "end. Next.\n"
        table, code = "| " + ("cell " * 70) + "|\n", "```txt\n" + ("x " * 170) + "\n```\n"
        self.start(long_rule + numbered + table + code)
        r = run("--wrap", str(self.root / A), cwd=self.root)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        once = (self.root / A).read_text()
        for want in ("\n  Second, e.g.", f"{clause};", "\n  more.", '"End quote." - Kept.',
                     "\n  5. Item", "`a. b; c`", "`` ``` ``", '"Wait. Inside."', table, code):
            self.assertIn(want, once)
        self.assertNotIn("\n  5.\n", once)
        self.assertEqual(run("--wrap", str(self.root / A), cwd=self.root).returncode, 0)
        self.assertEqual((self.root / A).read_text(), once)
        self.assertEqual(" ".join(once.split()), " ".join((long_rule + numbered + table + code).split()))
        self.write({SCHEMA: "changed\n"})
        self.git("commit", "-q", "-m", "wrap only")
        self.assertEqual(self.said(), [])
        r = run("--wrap", str(self.root / "missing.md"), cwd=self.root)
        self.assertEqual((r.returncode, r.stdout.startswith("spec_trace_unreadable ")), (2, True))

    def test_not_wrapped_flags_only_lines_wrap_line_changes(self):
        self.start("- R0: base.\n")
        self.write({
            A: (
                "- R1: " + ("word " * 65) + "first. Second.\n"
                "- R2: " + ("clause, " * 50) + "end.\n"
                "- R3: `" + ("x" * 320) + "`.\n"
                "| " + ("c " * 170) + "|\n"
                "```\n" + ("z. " * 120) + "\n```\n"
            ),
            "tests/a.rs": f"// {cite(A, 1)}\n// {cite(A, 2)}\n// {cite(A, 3)}\n",
        })
        r = run(str(self.root), env={k: v for k, v in os.environ.items() if not k.startswith("GITHUB_")})
        self.assertEqual(r.returncode, 1, r.stdout)
        lines = r.stdout.splitlines()[:-1]
        self.assertEqual(lines, [f"not_wrapped@{A}:1 python3 ci/check-spec-trace.py --wrap"])

    def test_not_wrapped_and_wrap_judge_only_changed_lines(self):
        import importlib.util
        load = lambda name, p: (s := importlib.util.spec_from_file_location(name, p),
                                m := importlib.util.module_from_spec(s), s.loader.exec_module(m), m)[3]
        trace = load("trace", SCRIPT)
        schema_use = load("schema_use", SCRIPT.with_name("check-schema-use.py"))
        old_long = "- R1: " + ("alpha " * 55) + "first. Second.\n"
        moved = "- R2: " + ("beta " * 55) + "one. Two.\n"
        self.start(old_long + moved + "- R3: ok.\n")
        self.assertEqual(self.said(), [])  # untouched old long lines are silent
        changed = "- R1: " + ("alpha " * 55) + "FIRST. Second.\n"
        new_spec = "specs/ap/new.md"
        new_long = '- R1 [draft]: With `a. b` and "Wait. Inside." ' + ("gamma " * 50) + "end. Next:\n"
        self.write({A: "- R3: ok.\n" + moved + old_long + changed, new_spec: new_long})
        clean = {k: v for k, v in os.environ.items() if not k.startswith("GITHUB_")}
        r = run(str(self.root), env=clean)
        faults = [x.split(" ")[0] for x in r.stdout.splitlines() if x.startswith("not_wrapped@")]
        self.assertEqual(faults, [f"not_wrapped@{A}:4", f"not_wrapped@{new_spec}:1"])
        before_rules = trace.rules_of(new_long)
        self.assertEqual(run("--wrap", cwd=self.root, env=clean).returncode, 0)
        text_a, text_new = (self.root / A).read_text(), (self.root / new_spec).read_text()
        self.assertIn(old_long, text_a)
        self.assertIn(moved, text_a)
        self.assertNotIn(changed, text_a)
        self.assertEqual(trace.rules_of(text_new), before_rules)
        self.assertEqual(schema_use.draft_lines(text_new), set(range(1, len(text_new.splitlines()) + 1)))
        self.assertEqual([x for x in run(str(self.root), env=clean).stdout.splitlines() if x.startswith("not_wrapped@")], [])
        self.git("update-ref", "-d", "refs/remotes/origin/main")
        self.write({A: old_long + changed})
        self.assertEqual([x for x in run(str(self.root), env=clean).stdout.splitlines() if x.startswith("not_wrapped@")], [])

    def test_wrap_staged_mends_the_commit_and_only_its_changed_lines(self):
        env = {k: v for k, v in os.environ.items() if not k.startswith(("GITHUB_", "GIT_"))}
        old_long = "- R1: " + "alpha " * 55 + "first. Second.\n"
        new_long = "- R2: " + "beta " * 60 + "one. Two.\n"
        self.start(old_long, {"ci/check-spec-trace.py": SCRIPT.read_text()})
        staged = lambda: self.git("show", f":{A}") + "\n"
        mended = old_long + new_long.replace("one. Two.", "one.\n  Two.")
        self.write({A: old_long + new_long})
        # A merge, a commit of a path and a stage's commit are left alone.
        for more in ({"GIT_INDEX_FILE": ".git/next-index-7.lock"}, {"GIT_CONFIG_COUNT": "0"}):
            self.assertEqual(run("--wrap-staged", cwd=self.root, env={**env, **more}).stdout, "")
        merging = self.root / ".git" / "MERGE_HEAD"
        merging.write_text(self.git("rev-parse", "HEAD") + "\n")
        self.assertEqual(run("--wrap-staged", cwd=self.root, env=env).stdout, "")
        merging.unlink()
        self.assertEqual(staged(), old_long + new_long)
        # The staged text and the working file that equals it are mended.
        r = run("--wrap-staged", cwd=self.root, env=env)
        self.assertEqual((r.returncode, r.stdout), (0, f"wrapped@{A}\n"), r.stderr)
        self.assertEqual((staged(), (self.root / A).read_text()), (mended, mended))
        self.assertEqual(self.git("status", "--porcelain"), f"M  {A}")
        self.assertEqual(run("--wrap-staged", cwd=self.root, env=env).stdout, "")
        # A working file with more changes than the staged ones keeps them.
        self.write({A: old_long + new_long})
        (self.root / A).write_text(old_long + new_long + "more\n")
        self.assertEqual(run("--wrap-staged", cwd=self.root, env=env).stdout, f"wrapped@{A}\n")
        self.assertEqual((staged(), (self.root / A).read_text()), (mended, old_long + new_long + "more\n"))
        # A repository whose own check lacks the rule is left alone.
        self.write({A: old_long + new_long, "ci/check-spec-trace.py": "# another\n"})
        self.assertEqual(run("--wrap-staged", cwd=self.root, env=env).stdout, "")

    def test_retired_rule_checks_joined_text(self):
        self.start("- R1: Retired with something\n  very long.\n- R2: Retired with old.\n  Extra sentence.\n")
        r = run(str(self.root))
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertEqual(r.stdout.splitlines(), [
            f"requirement_untested@{A}#R2", "spec-trace: 2 requirements, 0 citations, 1 errors"])


if __name__ == "__main__":
    unittest.main()
