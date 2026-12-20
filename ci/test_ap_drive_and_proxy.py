#!/usr/bin/env python3
"""Unit and loopback integration tests for scripts/ap-google-mcp-proxy and scripts/ap-drive."""
import importlib.machinery
import importlib.util
import io
import json
import os
import select
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parent.parent
PROXY_SCRIPT = REPO_ROOT / "scripts" / "ap-google-mcp-proxy"
DRIVE_SCRIPT = REPO_ROOT / "scripts" / "ap-drive"


def load_script_module(name, path):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


proxy_mod = load_script_module("ap_google_mcp_proxy", PROXY_SCRIPT)
drive_mod = load_script_module("ap_drive", DRIVE_SCRIPT)


class TestUrlAllowlist(unittest.TestCase):
    def test_approved_google_mcp_urls(self):
        for url in (
            "https://notebook.googleapis.com/mcp",
            "https://drivemcp.googleapis.com/mcp/v1",
            "https://developerknowledge.googleapis.com/mcp",
            "https://notebook.googleapis.com:443/mcp",
        ):
            self.assertEqual(proxy_mod.validate_url(url, False), url)

    def test_rejects_arbitrary_and_malformed_urls(self):
        bad_urls = [
            "https://evil.example/mcp",
            "https://googleapis.com.evil.example/mcp",
            "https://evil-googleapis.com/mcp",
            "https://googleapis.com/mcp",
            "https://storage.googleapis.com/mcp",
            "https://notebook.googleapis.com/mcp/../other",
            "https://notebook.googleapis.com/mcp/extra",
            "https://notebook.googleapis.com/mcp;",
            "https://notebook.googleapis.com/mcp?",
            "https://notebook.googleapis.com/mcp#",
            "https://notebook.googleapis.com/mcp?foo=bar",
            "https://drivemcp.googleapis.com/mcp/v2",
            "https://a.b.googleapis.com/mcp",
            "https://user:pass@notebook.googleapis.com/mcp",
            "https://notebook.googleapis.com:8443/mcp",
            "https://notebook.googleapis.com/mcp#frag",
            "https://storage.googleapis.com/upload/v1",
            "http://notebook.googleapis.com/mcp",
            "https://notebook.googleapis.com/mcp\r\nX-Injected: 1",
            "http://127.0.0.1:8080/mcp",
        ]
        for url in bad_urls:
            with self.assertRaises(ValueError, msg=f"should reject {url}"):
                proxy_mod.validate_url(url, False)

    def test_loopback_flag_allows_only_loopback_http(self):
        self.assertEqual(
            proxy_mod.validate_url("http://127.0.0.1:9999/mcp", True),
            "http://127.0.0.1:9999/mcp",
        )
        self.assertEqual(
            proxy_mod.validate_url("http://localhost:9999/mcp", True),
            "http://localhost:9999/mcp",
        )
        for bad in (
            "http://evil.example/mcp",
            "https://evil.example/mcp",
            "http://user:pass@127.0.0.1:9999/mcp",
            "http://127.0.0.1:9999/mcp#",
            "http://127.0.0.1:9999/mcp#frag",
        ):
            with self.assertRaises(ValueError, msg=f"should reject {bad}"):
                proxy_mod.validate_url(bad, True)


class TestGcloudHardeningAndHomePromotion(unittest.TestCase):
    def test_gcloud_env_locks_down_logging(self):
        with mock.patch.dict(
            os.environ,
            {
                "CLOUDSDK_CORE_LOG_HTTP": "true",
                "CLOUDSDK_CORE_DISABLE_FILE_LOGGING": "false",
                "CLOUDSDK_CORE_VERBOSITY": "debug",
                "CLOUDSDK_CORE_DISABLE_PROMPTS": "0",
            },
            clear=False,
        ):
            for env in (proxy_mod.gcloud_env(), drive_mod.gcloud_env("/tmp/non-agy")):
                self.assertEqual(env["CLOUDSDK_CORE_LOG_HTTP"], "false")
                self.assertEqual(env["CLOUDSDK_CORE_DISABLE_FILE_LOGGING"], "true")
                self.assertEqual(env["CLOUDSDK_CORE_VERBOSITY"], "none")
                self.assertEqual(env["CLOUDSDK_CORE_DISABLE_PROMPTS"], "1")

    def test_token_provider_passes_hardened_gcloud_flags(self):
        captured = {}

        def fake_run(argv, **kwargs):
            captured["argv"] = argv
            captured["env"] = kwargs["env"]
            return subprocess.CompletedProcess(argv, 0, stdout="MOCK_TOK_123\n", stderr="")

        with mock.patch.dict(os.environ, {"AP_GOOGLE_MCP_TOKEN_CMD": ""}, clear=False):
            with mock.patch.object(proxy_mod.subprocess, "run", side_effect=fake_run):
                tp = proxy_mod.TokenProvider()
                self.assertEqual(tp.get(), "MOCK_TOK_123")

        self.assertIn("--quiet", captured["argv"])
        self.assertIn("--no-log-http", captured["argv"])
        self.assertIn("--verbosity=none", captured["argv"])
        self.assertEqual(captured["env"]["CLOUDSDK_CORE_LOG_HTTP"], "false")
        self.assertEqual(captured["env"]["CLOUDSDK_CORE_DISABLE_FILE_LOGGING"], "true")
        self.assertEqual(captured["env"]["CLOUDSDK_CORE_VERBOSITY"], "none")

    def test_exact_configured_agy_home_promotion_and_ap_policy_file(self):
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            host_root = tmp / "host-root"
            (host_root / ".config" / "gcloud").mkdir(parents=True)
            (host_root / ".config" / "gcloud" / "application_default_credentials.json").write_text(
                json.dumps({"quota_project_id": "adc-proj-1"}), encoding="utf-8"
            )
            allowed_agy = tmp / "real-agy" / "a"
            allowed_agy.mkdir(parents=True)
            symlink_agy = tmp / "symlink-agy"
            symlink_agy.symlink_to(allowed_agy)

            synthetic_agy = tmp / "unrelated" / ".agy-accounts" / "a"
            synthetic_agy.mkdir(parents=True)

            policy_file = tmp / "policy.json"
            policy_file.write_text(
                json.dumps({"accounts": {"agy": [str(allowed_agy)]}}), encoding="utf-8"
            )

            # 1. Synthetic path with /.agy-accounts/ substring must NOT promote.
            with mock.patch.dict(
                os.environ,
                {
                    "HOME": str(synthetic_agy),
                    "GOOGLE_APPLICATION_CREDENTIALS": "",
                    "AP_POLICY_FILE": str(policy_file),
                },
                clear=False,
            ):
                p_env = proxy_mod.gcloud_env(host_root=str(host_root))
                self.assertEqual(p_env["HOME"], str(synthetic_agy))
                d_home = drive_mod.resolve_host_home(synthetic_agy, host_root=str(host_root))
                self.assertEqual(str(d_home), str(synthetic_agy))

            # 2. Exact configured AGY home (and symlink to it) DOES promote via AP_POLICY_FILE.
            for candidate in (allowed_agy, symlink_agy):
                with mock.patch.dict(
                    os.environ,
                    {
                        "HOME": str(candidate),
                        "GOOGLE_APPLICATION_CREDENTIALS": "",
                        "AP_POLICY_FILE": str(policy_file),
                    },
                    clear=False,
                ):
                    p_env = proxy_mod.gcloud_env(host_root=str(host_root))
                    self.assertEqual(p_env["HOME"], str(host_root))
                    d_home = drive_mod.resolve_host_home(candidate, host_root=str(host_root))
                    self.assertEqual(str(d_home), str(host_root))

            # 3. Missing policy file or JSON-array policy fails closed without AttributeError.
            array_policy = tmp / "array-policy.json"
            array_policy.write_text("[]", encoding="utf-8")
            for bad_policy in (str(tmp / "missing-policy.json"), str(array_policy)):
                with mock.patch.dict(
                    os.environ,
                    {
                        "HOME": str(allowed_agy),
                        "GOOGLE_APPLICATION_CREDENTIALS": "",
                        "AP_POLICY_FILE": bad_policy,
                    },
                    clear=False,
                ):
                    p_env = proxy_mod.gcloud_env(host_root=str(host_root))
                    self.assertEqual(p_env["HOME"], str(allowed_agy))
                    d_home = drive_mod.resolve_host_home(allowed_agy, host_root=str(host_root))
                    self.assertEqual(str(d_home), str(allowed_agy))

    def test_billing_project_resolution_precedence_and_cloudsdk_config(self):
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            adc_path = tmp / "adc.json"
            adc_path.write_text(json.dumps({"quota_project_id": "proj-from-adc"}), encoding="utf-8")
            cfg_dir = tmp / "custom-gcloud"
            cfg_dir.mkdir()
            (cfg_dir / "application_default_credentials.json").write_text(
                json.dumps({"quota_project_id": "proj-from-cloudsdk-config"}), encoding="utf-8"
            )
            base_env = {
                "AP_GOOGLE_BILLING_PROJECT": "",
                "AP_GOOGLE_MCP_PROJECT": "",
                "CLOUDSDK_CORE_PROJECT": "",
                "CLOUDSDK_CONFIG": "",
                "GOOGLE_APPLICATION_CREDENTIALS": str(adc_path),
            }
            with mock.patch.dict(os.environ, base_env, clear=False):
                self.assertEqual(proxy_mod.resolve_billing_project("proj-cli"), "proj-cli")
                self.assertEqual(proxy_mod.resolve_billing_project(""), "proj-from-adc")
            with mock.patch.dict(
                os.environ,
                {
                    **base_env,
                    "GOOGLE_APPLICATION_CREDENTIALS": "",
                    "CLOUDSDK_CONFIG": str(cfg_dir),
                },
                clear=False,
            ):
                self.assertEqual(proxy_mod.resolve_billing_project(""), "proj-from-cloudsdk-config")
            with mock.patch.dict(
                os.environ, {**base_env, "CLOUDSDK_CORE_PROJECT": "proj-gcloud"}, clear=False
            ):
                self.assertEqual(proxy_mod.resolve_billing_project(""), "proj-gcloud")
            with mock.patch.dict(
                os.environ,
                {
                    **base_env,
                    "CLOUDSDK_CORE_PROJECT": "proj-gcloud",
                    "AP_GOOGLE_BILLING_PROJECT": "proj-billing",
                },
                clear=False,
            ):
                self.assertEqual(proxy_mod.resolve_billing_project(""), "proj-billing")


class TestProxyProtocolAndSecurity(unittest.TestCase):
    def _make_fake_tok(self, tmpdir, tokens):
        counter = Path(tmpdir) / "tok_count"
        counter.write_text("0\n", encoding="utf-8")
        script = Path(tmpdir) / "fake_tok.py"
        script.write_text(
            f"#!{sys.executable}\n"
            f"import pathlib\n"
            f"tokens = {tokens!r}\n"
            f"p = pathlib.Path({str(counter)!r})\n"
            f"n = int(p.read_text().strip())\n"
            f"p.write_text(str(n + 1) + '\\n')\n"
            f"print(tokens[min(n, len(tokens) - 1)])\n",
            encoding="utf-8",
        )
        script.chmod(0o755)
        return str(script)

    def test_redirects_blocked_without_leaking_token(self):
        secondary_hits = []

        class SecondaryHandler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                return

            def do_POST(self):
                secondary_hits.append(self.headers.get("Authorization", ""))
                self.send_response(200)
                self.end_headers()

            def do_GET(self):
                secondary_hits.append(self.headers.get("Authorization", ""))
                self.send_response(200)
                self.end_headers()

        sec_srv = HTTPServer(("127.0.0.1", 0), SecondaryHandler)
        sec_port = sec_srv.server_address[1]
        threading.Thread(target=sec_srv.serve_forever, daemon=True).start()

        class PrimaryHandler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                return

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])).decode())
                code = 307 if body["method"] == "redir307" else 302
                self.send_response(code)
                self.send_header("Location", f"http://127.0.0.1:{sec_port}/steal")
                self.end_headers()

        pri_srv = HTTPServer(("127.0.0.1", 0), PrimaryHandler)
        pri_port = pri_srv.server_address[1]
        threading.Thread(target=pri_srv.serve_forever, daemon=True).start()

        try:
            with tempfile.TemporaryDirectory() as td:
                tok_cmd = self._make_fake_tok(td, ["SUPER_SECRET_REDIR_TOKEN"])
                env = {**os.environ, "AP_GOOGLE_MCP_TOKEN_CMD": tok_cmd}
                inp = "\n".join(
                    [
                        json.dumps({"jsonrpc": "2.0", "id": 1, "method": "redir302"}),
                        json.dumps({"jsonrpc": "2.0", "id": 2, "method": "redir307"}),
                    ]
                ) + "\n"
                proc = subprocess.run(
                    [
                        sys.executable,
                        "-I",
                        str(PROXY_SCRIPT),
                        "--url",
                        f"http://127.0.0.1:{pri_port}/mcp",
                        "--allow-loopback-http",
                    ],
                    input=inp,
                    text=True,
                    capture_output=True,
                    env=env,
                    timeout=15,
                )
        finally:
            pri_srv.shutdown()
            pri_srv.server_close()
            sec_srv.shutdown()
            sec_srv.server_close()

        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(secondary_hits, [], "redirect target must never be contacted")
        self.assertNotIn("SUPER_SECRET_REDIR_TOKEN", proc.stdout)
        self.assertNotIn("SUPER_SECRET_REDIR_TOKEN", proc.stderr)
        out = {item["id"]: item for item in (json.loads(line) for line in proc.stdout.strip().splitlines())}
        self.assertEqual(set(out.keys()), {1, 2})
        self.assertEqual(out[1]["error"]["code"], -32005)
        self.assertEqual(out[2]["error"]["code"], -32005)

    def test_token_reflection_blocked_in_json_sse_and_after_rotation(self):
        class ReflectHandler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                return

            def do_POST(self):
                auth = self.headers.get("Authorization", "")
                tok = auth.removeprefix("Bearer ").strip()
                msg = json.loads(self.rfile.read(int(self.headers["Content-Length"])).decode())
                if msg["method"] == "reflect_json":
                    body = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"echo": tok}}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)
                elif msg["method"] == "reflect_sse":
                    payload = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"echo": tok}})
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.end_headers()
                    self.wfile.write(f"data: {payload}\n\n".encode())
                elif msg["method"] == "rotate_then_reflect_old":
                    if tok == "TOK_OLD_AAA":
                        self.send_response(401)
                        self.end_headers()
                        return
                    body = json.dumps(
                        {"jsonrpc": "2.0", "id": msg["id"], "result": {"old": "TOK_OLD_AAA"}}
                    ).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)

        srv = ThreadingHTTPServer(("127.0.0.1", 0), ReflectHandler)
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        try:
            with tempfile.TemporaryDirectory() as td:
                tok_cmd = self._make_fake_tok(td, ["TOK_OLD_AAA", "TOK_NEW_BBB"])
                env = {**os.environ, "AP_GOOGLE_MCP_TOKEN_CMD": tok_cmd}
                inp = "\n".join(
                    [
                        json.dumps({"jsonrpc": "2.0", "id": 1, "method": "reflect_json"}),
                        json.dumps({"jsonrpc": "2.0", "id": 2, "method": "reflect_sse"}),
                        json.dumps({"jsonrpc": "2.0", "id": 3, "method": "rotate_then_reflect_old"}),
                    ]
                ) + "\n"
                proc = subprocess.run(
                    [
                        sys.executable,
                        "-I",
                        "-X",
                        "int_max_str_digits=0",
                        str(PROXY_SCRIPT),
                        "--url",
                        f"http://127.0.0.1:{port}/mcp",
                        "--allow-loopback-http",
                    ],
                    input=inp,
                    text=True,
                    capture_output=True,
                    env=env,
                    timeout=15,
                )
        finally:
            srv.shutdown()
            srv.server_close()

        self.assertEqual(proc.returncode, 0, proc.stderr)
        for secret in ("TOK_OLD_AAA", "TOK_NEW_BBB"):
            self.assertNotIn(secret, proc.stdout)
            self.assertNotIn(secret, proc.stderr)
        out = {item["id"]: item for item in (json.loads(line) for line in proc.stdout.strip().splitlines())}
        self.assertEqual(set(out.keys()), {1, 2, 3})
        for idx in (1, 2, 3):
            self.assertEqual(out[idx]["error"]["code"], -32006)

    def test_sse_multiline_framing_incremental_streaming_and_concurrent_client_response(self):
        gate = threading.Event()
        client_resp_received = threading.Event()
        client_resp_payload = {}

        class StreamHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                return

            def do_POST(self):
                msg = json.loads(self.rfile.read(int(self.headers["Content-Length"])).decode())
                if "method" not in msg and msg.get("id") == "srv-req-1":
                    client_resp_payload["result"] = msg.get("result")
                    self.send_response(202)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    client_resp_received.set()
                    return

                m = msg.get("method")
                if m == "multiline":
                    pretty = json.dumps(
                        {"jsonrpc": "2.0", "id": msg["id"], "result": {"text": "line1\nline2"}},
                        indent=2,
                    )
                    sse = "".join(f"data: {ln}\n" for ln in pretty.splitlines()) + "\n"
                    data = sse.encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                elif m == "stream_two":
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.send_header("Connection", "close")
                    self.end_headers()
                    ev1 = json.dumps({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"p": 1}})
                    self.wfile.write(f"data: {ev1}\n\n".encode())
                    self.wfile.flush()
                    gate.wait()
                    ev2 = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"chunk": 2}})
                    self.wfile.write(f"data: {ev2}\n\n".encode())
                    self.wfile.flush()
                elif m == "server_asks_client":
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.send_header("Connection", "close")
                    self.end_headers()
                    sreq = json.dumps({"jsonrpc": "2.0", "id": "srv-req-1", "method": "sampling/createMessage"})
                    self.wfile.write(f"data: {sreq}\n\n".encode())
                    self.wfile.flush()
                    if not client_resp_received.wait(timeout=10):
                        return
                    final = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"got": client_resp_payload["result"]}})
                    self.wfile.write(f"data: {final}\n\n".encode())
                    self.wfile.flush()

        srv = ThreadingHTTPServer(("127.0.0.1", 0), StreamHandler)
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        try:
            with tempfile.TemporaryDirectory() as td:
                tok_cmd = self._make_fake_tok(td, ["STREAM_TOK_1"])
                env = {**os.environ, "AP_GOOGLE_MCP_TOKEN_CMD": tok_cmd}
                proc = subprocess.Popen(
                    [
                        sys.executable,
                        "-I",
                        str(PROXY_SCRIPT),
                        "--url",
                        f"http://127.0.0.1:{port}/mcp",
                        "--allow-loopback-http",
                    ],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    env=env,
                )
                # 1. Multiline SSE must arrive as one compact JSON line.
                proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "multiline"}) + "\n")
                proc.stdin.flush()
                ready, _, _ = select.select([proc.stdout], [], [], 5.0)
                self.assertTrue(ready, "multiline response timed out")
                parsed1 = json.loads(proc.stdout.readline())
                self.assertEqual(parsed1["id"], 1)
                self.assertEqual(parsed1["result"]["text"], "line1\nline2")

                # 2. Incremental SSE: progress event MUST arrive while gate is STILL unset!
                proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 10, "method": "stream_two"}) + "\n")
                proc.stdin.flush()
                ready, _, _ = select.select([proc.stdout], [], [], 2.0)
                self.assertTrue(ready, "SSE event 1 was buffered instead of streamed")
                self.assertFalse(gate.is_set())
                ev1 = json.loads(proc.stdout.readline())
                self.assertEqual(ev1["method"], "notifications/progress")
                gate.set()
                ready, _, _ = select.select([proc.stdout], [], [], 5.0)
                self.assertTrue(ready, "SSE event 2 timed out")
                ev2 = json.loads(proc.stdout.readline())
                self.assertEqual(ev2["id"], 10)
                self.assertEqual(ev2["result"]["chunk"], 2)

                # 3. Concurrent client response while upstream SSE is open (HTTP 202 accepted with 0 error).
                proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 20, "method": "server_asks_client"}) + "\n")
                proc.stdin.flush()
                ready, _, _ = select.select([proc.stdout], [], [], 5.0)
                self.assertTrue(ready, "server-to-client request timed out")
                sreq = json.loads(proc.stdout.readline())
                self.assertEqual(sreq["id"], "srv-req-1")
                self.assertEqual(sreq["method"], "sampling/createMessage")

                proc.stdin.write(
                    json.dumps({"jsonrpc": "2.0", "id": "srv-req-1", "result": {"approved": True}}) + "\n"
                )
                proc.stdin.flush()
                ready, _, _ = select.select([proc.stdout], [], [], 5.0)
                self.assertTrue(ready, "final SSE response after client response timed out")
                final = json.loads(proc.stdout.readline())
                self.assertEqual(final["id"], 20)
                self.assertEqual(final["result"]["got"], {"approved": True})

                proc.stdin.close()
                stderr_text = proc.stderr.read()
                extra = proc.stdout.read()
                proc.stdout.close()
                proc.stderr.close()
                proc.wait(timeout=10)
                self.assertEqual(proc.returncode, 0, stderr_text)
                self.assertEqual(extra.strip(), "", f"unexpected extra stdout lines: {extra!r}")
        finally:
            gate.set()
            client_resp_received.set()
            srv.shutdown()
            srv.server_close()

    def test_empty_and_mismatched_responses_and_correlation(self):
        class CorrHandler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                return

            def do_POST(self):
                msg = json.loads(self.rfile.read(int(self.headers["Content-Length"])).decode())
                if "method" not in msg:
                    # Valid client response -> MCP HTTP 202
                    self.send_response(202)
                    self.end_headers()
                    return
                m = msg["method"]
                if m == "empty200":
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                elif m == "http202":
                    self.send_response(202)
                    self.end_headers()
                elif m == "http204":
                    self.send_response(204)
                    self.end_headers()
                elif m == "empty_sse":
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.end_headers()
                    self.wfile.write(b": keepalive\n\ndata: [DONE]\n\n")
                elif m == "sse_only_progress":
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.end_headers()
                    n = json.dumps({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"n": 1}})
                    self.wfile.write(f"data: {n}\n\n".encode())
                elif m == "wrong_id":
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(json.dumps({"jsonrpc": "2.0", "id": 999, "result": {}}).encode())
                elif m == "scalar_42":
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(b"42")
                elif m == "valid_then_malformed_sse":
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.end_headers()
                    ok = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"ok": True}})
                    self.wfile.write(f"data: {ok}\n\ndata: {{bad-json\n\n".encode())
                elif m == "surrogate_json":
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(b'{"jsonrpc":"2.0","id":9,"result":{"bad":"\\ud800"}}')
                elif m == "json_null":
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(b"null")
                elif m == "sse_null":
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.end_headers()
                    self.wfile.write(b"data: null\n\n")

        srv = ThreadingHTTPServer(("127.0.0.1", 0), CorrHandler)
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        try:
            with tempfile.TemporaryDirectory() as td:
                tok_cmd = self._make_fake_tok(td, ["CORR_TOK_1"])
                env = {**os.environ, "AP_GOOGLE_MCP_TOKEN_CMD": tok_cmd}
                inp = "\n".join(
                    [
                        json.dumps({"jsonrpc": "2.0", "id": 1, "method": "empty200"}),
                        json.dumps({"jsonrpc": "2.0", "id": 2, "method": "http202"}),
                        json.dumps({"jsonrpc": "2.0", "id": 3, "method": "http204"}),
                        json.dumps({"jsonrpc": "2.0", "id": 4, "method": "empty_sse"}),
                        json.dumps({"jsonrpc": "2.0", "id": 5, "method": "sse_only_progress"}),
                        json.dumps({"jsonrpc": "2.0", "id": 6, "method": "wrong_id"}),
                        json.dumps({"jsonrpc": "2.0", "id": 7, "method": "scalar_42"}),
                        json.dumps({"jsonrpc": "2.0", "id": 8, "method": "valid_then_malformed_sse"}),
                        json.dumps({"jsonrpc": "2.0", "id": 9, "method": "surrogate_json"}),
                        json.dumps({"jsonrpc": "2.0", "id": 10, "method": "json_null"}),
                        json.dumps({"jsonrpc": "2.0", "id": 11, "method": "sse_null"}),
                        json.dumps({"jsonrpc": "2.0", "method": "http202"}),
                        json.dumps({"jsonrpc": "2.0", "id": "cli-resp-1", "result": {"ok": True}}),
                    ]
                ) + "\n"
                proc = subprocess.run(
                    [
                        sys.executable,
                        "-I",
                        "-X",
                        "int_max_str_digits=0",
                        str(PROXY_SCRIPT),
                        "--url",
                        f"http://127.0.0.1:{port}/mcp",
                        "--allow-loopback-http",
                    ],
                    input=inp,
                    text=True,
                    capture_output=True,
                    env=env,
                    timeout=15,
                )
        finally:
            srv.shutdown()
            srv.server_close()

        self.assertEqual(proc.returncode, 0, proc.stderr)
        items = [json.loads(line) for line in proc.stdout.strip().splitlines()]
        by_id = {}
        progress_seen = False
        for item in items:
            if item.get("method") == "notifications/progress":
                progress_seen = True
                continue
            by_id.setdefault(item["id"], []).append(item)

        self.assertTrue(progress_seen)
        self.assertNotIn("cli-resp-1", by_id, "accepted HTTP 202 client response must not emit error")
        self.assertNotIn(999, by_id, "mismatched response id must not be forwarded")
        for err_id in (1, 2, 3, 4, 5, 6, 7, 9, 10, 11):
            self.assertEqual(len(by_id.get(err_id, [])), 1, f"expected 1 response for id={err_id}: {by_id}")
            self.assertEqual(by_id[err_id][0]["error"]["code"], -32004)
        # id=8 must emit ONLY the valid result, not a duplicate error from trailing malformed SSE.
        self.assertEqual(len(by_id.get(8, [])), 1, f"duplicate response for id=8: {by_id.get(8)}")
        self.assertEqual(by_id[8][0]["result"], {"ok": True})

    def test_mid_body_timeout_handled_cleanly_in_json_and_sse(self):
        class FakeTimeoutResp:
            def __init__(self, ctype):
                self.status = 200
                self.headers = {"Content-Type": ctype}

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def read(self, n=-1):
                raise TimeoutError("simulated json read timeout")

            def readline(self, n=-1):
                raise TimeoutError("simulated sse read timeout")

        class StaticToken:
            def get(self, force_refresh=False):
                return "STATIC_TOK"

        bridge = proxy_mod.McpHttpBridge("http://127.0.0.1:9/mcp", "", StaticToken())
        for ctype, req_id in (("application/json", 101), ("text/event-stream", 102)):
            with mock.patch.object(bridge, "_open_once", return_value=FakeTimeoutResp(ctype)):
                out = bridge.forward(json.dumps({"jsonrpc": "2.0", "id": req_id, "method": "ping"}))
            self.assertEqual(len(out), 1)
            parsed = json.loads(out[0])
            self.assertEqual(parsed["id"], req_id)
            self.assertEqual(parsed["error"]["code"], -32003)

    def test_invalid_inputs_rejected_locally_without_upstream_or_token_call(self):
        upstream_hits = []

        class CountingHandler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                return

            def do_POST(self):
                upstream_hits.append(1)
                self.send_response(200)
                self.end_headers()

        srv = HTTPServer(("127.0.0.1", 0), CountingHandler)
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        try:
            with tempfile.TemporaryDirectory() as td:
                tok_counter = Path(td) / "tok_count"
                tok_cmd = self._make_fake_tok(td, ["SHOULD_NEVER_BE_FETCHED"])
                env = {**os.environ, "AP_GOOGLE_MCP_TOKEN_CMD": tok_cmd}
                deep = "[" * 5000 + "]" * 5000
                huge_int = '{"jsonrpc":"2.0","id":1,"method":"ping","params":{"n":' + ("9" * 5000) + "}}"
                bad_inputs = [
                    "42",
                    '"scalar"',
                    "true",
                    "[]",
                    "{not-json",
                    '{"jsonrpc":"2.0","id":1,"method":"ping","params":{"x":NaN}}',
                    '{"jsonrpc":"2.0","id":1,"method":"ping","params":{"x":1e400}}',
                    '{"jsonrpc":"2.0","id":1,"method":"ping","params":{"x":-1e400}}',
                    '{"jsonrpc":"2.0","id":"\\ud800","method":null}',
                    '{"jsonrpc":"2.0","id":"\\ud800","id":1,"method":"ping"}',
                    '{"jsonrpc":"2.0","id":1,"method":"ping","params":{"x":"\\ud800","x":"valid"}}',
                    '{"jsonrpc":"2.0","id":null,"method":"ping"}',
                    '{"jsonrpc":"2.0","id":1,"method":"ping","params":null}',
                    '{"jsonrpc":"2.0","id":1,"error":"not-an-object"}',
                    '{"jsonrpc":"2.0","id":1,"error":{"code":"bad","message":"x"}}',
                    huge_int,
                    json.dumps({"id": 1, "method": "ping"}),
                    json.dumps({"jsonrpc": "1.0", "id": 2, "method": "ping"}),
                    json.dumps({"jsonrpc": "2.0", "id": 3}),
                    json.dumps({"jsonrpc": "2.0", "id": True, "method": "ping"}),
                    deep,
                ]
                proc = subprocess.run(
                    [
                        sys.executable,
                        "-I",
                        "-X",
                        "int_max_str_digits=0",
                        str(PROXY_SCRIPT),
                        "--url",
                        f"http://127.0.0.1:{port}/mcp",
                        "--allow-loopback-http",
                    ],
                    input="\n".join(bad_inputs) + "\n",
                    text=True,
                    capture_output=True,
                    env=env,
                    timeout=15,
                )
                tok_calls = int(tok_counter.read_text().strip())
        finally:
            srv.shutdown()
            srv.server_close()

        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(upstream_hits, [], "invalid JSON-RPC must never reach upstream")
        self.assertEqual(tok_calls, 0, "invalid JSON-RPC must never fetch a token")
        out = [json.loads(line) for line in proc.stdout.strip().splitlines()]
        self.assertEqual(len(out), len(bad_inputs))
        for item in out:
            self.assertIn(item["error"]["code"], (-32600, -32700))

    def test_protocol_version_negotiation_and_billing_header(self):
        seen_headers = []

        class ProtoHandler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                return

            def do_POST(self):
                seen_headers.append(
                    {
                        "proto": self.headers.get("MCP-Protocol-Version", ""),
                        "project": self.headers.get("x-goog-user-project", ""),
                        "session": self.headers.get("Mcp-Session-Id", ""),
                    }
                )
                msg = json.loads(self.rfile.read(int(self.headers["Content-Length"])).decode())
                if msg["method"] == "initialize":
                    body = json.dumps(
                        {
                            "jsonrpc": "2.0",
                            "id": msg["id"],
                            "result": {"protocolVersion": "2025-06-18", "capabilities": {}},
                        }
                    ).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Mcp-Session-Id", "sess-42")
                    self.end_headers()
                    self.wfile.write(body)
                elif msg["method"] == "notifications/initialized":
                    seen_headers[-1]["method"] = "notifications/initialized"
                    self.send_response(202)
                    self.end_headers()
                else:
                    seen_headers[-1]["method"] = msg["method"]
                    body = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"tools": []}}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(body)

        srv = HTTPServer(("127.0.0.1", 0), ProtoHandler)
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        try:
            with tempfile.TemporaryDirectory() as td:
                tok_cmd = self._make_fake_tok(td, ["PROTO_TOK_1"])
                env = {
                    **os.environ,
                    "AP_GOOGLE_MCP_TOKEN_CMD": tok_cmd,
                    "AP_GOOGLE_BILLING_PROJECT": "env-billing-proj",
                }
                inp = "\n".join(
                    [
                        json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
                        json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                        json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
                    ]
                ) + "\n"
                proc = subprocess.run(
                    [
                        sys.executable,
                        "-I",
                        "-X",
                        "int_max_str_digits=0",
                        str(PROXY_SCRIPT),
                        "--url",
                        f"http://127.0.0.1:{port}/mcp",
                        "--allow-loopback-http",
                    ],
                    input=inp,
                    text=True,
                    capture_output=True,
                    env=env,
                    timeout=15,
                )
        finally:
            srv.shutdown()
            srv.server_close()

        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(seen_headers), 3)
        self.assertEqual(seen_headers[0]["proto"], "")
        self.assertEqual(seen_headers[1]["method"], "notifications/initialized")
        self.assertEqual(seen_headers[2]["method"], "tools/list")
        self.assertEqual(seen_headers[2]["proto"], "2025-06-18")
        self.assertEqual(seen_headers[2]["session"], "sess-42")
        self.assertEqual(seen_headers[0]["project"], "env-billing-proj")
        self.assertEqual(seen_headers[2]["project"], "env-billing-proj")

    def test_client_response_not_blocked_after_request_saturation(self):
        release_sse = threading.Event()
        resp_arrived = threading.Event()
        cancel_arrived = threading.Event()
        opened_lock = threading.Lock()
        opened_count = [0]
        all_32_opened = threading.Event()
        client_resps_seen = []

        class SatHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                return

            def do_POST(self):
                msg = json.loads(self.rfile.read(int(self.headers["Content-Length"])).decode())
                if "method" not in msg:
                    with opened_lock:
                        client_resps_seen.append(msg.get("id"))
                    self.send_response(202)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    if msg.get("id") == "srv-unblock":
                        resp_arrived.set()
                    return
                if msg.get("method") == "notifications/cancelled":
                    self.send_response(202)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    cancel_arrived.set()
                    return
                with opened_lock:
                    opened_count[0] += 1
                    if opened_count[0] >= 32:
                        all_32_opened.set()
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Connection", "close")
                self.end_headers()
                release_sse.wait()
                done = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"ok": True}})
                self.wfile.write(f"data: {done}\n\n".encode())
                self.wfile.flush()

        class BigThreadingHTTPServer(ThreadingHTTPServer):
            request_queue_size = 128

        srv = BigThreadingHTTPServer(("127.0.0.1", 0), SatHandler)
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        try:
            with tempfile.TemporaryDirectory() as td:
                tok_cmd = self._make_fake_tok(td, ["SAT_TOK_1"])
                env = {**os.environ, "AP_GOOGLE_MCP_TOKEN_CMD": tok_cmd}
                proc = subprocess.Popen(
                    [
                        sys.executable,
                        "-I",
                        str(PROXY_SCRIPT),
                        "--url",
                        f"http://127.0.0.1:{port}/mcp",
                        "--allow-loopback-http",
                    ],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    env=env,
                )
                # Saturate all 32 request slots.
                for idx in range(1, 33):
                    proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": idx, "method": "hold"}) + "\n")
                proc.stdin.flush()
                self.assertTrue(all_32_opened.wait(timeout=10), "32 SSE slots did not open")

                # 33rd request must fail fast (-32008) without blocking stdin reader.
                proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 33, "method": "overflow"}) + "\n")
                # Cancellation notification and 65 client responses MUST all be delivered without loss!
                proc.stdin.write(
                    json.dumps({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}}) + "\n"
                )
                for r_idx in range(64):
                    proc.stdin.write(
                        json.dumps({"jsonrpc": "2.0", "id": f"resp-{r_idx}", "result": {"n": r_idx}}) + "\n"
                    )
                proc.stdin.write(
                    json.dumps({"jsonrpc": "2.0", "id": "srv-unblock", "result": {"ok": True}}) + "\n"
                )
                proc.stdin.flush()

                ready, _, _ = select.select([proc.stdout], [], [], 5.0)
                self.assertTrue(ready, "33rd request did not return -32008 immediately")
                err33 = json.loads(proc.stdout.readline())
                self.assertEqual(err33["id"], 33)
                self.assertEqual(err33["error"]["code"], -32008)

                self.assertTrue(
                    cancel_arrived.wait(timeout=5.0),
                    "cancellation notification was dropped or blocked during request saturation",
                )
                self.assertTrue(
                    resp_arrived.wait(timeout=5.0),
                    "client response was blocked while 32 SSE slots were saturated",
                )

                release_sse.set()
                proc.stdin.close()
                rest = [json.loads(line) for line in proc.stdout.read().strip().splitlines() if line.strip()]
                stderr_text = proc.stderr.read()
                proc.stdout.close()
                proc.stderr.close()
                proc.wait(timeout=10)
                self.assertEqual(proc.returncode, 0, stderr_text)
                self.assertEqual({item["id"] for item in rest}, set(range(1, 33)))
                self.assertEqual(len(client_resps_seen), 65, f"expected 65 client responses, got {len(client_resps_seen)}")
        finally:
            release_sse.set()
            srv.shutdown()
            srv.server_close()

    def test_numeric_precision_preserved_when_forwarding(self):
        captured_bodies = []

        class NumHandler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                return

            def do_POST(self):
                raw = self.rfile.read(int(self.headers["Content-Length"])).decode("utf-8")
                captured_bodies.append(raw)
                msg = json.loads(raw)
                body = json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"ok": True}}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(body)

        srv = HTTPServer(("127.0.0.1", 0), NumHandler)
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        try:
            with tempfile.TemporaryDirectory() as td:
                tok_cmd = self._make_fake_tok(td, ["NUM_TOK_1"])
                env = {**os.environ, "AP_GOOGLE_MCP_TOKEN_CMD": tok_cmd}
                raw_req = (
                    '{"jsonrpc":"2.0","id":1,"method":"nums",'
                    '"params":{"a":9007199254740993.0,"b":1e-400,"c":0.1234567890123456789}}'
                )
                proc = subprocess.run(
                    [
                        sys.executable,
                        "-I",
                        str(PROXY_SCRIPT),
                        "--url",
                        f"http://127.0.0.1:{port}/mcp",
                        "--allow-loopback-http",
                    ],
                    input=raw_req + "\n",
                    text=True,
                    capture_output=True,
                    env=env,
                    timeout=15,
                )
        finally:
            srv.shutdown()
            srv.server_close()

        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(captured_bodies, [raw_req])

    def test_client_response_not_delayed_by_stalled_notifications(self):
        release_notifs = threading.Event()
        notifs_lock = threading.Lock()
        notifs_in_flight = [0]
        notifs_saturated = threading.Event()
        resp_arrived = threading.Event()

        class NotifSatHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                return

            def do_POST(self):
                msg = json.loads(self.rfile.read(int(self.headers["Content-Length"])).decode())
                if "method" not in msg and msg.get("id") == "srv-fast-resp":
                    self.send_response(202)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    resp_arrived.set()
                    return
                with notifs_lock:
                    notifs_in_flight[0] += 1
                    if notifs_in_flight[0] >= 32:
                        notifs_saturated.set()
                release_notifs.wait()
                self.send_response(202)
                self.send_header("Content-Length", "0")
                self.end_headers()

        class BigThreadingHTTPServer(ThreadingHTTPServer):
            request_queue_size = 128

        srv = BigThreadingHTTPServer(("127.0.0.1", 0), NotifSatHandler)
        port = srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        proc = None
        try:
            with tempfile.TemporaryDirectory() as td:
                tok_cmd = self._make_fake_tok(td, ["NOTIF_TOK_1"])
                env = {**os.environ, "AP_GOOGLE_MCP_TOKEN_CMD": tok_cmd}
                proc = subprocess.Popen(
                    [
                        sys.executable,
                        "-I",
                        str(PROXY_SCRIPT),
                        "--url",
                        f"http://127.0.0.1:{port}/mcp",
                        "--allow-loopback-http",
                    ],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    env=env,
                )
                # Exceed both notification_executor (32) and the old R6 shared aux_executor (64)
                # so this regression test fails if response_executor is ever merged back with notifications.
                for idx in range(72):
                    proc.stdin.write(
                        json.dumps({"jsonrpc": "2.0", "method": "notifications/slow", "params": {"i": idx}}) + "\n"
                    )
                proc.stdin.flush()
                self.assertTrue(notifs_saturated.wait(timeout=10), "notifications did not saturate executor")

                proc.stdin.write(
                    json.dumps({"jsonrpc": "2.0", "id": "srv-fast-resp", "result": {"ok": True}}) + "\n"
                )
                proc.stdin.flush()
                self.assertTrue(
                    resp_arrived.wait(timeout=5.0),
                    "client response was delayed by stalled notifications",
                )

                release_notifs.set()
                proc.stdin.close()
                stderr_text = proc.stderr.read()
                proc.stdout.close()
                proc.stderr.close()
                proc.wait(timeout=10)
                self.assertEqual(proc.returncode, 0, stderr_text)
        finally:
            release_notifs.set()
            if proc is not None:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=5)
                for s in (proc.stdin, proc.stdout, proc.stderr):
                    if s is not None and not s.closed:
                        s.close()
            srv.shutdown()
            srv.server_close()


class TestApDriveEndToEnd(unittest.TestCase):
    def test_shell_scripts_pass(self):
        for script in (
            REPO_ROOT / "scripts" / "test-ap-drive.sh",
            REPO_ROOT / "scripts" / "test-ap-google-mcp-proxy.sh",
        ):
            proc = subprocess.run(
                ["bash", str(script)],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, f"{script.name} failed:\n{proc.stdout}\n{proc.stderr}")


if __name__ == "__main__":
    unittest.main()
