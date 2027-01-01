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
            expected_age = "1d" if words[1] in ("/tmp/ap-academy-rehearse-*", "/tmp/ap-rehearsal.*") else "7d"
            self.assertEqual(words[2:], ["-", "-", "-", expected_age], words)
            self.assertTrue(words[1].startswith(("/tmp/ap-", "/tmp/check-skips.")), words)
            self.assertTrue(words[1].endswith("*") and words[1].count("*") == 1, words)
            self.assertIn(words[1][len("/tmp/"):-1], tracked, words)

    # spec: specs/ap/hygiene.md#R1
    def test_only_old_contents_of_a_named_directory_are_removed(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            conf = root / "etc" / "tmpfiles.d" / "scratch.conf"
            conf.parent.mkdir(parents=True)
            conf.write_text("".join(f"e {words[1]} - - - m:{words[5]}\n" for words in RULES), encoding="utf-8")
            old = time.time() - 8 * 86400
            two_days = time.time() - 2 * 86400
            files = {}
            for label, name, stamp in (
                ("gone", "ap-check.1.0/a", old),
                ("fresh", "ap-check.1.0/b", None),
                ("two_day_check", "ap-check.1.0/c", two_days),
                ("rehearse_gone", "ap-academy-rehearse-123/a", two_days),
                ("rehearse_fresh", "ap-academy-rehearse-123/b", None),
                ("rehearsal_gone", "ap-rehearsal.abc/a", two_days),
                ("rehearsal_fresh", "ap-rehearsal.abc/b", None),
                ("shared", "tmp.abcdef/a", old),
                ("other", "ap-other/a", old),
            ):
                files[label] = root / "tmp" / name
                files[label].parent.mkdir(parents=True, exist_ok=True)
                files[label].write_text("x", encoding="utf-8")
                if stamp is not None:
                    os.utime(files[label], (stamp, stamp))
            done = subprocess.run(["systemd-tmpfiles", f"--root={root}", "--clean", conf.name],
                                  capture_output=True, text=True, check=False)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertEqual(
                {label: path.exists() for label, path in files.items()},
                {
                    "gone": False,
                    "fresh": True,
                    "two_day_check": True,
                    "rehearse_gone": False,
                    "rehearse_fresh": True,
                    "rehearsal_gone": False,
                    "rehearsal_fresh": True,
                    "shared": True,
                    "other": True,
                },
                done.stderr,
            )

    # spec: specs/ap/hygiene.md#R1
    def test_rehearsal_removes_its_directory_on_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(os.environ, TMPDIR=tmp)
            done = subprocess.run(
                ["bash", str(REPO / "ontology" / "rehearsal.sh"), "/bin/false"],
                capture_output=True,
                text=True,
                env=env,
                check=False,
            )
            self.assertEqual(done.returncode, 1, done.stderr)
            self.assertEqual(list(Path(tmp).iterdir()), [])


if __name__ == "__main__":
    unittest.main()
