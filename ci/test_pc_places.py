"""Unit tests for scripts/pc-places/{start,place,drop-build-cache,drop-build-cache.py}.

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

        def fake_run(cmd, capture_output=True, text=True):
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


if __name__ == "__main__":
    unittest.main()
