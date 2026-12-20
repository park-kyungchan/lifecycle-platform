#!/usr/bin/env bash
# Offline tests for scripts/ap-google-mcp-proxy (loopback mock HTTP, zero real credentials).
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "$(realpath "$0")")/.." && pwd -P)
proxy="$repo_root/scripts/ap-google-mcp-proxy"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

# 1. Refuse non-HTTPS and non-allowlisted HTTPS remote URLs.
if python3 -I "$proxy" --url "http://example.invalid/mcp" >/dev/null 2>&1; then
  echo "FAIL: non-HTTPS remote URL should be refused" >&2
  exit 1
fi
if python3 -I "$proxy" --url "https://example.invalid/mcp" >/dev/null 2>&1; then
  echo "FAIL: unapproved HTTPS host should be refused" >&2
  exit 1
fi

# 2. Fake token script rotating token once to test 401 refresh and secret non-leakage.
tok_counter="$tmp/tok_count"
printf '0\n' > "$tok_counter"
cat > "$tmp/fake-tok.sh" <<SH
#!/usr/bin/env bash
n=\$(cat "$tok_counter")
n=\$((n + 1))
printf '%s\n' "\$n" > "$tok_counter"
if [ "\$n" = "1" ]; then
  printf 'STALE_SECRET_TOKEN_111\n'
else
  printf 'FRESH_SECRET_TOKEN_222\n'
fi
SH
chmod +x "$tmp/fake-tok.sh"

# 3. Run loopback mock Streamable HTTP MCP server + drive proxy over stdio.
python3 -I - "$proxy" "$tmp/fake-tok.sh" <<'PY'
import json, os, subprocess, sys, threading
from http.server import BaseHTTPRequestHandler, HTTPServer

proxy_path, fake_tok = sys.argv[1], sys.argv[2]
seen = {"auth": [], "project": [], "session": [], "proto": []}

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        return
    def do_POST(self):
        auth = self.headers.get("Authorization", "")
        seen["auth"].append(auth)
        seen["project"].append(self.headers.get("x-goog-user-project", ""))
        seen["session"].append(self.headers.get("Mcp-Session-Id", ""))
        seen["proto"].append(self.headers.get("MCP-Protocol-Version", ""))
        length = int(self.headers.get("Content-Length", "0"))
        msg = json.loads(self.rfile.read(length).decode("utf-8"))
        if auth == "Bearer STALE_SECRET_TOKEN_111":
            self.send_response(401)
            self.end_headers()
            return
        if "id" not in msg:
            self.send_response(202)
            self.end_headers()
            return
        if msg["method"] == "initialize":
            resp = {"jsonrpc": "2.0", "id": msg["id"], "result": {"protocolVersion": "2025-03-26", "capabilities": {}}}
            body = json.dumps(resp).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Mcp-Session-Id", "sess-test-1")
            self.end_headers()
            self.wfile.write(body)
        elif msg["method"] == "tools/list":
            resp = {"jsonrpc": "2.0", "id": msg["id"], "result": {"tools": [{"name": "list_notebooks"}]}}
            body = f"event: message\ndata: {json.dumps(resp)}\n\n".encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(body)

server = HTTPServer(("127.0.0.1", 0), Handler)
port = server.server_address[1]
t = threading.Thread(target=server.serve_forever, daemon=True)
t.start()

env = dict(os.environ)
env["AP_GOOGLE_MCP_TOKEN_CMD"] = fake_tok
inp = "\n".join([
    json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
]) + "\n"

proc = subprocess.run(
    [sys.executable, "-I", proxy_path, "--url", f"http://127.0.0.1:{port}/mcp", "--project", "proj-test", "--allow-loopback-http"],
    input=inp, text=True, capture_output=True, env=env, timeout=15
)
server.shutdown()

assert proc.returncode == 0, f"exit {proc.returncode}: {proc.stderr}"
for secret in ("STALE_SECRET_TOKEN_111", "FRESH_SECRET_TOKEN_222"):
    assert secret not in proc.stdout, "secret leaked on stdout"
    assert secret not in proc.stderr, "secret leaked on stderr"

lines = [json.loads(x) for x in proc.stdout.strip().splitlines()]
assert len(lines) == 2, lines
assert lines[0]["id"] == 1 and lines[0]["result"]["protocolVersion"] == "2025-03-26", lines[0]
assert lines[1]["id"] == 2 and lines[1]["result"]["tools"][0]["name"] == "list_notebooks", lines[1]
assert seen["auth"][0] == "Bearer STALE_SECRET_TOKEN_111"
assert seen["auth"][1] == "Bearer FRESH_SECRET_TOKEN_222"
assert seen["project"] == ["proj-test"] * len(seen["project"])
assert seen["session"][-1] == "sess-test-1"
assert seen["proto"][-1] == "2025-03-26"
PY

echo "test-ap-google-mcp-proxy: ok"