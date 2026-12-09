#!/usr/bin/env bash
# Monthly restore drill for encrypted Ontology store backups (deploy/README.md, "Monthly restore drill").
#
# Takes the newest work-*.sqlite.gpg from the rclone remote named in AP_BACKUP_CONFIG
# (default /etc/agent-platform/backup.json), sweeps any stale ap-restore-drill.* directories
# under AP_DRILL_SHM_BASE (default /dev/shm) left by a prior killed run, fetches the decryption key
# from Google Secret Manager (default secret vps-store-backup-key-2026-12 in project
# project-7a7ef156-6ea9-43dd-a46) into an ephemeral 0700 directory under AP_DRILL_SHM_BASE (removed
# on every exit and by ExecStopPost for the unit), decrypts and verifies:
#   1. SHA-256 12-hex prefix matches the remote backup filename,
#   2. PRAGMA integrity_check returns exactly "ok",
#   3. row counts of heads, history, and action_log are readable,
#   4. compares SHA-256 and row counts with the newest local plain backup when one exists.
# Cleans up /dev/shm, then records one eval_run (suite backup-restore-drill, effort deterministic)
# through `ont action apply` (action record_eval_run, role from ONT_ROLE, default measure).
#
# Exits 0 only when the drill and eval_run recording both succeed; exits non-zero on any failure so
# ap watch's `services` detector opens `failed ap-restore-drill.service`
# (palantir/docs/foundry/health-checks/checks-reference.md:52-53).
# Never prints or writes credentials or secret material outside the ephemeral 0700 /dev/shm directory.
set -euo pipefail
umask 077

cfg=${AP_BACKUP_CONFIG-/etc/agent-platform/backup.json}
secret=${AP_DRILL_SECRET:-vps-store-backup-key-2026-12}
project=${AP_DRILL_PROJECT:-project-7a7ef156-6ea9-43dd-a46}
shm_base=${AP_DRILL_SHM_BASE-/dev/shm}
while [ "${shm_base%/}" != "$shm_base" ]; do shm_base=${shm_base%/}; done
ont_bin=${ONT_BIN:-ont}
ont_role=${ONT_ROLE:-measure}

[ -n "$cfg" ] || { echo "refuse: AP_BACKUP_CONFIG is empty" >&2; exit 2; }
[ -n "$secret" ] && [ -n "$project" ] || { echo "refuse: secret or project is empty" >&2; exit 2; }
[ -n "$shm_base" ] && [[ "$shm_base" = /* ]] && [ -d "$shm_base" ] || { echo "refuse: AP_DRILL_SHM_BASE is invalid" >&2; exit 2; }

# Validate backup.json (same contract as scripts/backup-store.sh); remote is required for a drill.
mapfile -t cfgv < <(python3 -I -c '
import json, os, re, sys
p = sys.argv[1]
assert os.path.isfile(p), "missing"
d = json.load(open(p, encoding="utf-8"))
assert isinstance(d, dict)
store = d.get("store", "/var/lib/ontology-platform/ont/v2")
assert isinstance(store, str) and store and store.startswith("/") and not re.search(r"[\x00-\x1f]", store), "store"
remote = d.get("remote") or ""
assert isinstance(remote, str) and remote != "" and re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]*:[A-Za-z0-9_./-]*", remote) and ".." not in remote, "remote"
print(store, remote, sep="\n")
' "$cfg" 2> /dev/null) || { echo "refuse: backup settings invalid or remote missing" >&2; exit 2; }
[ "${#cfgv[@]}" -eq 2 ] || { echo "refuse: backup settings invalid" >&2; exit 2; }
store=${cfgv[0]}
remote=${cfgv[1]}

at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
stamp=$(date -u +%Y%m%dT%H%M%SZ)

work_dir=""
cleanup() {
  if [ -n "${work_dir:-}" ] && [ -d "$work_dir" ]; then
    if [ -d "$work_dir/gnupg" ]; then
      GNUPGHOME="$work_dir/gnupg" gpgconf --kill gpg-agent > /dev/null 2>&1 || true
      GNUPGHOME="$work_dir/gnupg" gpgconf --kill all > /dev/null 2>&1 || true
    fi
    rm -rf -- "$work_dir"
  fi
}
trap cleanup EXIT

fail_code=""
remote_file=""
sha_prefix=""
integrity=""
inspect_json=""

# Sweep any stale ap-restore-drill.* directories under shm_base left by a prior SIGKILL or OOM run.
# ap-restore-drill.service is Type=oneshot on /dev/shm; tests and concurrent callers isolate via AP_DRILL_SHM_BASE.
for stale_dir in "$shm_base"/ap-restore-drill.*; do
  [ -e "$stale_dir" ] || [ -L "$stale_dir" ] || continue
  if [ ! -L "$stale_dir" ] && [ -d "$stale_dir/gnupg" ]; then
    GNUPGHOME="$stale_dir/gnupg" gpgconf --kill gpg-agent > /dev/null 2>&1 || true
    GNUPGHOME="$stale_dir/gnupg" gpgconf --kill all > /dev/null 2>&1 || true
  fi
  rm -rf -- "$stale_dir"
done

# Ephemeral 0700 directory strictly under shm_base (default /dev/shm); never touches root's ~/.gnupg or persistent disk.
if ! work_dir=$(mktemp -d "$shm_base/ap-restore-drill.XXXXXX" 2> /dev/null); then
  fail_code=shm_unavailable
else
  chmod 0700 -- "$work_dir"
  mkdir -m 0700 -- "$work_dir/gnupg"
fi

base=$remote
case "$base" in *:|*/) ;; *) base=$base/ ;; esac

# 1. Locate newest work-*.sqlite.gpg on remote.
if [ -z "$fail_code" ]; then
  if listing=$(rclone lsf "$remote" --include 'work-*.sqlite.gpg' 2> /dev/null); then
    remote_file=$(printf '%s\n' "$listing" \
      | grep -E '^work-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite\.gpg$' \
      | LC_ALL=C sort \
      | tail -n 1 || true)
    if [ -z "$remote_file" ]; then
      fail_code=no_remote_backup
    fi
  else
    fail_code=remote_list_failed
  fi
fi

# 2. Download encrypted backup into /dev/shm work directory.
if [ -z "$fail_code" ]; then
  if ! rclone copyto "${base}${remote_file}" "$work_dir/backup.sqlite.gpg" > /dev/null 2>&1 \
    || [ ! -s "$work_dir/backup.sqlite.gpg" ]; then
    fail_code=remote_copy_failed
  fi
fi

# 3. Fetch decryption key from Secret Manager into ephemeral /dev/shm GNUPGHOME (never echoed or written elsewhere).
if [ -z "$fail_code" ]; then
  if ! (gcloud secrets versions access latest --secret "$secret" --project "$project" 2> /dev/null \
    | GNUPGHOME="$work_dir/gnupg" gpg --batch --no-tty --quiet --import > /dev/null 2>&1); then
    fail_code=key_import_failed
  fi
fi

# 4. Decrypt backup inside /dev/shm.
# One retry after restarting this drill's own agent: on CI's GnuPG 2.4.8 the first decrypt of a run
# that waited beside another drill answered "Bad secret key" with the key imported (cause unknown).
decrypt_once() {
  GNUPGHOME="$work_dir/gnupg" gpg --batch --no-tty --quiet --yes --output "$work_dir/work.sqlite" \
    --decrypt "$work_dir/backup.sqlite.gpg" < /dev/null > /dev/null 2> "$work_dir/gpg-decrypt.err" \
    && [ -s "$work_dir/work.sqlite" ]
}
if [ -z "$fail_code" ]; then
  if ! decrypt_once; then
    # gpg's own diagnostics (no key material) go to stderr so a failed attempt names its cause.
    tail -n 3 -- "$work_dir/gpg-decrypt.err" | sed 's/^/restore-drill: gpg: /' >&2 || true
    printf 'restore-drill: secret keys %s, key files %s; restarting the agent and retrying once\n' \
      "$(GNUPGHOME="$work_dir/gnupg" gpg --batch --list-secret-keys --with-colons 2> /dev/null | grep -c '^sec' || true)" \
      "$(find "$work_dir/gnupg/private-keys-v1.d" -type f 2> /dev/null | wc -l)" >&2 || true
    GNUPGHOME="$work_dir/gnupg" gpgconf --kill gpg-agent > /dev/null 2>&1 || true
    if ! decrypt_once; then
      fail_code=decrypt_failed
      tail -n 3 -- "$work_dir/gpg-decrypt.err" | sed 's/^/restore-drill: gpg retry: /' >&2 || true
    fi
  fi
fi

# 5. Verify SHA-256 12-hex prefix against remote filename.
actual_sha=""
if [ -z "$fail_code" ]; then
  actual_sha=$(sha256sum -- "$work_dir/work.sqlite" 2> /dev/null | cut -c1-64 || true)
  sha_prefix=$(printf '%s' "$remote_file" | sed -E 's/^work-[0-9]{8}T[0-9]{6}Z-([0-9a-f]{12})\.sqlite\.gpg$/\1/')
  if [ "${#actual_sha}" -ne 64 ] || [ "${actual_sha:0:12}" != "$sha_prefix" ]; then
    fail_code=sha_prefix_mismatch
  fi
fi

# 6. Run PRAGMA integrity_check, count heads/history/action_log, and compare with newest local plain backup.
if [ -z "$fail_code" ]; then
  if inspect_json=$(python3 -I - "$work_dir/work.sqlite" "$actual_sha" "$store/backup" <<'PY'
import hashlib, json, os, re, sqlite3, sys

restored_path, restored_sha, backup_dir = sys.argv[1], sys.argv[2], sys.argv[3]
TABLES = ("heads", "history", "action_log")

def file_sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

def read_counts(path):
    con = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=5.0)
    try:
        integrity_rows = con.execute("PRAGMA integrity_check").fetchall()
        integrity = "ok" if integrity_rows == [("ok",)] else "; ".join(str(r[0]) for r in integrity_rows)
        counts = {}
        for t in TABLES:
            counts[t] = int(con.execute(f"SELECT COUNT(*) FROM {t}").fetchone()[0])
        return integrity, counts
    finally:
        con.close()

try:
    integrity, counts = read_counts(restored_path)
except Exception as exc:
    print(json.dumps({"ok": False, "code": "sqlite_inspect_failed", "integrity": str(exc)}))
    sys.exit(0)

if integrity != "ok":
    print(json.dumps({"ok": False, "code": "integrity_failed", "integrity": integrity, "counts": counts}))
    sys.exit(0)

local_path = None
if os.path.isdir(backup_dir):
    entries = os.listdir(backup_dir)
    stamped = sorted(n for n in entries if re.fullmatch(r"work-[0-9]{8}T[0-9]{6}Z\.sqlite", n))
    if stamped:
        local_path = os.path.join(backup_dir, stamped[-1])
    else:
        others = [os.path.join(backup_dir, n) for n in entries if re.fullmatch(r"work-.+\.sqlite", n) and n != "work-install.sqlite"]
        if others:
            local_path = max(others, key=lambda p: os.path.getmtime(p))

local_name = None
local_sha_match = None
local_counts = None
code = None
ok = True

if local_path and os.path.isfile(local_path):
    local_name = os.path.basename(local_path)
    try:
        local_sha = file_sha256(local_path)
        local_sha_match = (local_sha == restored_sha)
        _, local_counts = read_counts(local_path)
        if local_sha_match and counts != local_counts:
            ok = False
            code = "local_count_mismatch"
        elif local_counts["heads"] > 0 and counts["heads"] == 0:
            ok = False
            code = "empty_remote_db"
    except Exception:
        # A missing/unreadable local plain backup must not hide an intact remote restore.
        local_sha_match = None
        local_counts = None

print(json.dumps({
    "ok": ok,
    "code": code,
    "integrity": integrity,
    "counts": counts,
    "local_backup": local_name,
    "local_sha_match": local_sha_match,
    "local_counts": local_counts,
}))
PY
  ); then
    read -r inspect_ok inspect_code integrity < <(python3 -I -c '
import json, sys
d = json.loads(sys.argv[1])
print("1" if d.get("ok") else "0", d.get("code") or "-", d.get("integrity") or "-")
' "$inspect_json")
    if [ "$inspect_ok" != "1" ]; then
      fail_code=${inspect_code}
      [ "$fail_code" != "-" ] || fail_code=sqlite_inspect_failed
    fi
  else
    fail_code=sqlite_inspect_failed
  fi
fi

# 7. Remove ephemeral key material and decrypted database from /dev/shm before recording to the store.
cleanup
work_dir=""

# 8. Record one eval_run (suite backup-restore-drill, effort deterministic) through ont.
if [ -z "$fail_code" ]; then
  drill_passed=1
  drill_failed=0
  score_bps=10000
else
  drill_passed=0
  drill_failed=1
  score_bps=0
fi

eval_recorded=false
if python3 -I - "$ont_bin" "$store" "$ont_role" "drill-${stamp}-$$" "$drill_passed" "$drill_failed" "$score_bps" <<'PY'
import json, os, subprocess, sys

ont_bin, store, role, req_id = sys.argv[1:5]
passed, failed, score_bps = int(sys.argv[5]), int(sys.argv[6]), int(sys.argv[7])

body = {
    "action_type": "record_eval_run",
    "request_id": req_id,
    "agent": "ap-restore-drill",
    "session": "ap-restore-drill",
    "role": role,
    "parameters": {
        "suite": "backup-restore-drill",
        "target_model": "work-sqlite",
        "effort": "deterministic",
        "passed": passed,
        "failed": failed,
        "stopped": 0,
        "score_bps": score_bps,
        "cost_usd_micros": 0,
    },
}
env = {k: v for k, v in os.environ.items() if k not in ("ONT_AGENT", "ONT_ROLE")}
proc = subprocess.run(
    [ont_bin, "--store", store, "action", "apply", "--client", "ap-restore-drill"],
    input=json.dumps(body),
    text=True,
    capture_output=True,
    env=env,
    timeout=30,
    check=False,
)
if proc.returncode != 0:
    sys.exit(1)
try:
    reply = json.loads(proc.stdout)
except Exception:
    sys.exit(1)
if reply.get("status") != "ok":
    sys.exit(1)
outcome = (reply.get("result") or {}).get("outcome")
if outcome not in ("applied", "already_applied"):
    sys.exit(1)
PY
then
  eval_recorded=true
elif [ -z "$fail_code" ]; then
  fail_code=record_eval_failed
fi

# Emit one compact JSON summary line (no secrets or raw command stderr).
python3 -I - "$at" "$fail_code" "$remote_file" "$sha_prefix" "$inspect_json" "$eval_recorded" <<'PY'
import json, sys

at, fail_code, remote_file, sha_prefix, inspect_raw, eval_rec = sys.argv[1:7]
insp = json.loads(inspect_raw) if inspect_raw else {}
out = {
    "at": at,
    "suite": "backup-restore-drill",
    "status": "ok" if not fail_code else "failed",
    "code": fail_code or None,
    "remote_file": remote_file or None,
    "sha256_prefix": sha_prefix or None,
    "integrity": insp.get("integrity"),
    "counts": insp.get("counts"),
    "local_backup": insp.get("local_backup"),
    "local_sha_match": insp.get("local_sha_match"),
    "local_counts": insp.get("local_counts"),
    "eval_run_recorded": (eval_rec == "true"),
}
print(json.dumps(out, separators=(",", ":")))
PY

if [ -n "$fail_code" ]; then
  exit 1
fi
exit 0
