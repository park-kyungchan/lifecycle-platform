"""Offline tests of scripts/ap-academy-rehearse: what it refuses before it reads, what it calls a difference, and that a
failure leaves nothing. The whole rehearsal on a real server is ci/test_private_database.py. No container starts: a
fake `docker` on PATH notes every call and fails `run`."""
import importlib.machinery
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "ap-academy-rehearse"
loader = importlib.machinery.SourceFileLoader("ap_academy_rehearse", str(SCRIPT))
spec = importlib.util.spec_from_loader("ap_academy_rehearse", loader)
rehearse = importlib.util.module_from_spec(spec)
loader.exec_module(rehearse)

FAKE_DOCKER = '''#!/bin/sh
echo "$*" >> "$FAKE_LOG"
[ "$1" != run ] || { echo "no server today" >&2; exit 125; }
[ "$1 $2" != "container inspect" ] || exit 1
'''


class Rehearse(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        (self.root / "bin").mkdir()
        (self.root / "scratch").mkdir()
        (self.root / "bin" / "docker").write_text(FAKE_DOCKER)
        (self.root / "bin" / "docker").chmod(0o755)
        self.log = self.root / "log"
        self.env = {"PATH": f"{self.root / 'bin'}:/usr/bin:/bin", "FAKE_LOG": str(self.log),
                    "TMPDIR": str(self.root / "scratch")}

    def run_it(self, *args, **env):
        cp = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *args], capture_output=True, text=True, timeout=60,
                            env={**self.env, **env})
        return cp.returncode, [json.loads(l) for l in cp.stdout.splitlines()]

    def test_a_file_of_the_live_store_is_refused_before_any_read(self):
        link = self.root / "academy_memory-20261101T000000Z.sqlite"
        link.symlink_to(rehearse.LIVE + "/academy_memory.sqlite")
        for path in (rehearse.LIVE + "/academy_memory.sqlite", rehearse.LIVE + "/backup/../academy_memory.sqlite",
                     str(link)):
            code, lines = self.run_it("--backup", path)
            self.assertEqual((code, lines[0]["error"]), (2, "usage"), path)
            self.assertIn("live store", lines[0]["detail"])
        self.assertFalse(self.log.exists())

    def test_the_newest_backup_is_the_default(self):
        for day in ("20261101", "20261103", "20261102"):
            (self.root / f"academy_memory-{day}T000000Z.sqlite").write_bytes(b"x")
        (self.root / "academy_read-20261104T000000Z.sqlite").write_bytes(b"x")
        _, lines = self.run_it(AP_REHEARSE_BACKUP_DIR=str(self.root))
        self.assertEqual(Path(lines[0]["backup"]).name, "academy_memory-20261103T000000Z.sqlite")

    def test_wrong_arguments_exit_2(self):
        for args in (("--runs", "0"), ("--runs",), ("--keep", "x"), ("--runs", "1", "--runs", "2")):
            code, lines = self.run_it(*args)
            self.assertEqual((code, lines[0]["error"]), (2, "usage"), args)

    def test_a_failed_step_names_itself_and_leaves_neither_container_nor_copy(self):
        source = self.root / "copy.sqlite"
        source.write_bytes(b"invented")
        code, lines = self.run_it("--backup", str(source))
        self.assertEqual((code, lines[-1]["ok"], lines[-1]["error"]["step"]), (2, False, "server"), lines)
        self.assertEqual((lines[-2]["step"], lines[-2]["ok"]), ("cleanup", True))
        name = lines[0]["container"]
        self.assertIn(f"rm --force --volumes {name}", self.log.read_text())
        self.assertEqual(os.listdir(self.root / "scratch"), [])

    def test_the_copy_goes_even_when_docker_is_missing_or_hangs(self):
        source = self.root / "copy.sqlite"
        source.write_bytes(b"invented")
        (self.root / "bin" / "docker").unlink()
        code, lines = self.run_it("--backup", str(source), PATH=str(self.root / "bin"))
        self.assertEqual((code, lines[-1]["ok"], lines[-2]["step"], lines[-2]["ok"]), (2, False, "cleanup", False), lines)
        self.assertIn("docker does not answer", lines[-2]["error"])
        self.assertEqual(os.listdir(self.root / "scratch"), [])

        copy = self.root / "scratch" / "hangs"
        copy.mkdir()
        held = rehearse.Rehearsal({"--runs": "1", "--bin": None}, str(source), str(copy))
        with mock.patch.object(rehearse.subprocess, "run", side_effect=subprocess.TimeoutExpired("docker", 600)):
            self.assertFalse(held.cleanup())
        self.assertFalse(copy.exists())

    def test_the_server_has_no_network_and_at_most_512_mb_and_is_not_the_hosts(self):
        source = self.root / "copy.sqlite"
        source.write_bytes(b"invented")
        self.run_it("--backup", str(source), AP_PG_CONTAINER="ap-pg", AP_PG_DIR="/nonexistent")
        run = next(l for l in self.log.read_text().splitlines() if l.startswith("run "))
        for flag in ("--network none", "--memory 512m", "--memory-swap 512m"):
            self.assertIn(flag, run)
        self.assertNotIn("--publish", run)
        self.assertRegex(run, r"--name ap-academy-rehearse-\d+ ")
        self.assertNotIn("/nonexistent", run)

    def test_one_unequal_member_or_none_at_all_is_a_difference(self):
        self.assertTrue(rehearse.all_equal({"a": {"equal": True}, "b": [{"equal": True}]}))
        for bad in ({}, {"a": {"equal": True}, "b": [{"equal": False}]}, {"a": {"equal": "true"}}):
            self.assertFalse(rehearse.all_equal(bad), bad)


if __name__ == "__main__":
    unittest.main()
