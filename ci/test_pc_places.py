"""Unit tests for scripts/pc-places/{start,place,drop-build-cache,drop-build-cache.py}.

Run: python3 -I -B -m unittest discover -s ci -p test_pc_places.py
"""
import importlib.machinery
import importlib.util
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
PC_DIR = REPO / "scripts" / "pc-places"
START = PC_DIR / "start"
PLACE = PC_DIR / "place"
DROP = PC_DIR / "drop-build-cache"
DROP_PY = PC_DIR / "drop-build-cache.py"


def load_script(name, path):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class PcPlacesTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="pc-places-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.repo_before = sorted(p.name for p in PC_DIR.iterdir())

    def tearDown(self):
        # Nothing under scripts/pc-places/ may be written at runtime.
        self.assertEqual(sorted(p.name for p in PC_DIR.iterdir()), self.repo_before)

    def test_start_parse_args_and_rank(self):
        mod = load_script("pc_places_start", START)
        self.assertIsNone(mod.parse_args([]))
        self.assertIsNone(mod.parse_args(["c", "echo", "hi"]))
        self.assertEqual(mod.parse_args(["--first", "--wait", "12", "any", "echo", "ok"]), (12, True, ["any", "echo", "ok"]))
        # Empty default priority intents: --first is rank 2, others rank 3.
        self.assertEqual(mod.compute_rank(["/root/workspace/work/alpha"], first=False, priority_intents=()), 3)
        self.assertEqual(mod.compute_rank(["/root/workspace/work/alpha"], first=True, priority_intents=()), 2)
        # Custom PC_PLACES_PRIORITY_INTENTS assigns ranks 0, 1, ...
        intents = ("proj-a", "proj-b")
        self.assertEqual(mod.compute_rank(["/root/workspace/work/proj-a/wt/x"], priority_intents=intents), 0)
        self.assertEqual(mod.compute_rank(["/root/workspace/work/proj-b"], priority_intents=intents), 1)
        self.assertEqual(mod.compute_rank(["/root/workspace/work/other"], first=True, priority_intents=intents), 2)
        self.assertEqual(mod.compute_rank(["/root/workspace/work/other"], first=False, priority_intents=intents), 3)

    def test_start_non_pc_ap_run_skips_absent_cloud_author_cleanly(self):
        state = self.tmp / "state"
        env = os.environ.copy()
        env["PC_PLACES_STATE_DIR"] = str(state)
        r = subprocess.run(
            [sys.executable, "-I", "-B", str(START), "--wait", "1", "any", "ap", "run"],
            input=json.dumps({"cwd": str(self.tmp)}),
            text=True,
            capture_output=True,
            env=env,
        )
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("cloud-author is absent", r.stderr)

    def test_place_pc_only_form_validation(self):
        state = self.tmp / "state"
        env = os.environ.copy()
        env["PC_PLACES_STATE_DIR"] = str(state)

        # Missing request file exits non-zero.
        r = subprocess.run([sys.executable, "-I", "-B", str(PLACE), str(self.tmp / "missing.json"), "--pc-only"], capture_output=True, text=True, env=env)
        self.assertNotEqual(r.returncode, 0)

        # Non-git directory fails --pc-only with exit 2.
        req_nongit = self.tmp / "nongit.json"
        req_nongit.write_text(json.dumps({"cwd": str(self.tmp), "out": str(self.tmp / "out1")}), encoding="utf-8")
        r = subprocess.run([sys.executable, "-I", "-B", str(PLACE), str(req_nongit), "--pc-only"], capture_output=True, text=True, env=env)
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertIn("no Git worktree", r.stderr)

        # Without --pc-only and with absent cloud-author, also exits 2 cleanly instead of spinning.
        r = subprocess.run([sys.executable, "-I", "-B", str(PLACE), str(req_nongit)], capture_output=True, text=True, env=env)
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertIn("cloud-author is absent", r.stderr)

        # Extra limit key fails --pc-only with exit 2.
        req_lim = self.tmp / "lim.json"
        req_lim.write_text(json.dumps({"cwd": str(self.tmp), "out": str(self.tmp / "out2"), "limits": {"network": True}}), encoding="utf-8")
        r = subprocess.run([sys.executable, "-I", "-B", str(PLACE), str(req_lim), "--pc-only"], capture_output=True, text=True, env=env)
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertIn("limits other than", r.stderr)

        # Clean git worktree transforms to host="pc" and drops limits.write.
        wt = self.tmp / "repo"
        wt.mkdir()
        subprocess.run(["git", "-C", str(wt), "init", "-q"], check=True)
        mod = load_script("pc_places_place", PLACE)
        out = mod.pc_form({"cwd": str(wt), "limits": {"write": [str(wt)], "scratch": str(self.tmp / "s")}})
        self.assertIsInstance(out, dict)
        self.assertEqual(out["host"], "pc")
        self.assertNotIn("write", out["limits"])
        self.assertIn("scratch", out["limits"])

    def test_drop_build_cache_uses_state_dir_and_handles_missing_win_free(self):
        state = self.tmp / "state"
        state.mkdir()
        (state / "windows-free.txt").write_text("2026-12-28T00:00:00Z 1400\n", encoding="utf-8")
        fake_bin = self.tmp / "bin"
        fake_bin.mkdir()
        ssh_stub = fake_bin / "ssh"
        ssh_stub.write_text("#!/bin/bash\necho 'cache 500 -> 300 MB 2 files 0.1 s'\n", encoding="utf-8")
        ssh_stub.chmod(0o755)

        env = os.environ.copy()
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        env["PC_PLACES_STATE_DIR"] = str(state)
        env["PC_DROP_SLEEP"] = "0"
        env["PC_WIN_FREE_CMD"] = str(self.tmp / "does-not-exist.sh")

        r = subprocess.run(["bash", str(DROP)], capture_output=True, text=True, env=env)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("win-free command absent", r.stderr)
        log = (state / "drops.log").read_text(encoding="utf-8")
        self.assertIn("cache 500 -> 300 MB 2 files 0.1 s", log)
        self.assertIn("Windows 1400 -> 1400 MB", log)

        # Custom win-free command updates the reading.
        wf = self.tmp / "win-free.sh"
        wf.write_text('#!/bin/bash\necho "2026-12-28T00:00:12Z 2200" >> "$PC_PLACES_STATE_DIR/windows-free.txt"\n', encoding="utf-8")
        wf.chmod(0o755)
        env["PC_WIN_FREE_CMD"] = str(wf)
        r2 = subprocess.run(["bash", str(DROP)], capture_output=True, text=True, env=env)
        self.assertEqual(r2.returncode, 0, r2.stderr)
        last_line = (state / "drops.log").read_text(encoding="utf-8").splitlines()[-1]
        self.assertIn("Windows 1400 -> 2200 MB", last_line)

    def test_start_passes_state_dir_to_read_cmd(self):
        state = self.tmp / "state"
        state.mkdir()
        reader = self.tmp / "read-free.sh"
        reader.write_text(
            '#!/bin/bash\n'
            'echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) 4000" >> "$PC_PLACES_STATE_DIR/windows-free.txt"\n',
            encoding="utf-8",
        )
        reader.chmod(0o755)
        env = os.environ.copy()
        env["PC_PLACES_STATE_DIR"] = str(state)
        env["PC_PLACES_READ"] = str(reader)
        r = subprocess.run(
            [sys.executable, "-I", "-B", str(START), "--wait", "2", "any", "true"],
            text=True,
            capture_output=True,
            env=env,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        reading = (state / "windows-free.txt").read_text(encoding="utf-8")
        self.assertIn("4000", reading)

    def test_executable_modes_and_helper_syntax(self):
        for p in (START, PLACE, DROP):
            mode = stat.S_IMODE(p.stat().st_mode)
            self.assertEqual(mode & 0o111, 0o111, f"{p.name} must be executable")
        compile(DROP_PY.read_text(encoding="utf-8"), str(DROP_PY), "exec")


if __name__ == "__main__":
    unittest.main()
