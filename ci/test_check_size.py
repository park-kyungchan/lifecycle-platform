"""Tests of ci/check-size.py (specs/ap/check.md R45) on a scratch repository."""
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "check-size.py"
RUST = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn b() {}\n}\nfn c() {}\n"


class CheckSizeTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        self.put("crates/ap/src/a.rs", RUST)
        self.put("crates/ap/tests/a.rs", "fn t() {}\n")
        self.put("engine/README.md", "no program\n")
        self.put("ci/test_a.py", "pass\n")
        self.put("scripts/tool", "#!/bin/sh\ntrue\n")

    def put(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        subprocess.run(["git", "-C", str(self.root), "add", name], check=True)

    def run_check(self, *args):
        return subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *args, str(self.root)],
                              capture_output=True, text=True, check=False)

    def recorded(self):
        return json.loads((self.root / "ci" / "size.json").read_text())

    # spec: specs/ap/check.md#R45
    def test_source_and_tests_are_counted_apart(self):
        done = self.run_check("--write")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.recorded()["source"], {"crates/ap": 2, "engine": 0, "ci": 0, "scripts": 2})
        self.assertEqual(self.recorded()["tests"], {"crates/ap": 5, "engine": 0, "ci": 1, "scripts": 0})

    # spec: specs/ap/check.md#R45
    def test_source_above_its_room_fails_and_only_an_edit_raises_the_number(self):
        self.run_check("--write")
        self.put("crates/ap/tests/a.rs", "fn t() {}\n" * 900)
        self.put("scripts/tool", "#!/bin/sh\n" + "true\n" * 201)
        self.assertEqual(self.run_check().returncode, 0)
        self.put("scripts/tool", "#!/bin/sh\n" + "true\n" * 202)
        for args in ((), ("--write",)):
            done = self.run_check(*args)
            self.assertEqual(done.returncode, 1, done.stdout)
            self.assertIn("size_over@check-size: scripts: 203 source lines, 2 recorded", done.stderr)
        record = self.recorded()
        record["source"]["scripts"] = 203
        for reason, code in (("", 1), ("A tool that replaces two.", 0)):
            (self.root / "ci" / "size.json").write_text(json.dumps(dict(record, reason=reason)))
            self.assertEqual(self.run_check().returncode, code, reason)

    # spec: specs/ap/check.md#R45
    def test_write_lowers_a_number(self):
        self.put("scripts/tool", "#!/bin/sh\n" + "true\n" * 50)
        self.run_check("--write")
        self.put("scripts/tool", "#!/bin/sh\n")
        self.run_check("--write")
        self.assertEqual(self.recorded()["source"]["scripts"], 1)


if __name__ == "__main__":
    unittest.main()
