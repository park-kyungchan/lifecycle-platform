"""Tests of ci/check-content.py: the sections of crates/ap/README.md that content/ names, the rules that only the owner
may change, the commands, calls and names the text quotes, the paths and design routes, the form of AGENTS.md
(specs/content/agents-file.md), skill frontmatter, and the width check of the report skill's sample with its planted
faults.

Each test copies what the check reads into a scratch directory, changes one file of content/ there
(and its line of SHA256SUMS, so that only the case under test fails) and runs the copied check.
Run: python3 -I -B -m unittest discover -s ci -p 'test_check_content.py'
"""
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
READ_BY_THE_CHECK = (
    "content",
    "crates/ap/README.md",
    "ci/check-content.py",
    "ontology/work.schema.json",
)
# Read and never changed by a test: linked, not copied.
LINKED = ("crates/ap/src", "engine/crates", "scripts", "specs/ap/intent.md", "specs/ap/request.md", ".git")
TARGET = "runtime-references/NAMING.md"


def run_check(root, corpus=None, host=None, skips=None):
    """The check on a scratch copy; it skips on purpose, so CHECK_SKIPS of a ./check around it is removed, and `skips`
    names the file it appends to instead."""
    env = dict(os.environ, CONTENT_CHECK_CORPUS=str(corpus or (root / "no-corpus")), CONTENT_CHECK_HOST=str(host or (root / "no-host")))
    env.pop("CHECK_SKIPS", None)
    if skips is not None:
        env["CHECK_SKIPS"] = str(skips)
    done = subprocess.run([sys.executable, "-I", "-B", str(root / "ci/check-content.py")], capture_output=True, text=True, timeout=120, env=env)
    return done.returncode, done.stdout


class Scratch:
    def fixture(self, neutral=False):
        """A copy of what the check reads. neutral: a test that writes the scratch path into content/ puts it under
        /tmp, whose path trips no rule of the check; the default temporary directory may name a version or a retired word."""
        parent = "/tmp" if neutral and os.access("/tmp", os.W_OK) else None
        scratch = Path(tempfile.mkdtemp(prefix="check-content-test.", dir=parent))
        self.addCleanup(shutil.rmtree, scratch, True)
        for name in READ_BY_THE_CHECK:
            source, target = REPO / name, scratch / name
            target.parent.mkdir(parents=True, exist_ok=True)
            if source.is_dir():
                shutil.copytree(source, target)
            else:
                shutil.copy2(source, target)
        for name in LINKED:
            (scratch / name).parent.mkdir(parents=True, exist_ok=True)
            (scratch / name).symlink_to(REPO / name)
        return scratch

    def rewrite(self, root, name, change):
        """Apply change(text) -> new text to a file of content/ and refresh its checksum when SHA256SUMS is present."""
        path = root / "content" / name
        path.write_text(change(path.read_text(encoding="utf-8")), encoding="utf-8")
        self.refresh_sum(root, name)

    def refresh_sum(self, root, name):
        sums = root / "content/SHA256SUMS"
        if not sums.exists():
            return
        digest = hashlib.sha256((root / "content" / name).read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  {name}\n" if l.endswith("  " + name) else l + "\n" for l in sums.read_text().splitlines()))

    def append(self, root, line):
        """Append one line to a file of content/ and return its line number there."""
        path = root / "content" / TARGET
        text = path.read_text(encoding="utf-8")
        if not text.endswith("\n"):
            text += "\n"
        path.write_text(text + line + "\n", encoding="utf-8")
        self.refresh_sum(root, TARGET)
        return text.count("\n") + 1


class CheckContent(Scratch, unittest.TestCase):
    def test_the_repository_passes(self):
        code, out = run_check(REPO)
        self.assertEqual((code, out.splitlines()[-1].endswith(" 0 errors")), (0, True), out)

    def test_a_verb_the_command_has_passes(self):
        root = self.fixture()
        self.append(root, 'Run `ap review start < request.json`, `ap run`, `ap gate` and `ap deliver`; see `crates/ap/README.md` sections "One stage" and "The gate" and README "One review".')
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_a_verb_the_command_does_not_have_fails_with_file_and_line(self):
        root = self.fixture()
        line = self.append(root, "Start it with `ap frobnicate < request.json`.")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"unknown_ap_command@content/{TARGET}:{line}: `ap frobnicate`", out)

    def test_a_readme_section_that_does_not_exist_fails_with_file_and_line(self):
        root = self.fixture()
        line = self.append(root, 'The contract is `crates/ap/README.md`, section "One stage" and "No such part".')
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f'unknown_readme_section@content/{TARGET}:{line}: "No such part"', out)
        self.assertNotIn('"One stage"', out)

    def test_a_section_named_after_the_word_readme_is_read_too(self):
        root = self.fixture()
        line = self.append(root, '(README "One review" and README "Gone")')
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f'unknown_readme_section@content/{TARGET}:{line}: "Gone"', out)


class RetiredNames(Scratch, unittest.TestCase):
    """A file of content/ that names a removed skill or path fails, with its file and line."""

    def test_a_retired_skill_or_path_fails(self):
        for name in ("lessons-loop", "hindsight-control", "memory/README.md", "publish-memory", "evaluate-memory", "explain-precisely", "herdr-hermes", "evals/instructions"):
            with self.subTest(name=name):
                root = self.fixture()
                line = self.append(root, f"See {name} for the rest.")
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"retired_name@content/{TARGET}:{line}: {name}", out)

    def test_a_retired_name_in_the_readme_fails(self):
        root = self.fixture()
        readme = root / "content/README.md"
        text = readme.read_text(encoding="utf-8")
        readme.write_text(text + "The skill lessons-loop is gone.\n", encoding="utf-8")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"retired_name@content/README.md:{text.count(chr(10)) + 1}: lessons-loop", out)

    def test_the_legacy_memory_service_named_in_any_case_fails(self):
        for word in ("Hindsight", "hindsight", "HINDSIGHT"):
            with self.subTest(word=word):
                root = self.fixture()
                line = self.append(root, f"Long-term memory lives in {word}.")
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"retired_memory_named@content/{TARGET}:{line}: '{word}'", out)

    def test_no_retired_name_passes(self):
        root = self.fixture()
        self.append(root, "See the lead skill for the closure of a worker.")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        self.assertNotIn("retired_name@", out)
        self.assertNotIn("retired_memory_named@", out)


class RemovedBansAndFrontmatter(Scratch, unittest.TestCase):
    """Model names, efforts, versions, dates, volatile values and byte counts are not policed; skill frontmatter stays."""

    OTHER = "runtime-references/CLI-RUNTIMES.md"

    def append_to(self, root, name, line):
        path = root / "content" / name
        text = path.read_text(encoding="utf-8")
        path.write_text(text + ("" if text.endswith("\n") else "\n") + line + "\n", encoding="utf-8")
        self.refresh_sum(root, name)

    def test_model_names_efforts_versions_dates_and_volatile_values_pass(self):
        root = self.fixture()
        self.append_to(
            root,
            "AGENTS.md",
            "- Run Opus, Claude Opus 4.6, Gemini 4 Neon, or gpt-5 with effort high on v2.3 (2026-12-22, 200k, deadbeef).",
        )
        self.append_to(
            root,
            TARGET,
            "Cite `docs/area/10-anthropic-claude-fable-and-mythos-5-2.md:1-9`, us-east1, global location, 2 TB, $20, 40% remaining, 20/mo.",
        )
        self.append_to(root, self.OTHER, "The same us-east1 and 2 TB stand in a second file too.")
        self.append_to(root, "skills/lead/SKILL.md", "Opus and Sonnet work with effort medium and version 1.2.3.")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        self.assertNotIn("content markdown:", out)

    def test_skill_frontmatter_with_dates_versions_efforts_passes_and_missing_frontmatter_fails(self):
        root = self.fixture()
        skill = "skills/lead/SKILL.md"
        self.rewrite(
            root,
            skill,
            lambda text: text.replace("---\n", "---\n# Opus v1.2.3 effort high 2026-12-22\n", 1),
        )
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

        root2 = self.fixture()
        self.rewrite(root2, skill, lambda text: text.split("---\n", 2)[-1])
        code, out = run_check(root2)
        self.assertEqual(code, 1, out)
        self.assertIn(f"skill_without_frontmatter@content/{skill}:", out)


class OwnerRules(Scratch, unittest.TestCase):
    """specs/content/agents-file.md R10: a rule that only the owner may change does not leave its file unseen."""

    def test_each_limit_of_the_owner_that_leaves_the_file_fails(self):
        for start, rule in (("- Never print or write credentials anywhere.", "no credential is printed or written"),
                            ("- Never touch another agent's session", "another agent's session is not touched"),
                            ("- Public repositories and outputs:", "no private data enters a public repository"),
                            ("- Models: only those", "the reviewer is always Opus 5.6 in a fresh run"),
                            ("- Languages (", "the first-class languages"),
                            ("- Long-term memory is off", "long-term memory is off"),
                            ("- Keep SSH host-key checking", "SSH host keys and the Tailscale boundary stay"),
                            ("- Verify the recovery copy", "the recovery copy is verified before a deletion"),
                            ("- A change that is hard to undo", "hard-to-undo changes get a reviewed design"),
                            ("- Before you settle an intent", "counsel of both families before a decision"),
                            ("Write to the user in Korean", "write to the user in Korean")):
            with self.subTest(rule=rule):
                root = self.fixture()
                self.rewrite(root, "AGENTS.md", lambda text: "".join(l for l in text.splitlines(True) if not l.startswith(start)))
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"owner_rule_missing@content/AGENTS.md: {rule}: ", out)

    def test_a_rule_of_a_skill_that_leaves_fails(self):
        for name, words, rule in (("skills/lead/SKILL.md", "An approval counts only", "an approval covers the act it names"),
                                  ("skills/lead/SKILL.md", "gets a reviewed design", "policy and whole-host designs are reviewed"),
                                  ("skills/lead/SKILL.md", "never stands in for the user", "a counsel does not replace the user's word"),
                                  ("skills/lead/references/forms.md", "never through a question dialog", "confirmations come as typed messages"),
                                  ("skills/lead/references/forms.md", "These always block", "what always blocks a change"),
                                  ("skills/claude-print/SKILL.md", "is not optional", "a headless prompt is not recorded as the user's words")):
            with self.subTest(rule=rule):
                root = self.fixture()
                self.rewrite(root, name, lambda text: "".join(l for l in text.splitlines(True) if words not in l))
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"owner_rule_missing@content/{name}: {rule}: ", out)

    def test_narrowing_a_guarded_rule_still_fails(self):
        cases = (
            ("skills/agy-print/SKILL.md", "A review or a design run", "A review run", "a review or design run never skips permission prompts"),
            ("skills/ontology-engineering/SKILL.md", " in a typed message", "", "the user accepts a schema version in a typed message"),
            ("skills/lead/SKILL.md", "the policy file, ", "", "policy and whole-host designs are reviewed"),
            ("skills/lead/SKILL.md", "a change of the whole host, ", "", "policy and whole-host designs are reviewed"),
            ("AGENTS.md", "in a fresh run that did not write the change", "in any run", "the reviewer is always Opus 5.6 in a fresh run"),
            ("AGENTS.md", "and a guarded change written by Opus also needs the owner's word for that pull request", "on any pull request", "the reviewer is always Opus 5.6 in a fresh run"),
        )
        for name, old, new, rule in cases:
            with self.subTest(name=name, old=old):
                root = self.fixture()
                self.rewrite(root, name, lambda text: text.replace(old, new, 1))
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"owner_rule_missing@content/{name}: {rule}: ", out)

    def test_another_sentence_with_the_same_rule_passes(self):
        root = self.fixture()
        self.rewrite(root, "AGENTS.md", lambda text: text.replace("- Never print or write credentials anywhere.", "- Credentials appear in no output, file or message of yours, anywhere, and never in a commit."))
        code, out = run_check(root)
        self.assertEqual(code, 0, out)


class QuotedNames(Scratch, unittest.TestCase):
    """specs/content/agents-file.md R11: what the text quotes of `ap`, of the store and of the source exists."""

    def judged(self, line):
        root = self.fixture()
        number = self.append(root, line)
        code, out = run_check(root)
        return code, out, number

    def test_a_planted_false_name_fails_with_its_line(self):
        cases = [("Judge it with `judge_the_moon`.", "unknown_ontology_name", "`judge_the_moon`"),
                 ("Read `sql_no_such_answer`.", "unknown_ontology_name", "`sql_no_such_answer`"),
                 ("Ask `ont fn sql_no_such_answer <<< '{}'`.", "unknown_ontology_name", "function `sql_no_such_answer`"),
                 ("Print `ont render <<< '{\"view\":\"moons\"}'`.", "unknown_ontology_name", "view `moons`"),
                 ("Print `ont action list judge_the_moon <<< '{\"domain\":\"work\"}'`.", "unknown_ontology_name", "action `judge_the_moon`"),
                 ("Run `ap status --moon`.", "unknown_ap_flag", "`ap status --moon`"),
                 ("Run `ap check <dir> --moon -- cargo test --locked`.", "unknown_ap_flag", "`ap check --moon`"),
                 ("Run `ap merge moon`.", "unknown_ap_command", "`ap merge moon`"),
                 ("Run `HOME=/root ap moon`.", "unknown_ap_command", "`ap moon`")]
        for line, code_name, detail in cases:
            with self.subTest(line=line):
                code, out, number = self.judged(line)
                self.assertEqual(code, 1, out)
                self.assertIn(f"{code_name}@content/{TARGET}:{number}: {detail}", out)
                self.assertTrue(out.splitlines()[-1].endswith(" 1 errors"), out)

    def test_a_false_name_inside_a_fence_fails_with_its_line(self):
        code, out, number = self.judged("```bash\nont fn sql_no_such_answer <<< '{}'\n```")
        self.assertEqual(code, 1, out)
        self.assertIn(f"unknown_ontology_name@content/{TARGET}:{number + 1}: function `sql_no_such_answer`", out)

    def test_a_call_without_a_required_parameter_or_with_an_unknown_one_fails(self):
        for line in ("Ask `ont fn sql_pace <<< '{}'`.", "Ask `ont fn sql_pace`.", "Ask `ont fn sql_pace <<< '{\"parameters\":{\"pool\":\"a\",\"moon\":1}}'`.",
                     "Print `ont render <<< '{\"view\":\"units_of_intent\"}'`."):
            with self.subTest(line=line):
                code, out, number = self.judged(line)
                self.assertEqual(code, 1, out)
                self.assertIn(f"quoted_call_parameters@content/{TARGET}:{number}: ", out)

    def test_a_call_whose_body_is_no_json_fails(self):
        code, out, number = self.judged("Ask `ont fn sql_pace <<< '{pool: a}'`.")
        self.assertEqual(code, 1, out)
        self.assertIn(f"quoted_call_malformed@content/{TARGET}:{number}: ", out)

    def test_true_quotes_pass(self):
        root = self.fixture()
        for line in ("Ask `ont fn sql_pace <<< '{\"parameters\":{\"pool\":\"<pool>\"}}'` or `ont fn <name>`.", "Print `ont render <<< '{\"view\":\"units_of_intent\",\"args\":{\"intent\":\"<key>\"}}'`.",
                     "Apply `set_hold`; the code `check_not_passed` comes from the source and `open_finding` from the schema.",
                     "Run `ap check <dir> --timeout 60 -- cargo test --locked`, `ap review start`, `ap status --brief` and `ap intent check-design --strict <path>`.",
                     "The map judge_the_moon stands in no backticks."):
            self.append(root, line)
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_an_action_that_leaves_the_schema_fails_where_the_text_names_it(self):
        root = self.fixture()
        self.append(root, "Apply `ont action list set_hold <<< '{\"domain\":\"work\"}'` first.")
        path = root / "ontology/work.schema.json"
        schema = json.loads(path.read_text(encoding="utf-8"))
        del schema["action_types"]["set_hold"]
        path.write_text(json.dumps(schema), encoding="utf-8")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("action `set_hold`", out)


class PathsAndDesignRoutes(Scratch, unittest.TestCase):
    """An elided path, a path into a main checkout's files, and OFFICIAL-DOCS.md: it names the corpus's route table
    ROUTES.md and holds no route row of its own."""

    ROUTES = "runtime-references/OFFICIAL-DOCS.md"

    NAMES_THE_TABLE = "The one route table of the corpus is the file ROUTES.md at the corpus root.\n"

    def write_routes(self, root, body):
        self.rewrite(root, self.ROUTES, lambda text: body)

    def corpus(self, root, table=True):
        corpus = root / "corpus"
        corpus.mkdir()
        if table:
            (corpus / "ROUTES.md").write_text("# Routes\n", encoding="utf-8")
        return corpus

    def test_the_file_names_the_route_table_and_holds_no_row(self):
        code, out = run_check(REPO, self.corpus(self.fixture()))
        self.assertEqual(code, 0, out)
        self.assertNotIn("corpus routes: skipped", out)

    def test_a_file_that_names_no_route_table_fails_without_the_corpus(self):
        root = self.fixture()
        self.write_routes(root, "Read the corpus by its rows.\n")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("design_routes_missing@content/runtime-references/OFFICIAL-DOCS.md: it does not name the route table ROUTES.md", out)

    def test_a_route_table_missing_from_the_corpus_fails(self):
        root = self.fixture()
        code, out = run_check(root, self.corpus(root, table=False))
        self.assertEqual(code, 1, out)
        self.assertIn("design_routes_missing@content/runtime-references/OFFICIAL-DOCS.md: ", out)
        self.assertIn("ROUTES.md does not exist", out)
        # Without the corpus the file is not looked for.
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_a_route_row_in_the_file_fails_without_the_corpus(self):
        root = self.fixture()
        self.write_routes(root, self.NAMES_THE_TABLE + "\n| Question | Start |\n| --- | --- |\n"
                          "| One | `docs/area/one.md:2-5` |\n| Two | `palantir/area/two.md:1-2` |\n| Three | `text/three.txt:4` |\n"
                          "| Four | the catalog llms.txt |\n\nRead `docs/area/one.md` first.\n")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        for path in ("docs/area/one.md:2-5", "palantir/area/two.md:1-2", "text/three.txt:4"):
            self.assertIn(f"route_row_outside_routes@content/runtime-references/OFFICIAL-DOCS.md: {path}: the routes are in ROUTES.md", out)
        # A row that holds no such path, and a sentence that names one, are no route rows.
        self.assertEqual(out.count("route_row_outside_routes@"), 3, out)
        self.assertTrue(out.splitlines()[-1].endswith(" 3 errors"), out)

    def test_an_elided_path_fails(self):
        root = self.fixture()
        line = self.append(root, "Read `/root/workspace/work/ws-example/\u2026/REPORT.md` first.")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"elided_path@content/{TARGET}:{line}", out)

    def test_a_path_into_a_main_checkout_fails_and_a_pattern_passes(self):
        root = self.fixture()
        line = self.append(root, "Read `/root/workspace/platforms/lifecycle-platform/crates/ap/src/run.rs`.")
        self.append(root, "Read `git -C /root/workspace/platforms/<repo> show origin/main:<path>`.")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"main_checkout_path@content/{TARGET}:{line}", out)
        self.assertEqual(out.count("main_checkout_path@"), 1, out)

    def test_a_corpus_file_name_is_no_model_name(self):
        root = self.fixture()
        self.append(root, "Cite `docs/area/10-anthropic-claude-fable-and-mythos-5-2.md:1-9`.")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_without_the_corpus_the_check_says_so_and_names_the_skip(self):
        root = self.fixture()
        skips = root / "skips"
        skips.write_text("")
        code, out = run_check(root, skips=skips)
        self.assertEqual(code, 0, out)
        # The skip says so, and appends the ids of its rows of ci/skips.json (specs/ap/check.md R22).
        self.assertIn(f"corpus routes: skipped, {root / 'no-corpus'} is absent", out)
        self.assertEqual(skips.read_text(), "content-agents-paths\ncontent-corpus-routes\n")
        # With the corpus, no such line and no id of it.
        skips.write_text("")
        code, out = run_check(root, self.corpus(root), skips=skips)
        self.assertNotIn("corpus routes: skipped", out)
        self.assertEqual(skips.read_text(), "content-agents-paths\n")


class AgentsFile(Scratch, unittest.TestCase):
    """The always-loaded AGENTS.md (specs/content/agents-file.md): prose and lists, and existing paths."""

    def write(self, root, text):
        path = root / "content/AGENTS.md"
        path.write_text(text, encoding="utf-8")
        self.refresh_sum(root, "AGENTS.md")

    def append_lines(self, root, *lines):
        """Append lines to AGENTS.md and return the line number of each."""
        text = (root / "content/AGENTS.md").read_text(encoding="utf-8")
        first = text.count("\n") + 1
        self.write(root, text + "".join(line + "\n" for line in lines))
        return [first + n for n in range(len(lines))]

    def test_a_table_row_fails_with_its_line(self):
        root = self.fixture()
        row, fine = self.append_lines(root, "| Situation | Read |", "A line may be as long as its sentence. " * 20)
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"agents_table@content/AGENTS.md:{row}", out)
        self.assertNotIn(f"AGENTS.md:{fine}", out)

    def test_a_missing_absolute_path_fails_on_the_host(self):
        root = self.fixture(neutral=True)
        host = root / "host-agents.md"
        host.write_text("installed\n")
        missing, present, pattern = self.append_lines(
            root,
            f"- Read `{root}/no-such-dir/file.md`.",
            f"- Read `{root}/content/` and {host}.",
            "- Read `/no-such-root/<repo>/` and `/no-such-root/*.md`.",
        )
        code, out = run_check(root, host=host)
        self.assertEqual(code, 1, out)
        self.assertIn(f"agents_path_missing@content/AGENTS.md:{missing}: {root}/no-such-dir/file.md", out)
        self.assertNotIn(f"AGENTS.md:{present}:", out)
        self.assertNotIn(f"AGENTS.md:{pattern}:", out)
        self.assertNotIn("agents paths: skipped", out)

    def test_without_the_host_the_paths_are_skipped_with_one_line(self):
        root = self.fixture(neutral=True)
        added = f"- Read `{root}/no-such-dir/file.md`."
        self.append_lines(root, added)
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        self.assertNotIn("agents_path_missing@", out)
        self.assertEqual(out.count("agents paths: skipped"), 1, out)


WIDTH = REPO / "content/skills/report/scripts/width.py"
SAMPLE = "skills/report/references/board-sample.md"


def measure(draft, *args):
    """width.py of the report skill on a draft: its exit code and its findings."""
    done = subprocess.run([sys.executable, "-I", "-B", str(WIDTH), *args], input=draft, capture_output=True, text=True, timeout=60)
    return done.returncode, done.stdout


class ReportWidth(Scratch, unittest.TestCase):
    """Planted faults of the report skill's sample (references/board-sample.md): width.py finds each,
    and the check refuses the sample that carries one."""

    def fenced(self, *rows):
        return "```text\n" + "\n".join(rows) + "\n```\n"

    def test_an_open_board_and_a_drawn_box_pass(self):
        board = self.fenced("┌─ 상황판 · 10:30Z", "│ ✔ 설치 확인      installed = merged", "└─")
        self.assertEqual(measure(board), (0, ""))
        code, drawn = measure("✔ 설치 확인   ok\n▶ review   12분\n", "--box", "상황판", "--time", "10:30Z")
        self.assertEqual(code, 0, drawn)
        self.assertEqual(measure(self.fenced(*drawn.splitlines())), (0, ""))

    def test_a_line_over_80_columns_fails_counting_hangul_as_two(self):
        self.assertEqual(measure(self.fenced("가" * 40)), (0, ""))
        self.assertEqual(measure(self.fenced("가" * 40 + "x")), (1, "line 2: 81 columns\n"))

    def test_a_row_padded_with_hangul_counted_as_one_fails(self):
        draft = self.fenced("┌─ a ──┐", "│ 가가   │", "└──────┘")
        self.assertEqual(measure(draft), (1, "line 3: box row 10, border 8\n"))
        self.assertEqual(measure(self.fenced("  ┌─ a ──┐", "  │ x    │", "  └──────┘")), (0, ""))

    def test_the_sample_with_a_planted_fault_fails_the_check(self):
        root = self.fixture()
        path = root / "content" / SAMPLE
        path.write_text(path.read_text(encoding="utf-8").replace("└─\n", "│ " + "가" * 40 + "\n└─\n", 1), encoding="utf-8")
        self.refresh_sum(root, SAMPLE)
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"report_sample_width@content/{SAMPLE}: line ", out)
        self.assertIn("82 columns", out)


class OptionalSha256Sums(Scratch, unittest.TestCase):
    """ci/check-content.py works when content/SHA256SUMS is absent and still enforces it when present."""

    def test_without_sha256sums_valid_content_and_path_with_space_pass(self):
        root = self.fixture()
        self.assertFalse((root / "content/SHA256SUMS").exists())
        (root / "content/runtime-references/note with space.md").write_text("# Note\n\nPlain prose.\n", encoding="utf-8")
        code, out = run_check(root)
        self.assertEqual((code, out.splitlines()[-1].endswith(" 0 errors")), (0, True), out)

    def test_without_sha256sums_content_rules_still_fail(self):
        root = self.fixture()
        self.assertFalse((root / "content/SHA256SUMS").exists())
        line = self.append(root, "Start it with `ap frobnicate < request.json`.")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"unknown_ap_command@content/{TARGET}:{line}: `ap frobnicate`", out)

    def test_with_sha256sums_present_mismatch_and_space_path_are_checked(self):
        root = self.fixture()
        content = root / "content"
        owned = sorted(
            str(p.relative_to(content))
            for p in content.rglob("*")
            if p.is_file() and p.name not in ("SHA256SUMS", "README.md")
        )
        sums = content / "SHA256SUMS"
        sums.write_text(
            "".join(f"{hashlib.sha256((content / name).read_bytes()).hexdigest()}  {name}\n" for name in owned),
            encoding="utf-8",
        )
        space_rel = "runtime-references/note with space.md"
        space_file = content / space_rel
        space_file.write_text("# Note\n\nPlain prose.\n", encoding="utf-8")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"file_not_in_sha256sums@content/{space_rel}:", out)
        digest = hashlib.sha256(space_file.read_bytes()).hexdigest()
        sums.write_text(sums.read_text(encoding="utf-8") + f"{digest}  {space_rel}\n", encoding="utf-8")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        space_file.write_text("# Note\n\nChanged prose.\n", encoding="utf-8")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"sha256_mismatch@content/{space_rel}:", out)


class QuotedCommandsAndPaths(Scratch, unittest.TestCase):
    """Kinds a to f: ont subcommands, ont read object types, ap intent/request ops, repo programs, repo paths, Python flags."""

    def judged(self, line):
        root = self.fixture()
        number = self.append(root, line)
        code, out = run_check(root)
        return code, out, number

    def test_planted_false_names_a_to_f_fail_with_file_line_and_name(self):
        cases = (
            ("Run `ont boguscmd`.", "unknown_ont_command", "ont boguscmd"),
            ("Run `ont --sql-store DIR boguscmd`.", "unknown_ont_command", "ont boguscmd"),
            ("Run `ont --sql-store DIR schema boguscmd`.", "unknown_ont_command", "ont schema boguscmd"),
            ("Run `ont action apply --bogus-flag`.", "unknown_ont_flag", "`ont action apply --bogus-flag`"),
            ("Run `ont --bogus-global search`.", "unknown_ont_flag", "`ont search --bogus-global`"),
            ("Run `ont --store DIR search --bogus-flag`.", "unknown_ont_flag", "`ont search --bogus-flag`"),
            ("Run `ont search --markdown`.", "unknown_ont_flag", "`ont search --markdown`"),
            ("Run `ont pg check-ddl --now 1`.", "unknown_ont_flag", "`ont pg check-ddl --now`"),
            ("Run `ont pg check-ddl --store DIR`.", "unknown_ont_flag", "`ont pg check-ddl --store`"),
            ("Run `ont action apply --bogus=val`.", "unknown_ont_flag", "`ont action apply --bogus`"),
            ("Run `ont --bogus-flag`.", "unknown_ont_flag", "`ont --bogus-flag`"),
            ("Run `ont search --store DIR <<< '{\"object_type\":\"bogus_type\"}'`.", "unknown_ontology_name", "bogus_type"),
            ("Run `ont --sql-store DIR search <<< '{\"object_type\":\"bogus_type\"}'`.", "unknown_ontology_name", "bogus_type"),
            ("Run `ont render --store DIR <<< '{\"view\":\"moons\"}'`.", "unknown_ontology_name", "moons"),
            ("Run `ont fn --store DIR sql_no_such <<< '{}'`.", "unknown_ontology_name", "sql_no_such"),
            ("Run `ont action list --client codex judge_the_moon`.", "unknown_ontology_name", "judge_the_moon"),
            ('Run `ont search <<< \'{"object_type":"bogus_type"}\'`.', "unknown_ontology_name", "bogus_type"),
            ('Run `ont get <<< \'{"id":{"object_type":"bogus_type","namespace":{"instance":"x","account":"y"},"native_key":"z"}}\'`.', "unknown_ontology_name", "bogus_type"),
            ('Run `ont log <<< \'{"object_type":"bogus_type"}\'`.', "unknown_ontology_name", "bogus_type"),
            ('Run `ont describe <<< \'{"object_type":"bogus_type"}\'`.', "unknown_ontology_name", "bogus_type"),
            ('Run `ap intent <<< \'{"op":"bogus_op"}\'`.', "unknown_ap_op", "bogus_op"),
            ('Run `ap intent --store DIR <<< \'{"op":"bogus_op"}\'`.', "unknown_ap_op", "bogus_op"),
            ('Run `ap request <<< \'{"op":"bogus_op"}\'`.', "unknown_ap_op", "bogus_op"),
            ('Run `ap request --store DIR <<< \'{"op":"bogus_op"}\'`.', "unknown_ap_op", "bogus_op"),
            ("Run `ap-bogus-tool run`.", "unknown_program", "ap-bogus-tool"),
            ("Run `scripts/bogus-script.sh`.", "unknown_program", "scripts/bogus-script.sh"),
            ("Read `specs/ap/bogus-spec.md`.", "unknown_repo_path", "specs/ap/bogus-spec.md"),
            ("Read `docs/runbooks/bogus.md`.", "unknown_repo_path", "docs/runbooks/bogus.md"),
            ("Run `ap-batch-vertex submit --bogus-flag`.", "unknown_script_flag", "--bogus-flag"),
            ("Run `lead-review 1 --bogus-flag`.", "unknown_script_flag", "--bogus-flag"),
            ("Run `ap-archive plan --bogus-flag`.", "unknown_script_flag", "--bogus-flag"),
            ("Run `agy-pick --task extract --bogus-flag`.", "unknown_script_flag", "--bogus-flag"),
        )
        for line, code_name, detail in cases:
            with self.subTest(line=line):
                code, out, number = self.judged(line)
                self.assertEqual(code, 1, out)
                self.assertIn(f"{code_name}@content/{TARGET}:{number}:", out)
                self.assertIn(detail, out)
                self.assertTrue(out.splitlines()[-1].endswith(" 1 errors"), out)

    def test_true_names_a_to_f_and_placeholders_pass(self):
        root = self.fixture()
        for line in (
            "Run `ont search <<< '{\"object_type\":\"hold\",\"limit\":10}'`.",
            "Run `ont get <<< '{\"id\":{\"object_type\":\"unit\",\"namespace\":{\"instance\":\"x\",\"account\":\"y\"},\"native_key\":\"k\"}}'`.",
            "Run `ont log <<< '{\"object_type\":\"intent\"}'`.",
            "Run `ont describe <<< '{\"object_type\":\"finding\"}'`.",
            "Run `ont help` and `ont schema check <file>`.",
            "Run `ont action apply --client codex --sql-store DIR --now 1` and `ont backup --no-prune`.",
            "Run `ont --sql-store DIR search --store DIR <<< '{\"object_type\":\"hold\",\"limit\":10}'`.",
            "Run `ont fn --store DIR sql_pace <<< '{\"parameters\":{\"pool\":\"<pool>\"}}'`.",
            "Run `ont action list --client codex set_hold`.",
            "Run `ont render --store DIR <<< '{\"view\":\"units_of_intent\",\"args\":{\"intent\":\"<key>\"}}'`.",
            "Run `ap intent <<< '{\"op\":\"draft\"}'` and `ap request <<< '{\"op\":\"record\"}'`.",
            "Run `ap intent --store DIR --text <<< '{\"op\":\"draft\"}'` and `ap request --store DIR <<< '{\"op\":\"record\"}'`.",
            "Run `ap intent <<< '{\"op\":\"<op>\"}'`.",
            "Run `ap-batch-vertex submit --model gemini-helium --requests r.jsonl` and `scripts/install-ap.sh`.",
            "Read `specs/ap/run.md`, `docs/runbooks/ap-pg.md`, `specs/ap/<name>.md`, `specs/ap/*.md`, `docs/`.",
            "Other repo: `academy-platform` uses its `scripts/deliver-host.sh`.",
            "Run `lead-review 1 --author-model opus --owner-word w`.",
            "Run `ap-archive prune <id> --owner-word w --client c --agent a --session s`.",
            "Run `agy-pick --task extract --family helium --effort low`.",
        ):
            self.append(root, line)
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_short_non_empty_op_list_fails_with_ap_interface_unreadable(self):
        import re

        cases = (
            (
                "intent.rs",
                lambda text: re.sub(
                    r"(fn members\(op: &str.*?\n)    Ok\(match op \{",
                    r"\1    let allowed = match op {",
                    text,
                    count=1,
                    flags=re.S,
                ),
                "draft",
            ),
            (
                "request.rs",
                lambda text: text.replace(
                    'Some("record" | "supersede") => record(s, store, r, done).map(|v| (v, 0)),',
                    'Some("record" | "supersede") => { record(s, store, r, done).map(|v| (v, 0)) },',
                    1,
                ),
                "route",
            ),
        )
        for filename, mutate, missing_op in cases:
            with self.subTest(filename=filename):
                root = self.fixture()
                src_dir = root / "crates/ap/src"
                src_dir.unlink()
                shutil.copytree(REPO / "crates/ap/src", src_dir)
                target = src_dir / filename
                original = target.read_text(encoding="utf-8")
                mutated = mutate(original)
                self.assertNotEqual(mutated, original)
                target.write_text(mutated, encoding="utf-8")
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"ap_interface_unreadable@content/SHA256SUMS: crates/ap/src/{filename} `op` list missed", out)
                self.assertIn(missing_op, out)

    def test_empty_ont_commands_fails_with_ont_interface_unreadable(self):
        cases = (
            ("empty SPECS", "pub const SPECS: &[Spec] = &[];\n"),
            ("empty OPTIONS", "const SPECS: &[Spec] = &[Spec { command: Search, words: &[\"search\"], options: &[\"--sql-store\"] }];\nconst OPTIONS: &[(&str, &str)] = &[];\npub(crate) fn allows(command: Command, option: &str) -> bool {\n    true\n}\n"),
            ("missing OPTIONS", "const SPECS: &[Spec] = &[Spec { command: Search, words: &[\"search\"], options: &[\"--sql-store\"] }];\npub(crate) fn allows(command: Command, option: &str) -> bool {\n    true\n}\n"),
            ("missing allows", "const SPECS: &[Spec] = &[Spec { command: Search, words: &[\"search\"], options: &[\"--sql-store\"] }];\nconst OPTIONS: &[(&str, &str)] = &[(\"--sql-store\", \"DIR\")];\n"),
        )
        for label, content in cases:
            with self.subTest(label=label):
                root = self.fixture()
                engine_dir = root / "engine/crates"
                engine_dir.unlink()
                shutil.copytree(REPO / "engine/crates", engine_dir)
                usage = engine_dir / "ont/src/usage.rs"
                usage.write_text(content, encoding="utf-8")
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn("ont_interface_unreadable@content/SHA256SUMS:", out)

    def test_empty_tracked_files_fails_with_tracked_files_unreadable(self):
        root = self.fixture()
        (root / ".git").unlink()
        subprocess.run(["git", "-C", str(root), "init", "-q"], check=True)
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("tracked_files_unreadable@content/SHA256SUMS:", out)

    def test_unreadable_short_and_empty_script_flags_fail_with_script_flags_unreadable(self):
        # Unparseable Python script.
        root = self.fixture()
        scripts_dir = root / "scripts"
        scripts_dir.unlink()
        shutil.copytree(REPO / "scripts", scripts_dir)
        (scripts_dir / "ap-archive").write_text("#!/usr/bin/env python3\ndef broken(:\n", encoding="utf-8")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("script_flags_unreadable@content/SHA256SUMS: scripts/ap-archive: cannot parse Python source", out)

        # Short/missing flags: ap-archive parser yields no flags.
        root2 = self.fixture()
        scripts_dir2 = root2 / "scripts"
        scripts_dir2.unlink()
        shutil.copytree(REPO / "scripts", scripts_dir2)
        archive = scripts_dir2 / "ap-archive"
        original = archive.read_text(encoding="utf-8")
        mutated = original.replace(
            original[original.index("def parse_args(argv):"):original.index("\ndef now_utc():")],
            "def parse_args(argv):\n    return None\n",
            1,
        )
        self.assertNotEqual(mutated, original)
        archive.write_text(mutated, encoding="utf-8")
        code, out = run_check(root2)
        self.assertEqual(code, 1, out)
        self.assertIn("script_flags_unreadable@content/SHA256SUMS: scripts/ap-archive: no CLI long flags found", out)

        # New flagless script not listed in NO_FLAG_PROGRAMS.
        root3 = self.fixture()
        scripts_dir3 = root3 / "scripts"
        scripts_dir3.unlink()
        shutil.copytree(REPO / "scripts", scripts_dir3)
        (scripts_dir3 / "new-tool.py").write_text("print('hi')\n", encoding="utf-8")
        code, out = run_check(root3)
        self.assertEqual(code, 1, out)
        self.assertIn("script_flags_unreadable@content/SHA256SUMS: scripts/new-tool.py: no CLI long flags found", out)

        # Empty script flag table across both scripts/ and content/**/scripts/.
        root4 = self.fixture()
        scripts_dir4 = root4 / "scripts"
        scripts_dir4.unlink()
        scripts_dir4.mkdir()
        for rel in ("skills/agy-print/scripts/agy-pick", "skills/claude-print/scripts/claude-pick",
                    "skills/lead/scripts/lead-review", "skills/report/scripts/width.py"):
            (root4 / "content" / rel).write_text("#!/usr/bin/env python3\n", encoding="utf-8")
            self.refresh_sum(root4, rel)
        code, out = run_check(root4)
        self.assertEqual(code, 1, out)
        self.assertIn("script_flags_unreadable@content/SHA256SUMS: no Python script flags were found", out)


class DifferentialForms(Scratch, unittest.TestCase):
    """Paired true/planted forms across every verb form in content/ and every shell shape of the one reader."""

    # (label, true_line, planted_line, expected_fault_code, expected_detail)
    FORMS = (
        ("ap status brief", "Run `ap status --brief`.", "Run `ap status --moon`.", "unknown_ap_flag", "`ap status --moon`"),
        ("ap status env+path", "Run `HOME=/root /usr/local/bin/ap status --quota --text`.", "Run `HOME=/root /usr/local/bin/ap status --moon`.", "unknown_ap_flag", "`ap status --moon`"),
        ("ap status prompt", "Run `$ ap status --all --text`.", "Run `$ ap status --moon`.", "unknown_ap_flag", "`ap status --moon`"),
        ("ap status opt before", "Run `ap --store work status --brief`.", "Run `ap --moon status --brief`.", "unknown_ap_flag", "`ap status --moon`"),
        ("ap status body before flag", "Run `ap status <<< '{}' --brief`.", "Run `ap status <<< '{}' --moon`.", "unknown_ap_flag", "`ap status --moon`"),
        ("ap status pipe", "Run `echo x | ap status --wait --pr <n>`.", "Run `echo x | ap status --moon`.", "unknown_ap_flag", "`ap status --moon`"),
        ("ap status fence", "```bash\nap status --brief\n```", "```bash\nap status --moon\n```", "unknown_ap_flag", "`ap status --moon`"),
        ("ap status subword", "Run `ap status <key> --text`.", "Run `ap status moon`.", "unknown_ap_command", "`ap status moon`"),
        ("ap merge status", "Run `ap merge status --text`.", "Run `ap merge moon`.", "unknown_ap_command", "`ap merge moon`"),
        ("ap merge request path", "Run `/usr/local/bin/ap merge request < request.json`.", "Run `/usr/local/bin/ap merge request --moon`.", "unknown_ap_flag", "`ap merge --moon`"),
        ("ap review placeholder pipe", "Run `ap review <start|close> < request.json`.", "Run `ap review <start|close> --moon`.", "unknown_ap_flag", "`ap review --moon`"),
        ("ap check stop at --", "Run `ap check <dir> --timeout 60 -- cargo test --locked`.", "Run `ap check <dir> --moon -- cargo test --locked`.", "unknown_ap_flag", "`ap check --moon`"),
        ("ap deliver", "Run `ap deliver`.", "Run `ap deliver --moon`.", "unknown_ap_flag", "`ap deliver --moon`"),
        ("ap explain", "Run `ap explain --here <word>`.", "Run `ap explain --moon <word>`.", "unknown_ap_flag", "`ap explain --moon`"),
        ("ap evolve", "Run `ap evolve --target a --goal g --suite s`.", "Run `ap evolve --moon`.", "unknown_ap_flag", "`ap evolve --moon`"),
        ("ap run body", "Run `ap run <<< '{\"role\":\"a|b\"}'`.", "Run `ap run --moon <<< '{\"role\":\"a|b\"}'`.", "unknown_ap_flag", "`ap run --moon`"),
        ("ap intent sep in body", "Run `ap intent <<< '{\"op\":\"draft\",\"reason\":\"a; b\"}'`.", "Run `ap intent <<< '{\"op\":\"bogus_op\",\"reason\":\"a; b\"}'`.", "unknown_ap_op", "bogus_op"),
        ("ap intent opt before body", "Run `ap intent --store work <<< '{\"op\":\"draft\"}'`.", "Run `ap intent --store work <<< '{\"op\":\"bogus_op\"}'`.", "unknown_ap_op", "bogus_op"),
        ("ap intent opt after body", "Run `ap intent <<< '{\"op\":\"draft\"}' --text`.", "Run `ap intent <<< '{\"op\":\"bogus_op\"}' --text`.", "unknown_ap_op", "bogus_op"),
        ("ap intent check-design", "Run `ap intent check-design --strict <path>`.", "Run `ap intent check-design --moon <path>`.", "unknown_ap_flag", "`ap intent --moon`"),
        ("ap request sep in body", "Run `ap request <<< '{\"op\":\"record\",\"text\":\"a & b\"}'`.", "Run `ap request <<< '{\"op\":\"bogus_op\",\"text\":\"a & b\"}'`.", "unknown_ap_op", "bogus_op"),
        ("ap request sep after body", "Run `ap request <<< '{\"op\":\"record\"}'; echo ok`.", "Run `ap request <<< '{\"op\":\"record\"}'; ap moon`.", "unknown_ap_command", "`ap moon`"),
        ("ap subshell parens", "Run `(ap status --brief)`.", "Run `(ap moon)`.", "unknown_ap_command", "`ap moon`"),
        ("ap markdown escaped pipe", "| `ap status --brief \\| echo ok` |", "| `ap status --brief \\| ap moon` |", "unknown_ap_command", "`ap moon`"),
        ("ap unbalanced quote fallback", "Run `ap status \"unclosed`.", "Run `ap status \"unclosed --moon`.", "unknown_ap_flag", "`ap status --moon`"),
        ("ont search sep in body", "Run `ont search <<< '{\"object_type\":\"hold\",\"where\":{\"eq\":[\"status\",\"a;b\"]}}'`.", "Run `ont search <<< '{\"object_type\":\"bogus_type\",\"where\":{\"eq\":[\"status\",\"a;b\"]}}'`.", "unknown_ontology_name", "bogus_type"),
        ("ont search opt before", "Run `ont --sql-store DIR search <<< '{\"object_type\":\"hold\"}'`.", "Run `ont --sql-store DIR search <<< '{\"object_type\":\"bogus_type\"}'`.", "unknown_ontology_name", "bogus_type"),
        ("ont search opt after body", "Run `ont search <<< '{\"object_type\":\"hold\"}' --store DIR`.", "Run `ont search <<< '{\"object_type\":\"hold\"}' --bogus`.", "unknown_ont_flag", "`ont search --bogus`"),
        ("ont get sep in body", "Run `ont get <<< '{\"id\":{\"object_type\":\"unit\",\"namespace\":{\"instance\":\"x\",\"account\":\"a&&b\"},\"native_key\":\"k\"}}'`.", "Run `ont get <<< '{\"id\":{\"object_type\":\"bogus_type\",\"namespace\":{\"instance\":\"x\",\"account\":\"a&&b\"},\"native_key\":\"k\"}}'`.", "unknown_ontology_name", "bogus_type"),
        ("ont log sep in body", "Run `ont log <<< '{\"object_type\":\"intent\",\"x\":\"a||b\"}'`.", "Run `ont log <<< '{\"object_type\":\"bogus_type\",\"x\":\"a||b\"}'`.", "unknown_ontology_name", "bogus_type"),
        ("ont describe sep in body", "Run `ont describe <<< '{\"object_type\":\"unit\",\"x\":\"a(b)\"}'`.", "Run `ont describe <<< '{\"object_type\":\"bogus_type\",\"x\":\"a(b)\"}'`.", "unknown_ontology_name", "bogus_type"),
        ("ont render sep in body", "Run `ont render <<< '{\"view\":\"intents_open\"}'`.", "Run `ont render <<< '{\"view\":\"moons\",\"args\":{\"x\":\"a;b\"}}'`.", "unknown_ontology_name", "moons"),
        ("ont render pipe after body", "Run `ont render <<< '{\"view\":\"credit_pools\"}' | jq .`.", "Run `ont render <<< '{\"view\":\"moons\"}' | jq .`.", "unknown_ontology_name", "moons"),
        ("ont render fence", "```bash\nont render <<< '{\"view\":\"principles\"}'\n```", "```bash\nont render <<< '{\"view\":\"moons\"}'\n```", "unknown_ontology_name", "moons"),
        ("ont fn pipe in body", "Run `ont fn sql_pace <<< '{\"parameters\":{\"pool\":\"a|b\"}}'`.", "Run `ont fn sql_no_such <<< '{\"parameters\":{\"pool\":\"a|b\"}}'`.", "unknown_ontology_name", "sql_no_such"),
        ("ont fn path before", "Run `/usr/local/bin/ont fn sql_pace <<< '{\"parameters\":{\"pool\":\"a\"}}'`.", "Run `/usr/local/bin/ont fn sql_no_such <<< '{}'`.", "unknown_ontology_name", "sql_no_such"),
        ("ont fn env+prompt+opt between", "Run `$ FOO=1 /usr/local/bin/ont fn --store DIR sql_pace <<< '{\"parameters\":{\"pool\":\"a|b\"}}'`.", "Run `$ FOO=1 /usr/local/bin/ont fn --store DIR sql_no_such <<< '{}'`.", "unknown_ontology_name", "sql_no_such"),
        ("ont fn body before name", "Run `ont fn <<< '{\"parameters\":{\"pool\":\"a|b\"}}' sql_pace`.", "Run `ont fn <<< '{}' sql_pace`.", "quoted_call_parameters", "sql_pace"),
        ("ont fn && after body", "Run `ont fn sql_pool_daily_share <<< '{}' && echo ok`.", "Run `ont fn sql_pool_daily_share <<< '{}' && ont bogus`.", "unknown_ont_command", "`ont bogus`"),
        ("ont fn || after body", "Run `ont fn sql_decisions_due <<< '{\"parameters\":{\"kind\":\"k\"}}' || true`.", "Run `ont fn sql_decisions_due <<< '{\"parameters\":{\"kind\":\"k\"}}' || ap moon`.", "unknown_ap_command", "`ap moon`"),
        ("ont fn & after body", "Run `ont fn sql_route_model <<< '{\"parameters\":{\"risk_tier\":\"high\"}}' & wait`.", "Run `ont fn sql_route_model <<< '{\"parameters\":{\"risk_tier\":\"high\"}}' & /usr/local/bin/ont bogus`.", "unknown_ont_command", "`ont bogus`"),
        ("ont fn markdown table pipe", "| `ont fn sql_pace <<< '{\"parameters\":{\"pool\":\"a|b\"}}' \\| ap status --brief` |", "| `ont fn sql_pace <<< '{\"parameters\":{\"pool\":\"a|b\"}}' \\| ont fn sql_no_such <<< '{}'` |", "unknown_ontology_name", "sql_no_such"),
        ("ont fn unbalanced fallback", "Run `ont fn sql_pace <<< '{\"parameters\":{\"pool\":\"a\"}}'`.", "Run `ont fn sql_no_such <<< '{\"bad`.", "unknown_ontology_name", "sql_no_such"),
        ("ont action list opt between", "Run `ont action --client codex list set_hold`.", "Run `ont action --client codex list judge_the_moon`.", "unknown_ontology_name", "judge_the_moon"),
        ("ont action apply", "Run `ont action apply --client <cli>`.", "Run `ont action apply --bogus`.", "unknown_ont_flag", "`ont action apply --bogus`"),
        ("ont action validate", "Run `ont action validate --store DIR`.", "Run `ont action validate --bogus`.", "unknown_ont_flag", "`ont action validate --bogus`"),
        ("ont schema check", "Run `ont schema check <file>`.", "Run `ont schema bogus <file>`.", "unknown_ont_command", "`ont schema bogus`"),
        ("ont scenario", "Run `ont scenario --store DIR`.", "Run `ont scenario --bogus`.", "unknown_ont_flag", "`ont scenario --bogus`"),
        ("ap-batch-vertex collect subparser", "Run `ap-batch-vertex --location global collect --job j --out o`.", "Run `ap-batch-vertex --location global collect --academy`.", "unknown_script_flag", "--academy"),
        ("ap-batch-vertex collect bare", "Run `ap-batch-vertex submit --academy --model m --requests r`.", "Run `ap-batch-vertex collect --academy`.", "unknown_script_flag", "--academy"),
        ("ap-batch-vertex describe subparser", "Run `ap-batch-vertex describe`.", "Run `ap-batch-vertex describe --academy`.", "unknown_script_flag", "--academy"),
        ("ap-batch-vertex via python", "Run `python3 -I scripts/ap-batch-vertex submit --academy --model m --requests r`.", "Run `python3 -I scripts/ap-batch-vertex collect --academy`.", "unknown_script_flag", "--academy"),
        ("ap-batch-claude subparser", "Run `ap-batch-claude collect --academy --batch-id b --out o`.", "Run `ap-batch-claude status --academy`.", "unknown_script_flag", "--academy"),
        ("ap-drive subparser", "Run `ap-drive offload a b --dry-run`.", "Run `ap-drive status --dry-run`.", "unknown_script_flag", "--dry-run"),
        ("ap-archive path", "Run `/var/lib/agent-platform/deliver/lifecycle-platform/scripts/ap-archive plan <id>`.", "Run `/var/lib/agent-platform/deliver/lifecycle-platform/scripts/ap-archive plan <id> --bogus`.", "unknown_script_flag", "--bogus"),
        ("agy-pick path", "Run `content/skills/agy-print/scripts/agy-pick --task <extract|bounded|debug>`.", "Run `content/skills/agy-print/scripts/agy-pick --task extract --bogus`.", "unknown_script_flag", "--bogus"),
        ("claude-pick path", "Run `content/skills/claude-print/scripts/claude-pick --task <review|lookup|check|design|author>`.", "Run `content/skills/claude-print/scripts/claude-pick --task review --bogus`.", "unknown_script_flag", "--bogus"),
        ("lead-review path", "Run `/root/.agents/skills/lead/scripts/lead-review --author-model <m> --owner-word <k>`.", "Run `/root/.agents/skills/lead/scripts/lead-review --bogus`.", "unknown_script_flag", "--bogus"),
        ("width.py via python", "Run `python3 -I /root/.agents/skills/report/scripts/width.py --box <title>`.", "Run `python3 -I /root/.agents/skills/report/scripts/width.py --bogus`.", "unknown_script_flag", "--bogus"),
    )

    def test_differential_forms_table(self):
        root = self.fixture()
        target = root / "content" / TARGET
        base = target.read_text(encoding="utf-8")
        # All true forms pass together.
        target.write_text(base + "\n" + "\n".join(t for _, t, _, _, _ in self.FORMS) + "\n", encoding="utf-8")
        self.refresh_sum(root, TARGET)
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        # Each planted fault fails with its exact code and detail.
        for label, _, planted, fault_code, detail in self.FORMS:
            with self.subTest(label=label, planted=planted):
                target.write_text(base + "\n" + planted + "\n", encoding="utf-8")
                self.refresh_sum(root, TARGET)
                code, out = run_check(root)
                self.assertEqual(code, 1, f"{label}: expected failure, got:\n{out}")
                self.assertIn(f"{fault_code}@content/{TARGET}:", out)
                self.assertIn(detail, out)


if __name__ == "__main__":
    unittest.main()
