"""Tests of ci/check-content.py: the sections of crates/ap/README.md that content/ names, the model names, the volatile
operational values (specs/content/volatile-facts.md), the rules that only the owner may change, the commands, calls and
names the text quotes, the paths and design routes, the form of AGENTS.md (specs/content/agents-file.md), and the width
check of the report skill's sample with its planted faults.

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
    "ci/volatile-facts-waivers.json",
    "ontology/work.schema.json",
)
# Read and never changed by a test: linked, not copied.
LINKED = ("crates/ap/src", "engine/crates", "scripts")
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

    def commit(self, root, when="2026-12-11T12:00:00+00:00"):
        """Make the scratch copy a Git repository whose HEAD has the commit date `when`: the one clock of the volatile-value rules."""
        env = dict(os.environ, GIT_AUTHOR_DATE=when, GIT_COMMITTER_DATE=when, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null")
        for args in (["init", "-q"], ["add", "-A"], ["-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid", "commit", "-q", "-m", "fixture"]):
            subprocess.run(["git", "-C", str(root), *args], check=True, capture_output=True, env=env)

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
        self.append(root, 'Run `ap unit < request.json`, `ap run`, `ap gate` and `ap deliver`; see `crates/ap/README.md` sections "One stage" and "The gate" and README "One unit".')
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
        line = self.append(root, '(README "One unit" and README "Gone")')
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


class VolatileFacts(Scratch, unittest.TestCase):
    """specs/content/volatile-facts.md: prose states no cloud location, amount or price; a value is held once; sizes are reported."""

    OTHER = "runtime-references/CLI-RUNTIMES.md"
    WAIVERS = "ci/volatile-facts-waivers.json"

    def append_to(self, root, name, line):
        path = root / "content" / name
        text = path.read_text(encoding="utf-8")
        path.write_text(text + ("" if text.endswith("\n") else "\n") + line + "\n", encoding="utf-8")
        self.refresh_sum(root, name)
        return text.count("\n") + 1

    def set_waivers(self, root, waivers=None):
        path = root / self.WAIVERS
        data = json.loads(path.read_text(encoding="utf-8"))
        if waivers is not None:
            data["waivers"] = waivers
        path.write_text(json.dumps(data), encoding="utf-8")

    def waiver(self, token, until="2027-01-31", file=TARGET):
        return {"file": file, "token": token, "reason": "a fixture", "until": until}

    def test_the_waiver_file_of_the_repository_holds_at_most_five_waivers(self):
        """specs/content/volatile-facts.md R5."""
        data = json.loads((REPO / self.WAIVERS).read_text(encoding="utf-8"))
        self.assertEqual(sorted(data), ["waivers"])
        self.assertLessEqual(len(data["waivers"]), 5)

    def test_a_location_in_a_sentence_fails_with_its_file_and_line(self):
        """specs/content/volatile-facts.md R1."""
        root = self.fixture()
        line = self.append(root, "The batch runner works in us-east1 for now.")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"volatile_value_in_content@content/{TARGET}:{line}: location 'us-east1'", out)

    def test_each_class_fails_on_its_value(self):
        """specs/content/volatile-facts.md R1: the classes location, amount and price."""
        cases = [("location", "europe-west4-b", "The model runs in europe-west4-b today."),
                 ("location", "global location", "Use the global location for it."),
                 ("location", "location is global", "The location is global in this setup."),
                 ("amount", "2 TB", "The Drive holds 2 TB."), ("amount", "1.5 GiB", "A pool has 1.5 GiB."),
                 ("amount", "$20", "The credit is $20."), ("amount", "5,000 KRW", "It cost 5,000 KRW."), ("amount", "USD 30", "A grant of USD 30 stays."),
                 ("amount", "40% remaining", "About 40% remaining in the pool."), ("amount", "left 12%", "What is left 12% of the quota."),
                 ("price", "15 per", "The seat is 15 per user."), ("price", "20/mo", "The plan is 20/mo."), ("price", "12 a month", "It is 12 a month."),
                 ("price", "9 per", "A call is 9 per request.")]
        for cls, token, sentence in cases:
            with self.subTest(sentence=sentence):
                root = self.fixture()
                line = self.append(root, sentence)
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"volatile_value_in_content@content/{TARGET}:{line}: {cls} '{token}'", out)

    def test_a_count_a_percent_of_a_rule_and_a_byte_limit_are_no_amounts(self):
        """specs/content/volatile-facts.md R1: the exclusions."""
        root = self.fixture()
        for sentence in ("Cap the review at 3 rounds and wait 24 h or 4 hours.", "A suite scores 90% of the upper tier's score.",
                         "Notify at 100% budget.", "Stop below 10,240 MiB free.", "AGENTS.md has at most 4,200 bytes.",
                         "The global config and the global prefix stay; the location of the file is stated."):
            self.append(root, sentence)
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        self.assertNotIn("volatile_value", out)

    def test_a_value_in_a_fenced_block_is_no_prose(self):
        """specs/content/volatile-facts.md R1."""
        root = self.fixture()
        self.append(root, "```\ngcloud run --region us-east1 --limit 2 TB\n```")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        line = self.append(root, "After the block, us-east1 is prose again.")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"volatile_value_in_content@content/{TARGET}:{line}: location 'us-east1'", out)

    def test_the_same_token_in_inline_code_that_begins_with_a_command_name_is_admitted(self):
        """specs/content/volatile-facts.md R3."""
        root = self.fixture()
        self.append(root, "Read it with `gcloud storage ls --location us-east1` and `/usr/local/bin/tool --size 2 TB` and `./run.sh --price 5 USD`.")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_inline_code_that_is_only_the_value_or_does_not_begin_with_a_command_is_a_hit(self):
        """specs/content/volatile-facts.md R3."""
        for sentence in ("The region is `us-east1`.", "The region is `us-east1 and more`.", "The region is `--location us-east1`.", "A call to `us-east1 describe` fails."):
            with self.subTest(sentence=sentence):
                root = self.fixture()
                line = self.append(root, sentence)
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"volatile_value_in_content@content/{TARGET}:{line}: location 'us-east1'", out)

    def test_a_dated_source_on_the_line_or_the_line_before_admits_the_hit(self):
        """specs/content/volatile-facts.md R2."""
        root = self.fixture()
        self.commit(root)
        self.append(root, "The runner works in us-east1 (source: view credit_pools, 2026-12-01).")
        self.append(root, "source: the runner's describe, 2026-12-05")
        self.append(root, "It holds 2 TB.")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        self.assertNotIn("volatile_source_stale", out)

    def test_a_source_without_a_date_does_not_admit_the_hit(self):
        """specs/content/volatile-facts.md R2."""
        root = self.fixture()
        self.commit(root)
        line = self.append(root, "The runner works in us-east1 (source: its describe).")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"volatile_value_in_content@content/{TARGET}:{line}: location 'us-east1'", out)

    def test_a_source_older_than_30_days_before_head_is_listed_and_does_not_fail(self):
        """specs/content/volatile-facts.md R2: 31 days is stale, 30 days is not."""
        root = self.fixture()
        self.commit(root)
        stale = self.append(root, "It holds 2 TB (source: 2026-11-10).")
        self.append(root, "It holds 3 TB (source: 2026-11-11).")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        self.assertIn(f"volatile_source_stale@content/{TARGET}:{stale}: amount '2 TB', source 2026-11-10 is 31 days before", out)
        self.assertEqual(out.count("volatile_source_stale@"), 1, out)

    def test_the_commit_date_of_head_is_the_clock(self):
        """specs/content/volatile-facts.md R6: the same text is stale on a later head and fresh on an earlier one."""
        for when, listed in (("2026-12-11T12:00:00+00:00", True), ("2026-11-20T12:00:00+00:00", False)):
            with self.subTest(when=when):
                root = self.fixture()
                self.commit(root, when)
                self.append(root, "It holds 2 TB (source: 2026-11-01).")
                code, out = run_check(root)
                self.assertEqual((code, "volatile_source_stale@" in out), (0, listed), out)

    def test_a_dated_source_with_no_readable_commit_date_fails(self):
        """specs/content/volatile-facts.md R6."""
        root = self.fixture()
        line = self.append(root, "It holds 2 TB (source: 2026-12-01).")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"volatile_value_in_content@content/{TARGET}:{line}: amount '2 TB' has a dated source, and the commit date of HEAD is unreadable", out)

    def test_a_value_in_two_files_fails_in_each(self):
        """specs/content/volatile-facts.md R4."""
        root = self.fixture()
        self.commit(root)
        first = self.append(root, "It holds 2 TB (source: 2026-12-01).")
        second = self.append_to(root, self.OTHER, "A pool of 2 TB (source: 2026-12-02).")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"volatile_value_twice@content/{TARGET}:{first}: amount '2 TB' also stands in content/{self.OTHER}:{second}", out)
        self.assertIn(f"volatile_value_twice@content/{self.OTHER}:{second}: amount '2 TB' also stands in content/{TARGET}:{first}", out)

    def test_a_value_in_two_files_fails_however_it_is_spaced_or_cased(self):
        """specs/content/volatile-facts.md R4."""
        root = self.fixture()
        self.append(root, "The runner works in us-east1.")
        self.append_to(root, self.OTHER, "The runner works in US-EAST1.")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertEqual(out.count("volatile_value_twice@"), 2, out)

    def test_a_value_repeated_in_one_file_or_in_a_command_of_another_is_not_twice(self):
        """specs/content/volatile-facts.md R4."""
        root = self.fixture()
        self.commit(root)
        self.append(root, "It holds 2 TB (source: 2026-12-01).")
        self.append(root, "It holds 2 TB (source: 2026-12-01).")
        self.append_to(root, self.OTHER, "Ask with `gcloud storage du --size 2 TB`.")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_two_different_values_in_two_files_pass(self):
        """specs/content/volatile-facts.md R4."""
        root = self.fixture()
        self.commit(root)
        self.append(root, "It holds 2 TB (source: 2026-12-01).")
        self.append_to(root, self.OTHER, "It holds 3 TB (source: 2026-12-01).")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_a_waiver_admits_its_token_in_its_file_for_both_rules(self):
        """specs/content/volatile-facts.md R5: a waived value fails neither R1 nor R4; the same token elsewhere still fails."""
        root = self.fixture()
        self.commit(root)
        self.append(root, "The runner works in us-east1.")
        self.append_to(root, self.OTHER, "The runner works in us-east1.")
        self.set_waivers(root, [self.waiver("us-east1")])
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"volatile_value_in_content@content/{self.OTHER}", out)
        self.assertNotIn(f"@content/{TARGET}", out)
        self.assertNotIn("volatile_value_twice", out)
        self.set_waivers(root, [self.waiver("us-east1"), self.waiver("us-east1", file=self.OTHER)])
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_a_waiver_after_the_commit_date_passes_on_its_last_day_and_fails_the_day_after(self):
        """specs/content/volatile-facts.md R5 and R6: `until` is compared with the commit date of HEAD."""
        for until, ok in (("2026-12-11", True), ("2026-12-10", False)):
            with self.subTest(until=until):
                root = self.fixture()
                self.commit(root)
                line = self.append(root, "The runner works in us-east1.")
                self.set_waivers(root, [self.waiver("us-east1", until=until)])
                code, out = run_check(root)
                self.assertEqual(code, 0 if ok else 1, out)
                if not ok:
                    self.assertIn(f"volatile_waiver_invalid@{self.WAIVERS}: the waiver of 'us-east1' in {TARGET} ended {until}", out)
                    self.assertIn(f"volatile_value_in_content@content/{TARGET}:{line}", out)

    def test_more_than_five_waivers_fail(self):
        """specs/content/volatile-facts.md R5."""
        root = self.fixture()
        self.commit(root)
        tokens = [f"us-east{n}" for n in range(1, 7)]
        for token in tokens:
            self.append(root, f"It works in {token}.")
        self.set_waivers(root, [self.waiver(t) for t in tokens[:5]])
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertNotIn("volatile_waiver_invalid", out)
        self.assertIn("volatile_value_in_content", out)
        self.set_waivers(root, [self.waiver(t) for t in tokens])
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"volatile_waiver_invalid@{self.WAIVERS}: 6 waivers, at most 5", out)

    def test_a_waiver_that_matches_no_hit_fails(self):
        """specs/content/volatile-facts.md R5."""
        root = self.fixture()
        self.commit(root)
        self.set_waivers(root, [self.waiver("us-east1")])
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"volatile_waiver_invalid@{self.WAIVERS}: the waiver of 'us-east1' in {TARGET} matches no value there", out)

    def test_a_malformed_waiver_file_fails(self):
        """specs/content/volatile-facts.md R5."""
        bad = ['not json', '[]', '{}', '{"waivers": 1}', '{"content_bytes_limit": 1, "waivers": []}',
               '{"waivers": [{"file": "a", "token": "b", "until": "2027-01-01"}]}',
               '{"waivers": [{"file": "a", "token": "b", "reason": "", "until": "2027-01-01"}]}']
        for text in bad:
            with self.subTest(text=text):
                root = self.fixture()
                self.commit(root)
                (root / self.WAIVERS).write_text(text, encoding="utf-8")
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"volatile_waiver_invalid@{self.WAIVERS}: ", out)
        root = self.fixture()
        (root / self.WAIVERS).unlink()
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("volatile_waiver_invalid@", out)

    def test_a_waiver_with_no_readable_commit_date_fails(self):
        """specs/content/volatile-facts.md R6."""
        root = self.fixture()
        self.append(root, "The runner works in us-east1.")
        self.set_waivers(root, [self.waiver("us-east1")])
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("volatile_waiver_invalid@", out)
        self.assertIn("the commit date of HEAD is unreadable", out)

    def test_content_has_no_byte_limit_and_its_sizes_are_reported(self):
        """specs/content/volatile-facts.md R7: a grown file, a grown directory and a grown total fail nothing."""
        root = self.fixture()
        names = ("AGENTS.md", "skills/lead/SKILL.md", "skills/report/SKILL.md", "runtime-references/CLI-RUNTIMES.md")
        for name in names[1:]:
            self.append_to(root, name, "x" * 60000)
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        report = [l for l in out.splitlines() if l.startswith("content markdown: ")]
        self.assertEqual(len(report), 1, out)
        files = list((root / "content").rglob("*.md"))
        self.assertIn(f"content markdown: {sum(p.stat().st_size for p in files)} bytes in {len(files)} files;", report[0])
        for name in names:
            self.assertIn(f" {name}={(root / 'content' / name).stat().st_size}", report[0])


class ModelNames(Scratch, unittest.TestCase):
    """No file of content/ names a model: the policy file and the pickers do."""

    def append_to(self, root, name, line):
        path = root / "content" / name
        text = path.read_text(encoding="utf-8")
        path.write_text(text + ("" if text.endswith("\n") else "\n") + line + "\n", encoding="utf-8")
        self.refresh_sum(root, name)

    def test_a_model_name_in_an_owned_file_fails(self):
        for name in ("skills/lead/SKILL.md", "skills/lead/references/judging.md", "skills/lead/references/unit-page.md", "skills/report/SKILL.md", TARGET, "AGENTS.md"):
            with self.subTest(name=name):
                root = self.fixture()
                self.append_to(root, name, "Run the verifier on Opus.")
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"model_name_in_content@content/{name}: 'Opus'", out)
                self.assertEqual(out.count("model_name_in_content@"), 1, out)


class OwnerRules(Scratch, unittest.TestCase):
    """specs/content/agents-file.md R10: a rule that only the owner may change does not leave its file unseen."""

    def test_each_limit_of_the_owner_that_leaves_the_file_fails(self):
        for start, rule in (("- Never print or write credentials anywhere.", "no credential is printed or written"),
                            ("- Never touch another agent's session", "another agent's session is not touched"),
                            ("- Public repositories and outputs:", "no private data enters a public repository"),
                            ("- Models: only those", "the reviewer is of another model family"),
                            ("- Languages (", "the first-class languages"),
                            ("- Long-term memory is off", "long-term memory is off"),
                            ("- Keep SSH host-key checking", "SSH host keys and the Tailscale boundary stay"),
                            ("- Verify the recovery copy", "the recovery copy is verified before a deletion"),
                            ("- A change that is hard to undo", "hard-to-undo changes get a reviewed design"),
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
                                  ("skills/lead/references/interview.md", "never through a question dialog", "confirmations come as typed messages"),
                                  ("skills/lead/references/judging.md", "These always block", "what always blocks a change"),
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
                     "Run `ap check <dir> --timeout 60 -- cargo test --locked`, `ap review start`, `ap unit used <key> --evidence <text>` and `ap intent check-design --strict <path>`.",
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


if __name__ == "__main__":
    unittest.main()
