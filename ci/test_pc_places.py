"""Unit tests for scripts/pc-places/{start,place,drop-build-cache,drop-build-cache.py,win-free-once}.

Run: python3 -I -B -m unittest discover -s ci -p test_pc_places.py
"""
import datetime
import fcntl
import importlib.machinery
import importlib.util
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import threading
import time
import types
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
PC_DIR = REPO / "scripts" / "pc-places"
START = PC_DIR / "start"
PLACE = PC_DIR / "place"
DROP = PC_DIR / "drop-build-cache"
DROP_PY = PC_DIR / "drop-build-cache.py"
WIN_FREE = PC_DIR / "win-free-once"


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
        for p in (START, PLACE, DROP, WIN_FREE):
            mode = stat.S_IMODE(p.stat().st_mode)
            self.assertEqual(mode & 0o111, 0o111, f"{p.name} must be executable")
        compile(DROP_PY.read_text(encoding="utf-8"), str(DROP_PY), "exec")

    def test_start_gate_lock_serializes_markers_and_handles_vanished(self):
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

        # Hold gate.lock while spawning a --first caller: marker must not be created until gate.lock clears.
        gate_fd = os.open(state / "gate.lock", os.O_RDWR | os.O_CREAT, 0o600)
        fcntl.flock(gate_fd, fcntl.LOCK_EX)
        proc = subprocess.Popen(
            [sys.executable, "-I", "-B", str(START), "--first", "--wait", "5", "any", "true"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        )
        try:
            time.sleep(0.25)
            self.assertEqual(list(state.glob("first-*.lock")), [])
        finally:
            os.close(gate_fd)
        _, stderr = proc.communicate(timeout=10)
        self.assertEqual(proc.returncode, 0, stderr)
        self.assertEqual(list(state.glob("first-*.lock")), [])

        mod = load_script("pc_places_start_gate", START)
        with mock.patch.object(mod, "STATE", str(state)):
            # release_mark must block until gate.lock is released.
            mark = "first-r2-999991.lock"
            mark_path = state / mark
            own = mod.lock(mark)
            self.assertIsNotNone(own)
            gate_fd2 = os.open(state / "gate.lock", os.O_RDWR | os.O_CREAT, 0o600)
            fcntl.flock(gate_fd2, fcntl.LOCK_EX)
            errors = []

            def run_release():
                try:
                    mod.release_mark(mark, own)
                except BaseException as exc:  # pragma: no cover - surfaced by assert
                    errors.append(exc)

            t = threading.Thread(target=run_release)
            t.start()
            try:
                t.join(timeout=0.25)
                self.assertTrue(t.is_alive())
                self.assertTrue(mark_path.exists())
            finally:
                os.close(gate_fd2)
                t.join(timeout=5)
            self.assertFalse(t.is_alive())
            self.assertEqual(errors, [])
            self.assertFalse(mark_path.exists())

            # release_mark must not unlink a replaced inode or raise if vanished.
            own2 = mod.lock(mark)
            replacement = state / "replacement.lock"
            replacement.write_text("other", encoding="utf-8")
            os.replace(replacement, mark_path)
            mod.release_mark(mark, own2)
            self.assertTrue(mark_path.exists())
            self.assertEqual(mark_path.read_text(encoding="utf-8"), "other")
            mark_path.unlink()

            own3 = mod.lock(mark)
            mark_path.unlink()
            mod.release_mark(mark, own3)  # must not raise FileNotFoundError

            # better_waits ignores vanished markers without recreating them.
            vanished = str(state / "first-r2-12345.lock")
            with mock.patch.object(mod.glob, "glob", return_value=[vanished]):
                with mod.gate_lock():
                    self.assertIsNone(mod.better_waits("first-r3-1.lock", 3, 10, False, False))
            self.assertFalse(Path(vanished).exists())

            # better_waits cleans stale unlocked markers, respects live locked markers, and skips mismatched inodes.
            stale = state / "first-r2-22222.lock"
            stale.write_text("", encoding="utf-8")
            with mod.gate_lock():
                self.assertIsNone(mod.better_waits("first-r3-1.lock", 3, 10, False, False))
            self.assertFalse(stale.exists())

            live_name = "first-r2-33333.lock"
            live_fd = mod.lock(live_name)
            try:
                with mod.gate_lock():
                    self.assertEqual(mod.better_waits("first-r3-1.lock", 3, 10, False, False), 2)
                self.assertTrue((state / live_name).exists())
            finally:
                os.close(live_fd)
            (state / live_name).unlink()

            mismatch = state / "first-r2-44444.lock"
            mismatch.write_text("", encoding="utf-8")
            real_lstat = os.lstat

            def fake_lstat(p):
                st = real_lstat(p)
                if str(p) == str(mismatch):
                    return types.SimpleNamespace(st_ino=st.st_ino + 1, st_dev=st.st_dev)
                return st

            with mock.patch.object(mod.os, "lstat", side_effect=fake_lstat):
                with mod.gate_lock():
                    self.assertIsNone(mod.better_waits("first-r3-1.lock", 3, 10, False, False))
            self.assertTrue(mismatch.exists())

        # Timeout cleanup leaves no marker behind.
        (state / "windows-free.txt").unlink(missing_ok=True)
        env["PC_PLACES_READ"] = str(self.tmp / "absent-reader.sh")
        r_to = subprocess.run(
            [sys.executable, "-I", "-B", str(START), "--first", "--wait", "0", "any", "true"],
            text=True,
            capture_output=True,
            env=env,
        )
        self.assertEqual(r_to.returncode, 75, r_to.stderr)
        self.assertEqual(list(state.glob("first-*.lock")), [])

    def test_start_last_start_atomic_and_fail_closed(self):
        state = self.tmp / "state"
        state.mkdir()
        mod = load_script("pc_places_start_last", START)
        last_path = state / "last-start"
        with mock.patch.object(mod, "STATE", str(state)):
            # Missing file -> 0.0 (only FileNotFoundError returns 0.0).
            self.assertEqual(mod.read_last_start(), 0.0)

            # Atomic write leaves no temp files and reads back exact value.
            mod.write_last_start(12345.5)
            self.assertEqual(mod.read_last_start(), 12345.5)
            self.assertEqual(list(state.glob(".last-start.*")), [])

            # Failed os.replace preserves previous file and cleans temp file.
            with mock.patch.object(mod.os, "replace", side_effect=OSError("disk full")):
                with self.assertRaises(OSError):
                    mod.write_last_start(99999.0)
            self.assertEqual(mod.read_last_start(), 12345.5)
            self.assertEqual(list(state.glob(".last-start.*")), [])

            # Corrupt, truncated, or non-finite values fail closed with ~time.time().
            for bad in ("", "corrupt", "12.3.4", "nan", "inf", "-inf"):
                last_path.write_text(bad, encoding="utf-8")
                before = time.time()
                val = mod.read_last_start()
                after = time.time()
                self.assertTrue(before <= val <= after, f"expected fail-closed for {bad!r}, got {val}")

            # Non-FileNotFoundError OSError (directory fails even as root) fails closed.
            last_path.unlink()
            last_path.mkdir()
            before = time.time()
            val = mod.read_last_start()
            after = time.time()
            self.assertTrue(before <= val <= after)
            last_path.rmdir()

        # End-to-end: corrupt last-start must block start even with a fresh 4000 MB reading.
        now_str = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        (state / "windows-free.txt").write_text(f"{now_str} 4000\n", encoding="utf-8")
        last_path.write_text("", encoding="utf-8")
        env = os.environ.copy()
        env["PC_PLACES_STATE_DIR"] = str(state)
        env["PC_PLACES_READ"] = str(self.tmp / "absent-reader.sh")
        r = subprocess.run(
            [sys.executable, "-I", "-B", str(START), "--wait", "0", "any", "true"],
            text=True,
            capture_output=True,
            env=env,
        )
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("no reading yet since the last start", r.stderr)

    def test_place_fails_closed_on_git_status_nonzero(self):
        wt = self.tmp / "repo"
        wt.mkdir()
        subprocess.run(["git", "-C", str(wt), "init", "-q"], check=True)
        mod = load_script("pc_places_place_status", PLACE)

        def fake_run(cmd, capture_output=True, text=True, errors=None):
            self.assertEqual(errors, "replace")
            if "rev-parse" in cmd:
                return subprocess.CompletedProcess(cmd, 0, stdout=f"{wt}\n", stderr="")
            if "status" in cmd:
                return subprocess.CompletedProcess(cmd, 128, stdout="", stderr="fatal: bad index")
            raise AssertionError(f"unexpected command: {cmd}")

        with mock.patch.object(mod.subprocess, "run", side_effect=fake_run):
            res = mod.pc_form({"cwd": str(wt), "limits": {"write": [str(wt)]}})
        self.assertIsInstance(res, str)
        self.assertIn("could not be verified", res)

        # End-to-end via wrapper git binary exiting 128 with empty stdout on status.
        real_git = shutil.which("git")
        self.assertIsNotNone(real_git)
        fake_bin = self.tmp / "bin"
        fake_bin.mkdir()
        git_stub = fake_bin / "git"
        git_stub.write_text(
            f'#!/bin/bash\n'
            f'for arg in "$@"; do\n'
            f'  if [ "$arg" = "status" ]; then exit 128; fi\n'
            f'done\n'
            f'exec "{real_git}" "$@"\n',
            encoding="utf-8",
        )
        git_stub.chmod(0o755)
        req = self.tmp / "req.json"
        req.write_text(json.dumps({"cwd": str(wt), "out": str(self.tmp / "out")}), encoding="utf-8")
        env = os.environ.copy()
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        r = subprocess.run(
            [sys.executable, "-I", "-B", str(PLACE), str(req), "--pc-only"],
            capture_output=True,
            text=True,
            env=env,
        )
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertIn("could not be verified", r.stderr)

    def test_drop_build_cache_precedence_and_start_relieve_env(self):
        state = self.tmp / "state"
        state.mkdir()
        (state / "windows-free.txt").write_text("2026-12-28T00:00:00Z 1400\n", encoding="utf-8")
        fake_bin = self.tmp / "bin"
        fake_bin.mkdir()
        ssh_stub = fake_bin / "ssh"
        ssh_stub.write_text("#!/bin/bash\necho 'cache 500 -> 300 MB 2 files 0.1 s'\n", encoding="utf-8")
        ssh_stub.chmod(0o755)

        read_cmd = self.tmp / "from-read.sh"
        read_cmd.write_text('#!/bin/bash\necho "2026-12-28T00:00:12Z 2300" >> "$PC_PLACES_STATE_DIR/windows-free.txt"\n', encoding="utf-8")
        read_cmd.chmod(0o755)
        win_cmd = self.tmp / "from-win.sh"
        win_cmd.write_text('#!/bin/bash\necho "2026-12-28T00:00:24Z 2500" >> "$PC_PLACES_STATE_DIR/windows-free.txt"\n', encoding="utf-8")
        win_cmd.chmod(0o755)

        env = os.environ.copy()
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        env["PC_PLACES_STATE_DIR"] = str(state)
        env["PC_DROP_SLEEP"] = "0"
        env.pop("PC_WIN_FREE_CMD", None)
        env["PC_PLACES_READ"] = str(read_cmd)
        r = subprocess.run(["bash", str(DROP)], capture_output=True, text=True, env=env)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("Windows 1400 -> 2300 MB", (state / "drops.log").read_text(encoding="utf-8").splitlines()[-1])

        # Empty PC_WIN_FREE_CMD also falls through to PC_PLACES_READ.
        (state / "windows-free.txt").write_text("2026-12-28T00:00:00Z 1450\n", encoding="utf-8")
        env["PC_WIN_FREE_CMD"] = ""
        r_empty = subprocess.run(["bash", str(DROP)], capture_output=True, text=True, env=env)
        self.assertEqual(r_empty.returncode, 0, r_empty.stderr)
        self.assertIn("Windows 1450 -> 2300 MB", (state / "drops.log").read_text(encoding="utf-8").splitlines()[-1])

        # PC_WIN_FREE_CMD takes precedence over PC_PLACES_READ.
        env["PC_WIN_FREE_CMD"] = str(win_cmd)
        r_win = subprocess.run(["bash", str(DROP)], capture_output=True, text=True, env=env)
        self.assertEqual(r_win.returncode, 0, r_win.stderr)
        self.assertIn("Windows 2300 -> 2500 MB", (state / "drops.log").read_text(encoding="utf-8").splitlines()[-1])

        # start relieve() overrides empty PC_PLACES_STATE_DIR="" unconditionally.
        relieve_state = self.tmp / "relieve-state"
        relieve_state.mkdir()
        low_reader = self.tmp / "low-read.sh"
        low_reader.write_text(
            '#!/bin/bash\n'
            'echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) 1000" >> "$PC_PLACES_STATE_DIR/windows-free.txt"\n',
            encoding="utf-8",
        )
        low_reader.chmod(0o755)
        captured_file = self.tmp / "captured-state.txt"
        drop_stub = self.tmp / "drop-stub.sh"
        drop_stub.write_text(
            '#!/bin/bash\n'
            'printf "%s" "$PC_PLACES_STATE_DIR" > "$PC_TEST_CAPTURE"\n',
            encoding="utf-8",
        )
        drop_stub.chmod(0o755)
        renv = os.environ.copy()
        renv["PC_PLACES_STATE_DIR"] = ""
        renv["PC_PLACES_DIR"] = str(relieve_state)
        renv["PC_PLACES_READ"] = str(low_reader)
        renv["PC_PLACES_DROP"] = str(drop_stub)
        renv["PC_PLACES_WORTH"] = "0"
        renv["PC_TEST_CAPTURE"] = str(captured_file)
        r_rel = subprocess.run(
            [sys.executable, "-I", "-B", str(START), "--wait", "1", "any", "true"],
            text=True,
            capture_output=True,
            env=renv,
        )
        self.assertEqual(r_rel.returncode, 75, r_rel.stderr)
        deadline = time.time() + 3.0
        while not captured_file.exists() and time.time() < deadline:
            time.sleep(0.05)
        self.assertTrue(captured_file.exists(), "DROP stub was not invoked")
        self.assertEqual(captured_file.read_text(encoding="utf-8"), str(relieve_state))

    def test_place_here_only_docstring_and_exit_2(self):
        mod = load_script("pc_places_place_doc", PLACE)
        self.assertIn("--here-only", mod.__doc__)
        self.assertIn("cloud-author", mod.__doc__)
        self.assertIn("exit 2", mod.__doc__)

        wt = self.tmp / "repo"
        wt.mkdir()
        subprocess.run(["git", "-C", str(wt), "init", "-q"], check=True)
        req = self.tmp / "req.json"
        req.write_text(json.dumps({"cwd": str(wt), "out": str(self.tmp / "out")}), encoding="utf-8")
        r = subprocess.run(
            [sys.executable, "-I", "-B", str(PLACE), str(req), "--here-only"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertIn("only here was asked", r.stderr)
        self.assertIn("cloud-author is absent", r.stderr)

    def test_default_state_dir_avoids_ap_run_collision(self):
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("PC_PLACES_STATE_DIR", None)
            os.environ.pop("PC_PLACES_DIR", None)
            mod = load_script("pc_places_start_default_state", START)
        self.assertEqual(mod.STATE, "/var/lib/agent-platform/pc-places-state")
        self.assertNotEqual(mod.STATE, "/var/lib/agent-platform/pc-places")
        start_src = START.read_text(encoding="utf-8")
        drop_src = DROP.read_text(encoding="utf-8")
        self.assertIn("/var/lib/agent-platform/pc-places-state", start_src)
        self.assertIn("/var/lib/agent-platform/pc-places-state", drop_src)
        self.assertNotRegex(start_src, r"/var/lib/agent-platform/pc-places(?![-\w])")
        self.assertNotRegex(drop_src, r"/var/lib/agent-platform/pc-places(?![-\w])")

    def test_start_acquire_mark_truncates_stale_author_on_pid_reuse(self):
        state = self.tmp / "state"
        state.mkdir()
        mod = load_script("pc_places_start_mark", START)
        mark = "first-r2-777777.lock"
        mark_path = state / mark
        with mock.patch.object(mod, "STATE", str(state)):
            # Stale marker left by a killed author must be truncated for non-author reuse.
            mark_path.write_bytes(b"author")
            with mod.gate_lock():
                own = mod.acquire_mark(mark, False)
            self.assertIsNotNone(own)
            try:
                self.assertEqual(mark_path.read_bytes(), b"")
                # better_waits for a name_c caller sees non-author marker (""), so it skips yielding when a/b are busy.
                a_fd = mod.lock("a.lock")
                b_fd = mod.lock("b.lock")
                try:
                    with mod.gate_lock():
                        self.assertIsNone(mod.better_waits("first-r3-1.lock", 3, 10, False, True))
                finally:
                    os.close(a_fd)
                    os.close(b_fd)
            finally:
                os.close(own)

            # Reacquiring as author writes exact b"author" without leftover bytes.
            mark_path.write_bytes(b"author-stale-suffix")
            with mod.gate_lock():
                own2 = mod.acquire_mark(mark, True)
            self.assertIsNotNone(own2)
            try:
                self.assertEqual(mark_path.read_bytes(), b"author")
            finally:
                os.close(own2)

    def test_reader_paths_with_leading_dash_and_drop_reader_failure(self):
        state = self.tmp / "state"
        state.mkdir()
        dash_reader = self.tmp / "-read.sh"
        dash_reader.write_text(
            '#!/bin/bash\n'
            'echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) 4000" >> "$PC_PLACES_STATE_DIR/windows-free.txt"\n',
            encoding="utf-8",
        )
        dash_reader.chmod(0o755)
        env = os.environ.copy()
        env["PC_PLACES_STATE_DIR"] = str(state)
        env["PC_PLACES_READ"] = "-read.sh"
        r = subprocess.run(
            [sys.executable, "-I", "-B", str(START), "--wait", "2", "any", "true"],
            cwd=str(self.tmp),
            text=True,
            capture_output=True,
            env=env,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("4000", (state / "windows-free.txt").read_text(encoding="utf-8"))

        # drop-build-cache handles leading-dash relative reader path cleanly.
        (state / "windows-free.txt").write_text("2026-12-28T00:00:00Z 1400\n", encoding="utf-8")
        fake_bin = self.tmp / "bin"
        fake_bin.mkdir()
        ssh_stub = fake_bin / "ssh"
        ssh_stub.write_text("#!/bin/bash\necho 'cache 500 -> 300 MB 2 files 0.1 s'\n", encoding="utf-8")
        ssh_stub.chmod(0o755)
        denv = os.environ.copy()
        denv["PATH"] = f"{fake_bin}:{denv.get('PATH', '')}"
        denv["PC_PLACES_STATE_DIR"] = str(state)
        denv["PC_DROP_SLEEP"] = "0"
        denv["PC_WIN_FREE_CMD"] = "-read.sh"
        rd = subprocess.run(["bash", str(DROP)], cwd=str(self.tmp), capture_output=True, text=True, env=denv)
        self.assertEqual(rd.returncode, 0, rd.stderr)
        self.assertIn("Windows 1400 -> 4000 MB", (state / "drops.log").read_text(encoding="utf-8").splitlines()[-1])

        # Failing reader exits non-zero, writes stderr, and logs AFTER as unknown (not stale 4000).
        fail_reader = self.tmp / "fail-read.sh"
        fail_reader.write_text("#!/bin/bash\nexit 17\n", encoding="utf-8")
        fail_reader.chmod(0o755)
        denv["PC_WIN_FREE_CMD"] = str(fail_reader)
        rf = subprocess.run(["bash", str(DROP)], cwd=str(self.tmp), capture_output=True, text=True, env=denv)
        self.assertEqual(rf.returncode, 17, rf.stderr)
        self.assertIn("win-free command failed (exit 17)", rf.stderr)
        self.assertIn("Windows 4000 -> unknown MB", (state / "drops.log").read_text(encoding="utf-8").splitlines()[-1])

    def test_better_waits_escapes_glob_and_handles_dir_or_unreadable_marker(self):
        state = self.tmp / "state[1]"
        state.mkdir()
        mod = load_script("pc_places_start_glob", START)
        with mock.patch.object(mod, "STATE", str(state)):
            # Live marker inside a directory with glob metacharacters must still block lower rank.
            live_fd = mod.lock("first-r2-888888.lock")
            try:
                with mod.gate_lock():
                    self.assertEqual(mod.better_waits("first-r3-1.lock", 3, 10, False, False), 2)
            finally:
                os.close(live_fd)
            (state / "first-r2-888888.lock").unlink()

            # A directory named like a marker must be skipped without crashing.
            (state / "first-r2-999.lock").mkdir()
            with mod.gate_lock():
                self.assertIsNone(mod.better_waits("first-r3-1.lock", 3, 10, False, False))

            # An unreadable marker (PermissionError / OSError) must fail closed without crashing.
            unreadable = state / "first-r1-777.lock"
            unreadable.write_bytes(b"")
            real_open = os.open

            def fake_open(path, flags, *args):
                if str(path) == str(unreadable):
                    raise PermissionError(13, "Permission denied", str(path))
                return real_open(path, flags, *args)

            with mock.patch.object(mod.os, "open", side_effect=fake_open):
                with mod.gate_lock():
                    self.assertEqual(mod.better_waits("first-r3-1.lock", 3, 10, False, False), 1)
            unreadable.unlink()

            # An OSError while reading a marker must also fail closed without crashing.
            bad_read = state / "first-r2-666.lock"
            bad_read.write_bytes(b"")
            with mock.patch.object(mod.os, "read", side_effect=OSError("I/O error")):
                with mod.gate_lock():
                    self.assertEqual(mod.better_waits("first-r3-1.lock", 3, 10, False, False), 2)
            bad_read.unlink()

    def test_drop_build_cache_ssh_failure_exits_and_logs_without_sleeping(self):
        state = self.tmp / "state"
        state.mkdir()
        (state / "windows-free.txt").write_text("2026-12-28T00:00:00Z 1400\n", encoding="utf-8")
        fake_bin = self.tmp / "bin"
        fake_bin.mkdir()
        ssh_stub = fake_bin / "ssh"
        ssh_stub.write_text("#!/bin/bash\necho 'ssh: connect failed' >&2\nexit 255\n", encoding="utf-8")
        ssh_stub.chmod(0o755)
        marker = self.tmp / "win-free-ran"
        win_cmd = self.tmp / "win-free.sh"
        win_cmd.write_text(f"#!/bin/bash\ntouch '{marker}'\n", encoding="utf-8")
        win_cmd.chmod(0o755)

        env = os.environ.copy()
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        env["PC_PLACES_STATE_DIR"] = str(state)
        env["PC_DROP_SLEEP"] = "30"
        env["PC_WIN_FREE_CMD"] = str(win_cmd)

        t0 = time.monotonic()
        r = subprocess.run(["bash", str(DROP)], capture_output=True, text=True, env=env, timeout=10)
        elapsed = time.monotonic() - t0
        self.assertEqual(r.returncode, 255, r.stderr)
        self.assertLess(elapsed, 5.0)
        self.assertFalse(marker.exists())
        self.assertIn("ssh failed (exit 255)", r.stderr)
        log = (state / "drops.log").read_text(encoding="utf-8")
        self.assertIn("ERROR ssh exit 255", log)
        self.assertIn("Windows 1400 -> unknown MB", log)

    def test_drop_build_cache_mkdir_fails_closed_and_handles_leading_dash(self):
        fake_bin = self.tmp / "bin"
        fake_bin.mkdir()
        ssh_marker = self.tmp / "ssh-ran"
        ssh_stub = fake_bin / "ssh"
        ssh_stub.write_text(
            f"#!/bin/bash\ntouch '{ssh_marker}'\necho 'cache 500 -> 300 MB 2 files 0.1 s'\n",
            encoding="utf-8",
        )
        ssh_stub.chmod(0o755)

        # Unusable state path (parent is a regular file, fails even as root).
        blocker = self.tmp / "blocker"
        blocker.write_text("not a dir", encoding="utf-8")
        env = os.environ.copy()
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        env["PC_PLACES_STATE_DIR"] = str(blocker / "state")
        env["PC_DROP_SLEEP"] = "0"
        env["PC_WIN_FREE_CMD"] = str(self.tmp / "absent.sh")
        r_bad = subprocess.run(["bash", str(DROP)], capture_output=True, text=True, env=env)
        self.assertNotEqual(r_bad.returncode, 0)
        self.assertFalse(ssh_marker.exists())

        # Leading-dash PC_PLACES_STATE_DIR works cleanly with mkdir -p --.
        env["PC_PLACES_STATE_DIR"] = "-state"
        r_dash = subprocess.run(["bash", str(DROP)], cwd=str(self.tmp), capture_output=True, text=True, env=env)
        self.assertEqual(r_dash.returncode, 0, r_dash.stderr)
        self.assertTrue(ssh_marker.exists())
        self.assertTrue((self.tmp / "-state" / "drops.log").exists())

    def test_drop_build_cache_flock_blocks_concurrent_and_reuses_inherited_fd(self):
        state = self.tmp / "state"
        state.mkdir()
        fake_bin = self.tmp / "bin"
        fake_bin.mkdir()
        ssh_marker = self.tmp / "ssh-ran"
        ssh_stub = fake_bin / "ssh"
        ssh_stub.write_text(
            f"#!/bin/bash\ntouch '{ssh_marker}'\necho 'cache 500 -> 300 MB 2 files 0.1 s'\n",
            encoding="utf-8",
        )
        ssh_stub.chmod(0o755)

        env = os.environ.copy()
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        env["PC_PLACES_STATE_DIR"] = str(state)
        env["PC_DROP_SLEEP"] = "0"
        env["PC_WIN_FREE_CMD"] = str(self.tmp / "absent.sh")

        # Direct invocation while drop.lock is held exits 75 without invoking SSH.
        lock_path = state / "drop.lock"
        fd = os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            r_busy = subprocess.run(["bash", str(DROP)], capture_output=True, text=True, env=env)
            self.assertEqual(r_busy.returncode, 75, r_busy.stderr)
            self.assertIn("drop.lock held", r_busy.stderr)
            self.assertFalse(ssh_marker.exists())

            # Inherited lock fd matching drop.lock (as passed by start's relieve()) succeeds.
            env_fd = env.copy()
            env_fd["PC_PLACES_DROP_LOCK_FD"] = str(fd)
            r_ok = subprocess.run(
                ["bash", str(DROP)],
                capture_output=True,
                text=True,
                env=env_fd,
                pass_fds=(fd,),
            )
            self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
            self.assertTrue(ssh_marker.exists())
        finally:
            os.close(fd)

        # Symlink drop.lock is refused.
        lock_path.unlink()
        target = self.tmp / "real-lock"
        target.write_text("", encoding="utf-8")
        lock_path.symlink_to(target)
        r_sym = subprocess.run(["bash", str(DROP)], capture_output=True, text=True, env=env)
        self.assertNotEqual(r_sym.returncode, 0)
        self.assertIn("refusing symlink", r_sym.stderr)

    def test_start_relieve_checks_executable_and_touches_last_drop_after_popen(self):
        state = self.tmp / "state"
        state.mkdir()
        low_reader = self.tmp / "low-read.sh"
        low_reader.write_text(
            '#!/bin/bash\n'
            'echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) 1000" >> "$PC_PLACES_STATE_DIR/windows-free.txt"\n',
            encoding="utf-8",
        )
        low_reader.chmod(0o755)
        last_drop = state / "last-drop"

        # Non-executable DROP must not create last-drop.
        nonexec_drop = self.tmp / "drop-nonexec.sh"
        nonexec_drop.write_text("#!/bin/bash\nexit 0\n", encoding="utf-8")
        nonexec_drop.chmod(0o644)
        env = os.environ.copy()
        env["PC_PLACES_STATE_DIR"] = str(state)
        env["PC_PLACES_READ"] = str(low_reader)
        env["PC_PLACES_DROP"] = str(nonexec_drop)
        env["PC_PLACES_WORTH"] = "0"
        r1 = subprocess.run(
            [sys.executable, "-I", "-B", str(START), "--wait", "1", "any", "true"],
            text=True,
            capture_output=True,
            env=env,
        )
        self.assertEqual(r1.returncode, 75, r1.stderr)
        self.assertIn("1000 MB free", r1.stderr)
        self.assertFalse(last_drop.exists())

        # Directory DROP must not create last-drop.
        dir_drop = self.tmp / "drop-dir"
        dir_drop.mkdir()
        env["PC_PLACES_DROP"] = str(dir_drop)
        r2 = subprocess.run(
            [sys.executable, "-I", "-B", str(START), "--wait", "1", "any", "true"],
            text=True,
            capture_output=True,
            env=env,
        )
        self.assertEqual(r2.returncode, 75, r2.stderr)
        self.assertIn("1000 MB free", r2.stderr)
        self.assertFalse(last_drop.exists())

        # Failed Popen (e.g., timeout not found on PATH) must not create last-drop.
        exec_drop = self.tmp / "drop-exec.sh"
        captured_fd = self.tmp / "captured-fd.txt"
        exec_drop.write_text(
            '#!/bin/bash\nprintf "%s" "${PC_PLACES_DROP_LOCK_FD:-}" > "$PC_TEST_FD"\n',
            encoding="utf-8",
        )
        exec_drop.chmod(0o755)
        env["PC_PLACES_DROP"] = str(exec_drop)
        env["PC_TEST_FD"] = str(captured_fd)
        empty_bin = self.tmp / "empty-bin"
        empty_bin.mkdir()
        env_no_timeout = env.copy()
        env_no_timeout["PATH"] = str(empty_bin)
        r3 = subprocess.run(
            [sys.executable, "-I", "-B", str(START), "--wait", "1", "any", "true"],
            text=True,
            capture_output=True,
            env=env_no_timeout,
        )
        self.assertEqual(r3.returncode, 75, r3.stderr)
        self.assertIn("1000 MB free", r3.stderr)
        self.assertFalse(last_drop.exists())

        # Successful Popen creates last-drop and passes PC_PLACES_DROP_LOCK_FD.
        r4 = subprocess.run(
            [sys.executable, "-I", "-B", str(START), "--wait", "1", "any", "true"],
            text=True,
            capture_output=True,
            env=env,
        )
        self.assertEqual(r4.returncode, 75, r4.stderr)
        self.assertIn("1000 MB free", r4.stderr)
        deadline = time.time() + 3.0
        while not captured_fd.exists() and time.time() < deadline:
            time.sleep(0.05)
        self.assertTrue(last_drop.exists())
        self.assertTrue(captured_fd.exists())
        self.assertTrue(captured_fd.read_text(encoding="utf-8").isdigit())

    def test_place_rejects_extra_args_and_unknown_flags(self):
        wt = self.tmp / "repo"
        wt.mkdir()
        subprocess.run(["git", "-C", str(wt), "init", "-q"], check=True)
        req = self.tmp / "req.json"
        req.write_text(json.dumps({"cwd": str(wt), "out": str(self.tmp / "out")}), encoding="utf-8")

        for extra in ([], [str(req), "--pc-only", "--here-only"], [str(req), "--pc-only", "--typo"], [str(req), "--typo"]):
            r = subprocess.run(
                [sys.executable, "-I", "-B", str(PLACE), *extra],
                capture_output=True,
                text=True,
            )
            self.assertEqual(r.returncode, 2, f"args={extra}: stdout={r.stdout!r} stderr={r.stderr!r}")
            self.assertIn("place <request.json>", r.stderr)

    def test_place_git_non_utf8_fails_closed_without_unicode_error(self):
        wt = self.tmp / "repo-utf8"
        wt.mkdir()
        subprocess.run(["git", "-C", str(wt), "init", "-q"], check=True)
        subprocess.run(["git", "-C", str(wt), "config", "core.quotePath", "false"], check=True)
        bad_path = os.path.join(os.fsencode(wt), b"bad-\xff-name")
        with open(bad_path, "wb") as fh:
            fh.write(b"dirty")
        req = self.tmp / "req.json"
        req.write_text(json.dumps({"cwd": str(wt), "out": str(self.tmp / "out")}), encoding="utf-8")

        r = subprocess.run(
            [sys.executable, "-I", "-B", str(PLACE), str(req), "--pc-only"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertNotIn("UnicodeDecodeError", r.stderr)
        self.assertIn("its worktree has changes", r.stderr)

    def test_better_waits_rejects_fifo_symlink_and_caps_read(self):
        state = self.tmp / "state"
        state.mkdir()
        mod = load_script("pc_places_start_safe_markers", START)
        with mock.patch.object(mod, "STATE", str(state)):
            # FIFO marker must not hang and must fail closed.
            fifo = state / "first-r1-111.lock"
            os.mkfifo(fifo)
            done = threading.Event()
            result = []

            def run_check():
                with mod.gate_lock():
                    result.append(mod.better_waits("first-r3-1.lock", 3, 10, False, False))
                done.set()

            t = threading.Thread(target=run_check)
            t.start()
            self.assertTrue(done.wait(timeout=2.0), "better_waits hung on FIFO marker")
            t.join(timeout=1.0)
            self.assertEqual(result, [1])
            fifo.unlink()

            # Symlink marker must not follow target and must fail closed.
            target = self.tmp / "large-target"
            target.write_bytes(b"author" + b"x" * 1024)
            sym = state / "first-r2-222.lock"
            sym.symlink_to(target)
            with mod.gate_lock():
                self.assertEqual(mod.better_waits("first-r3-1.lock", 3, 10, False, False), 2)
            self.assertTrue(target.exists())
            sym.unlink()

            # Regular marker >64 bytes reads at most 64 bytes with O_NOFOLLOW | O_NONBLOCK.
            big = state / "first-r2-333.lock"
            big.write_bytes(b"a" * 512)
            seen_flags = []
            seen_sizes = []
            real_open = os.open
            real_read = os.read

            def spy_open(path, flags, *args):
                if str(path) == str(big):
                    seen_flags.append(flags)
                return real_open(path, flags, *args)

            def spy_read(fd, n):
                seen_sizes.append(n)
                return real_read(fd, n)

            with mock.patch.object(mod.os, "open", side_effect=spy_open), mock.patch.object(mod.os, "read", side_effect=spy_read):
                with mod.gate_lock():
                    self.assertIsNone(mod.better_waits("first-r3-1.lock", 3, 10, False, False))
            self.assertEqual(len(seen_flags), 1)
            self.assertTrue(seen_flags[0] & os.O_NOFOLLOW)
            self.assertTrue(seen_flags[0] & os.O_NONBLOCK)
            self.assertEqual(seen_sizes, [64])

    def test_defaults_point_to_sibling_win_free_once(self):
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("PC_PLACES_READ", None)
            os.environ.pop("PC_WIN_FREE_CMD", None)
            mod = load_script("pc_places_start_default_read", START)
        self.assertEqual(mod.READ, str(WIN_FREE))
        start_src = START.read_text(encoding="utf-8")
        drop_src = DROP.read_text(encoding="utf-8")
        self.assertNotIn("ws-security-hardening", start_src)
        self.assertNotIn("ws-security-hardening", drop_src)
        self.assertIn('os.path.join(HERE, "win-free-once")', start_src)
        self.assertIn("$D/win-free-once", drop_src)

    def test_win_free_once_state_dir_symlink_and_ssh_errors(self):
        state = self.tmp / "wf-state"
        fake_bin = self.tmp / "wf-bin"
        fake_bin.mkdir()
        ssh_args_log = self.tmp / "ssh-args.log"
        ssh_stub = fake_bin / "ssh"
        ssh_stub.write_text(
            '#!/bin/bash\n'
            'printf "%s\\n" "$@" > "$WF_SSH_ARGS_LOG"\n'
            'if [ -n "${WF_SSH_EXIT:-}" ]; then exit "$WF_SSH_EXIT"; fi\n'
            'printf "%s" "$WF_SSH_OUT"\n',
            encoding="utf-8",
        )
        ssh_stub.chmod(0o755)

        env = os.environ.copy()
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        env["PC_PLACES_STATE_DIR"] = str(state)
        env["PC_WIN_SSH_TARGET"] = "winuser@winhost.local"
        env["WF_SSH_ARGS_LOG"] = str(ssh_args_log)
        env["WF_SSH_OUT"] = '"(PDH-CSV 4.0)","\\\\HOST\\Memory\\Available MBytes"\r\n"12/28/2026 12:00:00.000","3456.789000"\r\n'

        # Valid typeperf reading creates state dir and appends "<UTC> <MB>".
        r_ok = subprocess.run([str(WIN_FREE)], capture_output=True, text=True, env=env)
        self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
        lines = (state / "windows-free.txt").read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(lines), 1)
        self.assertRegex(lines[0], r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z 3456$")
        ssh_args = ssh_args_log.read_text(encoding="utf-8").splitlines()
        self.assertIn("BatchMode=yes", ssh_args)
        self.assertIn("StrictHostKeyChecking=yes", ssh_args)
        self.assertIn("--", ssh_args)

        # Bad/empty/multi-value ssh output and ssh failure exit non-zero without writing.
        bad_state = self.tmp / "wf-bad"
        env_bad = env.copy()
        env_bad["PC_PLACES_STATE_DIR"] = str(bad_state)
        for bad_out in ("", "no data\n", '"a","10"\n"b","20"\n', '"a","-5"\n'):
            env_bad["WF_SSH_OUT"] = bad_out
            r_bad = subprocess.run([str(WIN_FREE)], capture_output=True, text=True, env=env_bad)
            self.assertNotEqual(r_bad.returncode, 0)
            self.assertFalse((bad_state / "windows-free.txt").exists())

        env_bad["WF_SSH_EXIT"] = "255"
        r_fail = subprocess.run([str(WIN_FREE)], capture_output=True, text=True, env=env_bad)
        self.assertNotEqual(r_fail.returncode, 0)
        self.assertFalse((bad_state / "windows-free.txt").exists())
        env_bad.pop("WF_SSH_EXIT", None)

        # Symlink windows-free.txt is rejected without modifying target or calling ssh.
        sym_state = self.tmp / "wf-sym"
        sym_state.mkdir()
        target = self.tmp / "victim.txt"
        target.write_text("unchanged\n", encoding="utf-8")
        (sym_state / "windows-free.txt").symlink_to(target)
        ssh_args_log.unlink(missing_ok=True)
        env_sym = env.copy()
        env_sym["PC_PLACES_STATE_DIR"] = str(sym_state)
        r_sym = subprocess.run([str(WIN_FREE)], capture_output=True, text=True, env=env_sym)
        self.assertNotEqual(r_sym.returncode, 0)
        self.assertIn("refusing symlink", r_sym.stderr)
        self.assertEqual(target.read_text(encoding="utf-8"), "unchanged\n")
        self.assertFalse(ssh_args_log.exists())

        # Symlink state directory is rejected.
        sym_dir = self.tmp / "wf-sym-dir"
        sym_dir.symlink_to(self.tmp / "wf-state")
        env_sym_dir = env.copy()
        env_sym_dir["PC_PLACES_STATE_DIR"] = str(sym_dir)
        r_sdir = subprocess.run([str(WIN_FREE)], capture_output=True, text=True, env=env_sym_dir)
        self.assertNotEqual(r_sdir.returncode, 0)
        self.assertIn("refusing symlink", r_sdir.stderr)

        # Symlink state directory with trailing slash is rejected without touching target dir.
        sym_target = self.tmp / "wf-sym-target"
        sym_target.mkdir()
        sym_dir_slash = self.tmp / "wf-sym-dir-slash"
        sym_dir_slash.symlink_to(sym_target)
        ssh_args_log.unlink(missing_ok=True)
        env_sym_slash = env.copy()
        env_sym_slash["PC_PLACES_STATE_DIR"] = f"{sym_dir_slash}/"
        r_sdir_slash = subprocess.run([str(WIN_FREE)], capture_output=True, text=True, env=env_sym_slash)
        self.assertNotEqual(r_sdir_slash.returncode, 0)
        self.assertIn("refusing symlink", r_sdir_slash.stderr)
        self.assertEqual(list(sym_target.iterdir()), [])
        self.assertFalse(ssh_args_log.exists())

        # Policy target file fallback works without PC_WIN_SSH_TARGET.
        pol_state = self.tmp / "wf-pol"
        win_target = self.tmp / "win-target.json"
        win_target.write_text(json.dumps({"ssh": "winuser@winhost.local", "identity": "/root/.ssh/id_win"}), encoding="utf-8")
        win_target.chmod(0o600)
        policy = self.tmp / "policy.json"
        policy.write_text(json.dumps({"hosts": {"pc": {"windows": {"target": str(win_target)}}}}), encoding="utf-8")
        env_pol = env.copy()
        env_pol.pop("PC_WIN_SSH_TARGET", None)
        env_pol["AP_POLICY_FILE"] = str(policy)
        env_pol["PC_PLACES_STATE_DIR"] = str(pol_state)
        r_pol = subprocess.run([str(WIN_FREE)], capture_output=True, text=True, env=env_pol)
        self.assertEqual(r_pol.returncode, 0, r_pol.stderr)
        self.assertRegex((pol_state / "windows-free.txt").read_text(encoding="utf-8").strip(), r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z 3456$")

        # Missing target config without PC_WIN_SSH_TARGET exits non-zero without writing.
        missing_state = self.tmp / "wf-missing"
        env_miss = env.copy()
        env_miss.pop("PC_WIN_SSH_TARGET", None)
        env_miss["AP_POLICY_FILE"] = str(self.tmp / "no-policy.json")
        env_miss["PC_PLACES_STATE_DIR"] = str(missing_state)
        r_miss = subprocess.run([str(WIN_FREE)], capture_output=True, text=True, env=env_miss)
        self.assertNotEqual(r_miss.returncode, 0)
        self.assertFalse((missing_state / "windows-free.txt").exists())

    def test_win_free_once_decodes_non_utf8_typeperf_output_with_replace(self):
        state = self.tmp / "wf-latin"
        fake_bin = self.tmp / "wf-latin-bin"
        fake_bin.mkdir()
        ssh_stub = fake_bin / "ssh"
        ssh_stub.write_text(
            "#!/bin/bash\n"
            "python3 -I -B -c 'import sys; sys.stdout.buffer.write("
            "b\"\\\"(PDH-CSV 4.0)\\\",\\\"\\\\\\\\HOST\\\\\\xb8\\xde\\xb8\\xf0\\xb8\\xae\\\\Available MBytes\\\"\\r\\n\""
            "+ b\"\\\"12/28/2026 12:00:00.000\\\",\\\"2345.600000\\\"\\r\\n\")'\n",
            encoding="utf-8",
        )
        ssh_stub.chmod(0o755)
        env = os.environ.copy()
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        env["PC_PLACES_STATE_DIR"] = str(state)
        env["PC_WIN_SSH_TARGET"] = "winuser@winhost.local"
        r = subprocess.run([str(WIN_FREE)], capture_output=True, text=True, env=env)
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = (state / "windows-free.txt").read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(lines), 1)
        self.assertRegex(lines[0], r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z 2345$")


if __name__ == "__main__":
    unittest.main()
