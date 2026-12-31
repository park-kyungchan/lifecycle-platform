"""Offline tests of scripts/ap-login-alarm and deploy/ap-login-alarm.{service,timer}."""
from __future__ import annotations

import hashlib
import http.server
import importlib.machinery
import importlib.util
import io
import json
import os
import stat
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-login-alarm"
DEPLOY = REPO / "deploy"
SPEC = REPO / "specs" / "ap" / "login-alarm.md"

WATCH_FILES = (
    "/etc/shadow",
    "/etc/passwd",
    "/root/.ssh/authorized_keys",
    "/etc/pam.d/login",
    "/etc/pam.d/sshd",
    "/etc/sudoers",
)

FAKE_JOURNALCTL = """#!/usr/bin/env python3
import json, os, sys
fx = json.load(open(os.environ["FAKE_DIR"] + "/journal.json"))
args = sys.argv[1:]
with open(os.environ["FAKE_DIR"] + "/journal_args.jsonl", "a", encoding="utf-8") as af:
    af.write(json.dumps(args) + "\\n")
if any(f in args for f in ("--cursor", "--after-cursor", "-n")):
    sys.exit(2)
if fx.get("exit", 0):
    sys.stderr.write("boom\\n")
    sys.exit(fx["exit"])
if "--lines=+1" in args:
    if "oldest_raw" in fx:
        sys.stdout.buffer.write(fx["oldest_raw"].encode("utf-8"))
        sys.exit(0)
    for row in fx.get("oldest", [{"__REALTIME_TIMESTAMP": "1000000000"}]):
        sys.stdout.buffer.write((json.dumps(row, ensure_ascii=False) + "\\n").encode("utf-8"))
    sys.exit(0)
if "--since" in args:
    if "raw" in fx:
        sys.stdout.buffer.write(fx["raw"].encode("utf-8"))
        sys.exit(0)
    for row in fx.get("entries", []):
        out = row if isinstance(row, str) else json.dumps(row, ensure_ascii=False)
        sys.stdout.buffer.write((out + "\\n").encode("utf-8"))
    sys.exit(0)
sys.exit(2)
"""

FAKE_TAILSCALE = """#!/usr/bin/env python3
import json, os, sys
fx = json.load(open(os.environ["FAKE_DIR"] + "/tailscale.json"))
args = sys.argv[1:]
if args == ["status", "--json"]:
    if fx.get("status_exit", 0):
        sys.exit(fx["status_exit"])
    print(json.dumps(fx["status"]) if isinstance(fx["status"], dict) else fx["status"])
    sys.exit(0)
if args == ["lock", "status", "--json"]:
    if fx.get("lock_exit", 0):
        sys.exit(fx["lock_exit"])
    print(json.dumps(fx["lock"]) if isinstance(fx["lock"], dict) else fx["lock"])
    sys.exit(0)
sys.exit(2)
"""


def _fake_lock(*keys: str, enabled: bool = True) -> dict:
    return {
        "SchemaVersion": 1,
        "Enabled": enabled,
        "PublicKey": "tlpub:0000000000000001",
        "NodeKey": "nodekey:0000000000000001",
        "Head": "aumhash:0000000000000001",
        "NodeKeySigned": True,
        "TrustedKeys": [{"Kind": "tka01", "Votes": 1, "Public": k} for k in keys],
        "State": "enabled" if enabled else "disabled",
    }


def _load_module():
    loader = importlib.machinery.SourceFileLoader("ap_login_alarm", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class _FakeMcpState:
    def __init__(self) -> None:
        self.calls: list[dict] = []
        self.fail_code: int = 0
        self.refuse_text: tuple[str, ...] = ()
        self.refuse_code: int = 403
        self.refuse_inside: bool = False
        self.use_sse: bool = False
        self.sse_eol: str = "\n"
        self.sse_extra: str = ""
        self.session_id: str = "sess-1"
        self.seen_sessions: list[str | None] = []
        self.send_email_wrapped: dict | None = None
        self.redirect_code: int = 0
        self.redirect_location: str = ""


def _start_fake_mcp(state: _FakeMcpState):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):  # noqa: A002
            return

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(length).decode("utf-8"))
            state.seen_sessions.append(self.headers.get("Mcp-Session-Id"))
            state.calls.append(body)
            if state.redirect_code:
                self.send_response(state.redirect_code)
                self.send_header("Location", state.redirect_location)
                self.end_headers()
                return
            text = body.get("params", {}).get("arguments", {}).get("text", "")
            refused = any(p in text for p in state.refuse_text)
            if refused and not state.refuse_inside:
                self.send_response(state.refuse_code)
                self.end_headers()
                return
            if state.fail_code or any(p in json.dumps(body) for p in ("/etc/passwd", "/etc/shadow")):
                # The web firewall of the real mail service answers 403 to a body with one of these paths (measured 2026-12-30).
                self.send_response(state.fail_code or 403)
                self.end_headers()
                self.wfile.write(b'{"error":"fail"}')
                return
            if "id" not in body:
                self.send_response(202)
                self.send_header("Mcp-Session-Id", state.session_id)
                self.end_headers()
                return
            req_id = body["id"]
            method = body["method"]
            if method == "initialize":
                result = {"protocolVersion": "2025-06-18", "capabilities": {}}
            elif method == "tools/call":
                name = body["params"]["name"]
                if name == "account_current":
                    wrapped = {"status": 200, "body": {"data": {"mailboxes": [{"resourceId": "mb-1", "address": "owner-box-dest"}]}}}
                elif name == "send_email":
                    wrapped = {"status": state.refuse_code, "body": {}} if refused else state.send_email_wrapped if state.send_email_wrapped is not None else {"status": 200, "body": {"ok": True}}
                else:
                    wrapped = {"status": 404, "body": {}}
                result = {"content": [{"type": "text", "text": json.dumps(wrapped)}]}
            else:
                result = {}
            msg = json.dumps({"jsonrpc": "2.0", "id": req_id, "result": result}, ensure_ascii=False)
            self.send_response(200)
            self.send_header("Mcp-Session-Id", state.session_id)
            if state.use_sse:
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                eol = state.sse_eol
                extra = f"{state.sse_extra}{eol}{eol}" if state.sse_extra else ""
                sse = f": heartbeat{eol}{eol}{extra}event: message{eol}data: {msg}{eol}{eol}"
                self.wfile.write(sse.encode("utf-8"))
            else:
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(msg.encode("utf-8"))

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv, f"http://127.0.0.1:{srv.server_address[1]}/mcp"


class LoginAlarmTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.bin = self.dir / "bin"
        self.bin.mkdir()
        for name, code in (("journalctl", FAKE_JOURNALCTL), ("tailscale", FAKE_TAILSCALE)):
            p = self.bin / name
            p.write_text(code, encoding="utf-8")
            p.chmod(0o755)
        self.state_dir = self.dir / "state"
        self.files_root = self.dir / "fs"
        self.secret_shadow = b"synthetic-shadow-line-do-not-leak\n"
        self.secret_token = "tok-synthetic-secret-999"
        self.shadow_sha256 = hashlib.sha256(self.secret_shadow).hexdigest()
        for rel in WATCH_FILES:
            p = self.files_root / rel.lstrip("/")
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(self.secret_shadow if rel == "/etc/shadow" else f"content-{rel}\n".encode())
        self.tok_path = self.dir / "token"
        self.tok_path.write_text(self.secret_token + "\n", encoding="utf-8")
        os.chmod(self.tok_path, 0o600)
        self.cfg_path = self.dir / "config.json"
        self.write_config({"token_file": str(self.tok_path), "known_sources": ["192.0.2.10"]})
        self.write_journal({"entries": []})
        self.write_tailscale(
            status={
                "BackendState": "Running",
                "Self": {"DNSName": "vps.example.ts.net.", "Tags": ["tag:vps"]},
                "Peer": {
                    "p1": {"DNSName": "laptop.example.ts.net.", "Tags": []},
                    "ing": {"DNSName": "ing-1.example.ts.net.", "Tags": ["tag:ingress"]},
                },
            },
            lock=_fake_lock("tlpub:aaa"),
        )
        self.mcp_state = _FakeMcpState()
        self.srv, self.mcp_url = _start_fake_mcp(self.mcp_state)
        self.mod = _load_module()

    def tearDown(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()
        self.tmp.cleanup()

    def write_config(self, obj: dict) -> None:
        self.cfg_path.write_text(json.dumps(obj), encoding="utf-8")
        os.chmod(self.cfg_path, 0o600)

    def write_journal(self, obj: dict) -> None:
        (self.dir / "journal.json").write_text(json.dumps(obj), encoding="utf-8")

    def write_tailscale(self, status=None, lock=None, status_exit: int = 0, lock_exit: int = 0) -> None:
        (self.dir / "tailscale.json").write_text(
            json.dumps({"status": status, "lock": lock, "status_exit": status_exit, "lock_exit": lock_exit}),
            encoding="utf-8",
        )

    def sent_mails(self) -> list[dict]:
        return [
            c["params"]["arguments"]
            for c in self.mcp_state.calls
            if c.get("method") == "tools/call" and c.get("params", {}).get("name") == "send_email"
        ]

    def run_alarm(self, use_subprocess: bool = False, now: int | None = None) -> tuple[int, str, str]:
        argv = [
            "--config", str(self.cfg_path),
            "--state-dir", str(self.state_dir),
            "--mcp-url", self.mcp_url,
            "--files-root", str(self.files_root),
        ]
        env = {**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}", "FAKE_DIR": str(self.dir)}
        if use_subprocess and os.geteuid() == 0:
            r = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *argv], capture_output=True, text=True, env=env)
            return r.returncode, r.stdout, r.stderr
        real_fstat = os.fstat

        def patched_fstat(fd: int):
            st = real_fstat(fd)
            if os.geteuid() != 0 and st.st_uid == os.geteuid():
                return os.stat_result((st.st_mode, st.st_ino, st.st_dev, st.st_nlink, 0, st.st_gid, st.st_size, st.st_atime, st.st_mtime, st.st_ctime))
            return st

        out, err = io.StringIO(), io.StringIO()
        cm_time = mock.patch.object(self.mod.time, "time", return_value=now) if now is not None else mock.patch.dict(os.environ, {})
        with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(os, "fstat", side_effect=patched_fstat), cm_time, mock.patch.object(sys, "stdout", out), mock.patch.object(sys, "stderr", err):
            rc = self.mod.main(argv)
        return rc, out.getvalue(), err.getvalue()

    def assert_no_cursor_flags(self) -> None:
        log = self.dir / "journal_args.jsonl"
        if not log.exists():
            return
        for line in log.read_text(encoding="utf-8").splitlines():
            args = json.loads(line)
            for forbidden in ("--cursor", "--after-cursor", "-n"):
                self.assertNotIn(forbidden, args)

    def assert_no_secrets(self, text: str) -> None:
        for secret in (self.secret_token, self.shadow_sha256, "synthetic-shadow-line-do-not-leak", "owner-box-dest"):
            self.assertNotIn(secret, text)

    # spec: specs/ap/login-alarm.md#R2
    # spec: specs/ap/login-alarm.md#R3
    def test_first_run_and_mail_failure_keeps_no_state(self) -> None:
        self.mcp_state.fail_code = 500
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 1)
        self.assertFalse((self.state_dir / "state.json").exists())
        self.assert_no_secrets(out + err)

        self.mcp_state.fail_code = 0
        self.mcp_state.calls.clear()
        self.mcp_state.seen_sessions.clear()
        self.mcp_state.use_sse = True
        rc, out, err = self.run_alarm(use_subprocess=True)
        self.assertEqual(rc, 0, out + err)
        mails = self.sent_mails()
        self.assertEqual(len(mails), 1)
        self.assertEqual(mails[0]["text"], "감시를 시작했습니다")
        self.assertTrue(all(s == "sess-1" for s in self.mcp_state.seen_sessions[1:]))
        state_path = self.state_dir / "state.json"
        key_path = self.state_dir / "shadow.key"
        self.assertEqual(stat.S_IMODE(state_path.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(key_path.stat().st_mode), 0o600)
        state_raw = state_path.read_text(encoding="utf-8")
        self.assert_no_secrets(out + err + state_raw + mails[0]["text"])
        state_obj = json.loads(state_raw)
        self.assertIsInstance(state_obj["since"], int)
        self.assertEqual(state_obj["seen"], {})
        self.assertNotIn("cursor", state_obj)
        self.assertTrue(state_obj["files"]["/etc/shadow"].startswith("hmac-sha256:"))
        self.assert_no_cursor_flags()

    # spec: specs/ap/login-alarm.md#R1
    # spec: specs/ap/login-alarm.md#R2
    def test_events_known_vs_unknown_failed_and_retry(self) -> None:
        t0 = 1798592400
        self.assertEqual(self.run_alarm(now=t0)[0], 0)
        self.mcp_state.calls.clear()
        # 2026-12-30T00:57:00Z -> 2026-12-30 09:57:00 KST
        ts = str(int(1798592220 * 1_000_000))
        self.write_journal({
            "entries": [
                {"__CURSOR": "c-1", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd", "MESSAGE": "Accepted publickey for root from 192.0.2.1 port 50000 ssh2"},
                {"__CURSOR": "c-2", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd-session", "MESSAGE": "Accepted password for root from 192.0.2.10 port 50001 ssh2"},
                {"__CURSOR": "c-3", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "login", "MESSAGE": "ROOT LOGIN ON ttyS0"},
                {"__CURSOR": "c-4", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd", "MESSAGE": "Failed password for root from 192.0.2.5 port 44444 ssh2"},
                {"__CURSOR": "c-5", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd", "MESSAGE": "Invalid user admin from 192.0.2.5 port 44445"},
                {"__CURSOR": "c-6", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "login", "MESSAGE": "FAILED LOGIN 1 FROM ttyS0 FOR root, Authentication failure"},
            ],
        })
        self.mcp_state.fail_code = 502
        rc, out, err = self.run_alarm(now=t0 + 300)
        self.assertEqual(rc, 1)
        st = json.loads((self.state_dir / "state.json").read_text())
        self.assertEqual(st["since"], t0)
        self.assertEqual(st["seen"], {})
        self.assert_no_secrets(out + err)

        self.mcp_state.fail_code = 0
        rc, out, err = self.run_alarm(now=t0 + 301)
        self.assertEqual(rc, 0, out + err)
        mails = self.sent_mails()
        self.assertEqual(len(mails), 1)
        body = mails[0]["text"]
        self.assertLess(body.index("처음 보는 접속"), body.index("평소 기기"))
        self.assertIn("2026-12-30 09:57:00 KST, SSH, 192.0.2.1", body)
        self.assertIn("2026-12-30 09:57:00 KST, console, ttyS0", body)
        self.assertIn("2026-12-30 09:57:00 KST, SSH, 192.0.2.10", body)
        self.assertIn("로그인 실패 3회 (출처: 192.0.2.5(2), ttyS0(1))", body)
        st = json.loads((self.state_dir / "state.json").read_text())
        self.assertEqual(st["since"], t0 + 301)
        self.assertEqual(set(st["seen"]), {f"c-{i}" for i in range(1, 7)})
        self.assert_no_secrets(out + err + body)

        # 600 s overlap re-returns all entries; none are mailed again.
        self.mcp_state.calls.clear()
        self.assertEqual(self.run_alarm(now=t0 + 600)[0], 0)
        self.assertEqual(self.sent_mails(), [])
        args_list = [json.loads(l) for l in (self.dir / "journal_args.jsonl").read_text().splitlines()]
        self.assertIn(f"@{t0 + 301 - 600}", args_list[-1])
        self.assert_no_cursor_flags()

    # spec: specs/ap/login-alarm.md#R1
    # spec: specs/ap/login-alarm.md#R2
    def test_rotation_reports_gap_once_with_surrounding_logins(self) -> None:
        t0 = 1798592400
        self.assertEqual(self.run_alarm(now=t0)[0], 0)
        self.mcp_state.calls.clear()
        ts_before = str((t0 + 90) * 1_000_000)
        ts_after = str((t0 + 110) * 1_000_000)
        self.write_journal({
            "oldest": [{"__REALTIME_TIMESTAMP": str((t0 + 100) * 1_000_000)}],
            "entries": [
                {"__CURSOR": "c-b", "__REALTIME_TIMESTAMP": ts_before, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 198.51.100.20 port 50000 ssh2"},
                {"__CURSOR": "c-a", "__REALTIME_TIMESTAMP": ts_after, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 198.51.100.21 port 50001 ssh2"},
            ],
        })
        rc, out, err = self.run_alarm(now=t0 + 300)
        self.assertEqual(rc, 0, out + err)
        self.assertEqual(len(self.sent_mails()), 1)
        body = self.sent_mails()[0]["text"]
        self.assertIn("기록이 비었습니다", body)
        self.assertIn("198.51.100.20", body)
        self.assertIn("198.51.100.21", body)
        self.assertEqual(json.loads((self.state_dir / "state.json").read_text())["since"], t0 + 300)

        # Next run sees oldest <= since and does not emit the gap again.
        self.mcp_state.calls.clear()
        self.assertEqual(self.run_alarm(now=t0 + 600)[0], 0)
        self.assertEqual(self.sent_mails(), [])

    # spec: specs/ap/login-alarm.md#R1
    # spec: specs/ap/login-alarm.md#R2
    def test_raw_u2028_between_logins_and_bad_json_object(self) -> None:
        t0 = 1798592400
        self.assertEqual(self.run_alarm(now=t0)[0], 0)
        self.mcp_state.calls.clear()
        ts = str((t0 + 10) * 1_000_000)
        self.write_journal({
            "entries": [
                {"__CURSOR": "c-u1", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 198.51.100.31 port 50000 ssh2"},
                {"__CURSOR": "c-mid", "__REALTIME_TIMESTAMP": ts, "_UID": "1000", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "note\u2028with\u2029separators"},
                "[1, 2, 3]",
                {"__CURSOR": "c-u2", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 198.51.100.32 port 50001 ssh2"},
            ],
        })
        rc, out, err = self.run_alarm(now=t0 + 300)
        self.assertEqual(rc, 1)
        body = self.sent_mails()[0]["text"]
        self.assertIn("198.51.100.31", body)
        self.assertIn("198.51.100.32", body)
        self.assertIn("다른 계정 기록 1건 (태그: sshd(1))", body)
        self.assertIn("읽을 수 없는 기록 1건", body)
        # Overlap re-read does not repeat either login or the bad line.
        self.mcp_state.calls.clear()
        rc, out, err = self.run_alarm(now=t0 + 600)
        self.assertEqual(rc, 0, out + err)
        self.assertEqual(self.sent_mails(), [])

        # Corrupt oldest entry (--lines=+1) counts as unreadable and does not silence logins.
        self.mcp_state.calls.clear()
        self.write_journal({
            "oldest_raw": "not-json\n",
            "entries": [
                {"__CURSOR": "c-u3", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 198.51.100.33 port 50002 ssh2"},
            ],
        })
        rc, out, err = self.run_alarm(now=t0 + 601)
        self.assertEqual(rc, 1)
        body = self.sent_mails()[0]["text"]
        self.assertIn("198.51.100.33", body)
        self.assertIn("읽을 수 없는 기록 1건", body)

    # spec: specs/ap/login-alarm.md#R1
    # spec: specs/ap/login-alarm.md#R2
    def test_login_during_read_two_same_second_and_missing_cursor(self) -> None:
        t0 = 1798592400
        # First run seeds pre-start entry, leaves entry at >= t0 for the next run.
        self.write_journal({
            "entries": [
                {"__CURSOR": "c-pre", "__REALTIME_TIMESTAMP": str((t0 - 10) * 1_000_000), "_UID": "0",
                 "SYSLOG_IDENTIFIER": "sshd", "MESSAGE": "Accepted publickey for root from 198.51.100.1 port 50000 ssh2"},
                {"__CURSOR": "c-at-start", "__REALTIME_TIMESTAMP": str(t0 * 1_000_000), "_UID": "0",
                 "SYSLOG_IDENTIFIER": "sshd", "MESSAGE": "Accepted publickey for root from 198.51.100.2 port 50001 ssh2"},
            ],
        })
        self.assertEqual(self.run_alarm(now=t0)[0], 0)
        self.mcp_state.calls.clear()
        # Next run sees c-at-start (not c-pre); no-cursor entry deduplicates by SHA-256.
        noc = {"__REALTIME_TIMESTAMP": str((t0 + 5) * 1_000_000), "_UID": "0",
               "SYSLOG_IDENTIFIER": "sshd", "MESSAGE": "Accepted publickey for root from 198.51.100.3 port 50002 ssh2"}
        self.write_journal({"entries": [
            {"__CURSOR": "c-pre", "__REALTIME_TIMESTAMP": str((t0 - 10) * 1_000_000), "_UID": "0",
             "SYSLOG_IDENTIFIER": "sshd", "MESSAGE": "Accepted publickey for root from 198.51.100.1 port 50000 ssh2"},
            {"__CURSOR": "c-at-start", "__REALTIME_TIMESTAMP": str(t0 * 1_000_000), "_UID": "0",
             "SYSLOG_IDENTIFIER": "sshd", "MESSAGE": "Accepted publickey for root from 198.51.100.2 port 50001 ssh2"},
            noc,
        ]})
        self.assertEqual(self.run_alarm(now=t0 + 300)[0], 0)
        body = self.sent_mails()[0]["text"]
        self.assertNotIn("198.51.100.1", body)
        self.assertIn("198.51.100.2", body)
        self.assertIn("198.51.100.3", body)
        # Same second second run: old entries skipped, new login written right after read is mailed once.
        self.mcp_state.calls.clear()
        self.write_journal({"entries": [
            noc,
            {"__CURSOR": "c-same-sec", "__REALTIME_TIMESTAMP": str((t0 + 300) * 1_000_000), "_UID": "0",
             "SYSLOG_IDENTIFIER": "sshd", "MESSAGE": "Accepted publickey for root from 198.51.100.4 port 50003 ssh2"},
        ]})
        self.assertEqual(self.run_alarm(now=t0 + 300)[0], 0)
        body = self.sent_mails()[0]["text"]
        self.assertNotIn("198.51.100.3", body)
        self.assertIn("198.51.100.4", body)
        # After a >15-min gap, prev_seen still suppresses c-same-sec on that run and then prunes it.
        self.mcp_state.calls.clear()
        self.assertEqual(self.run_alarm(now=t0 + 1300)[0], 0)
        self.assertEqual(self.sent_mails(), [])
        self.assertEqual(json.loads((self.state_dir / "state.json").read_text())["seen"], {})

    # spec: specs/ap/login-alarm.md#R3
    def test_sse_reply_with_u2028_and_cr_eol(self) -> None:
        self.mcp_state.use_sse = True
        self.mcp_state.sse_eol = "\r"
        self.mcp_state.sse_extra = 'data: {"jsonrpc":"2.0","method":"log","params":{"m":"a\u2028b"}}'
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 0, out + err)
        self.assertEqual(len(self.sent_mails()), 1)

    # spec: specs/ap/login-alarm.md#R2
    def test_old_cursor_state_refused_without_migration(self) -> None:
        self.state_dir.mkdir(mode=0o700, exist_ok=True)
        sp = self.state_dir / "state.json"
        sp.write_text(json.dumps({"cursor": "c-0", "files": {}, "nodes": [], "lock": {}}), encoding="utf-8")
        os.chmod(sp, 0o600)
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 1)
        self.assertIn("state:bad_state", out)

    def test_file_changed_absent_unreadable(self) -> None:
        self.assertEqual(self.run_alarm()[0], 0)
        self.mcp_state.calls.clear()
        self.write_journal({"entries": []})
        (self.files_root / "etc/shadow").write_bytes(b"new-synthetic-shadow\n")
        (self.files_root / "etc/sudoers").unlink()
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 0, out + err)
        body = self.sent_mails()[0]["text"]
        self.assertIn("파일 변경: 계정 비밀번호(shadow)", body)
        self.assertIn("파일 없음: 관리자 권한 규칙(sudoers)", body)
        self.assertNotIn("new-synthetic-shadow", body + out + err + (self.state_dir / "state.json").read_text())
        self.assertNotIn(hashlib.sha256(b"new-synthetic-shadow\n").hexdigest(), body + out + err + (self.state_dir / "state.json").read_text())

        # Replace with a directory so even root gets IsADirectoryError; other files still run, mailed once, exit 1.
        self.mcp_state.calls.clear()
        sshd_pam = self.files_root / "etc/pam.d/sshd"
        orig_pam = sshd_pam.read_bytes()
        sshd_pam.unlink()
        sshd_pam.mkdir()
        (self.files_root / "etc/passwd").write_bytes(b"changed-passwd\n")
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 1)
        self.assertIn("file_unreadable:/etc/pam.d/sshd", out)
        self.assertEqual(len(self.sent_mails()), 1)
        body = self.sent_mails()[0]["text"]
        self.assertIn("파일 읽기 실패: SSH 로그인 규칙(pam sshd)", body)
        self.assertIn("파일 변경: 계정 목록(passwd)", body)

        # Next run with the same unreadable file sends no duplicate mail, still exits 1.
        self.mcp_state.calls.clear()
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 1)
        self.assertIn("file_unreadable:/etc/pam.d/sshd", out)
        self.assertEqual(self.sent_mails(), [])

        # Restoring identical bytes clears the issue without a spurious file-change mail.
        sshd_pam.rmdir()
        sshd_pam.write_bytes(orig_pam)
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 0, out + err)
        self.assertEqual(self.sent_mails(), [])

    # spec: specs/ap/login-alarm.md#R1
    def test_real_line_forms_and_pid_dedup(self) -> None:
        self.write_config({"token_file": str(self.tok_path), "known_sources": ["192.0.2.10", "unknown"]})
        self.assertEqual(self.run_alarm()[0], 0)
        self.mcp_state.calls.clear()
        ts = str(int(1798592220 * 1_000_000))
        self.write_journal({
            "entries": [
                {"__CURSOR": "c-1", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "10", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted keyboard-interactive/pam for root from 192.0.2.10 port 51000 ssh2"},
                # One attempt written as 3 lines (same _PID=101) -> counts 1.
                {"__CURSOR": "c-2", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "101", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Invalid user bob from 198.51.100.12 port 51002"},
                {"__CURSOR": "c-3", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "101", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "error: PAM: Authentication failure for illegal user bob from 198.51.100.12"},
                {"__CURSOR": "c-4", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "101", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Failed keyboard-interactive/pam for invalid user bob from 198.51.100.12 port 51002 ssh2"},
                # Same _PID=102: 2 PAM + 1 Failed + 1 max attempts -> max(2, 1) = 2.
                {"__CURSOR": "c-5", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "102", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "error: PAM: Authentication failure for root from 198.51.100.11"},
                {"__CURSOR": "c-6", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "102", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "error: PAM: Authentication failure for root from 198.51.100.11"},
                {"__CURSOR": "c-7", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "102", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Failed keyboard-interactive/pam for root from 198.51.100.11 port 51001 ssh2"},
                {"__CURSOR": "c-8", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "102", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "error: maximum authentication attempts exceeded for invalid user bob from 198.51.100.11 port 51001 ssh2 [preauth]"},
                # Same _PID=103: Invalid user + maximum attempts only -> counts 2.
                {"__CURSOR": "c-9", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "103", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Invalid user eve from 198.51.100.13 port 51003"},
                {"__CURSOR": "c-10", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "103", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "error: maximum authentication attempts exceeded for invalid user eve from 198.51.100.13 port 51003 ssh2 [preauth]"},
                # AllowUsers rejection alone -> counts 1.
                {"__CURSOR": "c-11", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "_PID": "104", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "User carol from 203.0.113.5 not allowed because not listed in AllowUsers"},
                # Real console forms, case-insensitive, quoted, from-host, unparseable.
                {"__CURSOR": "c-12", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "login",
                 "MESSAGE": "ROOT LOGIN  on '/dev/ttyS0'"},
                {"__CURSOR": "c-13", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "login",
                 "MESSAGE": "root login  on \"/dev/ttyS1\" from '203.0.113.20'"},
                {"__CURSOR": "c-14", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "login",
                 "MESSAGE": "ROOT LOGIN  unparseable"},
                {"__CURSOR": "c-15", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "login",
                 "MESSAGE": "FAILED LOGIN (1) on '/dev/ttyS0' FOR 'root', Authentication failure"},
                {"__CURSOR": "c-16", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "login",
                 "MESSAGE": "TOO MANY LOGIN TRIES (3) on '/dev/ttyS2' FOR 'root'"},
            ],
        })
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 0, out + err)
        body = self.sent_mails()[0]["text"]
        unusual_part, usual_part = body.split("평소 기기")
        self.assertIn("2026-12-30 09:57:00 KST, SSH, 192.0.2.10", usual_part)
        self.assertIn("2026-12-30 09:57:00 KST, console, /dev/ttyS0", unusual_part)
        self.assertIn("2026-12-30 09:57:00 KST, console, 203.0.113.20", unusual_part)
        self.assertIn("2026-12-30 09:57:00 KST, console, unknown", unusual_part)
        self.assertNotIn("unknown", usual_part)
        self.assertIn("로그인 실패 8회 (출처: /dev/ttyS0(1), /dev/ttyS2(1), 198.51.100.11(2), 198.51.100.12(1), 198.51.100.13(2), 203.0.113.5(1))", unusual_part)

    # spec: specs/ap/login-alarm.md#R1
    def test_forged_ssh_username_and_ipv6(self) -> None:
        self.assertEqual(self.run_alarm()[0], 0)
        self.mcp_state.calls.clear()
        ts = str(int(1798592220 * 1_000_000))
        self.write_journal({
            "entries": [
                {"__CURSOR": "c-1", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 192.0.2.10 from 198.51.100.99 port 52000 ssh2"},
                {"__CURSOR": "c-2", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 192.0.2.10 port 22 from badhost port 52000 ssh2"},
                {"__CURSOR": "c-3", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted keyboard-interactive/pam for root from 2001:db8::42 port 52001 ssh2"},
                {"__CURSOR": "c-4", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "User bob from 192.0.2.10 from 198.51.100.88 not allowed because not listed in AllowUsers"},
            ],
        })
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 0, out + err)
        body = self.sent_mails()[0]["text"]
        self.assertNotIn("평소 기기", body)
        self.assertNotIn("192.0.2.10", body)
        self.assertIn("SSH, 198.51.100.99", body)
        self.assertIn("SSH, unknown", body)
        self.assertIn("SSH, 2001:db8::42", body)
        self.assertIn("로그인 실패 1회 (출처: 198.51.100.88(1))", body)

    # spec: specs/ap/login-alarm.md#R1
    # spec: specs/ap/login-alarm.md#R4
    def test_journal_all_null_bad_ts_and_uid(self) -> None:
        self.assertEqual(self.run_alarm()[0], 0)
        self.mcp_state.calls.clear()
        ts = str(int(1798592220 * 1_000_000))
        self.write_journal({
            "entries": [
                {"__CURSOR": "c-1", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 198.51.100.1 port 50000 ssh2"},
                {"__CURSOR": "c-2", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": None},
                {"__CURSOR": "c-3", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 198.51.100.2 port 50001 ssh2"},
                {"__CURSOR": "c-4", "__REALTIME_TIMESTAMP": "bad-ts", "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 198.51.100.3 port 50002 ssh2"},
                {"__CURSOR": "c-5", "__REALTIME_TIMESTAMP": ts, "_UID": "1000", "SYSLOG_IDENTIFIER": "login",
                 "MESSAGE": "ROOT LOGIN ON ttyS9"},
                {"__CURSOR": "c-6", "__REALTIME_TIMESTAMP": ts, "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 198.51.100.4 port 50003 ssh2"},
            ],
        })
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 1)
        body = self.sent_mails()[0]["text"]
        self.assertIn("SSH, 198.51.100.1", body)
        self.assertIn("SSH, 198.51.100.2", body)
        self.assertIn("시간 알 수 없음, SSH, 198.51.100.3", body)
        self.assertIn("읽을 수 없는 기록 2건", body)
        self.assertIn("다른 계정 기록 2건 (태그: login(1), sshd(1))", body)
        self.assertNotIn("ttyS9", body)
        self.assertNotIn("198.51.100.4", body)
        self.assertIn("c-6", json.loads((self.state_dir / "state.json").read_text())["seen"])
        invocations = [json.loads(l) for l in (self.dir / "journal_args.jsonl").read_text().splitlines()]
        self.assertTrue(any("--all" in args for args in invocations))
        self.assert_no_cursor_flags()

    # spec: specs/ap/login-alarm.md#R3
    def test_mail_status_must_be_int_2xx(self) -> None:
        t0 = 1798592400
        self.assertEqual(self.run_alarm(now=t0)[0], 0)
        ts = str(int(1798592220 * 1_000_000))
        self.write_journal({
            "entries": [
                {"__CURSOR": "c-1", "__REALTIME_TIMESTAMP": ts, "_UID": "0", "SYSLOG_IDENTIFIER": "sshd",
                 "MESSAGE": "Accepted publickey for root from 198.51.100.5 port 50000 ssh2"},
            ],
        })
        for bad in ({"body": {"ok": True}}, {"status": "200", "body": {}}, {"status": True, "body": {}},
                    {"status": 199, "body": {}}, {"status": 300, "body": {}}):
            self.mcp_state.send_email_wrapped = bad
            rc, out, err = self.run_alarm(now=t0 + 300)
            self.assertEqual(rc, 1, f"bad={bad} out={out}")
            self.assertEqual(json.loads((self.state_dir / "state.json").read_text())["since"], t0)
        self.mcp_state.send_email_wrapped = {"status": 201, "body": {"ok": True}}
        rc, out, err = self.run_alarm(now=t0 + 300)
        self.assertEqual(rc, 0, out + err)
        st = json.loads((self.state_dir / "state.json").read_text())
        self.assertEqual(st["since"], t0 + 300)
        self.assertIn("c-1", st["seen"])

    # spec: specs/ap/login-alarm.md#R2
    # spec: specs/ap/login-alarm.md#R4
    def test_tailnet_partial_errors_reported_once(self) -> None:
        self.assertEqual(self.run_alarm()[0], 0)
        self.mcp_state.calls.clear()
        self.write_journal({"entries": []})
        # Unnamed node + new valid node + lock change -> all reported once, exit 1.
        self.write_tailscale(
            status={
                "BackendState": "Running",
                "Self": {"DNSName": "vps.example.ts.net.", "Tags": ["tag:vps"]},
                "Peer": {
                    "p1": {"DNSName": "laptop.example.ts.net.", "Tags": []},
                    "noname": {"DNSName": "", "HostName": ""},
                    "p2": {"DNSName": "newbox.example.ts.net.", "Tags": []},
                },
            },
            lock=_fake_lock("tlpub:bbb"),
        )
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 1)
        body = self.sent_mails()[0]["text"]
        self.assertIn("테일넷 노드 이름 없음 (1개)", body)
        self.assertIn("테일넷 노드 추가: newbox.example.ts.net", body)
        self.assertIn("테일넷 신뢰 키 변경", body)
        self.mcp_state.calls.clear()
        self.assertEqual(self.run_alarm()[0], 1)
        self.assertEqual(self.sent_mails(), [])

        # Failing tailscale status still checks lock and mails status failure once.
        self.write_tailscale(status_exit=1, lock=_fake_lock("tlpub:ccc"))
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 1)
        body = self.sent_mails()[0]["text"]
        self.assertIn("테일넷 상태 읽기 실패", body)
        self.assertIn("테일넷 신뢰 키 변경", body)
        self.mcp_state.calls.clear()
        self.assertEqual(self.run_alarm()[0], 1)
        self.assertEqual(self.sent_mails(), [])

        # Recovery clears issues and exits 0.
        self.write_tailscale(
            status={
                "BackendState": "Running",
                "Self": {"DNSName": "vps.example.ts.net.", "Tags": ["tag:vps"]},
                "Peer": {
                    "p1": {"DNSName": "laptop.example.ts.net.", "Tags": []},
                    "p2": {"DNSName": "newbox.example.ts.net.", "Tags": []},
                },
            },
            lock=_fake_lock("tlpub:ccc"),
        )
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 0, out + err)
        self.assertEqual(self.sent_mails(), [])

    def test_tailnet_node_change_ignores_ingress_and_lock_keys(self) -> None:
        self.assertEqual(self.run_alarm()[0], 0)
        self.mcp_state.calls.clear()
        self.write_journal({"entries": []})
        self.write_tailscale(
            status={
                "BackendState": "Running",
                "Self": {"DNSName": "vps.example.ts.net.", "Tags": ["tag:vps"]},
                "Peer": {
                    "p1": {"DNSName": "laptop.example.ts.net.", "Tags": []},
                    "ing2": {"DNSName": "ing-2.example.ts.net.", "Tags": ["tag:ingress"]},
                },
            },
            lock=_fake_lock("tlpub:aaa"),
        )
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 0, out + err)
        self.assertEqual(self.sent_mails(), [])

        self.write_tailscale(
            status={
                "BackendState": "Running",
                "Self": {"DNSName": "vps.example.ts.net.", "Tags": ["tag:vps"]},
                "Peer": {"p2": {"DNSName": "newbox.example.ts.net.", "Tags": []}},
            },
            lock=_fake_lock("tlpub:bbb"),
        )
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 0, out + err)
        body = self.sent_mails()[0]["text"]
        self.assertIn("테일넷 노드 추가: newbox.example.ts.net", body)
        self.assertIn("테일넷 노드 제거: laptop.example.ts.net", body)
        self.assertIn("테일넷 신뢰 키 변경", body)
        self.assertNotIn("ing-2", body)

    # spec: specs/ap/login-alarm.md#R1
    # spec: specs/ap/login-alarm.md#R4
    def test_tailnet_lock_refuses_old_key_and_bad_public(self) -> None:
        self.assertEqual(self.run_alarm()[0], 0)
        base_lock = json.loads((self.state_dir / "state.json").read_text())["lock"]
        ok_status = {
            "BackendState": "Running",
            "Self": {"DNSName": "vps.example.ts.net.", "Tags": ["tag:vps"]},
            "Peer": {"p1": {"DNSName": "laptop.example.ts.net.", "Tags": []}},
        }
        bad_entries = (
            [{"Key": "nlpub:aaa", "Votes": 1}],
            [{"Kind": "tka01", "Votes": 1, "Public": ""}],
            [{"Kind": "tka01", "Votes": 1, "Public": "   "}],
            [{"Kind": "tka01", "Votes": 1, "Public": 123}],
            [{"Kind": "tka01", "Votes": 1}],
        )
        for idx, entries in enumerate(bad_entries):
            self.mcp_state.calls.clear()
            lock = _fake_lock()
            lock["TrustedKeys"] = entries
            self.write_tailscale(status=ok_status, lock=lock)
            rc, out, err = self.run_alarm()
            self.assertEqual(rc, 1, out + err)
            self.assertIn("tailnet:lock:bad_trusted_keys", json.loads(out)["errors"])
            self.assertEqual(json.loads((self.state_dir / "state.json").read_text())["lock"], base_lock)
            self.assertNotIn("nlpub:aaa", out + err)
            if idx == 0:
                self.assertEqual(len(self.sent_mails()), 1)
                self.assertIn("테일넷 신뢰 키 상태 읽기 실패", self.sent_mails()[0]["text"])
                self.assertNotIn("nlpub:aaa", self.sent_mails()[0]["text"])
            else:
                self.assertEqual(self.sent_mails(), [])

    # spec: specs/ap/login-alarm.md#R1
    # spec: specs/ap/login-alarm.md#R2
    # spec: specs/ap/login-alarm.md#R4
    def test_tailnet_backend_state_not_running_is_status_failed(self) -> None:
        self.assertEqual(self.run_alarm()[0], 0)
        base_nodes = json.loads((self.state_dir / "state.json").read_text())["nodes"]
        for idx, bad_status in enumerate((
            {"BackendState": "Stopped", "Self": {"DNSName": "vps.example.ts.net.", "Tags": ["tag:vps"]}, "Peer": {}},
            {"BackendState": "NeedsLogin", "Self": {"DNSName": "vps.example.ts.net.", "Tags": ["tag:vps"]}, "Peer": {}},
            {"Self": {"DNSName": "vps.example.ts.net.", "Tags": ["tag:vps"]}, "Peer": {}},
        )):
            self.mcp_state.calls.clear()
            self.write_tailscale(status=bad_status, lock=_fake_lock("tlpub:aaa"))
            rc, out, err = self.run_alarm()
            self.assertEqual(rc, 1, out + err)
            self.assertIn("tailnet:status:bad_tailscale_status", json.loads(out)["errors"])
            self.assertEqual(json.loads((self.state_dir / "state.json").read_text())["nodes"], base_nodes)
            if idx == 0:
                self.assertEqual(len(self.sent_mails()), 1)
                body = self.sent_mails()[0]["text"]
                self.assertIn("테일넷 상태 읽기 실패", body)
                self.assertNotIn("테일넷 노드 제거", body)
                self.assertNotIn("테일넷 노드 추가", body)
            else:
                self.assertEqual(self.sent_mails(), [])

        self.mcp_state.calls.clear()
        self.write_tailscale(
            status={
                "BackendState": "Running",
                "Self": {"DNSName": "vps.example.ts.net.", "Tags": ["tag:vps"]},
                "Peer": {"p1": {"DNSName": "laptop.example.ts.net.", "Tags": []}},
            },
            lock=_fake_lock("tlpub:aaa"),
        )
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 0, out + err)
        self.assertEqual(self.sent_mails(), [])

    # spec: specs/ap/login-alarm.md#R3
    def test_mail_refuses_redirect_without_contacting_target(self) -> None:
        target_hits: list[str] = []

        class TargetHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt, *args):  # noqa: A002
                return

            def do_GET(self):
                target_hits.append(self.path)
                self.send_response(200)
                self.end_headers()

            do_POST = do_GET

        target_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), TargetHandler)
        threading.Thread(target=target_srv.serve_forever, daemon=True).start()
        try:
            self.mcp_state.redirect_location = f"http://127.0.0.1:{target_srv.server_address[1]}/steal"
            for code in (301, 302, 303, 307, 308):
                self.mcp_state.redirect_code = code
                rc, out, err = self.run_alarm()
                self.assertEqual(rc, 1, f"code={code} out={out}")
                self.assertIn(f"mail:HTTP_{code}", json.loads(out)["errors"])
                self.assertFalse((self.state_dir / "state.json").exists())
                self.assertEqual(target_hits, [])
                self.assert_no_secrets(out + err)
        finally:
            target_srv.shutdown()
            target_srv.server_close()

    # spec: specs/ap/login-alarm.md#R3
    def test_send_mail_refuses_userinfo_url_before_socket(self) -> None:
        with mock.patch("socket.create_connection", side_effect=AssertionError("socket opened")) as sock:
            for url in (
                "http://127.0.0.1:80@example.com/mcp",
                "http://user:pw@127.0.0.1:8080/mcp",
                "http://@127.0.0.1:8080/mcp",
                "https://user@mcp.mail.hostinger.com/mcp",
                "http://localhost:8080/mcp",
            ):
                with self.assertRaisesRegex(RuntimeError, "^bad_mcp_url$"):
                    self.mod.send_mail({}, "tok", url, "s", "b")
        sock.assert_not_called()

    # spec: specs/ap/login-alarm.md#R4
    def test_config_and_token_privacy_refused(self) -> None:
        os.chmod(self.tok_path, 0o644)
        rc, out, err = self.run_alarm()
        self.assertEqual(rc, 1)
        self.assertIn("private_file_refused", out)
        self.assert_no_secrets(out + err)

        os.chmod(self.tok_path, 0o600)
        os.chmod(self.cfg_path, 0o644)
        self.assertEqual(self.run_alarm()[0], 1)

        os.chmod(self.cfg_path, 0o600)
        real_fstat = os.fstat

        def non_root(fd: int):
            st = real_fstat(fd)
            return os.stat_result((st.st_mode, st.st_ino, st.st_dev, st.st_nlink, 1000, st.st_gid, st.st_size, st.st_atime, st.st_mtime, st.st_ctime))

        with mock.patch.object(os, "fstat", side_effect=non_root):
            with self.assertRaisesRegex(RuntimeError, "private_file_refused"):
                self.mod.read_config(str(self.cfg_path))

        link_cfg = self.dir / "cfg-link.json"
        link_cfg.symlink_to(self.cfg_path)
        with self.assertRaises(OSError):
            self.mod.read_config(str(link_cfg))

    # spec: specs/ap/login-alarm.md#R3
    def test_refused_text_goes_as_counts_and_holds_nothing_back(self) -> None:
        t0 = 1798592400
        self.assertEqual(self.run_alarm(now=t0)[0], 0)
        now = t0
        # The service refuses as the HTTP code (its web firewall) or as the status inside the tool's answer.
        for inside, code, sure in ((False, 403, "mail:HTTP_403"), (True, 422, "mail:send_email_status_422")):
            with self.subTest(inside=inside):
                last, now, src = now, now + 300, f"192.0.2.{code % 100 + 60}"
                login = {"__REALTIME_TIMESTAMP": str((last + 60) * 1_000_000), "_UID": "0", "SYSLOG_IDENTIFIER": "sshd"}
                self.write_journal({"entries": [
                    {**login, "__CURSOR": f"r-{code}", "MESSAGE": f"Accepted publickey for root from {src} port 50000 ssh2"},
                    {**login, "__CURSOR": f"f-{code}", "MESSAGE": f"Failed password for root from {src} port 50001 ssh2"},
                ]})
                before = (self.state_dir / "state.json").read_text(encoding="utf-8")
                self.mcp_state.refuse_inside, self.mcp_state.refuse_text = inside, (src,)

                # A failure after which the mail may have gone: nothing is sent in its place, nothing advances.
                for unsure in (500, 429, 401):
                    self.mcp_state.calls.clear()
                    self.mcp_state.refuse_code = unsure
                    rc, out, _ = self.run_alarm(now=now)
                    self.assertEqual((rc, json.loads(out)["errors"]), (1, [sure.replace(str(code), str(unsure))]))
                    self.assertEqual(len(self.sent_mails()), 1)
                # Everything is refused: nothing advances.
                self.mcp_state.refuse_text, self.mcp_state.refuse_code = (src, "처음 보는 접속"), code
                self.assertEqual(json.loads(self.run_alarm(now=now)[1])["mail"], "failed")
                self.assertEqual((self.state_dir / "state.json").read_text(encoding="utf-8"), before)

                # Only the text is refused: the counts go, the text stays here, and the next event goes out whole.
                self.mcp_state.calls.clear()
                self.mcp_state.refuse_text = (src,)
                rc, out, err = self.run_alarm(now=now)
                self.assertEqual((rc, json.loads(out)["mail"], json.loads(out)["errors"]), (1, "sent", [f"{sure}:counts_only"]))
                refused, counts = [m["text"] for m in self.sent_mails()]
                self.assertIn(src, refused)
                self.assertNotIn(src, counts)
                self.assertIn("처음 보는 접속 2건(그중 로그인 성공 1건), 평소 기기 0건", counts)
                kept = self.state_dir / f"refused-{hashlib.sha256(refused.encode()).hexdigest()[:12]}.txt"
                self.assertEqual(kept.read_text(encoding="utf-8"), refused)
                self.assertEqual(stat.S_IMODE(kept.stat().st_mode), 0o600)
                self.assert_no_secrets(out + err + refused + counts)

                self.mcp_state.calls.clear()
                last, now = now, now + 300
                self.write_journal({"entries": [{**login, "__REALTIME_TIMESTAMP": str((last + 60) * 1_000_000), "__CURSOR": f"n-{code}", "MESSAGE": "Accepted publickey for root from 192.0.2.77 port 50000 ssh2"}]})
                self.assertEqual(self.run_alarm(now=now)[0], 0)
                self.assertEqual(len(self.sent_mails()), 1)
                self.assertIn("192.0.2.77", self.sent_mails()[0]["text"])

        # A journal that fails keeps `since` where it was: a second refused text does not replace the first.
        kept_before = set(self.state_dir.glob("refused-*"))
        self.mcp_state.refuse_text = ("파일 변경",)
        self.write_journal({"exit": 1})
        for i, name in enumerate(("/etc/sudoers", "/etc/pam.d/sshd")):
            (self.files_root / name.lstrip("/")).write_text(f"changed-{i}\n", encoding="utf-8")
            self.assertEqual(json.loads(self.run_alarm(now=now + 300 * (i + 1))[1])["mail"], "sent")
        texts = [p.read_text(encoding="utf-8") for p in set(self.state_dir.glob("refused-*")) - kept_before]
        self.assertEqual(sorted("sudoers" in t for t in texts), [False, True])

    def test_units_spec_and_line_budget(self) -> None:
        lines = SCRIPT.read_text(encoding="utf-8").splitlines()
        self.assertLess(len(lines), 220, f"script has {len(lines)} lines")
        svc = (DEPLOY / "ap-login-alarm.service").read_text(encoding="utf-8")
        tmr = (DEPLOY / "ap-login-alarm.timer").read_text(encoding="utf-8")
        self.assertNotIn("Environment=ONT_ROLE=", svc)
        self.assertIn("ProtectSystem=strict", svc)
        self.assertIn("ProtectHome=read-only", svc)
        self.assertIn("ReadWritePaths=/var/lib/agent-platform/login-alarm", svc)
        self.assertIn("Persistent=true", tmr)
        self.assertIn("OnCalendar=*-*-* *:01/5:00 UTC", tmr)
        self.assertTrue(SPEC.is_file())


if __name__ == "__main__":
    unittest.main()
