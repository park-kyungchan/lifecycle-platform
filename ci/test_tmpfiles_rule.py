"""Tests of the age lines of deploy/tmpfiles.d/agent-platform-runs.conf (specs/ap/hygiene.md R1).

The clean runs under a scratch root, so nothing of the host is read or removed. No test can set a file's change
time back, so the scratch copy of the rule ages by the modification time alone (`m:7d` for `7d`).
"""
import os
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
CONF = REPO / "deploy" / "tmpfiles.d" / "agent-platform-runs.conf"
RULES = [line.split() for line in CONF.read_text(encoding="utf-8").splitlines() if line.startswith("e ")]


class TmpfilesRuleTest(unittest.TestCase):
    # spec: specs/ap/hygiene.md#R1
    def test_each_line_names_a_prefix_of_this_repository(self):
        tracked = subprocess.run(["git", "-C", str(REPO), "grep", "-hIE", "ap-|check-skips", "--", ".", ":!deploy"],
                                 capture_output=True, text=True, check=True).stdout
        self.assertTrue(RULES)
        for words in RULES:
            self.assertEqual(words[2:], ["-", "-", "-", "7d"], words)
            self.assertTrue(words[1].startswith(("/tmp/ap-", "/tmp/check-skips.")), words)
            self.assertTrue(words[1].endswith("*") and words[1].count("*") == 1, words)
            self.assertIn(words[1][len("/tmp/"):-1], tracked, words)

    # spec: specs/ap/hygiene.md#R1
    def test_only_old_contents_of_a_named_directory_are_removed(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            conf = root / "etc" / "tmpfiles.d" / "scratch.conf"
            conf.parent.mkdir(parents=True)
            conf.write_text("".join(f"e {words[1]} - - - m:7d\n" for words in RULES), encoding="utf-8")
            old = time.time() - 8 * 86400
            files = {}
            for label, name, aged in (("gone", "ap-check.1.0/a", True), ("fresh", "ap-check.1.0/b", False),
                                      ("shared", "tmp.abcdef/a", True), ("other", "ap-other/a", True)):
                files[label] = root / "tmp" / name
                files[label].parent.mkdir(parents=True, exist_ok=True)
                files[label].write_text("x", encoding="utf-8")
                if aged:
                    os.utime(files[label], (old, old))
            done = subprocess.run(["systemd-tmpfiles", f"--root={root}", "--clean", conf.name],
                                  capture_output=True, text=True, check=False)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual({label: path.exists() for label, path in files.items()},
                             {"gone": False, "fresh": True, "shared": True, "other": True}, done.stderr)


if __name__ == "__main__":
    unittest.main()
