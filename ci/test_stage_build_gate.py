#!/usr/bin/env python3
"""Tests of the build gate inside crates/ap/src/check/stage.sh (specs/ap/check.md R53): the real program, run on a socket."""
from __future__ import annotations

import fcntl
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import unittest

STAGE_SH = Path(__file__).resolve().parent.parent / "crates" / "ap" / "src" / "check" / "stage.sh"
MAX_SLOTS = 3


def gate_source(meminfo: Path) -> str:
    """The gate's program as stage.sh holds it, reading `meminfo` in place of /proc/meminfo."""
    text = STAGE_SH.read_text(encoding="utf-8")
    source = text.split("\nbuild_gate='", 1)[1].split("\n'\nbuild_sock=", 1)[0]
    if source.count('"/proc/meminfo"') != 1:
        raise AssertionError("the build gate no longer reads /proc/meminfo in one place")
    return source.replace('"/proc/meminfo"', repr(str(meminfo)))


def connect(gate: subprocess.Popen, path: str) -> socket.socket:
    """The socket's file exists before the gate listens on it, so a refused connection is tried again."""
    deadline = time.monotonic() + 20
    while True:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(20)
        try:
            s.connect(path)
            return s
        except (FileNotFoundError, ConnectionRefusedError):
            s.close()
            if gate.poll() is not None or time.monotonic() >= deadline:
                raise
            time.sleep(0.02)


def ask(held: int, avail_mb: int | None, min_avail_mb: int) -> str:
    """The gate's answer to one build when `held` of the slots are taken and the slot wait is 0 seconds."""
    with tempfile.TemporaryDirectory(prefix="ap-stage-gate-") as td:
        root = Path(td)
        locks = root / "locks"
        locks.mkdir()
        meminfo = root / "meminfo"
        line = "MemTotal: 16384000 kB\n" if avail_mb is None else f"MemAvailable: {avail_mb * 1024} kB\n"
        meminfo.write_text(line, encoding="ascii")
        fds = [os.open(root, os.O_RDONLY)]
        gate = None
        try:
            for i in range(held):
                fds.append(os.open(locks / f"build-slot.{i}", os.O_CREAT | os.O_RDWR, 0o600))
                fcntl.flock(fds[-1], fcntl.LOCK_EX | fcntl.LOCK_NB)
            gate = subprocess.Popen(
                [sys.executable, "-I", "-c", gate_source(meminfo), str(root / "gate.sock"), str(locks), "testkey",
                 str(MAX_SLOTS), str(min_avail_mb), "6", "0"],
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            )
            # Through the directory's descriptor: a long TMPDIR does not fit the address of a Unix socket.
            with connect(gate, f"/proc/self/fd/{fds[0]}/gate.sock") as s:
                s.sendall(b"60\n")
                answer = b""
                while not answer.endswith(b"\n"):
                    part = s.recv(256)
                    if not part:
                        break
                    answer += part
            return answer.decode("ascii")
        finally:
            if gate is not None:
                gate.kill()
                gate.wait()
            for fd in fds:
                os.close(fd)


class StageBuildGateTest(unittest.TestCase):
    # spec: specs/ap/check.md#R53
    def test_r53_full_slots_are_a_queue_timeout(self) -> None:
        for avail_mb, min_avail_mb in ((4096, 3072), (9000, 3072), (None, 3072), (4096, 0)):
            with self.subTest(avail_mb=avail_mb, min_avail_mb=min_avail_mb):
                self.assertEqual(ask(MAX_SLOTS, avail_mb, min_avail_mb), "queue_timeout\n")

    # spec: specs/ap/check.md#R53
    def test_r53_a_free_slot_held_back_by_memory_is_memory_low(self) -> None:
        for held, avail_mb, want in (
            (0, 2000, "memory_low 2000 3072\n"),
            (0, None, "memory_low 0 3072\n"),
            (1, 4096, "memory_low 4096 3072\n"),
        ):
            with self.subTest(held=held, avail_mb=avail_mb):
                self.assertEqual(ask(held, avail_mb, 3072), want)

    # spec: specs/ap/check.md#R53
    def test_r53_a_free_slot_with_memory_for_it_is_given(self) -> None:
        self.assertEqual(ask(2, 9216, 3072), "ok 6\n")


if __name__ == "__main__":
    unittest.main()
