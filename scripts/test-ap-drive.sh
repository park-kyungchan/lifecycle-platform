#!/usr/bin/env bash
# Offline tests for scripts/ap-drive (no network, no real credentials).
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "$(realpath "$0")")/.." && pwd -P)
ap_drive="$repo_root/scripts/ap-drive"
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

fake_home="$tmp/home"
fake_bin="$tmp/bin"
mkdir -p "$fake_home/.gemini/config" "$fake_home/.codex" "$fake_home/.config/rclone" "$fake_bin"

# 1. Seed fake MCP configs (claude + codex configured, gemini unconfigured) & rclone with fake secrets.
cat > "$fake_home/.claude.json" <<'JSON'
{"mcpServers": {"gdrive": {"url": "https://drivemcp.googleapis.com/mcp/v1"}, "notebook": {"url": "https://notebook.googleapis.com/mcp"}}}
JSON
cat > "$fake_home/.gemini/config/mcp_config.json" <<'JSON'
{"mcpServers": {"other": {"url": "https://example.invalid/mcp"}}}
JSON
cat > "$fake_home/.codex/config.toml" <<'TOML'
[mcp_servers.gdrive]
url = "https://drivemcp.googleapis.com/mcp/v1"
TOML

SECRET_CID="SECRET_CLIENT_ID_NEVER_PRINT_12345"
SECRET_CSEC="SECRET_CLIENT_SECRET_NEVER_PRINT_67890"
SECRET_TOK="SECRET_OAUTH_TOKEN_NEVER_PRINT_ABCDE"
cat > "$fake_home/.config/rclone/rclone.conf" <<EOF
[gdrive-main]
type = drive
client_id = $SECRET_CID
client_secret = $SECRET_CSEC
token = {"access_token":"$SECRET_TOK"}

[gcs-bare]
type = google cloud storage
EOF

# 2. Fake gcloud binary on PATH.
cat > "$fake_bin/gcloud" <<'SH'
#!/usr/bin/env bash
if [ "$1" = "storage" ] && [ "${2:-}" = "--help" ]; then
  echo "gcloud storage help"
  exit 0
fi
if [ "$1" = "auth" ] && [ "${2:-}" = "list" ]; then
  echo "operator@example.org"
  exit 0
fi
if [ "$1" = "storage" ] && [ "${2:-}" = "cp" ]; then
  printf '%s -> %s\n' "$3" "$4" > "$(dirname "$0")/copied.log"
  exit 0
fi
exit 1
SH
chmod +x "$fake_bin/gcloud"

# 3. Test `status --json` and verify ZERO secret leakage!
status_json=$(HOME="$fake_home" PATH="$fake_bin:$PATH" "$ap_drive" status --json)
for secret in "$SECRET_CID" "$SECRET_CSEC" "$SECRET_TOK" "operator@example.org"; do
  if printf '%s' "$status_json" | grep -qF "$secret"; then
    echo "FAIL: secret leaked in status --json: $secret" >&2
    exit 1
  fi
done

python3 -I -B - "$status_json" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["mcp_configs"]["claude"]["managed_drive_mcp"] is True, d
assert d["mcp_configs"]["claude"]["managed_notebook_mcp"] is True, d
assert d["mcp_configs"]["gemini"]["managed_drive_mcp"] is False, d
assert d["mcp_configs"]["gemini"]["managed_notebook_mcp"] is False, d
assert d["mcp_configs"]["codex"]["managed_drive_mcp"] is True, d
assert d["mcp_configs"]["codex"]["managed_notebook_mcp"] is False, d
assert d["gcloud"]["available"] is True and d["gcloud"]["storage_ready"] is True, d
assert d["gcloud"]["active_accounts_count"] == 1, d
assert d["gcloud"]["active_account_masked"] == "o***@example.org", d
remotes = {r["name"]: r for r in d["rclone"]["remotes"]}
assert remotes["gdrive-main"]["has_client_id"] is True, remotes
assert remotes["gcs-bare"]["has_client_id"] is False, remotes
PY

# 4. Test plain-text `status` and verify ZERO secret leakage!
status_text=$(HOME="$fake_home" PATH="$fake_bin:$PATH" "$ap_drive" status)
for secret in "$SECRET_CID" "$SECRET_CSEC" "$SECRET_TOK" "operator@example.org"; do
  if printf '%s' "$status_text" | grep -qF "$secret"; then
    echo "FAIL: secret leaked in status text: $secret" >&2
    exit 1
  fi
done
printf '%s' "$status_text" | grep -q "claude: drive=configured notebook=configured"
printf '%s' "$status_text" | grep -q "gdrive-main (drive): has_client_id=True"

# 5. Test `offload --dry-run` computes exact sha256 without invoking gcloud cp.
sample="$tmp/archive.bin"
printf 'wave-d-offload-payload\n' > "$sample"
expected_sha=$(sha256sum "$sample" | awk '{print $1}')

dry_json=$(HOME="$fake_home" PATH="$fake_bin:$PATH" "$ap_drive" offload "$sample" gs://test-bucket/backups/archive.bin --dry-run)
[ ! -f "$fake_bin/copied.log" ] || { echo "FAIL: dry-run invoked gcloud cp" >&2; exit 1; }
python3 -I -B - "$dry_json" "$expected_sha" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["mode"] == "dry_run", d
assert d["sha256"] == sys.argv[2], d
assert d["destination"] == "gs://test-bucket/backups/archive.bin", d
assert d["gcloud_available"] is True, d
PY

# 6. Test `offload` executes gcloud storage cp.
exec_json=$(HOME="$fake_home" PATH="$fake_bin:$PATH" "$ap_drive" offload "$sample" gs://test-bucket/backups/archive.bin)
[ -f "$fake_bin/copied.log" ] || { echo "FAIL: offload did not invoke gcloud cp" >&2; exit 1; }
python3 -I -B - "$exec_json" "$expected_sha" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["mode"] == "executed" and d["status"] == "ok" and d["sha256"] == sys.argv[2], d
PY

# 7. Invalid destination is refused with exit 2.
if HOME="$fake_home" PATH="$fake_bin:$PATH" "$ap_drive" offload "$sample" https://not-gcs/x >/dev/null 2>&1; then
  echo "FAIL: expected non-gs:// URI to fail" >&2
  exit 1
fi

# 8. Unconfigured synthetic /.agy-accounts/ HOME must NOT promote to /root.
synth_agy="$tmp/synthetic/.agy-accounts/a"
mkdir -p "$synth_agy"
policy_json="$tmp/policy.json"
printf '{"accounts":{"agy":["%s/real-agy"]}}\n' "$tmp" > "$policy_json"
synth_status=$(HOME="$synth_agy" AP_POLICY_FILE="$policy_json" PATH="$fake_bin:$PATH" "$ap_drive" status --json)
python3 -I -B - "$synth_status" "$synth_agy" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
assert d["host_home"] == sys.argv[2], f"unexpected host_home promotion: {d['host_home']}"
PY

echo "test-ap-drive: ok"
