"""Tests of ci/quarantine.json and ci/quarantine.py, and of the quarantine steps of ./check (specs/ap/check.md R37).

The file's rules run on the committed file and on bad fixtures; the selection (which entries are active on a date, the
skip arguments, the retry lines) runs the same python and the same ./check the host runs, in scratch trees with a fake
cargo on PATH. Dates of the ./check tests are far in the future or the past, so they hold on any day.
Run: python3 -I -B -m unittest discover -s ci -p test_quarantine.py
"""
import datetime
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "ci" / "quarantine.py"
FILE = REPO / "ci" / "quarantine.json"
CHECK_SCRIPT = REPO / "check"
SHARDS_FILE = REPO / "ci" / "test-shards.json"

spec = importlib.util.spec_from_file_location("quarantine", SCRIPT)
quarantine = importlib.util.module_from_spec(spec)
spec.loader.exec_module(quarantine)


def entry(test="a_test", target="unit_run", entered="2026-12-01", until="2026-12-10", finding="finding-1"):
    return {"test": test, "target": target, "entered": entered, "until": until, "finding": finding}


FAKE_CARGO = r"""#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

args = sys.argv[1:]
with open(os.environ["FAKE_CARGO_LOG"], "a", encoding="utf-8") as f:
    f.write(json.dumps(args) + "\n")
target_dir = Path(os.environ.get("CARGO_TARGET_DIR", Path.cwd() / "target"))
debug_dir = target_dir / "debug"
debug_dir.mkdir(parents=True, exist_ok=True)
if not (debug_dir / "ap").exists():
    (debug_dir / "ap").write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    (debug_dir / "ap").chmod(0o755)
if "--no-run" in args and "--message-format=json" in args:
    for name in ("run", "measure"):
        exe = debug_dir / f"fake_{name}"
        exe.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        exe.chmod(0o755)
        print(json.dumps({"reason": "compiler-artifact", "target": {"name": name}, "executable": str(exe)}))
    sys.exit(0)
passes_on = json.loads(os.environ.get("FAKE_PASSES_ON", "{}"))
if len(args) >= 2 and args[-2] == "--exact":
    test = args[-1]
    seen = Path(os.environ["FAKE_STATE"]) / test
    n = int(seen.read_text()) + 1 if seen.exists() else 1
    seen.write_text(str(n))
    if test in json.loads(os.environ.get("FAKE_ZERO_TESTS", "[]")):
        print("running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 30 filtered out")
        sys.exit(0)
    if passes_on.get(test, 0) == n:
        print(f"running 1 test\ntest {test} ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 30 filtered out")
        sys.exit(0)
    print(f"test {test} ... FAILED\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 30 filtered out")
    sys.exit(101)
if os.environ.get("FAKE_MAIN_FAILS") == "1" and "--no-run" not in args:
    print("test some_other_test ... FAILED")
    sys.exit(101)
"""


MEMBERS_UNDER_TEST = ("test", "target", "entered", "until", "finding")


class FileRules(unittest.TestCase):
    """The rules of the file, on the committed file and on bad fixtures."""

    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="quarantine-test."))
        self.addCleanup(shutil.rmtree, self.root, True)
        self.tests_dir = self.root / "crates" / "ap" / "tests"
        self.tests_dir.mkdir(parents=True)
        for name in ("unit_run", "check", "gate", "run", "status", "watch", "roles"):
            (self.tests_dir / f"{name}.rs").write_text("", encoding="utf-8")

    def errs(self, entries):
        return quarantine.errors(entries, self.tests_dir)

    # spec: specs/ap/check.md#R37
    def test_the_committed_file_holds_every_rule(self):
        entries = json.loads(FILE.read_text(encoding="utf-8"))
        self.assertIsInstance(entries, list)
        found = quarantine.errors(entries, REPO / "crates" / "ap" / "tests")
        self.assertEqual(found, [], "\n".join(found))
        self.assertLessEqual(len(entries), 5)

    # spec: specs/ap/check.md#R37
    def test_a_good_entry_and_the_empty_array_hold(self):
        self.assertEqual(self.errs([]), [])
        self.assertEqual(self.errs([entry()]), [])
        self.assertEqual(self.errs([entry("r13_a_stop::inner", "check", "2026-12-01", "2026-12-15")]), [])

    # spec: specs/ap/check.md#R37
    def test_bad_fixtures_each_break_one_rule(self):
        bad = {
            "not an array": {"test": "x"},
            "not an object": ["a_test"],
            "missing member": {k: v for k, v in entry().items() if k != "finding"},
            "other member": {**entry(), "why": "flaky"},
            "test not a name": entry(test="has space"),
            "test empty": entry(test=""),
            "test not text": entry(test=7),
            "target without a file": entry(target="no_such_binary"),
            "target with a path": entry(target="../unit_run"),
            "entered not a date": entry(entered="2026-13-01"),
            "entered another form": entry(entered="2026-1-1"),
            "until not a date": entry(until="soon"),
            "until equals entered": entry(entered="2026-12-01", until="2026-12-01"),
            "until before entered": entry(entered="2026-12-05", until="2026-12-01"),
            "until 15 days after": entry(entered="2026-12-01", until="2026-12-16"),
            "finding empty": entry(finding=""),
            "finding with a space": entry(finding="a b"),
        }
        for label, value in bad.items():
            with self.subTest(label):
                data = value if label == "not an array" else [value]
                self.assertNotEqual(self.errs(data), [], label)
        self.assertEqual(self.errs([entry(entered="2026-12-01", until="2026-12-15")]), [])

    # spec: specs/ap/check.md#R37
    def test_a_name_date_target_or_finding_with_a_newline_or_control_character_is_refused(self):
        for member, value in [("test", "a_test\n"), ("test", "a\ttest"), ("test", "a_test\x00"), ("test", "a test"),
                              ("target", "unit_run\n"), ("finding", "finding-1\n"), ("finding", "find\x1fing"),
                              ("finding", "find ing"), ("entered", "2026-12-01\n"), ("until", "2026-12-10\n")]:
            with self.subTest(member=member, value=value):
                self.assertNotEqual(self.errs([{**entry(), member: value}]), [])

    # spec: specs/ap/check.md#R37
    def test_every_control_and_non_printable_character_of_a_string_member_is_refused(self):
        for char in ("\x00", "\x09", "\x0a", "\x1f", "\x7f", "\x80", "\x81", "\x85", "\x9f", "\u00ad", "\u200b",
                     "\u2028", "\u2029", "\ufeff", "\ue000", "\u0378"):
            for member in MEMBERS_UNDER_TEST:
                with self.subTest(char=char, member=member):
                    base = entry()[member]
                    for value in (base + char, char + base, base[:2] + char + base[2:]):
                        self.assertNotEqual(self.errs([{**entry(), member: value}]), [], repr(value))
        self.assertEqual(self.errs([entry(finding="finding-\u00e9\u4e2d")]), [])

    # spec: specs/ap/check.md#R37
    def test_a_source_file_that_is_not_utf8_text_is_an_error(self):
        (self.tests_dir / "check.rs").write_bytes(b"fn x() {} \xff\xfe")
        found = self.errs([entry("only_here", "unit_run")])
        self.assertTrue(any("cannot be read as UTF-8" in e for e in found), found)

    # spec: specs/ap/check.md#R37
    def test_a_test_name_that_another_binary_or_source_file_also_defines_is_refused(self):
        (self.tests_dir / "unit_run.rs").write_text("#[test]\nfn shared_name() {}\n#[test]\nfn only_here() {}\n", encoding="utf-8")
        (self.tests_dir / "check.rs").write_text("#[test]\nfn shared_name() {}\n", encoding="utf-8")
        src = self.root / "crates" / "ap" / "src"
        src.mkdir()
        (src / "lib.rs").write_text("mod m { #[test] fn only_here() {} }\n", encoding="utf-8")
        found = self.errs([entry("shared_name", "unit_run")])
        self.assertTrue(any("shared_name" in e and "crates/ap/tests/check.rs" in e for e in found), found)
        found = self.errs([entry("only_here", "unit_run")])
        self.assertTrue(any("only_here" in e and "crates/ap/src/lib.rs" in e for e in found), found)
        found = self.errs([entry("m::shared_name", "unit_run")])
        self.assertTrue(any("check.rs" in e for e in found), found)
        (self.tests_dir / "check.rs").write_text("", encoding="utf-8")
        (src / "lib.rs").write_text("", encoding="utf-8")
        self.assertEqual(self.errs([entry("shared_name", "unit_run"), entry("only_here", "unit_run")]), [])

    # spec: specs/ap/check.md#R37
    def test_no_test_twice_even_in_two_targets(self):
        found = self.errs([entry("same", "unit_run"), entry("same", "check")])
        self.assertTrue(any("twice" in e for e in found), found)

    # spec: specs/ap/check.md#R37
    def test_more_than_five_entries_trip_m9(self):
        five = [entry(f"t{i}") for i in range(5)]
        self.assertEqual(self.errs(five), [])
        found = self.errs(five + [entry("t5")])
        self.assertTrue(any("M9" in e and "6" in e for e in found), found)


class Selection(unittest.TestCase):
    """Which entries are active on a date, and what the script says on a bad file."""

    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="quarantine-select."))
        self.addCleanup(shutil.rmtree, self.root, True)
        tests = self.root / "crates" / "ap" / "tests"
        tests.mkdir(parents=True)
        for name in ("unit_run", "check", "gate"):
            (tests / f"{name}.rs").write_text("", encoding="utf-8")
        self.file = self.root / "ci" / "quarantine.json"
        self.file.parent.mkdir()

    def write(self, text):
        self.file.write_text(text if isinstance(text, str) else json.dumps(text), encoding="utf-8")

    def run_script(self, *words):
        done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *words], cwd=self.root, capture_output=True,
                              text=True, timeout=60)
        return done.returncode, done.stdout, done.stderr

    # spec: specs/ap/check.md#R37
    def test_an_entry_is_active_from_entered_through_its_until_day_utc(self):
        self.write([entry("a_test", "unit_run", "2026-12-01", "2026-12-10", "f-1")])
        cases = [("2026-11-30", True), ("2026-12-09", True), ("2026-12-10", True), ("2026-12-11", False)]
        for today, is_active in cases:
            with self.subTest(today=today):
                code, out, err = self.run_script("select", "--targets", "all", "--today", today)
                self.assertEqual((code, err), (0, ""))
                self.assertEqual(out, "unit_run\ta_test\t2026-12-10\tf-1\n" if is_active else "")

    # spec: specs/ap/check.md#R37
    def test_only_the_entries_of_the_targets_a_step_runs_are_selected(self):
        self.write([entry("one", "unit_run", finding="f-1"), entry("two", "check", finding="f-2"),
                    entry("old", "gate", "2026-01-01", "2026-01-10", "f-3")])
        run = lambda targets: self.run_script("select", "--targets", targets, "--today", "2026-12-05")
        self.assertEqual(run("all")[1], "unit_run\tone\t2026-12-10\tf-1\ncheck\ttwo\t2026-12-10\tf-2\n")
        self.assertEqual(run("check,gate")[1], "check\ttwo\t2026-12-10\tf-2\n")
        self.assertEqual(run("gate")[1], "")
        self.assertEqual(run("")[1], "")

    # spec: specs/ap/check.md#R37
    def test_the_real_clock_is_used_without_today(self):
        today = datetime.datetime.now(datetime.timezone.utc).date()
        far = today + datetime.timedelta(days=10)
        self.write([entry("live", "unit_run", today.isoformat(), far.isoformat(), "f-1"),
                    entry("dead", "check", "2020-01-01", "2020-01-10", "f-2")])
        code, out, _ = self.run_script("select", "--targets", "all")
        self.assertEqual((code, out), (0, f"unit_run\tlive\t{far.isoformat()}\tf-1\n"))

    # spec: specs/ap/check.md#R37
    def test_a_diagnostic_is_one_line_whatever_the_file_holds(self):
        evil = {**entry(finding="a\nb\x85c"), "k\ney\x1b[2J": "v", "test": "t\u2028x\r"}
        deep = "[" * 200000
        cases = [json.dumps([evil]), json.dumps([{**entry(), "test": "x\x81"}]), json.dumps({"a\nb": 1}), deep, "{\n\n\n",
                 json.dumps([entry(f"t{i}\n") for i in range(7)])]
        for text in cases:
            with self.subTest(text=text[:20]):
                self.write(text)
                code, out, err = self.run_script("check")
                self.assertEqual((code, out), (2, ""))
                self.assertEqual(err.count("\n"), 1, err)
                self.assertNotIn("Traceback", err)
                self.assertTrue(all(c.isprintable() for c in err[:-1]), repr(err))
                self.assertTrue(err.startswith("quarantine_invalid@check: ci/quarantine.json: "), err)
        code, out, err = self.run_script("check", "--file", "ci/a\nb\x85.json")
        self.assertEqual((code, err.count("\n")), (2, 1))
        self.assertTrue(all(c.isprintable() for c in err[:-1]), repr(err))
        code, out, err = self.run_script("select", "--targets", "all", "--nope\nx")
        self.assertEqual((code, err.count("\n")), (2, 1))
        self.write([entry()])
        for targets in ("a\nb", "unit run", "Unit_Run", "unit_run,../x", "ALL"):
            with self.subTest(targets=targets):
                code, out, err = self.run_script("select", "--targets", targets, "--today", "2026-12-05")
                self.assertEqual((code, out, err.count("\n")), (2, "", 1))
                self.assertTrue(err.startswith("quarantine_usage@check: "), err)
        self.assertEqual(self.run_script("select", "--targets", "unit_run,", "--today", "2026-12-05")[0], 0)

    # spec: specs/ap/check.md#R37
    def test_a_malformed_or_unreadable_file_exits_2_with_one_line_naming_it(self):
        cases = ["", "{not json", "{}", '[{"test": "x"}]', json.dumps([entry(target="no_such")]),
                 json.dumps([entry(f"t{i}") for i in range(6)])]
        for text in cases:
            with self.subTest(text=text[:30]):
                self.write(text)
                code, out, err = self.run_script("select", "--targets", "all", "--today", "2026-12-05")
                self.assertEqual((code, out), (2, ""))
                self.assertEqual(len(err.splitlines()), 1, err)
                self.assertTrue(err.startswith("quarantine_invalid@check: ci/quarantine.json: "), err)
        self.file.unlink()
        code, out, err = self.run_script("select", "--targets", "all")
        self.assertEqual((code, out), (2, ""))
        self.assertTrue(err.startswith("quarantine_invalid@check: ci/quarantine.json: cannot be read"), err)
        self.assertEqual(len(err.splitlines()), 1, err)


class CheckSteps(unittest.TestCase):
    """The Rust test path of ./check in a scratch tree with a fake cargo: skip arguments, retries, lines, status."""

    FUTURE = ("2099-12-01", "2099-12-10")
    PAST = ("2000-01-01", "2000-01-10")

    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="quarantine-check."))
        self.addCleanup(shutil.rmtree, self.root, True)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.state = self.root / "state"
        self.state.mkdir()
        (self.bin / "cargo").write_text(FAKE_CARGO, encoding="utf-8")
        (self.bin / "cargo").chmod(0o755)
        (self.bin / "ont").write_text("#!/bin/sh\necho 'ont fake'\n", encoding="utf-8")
        (self.bin / "ont").chmod(0o755)
        self.repo = self.root / "repo"
        for d in ("ci", "scripts", "ontology", "engine", "crates/ap/tests"):
            (self.repo / d).mkdir(parents=True)
        for name in ("unit_run", "check", "run", "gate"):
            (self.repo / "crates/ap/tests" / f"{name}.rs").write_text("", encoding="utf-8")
        shutil.copy2(CHECK_SCRIPT, self.repo / "check")
        shutil.copy2(SHARDS_FILE, self.repo / "ci" / "test-shards.json")
        shutil.copy2(SCRIPT, self.repo / "ci" / "quarantine.py")
        (self.repo / "ci" / "engine.sh").write_text(f"#!/bin/sh\necho '{self.bin / 'ont'}'\n", encoding="utf-8")
        for rel in ("scripts/test-install-ap.sh", "ci/host-run-scope.sh", "ontology/rehearsal.sh", "scripts/test-deliver.sh"):
            (self.repo / rel).write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
        for py in ("test_lesson_replay.py", "test_intake_suite.py", "test_question_set.py"):
            (self.repo / "ci" / py).write_text("import unittest\nclass T(unittest.TestCase):\n    def test_ok(self):\n        pass\n",
                                               encoding="utf-8")
        self.cargo_log = self.root / "cargo.log"

    def write(self, text):
        (self.repo / "ci" / "quarantine.json").write_text(text if isinstance(text, str) else json.dumps(text), encoding="utf-8")

    def run_check(self, *args, passes_on=None, main_fails=False, zero_tests=()):
        self.cargo_log.unlink(missing_ok=True)
        for old in self.state.iterdir():
            old.unlink()
        env = {
            "PATH": f"{self.bin}:{os.environ.get('PATH', '/usr/bin:/bin')}",
            "HOME": str(self.root),
            "TMPDIR": str(self.root),
            "HOST_CARGO_LOCK": str(self.root / "absent.lock"),
            "FAKE_CARGO_LOG": str(self.cargo_log),
            "FAKE_STATE": str(self.state),
            "FAKE_PASSES_ON": json.dumps(passes_on or {}),
            "FAKE_ZERO_TESTS": json.dumps(list(zero_tests)),
            "FAKE_MAIN_FAILS": "1" if main_fails else "0",
        }
        done = subprocess.run(["bash", str(self.repo / "check"), *args], cwd=self.repo, env=env, capture_output=True,
                              text=True, timeout=60)
        calls = [json.loads(line) for line in self.cargo_log.read_text(encoding="utf-8").splitlines()] \
            if self.cargo_log.exists() else []
        return done, calls

    def quarantine_lines(self, done):
        return [line for line in done.stdout.splitlines() if line.startswith("quarantine: ")]

    # spec: specs/ap/check.md#R37
    def test_an_empty_file_changes_no_cargo_argument(self):
        self.write("[]")
        done, calls = self.run_check("test", "--shard", "check")
        self.assertEqual(done.returncode, 0, done.stderr)
        shard = json.loads((self.repo / "ci" / "test-shards.json").read_text(encoding="utf-8"))["check"]
        expected = ["test", "--locked", "-p", "ap"] + [w for t in shard for w in ("--test", t)]
        self.assertEqual(calls, [expected])
        self.assertEqual(self.quarantine_lines(done), [])

    # spec: specs/ap/check.md#R37
    def test_the_shard_skips_its_active_entries_exactly_and_retries_each_alone(self):
        self.write([entry("r13_slow", "unit_run", *self.FUTURE, "finding-9"),
                    entry("r14_other", "unit_run", *self.FUTURE, "finding-8"),
                    entry("elsewhere", "run", *self.FUTURE, "finding-7")])
        done, calls = self.run_check("test", "--shard", "unit-run", passes_on={"r13_slow": 1, "r14_other": 2})
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        main = calls[0]
        self.assertEqual(main[:4], ["test", "--locked", "-p", "ap"])
        self.assertEqual(main[-6:], ["--", "--skip", "r13_slow", "--skip", "r14_other", "--exact"])
        self.assertNotIn("elsewhere", main)
        self.assertEqual(calls[1:], [
            ["test", "--locked", "-p", "ap", "--test", "unit_run", "--", "--exact", "r13_slow"],
            ["test", "--locked", "-p", "ap", "--test", "unit_run", "--", "--exact", "r14_other"],
            ["test", "--locked", "-p", "ap", "--test", "unit_run", "--", "--exact", "r14_other"],
        ])
        self.assertEqual(self.quarantine_lines(done), [
            "quarantine: r13_slow passed (until 2099-12-10, finding-9)",
            "quarantine: r14_other passed (until 2099-12-10, finding-8)",
        ])
        self.assertEqual(done.stdout.splitlines()[-1], "check: ok (test unit-run)")

    # spec: specs/ap/check.md#R37
    def test_a_test_that_fails_twice_leaves_its_cargo_output_and_one_line_and_does_not_block(self):
        self.write([entry("r13_flaky", "unit_run", *self.FUTURE, "finding-9")])
        done, calls = self.run_check("test", "--shard", "unit-run", passes_on={})
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertEqual(len([c for c in calls if c[-2:] == ["--exact", "r13_flaky"]]), 2)
        self.assertIn("test r13_flaky ... FAILED", done.stdout)
        self.assertEqual(self.quarantine_lines(done),
                         ["quarantine: r13_flaky failed twice, not blocking until 2099-12-10 (finding-9)"])
        self.assertEqual(done.stdout.splitlines()[-1], "check: ok (test unit-run)")

    # spec: specs/ap/check.md#R37
    def test_an_entry_whose_until_has_passed_is_ignored_and_its_test_runs_in_the_main_run(self):
        self.write([entry("r13_old", "unit_run", *self.PAST, "finding-9")])
        done, calls = self.run_check("test", "--shard", "unit-run")
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertEqual(len(calls), 1)
        self.assertNotIn("--skip", calls[0])
        self.assertNotIn("--exact", calls[0])
        self.assertEqual(self.quarantine_lines(done), [])

    # spec: specs/ap/check.md#R37
    def test_a_failure_of_the_main_run_still_fails_the_check_after_the_retries(self):
        self.write([entry("r13_slow", "unit_run", *self.FUTURE, "finding-9")])
        done, calls = self.run_check("test", "--shard", "unit-run", passes_on={"r13_slow": 1}, main_fails=True)
        self.assertEqual(done.returncode, 101)
        self.assertIn("test some_other_test ... FAILED", done.stdout)
        self.assertEqual(self.quarantine_lines(done), ["quarantine: r13_slow passed (until 2099-12-10, finding-9)"])
        self.assertNotIn("check: ok", done.stdout)

    # spec: specs/ap/check.md#R37
    def test_a_retry_that_ran_one_test_and_passed_is_a_pass(self):
        self.write([entry("r13_slow", "unit_run", *self.FUTURE, "finding-9")])
        done, calls = self.run_check("test", "--shard", "unit-run", passes_on={"r13_slow": 1})
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertIn("test result: ok. 1 passed;", done.stdout)
        self.assertEqual(self.quarantine_lines(done), ["quarantine: r13_slow passed (until 2099-12-10, finding-9)"])

    # spec: specs/ap/check.md#R37
    def test_a_retry_that_ran_no_test_says_not_found_and_fails_the_step_with_exit_1(self):
        self.write([entry("r13_gone", "unit_run", *self.FUTURE, "finding-9"),
                    entry("r14_here", "unit_run", *self.FUTURE, "finding-8")])
        done, calls = self.run_check("test", "--shard", "unit-run", passes_on={"r14_here": 1}, zero_tests=["r13_gone"])
        self.assertEqual(done.returncode, 1, done.stdout + done.stderr)
        self.assertEqual(self.quarantine_lines(done), [
            "quarantine: r13_gone not found in unit_run (finding-9): remove the entry",
            "quarantine: r14_here passed (until 2099-12-10, finding-8)",
        ])
        self.assertEqual(len([c for c in calls if c[-1] == "r13_gone"]), 1)
        self.assertNotIn("check: ok", done.stdout)
        done, calls = self.run_check("test", passes_on={"r14_here": 1}, zero_tests=["r13_gone"])
        self.assertEqual(done.returncode, 1, done.stdout + done.stderr)
        self.assertIn("quarantine: r13_gone not found in unit_run (finding-9): remove the entry", done.stdout)

    # spec: specs/ap/check.md#R37
    def test_the_exit_is_the_main_runs_when_it_failed_even_if_a_retry_found_no_test(self):
        self.write([entry("r13_gone", "unit_run", *self.FUTURE, "finding-9")])
        done, calls = self.run_check("test", "--shard", "unit-run", main_fails=True, zero_tests=["r13_gone"])
        self.assertEqual(done.returncode, 101)
        self.assertEqual(self.quarantine_lines(done), ["quarantine: r13_gone not found in unit_run (finding-9): remove the entry"])

    # spec: specs/ap/check.md#R37
    def test_the_full_step_skips_every_active_entry_and_the_tail_none(self):
        self.write([entry("r13_slow", "unit_run", *self.FUTURE, "finding-9"), entry("g_slow", "gate", *self.FUTURE, "finding-8")])
        done, calls = self.run_check("test", passes_on={"r13_slow": 1, "g_slow": 1})
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertEqual(calls[0], ["test", "--workspace", "--locked", "--", "--skip", "r13_slow", "--skip", "g_slow", "--exact"])
        self.assertEqual(calls[1][:7], ["test", "--locked", "-p", "ap", "--test", "unit_run", "--"])
        self.assertEqual([c[-1] for c in calls[1:3]], ["r13_slow", "g_slow"])
        self.assertEqual(len(self.quarantine_lines(done)), 2)
        done, calls = self.run_check("test", "--shard", "tail")
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertEqual(calls[0], ["test", "--locked", "-p", "ap", "--lib", "--bins"])
        self.assertEqual(calls[1], ["test", "--locked", "-p", "ap", "--doc"])
        self.assertEqual(self.quarantine_lines(done), [])
        self.assertTrue(all("--skip" not in c for c in calls))

    # spec: specs/ap/check.md#R37
    def test_a_name_that_two_binaries_share_fails_the_check_with_exit_2_before_any_cargo_run(self):
        for name in ("unit_run", "check"):
            (self.repo / "crates/ap/tests" / f"{name}.rs").write_text("#[test]\nfn shared_name() {}\n", encoding="utf-8")
        self.write([entry("shared_name", "unit_run", *self.FUTURE, "finding-9")])
        for args in (("test", "--shard", "unit-run"), ("test",)):
            with self.subTest(args=args):
                done, calls = self.run_check(*args)
                self.assertEqual((done.returncode, calls), (2, []))
                self.assertTrue(done.stderr.startswith("quarantine_invalid@check: ci/quarantine.json: "), done.stderr)
                self.assertIn("crates/ap/tests/check.rs", done.stderr)

    # spec: specs/ap/check.md#R37
    def test_every_mode_that_reads_a_malformed_file_ends_with_exit_2_and_its_one_line(self):
        self.write("{oops")
        for args in (("python",), ("content",), ("all",), ("lint",), ("engine",), ("test",), ("test", "--shard", "unit-run"),
                     ("test", "--shard", "tail")):
            with self.subTest(args=args):
                done, calls = self.run_check(*args)
                self.assertEqual(done.returncode, 2, done.stdout + done.stderr)
                self.assertEqual(calls, [])
                self.assertEqual(len(done.stderr.splitlines()), 1, done.stderr)
                self.assertTrue(done.stderr.startswith("quarantine_invalid@check: ci/quarantine.json: "), done.stderr)

    # spec: specs/ap/check.md#R37
    def test_a_malformed_file_is_reported_before_the_engine_selection_fails(self):
        (self.repo / "ci" / "engine.sh").write_text("#!/bin/sh\necho 'engine_unavailable@check' >&2\nexit 3\n", encoding="utf-8")
        for text in ("{oops", json.dumps([entry(target="no_such")])):
            for args in (("test",), ("all",), ("test", "--shard", "tail")):
                with self.subTest(text=text[:10], args=args):
                    self.write(text)
                    done, calls = self.run_check(*args)
                    self.assertEqual((done.returncode, calls), (2, []))
                    self.assertTrue(done.stderr.startswith("quarantine_invalid@check: ci/quarantine.json: "), done.stderr)
                    self.assertNotIn("engine_unavailable", done.stderr)
        self.write("[]")
        done, _ = self.run_check("test")
        self.assertEqual(done.returncode, 3, done.stdout + done.stderr)

    # spec: specs/ap/check.md#R37
    def test_a_malformed_file_fails_the_check_with_exit_2_before_any_cargo_run(self):
        for text in ("{oops", json.dumps([entry(target="no_such")])):
            with self.subTest(text=text[:20]):
                self.write(text)
                done, calls = self.run_check("test", "--shard", "unit-run")
                self.assertEqual(done.returncode, 2)
                self.assertEqual(calls, [])
                self.assertIn("ci/quarantine.json", done.stderr)
                self.assertEqual(len(done.stderr.splitlines()), 1, done.stderr)


if __name__ == "__main__":
    unittest.main()
