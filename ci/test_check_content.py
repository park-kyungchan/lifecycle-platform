"""Tests of ci/check-content.py: the verbs of `ap` and the sections of crates/ap/README.md that content/ names,
the model names and byte limits, the volatile operational values (specs/content/volatile-facts.md), the words of the Lead skill's execution mode, the paths and design routes, the form
of AGENTS.md, and the width check of the report skill's terminal visuals with its planted faults.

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
    "crates/ap/src/main.rs",
    "ci/check-content.py",
    "ci/volatile-facts-waivers.json",
    "ontology/work.schema.json",
)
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
        # The repository's limit of bytes is the base's total, which any test that appends text would pass: the copy has
        # room, and the tests of the limit set their own.
        waivers = scratch / "ci/volatile-facts-waivers.json"
        data = json.loads(waivers.read_text(encoding="utf-8"))
        data["content_bytes_limit"] = 10**9
        waivers.write_text(json.dumps(data), encoding="utf-8")
        return scratch

    def commit(self, root, when="2026-12-11T12:00:00+00:00"):
        """Make the scratch copy a Git repository whose HEAD has the commit date `when`: the one clock of the volatile-value rules."""
        env = dict(os.environ, GIT_AUTHOR_DATE=when, GIT_COMMITTER_DATE=when, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null")
        for args in (["init", "-q"], ["add", "-A"], ["-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid", "commit", "-q", "-m", "fixture"]):
            subprocess.run(["git", "-C", str(root), *args], check=True, capture_output=True, env=env)

    def append(self, root, line):
        """Append one line to a file of content/ and return its line number there."""
        path = root / "content" / TARGET
        text = path.read_text(encoding="utf-8")
        if not text.endswith("\n"):
            text += "\n"
        path.write_text(text + line + "\n", encoding="utf-8")
        sums = root / "content/SHA256SUMS"
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  {TARGET}\n" if l.endswith("  " + TARGET) else l + "\n" for l in sums.read_text().splitlines()))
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
        self.assertIn(f"unknown_ap_verb@content/{TARGET}:{line}: `ap frobnicate`", out)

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
    """specs/content/volatile-facts.md: prose states no cloud location, amount or price; a value is held once; the bytes of content/ do not rise."""

    OTHER = "runtime-references/CONCURRENT-WORK.md"
    WAIVERS = "ci/volatile-facts-waivers.json"

    def append_to(self, root, name, line):
        path = root / "content" / name
        text = path.read_text(encoding="utf-8")
        path.write_text(text + ("" if text.endswith("\n") else "\n") + line + "\n", encoding="utf-8")
        sums = root / "content/SHA256SUMS"
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  {name}\n" if l.endswith("  " + name) else l + "\n" for l in sums.read_text().splitlines()))
        return text.count("\n") + 1

    def set_waivers(self, root, waivers=None, limit=None):
        path = root / self.WAIVERS
        data = json.loads(path.read_text(encoding="utf-8"))
        if waivers is not None:
            data["waivers"] = waivers
        if limit is not None:
            data["content_bytes_limit"] = limit
        path.write_text(json.dumps(data), encoding="utf-8")

    def waiver(self, token, until="2027-01-31", file=TARGET):
        return {"file": file, "token": token, "reason": "a fixture", "until": until}

    def test_the_waiver_file_of_the_repository_holds_at_most_five_waivers(self):
        """specs/content/volatile-facts.md R5."""
        data = json.loads((REPO / self.WAIVERS).read_text(encoding="utf-8"))
        self.assertEqual(sorted(data), ["content_bytes_limit", "waivers"])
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
        bad = ['not json', '[]', '{"content_bytes_limit": 1}', '{"content_bytes_limit": "1", "waivers": []}',
               '{"content_bytes_limit": 5000000, "waivers": [{"file": "a", "token": "b", "until": "2027-01-01"}]}',
               '{"content_bytes_limit": 5000000, "waivers": [{"file": "a", "token": "b", "reason": "", "until": "2027-01-01"}]}']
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

    def test_the_bytes_of_content_may_stay_and_may_not_rise(self):
        """specs/content/volatile-facts.md R7: the limit is the base's total; one byte more fails."""
        root = self.fixture()
        total = sum(p.stat().st_size for p in (root / "content").rglob("*") if p.is_file())
        self.set_waivers(root, limit=total)
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        self.append_to(root, "skills/herdr/references/native-control.md", "x")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"content_bytes_over_limit@content/: {total + 2} bytes, limit {total}", out)
        self.set_waivers(root, limit=total + 2)
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_the_total_of_the_repository_is_within_its_limit(self):
        """specs/content/volatile-facts.md R7."""
        code, out = run_check(REPO)
        self.assertEqual(code, 0, out)
        self.assertNotIn("content_bytes_over_limit", out)


class ModelNamesAndLimits(Scratch, unittest.TestCase):
    """Only the Lead's page form may name a model; the Lead's, report's and ontology-engineering's files have byte limits."""

    MODEL_FILE = "skills/lead/references/unit-page.md"

    def append_to(self, root, name, line):
        path = root / "content" / name
        text = path.read_text(encoding="utf-8")
        path.write_text(text + ("" if text.endswith("\n") else "\n") + line + "\n", encoding="utf-8")
        sums = root / "content/SHA256SUMS"
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  {name}\n" if l.endswith("  " + name) else l + "\n" for l in sums.read_text().splitlines()))

    def test_a_model_name_in_the_page_form_passes(self):
        root = self.fixture()
        self.append_to(root, self.MODEL_FILE, "| Claude Code | Opus | another line of the table, with claude-sonnet-5-5 |")
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_the_page_form_still_has_its_routes_and_links_checked(self):
        root = self.fixture()
        self.append_to(root, self.MODEL_FILE, "See [x](gone.md) and `/root/.agents/skills/lead/references/gone.md`.")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"route_to_missing_file@content/{self.MODEL_FILE}", out)
        self.assertIn(f"broken_relative_link@content/{self.MODEL_FILE}", out)

    def test_a_model_name_in_any_other_owned_file_fails(self):
        for name in ("skills/lead/SKILL.md", "skills/lead/references/judging.md", "skills/lead/references/owner-word.md", "skills/report/SKILL.md", TARGET, "AGENTS.md"):
            with self.subTest(name=name):
                root = self.fixture()
                self.append_to(root, name, "Run the verifier on Opus.")
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"model_name_in_content@content/{name}: 'Opus'", out)
                self.assertEqual(out.count("model_name_in_content@"), 1, out)

    def test_the_lead_skill_and_its_references_have_byte_limits(self):
        for name, limit in (("skills/lead/SKILL.md", 5600), ("skills/report/SKILL.md", 6000), ("skills/lead/references/interview.md", 8000),
                            ("skills/lead/references/unit-page.md", 7000), ("skills/lead/references/judging.md", 7200),
                            ("skills/lead/references/page-looks.md", 3800),
                            ("skills/lead/references/owner-word.md", 6000),
                            ("skills/ontology-engineering/SKILL.md", 4500), ("skills/ontology-engineering/references/engine-map.md", 8000),
                            ("skills/ontology-engineering/references/proposal-form.md", 6000)):
            with self.subTest(name=name):
                root = self.fixture()
                size = len((root / "content" / name).read_bytes())
                self.append_to(root, name, "x" * (limit - size))
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"file_over_limit@content/{name}: {limit + 1} bytes, limit {limit}", out)

    def test_runtime_references_total_over_limit_fails(self):
        root = self.fixture()
        total = sum(len(p.read_bytes()) for p in (root / "content/runtime-references").glob("*.md"))
        self.append_to(root, TARGET, "x" * (48000 - total))
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("file_over_limit@content/runtime-references: 48001 bytes, limit 48000", out)


class LeadExecutionMode(Scratch, unittest.TestCase):
    """specs/content/lead-skill.md R4: the execution mode of the Lead skill holds the fixed words of its five rules."""

    SKILL = "skills/lead/SKILL.md"
    WORDS = ("session of its own", "ap status --wait", "never by a repeated", "subagent", "only the member", "ont render")

    def rewrite(self, root, change):
        """Apply change(execution mode text) -> new text to the section, and refresh its checksum."""
        path = root / "content" / self.SKILL
        text = path.read_text(encoding="utf-8")
        start = text.index("### Execution mode\n")
        end = text.index("\n## 3. ", start)
        path.write_text(text[:start] + change(text[start:end]) + text[end:], encoding="utf-8")
        sums = root / "content/SHA256SUMS"
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  {self.SKILL}\n" if l.endswith("  " + self.SKILL) else l + "\n" for l in sums.read_text().splitlines()))

    def test_the_skill_holds_every_word(self):
        section = (REPO / "content" / self.SKILL).read_text(encoding="utf-8").split("### Execution mode\n", 1)[1].split("\n## ", 1)[0]
        for word in self.WORDS:
            with self.subTest(word=word):
                self.assertIn(word, section.lower())

    def test_a_missing_word_fails_with_the_word(self):
        for word in self.WORDS:
            with self.subTest(word=word):
                root = self.fixture()
                self.rewrite(root, lambda section: section.replace(word, "x").replace(word.capitalize(), "x"))
                code, out = run_check(root)
                self.assertEqual(code, 1, out)
                self.assertIn(f"lead_execution_rule_missing@content/{self.SKILL}: `### Execution mode` lacks '{word}'", out)
                self.assertEqual(out.count("lead_execution_rule_missing@"), 1, out)

    def test_a_word_outside_the_execution_mode_does_not_count(self):
        root = self.fixture()
        self.rewrite(root, lambda section: section.replace("ont render", "a view"))
        path = root / "content" / self.SKILL
        text = path.read_text(encoding="utf-8").replace("### Design mode\n", "### Design mode\n\nRead the store by `ont render`.\n", 1)
        path.write_text(text, encoding="utf-8")
        sums = root / "content/SHA256SUMS"
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  {self.SKILL}\n" if l.endswith("  " + self.SKILL) else l + "\n" for l in sums.read_text().splitlines()))
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("lacks 'ont render'", out)

    def test_a_skill_without_the_execution_mode_fails_with_every_word(self):
        root = self.fixture()
        self.rewrite(root, lambda section: section.replace("### Execution mode", "### Running"))
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("lacks " + ", ".join(repr(w) for w in self.WORDS), out)


class PathsAndDesignRoutes(Scratch, unittest.TestCase):
    """An elided path, a path into a main checkout's files, and OFFICIAL-DOCS.md section 4: it names the corpus's route
    table ROUTES.md, holds no route row of its own, and the line ranges of a row it still holds are read."""

    ROUTES = "runtime-references/OFFICIAL-DOCS.md"

    NAMES_THE_TABLE = "The one route table of the corpus is the file ROUTES.md at the corpus root.\n"

    def write_section(self, root, body):
        path = root / "content" / self.ROUTES
        head = path.read_text(encoding="utf-8").split("\n## 4. ", 1)[0]
        path.write_text(head + "\n## 4. Local copies of the design sources\n\n" + body, encoding="utf-8")
        sums = root / "content/SHA256SUMS"
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  {self.ROUTES}\n" if l.endswith("  " + self.ROUTES) else l + "\n" for l in sums.read_text().splitlines()))

    def add_route(self, root, row):
        self.write_section(root, self.NAMES_THE_TABLE + "\n| Question | Start | Also |\n| --- | --- | --- |\n" + row + "\n")

    def corpus(self, root, table=True):
        corpus = root / "corpus"
        (corpus / "docs/area").mkdir(parents=True)
        (corpus / "docs/area/one.md").write_text("".join(f"line {n}\n" for n in range(1, 10)), encoding="utf-8")
        if table:
            (corpus / "ROUTES.md").write_text("# Routes\n", encoding="utf-8")
        return corpus

    def test_the_section_names_the_route_table_and_holds_no_row(self):
        code, out = run_check(REPO, self.corpus(self.fixture()))
        self.assertEqual(code, 0, out)
        self.assertIn("design routes: 0 line ranges checked", out)

    def test_a_section_that_names_no_route_table_fails_without_the_corpus(self):
        root = self.fixture()
        self.write_section(root, "Read the corpus by its rows.\n")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("design_routes_section_missing@content/runtime-references/OFFICIAL-DOCS.md: section 4 does not name the route table ROUTES.md", out)

    def test_a_route_table_missing_from_the_corpus_fails(self):
        root = self.fixture()
        code, out = run_check(root, self.corpus(root, table=False))
        self.assertEqual(code, 1, out)
        self.assertIn("design_routes_section_missing@content/runtime-references/OFFICIAL-DOCS.md: ", out)
        self.assertIn("ROUTES.md does not exist", out)
        # Without the corpus the file is not looked for.
        code, out = run_check(root)
        self.assertEqual(code, 0, out)

    def test_a_route_row_in_the_section_fails_without_the_corpus(self):
        root = self.fixture()
        self.write_section(root, self.NAMES_THE_TABLE + "\n| Question | Start |\n| --- | --- |\n"
                           "| One | `docs/area/one.md:2-5` |\n| Two | `palantir/area/two.md:1-2` |\n| Three | `text/three.txt:4` |\n"
                           "| Four | the catalog llms.txt |\n\nRead `docs/area/one.md` first.\n")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        for path in ("docs/area/one.md:2-5", "palantir/area/two.md:1-2", "text/three.txt:4"):
            self.assertIn(f"route_row_outside_routes@content/runtime-references/OFFICIAL-DOCS.md: {path}: a route row in section 4", out)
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

    def test_design_routes_inside_their_file_pass(self):
        root = self.fixture()
        self.add_route(root, "| A question | `docs/area/one.md:2-5` | `:7`; `:1-9` |")
        code, out = run_check(root, self.corpus(root))
        # The row is refused as a route row outside ROUTES.md; its ranges are inside its file.
        self.assertEqual(code, 1, out)
        self.assertEqual([l.split("@", 1)[0] for l in out.splitlines() if "@content/" in l], ["route_row_outside_routes"], out)
        self.assertIn("design routes: 3 line ranges checked", out)

    def test_a_design_route_past_its_file_or_to_no_file_fails(self):
        root = self.fixture()
        self.add_route(root, "| A question | `docs/area/one.md:2-50` | `docs/area/none.md:1-2` |")
        code, out = run_check(root, self.corpus(root))
        self.assertEqual(code, 1, out)
        self.assertIn("design_route_out_of_range@content/runtime-references/OFFICIAL-DOCS.md: docs/area/one.md:2-50", out)
        self.assertIn("design_route_missing_file@content/runtime-references/OFFICIAL-DOCS.md: docs/area/none.md", out)

    def test_without_the_corpus_the_routes_are_not_read(self):
        root = self.fixture()
        self.add_route(root, "| A question | `docs/area/one.md:2-50` | — |")
        skips = root / "skips"
        skips.write_text("")
        code, out = run_check(root, skips=skips)
        # The row is refused as a route row outside ROUTES.md, but its ranges are not read.
        self.assertEqual(code, 1, out)
        self.assertEqual([l.split("@", 1)[0] for l in out.splitlines() if "@content/" in l], ["route_row_outside_routes"], out)
        self.assertNotIn("design routes:", out)
        # The skip says so, and appends the ids of its rows of ci/skips.json (specs/ap/check.md R22).
        self.assertIn(f"corpus routes: skipped, {root / 'no-corpus'} is absent", out)
        self.assertEqual(skips.read_text(), "content-agents-paths\ncontent-corpus-routes\n")
        # With the corpus, no such line and no id of it.
        skips.write_text("")
        code, out = run_check(root, self.corpus(root), skips=skips)
        self.assertNotIn("corpus routes: skipped", out)
        self.assertEqual(skips.read_text(), "content-agents-paths\n")

    def test_bare_ranges_and_several_ranges_in_a_cell_are_checked(self):
        root = self.fixture()
        self.add_route(root, "| A question | `docs/area/one.md:2-5, :7, :8-99` | `:12`; `:1-9` |")
        code, out = run_check(root, self.corpus(root))
        self.assertEqual(code, 1, out)
        self.assertIn("design_route_out_of_range@content/runtime-references/OFFICIAL-DOCS.md: docs/area/one.md:8-99", out)
        self.assertIn("design_route_out_of_range@content/runtime-references/OFFICIAL-DOCS.md: docs/area/one.md:12-12", out)
        self.assertEqual(out.count("design_route_out_of_range@"), 2, out)
        self.assertIn("design routes: 5 line ranges checked", out)

    def test_a_range_with_no_path_before_it_fails(self):
        root = self.fixture()
        self.add_route(root, "| A question | `:3-4` | `docs/area/one.md:1-2` |")
        code, out = run_check(root, self.corpus(root))
        self.assertEqual(code, 1, out)
        self.assertIn("design_route_missing_file@content/runtime-references/OFFICIAL-DOCS.md: :3-4 (a range with no path before it)", out)


    def test_a_missing_route_section_fails_where_the_corpus_is(self):
        root = self.fixture()
        path = root / "content" / self.ROUTES
        path.write_text(path.read_text(encoding="utf-8").replace("\n## 4. ", "\n## 9. "), encoding="utf-8")
        sums = root / "content/SHA256SUMS"
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  {self.ROUTES}\n" if l.endswith("  " + self.ROUTES) else l + "\n" for l in sums.read_text().splitlines()))
        code, out = run_check(root, self.corpus(root))
        self.assertEqual(code, 1, out)
        self.assertIn("design_routes_section_missing@content/runtime-references/OFFICIAL-DOCS.md", out)

class AgentsFile(Scratch, unittest.TestCase):
    """The always-loaded AGENTS.md (specs/content/agents-file.md): its size, its eight sections, prose, existing paths."""

    def write(self, root, text):
        path = root / "content/AGENTS.md"
        path.write_text(text, encoding="utf-8")
        sums = root / "content/SHA256SUMS"
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  AGENTS.md\n" if l.endswith("  AGENTS.md") else l + "\n" for l in sums.read_text().splitlines()))

    def append_lines(self, root, *lines):
        """Append lines to AGENTS.md and return the line number of each."""
        text = (root / "content/AGENTS.md").read_text(encoding="utf-8")
        first = text.count("\n") + 1
        self.write(root, text + "".join(line + "\n" for line in lines))
        return [first + n for n in range(len(lines))]

    def test_over_the_byte_limit_fails(self):
        root = self.fixture()
        size = len((root / "content/AGENTS.md").read_bytes())
        self.append_lines(root, *(["y" * 99] * ((4200 - size) // 100)), "z" * ((4200 - size) % 100))
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("file_over_limit@content/AGENTS.md: 4201 bytes, limit 4200", out)

    def test_a_missing_section_fails(self):
        root = self.fixture()
        text = (root / "content/AGENTS.md").read_text(encoding="utf-8")
        self.write(root, text.replace("## 4. Evidence\n", "## 4. Proof\n"))
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("agents_section_missing@content/AGENTS.md: '## 4. Evidence'", out)
        self.assertIn("agents_section_unexpected@content/AGENTS.md: '## 4. Proof'", out)

    def test_sections_out_of_order_fail(self):
        root = self.fixture()
        text = (root / "content/AGENTS.md").read_text(encoding="utf-8")
        head, rest = text.split("## 4. Evidence\n", 1)
        evidence, tail = rest.split("## 5. Effects\n", 1)
        self.write(root, head + "## 5. Effects\n" + tail + "\n## 4. Evidence\n" + evidence)
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn("agents_sections_out_of_order@content/AGENTS.md", out)
        self.assertNotIn("agents_section_missing@", out)

    def test_a_long_line_and_a_table_row_fail_with_their_line(self):
        root = self.fixture()
        long_line, row, fine = self.append_lines(root, "w " * 201, "| Situation | Read |", "w " * 199)
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"agents_line_too_long@content/AGENTS.md:{long_line}: 402 characters, limit 400", out)
        self.assertIn(f"agents_table@content/AGENTS.md:{row}", out)
        self.assertNotIn(f"AGENTS.md:{fine}", out)
        self.assertEqual(out.count("agents_line_too_long@"), 1, out)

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
        # Cut the copy's last lines (section 8's body) so the added line fits the byte limit
        # whatever headroom the real file leaves.
        lines = (root / "content/AGENTS.md").read_text(encoding="utf-8").splitlines(keepends=True)
        while len("".join(lines).encode()) + len(added.encode()) + 1 > 4200:
            self.assertFalse(lines[-1].startswith("## "), "no body line of section 8 is left to cut")
            lines.pop()
        self.write(root, "".join(lines))
        self.append_lines(root, added)
        code, out = run_check(root)
        self.assertEqual(code, 0, out)
        self.assertNotIn("agents_path_missing@", out)
        self.assertEqual(out.count("agents paths: skipped"), 1, out)


class OntologyUseSchemaLists(Scratch, unittest.TestCase):
    """ONTOLOGY-USE.md section 2's view and function lists match ontology/work.schema.json."""

    DOC = "runtime-references/ONTOLOGY-USE.md"

    def write_doc(self, root, text):
        path = root / "content" / self.DOC
        path.write_text(text, encoding="utf-8")
        sums = root / "content/SHA256SUMS"
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  {self.DOC}\n" if l.endswith("  " + self.DOC) else l + "\n" for l in sums.read_text().splitlines()))

    def test_a_function_or_view_added_to_the_schema_fails(self):
        root = self.fixture()
        schema_path = root / "ontology/work.schema.json"
        schema = json.loads(schema_path.read_text(encoding="utf-8"))
        schema["functions"]["sql_extra_fn"] = {"kind": "sql"}
        schema_path.write_text(json.dumps(schema), encoding="utf-8")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"ontology_use_schema_mismatch@content/{self.DOC}:", out)

    def test_a_view_removed_from_the_schema_fails(self):
        root = self.fixture()
        schema_path = root / "ontology/work.schema.json"
        schema = json.loads(schema_path.read_text(encoding="utf-8"))
        schema["views"].pop("merge_queue")
        schema_path.write_text(json.dumps(schema), encoding="utf-8")
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"ontology_use_schema_mismatch@content/{self.DOC}:", out)

    def test_an_out_of_sync_list_in_ontology_use_fails(self):
        root = self.fixture()
        path = root / "content" / self.DOC
        text = path.read_text(encoding="utf-8").replace(", `sql_write_set_overlap`.", ".", 1)
        self.write_doc(root, text)
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"ontology_use_schema_mismatch@content/{self.DOC}:", out)


WIDTH = REPO / "content/skills/report/scripts/width.py"
SAMPLE = "skills/report/references/board-sample.md"


def measure(draft, *args):
    """width.py of the report skill on a draft: its exit code and its findings."""
    done = subprocess.run([sys.executable, "-I", "-B", str(WIDTH), *args], input=draft, capture_output=True, text=True, timeout=60)
    return done.returncode, done.stdout


class ReportWidth(Scratch, unittest.TestCase):
    """Planted faults of the report skill's terminal visuals (references/terminal-visuals.md): width.py finds each,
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
        shifted = self.fenced("┌─ a ──┐", "  │ x  │", "└──────┘")
        self.assertEqual(measure(shifted), (1, "line 3: box row 8, border 8, left 2, border 0\n"))
        self.assertEqual(measure(self.fenced("  ┌─ a ──┐", "  │ x    │", "  └──────┘")), (0, ""))

    def test_a_box_or_fence_never_closed_fails(self):
        self.assertEqual(measure(self.fenced("┌─ a ─┐", "│ ab  │")), (1, "line 2: box never closed\n"))
        self.assertEqual(measure(self.fenced("┌─ 상황판 · 10:30Z", "│ ✔ 확인")), (1, "line 2: box never closed\n"))
        self.assertEqual(measure(self.fenced("┌─ a ──┐", "┌─ b ──┐", "│ ab   │", "└──────┘")), (1, "line 2: box never closed\n"))
        self.assertEqual(measure("```text\nabc\n"), (1, "line 1: fence never closed\n"))
        # A fence line indented four spaces is content (CommonMark); an open board closes at └ and ─, not at └ alone.
        self.assertEqual(measure("```text\n    ```\n"), (1, "line 1: fence never closed\n"))
        self.assertEqual(measure("```text\n    ```\n```\n"), (0, ""))
        self.assertEqual(measure(self.fenced("┌─ a", "│ x", "└")), (1, "line 2: box never closed\n"))
        # Inline code of three backticks is no fence; a chain tree's └─ closes no box.
        self.assertEqual(measure(self.fenced("x") + "\n``` A`B ```\n"), (0, ""))
        self.assertEqual(measure(self.fenced("연결", " ✔ intent", " └─ ✔ unit   ← intent", "    └─ ▶ review")), (0, ""))
        # An open board closes only at a line of └ and ─: the sample without its footer fails though a tree follows.
        sample = (REPO / "content" / SAMPLE).read_text(encoding="utf-8")
        self.assertEqual(measure(sample)[0], 0)
        self.assertIn("box never closed", measure(sample.replace("\n└─\n", "\n", 1))[1])
        # A code fence holds no box: a string the command prints is not a board.
        self.assertEqual(measure("```bash\ncat <<EOF\n┌─ prefix\nEOF\n```\n"), (0, ""))

    def test_a_markdown_table_outside_a_fence_fails(self):
        self.assertEqual(measure("| a | b |\n| :-- | --: |\n| 1 | 2 |\n" + self.fenced("x")), (1, "line 2: Markdown table; draw it in a text fence\n"))
        self.assertEqual(measure("| 상태 |\n| --- |\n| 확인 |\n"), (1, "line 2: Markdown table; draw it in a text fence\n"))
        self.assertEqual(measure("| 상태 |\n:---:\n| 확인 |\n"), (1, "line 2: Markdown table; draw it in a text fence\n"))
        self.assertEqual(measure("1. | 상태 |\n   | --- |\n   | 확인 |\n"), (1, "line 2: Markdown table; draw it in a text fence\n"))
        # A delimiter row is a table only under a header row of as many cells.
        self.assertEqual(measure("a\n\n---\n\nb - c\n\n--- | ---\n\na b\n--- | ---\n\nx | y\n---\n" + self.fenced("|---|---|")), (0, ""))

    def test_the_sample_with_a_planted_fault_fails_the_check(self):
        root = self.fixture()
        path = root / "content" / SAMPLE
        path.write_text(path.read_text(encoding="utf-8").replace("└─\n", "│ " + "가" * 40 + "\n└─\n", 1), encoding="utf-8")
        sums = root / "content/SHA256SUMS"
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        sums.write_text("".join(f"{digest}  {SAMPLE}\n" if l.endswith("  " + SAMPLE) else l + "\n" for l in sums.read_text().splitlines()))
        code, out = run_check(root)
        self.assertEqual(code, 1, out)
        self.assertIn(f"report_sample_width@content/{SAMPLE}: line ", out)
        self.assertIn("82 columns", out)


if __name__ == "__main__":
    unittest.main()
