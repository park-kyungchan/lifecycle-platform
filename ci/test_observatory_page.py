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
import unittest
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
      printf 'ActiveState=activating\\nResult=success\\nConditionResult=yes\\n'
      ;;
    exec_condition)
      printf 'ActiveState=inactive\\nResult=exec-condition\\nConditionResult=yes\\n'
      ;;
    cond_no)
      printf 'ActiveState=inactive\\nResult=success\\nConditionResult=no\\n'
      ;;
    failed)
      printf 'ActiveState=failed\\nResult=exit-code\\nConditionResult=yes\\n'
      ;;
    error)
      exit 1
      ;;
    slow)
      sleep 7
      printf 'ActiveState=inactive\\nResult=success\\nConditionResult=yes\\n'
      ;;
    *)
      printf 'ActiveState=inactive\\nResult=success\\nConditionResult=yes\\n'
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
    extra_headers: list[tuple[str, str]] | None = None,
    body: bytes = b"",
    timeout: float = 5.0,
) -> tuple[int, dict[str, str], bytes]:
    lines = [f"{method} {target} HTTP/1.1", "Host: localhost"]
    if login is not None:
        lines.append(f"Tailscale-User-Login: {login}")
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

        self.set_allow({"logins": [FAKE_LOGIN]}, mode=0o600)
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

        def _drain() -> None:
            assert self.proc is not None and self.proc.stderr is not None
            for raw in self.proc.stderr:
                self.stderr_lines.append(raw.decode("utf-8", errors="replace").rstrip("\n"))

        self._stderr_thread = threading.Thread(target=_drain, daemon=True)
        self._stderr_thread.start()

        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise AssertionError(f"server exited early rc={self.proc.returncode}: {self.stderr_lines}")
            if self.sock_path.exists():
                return
            time.sleep(0.02)
        raise AssertionError("server socket did not appear within 5s")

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

    # spec: specs/ap/observatory-page.md#R2
    # spec: specs/ap/observatory-page.md#R15
    def test_foreign_peer_gets_zero_bytes_and_is_logged(self) -> None:
        fx = ServerFixture(self.root / "foreign", peer_exe="/nonexistent/tailscaled")
        self.addCleanup(fx.stop)
        fx.start()
        raw = _raw_exchange(
            fx.sock_path,
            f"GET / HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: {FAKE_LOGIN}\r\n\r\n".encode(),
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
        self.fx.assert_sec_headers(hdrs, self)

        # Two login headers
        st, hdrs, body = _http_req(
            self.fx.sock_path,
            "/",
            login=FAKE_LOGIN,
            extra_headers=[("Tailscale-User-Login", FAKE_LOGIN)],
        )
        self.assertEqual((st, body), (403, b""))
        self.fx.assert_sec_headers(hdrs, self)

        # Unknown login
        st, hdrs, body = _http_req(self.fx.sock_path, "/", login=OTHER_LOGIN)
        self.assertEqual((st, body), (403, b""))
        self.fx.assert_sec_headers(hdrs, self)

        # Allow file with mode 0644
        os.chmod(self.fx.allow_path, 0o644)
        st, hdrs, body = _http_req(self.fx.sock_path, "/", login=FAKE_LOGIN)
        self.assertEqual((st, body), (403, b""))
        self.fx.assert_sec_headers(hdrs, self)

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
        real_allow.write_text(json.dumps({"logins": [FAKE_LOGIN]}), encoding="utf-8")
        os.chmod(real_allow, 0o600)
        os.symlink(str(real_allow), str(self.fx.allow_path))
        st, hdrs, body = _http_req(self.fx.sock_path, "/", login=FAKE_LOGIN)
        self.assertEqual((st, body), (403, b""))

        # Restore good allow file -> works immediately without restart
        self.fx.allow_path.unlink()
        self.fx.set_allow({"logins": [FAKE_LOGIN]}, mode=0o600)
        st, hdrs, body = _http_req(self.fx.sock_path, "/", login=FAKE_LOGIN)
        self.assertEqual(st, 200)
        self.fx.assert_sec_headers(hdrs, self)

        # No login ever appears in logs
        self.fx.stop()
        log_blob = "\n".join(self.fx.stderr_lines)
        self.assertNotIn(FAKE_LOGIN, log_blob)
        self.assertNotIn(OTHER_LOGIN, log_blob)

    # spec: specs/ap/observatory-page.md#R4
    # spec: specs/ap/observatory-page.md#R15
    def test_methods_size_limits_and_body_rejected(self) -> None:
        self.fx.start()

        # POST is 405
        st, hdrs, body = _http_req(self.fx.sock_path, "/", method="POST", body=b"abc")
        self.assertEqual((st, body), (405, b""))
        self.assertEqual(hdrs.get("allow"), "GET, HEAD")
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

    # spec: specs/ap/observatory-page.md#R5
    # spec: specs/ap/observatory-page.md#R6
    def test_paths_traversal_symlinks_hidden_and_release_swap(self) -> None:
        self.fx.start()
        for bad_path in (
            "/../outside.html",
            "/%2e%2e/outside.html",
            "/%2E%2E/outside.html",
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
                self.fx.assert_sec_headers(hdrs, self)

        # File over 4,194,304 bytes is 404
        oversized = self.fx.rel_v1 / "site" / "oversized.png"
        with oversized.open("wb") as fh:
            fh.truncate(4 * 1024 * 1024 + 1)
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

    # spec: specs/ap/observatory-page.md#R10
    def test_all_x_observatory_values(self) -> None:
        # Fresh (made_at <= 120s)
        cases = (
            ("ok", -10, "fresh"),
            ("running", -300, "writing"),
            ("exec_condition", -300, "resting"),
            ("cond_no", -300, "resting"),
            ("failed", -300, "failed"),
            ("error", -300, "failed"),
        )
        for idx, (mode, age, expected) in enumerate(cases):
            with self.subTest(mode=mode):
                with tempfile.TemporaryDirectory(prefix=f"ox{idx}.") as sub_tmp:
                    fx = ServerFixture(Path(sub_tmp), systemctl_mode=mode)
                    try:
                        fx.set_record({"v": "observatory-record/v2", "made_at": _iso_offset(age), "waits": []})
                        fx.start()
                        # HEAD checks state without triggering start (except running returns writing directly)
                        st, hdrs, _ = _http_req(fx.sock_path, "/record.json", method="HEAD")
                        self.assertEqual(st, 200)
                        self.assertEqual(hdrs.get("x-observatory"), expected)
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
                f"GET / HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: {FAKE_LOGIN}\r\n\r\n"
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
            json.dumps([{"student_name": "AlphaPupil", "student_id": "id-998877"}]),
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
        self.assertEqual(len(exec_lines), 1)
        for token in (
            "/usr/local/bin/ap-observatory-page serve",
            "--socket /run/observatory-page/page.sock",
            "--release /opt/observatory/current",
            "--record /var/lib/agent-platform/observatory/record.json",
            "--words /var/lib/agent-platform/observatory-words",
            "--allow /etc/agent-platform/observatory-allow.json",
            "--state /var/lib/agent-platform/observatory-page",
        ):
            self.assertIn(token, exec_lines[0])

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
