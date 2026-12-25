"""Tests of scripts/ap-pc-memory and deploy/ap-pc-memory.{service,timer} (specs/ap/check.md R4, R16)."""
import datetime as dt
import importlib.machinery
import importlib.util
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "ap-pc-memory"
DEPLOY = REPO_ROOT / "deploy"

PLANTED_USER = "planted_acct"
PLANTED_HOST = "planted-node.invalid"
PLANTED_SSH = f"{PLANTED_USER}@{PLANTED_HOST}"
PLANTED_IDENTITY = "/nonexistent/planted_key_dir/planted_key"


def load_module():
    loader = importlib.machinery.SourceFileLoader("ap_pc_memory", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def write_exec(path: Path, body: str) -> None:
    path.write_text(body, encoding="utf-8")
    os.chmod(path, 0o755)


class TestApPcMemory(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.policy = self.root / "policy.json"
        self.target = self.root / "target.json"
        self.out_dir = self.root / "pc-memory"
        self.out = self.out_dir / "windows.json"
        self.calls = self.root / "ssh-calls.log"
        self.env = {
            "PATH": f"{self.bin}:/usr/bin:/bin",
            "AP_POLICY_FILE": str(self.policy),
            "TZ": "UTC",
        }

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write_policy(self, data: object) -> None:
        self.policy.write_text(json.dumps(data), encoding="utf-8")

    def write_target(self, data: object, mode: int = 0o600) -> None:
        if isinstance(data, str):
            self.target.write_text(data, encoding="utf-8")
        else:
            self.target.write_text(json.dumps(data), encoding="utf-8")
        os.chmod(self.target, mode)

    def valid_target(self) -> dict:
        return {
            "ssh": PLANTED_SSH,
            "identity": PLANTED_IDENTITY,
        }

    def valid_policy(self, target_path: str | None = None) -> dict:
        return {
            "hosts": {
                "pc": {
                    "ssh": "apcheck@ap-checks",
                    "work": "/home/apcheck/work",
                    "busy_load": 1.0,
                    "windows": {
                        "target": target_path or str(self.target),
                        "min_free_mb": 2048,
                    },
                }
            }
        }

    def assert_no_planted_leak(self, stderr: str) -> None:
        out_text = self.out.read_text(encoding="utf-8") if self.out.exists() else ""
        for needle in (PLANTED_USER, PLANTED_HOST, PLANTED_SSH, PLANTED_IDENTITY):
            self.assertNotIn(needle, stderr, f"leaked {needle!r} on stderr")
            self.assertNotIn(needle, out_text, f"leaked {needle!r} in output file")

    def run_script(self, extra_args: list[str] | None = None) -> subprocess.CompletedProcess:
        args = [sys.executable, "-I", "-B", str(SCRIPT), "--output", str(self.out)]
        if extra_args:
            args.extend(extra_args)
        return subprocess.run(
            args,
            env=self.env,
            capture_output=True,
            text=True,
            timeout=15,
        )

    def read_out(self) -> tuple[dict, int]:
        st = os.stat(self.out)
        mode = stat.S_IMODE(st.st_mode)
        data = json.loads(self.out.read_text(encoding="utf-8"))
        # Validate RFC 3339 UTC to the second.
        self.assertEqual(set(data.keys()), {"at", "free_mb"})
        dt.datetime.strptime(data["at"], "%Y-%m-%dT%H:%M:%SZ")
        return data, mode

    def make_fake_ssh(self, body: str) -> None:
        write_exec(
            self.bin / "ssh",
            f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> {str(self.calls)!r}\n{body}\n",
        )

    # spec: specs/ap/check.md#R4
    def test_no_policy_or_no_member_exits_0_no_call_no_file(self) -> None:
        self.make_fake_ssh("exit 99")
        # Absent policy file.
        res = self.run_script()
        self.assertEqual((res.returncode, res.stderr), (0, ""))
        self.assertFalse(self.calls.exists())
        self.assertFalse(self.out.exists())
        # Policy without hosts.
        self.write_policy({})
        res = self.run_script()
        self.assertEqual((res.returncode, res.stderr), (0, ""))
        self.assertFalse(self.calls.exists())
        self.assertFalse(self.out.exists())
        # Policy with hosts.pc but without windows.
        p = self.valid_policy()
        del p["hosts"]["pc"]["windows"]
        self.write_policy(p)
        res = self.run_script()
        self.assertEqual((res.returncode, res.stderr), (0, ""))
        self.assertFalse(self.calls.exists())
        self.assertFalse(self.out.exists())

    # spec: specs/ap/check.md#R4
    def test_good_answer_english_and_korean(self) -> None:
        self.write_policy(self.valid_policy())
        self.write_target(self.valid_target(), 0o600)
        # English typeperf output.
        self.make_fake_ssh(
            r"""printf '"(PDH-CSV 4.0) (UTC)(0)","\\\\HOST\\Memory\\Available MBytes"\r\n"12/25/2026 16:44:31.123","4440.000000"\r\nThe command completed successfully.\r\n'"""
        )
        res = self.run_script()
        self.assertEqual((res.returncode, res.stderr), (0, ""))
        self.assert_no_planted_leak(res.stderr)
        data, mode = self.read_out()
        self.assertEqual(data["free_mb"], 4440)
        self.assertEqual(mode, 0o644)
        # Verify ssh options and fixed command.
        call = self.calls.read_text(encoding="utf-8").splitlines()[-1]
        for flag in (
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "ConnectTimeout=12",
            f"-i {PLANTED_IDENTITY}",
            PLANTED_SSH,
            r'/mnt/c/Windows/System32/typeperf.exe "\Memory\Available MBytes" -sc 1',
        ):
            self.assertIn(flag, call)

        # Korean CP949 typeperf header/footer with ASCII data line.
        korean_bytes = (
            b'"(PDH-CSV 4.0) ('
            + "대한민국 표준시".encode("cp949")
            + b')(-540)","\\\\DESKTOP\\Memory\\Available MBytes"\r\n'
            b'"12/25/2026 16:44:31.123","5123.000000"\r\n'
            + "명령이 완료되었습니다.\r\n".encode("cp949")
        )
        payload = self.root / "korean.bin"
        payload.write_bytes(korean_bytes)
        self.make_fake_ssh(f"cat {str(payload)!r}")
        res = self.run_script()
        self.assertEqual((res.returncode, res.stderr), (0, ""))
        self.assert_no_planted_leak(res.stderr)
        data, mode = self.read_out()
        self.assertEqual(data["free_mb"], 5123)
        self.assertEqual(mode, 0o644)

    # spec: specs/ap/check.md#R4
    def test_empty_answer_writes_null_and_exits_1(self) -> None:
        self.write_policy(self.valid_policy())
        self.write_target(self.valid_target(), 0o600)
        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.out.write_text('{"at":"2026-12-25T00:00:00Z","free_mb":512}\n', encoding="utf-8")
        self.make_fake_ssh("exit 0")
        res = self.run_script()
        self.assertEqual(res.returncode, 1)
        self.assertEqual(len(res.stderr.strip().splitlines()), 1)
        self.assert_no_planted_leak(res.stderr)
        data, mode = self.read_out()
        self.assertIsNone(data["free_mb"])
        self.assertEqual(mode, 0o644)

    # spec: specs/ap/check.md#R4
    def test_two_numbers_writes_null_and_exits_1_without_echoing_answer(self) -> None:
        self.write_policy(self.valid_policy())
        self.write_target(self.valid_target(), 0o600)
        self.make_fake_ssh(
            r"""printf 'SECRET_MARKER\r\n"12/25/2026 16:44:31.123","4440.000000"\r\n"12/25/2026 16:44:32.123","4441.000000"\r\n'"""
        )
        res = self.run_script()
        self.assertEqual(res.returncode, 1)
        self.assertEqual(len(res.stderr.strip().splitlines()), 1)
        self.assertNotIn("SECRET_MARKER", res.stderr)
        self.assertNotIn("4440", res.stderr)
        self.assert_no_planted_leak(res.stderr)
        data, mode = self.read_out()
        self.assertIsNone(data["free_mb"])
        self.assertEqual(mode, 0o644)

    # spec: specs/ap/check.md#R4
    def test_hanging_ssh_writes_null_and_exits_0(self) -> None:
        mod = load_module()
        self.assertEqual(mod.TIMEOUT_SECONDS, 40)
        self.write_policy(self.valid_policy())
        self.write_target(self.valid_target(), 0o600)
        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.out.write_text('{"at":"2026-12-25T00:00:00Z","free_mb":512}\n', encoding="utf-8")
        self.make_fake_ssh("sleep 30")
        runner = (
            "import importlib.machinery, importlib.util, sys; "
            f"loader = importlib.machinery.SourceFileLoader('ap_pc_memory', {str(SCRIPT)!r}); "
            "spec = importlib.util.spec_from_loader(loader.name, loader); "
            "m = importlib.util.module_from_spec(spec); loader.exec_module(m); "
            "m.TIMEOUT_SECONDS = 1; "
            f"sys.exit(m.main(['--output', {str(self.out)!r}]))"
        )
        res = subprocess.run(
            [sys.executable, "-I", "-B", "-c", runner],
            env=self.env,
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual((res.returncode, res.stderr), (0, ""))
        self.assert_no_planted_leak(res.stderr)
        data, mode = self.read_out()
        self.assertIsNone(data["free_mb"])
        self.assertEqual(mode, 0o644)

    # spec: specs/ap/check.md#R4
    def test_refused_and_timed_out_connections_write_null_and_exit_0(self) -> None:
        self.write_policy(self.valid_policy())
        self.write_target(self.valid_target(), 0o600)
        for msg in (
            f"ssh: connect to host {PLANTED_HOST} port 22: Connection refused",
            f"ssh: connect to host {PLANTED_HOST} port 22: Connection timed out",
            f"ssh: connect to host {PLANTED_HOST} port 22: No route to host",
            "Connection closed by remote host",
            "Connection reset by peer",
            f"ssh: Could not resolve hostname {PLANTED_HOST}: Temporary failure in name resolution",
        ):
            self.out_dir.mkdir(parents=True, exist_ok=True)
            self.out.write_text('{"at":"2026-12-25T00:00:00Z","free_mb":512}\n', encoding="utf-8")
            self.make_fake_ssh(f"printf '%s\\n' {msg!r} >&2; exit 255")
            res = self.run_script()
            self.assertEqual((res.returncode, res.stderr), (0, ""), msg)
            self.assert_no_planted_leak(res.stderr)
            data, mode = self.read_out()
            self.assertIsNone(data["free_mb"], msg)
            self.assertEqual(mode, 0o644)

    # spec: specs/ap/check.md#R4
    def test_permission_denied_and_host_key_and_unreadable_key_exit_1(self) -> None:
        self.write_policy(self.valid_policy())
        self.write_target(self.valid_target(), 0o600)
        cases = [
            (f"{PLANTED_SSH}: Permission denied (publickey).", "permission_denied"),
            (f"Host key verification failed. {PLANTED_HOST}", "host_key"),
            (f"WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! {PLANTED_HOST}", "host_key"),
            (f'Load key "{PLANTED_IDENTITY}": Permission denied', "permission_denied"),
            (
                f"Warning: Identity file {PLANTED_IDENTITY} not accessible: No such file or directory.",
                "unreadable_key",
            ),
        ]
        for msg, expected_kind in cases:
            self.make_fake_ssh(f"printf '%s\\n' {msg!r} >&2; exit 255")
            res = self.run_script()
            self.assertEqual(res.returncode, 1, msg)
            self.assertEqual(len(res.stderr.strip().splitlines()), 1, res.stderr)
            self.assertIn(expected_kind, res.stderr, res.stderr)
            self.assert_no_planted_leak(res.stderr)
            data, mode = self.read_out()
            self.assertIsNone(data["free_mb"], msg)
            self.assertEqual(mode, 0o644)

    # spec: specs/ap/check.md#R4
    def test_exit_127_no_such_file_is_ssh_exit_127(self) -> None:
        self.write_policy(self.valid_policy())
        self.write_target(self.valid_target(), 0o600)
        msg = "bash: /mnt/c/Windows/System32/typeperf.exe: No such file or directory"
        self.make_fake_ssh(f"printf '%s\\n' {msg!r} >&2; exit 127")
        res = self.run_script()
        self.assertEqual(res.returncode, 1, msg)
        self.assertEqual(len(res.stderr.strip().splitlines()), 1, res.stderr)
        self.assertIn("ssh_exit_127", res.stderr, res.stderr)
        self.assertNotIn("unreadable_key", res.stderr, res.stderr)
        self.assert_no_planted_leak(res.stderr)
        data, mode = self.read_out()
        self.assertIsNone(data["free_mb"], msg)
        self.assertEqual(mode, 0o644)

    # spec: specs/ap/check.md#R4
    # spec: specs/ap/check.md#R16
    def test_target_file_validation_and_no_leak(self) -> None:
        self.make_fake_ssh("exit 99")
        self.write_policy(self.valid_policy())

        # Absent target file -> target_missing.
        res = self.run_script()
        self.assertEqual(res.returncode, 1)
        self.assertEqual(res.stderr.strip(), "error: target_missing")
        self.assert_no_planted_leak(res.stderr)
        data, mode = self.read_out()
        self.assertIsNone(data["free_mb"])
        self.assertEqual(mode, 0o644)

        # Symlink -> target_unsafe.
        real = self.root / "real-target.json"
        real.write_text(json.dumps(self.valid_target()), encoding="utf-8")
        os.chmod(real, 0o600)
        self.target.symlink_to(real)
        res = self.run_script()
        self.assertEqual(res.returncode, 1)
        self.assertEqual(res.stderr.strip(), "error: target_unsafe")
        self.assert_no_planted_leak(res.stderr)
        data, _ = self.read_out()
        self.assertIsNone(data["free_mb"])
        self.target.unlink()

        # Group-readable and other-readable -> target_unsafe.
        for bad_mode in (0o640, 0o604, 0o644):
            self.write_target(self.valid_target(), bad_mode)
            res = self.run_script()
            self.assertEqual(res.returncode, 1, oct(bad_mode))
            self.assertEqual(res.stderr.strip(), "error: target_unsafe", oct(bad_mode))
            self.assert_no_planted_leak(res.stderr)
            data, _ = self.read_out()
            self.assertIsNone(data["free_mb"])

        # Directory -> target_unsafe.
        self.target.unlink()
        self.target.mkdir(mode=0o700)
        res = self.run_script()
        self.assertEqual(res.returncode, 1)
        self.assertEqual(res.stderr.strip(), "error: target_unsafe")
        self.assert_no_planted_leak(res.stderr)
        self.target.rmdir()

        # Owned by another user (faked os.geteuid) -> target_unsafe.
        self.write_target(self.valid_target(), 0o600)
        runner = (
            "import importlib.machinery, importlib.util, os, sys; "
            f"loader = importlib.machinery.SourceFileLoader('ap_pc_memory', {str(SCRIPT)!r}); "
            "spec = importlib.util.spec_from_loader(loader.name, loader); "
            "m = importlib.util.module_from_spec(spec); loader.exec_module(m); "
            "m.os.geteuid = lambda: os.getuid() + 1; "
            f"sys.exit(m.main(['--output', {str(self.out)!r}]))"
        )
        res = subprocess.run(
            [sys.executable, "-I", "-B", "-c", runner],
            env=self.env,
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(res.returncode, 1)
        self.assertEqual(res.stderr.strip(), "error: target_unsafe")
        self.assert_no_planted_leak(res.stderr)
        data, _ = self.read_out()
        self.assertIsNone(data["free_mb"])

        # Invalid target file contents -> target_invalid.
        bad_targets = [
            f"{{not json {PLANTED_SSH} {PLANTED_IDENTITY}",
            "[]",
            json.dumps({"ssh": PLANTED_SSH, "identity": PLANTED_IDENTITY, "extra": 1}),
            json.dumps({"ssh": PLANTED_SSH}),
            json.dumps({"identity": PLANTED_IDENTITY}),
            json.dumps({"ssh": "bad", "identity": PLANTED_IDENTITY}),
            json.dumps({"ssh": PLANTED_SSH, "identity": "relative/key"}),
            json.dumps({"ssh": PLANTED_SSH, "identity": f"{PLANTED_IDENTITY}\x00x"}),
            json.dumps({"ssh": PLANTED_SSH, "identity": f"{PLANTED_IDENTITY}\nx"}),
            json.dumps({"ssh": PLANTED_SSH, "identity": f"{PLANTED_IDENTITY}\x1bx"}),
            json.dumps({"ssh": f"{PLANTED_SSH}\n", "identity": PLANTED_IDENTITY}),
            json.dumps({"ssh": f"{PLANTED_SSH}\x00", "identity": PLANTED_IDENTITY}),
            f'{{"ssh":"{PLANTED_SSH}","identity":"{PLANTED_IDENTITY}\\ud800"}}',
            f'{{"ssh":"{PLANTED_SSH}\\ud800","identity":"{PLANTED_IDENTITY}"}}',
            json.dumps({"ssh": PLANTED_SSH, "identity": PLANTED_IDENTITY, "pad": "x" * 4096}),
        ]
        for raw in bad_targets:
            self.write_target(raw, 0o600)
            res = self.run_script()
            self.assertEqual(res.returncode, 1, raw[:80])
            self.assertEqual(res.stderr.strip(), "error: target_invalid", raw[:80])
            self.assert_no_planted_leak(res.stderr)
            data, _ = self.read_out()
            self.assertIsNone(data["free_mb"], raw[:80])

        self.assertFalse(self.calls.exists())

    # spec: specs/ap/check.md#R16
    def test_malformed_policy_writes_null_and_exits_1(self) -> None:
        self.make_fake_ssh("exit 99")
        bad_policies: list[str] = [
            "{not json",
            "[]",
            json.dumps({"hosts": "bad"}),
            json.dumps({"hosts": {"pc": "bad"}}),
            json.dumps({"hosts": {"pc": {"windows": {}}}}),
            json.dumps({"hosts": {"pc": {"windows": {"ssh": PLANTED_SSH, "identity": PLANTED_IDENTITY, "min_free_mb": 256}}}}),
            json.dumps({"hosts": {"pc": {"windows": {"target": str(self.target), "ssh": PLANTED_SSH, "min_free_mb": 256}}}}),
            json.dumps({"hosts": {"pc": {"windows": {"target": str(self.target), "identity": PLANTED_IDENTITY, "min_free_mb": 256}}}}),
            json.dumps({"hosts": {"pc": {"windows": {"min_free_mb": 256}}}}),
            json.dumps({"hosts": {"pc": {"windows": {"target": "relative/target.json", "min_free_mb": 256}}}}),
            json.dumps({"hosts": {"pc": {"windows": {"target": "/etc/../tmp/target.json", "min_free_mb": 256}}}}),
            json.dumps({"hosts": {"pc": {"windows": {"target": "/etc/agent-platform/target.json", "min_free_mb": 255}}}}),
            json.dumps({"hosts": {"pc": {"windows": {"target": "/etc/agent-platform/target.json", "min_free_mb": 16385}}}}),
            json.dumps({"hosts": {"pc": {"windows": {"target": "/etc/agent-platform/target.json", "min_free_mb": True}}}}),
            json.dumps({"hosts": {"pc": {"windows": {"target": "/etc/agent-platform/target.json", "min_free_mb": 256, "extra": 1}}}}),
        ]
        for raw in bad_policies:
            self.policy.write_text(raw, encoding="utf-8")
            res = self.run_script()
            self.assertEqual(res.returncode, 1, raw)
            self.assertEqual(len(res.stderr.strip().splitlines()), 1, res.stderr)
            self.assertIn("policy", res.stderr, res.stderr)
            self.assert_no_planted_leak(res.stderr)
            data, mode = self.read_out()
            self.assertIsNone(data["free_mb"], raw)
            self.assertEqual(mode, 0o644)
        self.assertFalse(self.calls.exists())

    # spec: specs/ap/check.md#R4
    def test_systemd_units(self) -> None:
        svc = (DEPLOY / "ap-pc-memory.service").read_text(encoding="utf-8").splitlines()
        tmr = (DEPLOY / "ap-pc-memory.timer").read_text(encoding="utf-8").splitlines()
        self.assertIn(
            "ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pc-memory",
            svc,
        )
        self.assertIn("ProtectSystem=strict", svc)
        self.assertIn("ProtectHome=read-only", svc)
        self.assertIn("ReadWritePaths=/var/lib/agent-platform/pc-memory", svc)
        self.assertIn("StateDirectory=agent-platform/pc-memory", svc)
        self.assertIn("TimeoutStartSec=50", svc)
        self.assertFalse(any(l.startswith("Environment=ONT_ROLE=") for l in svc))
        self.assertTrue(any("0/2" in l or "/2:" in l for l in tmr if l.startswith("OnCalendar=")), tmr)
        self.assertIn("WantedBy=timers.target", tmr)


if __name__ == "__main__":
    unittest.main()
