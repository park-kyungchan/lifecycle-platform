"""Tests of scripts/ap-observatory-page and deploy/ap-observatory-page.service (specs/ap/observatory-page.md R1-R15).

Uses only Python's standard library, synthetic data, a fake systemctl on PATH, temporary Unix
sockets, and --peer set to sys.executable. Every wait is bounded. No root, network, or real store.
"""
from __future__ import annotations

import datetime as dt
import gzip
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unicodedata
import unittest
import urllib.parse
from unittest import mock
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "ap-observatory-page"
SERVICE_FILE = REPO_ROOT / "deploy" / "ap-observatory-page.service"
RECORD_SERVICE_FILE = REPO_ROOT / "deploy" / "ap-observatory-record.service"

EXPECTED_CSP = (
    "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; "
    "connect-src 'self'; img-src 'self' data: blob:; font-src 'self'; "
    "frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
)
EXPECTED_SEC_HEADERS = {
    "content-security-policy": EXPECTED_CSP,
    "x-content-type-options": "nosniff",
    "referrer-policy": "no-referrer",
    "cross-origin-resource-policy": "same-origin",
}
FAKE_LOGIN = "owner@example.invalid"
OTHER_LOGIN = "stranger@example.invalid"
FAKE_ALLOW_FROM = "198.51.100.2"
FAKE_ALLOW_FROM_V6 = "2001:db8::20"
FAKE_OWN_IPV4 = "192.0.2.10"
FAKE_OWN_IPV4_MAPPED = "::ffff:192.0.2.10"
FAKE_OWN_IPV4_MAPPED_HEX = "0:0:0:0:0:ffff:c000:020a"
FAKE_OWN_IPV6 = "2001:db8::10"
FAKE_OWN_IPV6_FULL = "2001:0db8:0000:0000:0000:0000:0000:0010"
FAKE_OWN_IPV6_UPPER = "2001:DB8::0010"
FAKE_ALLOW = {"logins": [FAKE_LOGIN], "refuse_from": [FAKE_OWN_IPV4, FAKE_OWN_IPV6]}

FAKE_SYSTEMCTL = """#!/bin/sh
calls="{dir}/systemctl-calls.jsonl"
mode_file="{dir}/systemctl-mode.txt"
show_count="{dir}/show-count.txt"
start_count="{dir}/start-count.txt"
sep=""
printf '{{"argv":[' >> "$calls"
for a in "$@"; do
  printf '%s"%s"' "$sep" "$a" >> "$calls"
  sep=","
done
printf ']}}\\n' >> "$calls"
mode="ok"
[ -e "$mode_file" ] && mode=$(cat "$mode_file")
if [ "$1" = "show" ]; then
  n=0
  [ -e "$show_count" ] && n=$(cat "$show_count")
  n=$((n + 1))
  printf '%s' "$n" > "$show_count"
  case "$mode" in
    running)
      printf 'ActiveState=activating\\nResult=success\\nConditionResult=yes\\nConditionTimestampMonotonic=0\\n'
      ;;
    deactivating)
      printf 'ActiveState=deactivating\\nResult=success\\nConditionResult=yes\\nConditionTimestampMonotonic=0\\n'
      ;;
    exec_condition)
      printf 'ActiveState=inactive\\nResult=exec-condition\\nConditionResult=yes\\nConditionTimestampMonotonic=0\\n'
      ;;
    cond_no)
      printf 'ActiveState=inactive\\nResult=success\\nConditionResult=no\\nConditionTimestampMonotonic=123456\\n'
      ;;
    cond_no_never)
      printf 'ActiveState=inactive\\nResult=success\\nConditionResult=no\\nConditionTimestampMonotonic=0\\n'
      ;;
    failed)
      printf 'ActiveState=failed\\nResult=exit-code\\nConditionResult=yes\\nConditionTimestampMonotonic=0\\n'
      ;;
    error)
      exit 1
      ;;
    slow)
      sleep 7
      printf 'ActiveState=inactive\\nResult=success\\nConditionResult=yes\\nConditionTimestampMonotonic=0\\n'
      ;;
    *)
      printf 'ActiveState=inactive\\nResult=success\\nConditionResult=yes\\nConditionTimestampMonotonic=0\\n'
      ;;
  esac
  exit 0
fi
if [ "$1" = "start" ]; then
  n=0
  [ -e "$start_count" ] && n=$(cat "$start_count")
  n=$((n + 1))
  printf '%s' "$n" > "$start_count"
  if [ "$mode" = "start_fail" ]; then
    exit 1
  fi
  exit 0
fi
exit 2
"""


def _iso_offset(seconds: int) -> str:
    now = dt.datetime.now(dt.timezone.utc) + dt.timedelta(seconds=seconds)
    return now.strftime("%Y-%m-%dT%H:%M:%SZ")


def _load_page_module():
    loader = importlib.machinery.SourceFileLoader("ap_observatory_page_test", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _parse_http_response(raw: bytes) -> tuple[int, dict[str, str], bytes]:
    sep = raw.find(b"\r\n\r\n")
    if sep == -1:
        raise AssertionError(f"incomplete HTTP response: {raw!r}")
    head_lines = raw[:sep].decode("ascii").split("\r\n")
    status = int(head_lines[0].split(" ", 2)[1])
    headers: dict[str, str] = {}
    for ln in head_lines[1:]:
        k, v = ln.split(":", 1)
        headers[k.strip().lower()] = v.strip()
    return status, headers, raw[sep + 4 :]


def _raw_exchange(sock_path: Path, payload: bytes, timeout: float = 5.0) -> bytes:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(timeout)
        s.connect(str(sock_path))
        chunks: list[bytes] = []
        try:
            s.sendall(payload)
            while True:
                data = s.recv(65536)
                if not data:
                    break
                chunks.append(data)
        except (BrokenPipeError, ConnectionResetError):
            pass
        return b"".join(chunks)


def _http_req(
    sock_path: Path,
    target: str = "/",
    *,
    method: str = "GET",
    login: str | None = FAKE_LOGIN,
    xff: str | None = FAKE_ALLOW_FROM,
    extra_headers: list[tuple[str, str]] | None = None,
    body: bytes = b"",
    timeout: float = 5.0,
) -> tuple[int, dict[str, str], bytes]:
    lines = [f"{method} {target} HTTP/1.1", "Host: localhost"]
    if login is not None:
        lines.append(f"Tailscale-User-Login: {login}")
    if xff is not None:
        lines.append(f"X-Forwarded-For: {xff}")
    if extra_headers:
        for k, v in extra_headers:
            lines.append(f"{k}: {v}")
    raw = ("\r\n".join(lines) + "\r\n\r\n").encode("latin-1") + body
    return _parse_http_response(_raw_exchange(sock_path, raw, timeout=timeout))


class ServerFixture:
    def __init__(self, root: Path, *, peer_exe: str | None = None, systemctl_mode: str = "ok") -> None:
        self.root = root
        self.sock_dir = root / "run"
        self.sock_path = self.sock_dir / "page.sock"
        self.rel_v1 = root / "releases" / "v1"
        self.rel_v2 = root / "releases" / "v2"
        self.release_link = root / "current"
        self.record_path = root / "record.json"
        self.state_dir = root / "state"
        self.words_dir = root / "words"
        self.allow_path = root / "allow.json"
        self.bin_dir = root / "bin"
        self.ctl_dir = root / "ctl"

        for d in (
            self.rel_v1 / "site",
            self.rel_v2 / "site",
            self.state_dir,
            self.words_dir,
            self.bin_dir,
            self.ctl_dir,
        ):
            d.mkdir(parents=True, exist_ok=True)
        os.chmod(self.state_dir, 0o700)

        (self.rel_v1 / "release.json").write_text(json.dumps({"forms": ["observatory-record/v2"]}), encoding="utf-8")
        (self.rel_v1 / "site" / "index.html").write_text("<html><body>v1</body></html>\n", encoding="utf-8")
        (self.rel_v1 / "site" / "app.js").write_text("const x = '" + ("a" * 1200) + "';\n", encoding="utf-8")
        (self.rel_v1 / "site" / "style.css").write_text("body{margin:0}\n", encoding="utf-8")
        (self.rel_v1 / "site" / "icon.png").write_bytes(b"\x89PNG\r\n\x1a\n" + b"\x00" * 1200)
        (self.rel_v1 / "site" / "icon.svg").write_text("<svg></svg>\n", encoding="utf-8")
        (self.rel_v1 / "site" / "font.woff2").write_bytes(b"wOF2" + b"\x00" * 64)
        (self.rel_v1 / "site" / ".secret.html").write_text("hidden\n", encoding="utf-8")
        (self.rel_v1 / "site" / "notes.txt").write_text("not allowed\n", encoding="utf-8")

        outside = root / "outside.html"
        outside.write_text("secret-outside\n", encoding="utf-8")
        os.symlink(str(outside), str(self.rel_v1 / "site" / "escape.html"))
        os.symlink(str(self.rel_v1 / "release.json"), str(self.rel_v1 / "site" / "meta.html"))

        (self.rel_v2 / "release.json").write_text(json.dumps({"forms": ["observatory-record/v2"]}), encoding="utf-8")
        (self.rel_v2 / "site" / "index.html").write_text("<html><body>v2</body></html>\n", encoding="utf-8")
        os.symlink(str(self.rel_v1), str(self.release_link))

        self.set_allow(FAKE_ALLOW, mode=0o600)
        self.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(-10), "waits": [{"id": "q-1"}]})

        ctl = self.bin_dir / "systemctl"
        ctl.write_text(FAKE_SYSTEMCTL.format(dir=str(self.ctl_dir)), encoding="utf-8")
        os.chmod(ctl, 0o755)
        self.set_ctl_mode(systemctl_mode)

        self.peer_exe = peer_exe if peer_exe is not None else sys.executable
        self.proc: subprocess.Popen[bytes] | None = None
        self.stderr_lines: list[str] = []
        self._stderr_thread: threading.Thread | None = None

    def set_allow(self, data: object, mode: int = 0o600) -> None:
        self.allow_path.write_text(json.dumps(data), encoding="utf-8")
        os.chmod(self.allow_path, mode)

    def set_record(self, data: object) -> None:
        self.record_path.write_text(json.dumps(data), encoding="utf-8")

    def set_ctl_mode(self, mode: str) -> None:
        (self.ctl_dir / "systemctl-mode.txt").write_text(mode, encoding="utf-8")

    def ctl_calls(self) -> list[list[str]]:
        p = self.ctl_dir / "systemctl-calls.jsonl"
        if not p.exists():
            return []
        return [json.loads(ln)["argv"] for ln in p.read_text(encoding="utf-8").splitlines() if ln.strip()]

    def start(self) -> None:
        env = {
            "PATH": f"{self.bin_dir}:/usr/bin:/bin",
            "TZ": "UTC",
        }
        self.proc = subprocess.Popen(
            [
                sys.executable,
                "-I",
                "-B",
                str(SCRIPT),
                "serve",
                "--socket",
                str(self.sock_path),
                "--release",
                str(self.release_link),
                "--record",
                str(self.record_path),
                "--state",
                str(self.state_dir),
                "--words",
                str(self.words_dir),
                "--allow",
                str(self.allow_path),
                "--peer",
                self.peer_exe,
            ],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
        )

        started_event = threading.Event()

        def _drain() -> None:
            assert self.proc is not None and self.proc.stderr is not None
            for raw in self.proc.stderr:
                line = raw.decode("utf-8", errors="replace").rstrip("\n")
                self.stderr_lines.append(line)
                if not started_event.is_set() and line.strip():
                    try:
                        obj = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    if isinstance(obj, dict) and obj.get("code") == "started":
                        started_event.set()

        self._stderr_thread = threading.Thread(target=_drain, daemon=True)
        self._stderr_thread.start()

        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise AssertionError(f"server exited early rc={self.proc.returncode}: {self.stderr_lines}")
            if started_event.is_set() and self.sock_path.exists():
                return
            time.sleep(0.02)
        raise AssertionError(f"server did not emit started with socket within 5s: {self.stderr_lines}")

    def stop(self) -> None:
        if self.proc is None:
            return
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5.0)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5.0)
        if self._stderr_thread is not None:
            self._stderr_thread.join(timeout=2.0)
        for stream in (self.proc.stdout, self.proc.stderr):
            if stream is not None:
                stream.close()

    def assert_sec_headers(self, headers: dict[str, str], tc: unittest.TestCase) -> None:
        for k, v in EXPECTED_SEC_HEADERS.items():
            tc.assertEqual(headers.get(k), v, f"missing/bad header {k}")


class ObservatoryPageServerTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="op.")
        self.root = Path(self.tmp.name)
        self.fx = ServerFixture(self.root)
        self.addCleanup(self.fx.stop)
        self.addCleanup(self.tmp.cleanup)

    # spec: specs/ap/observatory-page.md#R1
    def test_socket_mode_and_bad_args(self) -> None:
        self.fx.start()
        dir_mode = stat.S_IMODE(os.lstat(self.fx.sock_dir).st_mode)
        sock_mode = stat.S_IMODE(os.lstat(self.fx.sock_path).st_mode)
        self.assertEqual(dir_mode, 0o700)
        self.assertEqual(sock_mode, 0o600)

        res = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "serve", "--bogus", "1"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        self.assertEqual(res.returncode, 2)

        res2 = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "unknown-cmd"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        self.assertEqual(res2.returncode, 2)

    def test_fixture_waits_for_listen_not_socket_file_existence(self) -> None:
        fake_server = self.root / "slow_listen_server.py"
        fake_server.write_text(
            "import os, signal, socket, sys, time\n"
            "sock_path = sys.argv[sys.argv.index('--socket') + 1]\n"
            "os.makedirs(os.path.dirname(sock_path), mode=0o700, exist_ok=True)\n"
            "srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\n"
            "srv.bind(sock_path)\n"
            "time.sleep(0.25)\n"
            "srv.listen(8)\n"
            "srv.settimeout(0.1)\n"
            "stop = False\n"
            "def _stop(*_args):\n"
            "    global stop\n"
            "    stop = True\n"
            "signal.signal(signal.SIGTERM, _stop)\n"
            'print(\'{"at":"2026-12-28T00:00:00Z","code":"started"}\', file=sys.stderr, flush=True)\n'
            "while not stop:\n"
            "    try:\n"
            "        conn, _ = srv.accept()\n"
            "        conn.close()\n"
            "    except OSError:\n"
            "        pass\n"
            "srv.close()\n",
            encoding="utf-8",
        )
        fx = ServerFixture(self.root / "slow-listen")
        self.addCleanup(fx.stop)
        with mock.patch.object(sys.modules[__name__], "SCRIPT", fake_server):
            fx.start()
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
            client.settimeout(1.0)
            client.connect(str(fx.sock_path))

    def test_foreign_peer_start_does_not_pollute_logs(self) -> None:
        fx = ServerFixture(self.root / "foreign-idle", peer_exe="/nonexistent/tailscaled")
        self.addCleanup(fx.stop)
        fx.start()
        time.sleep(0.15)
        fx.stop()
        codes = [json.loads(ln)["code"] for ln in fx.stderr_lines if ln.strip()]
        self.assertEqual(codes, ["started"])

    def test_fixture_waits_for_started_and_signal_handler(self) -> None:
        fake_server = self.root / "slow_started_server.py"
        fake_server.write_text(
            "import os, signal, socket, sys, time\n"
            "sock_path = sys.argv[sys.argv.index('--socket') + 1]\n"
            "os.makedirs(os.path.dirname(sock_path), mode=0o700, exist_ok=True)\n"
            "srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\n"
            "srv.bind(sock_path)\n"
            "srv.listen(8)\n"
            "srv.settimeout(0.1)\n"
            "time.sleep(0.25)\n"
            "stop = False\n"
            "def _stop(*_args):\n"
            "    global stop\n"
            "    stop = True\n"
            "signal.signal(signal.SIGTERM, _stop)\n"
            'print(\'{"at":"2026-12-28T00:00:00Z","code":"started"}\', file=sys.stderr, flush=True)\n'
            "while not stop:\n"
            "    try:\n"
            "        conn, _ = srv.accept()\n"
            "        conn.close()\n"
            "    except OSError:\n"
            "        pass\n"
            "srv.close()\n",
            encoding="utf-8",
        )
        fx = ServerFixture(self.root / "slow-started")
        self.addCleanup(fx.stop)
        with mock.patch.object(sys.modules[__name__], "SCRIPT", fake_server):
            fx.start()
        fx.stop()
        codes = [json.loads(ln)["code"] for ln in fx.stderr_lines if ln.strip()]
        self.assertIn("started", codes)

    # spec: specs/ap/observatory-page.md#R2
    # spec: specs/ap/observatory-page.md#R15
    def test_foreign_peer_gets_zero_bytes_and_is_logged(self) -> None:
        fx = ServerFixture(self.root / "foreign", peer_exe="/nonexistent/tailscaled")
        self.addCleanup(fx.stop)
        fx.start()
        raw = _raw_exchange(
            fx.sock_path,
            (
                f"GET / HTTP/1.1\r\nHost: localhost\r\n"
                f"Tailscale-User-Login: {FAKE_LOGIN}\r\n"
                f"X-Forwarded-For: {FAKE_ALLOW_FROM}\r\n\r\n"
            ).encode(),
        )
        self.assertEqual(raw, b"")
        fx.stop()
        events = [json.loads(ln) for ln in fx.stderr_lines if ln.strip()]
        codes = [e["code"] for e in events]
        self.assertIn("started", codes)
        self.assertIn("peer_refused", codes)
        self.assertNotIn(FAKE_LOGIN, "\n".join(fx.stderr_lines))

    # spec: specs/ap/observatory-page.md#R3
    # spec: specs/ap/observatory-page.md#R6
    # spec: specs/ap/observatory-page.md#R15
    def test_auth_refusals_and_allow_file_checks(self) -> None:
        self.fx.start()

        # No login header
        st, hdrs, body = _http_req(self.fx.sock_path, "/", login=None)
        self.assertEqual((st, body), (403, b""))
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        self.fx.assert_sec_headers(hdrs, self)

        # Two login headers
        st, hdrs, body = _http_req(
            self.fx.sock_path,
            "/",
            login=FAKE_LOGIN,
            extra_headers=[("Tailscale-User-Login", FAKE_LOGIN)],
        )
        self.assertEqual((st, body), (403, b""))
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        self.fx.assert_sec_headers(hdrs, self)

        # Unknown login
        st, hdrs, body = _http_req(self.fx.sock_path, "/", login=OTHER_LOGIN)
        self.assertEqual((st, body), (403, b""))
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        self.fx.assert_sec_headers(hdrs, self)

        # Allow file with group/other modes (0644, 0620, 0602)
        for bad_mode in (0o644, 0o620, 0o602):
            with self.subTest(allow_mode=oct(bad_mode)):
                os.chmod(self.fx.allow_path, bad_mode)
                st, hdrs, body = _http_req(self.fx.sock_path, "/", login=FAKE_LOGIN)
                self.assertEqual((st, body), (403, b""))
                self.assertEqual(hdrs.get("cache-control"), "no-store")
                self.fx.assert_sec_headers(hdrs, self)

        # Allow file owned by another user (geteuid mocked) lets nobody in
        os.chmod(self.fx.allow_path, 0o600)
        mod = _load_page_module()
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        with mock.patch.object(mod.os, "geteuid", return_value=os.geteuid() + 1):
            self.assertEqual(
                app.check_login(
                    [("tailscale-user-login", FAKE_LOGIN), ("x-forwarded-for", FAKE_ALLOW_FROM)]
                ),
                "allow_unreadable",
            )
            a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                with mock.patch.object(app, "peer_allowed", return_value=True):
                    th = threading.Thread(target=app.serve_connection, args=(a,), daemon=True)
                    th.start()
                    b.settimeout(2.0)
                    b.sendall(
                        (
                            f"GET / HTTP/1.1\r\nHost: localhost\r\n"
                            f"Tailscale-User-Login: {FAKE_LOGIN}\r\n"
                            f"X-Forwarded-For: {FAKE_ALLOW_FROM}\r\n\r\n"
                        ).encode("latin-1")
                    )
                    chunks: list[bytes] = []
                    while True:
                        chunk = b.recv(65536)
                        if not chunk:
                            break
                        chunks.append(chunk)
                    th.join(timeout=2.0)
                    self.assertFalse(th.is_alive())
                st, hdrs, body = _parse_http_response(b"".join(chunks))
                self.assertEqual((st, body), (403, b""))
                self.assertEqual(hdrs.get("cache-control"), "no-store")
                self.fx.assert_sec_headers(hdrs, self)
            finally:
                b.close()

        # Broken allow file
        self.fx.allow_path.write_text("{not-json", encoding="utf-8")
        os.chmod(self.fx.allow_path, 0o600)
        st, hdrs, body = _http_req(self.fx.sock_path, "/", login=FAKE_LOGIN)
        self.assertEqual((st, body), (403, b""))

        # Missing allow file
        self.fx.allow_path.unlink()
        st, hdrs, body = _http_req(self.fx.sock_path, "/", login=FAKE_LOGIN)
        self.assertEqual((st, body), (403, b""))

        # Symlink allow file
        real_allow = self.root / "real-allow.json"
        real_allow.write_text(json.dumps(FAKE_ALLOW), encoding="utf-8")
        os.chmod(real_allow, 0o600)
        os.symlink(str(real_allow), str(self.fx.allow_path))
        st, hdrs, body = _http_req(self.fx.sock_path, "/", login=FAKE_LOGIN)
        self.assertEqual((st, body), (403, b""))

        # Restore good allow file -> works immediately without restart
        self.fx.allow_path.unlink()
        self.fx.set_allow(FAKE_ALLOW, mode=0o600)
        st, hdrs, body = _http_req(self.fx.sock_path, "/", login=FAKE_LOGIN)
        self.assertEqual(st, 200)
        self.fx.assert_sec_headers(hdrs, self)

        # No login ever appears in logs
        self.fx.stop()
        log_blob = "\n".join(self.fx.stderr_lines)
        self.assertNotIn(FAKE_LOGIN, log_blob)
        self.assertNotIn(OTHER_LOGIN, log_blob)

    # spec: specs/ap/observatory-page.md#R3
    # spec: specs/ap/observatory-page.md#R15
    def test_r3_refuse_from_and_x_forwarded_for(self) -> None:
        self.fx.start()

        # Own address in IPv4, IPv4-mapped IPv6 spellings, and IPv6 spellings -> 403
        for addr in (
            FAKE_OWN_IPV4,
            FAKE_OWN_IPV4_MAPPED,
            FAKE_OWN_IPV4_MAPPED_HEX,
            FAKE_OWN_IPV6,
            FAKE_OWN_IPV6_FULL,
            FAKE_OWN_IPV6_UPPER,
        ):
            with self.subTest(own_addr=addr):
                st, hdrs, body = _http_req(self.fx.sock_path, "/", xff=addr)
                self.assertEqual((st, body), (403, b""))
                self.fx.assert_sec_headers(hdrs, self)

        # Another IPv4 or IPv6 address -> 200
        for addr in (FAKE_ALLOW_FROM, FAKE_ALLOW_FROM_V6):
            with self.subTest(other_addr=addr):
                st, hdrs, _ = _http_req(self.fx.sock_path, "/", xff=addr)
                self.assertEqual(st, 200)
                self.fx.assert_sec_headers(hdrs, self)

        # Header missing or empty -> 403 (from_missing)
        for addr in (None, ""):
            with self.subTest(missing_addr=addr):
                st, hdrs, body = _http_req(self.fx.sock_path, "/", xff=addr)
                self.assertEqual((st, body), (403, b""))
                self.fx.assert_sec_headers(hdrs, self)

        # Header twice -> 403
        st, hdrs, body = _http_req(
            self.fx.sock_path,
            "/",
            xff=FAKE_ALLOW_FROM,
            extra_headers=[("X-Forwarded-For", FAKE_ALLOW_FROM_V6)],
        )
        self.assertEqual((st, body), (403, b""))
        self.fx.assert_sec_headers(hdrs, self)

        # Header with comma list or rubbish or zone index -> 403
        for bad_xff in (
            f"{FAKE_ALLOW_FROM}, {FAKE_OWN_IPV4}",
            "not-an-address",
            f"{FAKE_ALLOW_FROM}:443",
            f"[{FAKE_ALLOW_FROM_V6}]",
            "fe80::1%eth0",
        ):
            with self.subTest(bad_xff=bad_xff):
                st, hdrs, body = _http_req(self.fx.sock_path, "/", xff=bad_xff)
                self.assertEqual((st, body), (403, b""))
                self.fx.assert_sec_headers(hdrs, self)

        # Allow file without refuse_from (old form), empty refuse_from, empty logins, zone index, or extra key -> 403
        for bad_allow in (
            {"logins": [FAKE_LOGIN]},
            {"logins": [FAKE_LOGIN], "refuse_from": []},
            {"logins": [], "refuse_from": [FAKE_OWN_IPV4]},
            {"logins": [FAKE_LOGIN], "refuse_from": ["fe80::1%eth0"]},
            {"logins": [FAKE_LOGIN], "refuse_from": [FAKE_OWN_IPV4], "extra": 1},
        ):
            with self.subTest(bad_allow=bad_allow):
                self.fx.set_allow(bad_allow, mode=0o600)
                st, hdrs, body = _http_req(self.fx.sock_path, "/", xff=FAKE_ALLOW_FROM)
                self.assertEqual((st, body), (403, b""))
                self.fx.assert_sec_headers(hdrs, self)

        self.fx.stop()
        log_blob = "\n".join(self.fx.stderr_lines)
        codes = [json.loads(ln)["code"] for ln in self.fx.stderr_lines if ln.strip()]
        self.assertIn("from_missing", codes)
        self.assertIn("from_refused", codes)
        for secret_val in (FAKE_LOGIN, FAKE_OWN_IPV4, FAKE_OWN_IPV6, FAKE_ALLOW_FROM):
            self.assertNotIn(secret_val, log_blob)

    # spec: specs/ap/observatory-page.md#R4
    # spec: specs/ap/observatory-page.md#R15
    def test_methods_size_limits_and_body_rejected(self) -> None:
        self.fx.start()

        # POST is 405
        st, hdrs, body = _http_req(self.fx.sock_path, "/", method="POST", body=b"abc")
        self.assertEqual((st, body), (405, b""))
        self.assertEqual(hdrs.get("allow"), "GET, HEAD")
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        self.fx.assert_sec_headers(hdrs, self)

        # Request with Content-Length > 0 is 400
        st, hdrs, _ = _http_req(
            self.fx.sock_path,
            "/",
            method="GET",
            extra_headers=[("Content-Length", "5")],
            body=b"hello",
        )
        self.assertEqual(st, 400)
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        self.fx.assert_sec_headers(hdrs, self)

        # Content-Length over 4,300 digits is 400 without raising in int()
        for cl_val in ("0" * 5000, "9" * 5000):
            with self.subTest(cl_digits=len(cl_val), lead=cl_val[0]):
                st, hdrs, _ = _http_req(
                    self.fx.sock_path,
                    "/",
                    method="GET",
                    extra_headers=[("Content-Length", cl_val)],
                )
                self.assertEqual(st, 400)
                self.assertEqual(hdrs.get("cache-control"), "no-store")
                self.fx.assert_sec_headers(hdrs, self)

        # Request with Transfer-Encoding is 400
        st, hdrs, _ = _http_req(
            self.fx.sock_path,
            "/",
            method="GET",
            extra_headers=[("Transfer-Encoding", "chunked")],
        )
        self.assertEqual(st, 400)

        # Request line > 4096 bytes is 400
        long_path = "/" + ("a" * 4100) + ".html"
        st, _, _ = _http_req(self.fx.sock_path, long_path)
        self.assertEqual(st, 400)

        # Headers > 16384 bytes is 400
        st, _, _ = _http_req(
            self.fx.sock_path,
            "/",
            extra_headers=[("X-Pad", "x" * 16400)],
        )
        self.assertEqual(st, 400)

        # Rate-limit: multiple rapid 405 refusals produce at most 1 line within 1 second
        for _ in range(5):
            st, _, _ = _http_req(self.fx.sock_path, "/", method="DELETE")
            self.assertEqual(st, 405)
        self.fx.stop()
        method_lines = [json.loads(ln) for ln in self.fx.stderr_lines if '"method_refused"' in ln]
        self.assertEqual(len(method_lines), 1)
        self.assertNotIn('"internal"', "\n".join(self.fx.stderr_lines))

    # spec: specs/ap/observatory-page.md#R4
    def test_r4_request_line_exact_4096_and_4097(self) -> None:
        mod = _load_page_module()
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )

        class ChunkedConn:
            def __init__(self, chunks: list[bytes]) -> None:
                self._chunks = list(chunks)
                self.sent = bytearray()

            def settimeout(self, _t: float) -> None:
                pass

            def recv(self, n: int) -> bytes:
                if not self._chunks:
                    return b""
                return self._chunks.pop(0)[:n]

            def send(self, view) -> int:
                b = bytes(view)
                self.sent.extend(b)
                return len(b)

            def close(self) -> None:
                pass

        for req_len, exp_status in ((4096, 200), (4097, 400)):
            pad_len = req_len - len("GET /?p=") - len(" HTTP/1.1")
            req_line = f"GET /?p={'a' * pad_len} HTTP/1.1".encode("ascii")
            self.assertEqual(len(req_line), req_len)
            raw = (
                req_line
                + f"\r\nHost: localhost\r\nTailscale-User-Login: {FAKE_LOGIN}\r\n"
                f"X-Forwarded-For: {FAKE_ALLOW_FROM}\r\n\r\n".encode("latin-1")
            )
            splits = (
                ("whole_chunks", [raw[:4096], raw[4096:]]),
                ("first_byte_alone", [raw[:1], raw[1:4097], raw[4097:]]),
            )
            for label, chunks in splits:
                with self.subTest(req_len=req_len, split=label):
                    conn = ChunkedConn(chunks)
                    with mock.patch.object(app, "peer_allowed", return_value=True):
                        app.serve_connection(conn)  # type: ignore[arg-type]
                    st, _, _ = _parse_http_response(bytes(conn.sent))
                    self.assertEqual(st, exp_status)

    # spec: specs/ap/observatory-page.md#R5
    # spec: specs/ap/observatory-page.md#R6
    def test_paths_traversal_symlinks_hidden_and_release_swap(self) -> None:
        self.fx.start()
        traversal_paths = (
            "/../../../outside.html",
            "/%2e%2e/%2e%2e/%2e%2e/outside.html",
            "/%2E%2E/%2E%2E/%2E%2E/outside.html",
        )
        site_dir = self.fx.rel_v1 / "site"
        outside_file = (self.root / "outside.html").resolve()
        for trav in traversal_paths:
            joined = site_dir / urllib.parse.unquote(trav).lstrip("/")
            self.assertTrue(joined.is_file(), f"traversal target does not exist: {joined}")
            self.assertEqual(joined.resolve(), outside_file)
        for bad_path in (
            *traversal_paths,
            "/escape.html",
            "/meta.html",
            "/release.json",
            "/release.json/x.html",
            "/release.json/a/b.js",
            "/.secret.html",
            "/notes.txt",
            "/dir//index.html",
            "/sub/",
        ):
            with self.subTest(path=bad_path):
                st, hdrs, body = _http_req(self.fx.sock_path, bad_path)
                self.assertEqual((st, body), (404, b""))
                self.assertEqual(hdrs.get("cache-control"), "no-store")
                self.fx.assert_sec_headers(hdrs, self)

        # File over 2,097,152 bytes is 404; file of exact limit is 200.
        exact_limit = self.fx.rel_v1 / "site" / "exact.png"
        with exact_limit.open("wb") as fh:
            fh.truncate(2 * 1024 * 1024)
        st, hdrs, body = _http_req(self.fx.sock_path, "/exact.png", method="HEAD")
        self.assertEqual(st, 200)
        self.assertEqual(int(hdrs["content-length"]), 2 * 1024 * 1024)
        self.fx.assert_sec_headers(hdrs, self)

        oversized = self.fx.rel_v1 / "site" / "oversized.png"
        with oversized.open("wb") as fh:
            fh.truncate(2 * 1024 * 1024 + 1)
        st, hdrs, body = _http_req(self.fx.sock_path, "/oversized.png")
        self.assertEqual((st, body), (404, b""))
        self.fx.assert_sec_headers(hdrs, self)

        # Valid release v1
        st, hdrs, body = _http_req(self.fx.sock_path, "/")
        self.assertEqual(st, 200)
        self.assertIn(b"v1", body)
        self.assertEqual(hdrs.get("cache-control"), "no-cache")
        self.assertTrue(hdrs.get("etag"))
        self.fx.assert_sec_headers(hdrs, self)

        # No log line for successful 200/404 answers
        # Swap release symlink without restart
        tmp_link = self.root / "current.new"
        os.symlink(str(self.fx.rel_v2), str(tmp_link))
        os.replace(str(tmp_link), str(self.fx.release_link))

        st, _, body = _http_req(self.fx.sock_path, "/")
        self.assertEqual(st, 200)
        self.assertIn(b"v2", body)

        # Release whose site/ is itself a link to a directory outside -> 404
        outside_site = self.root / "outside-site"
        outside_site.mkdir()
        (outside_site / "index.html").write_text("<html>outside-site</html>\n", encoding="utf-8")
        (outside_site / "app.js").write_text("const secret = 1;\n", encoding="utf-8")
        rel_link_site = self.root / "releases" / "v-link-site"
        rel_link_site.mkdir()
        (rel_link_site / "release.json").write_text(
            json.dumps({"forms": ["observatory-record/v2"]}), encoding="utf-8"
        )
        os.symlink(str(outside_site), str(rel_link_site / "site"))
        tmp_link2 = self.root / "current.linksite"
        os.symlink(str(rel_link_site), str(tmp_link2))
        os.replace(str(tmp_link2), str(self.fx.release_link))
        for target in ("/", "/app.js"):
            with self.subTest(site_link_target=target):
                st, hdrs, body = _http_req(self.fx.sock_path, target)
                self.assertEqual((st, body), (404, b""))
                self.assertEqual(hdrs.get("cache-control"), "no-store")
                self.fx.assert_sec_headers(hdrs, self)

        self.fx.stop()
        events = [json.loads(ln) for ln in self.fx.stderr_lines if ln.strip()]
        self.assertEqual([e["code"] for e in events], ["started"])

    # spec: specs/ap/observatory-page.md#R6
    def test_gzip_and_304_and_head(self) -> None:
        self.fx.start()

        # Large JS text with Accept-Encoding: gzip -> compressed
        st, hdrs, body = _http_req(
            self.fx.sock_path,
            "/app.js",
            extra_headers=[("Accept-Encoding", "gzip")],
        )
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("content-encoding"), "gzip")
        self.assertEqual(hdrs.get("cache-control"), "no-cache")
        self.fx.assert_sec_headers(hdrs, self)
        raw_js = gzip.decompress(body)
        self.assertIn(b"const x = '", raw_js)
        etag = hdrs["etag"]

        # gzip;q=0 -> not compressed
        st, hdrs, body = _http_req(
            self.fx.sock_path,
            "/app.js",
            extra_headers=[("Accept-Encoding", "gzip;q=0")],
        )
        self.assertEqual(st, 200)
        self.assertNotIn("content-encoding", hdrs)
        self.assertEqual(body, raw_js)

        # Small HTML (< 1024 bytes) -> not compressed
        st, hdrs, _ = _http_req(
            self.fx.sock_path,
            "/",
            extra_headers=[("Accept-Encoding", "gzip")],
        )
        self.assertEqual(st, 200)
        self.assertNotIn("content-encoding", hdrs)

        # Binary PNG (>= 1024 bytes) -> not compressed
        st, hdrs, _ = _http_req(
            self.fx.sock_path,
            "/icon.png",
            extra_headers=[("Accept-Encoding", "gzip")],
        )
        self.assertEqual(st, 200)
        self.assertNotIn("content-encoding", hdrs)

        # 304 Not Modified on matching ETag
        st, hdrs, body = _http_req(
            self.fx.sock_path,
            "/app.js",
            extra_headers=[("If-None-Match", etag)],
        )
        self.assertEqual((st, body), (304, b""))
        self.assertEqual(hdrs.get("etag"), etag)
        self.assertEqual(hdrs.get("cache-control"), "no-cache")
        self.fx.assert_sec_headers(hdrs, self)

        # HEAD returns headers with empty body
        st, hdrs, body = _http_req(self.fx.sock_path, "/app.js", method="HEAD")
        self.assertEqual((st, body), (200, b""))
        self.assertEqual(int(hdrs["content-length"]), len(raw_js))

    # spec: specs/ap/observatory-page.md#R7
    # spec: specs/ap/observatory-page.md#R8
    # spec: specs/ap/observatory-page.md#R10
    def test_record_copy_fallback_503_and_waits_filtering(self) -> None:
        # Remove record before any copy exists -> 503
        self.fx.record_path.unlink()
        self.fx.start()

        st, hdrs, body = _http_req(self.fx.sock_path, "/record.json")
        self.assertEqual((st, body), (503, b""))
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        self.fx.assert_sec_headers(hdrs, self)

        st, hdrs, body = _http_req(self.fx.sock_path, "/waits.json")
        self.assertEqual((st, body), (503, b""))
        self.assertEqual(hdrs.get("cache-control"), "no-store")

        # Write two word files: q-in (in record) and q-out (not in record)
        (self.fx.words_dir / "q-in.json").write_text(json.dumps({"id": "q-in", "title": "In"}), encoding="utf-8")
        (self.fx.words_dir / "q-out.json").write_text(json.dumps({"id": "q-out", "title": "Out"}), encoding="utf-8")

        good_rec = {"v": "observatory-record/v2", "made_at": _iso_offset(-5), "waits": [{"id": "q-in"}, {"id": "q-missing"}]}
        self.fx.set_record(good_rec)

        # Within 2s after the 503 GET triggered start, R10 keeps X-Observatory: writing
        st, hdrs, body = _http_req(self.fx.sock_path, "/record.json")
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        self.assertEqual(hdrs.get("x-observatory"), "writing")
        self.assertEqual(json.loads(body), good_rec)

        time.sleep(2.2)
        st, hdrs, body = _http_req(self.fx.sock_path, "/record.json")
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        self.assertEqual(hdrs.get("x-observatory"), "fresh")
        self.assertEqual(json.loads(body), good_rec)

        # /waits.json contains only q-in, not q-out
        st, hdrs, body = _http_req(self.fx.sock_path, "/waits.json")
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        waits_data = json.loads(body)
        self.assertEqual(list(waits_data["waits"].keys()), ["q-in"])

        # Unknown form -> gives copy with X-Observatory: failed
        self.fx.set_record({"v": "observatory-record/v999", "made_at": _iso_offset(-1), "waits": [{"id": "q-out"}]})
        st, hdrs, body = _http_req(self.fx.sock_path, "/record.json")
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("x-observatory"), "failed")
        self.assertEqual(json.loads(body), good_rec)

        # /waits.json still uses the copy's waits (q-in), not the rejected record's (q-out)
        st, _, body = _http_req(self.fx.sock_path, "/waits.json")
        self.assertEqual(st, 200)
        self.assertEqual(list(json.loads(body)["waits"].keys()), ["q-in"])

    # spec: specs/ap/observatory-page.md#R9
    # spec: specs/ap/observatory-page.md#R10
    def test_stale_record_starts_once_within_60s_and_head_waits_do_not_start(self) -> None:
        self.fx.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(-300), "waits": []})
        self.fx.start()

        # HEAD /record.json does NOT start
        st, hdrs, _ = _http_req(self.fx.sock_path, "/record.json", method="HEAD")
        self.assertEqual(st, 200)
        self.assertEqual([c for c in self.fx.ctl_calls() if c[0] == "start"], [])

        # GET /waits.json does NOT start
        st, _, _ = _http_req(self.fx.sock_path, "/waits.json")
        self.assertEqual(st, 200)
        self.assertEqual([c for c in self.fx.ctl_calls() if c[0] == "start"], [])

        # First GET /record.json starts once and returns X-Observatory: writing
        st, hdrs, _ = _http_req(self.fx.sock_path, "/record.json")
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("x-observatory"), "writing")
        starts = [c for c in self.fx.ctl_calls() if c[0] == "start"]
        self.assertEqual(starts, [["start", "--no-block", "ap-observatory-record.service"]])

        # Second GET within 60s does NOT start again, and within 2s still reports X-Observatory: writing
        st, hdrs, _ = _http_req(self.fx.sock_path, "/record.json")
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("x-observatory"), "writing")
        starts = [c for c in self.fx.ctl_calls() if c[0] == "start"]
        self.assertEqual(len(starts), 1)

        # systemctl show was cached (called only once across requests within 2s)
        shows = [c for c in self.fx.ctl_calls() if c[0] == "show"]
        self.assertEqual(len(shows), 1)

    # spec: specs/ap/observatory-page.md#R9
    # spec: specs/ap/observatory-page.md#R10
    def test_r9_start_cooldown_60s_after_cache_expires(self) -> None:
        mod = _load_page_module()
        self.fx.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(-300), "waits": []})
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        show_calls = 0
        start_calls = 0

        def fake_run(argv, **_kwargs):
            nonlocal show_calls, start_calls
            if argv[1] == "show":
                show_calls += 1
                return subprocess.CompletedProcess(
                    argv, 0, stdout=b"ActiveState=inactive\nResult=success\nConditionResult=yes\nConditionTimestampMonotonic=0\n"
                )
            if argv[1] == "start":
                start_calls += 1
                return subprocess.CompletedProcess(argv, 0)
            raise AssertionError(f"unexpected argv: {argv}")

        req_hdrs = [("tailscale-user-login", FAKE_LOGIN), ("x-forwarded-for", FAKE_ALLOW_FROM)]
        with (
            mock.patch.object(mod.subprocess, "run", side_effect=fake_run),
            mock.patch.object(mod, "SHOW_CACHE_TTL", 0.0),
            mock.patch.object(mod, "START_MIN_INTERVAL", 60.0),
        ):
            # First GET starts the inactive unit and records the start time.
            head, body = app.handle_request("GET", "/record.json", req_hdrs)
            st, hdrs, _ = _parse_http_response(head + body)
            self.assertEqual(st, 200)
            self.assertEqual(hdrs.get("x-observatory"), "writing")
            self.assertEqual((show_calls, start_calls), (1, 1))

            # Second GET after cache expiry reads inactive again; 60s limit blocks a second start.
            head, body = app.handle_request("GET", "/record.json", req_hdrs)
            st, hdrs, _ = _parse_http_response(head + body)
            self.assertEqual(st, 200)
            self.assertEqual(hdrs.get("x-observatory"), "old")
            self.assertEqual((show_calls, start_calls), (2, 1))

            # Third GET with the 60s limit over starts the unit a second time.
            with mock.patch.object(mod, "START_MIN_INTERVAL", 0.0):
                head, body = app.handle_request("GET", "/record.json", req_hdrs)
                st, hdrs, _ = _parse_http_response(head + body)
                self.assertEqual(st, 200)
                self.assertEqual(hdrs.get("x-observatory"), "writing")
                self.assertEqual((show_calls, start_calls), (3, 2))

    # spec: specs/ap/observatory-page.md#R9
    # spec: specs/ap/observatory-page.md#R10
    def test_systemctl_slow_timeout_and_start_fail(self) -> None:
        mod = _load_page_module()
        req_hdrs = [("tailscale-user-login", FAKE_LOGIN), ("x-forwarded-for", FAKE_ALLOW_FROM)]

        # R10: systemctl show exceeding timeout yields X-Observatory: failed quickly.
        with tempfile.TemporaryDirectory(prefix="oxslow.") as sub_tmp:
            fx = ServerFixture(Path(sub_tmp), systemctl_mode="slow")
            fx.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(-300), "waits": []})
            app = mod.ObservatoryPageApp(
                release=str(fx.release_link),
                record=str(fx.record_path),
                state=str(fx.state_dir),
                words=str(fx.words_dir),
                allow=str(fx.allow_path),
                peer_exe=sys.executable,
                logger=mod.RateLogger(io.StringIO()),
            )
            with (
                mock.patch.object(mod, "SYSTEMCTL_TIMEOUT", 0.2),
                mock.patch.dict(os.environ, {"PATH": f"{fx.bin_dir}:/usr/bin:/bin"}),
            ):
                t0 = time.monotonic()
                head, body = app.handle_request("HEAD", "/record.json", req_hdrs)
                elapsed = time.monotonic() - t0
            st, hdrs, _ = _parse_http_response(head + body)
            self.assertLess(elapsed, 1.0)
            self.assertEqual(st, 200)
            self.assertEqual(hdrs.get("x-observatory"), "failed")
            self.assertEqual(len([c for c in fx.ctl_calls() if c[0] == "show"]), 1)
            self.assertEqual([c for c in fx.ctl_calls() if c[0] == "start"], [])

        # R10: failed systemctl start on stale GET yields X-Observatory: failed.
        with tempfile.TemporaryDirectory(prefix="oxsfail.") as sub_tmp:
            fx = ServerFixture(Path(sub_tmp), systemctl_mode="start_fail")
            try:
                fx.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(-300), "waits": []})
                fx.start()
                st, hdrs, _ = _http_req(fx.sock_path, "/record.json", method="GET")
                self.assertEqual(st, 200)
                self.assertEqual(hdrs.get("x-observatory"), "failed")
                self.assertEqual(len([c for c in fx.ctl_calls() if c[0] == "show"]), 1)
                self.assertEqual(
                    [c for c in fx.ctl_calls() if c[0] == "start"],
                    [["start", "--no-block", "ap-observatory-record.service"]],
                )
                # Next GET and HEAD within 60s still report failed without retrying start.
                st, hdrs, _ = _http_req(fx.sock_path, "/record.json", method="GET")
                self.assertEqual(st, 200)
                self.assertEqual(hdrs.get("x-observatory"), "failed")
                st, hdrs, _ = _http_req(fx.sock_path, "/record.json", method="HEAD")
                self.assertEqual(st, 200)
                self.assertEqual(hdrs.get("x-observatory"), "failed")
                self.assertEqual(
                    [c for c in fx.ctl_calls() if c[0] == "start"],
                    [["start", "--no-block", "ap-observatory-record.service"]],
                )
            finally:
                fx.stop()

    # spec: specs/ap/observatory-page.md#R9
    # spec: specs/ap/observatory-page.md#R10
    def test_r10_failed_start_persists_until_start_succeeds(self) -> None:
        mod = _load_page_module()
        self.fx.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(-300), "waits": []})
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        show_calls = 0
        start_calls = 0
        start_outcome: str = "rc1"

        def fake_run(argv, **_kwargs):
            nonlocal show_calls, start_calls
            if argv[1] == "show":
                show_calls += 1
                return subprocess.CompletedProcess(
                    argv, 0, stdout=b"ActiveState=inactive\nResult=success\nConditionResult=yes\nConditionTimestampMonotonic=0\n"
                )
            if argv[1] == "start":
                start_calls += 1
                if start_outcome == "timeout":
                    raise subprocess.TimeoutExpired(argv, timeout=5.0)
                if start_outcome == "rc1":
                    return subprocess.CompletedProcess(argv, 1)
                return subprocess.CompletedProcess(argv, 0)
            raise AssertionError(f"unexpected argv: {argv}")

        req_hdrs = [("tailscale-user-login", FAKE_LOGIN), ("x-forwarded-for", FAKE_ALLOW_FROM)]
        with (
            mock.patch.object(mod.subprocess, "run", side_effect=fake_run),
            mock.patch.object(mod, "SHOW_CACHE_TTL", 0.0),
            mock.patch.object(mod, "START_MIN_INTERVAL", 60.0),
        ):
            # Initial failed start (rc=1) -> failed.
            head, body = app.handle_request("GET", "/record.json", req_hdrs)
            st, hdrs, _ = _parse_http_response(head + body)
            self.assertEqual((st, hdrs.get("x-observatory")), (200, "failed"))
            self.assertEqual((show_calls, start_calls), (1, 1))

            # Next GET and HEAD within 60s (even after show cache expires) still say failed.
            for method, exp_show in (("GET", 2), ("HEAD", 3)):
                head, body = app.handle_request(method, "/record.json", req_hdrs)
                st, hdrs, _ = _parse_http_response(head + body)
                self.assertEqual((st, hdrs.get("x-observatory")), (200, "failed"))
                self.assertNotEqual(hdrs.get("x-observatory"), "fresh")
                self.assertEqual((show_calls, start_calls), (exp_show, 1))

            # After cooldown, a start that succeeds clears failed -> writing, then old when resting.
            start_outcome = "ok"
            with mock.patch.object(mod, "START_MIN_INTERVAL", 0.0):
                head, body = app.handle_request("GET", "/record.json", req_hdrs)
                st, hdrs, _ = _parse_http_response(head + body)
                self.assertEqual((st, hdrs.get("x-observatory")), (200, "writing"))
                self.assertEqual((show_calls, start_calls), (4, 2))

            for method, exp_show in (("GET", 5), ("HEAD", 6)):
                head, body = app.handle_request(method, "/record.json", req_hdrs)
                st, hdrs, _ = _parse_http_response(head + body)
                self.assertEqual((st, hdrs.get("x-observatory")), (200, "old"))
                self.assertEqual((show_calls, start_calls), (exp_show, 2))

            # Timeout on start also sticks as failed until a later start succeeds.
            start_outcome = "timeout"
            with mock.patch.object(mod, "START_MIN_INTERVAL", 0.0):
                head, body = app.handle_request("GET", "/record.json", req_hdrs)
                st, hdrs, _ = _parse_http_response(head + body)
                self.assertEqual((st, hdrs.get("x-observatory")), (200, "failed"))
                self.assertEqual((show_calls, start_calls), (7, 3))

            head, body = app.handle_request("GET", "/record.json", req_hdrs)
            st, hdrs, _ = _parse_http_response(head + body)
            self.assertEqual((st, hdrs.get("x-observatory")), (200, "failed"))
            self.assertEqual((show_calls, start_calls), (8, 3))

    # spec: specs/ap/observatory-page.md#R9
    # spec: specs/ap/observatory-page.md#R10
    def test_all_x_observatory_values(self) -> None:
        # Fresh (made_at <= 120s)
        cases = (
            ("ok", -10, "fresh"),
            ("ok", -300, "old"),
            ("running", -300, "writing"),
            ("deactivating", -300, "writing"),
            ("exec_condition", -300, "resting"),
            ("cond_no", -300, "resting"),
            ("cond_no_never", -300, "old"),
            ("failed", -300, "failed"),
            ("error", -300, "failed"),
        )
        for idx, (mode, age, expected) in enumerate(cases):
            with self.subTest(mode=mode, age=age):
                with tempfile.TemporaryDirectory(prefix=f"ox{idx}.") as sub_tmp:
                    fx = ServerFixture(Path(sub_tmp), systemctl_mode=mode)
                    try:
                        fx.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(age), "waits": []})
                        fx.start()
                        # GET on a running/deactivating unit must not start it (R9); other stale cases use HEAD to read state only.
                        method = "GET" if mode in ("running", "deactivating") else "HEAD"
                        st, hdrs, _ = _http_req(fx.sock_path, "/record.json", method=method)
                        self.assertEqual(st, 200)
                        self.assertEqual(hdrs.get("x-observatory"), expected)
                        if age < -120:
                            self.assertNotEqual(hdrs.get("x-observatory"), "fresh")
                        if mode in ("running", "deactivating"):
                            self.assertEqual([c for c in fx.ctl_calls() if c[0] == "start"], [])
                        show_calls = [c for c in fx.ctl_calls() if c[0] == "show"]
                        self.assertEqual(len(show_calls), 1)
                        self.assertIn("ConditionTimestampMonotonic", show_calls[0])
                    finally:
                        fx.stop()

    # spec: specs/ap/observatory-page.md#R11
    def test_seen_jsonl_validation_rate_limit_and_rotation(self) -> None:
        self.fx.start()
        seen = self.fx.state_dir / "seen.jsonl"
        seen1 = self.fx.state_dir / "seen.jsonl.1"

        # Invalid queries are dropped without writing
        for bad_q in (
            "w=0&h=100",
            "w=20001&h=100",
            "w=100",
            "w=100&h=200&touch=2",
            "w=100&h=200&ms=10001",
            "w=100&h=200&did=UPPER",
            "w=100&h=200&did=" + ".".join(["a"] * 13),
        ):
            st, _, _ = _http_req(self.fx.sock_path, f"/record.json?{bad_q}")
            self.assertEqual(st, 200)
        self.assertFalse(seen.exists())

        # Pre-populate seen.jsonl >= 1,000,000 bytes and an older seen.jsonl.1 to test rotation
        seen1.write_text("old-rotated\n", encoding="utf-8")
        seen.write_bytes(b"x" * 1_000_000)

        st, _, _ = _http_req(
            self.fx.sock_path,
            "/record.json?w=1280&h=720&touch=1&ms=42&did=open.scroll&extra=ignored",
        )
        self.assertEqual(st, 200)
        self.assertEqual(stat.S_IMODE(os.lstat(seen).st_mode), 0o600)
        self.assertEqual(os.lstat(seen1).st_size, 1_000_000)
        lines = seen.read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(lines), 1)
        row = json.loads(lines[0])
        self.assertEqual(set(row.keys()), {"at", "w", "h", "touch", "ms", "did"})
        self.assertEqual(
            (row["w"], row["h"], row["touch"], row["ms"], row["did"]),
            (1280, 720, 1, 42, "open.scroll"),
        )
        self.assertNotIn("ignored", lines[0])
        self.assertNotIn(FAKE_LOGIN, lines[0])

        # Second valid query within 5s is rate-limited (still 1 line)
        st, _, _ = _http_req(self.fx.sock_path, "/record.json?w=800&h=600&touch=0&ms=")
        self.assertEqual(st, 200)
        self.assertEqual(len(seen.read_text(encoding="utf-8").splitlines()), 1)

    # spec: specs/ap/observatory-page.md#R4
    def test_silent_connection_and_concurrency_cap(self) -> None:
        # Unit test the app's read timeout directly via a short timeout so the test is fast (< 1s)
        mod = _load_page_module()
        orig_timeout = mod.SOCKET_TIMEOUT
        mod.SOCKET_TIMEOUT = 0.2
        try:
            a, b = socket.socketpair()
            log_buf = io.StringIO()
            app = mod.ObservatoryPageApp(
                release=str(self.fx.release_link),
                record=str(self.fx.record_path),
                state=str(self.fx.state_dir),
                words=str(self.fx.words_dir),
                allow=str(self.fx.allow_path),
                peer_exe=sys.executable,
                logger=mod.RateLogger(log_buf),
            )
            t0 = time.monotonic()
            th = threading.Thread(target=app.serve_connection, args=(a,), daemon=True)
            th.start()
            th.join(timeout=2.0)
            elapsed = time.monotonic() - t0
            self.assertFalse(th.is_alive())
            self.assertLess(elapsed, 1.5)
            self.assertIn('"timeout"', log_buf.getvalue())
            b.close()
        finally:
            mod.SOCKET_TIMEOUT = orig_timeout
        # Show with real connections that the 17th waits while 16 silent connections occupy all slots,
        # and is served once one slot frees up.
        self.fx.start()
        held: list[socket.socket] = []
        s17: socket.socket | None = None
        done_evt = threading.Event()
        result: dict[str, object] = {}
        try:
            for _ in range(16):
                sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                sock.settimeout(5.0)
                sock.connect(str(self.fx.sock_path))
                held.append(sock)
            time.sleep(0.15)

            s17 = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s17.settimeout(5.0)
            s17.connect(str(self.fx.sock_path))
            req17 = (
                f"GET / HTTP/1.1\r\nHost: localhost\r\n"
                f"Tailscale-User-Login: {FAKE_LOGIN}\r\n"
                f"X-Forwarded-For: {FAKE_ALLOW_FROM}\r\n\r\n"
            ).encode("latin-1")
            s17.sendall(req17)

            def _read_17() -> None:
                assert s17 is not None
                chunks: list[bytes] = []
                try:
                    while True:
                        data = s17.recv(65536)
                        if not data:
                            break
                        chunks.append(data)
                except OSError as exc:
                    result["err"] = repr(exc)
                result["raw"] = b"".join(chunks)
                done_evt.set()

            reader = threading.Thread(target=_read_17, daemon=True)
            reader.start()
            self.assertFalse(done_evt.wait(timeout=0.4), "17th connection must wait while 16 are held")

            # Close one silent connection -> 17th must now be served.
            first = held.pop(0)
            first.close()
            self.assertTrue(done_evt.wait(timeout=3.0), "17th connection was not served after a slot freed")
            reader.join(timeout=2.0)
            self.assertNotIn("err", result)
            st, _, body = _parse_http_response(result["raw"])  # type: ignore[arg-type]
            self.assertEqual(st, 200)
            self.assertIn(b"v1", body)
        finally:
            if s17 is not None:
                try:
                    s17.close()
                except OSError:
                    pass
            for sock in held:
                try:
                    sock.close()
                except OSError:
                    pass

    # spec: specs/ap/observatory-page.md#R4
    def test_accept_loop_waits_for_slot_and_backs_off_on_oserror(self) -> None:
        import concurrent.futures
        import errno as _errno

        mod = _load_page_module()
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        entered = threading.Event()
        release = threading.Event()
        accept_calls = 0
        accept_lock = threading.Lock()
        active = 0
        third_accepted = threading.Event()

        def fake_serve(_conn) -> None:
            nonlocal active
            with accept_lock:
                active += 1
                if active == 2:
                    entered.set()
            release.wait(timeout=2.0)

        sockopts: list[tuple[int, int, int]] = []

        class FakeConn:
            def __init__(self, fail_sockopt: bool = False) -> None:
                self._fail_sockopt = fail_sockopt

            def setsockopt(self, level: int, optname: int, value: int) -> None:
                sockopts.append((level, optname, value))
                if self._fail_sockopt:
                    raise OSError(_errno.EINVAL, "bad opt")

            def close(self) -> None:
                pass

        class FakeSrv:
            def accept(self):
                nonlocal accept_calls
                with accept_lock:
                    accept_calls += 1
                    n = accept_calls
                if n == 3:
                    third_accepted.set()
                    stop.set()
                    raise socket.timeout()
                return (FakeConn(fail_sockopt=(n == 2)), None)

        stop = threading.Event()
        with (
            mock.patch.object(app, "serve_connection", side_effect=fake_serve),
            concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool,
        ):
            th = threading.Thread(
                target=mod._accept_loop, args=(FakeSrv(), pool, app, stop, 2), daemon=True
            )
            th.start()
            self.assertTrue(entered.wait(timeout=2.0))
            self.assertFalse(third_accepted.wait(timeout=0.15))
            self.assertEqual(accept_calls, 2)
            release.set()
            self.assertTrue(third_accepted.wait(timeout=2.0))
            th.join(timeout=2.0)
            self.assertFalse(th.is_alive())
        self.assertEqual(
            sockopts,
            [
                (socket.SOL_SOCKET, socket.SO_SNDBUF, 65536),
                (socket.SOL_SOCKET, socket.SO_SNDBUF, 65536),
            ],
        )

        # On OSError from accept(), slot is released and the loop rests via time.sleep (not stop_event.wait).
        orig_backoff = mod.ACCEPT_ERROR_BACKOFF
        mod.ACCEPT_ERROR_BACKOFF = 0.05
        err_calls = 0
        stop2 = threading.Event()
        sleep_args: list[float] = []

        class ErrSrv:
            def accept(self):
                nonlocal err_calls
                err_calls += 1
                if err_calls >= 3:
                    stop2.set()
                raise OSError(_errno.EMFILE, "too many open files")

        try:
            with (
                mock.patch.object(stop2, "wait", side_effect=AssertionError("stop_event.wait must not be called")),
                mock.patch.object(mod.time, "sleep", side_effect=sleep_args.append),
                concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool,
            ):
                mod._accept_loop(ErrSrv(), pool, app, stop2, 1)
            self.assertEqual(err_calls, 3)
            self.assertEqual(sleep_args, [0.05, 0.05])
        finally:
            mod.ACCEPT_ERROR_BACKOFF = orig_backoff

    # spec: specs/ap/observatory-page.md#R4
    def test_accept_loop_releases_slot_once_when_submit_fails_after_queueing(self) -> None:
        mod = _load_page_module()
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )

        for mode in ("raise_only", "queued_then_worker_runs", "worker_runs_before_raise"):
            with self.subTest(mode=mode):
                stop = threading.Event()
                close_count = 0
                serve_count = 0
                pending: list[tuple] = []
                accepted = 0

                class DummyConn:
                    def setsockopt(self, *_args) -> None:
                        pass

                    def close(self) -> None:
                        nonlocal close_count
                        close_count += 1

                class OneConnSrv:
                    def accept(self):
                        nonlocal accepted
                        accepted += 1
                        if accepted == 1:
                            return (DummyConn(), None)
                        stop.set()
                        raise socket.timeout()

                class FakePool:
                    def submit(self, fn, *args):
                        if mode == "queued_then_worker_runs":
                            pending.append((fn, args))
                        elif mode == "worker_runs_before_raise":
                            fn(*args)
                        raise RuntimeError("synthetic submit failure")

                def fake_serve(c) -> None:
                    nonlocal serve_count
                    serve_count += 1
                    c.close()

                with mock.patch.object(app, "serve_connection", side_effect=fake_serve):
                    # max_concurrent=1 with BoundedSemaphore: a double release raises ValueError,
                    # and a missing release would hang the loop after the first connection.
                    mod._accept_loop(OneConnSrv(), FakePool(), app, stop, 1)  # type: ignore[arg-type]
                    for fn, args in pending:
                        fn(*args)

                self.assertEqual(accepted, 2)
                self.assertEqual(close_count, 1)
                self.assertEqual(serve_count, 1 if mode == "worker_runs_before_raise" else 0)

    # spec: specs/ap/observatory-page.md#R4
    # spec: specs/ap/observatory-page.md#R15
    def test_unexpected_exception_returns_500_empty_and_logs_internal(self) -> None:
        mod = _load_page_module()
        secret_msg = "synthetic-boom-secret-text"
        req = (
            f"GET / HTTP/1.1\r\nHost: localhost\r\n"
            f"Tailscale-User-Login: {FAKE_LOGIN}\r\n"
            f"X-Forwarded-For: {FAKE_ALLOW_FROM}\r\n\r\n"
        ).encode("latin-1")

        # Post-peer exception -> 500 with empty body and one "internal" log line without exception text.
        a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        log_buf = io.StringIO()
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(log_buf),
        )
        try:
            with (
                mock.patch.object(app, "peer_allowed", return_value=True),
                mock.patch.object(app, "handle_request", side_effect=RuntimeError(secret_msg)),
            ):
                th = threading.Thread(target=app.serve_connection, args=(a,), daemon=True)
                th.start()
                b.settimeout(2.0)
                b.sendall(req)
                chunks: list[bytes] = []
                while True:
                    data = b.recv(65536)
                    if not data:
                        break
                    chunks.append(data)
                th.join(timeout=2.0)
                self.assertFalse(th.is_alive())
            st, hdrs, body = _parse_http_response(b"".join(chunks))
            self.assertEqual((st, body), (500, b""))
            self.assertEqual(hdrs.get("content-length"), "0")
            self.assertEqual(hdrs.get("cache-control"), "no-store")
            self.fx.assert_sec_headers(hdrs, self)
            lines = [ln for ln in log_buf.getvalue().splitlines() if ln.strip()]
            self.assertEqual(len(lines), 1)
            self.assertEqual(json.loads(lines[0]).get("code"), "internal")
            self.assertNotIn(secret_msg, log_buf.getvalue())
        finally:
            b.close()

        # Pre-peer exception -> zero bytes (R2) and one "internal" log line without exception text.
        a2, b2 = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        log_buf2 = io.StringIO()
        app2 = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(log_buf2),
        )
        try:
            with mock.patch.object(app2, "peer_allowed", side_effect=RuntimeError(secret_msg)):
                th2 = threading.Thread(target=app2.serve_connection, args=(a2,), daemon=True)
                th2.start()
                b2.settimeout(2.0)
                raw = b2.recv(65536)
                th2.join(timeout=2.0)
                self.assertFalse(th2.is_alive())
            self.assertEqual(raw, b"")
            lines2 = [ln for ln in log_buf2.getvalue().splitlines() if ln.strip()]
            self.assertEqual(len(lines2), 1)
            self.assertEqual(json.loads(lines2[0]).get("code"), "internal")
            self.assertNotIn(secret_msg, log_buf2.getvalue())
        finally:
            b2.close()

    # spec: specs/ap/observatory-page.md#R7
    def test_r7_rejects_nan_and_infinity_and_preserves_copy(self) -> None:
        good_rec = {"v": "observatory-record/v2", "made_at": _iso_offset(-5), "waits": [{"id": "q-1"}]}
        self.fx.set_record(good_rec)
        self.fx.start()

        # First GET populates the saved copy.
        st, hdrs, body = _http_req(self.fx.sock_path, "/record.json")
        self.assertEqual((st, hdrs.get("x-observatory")), (200, "fresh"))
        copy_path = self.fx.state_dir / "record-copy.json"
        saved_copy = copy_path.read_bytes()
        self.assertEqual(json.loads(saved_copy), good_rec)

        # Record with NaN / Infinity / -Infinity falls back to copy and leaves copy unchanged.
        for idx, token in enumerate(("NaN", "Infinity", "-Infinity")):
            with self.subTest(record_token=token):
                self.fx.record_path.write_text(
                    f'{{"v":"observatory-record/v2","made_at":"{_iso_offset(-1)}","n":{token},"waits":[]}}',
                    encoding="utf-8",
                )
                if idx == 0:
                    # Before any start, HEAD reports failed (not fresh) for the fallback copy.
                    h_st, h_hdrs, h_body = _http_req(self.fx.sock_path, "/record.json", method="HEAD")
                    self.assertEqual((h_st, h_body), (200, b""))
                    self.assertEqual(h_hdrs.get("cache-control"), "no-store")
                    self.assertEqual(h_hdrs.get("x-observatory"), "failed")
                st, hdrs, body = _http_req(self.fx.sock_path, "/record.json")
                self.assertEqual(st, 200)
                self.assertEqual(hdrs.get("cache-control"), "no-store")
                if idx == 0:
                    self.assertEqual(hdrs.get("x-observatory"), "writing")
                else:
                    self.assertIn(hdrs.get("x-observatory"), ("writing", "failed"))
                self.assertEqual(body, saved_copy)
                self.assertEqual(copy_path.read_bytes(), saved_copy)

        # release.json with NaN / Infinity falls back to copy.
        self.fx.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(-1), "waits": []})
        for token in ("NaN", "Infinity"):
            with self.subTest(release_token=token):
                (self.fx.rel_v1 / "release.json").write_text(
                    f'{{"forms":["observatory-record/v2"],"n":{token}}}', encoding="utf-8"
                )
                st, hdrs, body = _http_req(self.fx.sock_path, "/record.json")
                self.assertEqual(st, 200)
                self.assertEqual(hdrs.get("cache-control"), "no-store")
                self.assertEqual(body, saved_copy)
                self.assertEqual(copy_path.read_bytes(), saved_copy)

        # Record copy with NaN / Infinity is rejected -> 503 when record is unreadable.
        (self.fx.rel_v1 / "release.json").write_text(
            json.dumps({"forms": ["observatory-record/v2"]}), encoding="utf-8"
        )
        self.fx.record_path.unlink()
        for token in ("NaN", "Infinity"):
            with self.subTest(copy_token=token):
                copy_path.write_text(
                    f'{{"v":"observatory-record/v2","made_at":"{_iso_offset(-1)}","n":{token},"waits":[]}}',
                    encoding="utf-8",
                )
                st, hdrs, body = _http_req(self.fx.sock_path, "/record.json")
                self.assertEqual((st, body), (503, b""))
                self.assertEqual(hdrs.get("cache-control"), "no-store")

    # spec: specs/ap/observatory-page.md#R7
    def test_r7_concurrent_copy_keeps_newer_record(self) -> None:
        import hashlib

        mod = _load_page_module()
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        raw_old = json.dumps(
            {"v": "observatory-record/v2", "made_at": _iso_offset(-20), "waits": [], "seq": 1}
        ).encode("utf-8")
        raw_new = json.dumps(
            {"v": "observatory-record/v2", "made_at": _iso_offset(-5), "waits": [], "seq": 2}
        ).encode("utf-8")
        self.fx.record_path.write_bytes(raw_old)

        t1_in_write = threading.Event()
        t2_done = threading.Event()
        orig_write_atomic = mod.write_atomic
        other_lock_held: list[str] = []

        def slow_write_atomic(path: str, payload: bytes, mode: int = 0o600, *, create_dir: bool = True) -> None:
            for name, lk in (("_lock", app._lock), ("_systemctl_lock", app._systemctl_lock)):
                if lk.acquire(blocking=False):
                    lk.release()
                else:
                    other_lock_held.append(name)
            if payload == raw_old:
                t1_in_write.set()
                t2_done.wait(timeout=0.4)
            orig_write_atomic(path, payload, mode=mode, create_dir=create_dir)

        results: dict[str, tuple[bytes | None, dict[str, object] | None, bool]] = {}

        def run_t1() -> None:
            results["t1"] = app.resolve_record()

        def run_t2() -> None:
            try:
                results["t2"] = app.resolve_record()
            finally:
                t2_done.set()

        with mock.patch.object(mod, "write_atomic", side_effect=slow_write_atomic):
            t1 = threading.Thread(target=run_t1)
            t1.start()
            self.assertTrue(t1_in_write.wait(timeout=2.0))
            self.fx.record_path.write_bytes(raw_new)
            t2 = threading.Thread(target=run_t2)
            t2.start()
            t1.join(timeout=3.0)
            t2.join(timeout=3.0)
            self.assertFalse(t1.is_alive())
            self.assertFalse(t2.is_alive())

        copy_path = self.fx.state_dir / "record-copy.json"
        self.assertEqual(other_lock_held, [])
        self.assertEqual(copy_path.read_bytes(), raw_new)
        self.assertEqual(app._copy_digest, hashlib.sha256(raw_new).hexdigest())

    # spec: specs/ap/observatory-page.md#R8
    def test_r8_deep_entry_near_recursion_limit_keeps_good_entry(self) -> None:
        (self.fx.words_dir / "q-ok.json").write_text(
            json.dumps({"id": "q-ok", "title": "Good"}), encoding="utf-8"
        )
        self.fx.set_record(
            {
                "v": "observatory-record/v2",
                "made_at": _iso_offset(-5),
                "waits": [{"id": "q-ok"}, {"id": "q-deep"}],
            }
        )
        self.fx.start()
        limit = sys.getrecursionlimit()
        for depth in range(max(1, limit - 40), limit + 5):
            with self.subTest(depth=depth):
                payload = '{"id":"q-deep","a":' + ("[" * depth) + ("]" * depth) + "}"
                (self.fx.words_dir / "q-deep.json").write_text(payload, encoding="utf-8")
                st, hdrs, body = _http_req(self.fx.sock_path, "/waits.json")
                self.assertEqual(st, 200)
                self.assertEqual(hdrs.get("cache-control"), "no-store")
                data = json.loads(body.decode("utf-8"))
                self.assertIn("q-ok", data["waits"])

    # spec: specs/ap/observatory-page.md#R9
    # spec: specs/ap/observatory-page.md#R10
    def test_r9_r10_made_at_bounds_with_fixed_now(self) -> None:
        mod = _load_page_module()
        fixed_now = dt.datetime(2026, 12, 27, 8, 0, 0, tzinfo=dt.timezone.utc)

        class FixedDateTime(dt.datetime):
            @classmethod
            def now(cls, tz=None):
                return fixed_now if tz is None else fixed_now.astimezone(tz)

        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        req_hdrs = [("tailscale-user-login", FAKE_LOGIN), ("x-forwarded-for", FAKE_ALLOW_FROM)]
        # (offset_seconds, exp_fresh, exp_stale, exp_head_obs, exp_get_obs, exp_starts)
        cases = (
            (-120, True, False, "fresh", "fresh", 0),
            (-121, False, True, "old", "writing", 1),
            (5, True, False, "fresh", "fresh", 0),
            (6, False, True, "old", "writing", 1),
        )
        for offset, exp_fresh, exp_stale, exp_head_obs, exp_get_obs, exp_starts in cases:
            with self.subTest(offset=offset):
                made_at = (fixed_now + dt.timedelta(seconds=offset)).strftime("%Y-%m-%dT%H:%M:%SZ")
                rec = {"v": "observatory-record/v2", "made_at": made_at, "waits": []}
                self.assertEqual(app._record_is_fresh(rec, False, fixed_now), exp_fresh)
                self.assertEqual(app._record_is_stale(rec, fixed_now), exp_stale)
                self.fx.set_record(rec)
                app._last_show_mono = None
                app._last_start_mono = None
                app._last_start_failed = False
                start_calls = 0

                def fake_run(argv, **_kwargs):
                    nonlocal start_calls
                    if argv[1] == "show":
                        return subprocess.CompletedProcess(
                            argv,
                            0,
                            stdout=(
                                b"ActiveState=inactive\nResult=success\n"
                                b"ConditionResult=yes\nConditionTimestampMonotonic=0\n"
                            ),
                        )
                    if argv[1] == "start":
                        start_calls += 1
                        return subprocess.CompletedProcess(argv, 0)
                    raise AssertionError(f"unexpected argv: {argv}")

                with (
                    mock.patch.object(mod.dt, "datetime", FixedDateTime),
                    mock.patch.object(mod.subprocess, "run", side_effect=fake_run),
                    mock.patch.object(mod, "SHOW_CACHE_TTL", 0.0),
                ):
                    head, body = app.handle_request("HEAD", "/record.json", req_hdrs)
                    st, hdrs, _ = _parse_http_response(head + body)
                    self.assertEqual((st, hdrs.get("x-observatory")), (200, exp_head_obs))
                    self.assertEqual(start_calls, 0)
                    head, body = app.handle_request("GET", "/record.json", req_hdrs)
                    st, hdrs, _ = _parse_http_response(head + body)
                    self.assertEqual((st, hdrs.get("x-observatory")), (200, exp_get_obs))
                    self.assertEqual(start_calls, exp_starts)

    # spec: specs/ap/observatory-page.md#R10
    def test_r10_freshness_checked_after_show(self) -> None:
        mod = _load_page_module()
        base = dt.datetime(2026, 12, 27, 8, 0, 0, tzinfo=dt.timezone.utc)
        clock = [base + dt.timedelta(seconds=118)]

        class MovingDateTime(dt.datetime):
            @classmethod
            def now(cls, tz=None):
                return clock[0] if tz is None else clock[0].astimezone(tz)

        rec = {
            "v": "observatory-record/v2",
            "made_at": base.strftime("%Y-%m-%dT%H:%M:%SZ"),
            "waits": [],
        }
        self.fx.set_record(rec)
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        start_calls = 0

        def fake_run(argv, **_kwargs):
            nonlocal start_calls
            if argv[1] == "show":
                clock[0] = base + dt.timedelta(seconds=123)
                return subprocess.CompletedProcess(
                    argv,
                    0,
                    stdout=(
                        b"ActiveState=inactive\nResult=success\n"
                        b"ConditionResult=yes\nConditionTimestampMonotonic=0\n"
                    ),
                )
            if argv[1] == "start":
                start_calls += 1
                return subprocess.CompletedProcess(argv, 0)
            raise AssertionError(f"unexpected argv: {argv}")

        req_hdrs = [("tailscale-user-login", FAKE_LOGIN), ("x-forwarded-for", FAKE_ALLOW_FROM)]
        with (
            mock.patch.object(mod.dt, "datetime", MovingDateTime),
            mock.patch.object(mod.subprocess, "run", side_effect=fake_run),
            mock.patch.object(mod, "SHOW_CACHE_TTL", 0.0),
        ):
            head, body = app.handle_request("GET", "/record.json", req_hdrs)
            st, hdrs, _ = _parse_http_response(head + body)
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("x-observatory"), "old")
        self.assertEqual(start_calls, 0)

    # spec: specs/ap/observatory-page.md#R10
    def test_r10_no_record_no_copy_resting_success_is_503_failed(self) -> None:
        mod = _load_page_module()
        self.fx.record_path.unlink()
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        start_calls = 0

        def fake_run(argv, **_kwargs):
            nonlocal start_calls
            if argv[1] == "show":
                return subprocess.CompletedProcess(
                    argv,
                    0,
                    stdout=(
                        b"ActiveState=inactive\nResult=success\n"
                        b"ConditionResult=yes\nConditionTimestampMonotonic=0\n"
                    ),
                )
            if argv[1] == "start":
                start_calls += 1
                return subprocess.CompletedProcess(argv, 0)
            raise AssertionError(f"unexpected argv: {argv}")

        req_hdrs = [("tailscale-user-login", FAKE_LOGIN), ("x-forwarded-for", FAKE_ALLOW_FROM)]
        with (
            mock.patch.object(mod.subprocess, "run", side_effect=fake_run),
            mock.patch.object(mod, "SHOW_CACHE_TTL", 0.0),
        ):
            head, body = app.handle_request("HEAD", "/record.json", req_hdrs)
            st, hdrs, resp_body = _parse_http_response(head + body)
        self.assertEqual((st, resp_body), (503, b""))
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        self.assertEqual(hdrs.get("x-observatory"), "failed")
        self.assertEqual(start_calls, 0)

    # spec: specs/ap/observatory-page.md#R10
    def test_r10_never_started_cond_no_with_failed_start_is_failed_not_resting(self) -> None:
        mod = _load_page_module()
        self.fx.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(-300), "waits": []})
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        req_hdrs = [("tailscale-user-login", FAKE_LOGIN), ("x-forwarded-for", FAKE_ALLOW_FROM)]
        for ts_val, exp_obs in (
            ("0", "failed"),
            ("000", "failed"),
            ("", "failed"),
            ("-1", "failed"),
            ("abc", "failed"),
            ("123456", "resting"),
        ):
            with self.subTest(cond_ts_mono=ts_val):
                app._last_show_mono = None
                app._last_start_mono = None
                app._last_start_failed = False

                def fake_run(argv, **_kwargs):
                    if argv[1] == "show":
                        out = (
                            f"ActiveState=inactive\nResult=success\n"
                            f"ConditionResult=no\nConditionTimestampMonotonic={ts_val}\n"
                        ).encode("utf-8")
                        return subprocess.CompletedProcess(argv, 0, stdout=out)
                    if argv[1] == "start":
                        return subprocess.CompletedProcess(argv, 1)
                    raise AssertionError(f"unexpected argv: {argv}")

                with (
                    mock.patch.object(mod.subprocess, "run", side_effect=fake_run),
                    mock.patch.object(mod, "SHOW_CACHE_TTL", 0.0),
                ):
                    head, body = app.handle_request("GET", "/record.json", req_hdrs)
                    st, hdrs, _ = _parse_http_response(head + body)
                    self.assertEqual((st, hdrs.get("x-observatory")), (200, exp_obs))

    # spec: specs/ap/observatory-page.md#R9
    # spec: specs/ap/observatory-page.md#R10
    def test_r9_made_at_overflow_counts_as_no_time(self) -> None:
        mod = _load_page_module()
        self.assertIsNone(mod.parse_ts("0001-01-01T00:00:00+14:00"))
        self.assertIsNone(mod.parse_ts("9999-12-31T23:59:59-14:00"))

        rec = {"v": "observatory-record/v2", "made_at": "0001-01-01T00:00:00+14:00", "waits": []}
        self.fx.set_record(rec)
        self.fx.start()

        # HEAD gives the record as old (never fresh) without starting the service.
        st, hdrs, body = _http_req(self.fx.sock_path, "/record.json", method="HEAD")
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("x-observatory"), "old")
        self.assertEqual([c for c in self.fx.ctl_calls() if c[0] == "start"], [])

        # GET gives the record and starts ap-observatory-record.service per R9.
        st, hdrs, body = _http_req(self.fx.sock_path, "/record.json", method="GET")
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("x-observatory"), "writing")
        self.assertEqual(json.loads(body), rec)
        self.assertEqual(
            [c for c in self.fx.ctl_calls() if c[0] == "start"],
            [["start", "--no-block", "ap-observatory-record.service"]],
        )

    # spec: specs/ap/observatory-page.md#R4
    def test_head_and_body_sent_apart_no_body_copy(self) -> None:
        mod = _load_page_module()
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        payload = b"P" * 4096
        head, body = app._make_response(200, body=payload, headers=[("Content-Type", "image/png")])
        self.assertIs(body, payload)
        self.assertNotIn(b"PPPP", head)

        h_head, h_body = app._make_response(200, body=payload, is_head=True)
        self.assertEqual(h_body, b"")
        self.assertIn(b"Content-Length: 4096\r\n", h_head)

        sent_chunks: list[bytes] = []

        class RecordingConn:
            def settimeout(self, _t: float) -> None:
                pass

            def send(self, view) -> int:
                b = bytes(view)
                sent_chunks.append(b)
                return len(b)

        app._send_response(RecordingConn(), head, body)  # type: ignore[arg-type]
        self.assertEqual(sent_chunks[0], head)
        self.assertEqual(b"".join(sent_chunks[1:]), payload)

    # spec: specs/ap/observatory-page.md#R4
    def test_slow_reader_2mb_succeeds_and_stalled_reader_closes(self) -> None:
        mod = _load_page_module()
        big_size = 2 * 1024 * 1024
        big_data = bytes((i % 251) for i in range(big_size))
        (self.fx.rel_v1 / "site" / "big.png").write_bytes(big_data)

        def _shrink_pair() -> tuple[socket.socket, socket.socket]:
            a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
            for sock in (a, b):
                sock.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 4096)
                sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
            return a, b

        req = (
            f"GET /big.png HTTP/1.1\r\nHost: localhost\r\n"
            f"Tailscale-User-Login: {FAKE_LOGIN}\r\n"
            f"X-Forwarded-For: {FAKE_ALLOW_FROM}\r\n\r\n"
        ).encode("latin-1")

        # Slow reader: reads 2 MB over > 12 seconds without any pause >= 10 seconds -> completes.
        a, b = _shrink_pair()
        log_buf = io.StringIO()
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(log_buf),
        )
        b.settimeout(15.0)
        th = threading.Thread(target=app.serve_connection, args=(a,), daemon=True)
        th.start()
        try:
            b.sendall(req)
            head_buf = bytearray()
            while b"\r\n\r\n" not in head_buf:
                chunk = b.recv(4096)
                if not chunk:
                    raise AssertionError("connection closed before headers")
                head_buf.extend(chunk)
            sep = head_buf.find(b"\r\n\r\n")
            st, hdrs, first_body = _parse_http_response(bytes(head_buf[: sep + 4]) + bytes(head_buf[sep + 4 :]))
            self.assertEqual(st, 200)
            self.assertEqual(int(hdrs["content-length"]), big_size)

            body_buf = bytearray(first_body)
            t0 = time.monotonic()
            target_seconds = 12.4
            while len(body_buf) < big_size:
                chunk = b.recv(16384)
                if not chunk:
                    raise AssertionError(f"closed early at {len(body_buf)} / {big_size}")
                body_buf.extend(chunk)
                target_at = t0 + target_seconds * (len(body_buf) / big_size)
                wait = target_at - time.monotonic()
                if wait > 0:
                    time.sleep(min(0.2, wait))
            elapsed = time.monotonic() - t0
            th.join(timeout=2.0)
            self.assertFalse(th.is_alive())
            self.assertGreater(elapsed, 12.0)
            self.assertEqual(bytes(body_buf), big_data)
            self.assertNotIn('"timeout"', log_buf.getvalue())
        finally:
            b.close()

        # Stalled reader (patched SOCKET_TIMEOUT): stops reading and is closed.
        orig_timeout = mod.SOCKET_TIMEOUT
        mod.SOCKET_TIMEOUT = 0.25
        a2, b2 = _shrink_pair()
        log_buf2 = io.StringIO()
        app2 = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(log_buf2),
        )
        try:
            b2.settimeout(2.0)
            t0 = time.monotonic()
            th2 = threading.Thread(target=app2.serve_connection, args=(a2,), daemon=True)
            th2.start()
            b2.sendall(req)
            first = b2.recv(128)
            self.assertTrue(first.startswith(b"HTTP/1.1 200 OK"))
            # Stop reading until server times out and closes its end.
            th2.join(timeout=2.0)
            elapsed2 = time.monotonic() - t0
            self.assertFalse(th2.is_alive())
            self.assertLess(elapsed2, 1.5)
            self.assertIn('"timeout"', log_buf2.getvalue())
            # Drain buffered bytes and confirm EOF (peer closed).
            saw_eof = False
            for _ in range(1000):
                try:
                    data = b2.recv(65536)
                except (ConnectionResetError, BrokenPipeError):
                    saw_eof = True
                    break
                if not data:
                    saw_eof = True
                    break
            self.assertTrue(saw_eof)
        finally:
            mod.SOCKET_TIMEOUT = orig_timeout
            b2.close()

    # spec: specs/ap/observatory-page.md#R8
    def test_waits_json_drops_unreadable_and_non_utf8_entries(self) -> None:
        self.fx.set_record(
            {
                "v": "observatory-record/v2",
                "made_at": _iso_offset(-5),
                "waits": [
                    {"id": "q-ok"},
                    {"id": "q-surrogate"},
                    {"id": "q-broken"},
                    {"id": "q-nan"},
                    {"id": "q-oversized"},
                ],
            }
        )
        (self.fx.words_dir / "q-ok.json").write_text(json.dumps({"id": "q-ok", "title": "Good"}), encoding="utf-8")
        (self.fx.words_dir / "q-surrogate.json").write_text(
            '{"id":"q-surrogate","title":"bad \\ud800"}', encoding="utf-8"
        )
        (self.fx.words_dir / "q-broken.json").write_text("{not-json", encoding="utf-8")
        (self.fx.words_dir / "q-nan.json").write_text('{"id":"q-nan","title":"ok","n":NaN}', encoding="utf-8")
        (self.fx.words_dir / "q-oversized.json").write_bytes(b"{" + b" " * 65536 + b"}")

        self.fx.start()
        st, hdrs, body = _http_req(self.fx.sock_path, "/waits.json")
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("cache-control"), "no-store")
        data = json.loads(body.decode("utf-8"))
        self.assertEqual(list(data["waits"].keys()), ["q-ok"])

    # spec: specs/ap/observatory-page.md#R9
    def test_unreadable_record_with_fresh_copy_still_starts_service(self) -> None:
        fresh_rec = {"v": "observatory-record/v2", "made_at": _iso_offset(-5), "waits": []}
        self.fx.set_record(fresh_rec)
        self.fx.start()

        # Populate copy while record is valid and fresh -> no start yet.
        st, hdrs, _ = _http_req(self.fx.sock_path, "/record.json")
        self.assertEqual(st, 200)
        self.assertEqual(hdrs.get("x-observatory"), "fresh")
        self.assertEqual([c for c in self.fx.ctl_calls() if c[0] == "start"], [])

        # Break the record file while the saved copy is still fresh (<= 120s).
        self.fx.record_path.unlink()
        st, hdrs, body = _http_req(self.fx.sock_path, "/record.json")
        self.assertEqual(st, 200)
        self.assertEqual(json.loads(body), fresh_rec)
        self.assertEqual(hdrs.get("x-observatory"), "writing")
        starts = [c for c in self.fx.ctl_calls() if c[0] == "start"]
        self.assertEqual(starts, [["start", "--no-block", "ap-observatory-record.service"]])

    # spec: specs/ap/observatory-page.md#R10
    def test_12_parallel_gets_run_systemctl_show_once(self) -> None:
        mod = _load_page_module()
        self.fx.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(-300), "waits": []})
        app = mod.ObservatoryPageApp(
            release=str(self.fx.release_link),
            record=str(self.fx.record_path),
            state=str(self.fx.state_dir),
            words=str(self.fx.words_dir),
            allow=str(self.fx.allow_path),
            peer_exe=sys.executable,
            logger=mod.RateLogger(io.StringIO()),
        )
        show_calls = 0
        start_calls = 0
        cnt_lock = threading.Lock()
        barrier = threading.Barrier(12)
        results: list[tuple[bytes, bytes]] = []
        res_lock = threading.Lock()

        def fake_run(argv, **_kwargs):
            nonlocal show_calls, start_calls
            if argv[1] == "show":
                with cnt_lock:
                    show_calls += 1
                time.sleep(0.15)
                return subprocess.CompletedProcess(
                    argv, 0, stdout=b"ActiveState=inactive\nResult=success\nConditionResult=yes\nConditionTimestampMonotonic=0\n"
                )
            if argv[1] == "start":
                with cnt_lock:
                    start_calls += 1
                return subprocess.CompletedProcess(argv, 0)
            raise AssertionError(f"unexpected argv: {argv}")

        def worker() -> None:
            barrier.wait(timeout=3.0)
            resp = app.handle_request(
                "GET",
                "/record.json",
                [("tailscale-user-login", FAKE_LOGIN), ("x-forwarded-for", FAKE_ALLOW_FROM)],
            )
            with res_lock:
                results.append(resp)

        with mock.patch.object(mod.subprocess, "run", side_effect=fake_run):
            threads = [threading.Thread(target=worker) for _ in range(12)]
            for t in threads:
                t.start()
            for t in threads:
                t.join(timeout=5.0)
                self.assertFalse(t.is_alive())

        self.assertEqual(show_calls, 1)
        self.assertEqual(start_calls, 1)
        self.assertEqual(len(results), 12)
        for head, _body in results:
            self.assertIn(b"HTTP/1.1 200 OK\r\n", head)
            self.assertIn(b"X-Observatory: writing\r\n", head)


class ObservatoryWordsCliTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="obs-words-test.")
        self.root = Path(self.tmp.name)
        self.fs_root = self.root / "host"
        self.roster_dir = self.fs_root / "var/lib/agent-platform/private/pupil-terms"
        self.roster_dir.mkdir(parents=True, exist_ok=True)
        self.words_dir = self.root / "words"
        self.addCleanup(self.tmp.cleanup)

        # Synthetic first roster and second roster
        self.roster_path = self.roster_dir / "roster.json"
        self.roster2_path = self.roster_dir / "roster-studio.json"
        self.roster_path.write_text(
            json.dumps([{"student_name": "AlphaPupil", "student_id": "id-998877"}, {"student_name": "\uac00\uc0c1\ud559\uc0dd"}]),
            encoding="utf-8",
        )
        self.roster2_path.write_text(
            json.dumps([{"student_name": "BetaSecond"}]),
            encoding="utf-8",
        )
        self.env = {
            "PATH": "/usr/bin:/bin",
            "AP_OBSERVATORY_ROOT": str(self.fs_root),
            "TZ": "UTC",
        }

    def _valid_word(self, **over: object) -> dict[str, object]:
        obj: dict[str, object] = {
            "id": "q-wait-1",
            "title": "Decision needed on rollout",
            "short": "Rollout",
            "what": "Choose whether to keep the staging flag on.",
            "silent": "Flag stays off until confirmed.",
            "answers": [
                {
                    "label": "Keep off",
                    "paste": "Keep the flag off for now.",
                    "then": "No change is applied.",
                }
            ],
        }
        obj.update(over)
        return obj

    def _run_words(self, args: list[str], stdin_text: str = "") -> tuple[int, dict[str, object], str]:
        res = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "words", *args],
            input=stdin_text,
            capture_output=True,
            text=True,
            env=self.env,
            timeout=10,
        )
        lines = res.stdout.splitlines()
        self.assertEqual(len(lines), 1, f"expected one JSON line, got stdout={res.stdout!r} stderr={res.stderr!r}")
        self.assertNotIn("Traceback", res.stderr)
        return res.returncode, json.loads(lines[0]), res.stdout

    # spec: specs/ap/observatory-page.md#R12
    def test_words_put_list_drop_roundtrip_and_modes(self) -> None:
        payload = self._valid_word(
            happened="Seen once.",
            why="Check needed.",
            how="Run probe.",
            holds="No hold.",
            mark="urgent",
            to="lead-core-1",
            link="https://example.invalid/doc",
        )
        rc, out, _ = self._run_words(["put", "--words", str(self.words_dir)], json.dumps(payload))
        self.assertEqual(rc, 0, out)
        self.assertEqual(out["ok"], True)
        self.assertEqual(out["id"], "q-wait-1")

        target = self.words_dir / "q-wait-1.json"
        self.assertEqual(stat.S_IMODE(os.lstat(self.words_dir).st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(os.lstat(target).st_mode), 0o600)
        stored = json.loads(target.read_text(encoding="utf-8"))
        self.assertIn("at", stored)

        # Link without answers is allowed
        rc, out, _ = self._run_words(
            ["put", "--words", str(self.words_dir)],
            json.dumps(self._valid_word(id="q-link-only", answers=[], link="https://example.invalid/page")),
        )
        self.assertEqual(rc, 0, out)

        rc, out, _ = self._run_words(["list", "--words", str(self.words_dir)])
        self.assertEqual(rc, 0)
        ids = [item["id"] for item in out["words"]]  # type: ignore[index]
        self.assertEqual(ids, ["q-link-only", "q-wait-1"])

        rc, out, _ = self._run_words(["drop", "q-wait-1", "--words", str(self.words_dir)])
        self.assertEqual(rc, 0)
        self.assertFalse(target.exists())

        # Dropping missing exits 1 and never echoes the caller's id
        missing_id = "q-missing-caller-text"
        rc, out, raw_out = self._run_words(["drop", missing_id, "--words", str(self.words_dir)])
        self.assertEqual(rc, 1)
        self.assertEqual(out, {"ok": False, "code": "not_found"})
        self.assertNotIn(missing_id, raw_out)

        # Link of exactly 2,000 characters is accepted
        link_prefix = "https://example.invalid/"
        link_2000 = link_prefix + ("a" * (2000 - len(link_prefix)))
        self.assertEqual(len(link_2000), 2000)
        rc, out, _ = self._run_words(
            ["put", "--words", str(self.words_dir)],
            json.dumps(self._valid_word(id="q-link-2000", answers=[], link=link_2000)),
        )
        self.assertEqual(rc, 0, out)

    # spec: specs/ap/observatory-page.md#R12
    def test_words_put_r12_refusals_write_nothing(self) -> None:
        bad_cases: list[tuple[str, dict[str, object], str, str | None]] = [
            ("bad_id", self._valid_word(id="../bad"), "id", "../bad"),
            ("extra_key", self._valid_word(secret_extra="nope"), "$", "secret_extra"),
            ("missing_title", {k: v for k, v in self._valid_word().items() if k != "title"}, "title", None),
            ("empty_short", self._valid_word(short="   "), "short", None),
            ("long_title", self._valid_word(title="x" * 121), "title", None),
            ("long_short", self._valid_word(short="x" * 41), "short", None),
            ("long_what", self._valid_word(what="x" * 1201), "what", None),
            ("ctrl_char", self._valid_word(what="line1\nline2"), "what", None),
            ("surrogate_what", self._valid_word(what="bad \ud800 text"), "what", "\ud800"),
            ("surrogate_link", self._valid_word(link="https://example.invalid/\ud800"), "link", "\ud800"),
            ("surrogate_key", {**self._valid_word(), "\ud800key": "v"}, "$", "key"),
            (
                "surrogate_answer",
                self._valid_word(answers=[{"label": "a", "paste": "p\ud800", "then": "c"}]),
                "answers[0].paste",
                "\ud800",
            ),
            ("bad_to", self._valid_word(to="not-a-lead"), "to", None),
            ("bad_link", self._valid_word(link="http://example.invalid/x"), "link", None),
            (
                "long_link",
                self._valid_word(link="https://example.invalid/" + ("a" * (2001 - len("https://example.invalid/")))),
                "link",
                "a" * 100,
            ),
            ("space_link", self._valid_word(link="https://example.invalid/a b"), "link", "a b"),
            ("trail_space_link", self._valid_word(link="https://example.invalid/a "), "link", "a "),
            ("tab_link", self._valid_word(link="https://example.invalid/a\tb"), "link", "a\tb"),
            ("nbsp_link", self._valid_word(link="https://example.invalid/a\u00a0b"), "link", "\u00a0"),
            ("fw_space_link", self._valid_word(link="https://example.invalid/a\u3000b"), "link", "\u3000"),
            ("no_answers_no_link", self._valid_word(answers=[]), "answers", None),
            (
                "four_answers",
                self._valid_word(answers=[{"label": "a", "paste": "b", "then": "c"}] * 4),
                "answers",
                None,
            ),
            (
                "answer_extra_key",
                self._valid_word(answers=[{"label": "a", "paste": "b", "then": "c", "secret_ans": "1"}]),
                "answers[0]",
                "secret_ans",
            ),
        ]
        for label, obj, exp_field, forbid in bad_cases:
            with self.subTest(label=label):
                rc, out, raw_out = self._run_words(
                    ["put", "--words", str(self.words_dir)],
                    json.dumps(obj, ensure_ascii=True),
                )
                self.assertEqual(rc, 1)
                self.assertEqual(out, {"ok": False, "code": "invalid_words", "field": exp_field})
                if forbid is not None:
                    self.assertNotIn(forbid, raw_out)
        self.assertFalse(self.words_dir.exists())

    # spec: specs/ap/observatory-page.md#R12
    def test_words_put_recursion_error_refused_as_invalid_words(self) -> None:
        # Depth 2000 exceeds Python's default recursion limit (1000) while staying well under 256 KiB.
        for label, payload in (
            ("deep_object", ('{"a":' * 2000) + "{}" + ("}" * 2000)),
            ("deep_array", ("[" * 2000) + ("]" * 2000)),
        ):
            with self.subTest(label=label):
                rc, out, _ = self._run_words(["put", "--words", str(self.words_dir)], payload)
                self.assertEqual(rc, 1)
                self.assertEqual(out, {"ok": False, "code": "invalid_words", "field": "$"})
        self.assertFalse(self.words_dir.exists())

    # spec: specs/ap/observatory-page.md#R12
    def test_words_dir_created_0700_and_unsafe_existing_dir_refused_without_chmod(self) -> None:
        # Absent directory is created 0700.
        absent_dir = self.root / "new-words"
        self.assertFalse(absent_dir.exists())
        rc, out, _ = self._run_words(["put", "--words", str(absent_dir)], json.dumps(self._valid_word()))
        self.assertEqual(rc, 0, out)
        self.assertEqual(stat.S_IMODE(os.lstat(absent_dir).st_mode), 0o700)

        # Existing directory with group or other rights is refused words_unsafe for put/list/drop,
        # keeping its mode and contents unchanged.
        for mode in (0o750, 0o705, 0o710, 0o701, 0o755):
            with self.subTest(mode=oct(mode)):
                unsafe_dir = self.root / f"unsafe-{mode:o}"
                unsafe_dir.mkdir()
                existing = unsafe_dir / "q-existing.json"
                existing.write_text(json.dumps({"id": "q-existing", "at": "2026-12-01T00:00:00Z"}), encoding="utf-8")
                os.chmod(existing, 0o600)
                os.chmod(unsafe_dir, mode)

                rc, out, _ = self._run_words(
                    ["put", "--words", str(unsafe_dir)],
                    json.dumps(self._valid_word(id="q-new")),
                )
                self.assertEqual((rc, out), (1, {"ok": False, "code": "words_unsafe"}))
                self.assertEqual(stat.S_IMODE(os.lstat(unsafe_dir).st_mode), mode)
                self.assertFalse((unsafe_dir / "q-new.json").exists())

                rc, out, _ = self._run_words(["list", "--words", str(unsafe_dir)])
                self.assertEqual((rc, out), (1, {"ok": False, "code": "words_unsafe"}))
                self.assertEqual(stat.S_IMODE(os.lstat(unsafe_dir).st_mode), mode)

                rc, out, _ = self._run_words(["drop", "q-existing", "--words", str(unsafe_dir)])
                self.assertEqual((rc, out), (1, {"ok": False, "code": "words_unsafe"}))
                self.assertEqual(stat.S_IMODE(os.lstat(unsafe_dir).st_mode), mode)
                self.assertTrue(existing.exists())

        # Existing 0700 directory owned by another user is refused words_unsafe for put/list/drop,
        # without calling chmod or modifying contents.
        foreign_dir = self.root / "foreign-words"
        foreign_dir.mkdir()
        existing = foreign_dir / "q-existing.json"
        existing.write_text(json.dumps({"id": "q-existing", "at": "2026-12-01T00:00:00Z"}), encoding="utf-8")
        os.chmod(existing, 0o600)
        os.chmod(foreign_dir, 0o700)

        mod = _load_page_module()
        fake_uid = os.geteuid() + 1
        old_root = os.environ.get("AP_OBSERVATORY_ROOT")
        os.environ["AP_OBSERVATORY_ROOT"] = str(self.fs_root)
        try:
            with (
                mock.patch.object(mod.os, "geteuid", return_value=fake_uid),
                mock.patch.object(mod.os, "chmod", side_effect=AssertionError("chmod must not be called")),
            ):
                fake_stdin = io.TextIOWrapper(
                    io.BytesIO(json.dumps(self._valid_word(id="q-new")).encode("utf-8")),
                    encoding="utf-8",
                )
                buf = io.StringIO()
                with mock.patch.object(mod.sys, "stdin", fake_stdin), mock.patch.object(mod.sys, "stdout", buf):
                    rc = mod.cmd_words_put(str(foreign_dir))
                self.assertEqual((rc, json.loads(buf.getvalue())), (1, {"ok": False, "code": "words_unsafe"}))
                self.assertFalse((foreign_dir / "q-new.json").exists())

                buf = io.StringIO()
                with mock.patch.object(mod.sys, "stdout", buf):
                    rc = mod.cmd_words_list(str(foreign_dir))
                self.assertEqual((rc, json.loads(buf.getvalue())), (1, {"ok": False, "code": "words_unsafe"}))

                buf = io.StringIO()
                with mock.patch.object(mod.sys, "stdout", buf):
                    rc = mod.cmd_words_drop("q-existing", str(foreign_dir))
                self.assertEqual((rc, json.loads(buf.getvalue())), (1, {"ok": False, "code": "words_unsafe"}))
                self.assertTrue(existing.exists())
        finally:
            if old_root is None:
                os.environ.pop("AP_OBSERVATORY_ROOT", None)
            else:
                os.environ["AP_OBSERVATORY_ROOT"] = old_root
        self.assertEqual(stat.S_IMODE(os.lstat(foreign_dir).st_mode), 0o700)

        # Symlink (to a valid 0700 dir or dangling) or regular file in place of --words -> words_unsafe
        real_dir = self.root / "real-words"
        real_dir.mkdir()
        os.chmod(real_dir, 0o700)
        (real_dir / "q-existing.json").write_text(
            json.dumps({"id": "q-existing", "at": "2026-12-01T00:00:00Z"}), encoding="utf-8"
        )
        link_dir = self.root / "link-words"
        os.symlink(str(real_dir), str(link_dir))
        dangling_link = self.root / "dangling-words"
        os.symlink(str(self.root / "no-such-dir"), str(dangling_link))
        file_words = self.root / "file-words"
        file_words.write_text("not-a-dir\n", encoding="utf-8")
        for label, bad_path in (
            ("symlink_dir", link_dir),
            ("dangling_symlink", dangling_link),
            ("regular_file", file_words),
        ):
            with self.subTest(bad_words_path=label):
                rc, out, _ = self._run_words(
                    ["put", "--words", str(bad_path)], json.dumps(self._valid_word(id="q-new"))
                )
                self.assertEqual((rc, out), (1, {"ok": False, "code": "words_unsafe"}))
                rc, out, _ = self._run_words(["drop", "q-existing", "--words", str(bad_path)])
                self.assertEqual((rc, out), (1, {"ok": False, "code": "words_unsafe"}))
                rc, out, _ = self._run_words(["list", "--words", str(bad_path)])
                self.assertEqual((rc, out), (1, {"ok": False, "code": "words_unsafe"}))
        self.assertFalse((real_dir / "q-new.json").exists())
        self.assertTrue((real_dir / "q-existing.json").exists())

    # spec: specs/ap/observatory-page.md#R12
    def test_words_dir_trailing_slash_and_dot_on_symlink_and_real_dir(self) -> None:
        real_dir = self.root / "real-words-slash"
        real_dir.mkdir(mode=0o700)
        os.chmod(real_dir, 0o700)
        existing = real_dir / "q-existing.json"
        existing.write_text(
            json.dumps({"id": "q-existing", "at": "2026-12-01T00:00:00Z"}), encoding="utf-8"
        )
        os.chmod(existing, 0o600)
        link_dir = self.root / "link-words-slash"
        os.symlink(str(real_dir), str(link_dir))
        dangling_link = self.root / "dangling-words-slash"
        os.symlink(str(self.root / "no-such-dir-slash"), str(dangling_link))

        # Symlink given with trailing "/", "/." or "//" -> words_unsafe for put, drop and list.
        for label, base in (("symlink_dir", link_dir), ("dangling_symlink", dangling_link)):
            for suffix in ("/", "/.", "//"):
                bad_path = f"{base}{suffix}"
                with self.subTest(kind=label, suffix=suffix):
                    rc, out, _ = self._run_words(
                        ["put", "--words", bad_path], json.dumps(self._valid_word(id="q-new"))
                    )
                    self.assertEqual((rc, out), (1, {"ok": False, "code": "words_unsafe"}))
                    rc, out, _ = self._run_words(["drop", "q-existing", "--words", bad_path])
                    self.assertEqual((rc, out), (1, {"ok": False, "code": "words_unsafe"}))
                    rc, out, _ = self._run_words(["list", "--words", bad_path])
                    self.assertEqual((rc, out), (1, {"ok": False, "code": "words_unsafe"}))
        self.assertFalse((real_dir / "q-new.json").exists())
        self.assertTrue(existing.exists())

        # Real 0700 directory given with trailing slash works for put, list and drop.
        real_with_slash = f"{real_dir}/"
        rc, out, _ = self._run_words(
            ["put", "--words", real_with_slash], json.dumps(self._valid_word(id="q-slash-ok"))
        )
        self.assertEqual(rc, 0, out)
        self.assertTrue((real_dir / "q-slash-ok.json").exists())

        rc, out, _ = self._run_words(["list", "--words", real_with_slash])
        self.assertEqual(rc, 0, out)
        ids = [item["id"] for item in out["words"]]  # type: ignore[index]
        self.assertEqual(ids, ["q-existing", "q-slash-ok"])

        rc, out, _ = self._run_words(["drop", "q-slash-ok", "--words", real_with_slash])
        self.assertEqual((rc, out), (0, {"ok": True, "id": "q-slash-ok"}))
        self.assertFalse((real_dir / "q-slash-ok.json").exists())

    # spec: specs/ap/observatory-page.md#R12
    def test_words_dir_empty_and_link_dotdot(self) -> None:
        mod = _load_page_module()
        self.assertEqual(mod._trim_words_dir(""), "")
        self.assertEqual(mod._trim_words_dir("/"), "/")
        self.assertEqual(mod._trim_words_dir("///"), "/")
        self.assertEqual(mod._trim_words_dir("/."), "/")
        self.assertEqual(mod._trim_words_dir("/a/b/./"), "/a/b")
        self.assertEqual(mod._trim_words_dir("link/../words/"), "link/../words")
        self.assertEqual(mod._trim_words_dir("a/./b"), "a/./b")

        # Empty --words in a private 0700 working directory holding package.json -> words_unsafe, touches nothing.
        priv_cwd = self.root / "priv-cwd"
        priv_cwd.mkdir(mode=0o700)
        os.chmod(priv_cwd, 0o700)
        pkg = priv_cwd / "package.json"
        pkg.write_text('{"name":"demo"}\n', encoding="utf-8")
        cwd_entry = priv_cwd / "q-cwd.json"
        cwd_entry.write_text(json.dumps({"id": "q-cwd", "at": "2026-12-01T00:00:00Z"}), encoding="utf-8")
        for sub_args, stdin_text in (
            (["put", "--words", ""], json.dumps(self._valid_word(id="q-new"))),
            (["drop", "q-cwd", "--words", ""], ""),
            (["list", "--words", ""], ""),
        ):
            with self.subTest(empty_words_cmd=sub_args[0]):
                res = subprocess.run(
                    [sys.executable, "-I", "-B", str(SCRIPT), "words", *sub_args],
                    input=stdin_text,
                    capture_output=True,
                    text=True,
                    env=self.env,
                    cwd=str(priv_cwd),
                    timeout=10,
                )
                lines = res.stdout.splitlines()
                self.assertEqual(len(lines), 1)
                self.assertEqual((res.returncode, json.loads(lines[0])), (1, {"ok": False, "code": "words_unsafe"}))
        self.assertEqual(pkg.read_text(encoding="utf-8"), '{"name":"demo"}\n')
        self.assertTrue(cwd_entry.exists())
        self.assertFalse((priv_cwd / "q-new.json").exists())

        # "<link>/../words" names the directory that the system means, not what os.path.normpath gives.
        target_parent = self.root / "target-parent"
        target_dir = target_parent / "target"
        real_words = target_parent / "words"
        other_dir = self.root / "other"
        wrong_words = other_dir / "words"
        for d in (target_dir, real_words, other_dir, wrong_words):
            d.mkdir(parents=True, mode=0o700)
            os.chmod(d, 0o700)
        (real_words / "q-real.json").write_text(
            json.dumps({"id": "q-real", "at": "2026-12-01T00:00:00Z"}), encoding="utf-8"
        )
        (wrong_words / "q-wrong.json").write_text(
            json.dumps({"id": "q-wrong", "at": "2026-12-01T00:00:00Z"}), encoding="utf-8"
        )
        link = other_dir / "link"
        os.symlink(str(target_dir), str(link))
        link_dotdot_words = f"{link}/../words"

        rc, out, _ = self._run_words(["list", "--words", link_dotdot_words])
        self.assertEqual(rc, 0, out)
        self.assertEqual([item["id"] for item in out["words"]], ["q-real"])  # type: ignore[index]

        rc, out, _ = self._run_words(
            ["put", "--words", link_dotdot_words],
            json.dumps(self._valid_word(id="q-added")),
        )
        self.assertEqual(rc, 0, out)
        self.assertTrue((real_words / "q-added.json").exists())
        self.assertFalse((wrong_words / "q-added.json").exists())

        rc, out, _ = self._run_words(["drop", "q-added", "--words", link_dotdot_words])
        self.assertEqual((rc, out), (0, {"ok": True, "id": "q-added"}))
        self.assertFalse((real_words / "q-added.json").exists())
        self.assertTrue((wrong_words / "q-wrong.json").exists())

    # spec: specs/ap/observatory-page.md#R12
    def test_words_list_at_requires_time_and_handles_surrogate_at(self) -> None:
        self.words_dir.mkdir(mode=0o700)
        os.chmod(self.words_dir, 0o700)
        (self.words_dir / "q-valid-z.json").write_text(
            json.dumps({"id": "q-valid-z", "at": "2026-12-01T00:00:00Z"}), encoding="utf-8"
        )
        (self.words_dir / "q-valid-off.json").write_text(
            json.dumps({"id": "q-valid-off", "at": "2026-12-01T09:00:00+09:00"}), encoding="utf-8"
        )
        (self.words_dir / "q-lower-tz.json").write_text(
            json.dumps({"id": "q-lower-tz", "at": "2026-12-01t00:00:00z"}), encoding="utf-8"
        )
        (self.words_dir / "q-frac.json").write_text(
            json.dumps({"id": "q-frac", "at": "2026-12-01T00:00:00.000Z"}), encoding="utf-8"
        )
        (self.words_dir / "q-trail-nl.json").write_text(
            json.dumps({"id": "q-trail-nl", "at": "2026-12-01T00:00:00Z\n"}), encoding="utf-8"
        )
        (self.words_dir / "q-bad-cal.json").write_text(
            json.dumps({"id": "q-bad-cal", "at": "2026-02-30T00:00:00Z"}), encoding="utf-8"
        )
        (self.words_dir / "q-bad-str.json").write_text(
            json.dumps({"id": "q-bad-str", "at": "not-a-time"}), encoding="utf-8"
        )
        (self.words_dir / "q-naive.json").write_text(
            json.dumps({"id": "q-naive", "at": "2026-12-01T00:00:00"}), encoding="utf-8"
        )
        (self.words_dir / "q-int.json").write_text(
            json.dumps({"id": "q-int", "at": 12345}), encoding="utf-8"
        )
        (self.words_dir / "q-surrogate-at.json").write_text(
            '{"id":"q-surrogate-at","at":"\\ud800"}', encoding="utf-8"
        )
        (self.words_dir / "q-surrogate-sep.json").write_text(
            '{"id":"q-surrogate-sep","at":"2026-12-01\\ud80000:00:00Z"}', encoding="utf-8"
        )
        (self.words_dir / "q-broken.json").write_text("{not-json", encoding="utf-8")
        (self.words_dir / "q-array.json").write_text("[1,2]", encoding="utf-8")
        (self.words_dir / "q-dup.json").write_text(
            '{"id":"q-dup","at":"2026-12-01T00:00:00Z","at":"2026-12-01T00:00:00Z"}', encoding="utf-8"
        )
        (self.words_dir / "q-bad-utf8.json").write_bytes(b"\xff\xfe")
        (self.words_dir / "q-oversized.json").write_bytes(b"{" + b" " * 65536 + b"}")
        os.symlink(str(self.words_dir / "q-valid-z.json"), str(self.words_dir / "q-symlink.json"))
        rc, out, _ = self._run_words(["list", "--words", str(self.words_dir)])
        self.assertEqual(rc, 0, out)
        by_id = {item["id"]: item["at"] for item in out["words"]}  # type: ignore[index]
        self.assertEqual(
            by_id,
            {
                "q-array": None,
                "q-bad-cal": None,
                "q-bad-str": None,
                "q-bad-utf8": None,
                "q-broken": None,
                "q-dup": None,
                "q-frac": None,
                "q-int": None,
                "q-lower-tz": None,
                "q-naive": None,
                "q-oversized": None,
                "q-surrogate-at": None,
                "q-surrogate-sep": None,
                "q-trail-nl": None,
                "q-valid-off": None,
                "q-valid-z": "2026-12-01T00:00:00Z",
            },
        )
        # An unreadable regular file (PermissionError) is also listed with null (works even as root).
        mod = _load_page_module()
        (self.words_dir / "q-perm.json").write_text(
            json.dumps({"id": "q-perm", "at": "2026-12-01T00:00:00Z"}), encoding="utf-8"
        )
        orig_read = mod.read_regular_nofollow

        def deny_perm(path: str, max_bytes: int, *, private_uid: int | None = None) -> bytes:
            if os.path.basename(path) == "q-perm.json":
                raise PermissionError(13, "denied")
            return orig_read(path, max_bytes, private_uid=private_uid)

        buf = io.StringIO()
        with (
            mock.patch.object(mod, "read_regular_nofollow", side_effect=deny_perm),
            mock.patch.object(mod.sys, "stdout", buf),
        ):
            rc = mod.cmd_words_list(str(self.words_dir))
        self.assertEqual(rc, 0)
        by_id_perm = {item["id"]: item["at"] for item in json.loads(buf.getvalue())["words"]}
        self.assertIn("q-perm", by_id_perm)
        self.assertIsNone(by_id_perm["q-perm"])

    # spec: specs/ap/observatory-page.md#R13
    def test_words_put_r13_refusals_never_repeat_found_text(self) -> None:
        # Construct synthetic secrets and numbers dynamically so static scanners do not flag test literals.
        fake_gh = "ghp_" + ("Ab12" * 9)
        fake_sk = "sk-" + ("z9" * 18)
        fake_pem = "-----BEGIN " + "RSA PRIVATE KEY-----"
        fake_ts = "tskey-" + ("a1" * 12)
        fake_assigned = "api_key=" + ("a1b2" * 9)
        fake_jwt = "eyJ" + ("a" * 14) + ".eyJ" + ("b" * 14) + ".sig"
        fake_bearer = "Bearer " + "syn-" + ("b1" * 10)
        fake_mobile = "-".join(("010", "0000", "0000"))
        # _RRN_RE requires [1-4] as the 7th digit after the hyphen, so 000000-1000000 is the nearest synthetic form.
        fake_rrn = "-".join(("000000", "1000000"))
        money_krw_sign = "1,200\uc6d0"
        money_30manwon = "30\ub9cc\uc6d0"
        money_30man_won = "30\ub9cc \uc6d0"
        money_5cheonwon = "5\ucc9c\uc6d0"
        money_1eok_won = "1\uc5b5 \uc6d0"
        money_3man_5cheonwon = "3\ub9cc 5\ucc9c\uc6d0"
        money_1eok_2000man_won = "1\uc5b5 2,000\ub9cc \uc6d0"
        money_won_symbol = "\u20a9 5000"
        money_fullwidth_won_symbol = "\uffe6 5000"
        money_fullwidth_won_tight = "\uffe65000"
        money_unit_sip_won = "\uc2ed\uc6d0"
        money_unit_baek_won = "\ubc31\uc6d0"
        money_unit_cheon_won = "\ucc9c\uc6d0"
        money_unit_man_won = "\ub9cc\uc6d0"
        money_unit_eok_won = "\uc5b5\uc6d0"
        money_unit_jo_won = "\uc870\uc6d0"

        bad_cases: list[tuple[str, str, str, str]] = [
            ("first_roster_name", "what", "Contact AlphaPupil today.", "AlphaPupil"),
            ("first_roster_id", "silent", "Ref id-998877 here.", "id-998877"),
            ("second_roster_plain", "what", "Ask BetaSecond later.", "BetaSecond"),
            ("cred_gh", "what", f"tok {fake_gh}", fake_gh),
            ("cred_sk", "what", f"key {fake_sk}", fake_sk),
            ("cred_pem", "what", fake_pem, fake_pem),
            ("cred_ts", "what", f"key {fake_ts}", fake_ts),
            ("cred_assigned", "what", fake_assigned, fake_assigned),
            ("cred_jwt", "what", fake_jwt, fake_jwt),
            ("cred_bearer", "what", f"auth {fake_bearer}", fake_bearer),
            ("person_mobile", "what", f"call {fake_mobile} ok", fake_mobile),
            ("person_rrn", "what", f"id {fake_rrn} ok", fake_rrn),
            ("money_korean_unit", "what", f"cost {money_krw_sign}", money_krw_sign),
            ("money_30manwon", "what", f"cost {money_30manwon}", money_30manwon),
            ("money_30man_won", "what", f"cost {money_30man_won}", money_30man_won),
            ("money_5cheonwon", "what", f"cost {money_5cheonwon}", money_5cheonwon),
            ("money_1eok_won", "what", f"cost {money_1eok_won}", money_1eok_won),
            ("money_3man_5cheonwon", "what", f"cost {money_3man_5cheonwon}", money_3man_5cheonwon),
            ("money_1eok_2000man_won", "what", f"cost {money_1eok_2000man_won}", money_1eok_2000man_won),
            ("money_unit_sip_won", "what", f"cost {money_unit_sip_won}", money_unit_sip_won),
            ("money_unit_baek_won", "what", f"cost {money_unit_baek_won}", money_unit_baek_won),
            ("money_unit_cheon_won", "what", f"cost {money_unit_cheon_won}", money_unit_cheon_won),
            ("money_unit_man_won", "what", f"cost {money_unit_man_won}", money_unit_man_won),
            ("money_unit_eok_won", "what", f"cost {money_unit_eok_won}", money_unit_eok_won),
            ("money_unit_jo_won", "what", f"cost {money_unit_jo_won}", money_unit_jo_won),
            ("money_krw", "what", "cost 5000 KRW", "5000 KRW"),
            ("money_krw_prefix", "what", "cost KRW 5000", "KRW 5000"),
            ("money_krw_prefix_tight", "what", "cost KRW5000", "KRW5000"),
            ("money_krw_prefix_lower", "what", "cost krw 1,200.50", "krw 1,200.50"),
            ("money_won_sym", "what", f"cost {money_won_symbol}", money_won_symbol),
            ("money_fullwidth_won_sym", "what", f"cost {money_fullwidth_won_symbol}", money_fullwidth_won_symbol),
            ("money_fullwidth_won_tight", "what", f"cost {money_fullwidth_won_tight}", money_fullwidth_won_tight),
            ("money_usd", "what", "cost $12.50", "$12.50"),
            ("addr_email", "what", "mail owner@example.com now", "owner@example.com"),
            ("addr_ipv4", "what", "host 192.0.2.10 here", "192.0.2.10"),
            ("addr_ipv4_period", "what", "host 192.0.2.10.", "192.0.2.10"),
            ("addr_ipv4_comma", "what", "host 192.0.2.10, next", "192.0.2.10"),
            ("addr_ipv4_end", "what", "host 192.0.2.10", "192.0.2.10"),
        ]
        # Exercise one CLI subprocess per refusal code and all variants via the real module scanner.
        cli_labels = {
            "first_roster_name",
            "cred_gh",
            "cred_bearer",
            "person_mobile",
            "person_rrn",
            "money_korean_unit",
            "money_unit_man_won",
            "money_krw_prefix",
            "money_fullwidth_won_sym",
            "addr_email",
            "addr_ipv4_period",
        }
        mod = _load_page_module()
        old_root = os.environ.get("AP_OBSERVATORY_ROOT")
        os.environ["AP_OBSERVATORY_ROOT"] = str(self.fs_root)
        try:
            for label, field, text, needle in bad_cases:
                with self.subTest(label=label):
                    exp_code = (
                        "pupil_term"
                        if label.startswith(("first_roster", "second_roster"))
                        else "credential"
                        if label.startswith("cred_")
                        else "person_number"
                        if label.startswith("person_")
                        else "money"
                        if label.startswith("money_")
                        else "address"
                    )
                    if label in cli_labels:
                        rc, out, raw_out = self._run_words(
                            ["put", "--words", str(self.words_dir)],
                            json.dumps(self._valid_word(**{field: text})),
                        )
                    else:
                        scan_err = mod.scan_word_texts([(field, text)])
                        self.assertIsNotNone(scan_err)
                        assert scan_err is not None
                        out = {"ok": False, "code": scan_err[0], "field": scan_err[1]}
                        raw_out = json.dumps(out)
                        rc = 1
                    self.assertEqual(rc, 1)
                    self.assertEqual(out.get("code"), exp_code)
                    self.assertEqual(out.get("field"), field)
                    self.assertNotIn(needle, raw_out)
            # 1,200 digits and spaces must finish quickly without backtracking
            digits_and_spaces = "1 " * 600
            t0 = time.monotonic()
            self.assertIsNone(mod.scan_word_texts([("what", digits_and_spaces)]))
            self.assertLess(time.monotonic() - t0, 1.0)
        finally:
            if old_root is None:
                os.environ.pop("AP_OBSERVATORY_ROOT", None)
            else:
                os.environ["AP_OBSERVATORY_ROOT"] = old_root
        self.assertFalse(self.words_dir.exists())

        # Second roster term preceded directly by a Hangul syllable (U+AC00) is NOT a hit (ap-pupil-terms rule)
        rc, out, _ = self._run_words(
            ["put", "--words", str(self.words_dir)],
            json.dumps(self._valid_word(id="q-hangul-prefix", what="prefix \uac00BetaSecond ok")),
        )
        self.assertEqual(rc, 0, out)

        # A third roster file beside them is read by the same rule, and a broken one refuses.
        third = self.roster_dir / "roster-lms.json"
        third.write_text(json.dumps([{"student_name": "GammaThird"}]), encoding="utf-8")
        for what, code in (("prefix \uac00GammaThird ok", None), ("Ask GammaThird later.", "pupil_term")):
            rc, out, _ = self._run_words(
                ["put", "--words", str(self.words_dir)], json.dumps(self._valid_word(id="q-third", what=what))
            )
            self.assertEqual((rc, out.get("code")), (1 if code else 0, code))
        third.write_text("{broken", encoding="utf-8")
        rc, out, _ = self._run_words(["put", "--words", str(self.words_dir)], json.dumps(self._valid_word()))
        self.assertEqual((rc, out.get("code")), (1, "roster_unreadable"))
        third.unlink()

        # Standalone Korean won character without a leading number and a version like 1.2.3 are allowed
        rc, out, _ = self._run_words(
            ["put", "--words", str(self.words_dir)],
            json.dumps(self._valid_word(id="q-won-word-ver", what="\uc6d0\uc778 1. \uc6d0\uc778 version 1.2.3 ok")),
        )
        self.assertEqual(rc, 0, out)

        # Ordinary Korean words ending in the won syllable (staff, academy, support) are allowed
        rc, out, _ = self._run_words(
            ["put", "--words", str(self.words_dir)],
            json.dumps(self._valid_word(id="q-ordinary-won-words", what="\uc9c1\uc6d0 \ud559\uc6d0 \uc9c0\uc6d0 ok")),
        )
        self.assertEqual(rc, 0, out)

        # 1,200 digits and spaces also accepted through the CLI
        rc, out, _ = self._run_words(
            ["put", "--words", str(self.words_dir)],
            json.dumps(self._valid_word(id="q-digits-spaces", what="1 " * 600)),
        )
        self.assertEqual(rc, 0, out)

    # spec: specs/ap/observatory-page.md#R13
    def test_words_put_r13_ipv4_after_dots_and_five_part_version(self) -> None:
        mod = _load_page_module()
        old_root = os.environ.get("AP_OBSERVATORY_ROOT")
        os.environ["AP_OBSERVATORY_ROOT"] = str(self.fs_root)
        try:
            for text in ("from...100.101.102.103", "timeout.100.101.102.103"):
                with self.subTest(refused=text):
                    err = mod.scan_word_texts([("what", text)])
                    self.assertEqual(err, ("address", "what"))
                    self.assertNotIn("100.101.102.103", json.dumps(err))
            self.assertIsNone(mod.scan_word_texts([("what", "version 1.2.3.4.5 ok")]))
        finally:
            if old_root is None:
                os.environ.pop("AP_OBSERVATORY_ROOT", None)
            else:
                os.environ["AP_OBSERVATORY_ROOT"] = old_root

    # spec: specs/ap/observatory-page.md#R13
    def test_words_put_r13_plus82_money_variants_and_nfc(self) -> None:
        mod = _load_page_module()
        old_root = os.environ.get("AP_OBSERVATORY_ROOT")
        os.environ["AP_OBSERVATORY_ROOT"] = str(self.fs_root)
        try:
            nfd_pupil = unicodedata.normalize("NFD", "\uac00\uc0c1\ud559\uc0dd")
            nfd_manwon = unicodedata.normalize("NFD", "\ub9cc\uc6d0")
            nfd_man_won = unicodedata.normalize("NFD", "\ub9cc \uc6d0")
            encoded_pupil = urllib.parse.quote("\uac00\uc0c1\ud559\uc0dd")
            encoded_nfd_pupil = urllib.parse.quote(nfd_pupil)
            encoded_fw_won = urllib.parse.quote("\uff15\uff10\uff10\uff10\uc6d0")
            plus82_a = "+82 10-" + "0000-0000"
            plus82_b = "+82-10-" + "0000-0000"
            plus82_c = "+8210" + "00000000"
            plus82_d = "+82 010-" + "0000-0000"
            plus82_e = "+82 (0)10-" + "0000-0000"
            plus82_f = "(+82) 10-" + "0000-0000"
            plus82_g = "(+82)-10-" + "0000-0000"
            plus82_h = "(+82)10-" + "0000-0000"
            plus82_i = "(+82) 010-" + "0000-0000"
            plus82_j = "(+82) (0)10-" + "0000-0000"

            refusals = (
                ("nfd_pupil", "what", f"Ask {nfd_pupil} now.", "pupil_term", nfd_pupil),
                (
                    "link_encoded_pupil",
                    "link",
                    f"https://example.invalid/doc/{encoded_pupil}",
                    "pupil_term",
                    encoded_pupil,
                ),
                (
                    "link_encoded_nfd_pupil",
                    "link",
                    f"https://example.invalid/doc/{encoded_nfd_pupil}",
                    "pupil_term",
                    encoded_nfd_pupil,
                ),
                (
                    "link_encoded_fullwidth_won",
                    "link",
                    f"https://example.invalid/item/{encoded_fw_won}",
                    "money",
                    encoded_fw_won,
                ),
                ("plus82_space", "what", f"Call {plus82_a}.", "person_number", plus82_a),
                ("plus82_dash", "what", f"Call {plus82_b}.", "person_number", plus82_b),
                ("plus82_compact", "what", f"Call {plus82_c}.", "person_number", plus82_c),
                ("plus82_zero", "what", f"Call {plus82_d}.", "person_number", plus82_d),
                ("plus82_paren_zero", "what", f"Call {plus82_e}.", "person_number", plus82_e),
                ("plus82_bracket_space", "what", f"Call {plus82_f}.", "person_number", plus82_f),
                ("plus82_bracket_dash", "what", f"Call {plus82_g}.", "person_number", plus82_g),
                ("plus82_bracket_compact", "what", f"Call {plus82_h}.", "person_number", plus82_h),
                ("plus82_bracket_zero", "what", f"Call {plus82_i}.", "person_number", plus82_i),
                ("plus82_bracket_paren_zero", "what", f"Call {plus82_j}.", "person_number", plus82_j),
                ("unit_space_sip", "what", "\uc2ed \uc6d0", "money", "\uc2ed \uc6d0"),
                ("unit_space_baek", "what", "\ubc31 \uc6d0", "money", "\ubc31 \uc6d0"),
                ("unit_space_cheon", "what", "\ucc9c \uc6d0", "money", "\ucc9c \uc6d0"),
                ("unit_space_man", "what", "\ub9cc \uc6d0", "money", "\ub9cc \uc6d0"),
                ("unit_space_eok", "what", "\uc5b5 \uc6d0", "money", "\uc5b5 \uc6d0"),
                ("unit_space_jo", "what", "\uc870 \uc6d0", "money", "\uc870 \uc6d0"),
                ("num_before_won", "what", "cost 100 won.", "money", "100 won"),
                ("num_before_won_tight", "what", "cost 100won", "money", "100won"),
                ("num_before_dollar", "what", "cost 50 dollar", "money", "50 dollar"),
                ("num_before_dollars", "what", "cost 50 dollars", "money", "50 dollars"),
                ("num_before_won_sym", "what", "cost 5000\u20a9", "money", "5000\u20a9"),
                ("num_before_won_sym_sp", "what", "cost 5000 \u20a9", "money", "5000 \u20a9"),
                ("num_before_fw_won_sym", "what", "cost 5000\uffe6", "money", "5000\uffe6"),
                ("num_before_fw_won_sym_sp", "what", "cost 5000 \uffe6", "money", "5000 \uffe6"),
                ("num_before_usd_sym", "what", "cost 12$", "money", "12$"),
                ("num_before_usd_sym_sp", "what", "cost 12 $", "money", "12 $"),
                ("usd_before_num", "what", "cost USD 50", "money", "USD 50"),
                ("usd_before_num_tight", "what", "cost USD50", "money", "USD50"),
                ("usd_lower_before_num", "what", "cost usd 1,200.50", "money", "usd 1,200.50"),
                ("nfd_manwon", "what", f"cost {nfd_manwon}", "money", nfd_manwon),
                ("nfd_man_won", "what", f"cost {nfd_man_won}", "money", nfd_man_won),
                ("nfkc_fullwidth_digits_won", "what", "\uff15\uff10\uff10\uff10\uc6d0", "money", "\uff15\uff10\uff10\uff10\uc6d0"),
                ("nfkc_fullwidth_digits_dollar", "what", "\uff15\uff10 \ub2ec\ub7ec", "money", "\uff15\uff10 \ub2ec\ub7ec"),
                ("money_oman_won", "what", "\uc624\ub9cc \uc6d0", "money", "\uc624\ub9cc \uc6d0"),
                ("money_samsipman_won", "what", "\uc0bc\uc2ed\ub9cc \uc6d0", "money", "\uc0bc\uc2ed\ub9cc \uc6d0"),
                ("money_man_won_exact", "what", "\ub9cc \uc6d0", "money", "\ub9cc \uc6d0"),
                ("money_manwon_exact", "what", "\ub9cc\uc6d0", "money", "\ub9cc\uc6d0"),
                ("money_man_dollar", "what", "\ub9cc \ub2ec\ub7ec", "money", "\ub9cc \ub2ec\ub7ec"),
                ("money_baekman_dollar", "what", "\ubc31\ub9cc \ub2ec\ub7ec", "money", "\ubc31\ub9cc \ub2ec\ub7ec"),
                ("money_baekmanyeo_dollar", "what", "\ubc31\ub9cc\uc5ec \ub2ec\ub7ec", "money", "\ubc31\ub9cc\uc5ec \ub2ec\ub7ec"),
                ("money_30manyeo_won", "what", "30\ub9cc\uc5ec \uc6d0", "money", "30\ub9cc\uc5ec \uc6d0"),
                ("money_30manyeowon", "what", "30\ub9cc\uc5ec\uc6d0", "money", "30\ub9cc\uc5ec\uc6d0"),
                ("money_30man_yeo_won", "what", "30\ub9cc \uc5ec \uc6d0", "money", "30\ub9cc \uc5ec \uc6d0"),
                ("money_manyeowon", "what", "\ub9cc\uc5ec\uc6d0", "money", "\ub9cc\uc5ec\uc6d0"),
                ("money_100yeo_dollar", "what", "100\uc5ec \ub2ec\ub7ec", "money", "100\uc5ec \ub2ec\ub7ec"),
                ("money_100yeodollar", "what", "100\uc5ec\ub2ec\ub7ec", "money", "100\uc5ec\ub2ec\ub7ec"),
                ("money_100yeo_won_en", "what", "100\uc5ec won", "money", "100\uc5ec won"),
                ("money_100yeo_usd", "what", "100\uc5ec USD", "money", "100\uc5ec USD"),
                ("money_30man_won_boda", "what", "30\ub9cc \uc6d0\ubcf4\ub2e4 \ube44\uc309\ub2c8\ub2e4", "money", "30\ub9cc \uc6d0\ubcf4\ub2e4"),
                ("money_50_dollar_boda", "what", "50 \ub2ec\ub7ec\ubcf4\ub2e4 \uc309\ub2c8\ub2e4", "money", "50 \ub2ec\ub7ec\ubcf4\ub2e4"),
                ("money_50_dollar_na_60", "what", "50 \ub2ec\ub7ec\ub098 60 \ub2ec\ub7ec\ub098", "money", "50 \ub2ec\ub7ec\ub098"),
                ("money_5000_wonman", "what", "5000 \uc6d0\ub9cc \ub0a8\uc558\uc2b5\ub2c8\ub2e4.", "money", "5000 \uc6d0\ub9cc"),
                ("money_i_man_won_eul", "what", "\uc774 \ub9cc \uc6d0\uc744", "money", "\uc774 \ub9cc \uc6d0\uc744"),
                ("money_5000_won_imnida", "what", "5,000 \uc6d0\uc785\ub2c8\ub2e4", "money", "5,000 \uc6d0\uc785\ub2c8\ub2e4"),
                ("money_5000won_tight", "what", "5000\uc6d0", "money", "5000\uc6d0"),
                ("money_3man_won", "what", "3\ub9cc \uc6d0", "money", "3\ub9cc \uc6d0"),
                ("money_50_usd_trail", "what", "50 USD", "money", "50 USD"),
                ("money_50usd_tight", "what", "50USD", "money", "50USD"),
                ("money_5man_usd", "what", "5\ub9cc USD", "money", "5\ub9cc USD"),
                ("money_5man_dollar", "what", "5\ub9cc \ub2ec\ub7ec", "money", "5\ub9cc \ub2ec\ub7ec"),
                ("money_5man_dollar_ga", "what", "5\ub9cc \ub2ec\ub7ec\uac00", "money", "5\ub9cc \ub2ec\ub7ec\uac00"),
                ("money_50_dollar_imnida", "what", "50 \ub2ec\ub7ec\uc785\ub2c8\ub2e4", "money", "50 \ub2ec\ub7ec\uc785\ub2c8\ub2e4"),
                ("money_100_won_exact", "what", "100 won", "money", "100 won"),
                ("money_12_dollars_exact", "what", "12 dollars", "money", "12 dollars"),
                ("money_12_dollar_sign", "what", "12$", "money", "12$"),
                ("money_dollar_5", "what", "$5", "money", "$5"),
                ("money_usd_50_exact", "what", "USD 50", "money", "USD 50"),
                ("money_subaek_won", "what", "\uc218\ubc31 \uc6d0", "money", "\uc218\ubc31 \uc6d0"),
                ("money_myeotman_won", "what", "\uba87\ub9cc \uc6d0", "money", "\uba87\ub9cc \uc6d0"),
                ("money_100_won_apostrophe_space", "what", "100 won' value", "money", "100 won"),
                ("money_12_dollars_apostrophe_space", "what", "12 dollars' value", "money", "12 dollars"),
                ("money_no_space_won_hangul", "what", "5000\uc6d0\uaca9", "money", "5000\uc6d0\uaca9"),
                ("money_gujo_won_no_follow", "what", "\uad6c\uc870 \uc6d0", "money", "\uad6c\uc870 \uc6d0"),
                ("money_500k_krw", "what", "500k KRW", "money", "500k KRW"),
                ("money_25k_usd", "what", "25k USD", "money", "25k USD"),
                ("money_dollar_2_4m", "what", "$2.4M", "money", "$2.4M"),
                ("money_12k_won", "what", "12K won", "money", "12K won"),
                ("money_3m_dollars", "what", "3m dollars", "money", "3m dollars"),
                ("money_1_5bn_usd", "what", "1.5bn USD", "money", "1.5bn USD"),
                ("money_500k_krw_tight", "what", "500kKRW", "money", "500kKRW"),
                ("money_12k_won_tight", "what", "12Kwon", "money", "12Kwon"),
                ("money_3m_dollars_tight", "what", "3mdollars", "money", "3mdollars"),
                ("money_1_5bn_won_tight", "what", "1.5bnwon", "money", "1.5bnwon"),
                ("money_dollar_dot_05", "what", "$.05", "money", "$.05"),
                ("money_won_sym_dot_5", "what", "\u20a9.5", "money", "\u20a9.5"),
                ("money_fw_won_sym_dot_5", "what", "\uffe6.5", "money", "\uffe6.5"),
            )
            for label, field, text, exp_code, needle in refusals:
                with self.subTest(label=label):
                    err = mod.scan_word_texts([(field, text)])
                    self.assertEqual(err, (exp_code, field))
                    self.assertNotIn(needle, json.dumps(err))

            # Whole written-out sentences for each won particle behind "5만 원"
            # and the fitting ones behind "50 달러".
            written_particle_sentences = (
                "5\ub9cc \uc6d0\ubcf4\ub2e4 \ube44\uc309\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\ub9c8\ub2e4 \ud655\uc778\ud569\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\ubc16\uc5d0 \uc5c6\uc2b5\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\ucc98\ub7fc \ubcf4\uc785\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\ud558\uace0 \uac19\uc2b5\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\ub098 6\ub9cc \uc6d0\ub098 \uac19\uc2b5\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc744 \ub0c8\uc2b5\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc740 \uc801\ub2f9\ud569\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc774 \ud544\uc694\ud569\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc758 \ucc28\uc774\uc785\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc5d0 \ub9de\ucdc4\uc2b5\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\ub3c4 \ud07d\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\ub9cc \ub0a8\uacbc\uc2b5\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc815\ub3c4\uac00 \ud544\uc694\ud569\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc529 \ub098\ub215\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc9dc\ub9ac\uc785\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc73c\ub85c \uc815\ud588\uc2b5\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc785\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uc774\ub2e4.",
                "5\ub9cc \uc6d0\uae4c\uc9c0 \ub429\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\ubd80\ud130 \uc2dc\uc791\ud569\ub2c8\ub2e4.",
                "5\ub9cc \uc6d0\uacfc \uac19\uc2b5\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ubcf4\ub2e4 \uc309\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ub9c8\ub2e4 \ud655\uc778\ud569\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ubc16\uc5d0 \uc5c6\uc2b5\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ucc98\ub7fc \ubcf4\uc785\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ud558\uace0 \uac19\uc2b5\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ub098 60 \ub2ec\ub7ec\ub098 \uac19\uc2b5\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ub97c \ub0c8\uc2b5\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ub294 \uc801\ub2f9\ud569\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\uac00 \ud544\uc694\ud569\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\uc758 \ucc28\uc774\uc785\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\uc5d0 \ub9de\ucdc4\uc2b5\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ub3c4 \ud07d\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ub9cc \ub0a8\uacbc\uc2b5\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\uc815\ub3c4\uac00 \ud544\uc694\ud569\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\uc529 \ub098\ub215\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\uc9dc\ub9ac\uc785\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ub85c \uc815\ud588\uc2b5\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\uc785\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\uc774\ub2e4.",
                "50 \ub2ec\ub7ec\uae4c\uc9c0 \ub429\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\ubd80\ud130 \uc2dc\uc791\ud569\ub2c8\ub2e4.",
                "50 \ub2ec\ub7ec\uc640 \uac19\uc2b5\ub2c8\ub2e4.",
            )
            for sentence in written_particle_sentences:
                with self.subTest(sentence=sentence):
                    self.assertEqual(mod.scan_word_texts([("what", sentence)]), ("money", "what"))

            # R13: no exception list after a space before won; number words with a unit also match.
            for sentence in (
                "\uc6d4 5\ub9cc \uc6d0\uc778\ub370 \uacb0\uc81c\ud560\uae4c\uc694?",
                "\uc6d4 30\ub9cc \uc6d0\uc778 \uc694\uae08\uc81c",
                "5\ub9cc \uc6d0\uc5b4\uce58 \uc0c0\uc2b5\ub2c8\ub2e4",
                "5\ub9cc \uc6d0\uc0c1\ub2f9\uc758 \uc7a5\ube44",
                "5\ub9cc \uc6d0\uc778\uc9c0 \ud655\uc778",
                "5\ub9cc \uc6d0\uac00\ub7c9",
                "5\ub9cc \uc6d0\ub300 \uc694\uae08",
                "5,000 \uc6d0\uc5b4\uce58",
                "3 \uc6d0\uce59",
                "PR 1201 \uc6d0\uaca9 \ube0c\ub79c\uce58",
                "\uc774 \ud30c\uc77c\uc740 3 \uc6d0\ubcf8\ub300\ub85c",
                # R13: "\uad6c\uc870" (gu-jo: nine + trillion) is Korean number syllables with a unit before "\uc6d0" (won).
                "\uad6c\uc870 \uc6d0\uce59",
            ):
                with self.subTest(refused_sentence=sentence):
                    self.assertEqual(mod.scan_word_texts([("what", sentence)]), ("money", "what"))

            # Allowed non-money words, ordinary Korean sentences, contractions, and shell variables
            for safe in (
                "he won the race",
                "100 wonderful items",
                "no dollar sign here",
                "myusd 10",
                "100mykrw",
                "50 USDx",
                "12 dollar's worth",
                "12 dollar\u2019s worth",
                "echo 5 $_VAR",
                "echo 5 $(cmd)",
                "\uc6d0\uce59 3",
                "PR 1201\uc758 \uc6d0\uaca9 \ube0c\ub79c\uce58",
                "\ube4c\ub4dc\ub294 \ud1b5\uacfc\ud588\uc9c0\ub9cc \uc6d0\uc778\uc740 \uc544\uc9c1 \ubaa8\ub985\ub2c8\ub2e4.",
                "\ud558\uc9c0\ub9cc \uc6d0\ub798 \uadf8\ub807\uc2b5\ub2c8\ub2e4",
                "\uc774 \ud30c\uc77c\ub9cc \uc6d0\ubcf8\ub300\ub85c \ub450\uae30",
                "\ucc38\uc870 \uc6d0\ubcf8",
                "\uc6d0\uc778 2\uac00\uc9c0",
                "Wave 2 won't start until you answer.",
                "PR 1201 won\u2019t merge.",
                "kill -9 $PID",
                "tail -n 50 $LOG",
                "echo 5 ${X}",
                "\uc9c1\uc6d0 \ud559\uc6d0 \uc9c0\uc6d0",
                "\ud558\uc9c0\ub9cc \uc6d0",
                "\ucc38\uc870 \uc6d0",
                "\ud30c\uc77c\ub9cc \uc6d0",
                "3 kbps",
                "5 MB",
                "20 km won",
                "500kb KRW",
                "100kmwon",
                "$.",
                "k USD",
                "bn won",
            ):
                with self.subTest(safe=safe):
                    self.assertIsNone(mod.scan_word_texts([("what", safe)]))

            # Malformed percent escapes in a link must not raise during unquote(..., errors="replace").
            self.assertIsNone(mod.scan_word_texts([("link", "https://example.invalid/%ff%fe/ok")]))

            # Repeated non-matching spans without digits must stay linear time.
            t0 = time.monotonic()
            self.assertFalse(mod.has_money("\ud30c\uc77c\ub9cc \ub2ec\ub7ec " * 200))
            self.assertFalse(mod.has_money("1 " * 600))
            self.assertLess(time.monotonic() - t0, 1.0)
        finally:
            if old_root is None:
                os.environ.pop("AP_OBSERVATORY_ROOT", None)
            else:
                os.environ["AP_OBSERVATORY_ROOT"] = old_root

        # CLI check for NFD/NFKC/unquote hits, +82 hits (including bracketed), USD, and spaced unit (writes nothing)
        nfd_pupil_cli = unicodedata.normalize("NFD", "\uac00\uc0c1\ud559\uc0dd")
        encoded_pupil_cli = urllib.parse.quote("\uac00\uc0c1\ud559\uc0dd")
        plus82_cli = "+82 10-" + "0000-0000"
        plus82_bracket_cli = "(+82) 10-" + "0000-0000"
        for field, text, exp_code in (
            ("what", f"Ask {nfd_pupil_cli}.", "pupil_term"),
            ("link", f"https://example.invalid/doc/{encoded_pupil_cli}", "pupil_term"),
            ("what", f"Call {plus82_cli}.", "person_number"),
            ("what", f"Call {plus82_bracket_cli}.", "person_number"),
            ("what", "cost USD 50", "money"),
            ("what", "cost 50 USD", "money"),
            ("what", "cost \ub9cc \uc6d0", "money"),
            ("what", "cost \uff15\uff10\uff10\uff10\uc6d0", "money"),
            ("what", "30\ub9cc \uc6d0\ubcf4\ub2e4 \ube44\uc309\ub2c8\ub2e4", "money"),
            ("what", "50 \ub2ec\ub7ec\ubcf4\ub2e4 \uc309\ub2c8\ub2e4", "money"),
            ("what", "30\ub9cc\uc5ec \uc6d0", "money"),
            ("what", "500k KRW", "money"),
            ("what", "1.5bn USD", "money"),
            ("what", "$.05", "money"),
            ("what", "\u20a9.5", "money"),
        ):
            rc, out, raw_out = self._run_words(
                ["put", "--words", str(self.words_dir)],
                json.dumps(self._valid_word(**{field: text})),
            )
            self.assertEqual(rc, 1)
            self.assertEqual(out, {"ok": False, "code": exp_code, "field": field})
            self.assertNotIn(text, raw_out)
            self.assertNotIn("\uac00\uc0c1\ud559\uc0dd", raw_out)
        self.assertFalse(self.words_dir.exists())

        # CLI check that ordinary sentences with won/dollar/variables pass
        rc, out, _ = self._run_words(
            ["put", "--words", str(self.words_dir)],
            json.dumps(
                self._valid_word(
                    id="q-ordinary-r13",
                    what="\ube4c\ub4dc\ub294 \ud1b5\uacfc\ud588\uc9c0\ub9cc \uc6d0\uc778\uc740 \uc544\uc9c1 \ubaa8\ub985\ub2c8\ub2e4. Wave 2 won't start. kill -9 $PID",
                )
            ),
        )
        self.assertEqual(rc, 0, out)

    # spec: specs/ap/observatory-page.md#R13
    def test_words_put_r13_roster_term_in_every_text_field_cli(self) -> None:
        field_cases: list[tuple[str, dict[str, object], str]] = [
            ("id", self._valid_word(id="id-998877"), "id-998877"),
            ("title", self._valid_word(title="Check AlphaPupil"), "AlphaPupil"),
            ("short", self._valid_word(short="AlphaPupil"), "AlphaPupil"),
            ("what", self._valid_word(what="About AlphaPupil."), "AlphaPupil"),
            ("silent", self._valid_word(silent="Wait for AlphaPupil."), "AlphaPupil"),
            ("happened", self._valid_word(happened="Saw AlphaPupil."), "AlphaPupil"),
            ("why", self._valid_word(why="Ask AlphaPupil."), "AlphaPupil"),
            ("how", self._valid_word(how="Ping AlphaPupil."), "AlphaPupil"),
            ("holds", self._valid_word(holds="Hold AlphaPupil."), "AlphaPupil"),
            ("mark", self._valid_word(mark="AlphaPupil"), "AlphaPupil"),
            ("to", self._valid_word(to="lead-id-998877"), "id-998877"),
            ("link", self._valid_word(link="https://example.invalid/AlphaPupil"), "AlphaPupil"),
            (
                "answers[0].label",
                self._valid_word(answers=[{"label": "AlphaPupil", "paste": "p", "then": "t"}]),
                "AlphaPupil",
            ),
            (
                "answers[0].paste",
                self._valid_word(answers=[{"label": "l", "paste": "Ask AlphaPupil.", "then": "t"}]),
                "AlphaPupil",
            ),
            (
                "answers[0].then",
                self._valid_word(answers=[{"label": "l", "paste": "p", "then": "Notify AlphaPupil."}]),
                "AlphaPupil",
            ),
        ]
        for field, obj, needle in field_cases:
            with self.subTest(field=field):
                rc, out, raw_out = self._run_words(
                    ["put", "--words", str(self.words_dir)], json.dumps(obj)
                )
                self.assertEqual(rc, 1)
                self.assertEqual(out, {"ok": False, "code": "pupil_term", "field": field})
                self.assertNotIn(needle, raw_out)
        self.assertFalse(self.words_dir.exists())

    # spec: specs/ap/observatory-page.md#R13
    def test_words_put_r13_yeo_unit_dollar_scale_words_and_script_boundary(self) -> None:
        refused = (
            "\uc218\ub9ac\ube44\ub85c 30\uc5ec\ub9cc \uc6d0\uc774 \ub4ed\ub2c8\ub2e4",
            "\uc218\uc2ed\uc5ec\ub9cc \uc6d0",
            "30\uc5ec\ub9cc\uc6d0",
            "\uc608\uc0b0\uc740 \uc624\ubc31\ub9cc\ub2ec\ub7ec\uc785\ub2c8\ub2e4",
            "a budget of 5 million won",
            "3 hundred dollars",
            "2.5 billion KRW",
            "5\ub9cc \uc6d0",
            "\ub9cc \uc6d0",
        )
        for text in refused:
            with self.subTest(refused=text):
                rc, out, raw_out = self._run_words(
                    ["put", "--words", str(self.words_dir)],
                    json.dumps(self._valid_word(what=text)),
                )
                self.assertEqual(rc, 1)
                self.assertEqual(out, {"ok": False, "code": "money", "field": "what"})
                self.assertNotIn(text, raw_out)
        self.assertFalse(self.words_dir.exists())

        allowed = (
            "5 million rows won the race",
            "DB\ub9cc \uc6d0\uc778\uc785\ub2c8\ub2e4",
            "API\ub9cc \uc6d0\uc778\uc774\ub2e4",
            "A\uc870 \uc6d0\uc778 \ubd84\uc11d",
        )
        for idx, text in enumerate(allowed):
            with self.subTest(allowed=text):
                rc, out, _ = self._run_words(
                    ["put", "--words", str(self.words_dir)],
                    json.dumps(self._valid_word(id=f"q-allow-r13-{idx}", what=text)),
                )
                self.assertEqual(rc, 0, out)

    # spec: specs/ap/observatory-page.md#R13
    def test_words_put_r13_yeo_ordinary_word_multi_scale_and_linear_time(self) -> None:
        mod = _load_page_module()
        refused = (
            # Ordinary words ending in "여" before a Korean money word
            "\ucc38\uc5ec \ub9cc \uc6d0",
            "\uc774\uc5d0 \ub300\ud558\uc5ec \ub9cc \uc6d0\uc744 \ub0b8\ub2e4",
            "\ud558\uc5ec \ubc31\ub9cc \uc6d0",
            "\uc218\uc5ec \ub9cc \uc6d0",
            # Approximation "여" still refused
            "30\uc5ec\ub9cc \uc6d0",
            "\uc218\uc2ed\uc5ec\ub9cc \uc6d0",
            "30 \uc5ec \ub9cc \uc6d0",
            "\uc57d \ubc31\uc5ec\ub9cc \uc6d0",
            "\ubc31\ub9cc\uc5ec \ub2ec\ub7ec",
            "5\ub9cc\uc5ec \uc6d0",
            # Multiple scale words behind a number
            "5 hundred thousand dollars",
            "2 hundred million won",
        )
        allowed = (
            # Scale word without currency or without leading number
            "5 thousand rows",
            "thousand dollars",
            # Ordinary Korean sentences still pass
            "DB\ub9cc \uc6d0\uc778\uc785\ub2c8\ub2e4",
            "API\ub9cc \uc6d0\uc778\uc774\ub2e4",
            "\ud558\uc9c0\ub9cc \uc6d0\uc778\uc740 \ub2e4\ub974\ub2e4",
            "\uadf8\uac83\ub9cc \uc6d0\uc778\uc774\ub2e4",
            "\uc774 \uc11c\ubc84\ub9cc \uc6d0\uc778\uc774\ub2e4",
            "\ucc38\uc5ec \uc6d0\uc778",
            "\uc5ec\ub7ec \uc6d0\uc778\uc774 \uc788\ub2e4",
        )
        old_root = os.environ.get("AP_OBSERVATORY_ROOT")
        os.environ["AP_OBSERVATORY_ROOT"] = str(self.fs_root)
        try:
            for text in refused:
                with self.subTest(refused=text):
                    self.assertTrue(mod.has_money(text))
                    err = mod.scan_word_texts([("what", text)])
                    self.assertEqual(err, ("money", "what"))
                    self.assertNotIn(text, json.dumps(err))
            for text in allowed:
                with self.subTest(allowed=text):
                    self.assertFalse(mod.has_money(text))
                    self.assertIsNone(mod.scan_word_texts([("what", text)]))
        finally:
            if old_root is None:
                os.environ.pop("AP_OBSERVATORY_ROOT", None)
            else:
                os.environ["AP_OBSERVATORY_ROOT"] = old_root

        # Repeated "여만 " (1200 chars) followed by "원" stays linear (< 0.1s)
        yeo_man_repeat = ("\uc5ec\ub9cc " * 400) + "\uc6d0"
        self.assertEqual(len(yeo_man_repeat), 1201)
        t0 = time.monotonic()
        self.assertFalse(mod.has_money(yeo_man_repeat))
        self.assertLess(time.monotonic() - t0, 0.1)

    # spec: specs/ap/observatory-page.md#R13
    def test_words_put_r13_known_passing_sentences(self) -> None:
        sentences = (
            "The workbook printing cost fifty thousand won.",
            "Picked up a used keyboard for twenty bucks.",
            "외주 견적이 400불이래요.",
            "환산하면 한화로 15만 정도 됩니다.",
        )
        for idx, sentence in enumerate(sentences):
            with self.subTest(sentence=sentence):
                rc, out, _ = self._run_words(
                    ["put", "--words", str(self.words_dir)],
                    json.dumps(self._valid_word(id=f"q-known-pass-{idx}", what=sentence)),
                )
                self.assertEqual(rc, 0, out)

    # spec: specs/ap/observatory-page.md#R13
    def test_words_put_r13_currency_marks_and_latin_hyphen(self) -> None:
        mod = _load_page_module()
        refused = (
            "KRW-50000",
            "USD-12.50 of 210",
            "KRW: 50,000",
            "USD=12",
            "\u20a9-500",
            "-$5",
            "KRW+1000",
            "USD: +9.99",
            "\uffe6=5000",
            "5-won",
            "a 30-dollar plan",
            "12-dollars",
            "50-USD",
            "50-KRW",
            "500k-KRW",
            "5 million-dollar plan",
            "50 - USD",
            "awk $1-style is not money",
        )
        allowed = (
            "KRW-\uacc4\uc88c \ud655\uc778",
            "USD: \ud658\uc728",
            "3-\uc6d0\uce59",
            "kill -9 $PID",
            "2 won't start",
            "PR-1201",
            "50--USD",
            "50-USDx",
            "mykrw-100",
            "2-won't start",
        )
        old_root = os.environ.get("AP_OBSERVATORY_ROOT")
        os.environ["AP_OBSERVATORY_ROOT"] = str(self.fs_root)
        try:
            for text in refused:
                with self.subTest(refused=text):
                    self.assertTrue(mod.has_money(text))
                    err = mod.scan_word_texts([("what", text)])
                    self.assertEqual(err, ("money", "what"))
                    self.assertNotIn(text, json.dumps(err))
            for text in allowed:
                with self.subTest(allowed=text):
                    self.assertFalse(mod.has_money(text))
                    self.assertIsNone(mod.scan_word_texts([("what", text)]))

            # CLI refusal writes nothing and never echoes matched text.
            for text in (
                "KRW-50000",
                "USD-12.50 of 210",
                "KRW: 50,000",
                "USD=12",
                "\u20a9-500",
                "-$5",
                "5-won",
                "a 30-dollar plan",
                "50-USD",
            ):
                with self.subTest(cli_refused=text):
                    rc, out, raw_out = self._run_words(
                        ["put", "--words", str(self.words_dir)],
                        json.dumps(self._valid_word(what=text)),
                    )
                    self.assertEqual(rc, 1)
                    self.assertEqual(out, {"ok": False, "code": "money", "field": "what"})
                    self.assertNotIn(text, raw_out)
            self.assertFalse(self.words_dir.exists())

            # Linear time check on repeated separator marks and hyphens without digits.
            for probe in (
                "$" + ("-" * 1200) + "x",
                ("$ " + "-+=:" * 5) * 80,
                ("KRW" + "-" * 20) * 60,
                "5" + ("-" * 1200) + "USD",
            ):
                t0 = time.monotonic()
                self.assertFalse(mod.has_money(probe))
                self.assertLess(time.monotonic() - t0, 0.2)
        finally:
            if old_root is None:
                os.environ.pop("AP_OBSERVATORY_ROOT", None)
            else:
                os.environ["AP_OBSERVATORY_ROOT"] = old_root

    # spec: specs/ap/observatory-page.md#R13
    def test_words_put_r13_prelook_forms(self) -> None:
        mod = _load_page_module()
        old_root = os.environ.get("AP_OBSERVATORY_ROOT")
        os.environ["AP_OBSERVATORY_ROOT"] = str(self.fs_root)
        try:
            # 1. "$" behind a number: look-ahead stops only at letter, "_", "{", or "(" with Latin letter behind it
            for text in (
                "\uc6d4 50$(\uc138\uae08 \ubcc4\ub3c4) \uc694\uae08\uc81c",
                "50$ (tax)",
                "50$(1\ub144)",
            ):
                with self.subTest(dollar_refused=text):
                    self.assertTrue(mod.has_money(text))
                    err = mod.scan_word_texts([("what", text)])
                    self.assertEqual(err, ("money", "what"))
                    self.assertNotIn(text, json.dumps(err))
            for text in ("kill -9 $(pidof x)", "kill -9 $PID", "9 ${X}"):
                with self.subTest(dollar_allowed=text):
                    self.assertFalse(mod.has_money(text))
                    self.assertIsNone(mod.scan_word_texts([("what", text)]))

            # 2. k, m, b, bn behind a space
            for text in ("1.5 bn USD", "30 k won", "20 k won", "5 m dollars"):
                with self.subTest(scale_space_refused=text):
                    self.assertTrue(mod.has_money(text))
                    self.assertEqual(mod.scan_word_texts([("what", text)]), ("money", "what"))
            for text in ("5 m wonder", "2 b"):
                with self.subTest(scale_space_allowed=text):
                    self.assertFalse(mod.has_money(text))
                    self.assertIsNone(mod.scan_word_texts([("what", text)]))

            # 3. "US" between number and currency
            for text in ("50 US dollars", "50 US$", "1.5 bn US dollars"):
                with self.subTest(us_refused=text):
                    self.assertTrue(mod.has_money(text))
                    self.assertEqual(mod.scan_word_texts([("what", text)]), ("money", "what"))
            self.assertFalse(mod.has_money("50 US users"))
            self.assertIsNone(mod.scan_word_texts([("what", "50 US users")]))

            # 4. KR mobile variants (joined from two parts so no scanner flags a phone literal)
            kr_refused = (
                "+82 (0) 10-12" + "34-5678",
                "+82.10.12" + "34.5678",
                "+82 10 12" + "34 5678",
                "010.12" + "34.5678",
                "010 - 12" + "34 - 5678",
            )
            for num in kr_refused:
                with self.subTest(kr_refused=num):
                    err = mod.scan_word_texts([("what", f"call {num} now")])
                    self.assertEqual(err, ("person_number", "what"))
                    self.assertNotIn(num, json.dumps(err))
            for safe in (
                "8210",
                "2026-12-27T08:10:12Z",
                "0123456789abcdef0123456789abcdef01234567",
                "0.10.1234",
            ):
                with self.subTest(kr_allowed=safe):
                    self.assertIsNone(mod.scan_word_texts([("what", safe)]))
            plus82_repeat = "+82 " * 300
            self.assertEqual(len(plus82_repeat), 1200)
            t0 = time.monotonic()
            self.assertIsNone(mod.scan_word_texts([("what", plus82_repeat)]))
            self.assertLess(time.monotonic() - t0, 0.1)

            # 5. link iterative percent-decoding and "+" as space
            double_encoded_pupil = urllib.parse.quote(urllib.parse.quote("\uac00\uc0c1\ud559\uc0dd"))
            tel_link = "https://example.org/?tel=%2B82+10+12" + "34+5678"
            link_cases = (
                ("https://example.org/?m=user%2540example.org", "address"),
                ("https://example.org/?m=user%252540example.org", "address"),
                (f"https://example.org/?q={double_encoded_pupil}", "pupil_term"),
                (tel_link, "person_number"),
            )
            for url, exp_code in link_cases:
                with self.subTest(link_refused=url):
                    err = mod.scan_word_texts([("link", url)])
                    self.assertEqual(err, (exp_code, "link"))
                    self.assertNotIn(url, json.dumps(err))

            # 6. _load_rosters gives each term as it stands and in NFC
            nfc_term = "\uac00\uc0c1\ud559\uc0dd"
            nfd_term = unicodedata.normalize("NFD", nfc_term)
            self.assertNotEqual(nfc_term, nfd_term)
            self.roster_path.write_text(json.dumps([{"student_name": nfd_term}]), encoding="utf-8")
            loaded = mod._load_rosters()
            self.assertIsNotNone(loaded)
            assert loaded is not None
            self.assertIn(nfd_term.encode("utf-8"), loaded[0])
            self.assertIn(nfc_term.encode("utf-8"), loaded[0])
            self.assertEqual(mod.scan_word_texts([("what", nfc_term)]), ("pupil_term", "what"))
            self.roster_path.write_text(json.dumps([{"student_name": nfc_term}]), encoding="utf-8")
            self.assertEqual(mod.scan_word_texts([("what", nfd_term)]), ("pupil_term", "what"))
            # Second roster NFD term matches NFC text
            nfc_term2 = "\uc608\uc2dc\ubcc4\uba85"
            nfd_term2 = unicodedata.normalize("NFD", nfc_term2)
            self.roster2_path.write_text(json.dumps([{"student_name": nfd_term2}]), encoding="utf-8")
            loaded2 = mod._load_rosters()
            self.assertIsNotNone(loaded2)
            assert loaded2 is not None
            self.assertIn(nfd_term2.encode("utf-8"), loaded2[1])
            self.assertIn(nfc_term2.encode("utf-8"), loaded2[1])
            self.assertEqual(mod.scan_word_texts([("what", nfc_term2)]), ("pupil_term", "what"))
        finally:
            if old_root is None:
                os.environ.pop("AP_OBSERVATORY_ROOT", None)
            else:
                os.environ["AP_OBSERVATORY_ROOT"] = old_root

    # spec: specs/ap/observatory-page.md#R13
    def test_words_put_roster_unreadable_refuses(self) -> None:
        self.roster_path.unlink()
        rc, out, _ = self._run_words(["put", "--words", str(self.words_dir)], json.dumps(self._valid_word()))
        self.assertEqual(rc, 1)
        self.assertEqual(out.get("code"), "roster_unreadable")
        self.assertFalse(self.words_dir.exists())

        # Broken JSON first roster
        self.roster_path.write_text("{broken", encoding="utf-8")
        rc, out, _ = self._run_words(["put", "--words", str(self.words_dir)], json.dumps(self._valid_word()))
        self.assertEqual(rc, 1)
        self.assertEqual(out.get("code"), "roster_unreadable")

        # Empty first roster (holds no term)
        self.roster_path.write_text("[]", encoding="utf-8")
        rc, out, _ = self._run_words(["put", "--words", str(self.words_dir)], json.dumps(self._valid_word()))
        self.assertEqual(rc, 1)
        self.assertEqual(out.get("code"), "roster_unreadable")

        # First roster with entry holding no usable term
        self.roster_path.write_text(json.dumps([{"student_name": ""}]), encoding="utf-8")
        rc, out, _ = self._run_words(["put", "--words", str(self.words_dir)], json.dumps(self._valid_word()))
        self.assertEqual(rc, 1)
        self.assertEqual(out.get("code"), "roster_unreadable")

        # Valid first roster, broken second roster
        self.roster_path.write_text(json.dumps([{"student_name": "AlphaPupil"}]), encoding="utf-8")
        self.roster2_path.write_text("{broken", encoding="utf-8")
        rc, out, _ = self._run_words(["put", "--words", str(self.words_dir)], json.dumps(self._valid_word()))
        self.assertEqual(rc, 1)
        self.assertEqual(out.get("code"), "roster_unreadable")


class ObservatoryPageUnitTest(unittest.TestCase):
    # spec: specs/ap/observatory-page.md#R14
    def test_service_unit_matches_r14_and_record_confinement(self) -> None:
        svc = SERVICE_FILE.read_text(encoding="utf-8").splitlines()
        rec_svc = RECORD_SERVICE_FILE.read_text(encoding="utf-8").splitlines()

        for required in (
            "ConditionPathExists=/usr/local/bin/ap-observatory-page",
            "ConditionPathExists=/opt/observatory/current/release.json",
            "ConditionPathExists=/etc/agent-platform/observatory-allow.json",
            "Type=simple",
            "Restart=on-failure",
            "WantedBy=multi-user.target",
            "Environment=ONT_ROLE=none",
            "RuntimeDirectory=observatory-page",
            "RuntimeDirectoryMode=0700",
            "StateDirectory=agent-platform/observatory-page",
            "StateDirectoryMode=0700",
            "ProtectSystem=strict",
            "ProtectHome=yes",
            "RestrictAddressFamilies=AF_UNIX",
            "TemporaryFileSystem=/run:ro",
            "BindPaths=/run/observatory-page",
            "BindReadOnlyPaths=/run/systemd",
            "CPUQuota=20%",
            "MemoryMax=96M",
            "TimeoutStopSec=15",
        ):
            self.assertIn(required, svc)
        self.assertEqual(
            [ln for ln in svc if ln.startswith("RestrictAddressFamilies=")],
            ["RestrictAddressFamilies=AF_UNIX"],
        )
        self.assertEqual(
            [ln for ln in svc if ln.startswith("Environment=ONT_ROLE=")],
            ["Environment=ONT_ROLE=none"],
        )
        self.assertEqual(
            [ln for ln in svc if ln.startswith("TemporaryFileSystem=")],
            ["TemporaryFileSystem=/run:ro"],
        )
        self.assertEqual(
            [ln for ln in svc if ln.startswith("BindPaths=")],
            ["BindPaths=/run/observatory-page"],
        )
        self.assertEqual(
            [ln for ln in svc if ln.startswith("BindReadOnlyPaths=")],
            ["BindReadOnlyPaths=/run/systemd"],
        )
        self.assertFalse(any(ln.startswith("InaccessiblePaths=") for ln in svc))

        exec_lines = [ln for ln in svc if ln.startswith("ExecStart=")]
        self.assertEqual(
            exec_lines,
            [
                "ExecStart=/usr/bin/python3 -I -B /usr/local/bin/ap-observatory-page serve "
                "--socket /run/observatory-page/page.sock "
                "--release /opt/observatory/current "
                "--record /var/lib/agent-platform/observatory/record.json "
                "--words /var/lib/agent-platform/observatory-words "
                "--allow /etc/agent-platform/observatory-allow.json "
                "--state /var/lib/agent-platform/observatory-page"
            ],
        )

        # spec: specs/ap/observatory-page.md#R2
        mod = _load_page_module()
        args = mod.build_parser().parse_args(
            [
                "serve",
                "--socket",
                "/s",
                "--release",
                "/r",
                "--record",
                "/f",
                "--state",
                "/st",
                "--words",
                "/w",
                "--allow",
                "/a",
            ]
        )
        self.assertEqual(args.peer, "/usr/sbin/tailscaled")

        for conf in (
            "NoNewPrivileges=yes",
            "ProtectKernelModules=yes",
            "ProtectKernelLogs=yes",
            "ProtectKernelTunables=yes",
            "ProtectControlGroups=yes",
            "ProtectHostname=yes",
            "LockPersonality=yes",
            "RestrictRealtime=yes",
            "RestrictSUIDSGID=yes",
            "SystemCallArchitectures=native",
        ):
            self.assertIn(conf, rec_svc)
            self.assertIn(conf, svc)

        self.assertFalse(any(ln.startswith("ReadWritePaths=") for ln in svc))
        self.assertFalse(SERVICE_FILE.with_suffix(".timer").exists())


if __name__ == "__main__":
    unittest.main()
