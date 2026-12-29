#!/usr/bin/env python3
"""Unit tests for the build_gate logic embedded in crates/ap/src/check/stage.sh (specs/ap/check.md R53)."""
from __future__ import annotations

import ast
import fcntl
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parent.parent
STAGE_SH = ROOT / "crates" / "ap" / "src" / "check" / "stage.sh"


def extract_build_gate_source() -> str:
    text = STAGE_SH.read_text(encoding="utf-8")
    m = re.search(r"\nbuild_gate='(.*?)\n'\nbuild_sock=", text, re.DOTALL)
    if m is None:
        raise AssertionError("could not locate build_gate script in crates/ap/src/check/stage.sh")
    src = m.group(1)
    ast.parse(src)
    return src


def run_build_gate_case(
    *,
    max_slots: int,
    held_slots: int,
    avail_mb: int | None,
    min_avail_mb: int,
    wait_limit: int = 1,
    timeout_s: int = 2,
) -> str:
    src = extract_build_gate_source()
    with tempfile.TemporaryDirectory(prefix="ap-stage-gate-") as td:
        locks_dir = os.path.join(td, "locks")
        os.makedirs(locks_dir)
        sock_path = os.path.join(td, "ap-build.sock")
        held_fds: list[int] = []
        try:
            for i in range(held_slots):
                fd = os.open(os.path.join(locks_dir, f"build-slot.{i}"), os.O_CREAT | os.O_RDWR, 0o600)
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                held_fds.append(fd)
            wrapper = (
                "import builtins\n"
                f"SRC = {src!r}\n"
                "ns = {'__name__': '__main__'}\n"
                f"avail_val = {avail_mb!r}\n"
                "orig_open = builtins.open\n"
                "def fake_open(path, *args, **kwargs):\n"
                "    if path == '/proc/meminfo':\n"
                "        import io\n"
                "        if avail_val is None:\n"
                "            return io.StringIO('MemTotal: 16384000 kB\\n')\n"
                "        return io.StringIO(f'MemAvailable: {avail_val * 1024} kB\\n')\n"
                "    return orig_open(path, *args, **kwargs)\n"
                "builtins.open = fake_open\n"
                "exec(compile(SRC, 'stage.sh:build_gate', 'exec'), ns)\n"
            )
            proc = subprocess.Popen(
                [
                    sys.executable,
                    "-I",
                    "-c",
                    wrapper,
                    sock_path,
                    locks_dir,
                    "testkey",
                    str(max_slots),
                    str(min_avail_mb),
                    "6",
                    str(wait_limit),
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
            )
            try:
                deadline = time.monotonic() + 5.0
                while not os.path.exists(sock_path):
                    if proc.poll() is not None:
                        err_bytes = proc.stderr.read() if proc.stderr is not None else b""
                        raise AssertionError(f"build_gate exited early: {err_bytes!r}")
                    if time.monotonic() >= deadline:
                        raise AssertionError("build_gate socket did not appear")
                    time.sleep(0.02)
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                try:
                    s.settimeout(5.0)
                    s.connect(sock_path)
                    s.sendall(f"{timeout_s}\n".encode("ascii"))
                    buf = b""
                    while b"\n" not in buf and len(buf) < 256:
                        ch = s.recv(256)
                        if not ch:
                            break
                        buf += ch
                    return buf.decode("ascii", "replace")
                finally:
                    s.close()
            finally:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=3)
                if proc.stderr is not None:
                    proc.stderr.close()
        finally:
            for fd in held_fds:
                os.close(fd)


# spec: specs/ap/check.md#R53
class StageBuildGateTest(unittest.TestCase):
    def test_r53_full_slots_with_avail_4096_emits_queue_timeout(self) -> None:
        self.assertEqual(
            run_build_gate_case(max_slots=3, held_slots=3, avail_mb=4096, min_avail_mb=3072),
            "queue_timeout\n",
        )

    def test_r53_full_slots_with_avail_9000_emits_queue_timeout(self) -> None:
        self.assertEqual(
            run_build_gate_case(max_slots=3, held_slots=3, avail_mb=9000, min_avail_mb=3072),
            "queue_timeout\n",
        )

    def test_r53_free_slot_with_low_memory_emits_memory_low(self) -> None:
        self.assertEqual(
            run_build_gate_case(max_slots=3, held_slots=0, avail_mb=2000, min_avail_mb=3072),
            "memory_low 2000 3072\n",
        )

    def test_r53_free_slot_with_unknown_memory_fails_closed(self) -> None:
        self.assertEqual(
            run_build_gate_case(max_slots=3, held_slots=0, avail_mb=None, min_avail_mb=3072),
            "memory_low 0 3072\n",
        )

    def test_r53_full_slots_with_zero_min_avail_emits_queue_timeout(self) -> None:
        self.assertEqual(
            run_build_gate_case(max_slots=3, held_slots=3, avail_mb=4096, min_avail_mb=0),
            "queue_timeout\n",
        )

    def test_r53_free_slot_with_one_held_build_and_avail_4096_preserves_r61_bound(self) -> None:
        self.assertEqual(
            run_build_gate_case(max_slots=3, held_slots=1, avail_mb=4096, min_avail_mb=3072),
            "memory_low 4096 3072\n",
        )


if __name__ == "__main__":
    unittest.main()
