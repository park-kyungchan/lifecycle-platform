#!/usr/bin/env bash
# Monthly restore drill for encrypted Ontology store backups (deploy/README.md, "Monthly restore drill").
#
# Takes the newest <domain>-*.sqlite.gpg (AP_DRILL_DOMAIN, default work) from the rclone remote named in AP_BACKUP_CONFIG
# (default /etc/agent-platform/backup.json); for a store whose marker names PostgreSQL the newest pg-hot-*.dump.gpg, or
# pg-<database>-*.dump.gpg when the marker's database is not `corpus`, failing remote_backup_old when the newest remote
# copy is older than 26 hours, remote_backup_future when its stamp lies more than 1 hour in the future, or
# remote_stamp_invalid when its stamp cannot be parsed. On PostgreSQL the dump is restored
# by `ap-pg restore` into a scratch database (owned by ont_engine for `corpus`, by postgres and closed to ont_engine for
# a private database). It sweeps any stale ap-restore-drill.* directories
# under AP_DRILL_SHM_BASE (default /dev/shm) left by a prior killed run, fetches the decryption key
# from Google Secret Manager (default secret vps-store-backup-key-2026-12 in project
# project-7a7ef156-6ea9-43dd-a46) into an ephemeral 0700 directory under AP_DRILL_SHM_BASE (removed
# on every exit and by ExecStopPost for the unit), decrypts and verifies:
#   1. SHA-256 12-hex prefix matches the remote backup filename,
#   2. PRAGMA integrity_check returns exactly "ok",
#   3. on SQLite, row counts of heads, history, and action_log are readable; on PostgreSQL, every table (relkind r or p)
#      outside pg_catalog, information_schema, pg_toast (and public for hot dumps) is counted in the scratch database,
#   4. on SQLite, compares SHA-256 and row counts with the newest local plain backup when one exists; on PostgreSQL,
#      compares the restored table counts both ways with <database>.counts.json from the dump tar (failing
#      restored_counts_differ, dump_counts_missing or dump_counts_invalid) and fills local_counts from it,
#   5. when the store's archive directory (backup.json member `archive`; absent, /var/lib/agent-platform/store-archive
#      for the default store and none for another) holds an archived row: reads one row back from the newest
#      segment, decompressed whole; a segment it cannot read fails the drill (archive_read_failed),
#   6. with AP_DRILL_ONLY=live-copy (domain `work` and database `corpus` on PostgreSQL only; second ExecStart= of ap-live-copy.service), runs only checks,
#      /dev/shm directory, ephemeral key import, stream verification of the newest live-copy-*.tar.gz.gpg from
#      <remote>:vps-live-copy-enc (remote size/MD5, filename SHA-256 prefix, RESTORE.txt, archive-state/log.jsonl
#      and host-state/ without unpacking to disk), cleanup, and one JSON line (no eval_run; failing live_copy_old
#      when >26 hours old or live_copy_unreadable). Without AP_DRILL_ONLY, skips the live copy; any other value is refused.
# Cleans up /dev/shm, then records one eval_run (suite backup-restore-drill, effort deterministic)
# through `ont action apply` (action record_eval_run, role from ONT_ROLE, default measure) in the store of the settings,
# or in the one that AP_DRILL_RECORD_STORE names: the store of the Academy has no such action.
#
# Exits 0 only when the drill and eval_run recording both succeed; exits non-zero on any failure so
# ap watch's `services` detector opens `failed ap-restore-drill.service` (the store of the work) or
# `failed ap-restore-drill-academy.service` (the Academy's, a unit of its own: neither hides the other)
# (palantir/docs/foundry/health-checks/checks-reference.md:52-53).
# Never prints or writes credentials or secret material outside the ephemeral 0700 /dev/shm directory.
#
# A drill whose copies lie on PostgreSQL holds $AP_PG_DIR/restore-drill-<database>.lock from before its sweep to its end, so
# neither a second drill of that database nor `ap-academy-move back --everything` drops the copy it is reading. It waits
# AP_DRILL_LOCK_WAIT seconds for it (default 300), then fails with drill_running; lock_unavailable when it cannot be opened.
set -euo pipefail
umask 077

only=""
if [ -n "${AP_DRILL_ONLY+x}" ]; then
  case "$AP_DRILL_ONLY" in
    live-copy) only=live-copy ;;
    *) echo "refuse: AP_DRILL_ONLY is invalid" >&2; exit 2 ;;
  esac
fi

cfg=${AP_BACKUP_CONFIG-/etc/agent-platform/backup.json}
secret=${AP_DRILL_SECRET:-vps-store-backup-key-2026-12}
project=${AP_DRILL_PROJECT:-project-7a7ef156-6ea9-43dd-a46}
shm_base=${AP_DRILL_SHM_BASE-/dev/shm}
domain=${AP_DRILL_DOMAIN:-work}
while [ "${shm_base%/}" != "$shm_base" ]; do shm_base=${shm_base%/}; done
ont_bin=${ONT_BIN:-ont}
ont_role=${ONT_ROLE:-measure}
pg_container=${AP_PG_CONTAINER:-ap-pg}
pg_dir=${AP_PG_DIR:-/var/lib/agent-platform/pg}
ap_pg_cmd=()
if [ -n "${AP_PG_BIN:-}" ]; then
  ap_pg_cmd=("$AP_PG_BIN")
elif [ -f "$(dirname -- "${BASH_SOURCE[0]}")/ap-pg" ]; then
  ap_pg_cmd=(python3 -I -B "$(dirname -- "${BASH_SOURCE[0]}")/ap-pg")
elif [ -f /root/workspace/platforms/lifecycle-platform/scripts/ap-pg ]; then
  ap_pg_cmd=(python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg)
fi

[ -n "$cfg" ] || { echo "refuse: AP_BACKUP_CONFIG is empty" >&2; exit 2; }
[ -n "$secret" ] && [ -n "$project" ] || { echo "refuse: secret or project is empty" >&2; exit 2; }
[ -n "$shm_base" ] && [[ "$shm_base" = /* ]] && [ -d "$shm_base" ] || { echo "refuse: AP_DRILL_SHM_BASE is invalid" >&2; exit 2; }

[[ "$domain" =~ ^[a-z][a-z0-9_]{0,63}$ ]] || { echo "refuse: AP_DRILL_DOMAIN is invalid" >&2; exit 2; }
if [ "$only" = live-copy ] && [ "$domain" != work ]; then
  echo "refuse: AP_DRILL_ONLY=live-copy requires AP_DRILL_DOMAIN=work" >&2
  exit 2
fi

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
# The archive directory of the store: the member `archive`, else the directory of the timer for the default store only.
archive = d.get("archive", "/var/lib/agent-platform/store-archive" if store == "/var/lib/ontology-platform/ont/v2" else "")
assert isinstance(archive, str) and (archive == "" or archive.startswith("/") and not re.search(r"[\x00-\x1f]", archive)), "archive"
print(store, remote, archive, sep="\n")
' "$cfg" 2> /dev/null) || { echo "refuse: backup settings invalid or remote missing" >&2; exit 2; }
[ "${#cfgv[@]}" -eq 3 ] || { echo "refuse: backup settings invalid" >&2; exit 2; }
store=${cfgv[0]}
remote=${cfgv[1]}
archive_dir=${cfgv[2]}
record_store=${AP_DRILL_RECORD_STORE:-$store}

# Parse `<store>/backend.json` using the `engine/crates/ont/src/backend.rs` R36-R37 contract.
mapfile -t bkv < <(python3 -I -c '
import json, os, re, stat, sys
from pathlib import Path

store = Path(sys.argv[1])
if not store.is_dir():
    print("sqlite", "", "", sep="\n")
    sys.exit(0)
marker = store / "backend.json"
MARKER_MAX_BYTES = 4096
SCHEMA_NAME_RE = re.compile(r"^[a-z][a-z0-9_]{0,63}\Z")
PG_MARKER_KEYS = frozenset({"backend", "socket_dir", "port", "database", "user", "domains"})
DOMAIN_MARKER_KEYS = frozenset({"name", "pg_schema"})

def no_dupes(pairs):
    obj = {}
    for k, v in pairs:
        if k in obj:
            raise ValueError("duplicate key")
        obj[k] = v
    return obj

try:
    st = os.lstat(marker)
except FileNotFoundError:
    print("sqlite", "", "", sep="\n")
    sys.exit(0)
except OSError:
    sys.exit(2)
if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode) or st.st_size > MARKER_MAX_BYTES:
    sys.exit(2)
flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NONBLOCK", 0)
try:
    fd = os.open(marker, flags)
except OSError:
    sys.exit(2)
try:
    fst = os.fstat(fd)
    if not stat.S_ISREG(fst.st_mode):
        sys.exit(2)
    chunks = []
    total = 0
    while total <= MARKER_MAX_BYTES:
        chunk = os.read(fd, MARKER_MAX_BYTES + 1 - total)
        if not chunk:
            break
        chunks.append(chunk)
        total += len(chunk)
    if total > MARKER_MAX_BYTES:
        sys.exit(2)
    raw = b"".join(chunks)
finally:
    os.close(fd)
data = json.loads(raw.decode("utf-8"), object_pairs_hook=no_dupes)
if not isinstance(data, dict):
    sys.exit(2)
backend = data.get("backend")
if backend == "sqlite":
    if set(data.keys()) != {"backend"}:
        sys.exit(2)
    print("sqlite", "", "", sep="\n")
    sys.exit(0)
if backend != "postgresql" or set(data.keys()) != PG_MARKER_KEYS:
    sys.exit(2)
socket_dir = data["socket_dir"]
if not isinstance(socket_dir, str) or not socket_dir.startswith("/") or len(socket_dir) > 255 or "\0" in socket_dir:
    sys.exit(2)
port = data["port"]
if type(port) is not int or not (1 <= port <= 65535):
    sys.exit(2)
database, user = data["database"], data["user"]
if not (isinstance(database, str) and SCHEMA_NAME_RE.fullmatch(database)):
    sys.exit(2)
if not (isinstance(user, str) and SCHEMA_NAME_RE.fullmatch(user)):
    sys.exit(2)
items = data["domains"]
if not isinstance(items, list) or not items:
    sys.exit(2)
domains_seen, schemas_seen, schemas = set(), set(), []
for item in items:
    if not isinstance(item, dict) or set(item.keys()) != DOMAIN_MARKER_KEYS:
        sys.exit(2)
    name, pg_schema = item["name"], item["pg_schema"]
    if not (isinstance(name, str) and SCHEMA_NAME_RE.fullmatch(name)):
        sys.exit(2)
    if not (isinstance(pg_schema, str) and SCHEMA_NAME_RE.fullmatch(pg_schema)):
        sys.exit(2)
    if name in domains_seen or pg_schema in schemas_seen:
        sys.exit(2)
    domains_seen.add(name)
    schemas_seen.add(pg_schema)
    schemas.append(pg_schema)
print("postgresql", database, ",".join(schemas), sep="\n")
' "$store" 2> /dev/null) || { echo "refuse: backend marker invalid" >&2; exit 2; }
[ "${#bkv[@]}" -eq 3 ] || { echo "refuse: backend marker invalid" >&2; exit 2; }
store_backend=${bkv[0]}
pg_database=${bkv[1]}
pg_schemas_csv=${bkv[2]}
# The kind in the name of a dump, as scripts/backup-store.sh and ap-pg write it, and the directory of the plain dumps.
pg_kind=hot; pg_dumps=$pg_dir/dumps; drill_db=rehearse_drill_
if [ "$store_backend" = postgresql ] && [ "$pg_database" != corpus ]; then
  pg_kind=$pg_database; pg_dumps=$pg_dir/dumps-$pg_database; drill_db=rehearse_drill_${pg_database}_
fi
if [ "$only" = live-copy ] && [ "$store_backend" = postgresql ] && [ "$pg_database" != corpus ]; then
  echo "refuse: AP_DRILL_ONLY=live-copy requires database corpus" >&2
  exit 2
fi
if [ -z "$only" ] && [ "$store_backend" = postgresql ] && [ "${#ap_pg_cmd[@]}" -eq 0 ]; then
  echo "refuse: ap-pg script not found" >&2
  exit 2
fi

at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
stamp=$(date -u +%Y%m%dT%H%M%SZ)

work_dir=""
scratch_db=""
cleanup() {
  if [ -n "${scratch_db:-}" ] && [ "${#ap_pg_cmd[@]}" -gt 0 ]; then
    "${ap_pg_cmd[@]}" scratch-drop "$scratch_db" > /dev/null 2>&1 || true
    scratch_db=""
  fi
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
# Each unit is Type=oneshot; the Academy's has a /dev/shm of its own, tests and concurrent callers an AP_DRILL_SHM_BASE.
for stale_dir in "$shm_base"/ap-restore-drill.*; do
  [ -e "$stale_dir" ] || [ -L "$stale_dir" ] || continue
  if [ ! -L "$stale_dir" ] && [ -d "$stale_dir/gnupg" ]; then
    GNUPGHOME="$stale_dir/gnupg" gpgconf --kill gpg-agent > /dev/null 2>&1 || true
    GNUPGHOME="$stale_dir/gnupg" gpgconf --kill all > /dev/null 2>&1 || true
  fi
  rm -rf -- "$stale_dir"
done

# Sweep the stale scratch databases that a prior SIGKILL, OOM, or timeout of this very drill left on PostgreSQL. The name
# tells whose they are: the other drill may be running on the same server. A private store that went back to SQLite may
# have left one too, a full copy of its data, and no marker names its database any more: the file of ap-pg does.
sweep=""
if [ -n "$only" ]; then
  :
elif [ "$store_backend" = postgresql ]; then
  sweep=$drill_db
elif [ "${#ap_pg_cmd[@]}" -gt 0 ]; then
  sweep=$(python3 -I -c 'import json, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
if sys.argv[2].startswith(d["domain_prefix"]): print("rehearse_drill_" + d["database"] + "_")' \
    "$(dirname -- "${BASH_SOURCE[0]}")/../engine/crates/ont-pg/private-database.json" "$domain" 2> /dev/null) || sweep=""
fi
if [ -n "$sweep" ]; then
  lock_name=${sweep#rehearse_drill_}; lock_name=${lock_name%_}
  lock_code=""
  if ! { exec {lock_fd}>> "$pg_dir/restore-drill-${lock_name:-corpus}.lock"; } 2> /dev/null; then
    lock_code=lock_unavailable
  elif ! flock -w "${AP_DRILL_LOCK_WAIT:-300}" "$lock_fd"; then
    lock_code=drill_running
  fi
  if [ -n "$lock_code" ]; then
    # Somebody else may be reading those copies. A drill of a SQLite file makes none itself, so it goes on without a sweep.
    sweep=""
    [ "$store_backend" != postgresql ] || fail_code=$lock_code
  fi
fi
if [ -n "$sweep" ]; then
  if stale_dbs=$(docker exec --user postgres -i "$pg_container" \
    psql -X -q -v ON_ERROR_STOP=1 -A -t -U postgres -d postgres \
    <<< "SELECT datname FROM pg_database WHERE datname LIKE 'rehearse_drill_%' ORDER BY datname;" 2> /dev/null); then
    while IFS= read -r stale_db; do
      [[ "$stale_db" =~ ^${sweep}[0-9]{8}t[0-9]{6}z$ ]] || continue
      "${ap_pg_cmd[@]}" scratch-drop "$stale_db" > /dev/null 2>&1 || true
    done <<< "$stale_dbs"
  fi
fi

# Ephemeral 0700 directory strictly under shm_base (default /dev/shm); never touches root's ~/.gnupg or persistent disk.
if ! work_dir=$(mktemp -d "$shm_base/ap-restore-drill.XXXXXX" 2> /dev/null); then
  fail_code=${fail_code:-shm_unavailable}
else
  chmod 0700 -- "$work_dir"
  mkdir -m 0700 -- "$work_dir/gnupg"
fi

# Best-effort pre-launch of gpg-agent inside the ephemeral GNUPGHOME before running gpg,
# reducing autostart races under concurrent CPU load while remaining compatible with callers
# that provide fake gpg/gpgconf binaries or paths without a live gpg-agent.
warm_gpg_agent() {
  local homedir=$1
  env -u GPG_AGENT_INFO -u GPG_TTY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
    GNUPGHOME="$homedir" gpgconf --launch gpg-agent > /dev/null 2>&1 || true
}

# Fetch decryption key from Secret Manager into ephemeral /dev/shm GNUPGHOME (never echoed or written elsewhere).
import_key() {
  if ! gcloud secrets versions access latest --secret "$secret" --project "$project" > "$work_dir/key.asc" 2> /dev/null \
    || [ ! -s "$work_dir/key.asc" ]; then
    rm -f -- "$work_dir/key.asc"
    fail_code=key_import_failed
    return 1
  fi
  local imported=0 attempt
  for attempt in 1 2 3; do
    warm_gpg_agent "$work_dir/gnupg"
    if env -u GPG_AGENT_INFO -u GPG_TTY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
      GNUPGHOME="$work_dir/gnupg" gpg --batch --no-tty --quiet \
      --ignore-time-conflict --ignore-valid-from \
      --import < "$work_dir/key.asc" > /dev/null 2>&1; then
      imported=1
      break
    fi
    env -u GPG_AGENT_INFO -u GPG_TTY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
      GNUPGHOME="$work_dir/gnupg" gpgconf --kill gpg-agent > /dev/null 2>&1 || true
    sleep 0.2
  done
  rm -f -- "$work_dir/key.asc"
  if [ "$imported" -ne 1 ]; then
    fail_code=key_import_failed
    return 1
  fi
}

if [ "$only" = live-copy ]; then
  live_copy_json=""
  if [ -z "$fail_code" ]; then
    import_key || true
  fi
  if [ -z "$fail_code" ]; then
    warm_gpg_agent "$work_dir/gnupg"
    live_copy_json=$(python3 -I - "${remote%%:*}:vps-live-copy-enc" "$at" "$work_dir" <<'PY'
import datetime as dt, gzip, hashlib, json, os, re, subprocess, sys, tarfile

live_remote, now_raw, work_dir = sys.argv[1:4]
NAME_RE = re.compile(r"^live-copy-([0-9]{8}T[0-9]{6}Z)-([0-9a-f]{12})\.tar\.gz\.gpg$")
enc_path = os.path.join(work_dir, "live-copy.tar.gz.gpg")

def emit(ok, code=None, reason=None, age_hours=None, size=None, files=None):
    obj = {"ok": ok, **({} if code is None else {"code": code}), **({} if reason is None else {"reason": reason}),
           **({} if age_hours is None else {"age_hours": round(age_hours, 1)}),
           **({} if size is None else {"bytes": size}), **({} if files is None else {"files": files})}
    print(json.dumps(obj, separators=(",", ":")))
    sys.exit(0)

class HashingReader:
    def __init__(self, stream): self.stream, self.h, self.n = stream, hashlib.sha256(), 0
    def read(self, size=-1):
        chunk = self.stream.read(size)
        if chunk: self.h.update(chunk); self.n += len(chunk)
        return chunk

try:
    ls = subprocess.run(["rclone", "lsf", live_remote, "--include", "live-copy-*.tar.gz.gpg", "--format", "hsp", "--hash", "MD5"],
                        stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120, check=False)
    if ls.returncode != 0: emit(False, "live_copy_unreadable", "list_failed")
    records = {}
    for line in ls.stdout.splitlines():
        parts = line.split(";", 2)
        if len(parts) != 3:
            if NAME_RE.fullmatch(line.strip()): emit(False, "live_copy_unreadable", "bad_record")
            continue
        if NAME_RE.fullmatch(parts[2]): records.setdefault(parts[2], []).append((parts[1].strip(), parts[0].strip().lower()))
    if not records: emit(False, "live_copy_unreadable", "no_live_copy")
    name = sorted(records)[-1]
    m = NAME_RE.fullmatch(name)
    try:
        age_s = (dt.datetime.strptime(now_raw, "%Y-%m-%dT%H:%M:%SZ") - dt.datetime.strptime(m.group(1), "%Y%m%dT%H%M%SZ")).total_seconds()
    except ValueError: emit(False, "live_copy_unreadable", "bad_stamp")
    age_h = age_s / 3600.0
    if age_s > 26 * 3600: emit(False, "live_copy_old", "too_old", age_h)  # minutes old nightly; matters for manual runs
    if age_s < -3600: emit(False, "live_copy_unreadable", "future_stamp", age_h)
    rows = records[name]
    try:
        rec_size, rec_md5 = int(rows[0][0]), rows[0][1]
        if rec_size <= 0 or len(rec_md5) != 32 or any(int(s) != rec_size or h != rec_md5 for s, h in rows):
            emit(False, "live_copy_unreadable", "bad_record", age_h)
    except ValueError: emit(False, "live_copy_unreadable", "bad_record", age_h)
    cp = subprocess.run(["rclone", "copyto", f"{live_remote}/{name}", enc_path],
                        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=900, check=False)
    if cp.returncode != 0 or not os.path.isfile(enc_path) or os.path.getsize(enc_path) == 0:
        emit(False, "live_copy_unreadable", "copy_failed", age_h)
    if os.path.getsize(enc_path) != rec_size: emit(False, "live_copy_unreadable", "size_mismatch", age_h)
    with open(enc_path, "rb") as ef:
        if hashlib.file_digest(ef, "md5").hexdigest() != rec_md5: emit(False, "live_copy_unreadable", "md5_mismatch", age_h)
    gpg_env = {k: v for k, v in os.environ.items() if k not in ("GPG_AGENT_INFO", "GPG_TTY", "DISPLAY", "DBUS_SESSION_BUS_ADDRESS")}
    gpg_env["GNUPGHOME"] = os.path.join(work_dir, "gnupg")
    proc = subprocess.Popen(["gpg", "--batch", "--no-tty", "--quiet", "--ignore-time-conflict", "--ignore-valid-from", "--decrypt", enc_path],
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=gpg_env)
    files, seen, tar_err, hr = 0, set(), False, HashingReader(proc.stdout)
    try:
        with gzip.GzipFile(fileobj=hr, mode="rb") as gz:
            with tarfile.open(fileobj=gz, mode="r|") as tf:
                for member in tf:
                    if member.isfile():
                        files += 1
                        if member.name == "RESTORE.txt": seen.add("restore")
                        elif member.name == "archive-state/log.jsonl": seen.add("archive")
                        elif member.name.startswith("host-state/") and member.name != "host-state/ABSENT.txt": seen.add("host")
            while gz.read(65536): pass
    except Exception:
        tar_err = True
    try:
        while hr.read(65536): pass
    except Exception:
        tar_err = True
    finally:
        if proc.stdout is not None: proc.stdout.close()
        try: rc = proc.wait(timeout=30)
        except subprocess.TimeoutExpired: proc.kill(); rc = proc.wait(timeout=5)
    if rc != 0 or hr.n == 0: emit(False, "live_copy_unreadable", "decrypt_failed", age_h)
    if hr.h.hexdigest()[:12] != m.group(2): emit(False, "live_copy_unreadable", "sha_mismatch", age_h)
    if tar_err: emit(False, "live_copy_unreadable", "bad_archive", age_h)
    if len(seen) != 3: emit(False, "live_copy_unreadable", "missing_required", age_h, hr.n, files)
    emit(True, age_hours=age_h, size=hr.n, files=files)
except Exception: emit(False, "live_copy_unreadable", "internal_error")
finally:
    try:
        if os.path.exists(enc_path): os.unlink(enc_path)
    except OSError: pass
PY
    ) || live_copy_json='{"ok":false,"code":"live_copy_unreadable","reason":"internal_error"}'
    live_copy_code=$(python3 -I -c 'import json, sys; d = json.loads(sys.argv[1]); print("" if d.get("ok") is True else (d.get("code") or "live_copy_unreadable"))' "$live_copy_json" 2> /dev/null) || live_copy_code=live_copy_unreadable
    [ -z "$live_copy_code" ] || fail_code=$live_copy_code
  fi
  cleanup
  work_dir=""
  python3 -I - "$at" "$fail_code" "$live_copy_json" <<'PY'
import json, sys

at, fail_code, live_copy_raw = sys.argv[1:4]
try:
    lc = json.loads(live_copy_raw) if live_copy_raw else None
except ValueError:
    lc = None
print(json.dumps({
    "at": at,
    "suite": "live-copy-drill",
    "status": "ok" if not fail_code else "failed",
    "code": fail_code or None,
    "live_copy": lc,
}, separators=(",", ":")))
PY
  [ -z "$fail_code" ] || exit 1
  exit 0
fi

base=$remote
case "$base" in *:|*/) ;; *) base=$base/ ;; esac

# 1. Locate newest backup on remote.
if [ "$store_backend" = postgresql ]; then
  remote_include="pg-$pg_kind-*.dump.gpg"
  remote_re="^pg-$pg_kind-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\\.dump\\.gpg\$"
  enc_local="$work_dir/backup.dump.gpg"
  plain_local="$work_dir/ap-pg-$pg_kind.dump"
else
  remote_include="$domain-*.sqlite.gpg"
  remote_re="^$domain-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\\.sqlite\\.gpg\$"
  enc_local="$work_dir/backup.sqlite.gpg"
  plain_local="$work_dir/$domain.sqlite"
fi

if [ -z "$fail_code" ]; then
  if listing=$(rclone lsf "$remote" --include "$remote_include" 2> /dev/null); then
    remote_file=$(printf '%s\n' "$listing" \
      | grep -E "$remote_re" \
      | LC_ALL=C sort \
      | tail -n 1 || true)
    if [ -z "$remote_file" ]; then
      fail_code=no_remote_backup
    fi
  else
    fail_code=remote_list_failed
  fi
fi

# 1b. Fail if the newest remote backup's UTC stamp is older than 26 hours, more than 1 hour in the future, or unparseable.
if [ -z "$fail_code" ]; then
  age_rc=0
  python3 -I - "$remote_file" "$at" <<'PY' || age_rc=$?
import datetime as dt, re, sys

name, now_raw = sys.argv[1:3]
m = re.search(r"-(\d{8}T\d{6}Z)-[0-9a-f]{12}\.(?:dump|sqlite)\.gpg$", name)
if not m:
    sys.exit(11)
try:
    stamp = dt.datetime.strptime(m.group(1), "%Y%m%dT%H%M%SZ").replace(tzinfo=dt.timezone.utc)
    now = dt.datetime.strptime(now_raw, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=dt.timezone.utc)
except ValueError:
    sys.exit(11)
age = (now - stamp).total_seconds()
if age > 26 * 3600:
    sys.exit(10)
if age < -3600:
    sys.exit(12)
PY
  case "$age_rc" in
    0) ;;
    10) fail_code=remote_backup_old ;;
    12) fail_code=remote_backup_future ;;
    *) fail_code=remote_stamp_invalid ;;
  esac
fi

# 2. Download encrypted backup into /dev/shm work directory.
if [ -z "$fail_code" ]; then
  if ! rclone copyto "${base}${remote_file}" "$enc_local" > /dev/null 2>&1 \
    || [ ! -s "$enc_local" ]; then
    fail_code=remote_copy_failed
  fi
fi

# 3. Fetch decryption key from Secret Manager into ephemeral /dev/shm GNUPGHOME (never echoed or written elsewhere).
if [ -z "$fail_code" ]; then
  import_key || true
fi

# 4. Decrypt backup inside /dev/shm.
if [ -z "$fail_code" ]; then
  warm_gpg_agent "$work_dir/gnupg"
  # gpg's own diagnostics (no key material) go to stderr on failure so a failed run names its cause.
  if ! env -u GPG_AGENT_INFO -u GPG_TTY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
    GNUPGHOME="$work_dir/gnupg" gpg --batch --no-tty --quiet \
    --ignore-time-conflict --ignore-valid-from \
    --output "$plain_local" \
    --decrypt "$enc_local" < /dev/null > /dev/null 2> "$work_dir/gpg-decrypt.err" \
    || [ ! -s "$plain_local" ]; then
    fail_code=decrypt_failed
    tail -n 3 -- "$work_dir/gpg-decrypt.err" | sed 's/^/restore-drill: gpg: /' >&2 || true
    # Key state only (counts, socket path, agent pid): no key material.
    {
      printf 'restore-drill: secret keys %s, key files %s, agent socket %s\n' \
        "$(GNUPGHOME="$work_dir/gnupg" gpg --batch --list-secret-keys --with-colons 2> /dev/null | grep -c '^sec' || true)" \
        "$(find "$work_dir/gnupg/private-keys-v1.d" -type f 2> /dev/null | wc -l)" \
        "$(GNUPGHOME="$work_dir/gnupg" gpgconf --list-dirs agent-socket 2> /dev/null)"
      printf 'restore-drill: gpg %s\n' "$(gpg --version 2> /dev/null | head -n 1)"
    } >&2 || true
  fi
fi

# 5. Verify SHA-256 12-hex prefix against remote filename.
actual_sha=""
if [ -z "$fail_code" ]; then
  actual_sha=$(sha256sum -- "$plain_local" 2> /dev/null | cut -c1-64 || true)
  # The name matched remote_re: the twelve digits stand before its last two extensions.
  sha_prefix=${remote_file%.gpg}; sha_prefix=${sha_prefix%.*}; sha_prefix=${sha_prefix##*-}
  if [ "${#actual_sha}" -ne 64 ] || [ "${actual_sha:0:12}" != "$sha_prefix" ]; then
    fail_code=sha_prefix_mismatch
  fi
fi

# 6. Inspect restored backup (PostgreSQL scratch restore + counts, or SQLite PRAGMA integrity_check + counts).
if [ -z "$fail_code" ] && [ "$store_backend" = postgresql ]; then
  extract_out=""
  extract_rc=0
  python3 -I - "$plain_local" "$pg_database" "$extract_out" "$work_dir/dumped.counts.json" <<'PY' || extract_rc=$?
import json, os, sys, tarfile

archive_path, dbname, out_path, counts_out = sys.argv[1:5]
dump_name = f"{dbname}.dump"
counts_name = f"{dbname}.counts.json"

def no_dupes(pairs):
    obj = {}
    for k, v in pairs:
        if k in obj:
            raise ValueError("duplicate key")
        obj[k] = v
    return obj

try:
    tf = tarfile.open(archive_path, "r:*")
except (OSError, tarfile.TarError):
    sys.exit(10)

with tf:
    members = {m.name: m for m in tf.getmembers()}
    if out_path:
        dm = members.get(dump_name)
        if dm is None or not dm.isfile():
            sys.exit(10)
        src = tf.extractfile(dm)
        if src is None:
            sys.exit(10)
        with src, open(out_path, "wb") as dst:
            while True:
                chunk = src.read(65536)
                if not chunk:
                    break
                dst.write(chunk)
        if not os.path.isfile(out_path) or os.path.getsize(out_path) == 0:
            sys.exit(10)

    cm = members.get(counts_name)
    if cm is None:
        sys.exit(11)
    if not cm.isfile():
        sys.exit(12)
    csrc = tf.extractfile(cm)
    if csrc is None:
        sys.exit(12)
    try:
        raw = csrc.read().decode("utf-8")
        obj = json.loads(raw, object_pairs_hook=no_dupes)
    except Exception:
        sys.exit(12)
    if not isinstance(obj, dict) or set(obj.keys()) != {"schema", "database", "tables"}:
        sys.exit(12)
    if type(obj["schema"]) is not int or obj["schema"] != 1:
        sys.exit(12)
    if obj["database"] != dbname:
        sys.exit(12)
    tables = obj["tables"]
    if not isinstance(tables, dict) or not tables:
        sys.exit(12)
    for k, v in tables.items():
        if not isinstance(k, str) or not k or "." not in k:
            sys.exit(12)
        if type(v) is not int or v < 0:
            sys.exit(12)
    with open(counts_out, "w", encoding="utf-8") as cf:
        json.dump(obj, cf, sort_keys=True, separators=(",", ":"))
PY
  case "$extract_rc" in
    0) ;;
    11) fail_code=dump_counts_missing ;;
    12) fail_code=dump_counts_invalid ;;
    *) fail_code=pg_dump_inspect_failed ;;
  esac
  if [ -n "$fail_code" ]; then
    # Free the tar archive in /dev/shm now that its SHA-256 is verified and counts check failed.
    rm -f -- "$plain_local"
  fi
fi
if [ -z "$fail_code" ] && [ "$store_backend" = postgresql ]; then
  # One restore path for both corpus (hot) and private databases: `ap-pg restore` runs
  # pg_restore --exit-on-error --single-transaction and keeps private copies closed to ont_engine.
  # scratch_db is set first, so cleanup() drops the database even if the answer cannot be read.
  scratch_db="$drill_db${stamp,,}"
  restored=$("${ap_pg_cmd[@]}" restore --file "$plain_local" --database "$pg_database" --into "$scratch_db" 2> /dev/null) || restored=""
  if ! python3 -I -c 'import json, sys; d = json.loads(sys.argv[1]); assert d.get("ok") is True and d.get("into") == sys.argv[2] and d.get("database") == sys.argv[3]' "$restored" "$scratch_db" "$pg_database" 2> /dev/null; then
    fail_code=pg_restore_failed
  fi
  rm -f -- "$plain_local"
fi
if [ "$store_backend" = postgresql ]; then
  if [ -z "$fail_code" ]; then
    if inspect_json=$(python3 -I - "$pg_container" "$scratch_db" "$pg_schemas_csv" "$actual_sha" "$pg_dumps" "$remote_file" "$pg_kind" "$work_dir/dumped.counts.json" <<'PY'
import hashlib, json, os, re, subprocess, sys

container, scratch_db, schemas_csv, restored_sha, dumps_dir, remote_file, kind, dumped_counts_path = sys.argv[1:9]
TABLES = ("heads", "history", "action_log")
schemas = [s for s in schemas_csv.split(",") if s]

def pg_ident(name):
    return '"' + name.replace('"', '""') + '"'


def table_key(schema, table):
    return f"{pg_ident(schema)}.{pg_ident(table)}"

def pg_lit(value):
    return "'" + value.replace("'", "''") + "'"

def file_sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

def run_psql(sql):
    return subprocess.run(
        ["docker", "exec", "--user", "postgres", "-i", container,
         "psql", "-X", "-q", "-v", "ON_ERROR_STOP=1", "-A", "-t", "-F", "\t", "-U", "postgres", "-d", scratch_db],
        input=sql,
        text=True,
        capture_output=True,
        timeout=60,
        check=False,
    )

if not schemas:
    print(json.dumps({"ok": False, "code": "pg_inspect_failed", "integrity": "no_schemas"}))
    sys.exit(0)

parts = []
for s in schemas:
    for t in TABLES:
        parts.append(f"SELECT {pg_lit(s)}, {pg_lit(t)}, count(*) FROM {pg_ident(s)}.{pg_ident(t)}")
sql = " UNION ALL ".join(parts) + ";\n"

proc = run_psql(sql)
if proc.returncode != 0:
    print(json.dumps({"ok": False, "code": "pg_inspect_failed", "integrity": "psql_failed"}))
    sys.exit(0)

counts = {s: {} for s in schemas}
for line in proc.stdout.splitlines():
    cols = line.split("\t")
    if len(cols) != 3:
        continue
    s, t, n = cols
    if s in counts and t in TABLES:
        counts[s][t] = int(n)

if any(set(counts[s].keys()) != set(TABLES) for s in schemas):
    print(json.dumps({"ok": False, "code": "pg_inspect_failed", "integrity": "missing_counts", "counts": counts}))
    sys.exit(0)

with open(dumped_counts_path, "r", encoding="utf-8") as cf:
    dumped_tables = json.load(cf)["tables"]

excluded = ["pg_catalog", "information_schema", "pg_toast"]
if kind == "hot":
    excluded.append("public")
skip_sql = ", ".join(pg_lit(s) for s in excluded)
list_sql = (
    "SELECT coalesce(json_agg(json_build_array(n.nspname, c.relname) ORDER BY n.nspname, c.relname), '[]'::json)::text "
    "FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace "
    f"WHERE c.relkind IN ('r', 'p') AND c.relpersistence <> 't' AND n.nspname NOT IN ({skip_sql});\n"
)
list_proc = run_psql(list_sql)
if list_proc.returncode != 0:
    print(json.dumps({"ok": False, "code": "pg_inspect_failed", "integrity": "psql_failed", "counts": counts}))
    sys.exit(0)
try:
    table_list = json.loads(list_proc.stdout.strip() or "[]")
    assert isinstance(table_list, list)
except Exception:
    print(json.dumps({"ok": False, "code": "pg_inspect_failed", "integrity": "bad_table_list", "counts": counts}))
    sys.exit(0)

restored_tables = {}
if table_list:
    cnt_parts = " UNION ALL ".join(
        f"SELECT {pg_lit(s)} AS s, {pg_lit(t)} AS t, count(*)::bigint AS n FROM {pg_ident(s)}.{pg_ident(t)}"
        for s, t in table_list
    )
    cnt_proc = run_psql(
        f"SELECT coalesce(json_agg(json_build_array(s, t, n) ORDER BY s, t), '[]'::json)::text FROM ({cnt_parts}) AS _cnt;\n"
    )
    if cnt_proc.returncode != 0:
        print(json.dumps({"ok": False, "code": "pg_inspect_failed", "integrity": "psql_failed", "counts": counts}))
        sys.exit(0)
    try:
        rows = json.loads(cnt_proc.stdout.strip() or "[]")
        assert isinstance(rows, list)
        for s, t, n in rows:
            restored_tables[table_key(s, t)] = int(n)
    except Exception:
        print(json.dumps({"ok": False, "code": "pg_inspect_failed", "integrity": "bad_counts_list", "counts": counts}))
        sys.exit(0)

local_counts = {}
for s in schemas:
    entry = {}
    for t in TABLES:
        val = dumped_tables.get(table_key(s, t))
        if val is not None:
            entry[t] = val
    if entry:
        local_counts[s] = entry

diffs = []
for tbl in sorted(set(dumped_tables.keys()) | set(restored_tables.keys())):
    dv = dumped_tables.get(tbl)
    rv = restored_tables.get(tbl)
    if dv != rv:
        diffs.append({"table": tbl, "dumped": dv, "restored": rv})

ok = len(diffs) == 0
code = None if ok else "restored_counts_differ"

local_name = None
local_sha_match = None
stamp_pat = re.compile(rf"ap-pg-{kind}-(\d{{8}}T\d{{6}}Z)\.dump")
remote_m = re.fullmatch(rf"pg-{kind}-(\d{{8}}T\d{{6}}Z)-[0-9a-f]{{12}}\.dump\.gpg", remote_file)
remote_stamp = remote_m.group(1) if remote_m else None
if os.path.isdir(dumps_dir):
    stamped = sorted(n for n in os.listdir(dumps_dir) if stamp_pat.fullmatch(n))
    if stamped:
        for cand in reversed(stamped):
            try:
                if file_sha256(os.path.join(dumps_dir, cand)) == restored_sha:
                    local_name = cand
                    local_sha_match = True
                    break
            except Exception:
                continue
        if local_sha_match is None:
            local_name = stamped[-1]
            oldest_stamp = stamp_pat.fullmatch(stamped[0]).group(1)
            newest_stamp = stamp_pat.fullmatch(stamped[-1]).group(1)
            if remote_stamp is not None and oldest_stamp <= remote_stamp <= newest_stamp:
                local_sha_match = False
            else:
                local_sha_match = None

print(json.dumps({
    "ok": ok,
    "code": code,
    "integrity": "ok",
    "counts": counts,
    "local_backup": local_name,
    "local_sha_match": local_sha_match,
    "local_counts": local_counts,
    "count_differences": diffs[:10],
    "count_differences_total": len(diffs),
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
        [ "$fail_code" != "-" ] || fail_code=pg_inspect_failed
      fi
    else
      fail_code=pg_inspect_failed
    fi
  fi
  if [ -n "${scratch_db:-}" ]; then
    "${ap_pg_cmd[@]}" scratch-drop "$scratch_db" > /dev/null 2>&1 || true
    scratch_db=""
  fi
elif [ -z "$fail_code" ]; then
  if inspect_json=$(python3 -I - "$plain_local" "$actual_sha" "$store/backup" "$domain" <<'PY'
import hashlib, json, os, re, sqlite3, sys

restored_path, restored_sha, backup_dir, domain = sys.argv[1:5]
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
    stamped = sorted(n for n in entries if re.fullmatch(rf"{domain}-[0-9]{{8}}T[0-9]{{6}}Z\.sqlite", n))
    if stamped:
        local_path = os.path.join(backup_dir, stamped[-1])
    else:
        others = [os.path.join(backup_dir, n) for n in entries if re.fullmatch(rf"{domain}-.+\.sqlite", n) and n != f"{domain}-install.sqlite"]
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

# 6b. Read one archived row back from the store's archive directory. Its segments are the files
# <stem>.<table>.jsonl.gz, one JSON row a line; no program writes new ones, and the old ones must stay readable.
# The newest segment with a row is decompressed whole, so a cut or damaged file fails, and its first row must
# parse and carry the key of its table.
archive_json=""
if [ -z "$fail_code" ] && [ -n "$archive_dir" ]; then
  if ! archive_json=$(python3 -I - "$archive_dir" <<'PY'
import gzip, json, os, re, sys

archive_dir = sys.argv[1]
KEYS = {"fn_calls": ("seq",), "action_log": ("seq",), "history": ("sequence",), "action_edits": ("action_seq", "ordinal")}
NAME = re.compile(r"[a-z][a-z0-9_]*-archive-[0-9]{8}T[0-9]{6}Z(?:-[0-9]+)?\.(history|action_log|action_edits|fn_calls)\.jsonl\.gz")

def done(ok, state, table=None, key=None):
    print(json.dumps({"ok": ok, "state": state, "table": table, "key": key}))
    sys.exit(0)

if not os.path.isdir(archive_dir):
    done(True, "no_directory")
names = sorted((n for n in os.listdir(archive_dir) if NAME.fullmatch(n)), reverse=True)
if not names:
    done(True, "no_files")
for name in names:
    table = NAME.fullmatch(name).group(1)
    try:
        with gzip.open(os.path.join(archive_dir, name), "rt", encoding="utf-8") as gz:
            line = gz.readline()
            for _ in gz:
                pass
        if not line:
            continue
        row = json.loads(line)
        key = ":".join(str(int(row[c])) for c in KEYS[table])
    except Exception:
        done(False, "unreadable_file", table)
    done(True, "read", table, key)
done(True, "no_rows")
PY
  ); then
    archive_json='{"ok":false,"state":"read_failed","table":null,"key":null}'
  fi
  if [ "$(python3 -I -c 'import json, sys; print(1 if json.loads(sys.argv[1]).get("ok") else 0)' "$archive_json" 2> /dev/null)" != 1 ]; then
    fail_code=archive_read_failed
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
target_model=$domain-$store_backend
if python3 -I - "$ont_bin" "$record_store" "$ont_role" "drill-${stamp}-$$" "$drill_passed" "$drill_failed" "$score_bps" "$target_model" <<'PY'
import json, os, subprocess, sys

ont_bin, store, role, req_id = sys.argv[1:5]
passed, failed, score_bps = int(sys.argv[5]), int(sys.argv[6]), int(sys.argv[7])
target_model = sys.argv[8]

body = {
    "action_type": "record_eval_run",
    "request_id": req_id,
    "agent": "ap-restore-drill",
    "session": "ap-restore-drill",
    "role": role,
    "parameters": {
        "suite": "backup-restore-drill",
        "target_model": target_model,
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
python3 -I - "$at" "$fail_code" "$remote_file" "$sha_prefix" "$inspect_json" "$eval_recorded" "$archive_json" <<'PY'
import json, sys

at, fail_code, remote_file, sha_prefix, inspect_raw, eval_rec, archive_raw = sys.argv[1:8]
insp = json.loads(inspect_raw) if inspect_raw else {}
arch = json.loads(archive_raw) if archive_raw else None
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
    "archive_read": ({k: arch.get(k) for k in ("state", "table", "key")} if arch else None),
}
if "count_differences" in insp:
    out["count_differences"] = insp["count_differences"]
    out["count_differences_total"] = insp["count_differences_total"]
print(json.dumps(out, separators=(",", ":")))
PY

if [ -n "$fail_code" ]; then
  exit 1
fi
exit 0
