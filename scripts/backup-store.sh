#!/usr/bin/env bash
# Back up the Ontology store with `ont backup` and copy each new backup, encrypted, to an rclone remote
# (deploy/README.md, "The store's backup"). No argument. Settings: the JSON file named by AP_BACKUP_CONFIG
# (default /etc/agent-platform/backup.json; a missing default file means the defaults and no remote; a missing
# non-default AP_BACKUP_CONFIG is refused with exit 2):
#   store     the store's path        (default /var/lib/ontology-platform/ont/v2)
#   state     a directory             (default /var/lib/agent-platform/backup): lock, last.json
#   remote    an rclone path such as name:dir/sub, or absent
#   keep      files that stay on the remote per domain (or total for legacy single-file), 1 to 60 (default 14)
#   keep_daily besides those, the newest file of each of the newest `keep_daily` UTC days that hold one stays,
#             per domain, 0 to 400 (default 0: none)
#   recipient an absolute path of a file that holds exactly one OpenPGP public key (binary or armored); required
#             for a remote: only the backup encrypted with `gpg` to that key leaves the host, never the plain
#             backup; no private key or passphrase is read, made or kept here
# The name on the remote: `<domain>-<YYYYMMDDTHHMMSSZ>-<12 hex of the plain backup's sha256>.sqlite.gpg` for SQL-core
# multi-domain backups (pruned per domain, newest `keep` each and the newest of each of `keep_daily` days), or `<YYYYMMDDTHHMMSSZ>-<12 hex>.sqlite.gpg` for a
# legacy single-file backup (pruning keeps newest `keep` of `.sqlite.gpg` and `.sqlite` together). No other name is deleted.
# Exit 0: backup made, remote step copied, unchanged or none (also `backup: busy`). 3: backup made, a remote step
# failed (code recipient_missing, encrypt_failed, remote_copy_failed, remote_list_failed, remote_verify_failed,
# remote_prune_failed). remote_verify_failed: after the copies one listing (rclone lsf, hash MD5, size, path) must show
# each new name with the size and MD5 of the local encrypted file; only then is an older file deleted.
# 4: the backup failed. 2: the settings are refused (before the lock; nothing is run, no record written).
# One line on stdout: `backup: <code or ok> <backup path or ->`. The output of gpg is discarded. The standard error of
# rclone goes to a file of the run's working directory (removed at the end) and is only matched against fixed patterns:
# when copyto, the listing or deletefile fails, last.json gains `remote_detail` {"step": copyto|lsf|deletefile,
# "exit": rclone's status, "class": auth|quota|not_found|rate_limit|network|other}; the member is absent otherwise.
# No credential or configuration text can reach an output or the record.
set -euo pipefail

# Per-invocation AP_PASS tracking (emitted once on stderr via EXIT trap when INVOCATION_ID is non-empty).
pass_emitted=0
pass_config=""
pass_config_code=""
pass_lock=""
pass_lock_code=""
pass_backup=""
pass_backup_code=""
pass_retention=""
pass_retention_code=""
pass_encrypt=""
pass_encrypt_code=""
pass_copy=""
pass_copy_code=""
pass_list=""
pass_list_code=""
pass_verify=""
pass_verify_code=""
pass_prune=""
pass_prune_code=""
pass_finish=""
pass_finish_code=""
detail_step=""
detail_exit=""
detail_class=""
remote=""
verify_restore=0
ACADEMY_REMOTE_PRUNE_GATE_EPOCH=1797836220
service_name=${AP_BACKUP_SERVICE:-ont-backup.service}

_pass_clean() {
  local s=$1 cap=$2 out="" i ch len=${#1}
  [ "$len" -le "$cap" ] || len=$cap
  for (( i = 0; i < len; i++ )); do
    ch=${s:i:1}
    case "$ch" in
      [A-Za-z0-9._=,:-]) out+=$ch ;;
      *) out+=_ ;;
    esac
  done
  REPLY=$out
}

emit_pass() {
  local rc=$?
  [ "${BASH_SUBSHELL:-0}" -eq 0 ] || return 0
  [ "$pass_emitted" -eq 0 ] || return 0
  [ -n "${INVOCATION_ID:-}" ] || return 0
  pass_emitted=1
  set +e
  local line=""
  if command -v python3 > /dev/null 2>&1; then
    line=$(python3 -I -c '
import json, sys
(inv, rc_s, svc_name, cfg_r, cfg_c, lock_r, lock_c, bkp_r, bkp_c, ret_r, ret_c,
 enc_r, enc_c, copy_r, copy_c, list_r, list_c, ver_r, ver_c, prn_r, prn_c,
 fin_r, fin_c, dstep, dexit, dclass) = sys.argv[1:]
MAX_BYTES = 32768
MAX_LINE = MAX_BYTES - 1  # reserve 1 byte for trailing newline
def clean(s, cap):
    s = "".join(" " if ord(ch) < 32 or ord(ch) == 127 else ch for ch in s)
    b = s.encode("utf-8")
    if len(b) <= cap:
        return s
    return b[:cap].decode("utf-8", errors="ignore")
rdetail = f"step={dstep},exit={dexit},class={dclass}" if dstep else ""
members = []
seen = set()
def add(name, res, code, detail=""):
    if not res or name in seen:
        return
    seen.add(name)
    members.append({
        "member": clean(name, 128),
        "member_result": res,
        "reason_code": clean(code or res, 128),
        "detail": clean(detail, 512),
    })
add("config", cfg_r, cfg_c)
add("lock", lock_r, lock_c)
add("backup", bkp_r, bkp_c)
add("retention", ret_r, ret_c)
add("remote_encrypt", enc_r, enc_c)
add("remote_copy", copy_r, copy_c, rdetail if dstep == "copyto" else "")
add("remote_list", list_r, list_c, rdetail if dstep == "lsf" else "")
add("remote_verify", ver_r, ver_c)
add("remote_prune", prn_r, prn_c, rdetail if dstep == "deletefile" else "")
add("finish", fin_r, fin_c)
rc = int(rc_s) if rc_s.isdigit() else 1
if rc != 0 and not any(m["member_result"] == "failed" for m in members):
    add("exit", "failed", f"exit_{rc}")
if not members:
    add("exit", "ok" if rc == 0 else "failed", "ok" if rc == 0 else f"exit_{rc}")
inv_clean = clean(inv, 128)
def render():
    obj = {"schema": 1, "service": clean(svc_name, 128) or "ont-backup.service", "invocation": inv_clean, "members": members}
    return "AP_PASS " + json.dumps(obj, separators=(",", ":"))
line = render()
if len(line.encode("utf-8")) > MAX_LINE:
    for cap in (256, 128, 64, 32, 16, 0):
        for m in members:
            m["detail"] = clean(m["detail"], cap)
        line = render()
        if len(line.encode("utf-8")) <= MAX_LINE:
            break
sys.stdout.write(line)
' "$INVOCATION_ID" "$rc" "$service_name" \
  "$pass_config" "$pass_config_code" \
  "$pass_lock" "$pass_lock_code" \
  "$pass_backup" "$pass_backup_code" \
  "$pass_retention" "$pass_retention_code" \
  "$pass_encrypt" "$pass_encrypt_code" \
  "$pass_copy" "$pass_copy_code" \
  "$pass_list" "$pass_list_code" \
  "$pass_verify" "$pass_verify_code" \
  "$pass_prune" "$pass_prune_code" \
  "$pass_finish" "$pass_finish_code" \
  "$detail_step" "$detail_exit" "$detail_class" 2>/dev/null) || line=""
  fi
  if [ -n "$line" ]; then
    printf '%s\n' "$line" >&2
    return 0
  fi
  # Pure-bash fallback when python3 is unavailable or fails: uses builtins only.
  local inv_safe json="" any_failed=0 sep="" rdetail=""
  _pass_clean "$INVOCATION_ID" 128; inv_safe=$REPLY
  if [ -n "$detail_step" ]; then
    local ds de dc
    _pass_clean "$detail_step" 32; ds=$REPLY
    _pass_clean "$detail_exit" 16; de=$REPLY
    _pass_clean "$detail_class" 32; dc=$REPLY
    rdetail="step=${ds},exit=${de},class=${dc}"
  fi
  _add_fb() {
    local name=$1 res=$2 code=$3 det=${4:-} c_safe d_safe
    [ -n "$res" ] || return 0
    case "$res" in ok|failed|skipped) ;; *) res=failed ;; esac
    [ "$res" != failed ] || any_failed=1
    _pass_clean "${code:-$res}" 128; c_safe=$REPLY
    _pass_clean "$det" 128; d_safe=$REPLY
    json+="${sep}{\"member\":\"${name}\",\"member_result\":\"${res}\",\"reason_code\":\"${c_safe}\",\"detail\":\"${d_safe}\"}"
    sep=","
  }
  _add_fb config "$pass_config" "$pass_config_code"
  _add_fb lock "$pass_lock" "$pass_lock_code"
  _add_fb backup "$pass_backup" "$pass_backup_code"
  _add_fb retention "$pass_retention" "$pass_retention_code"
  _add_fb remote_encrypt "$pass_encrypt" "$pass_encrypt_code"
  _add_fb remote_copy "$pass_copy" "$pass_copy_code" "$( [ "$detail_step" = copyto ] && printf '%s' "$rdetail" || true )"
  _add_fb remote_list "$pass_list" "$pass_list_code" "$( [ "$detail_step" = lsf ] && printf '%s' "$rdetail" || true )"
  _add_fb remote_verify "$pass_verify" "$pass_verify_code"
  _add_fb remote_prune "$pass_prune" "$pass_prune_code" "$( [ "$detail_step" = deletefile ] && printf '%s' "$rdetail" || true )"
  _add_fb finish "$pass_finish" "$pass_finish_code"
  if [ "$rc" -ne 0 ] && [ "$any_failed" -eq 0 ]; then
    _add_fb exit failed "exit_${rc}"
  fi
  if [ -z "$json" ]; then
    if [ "$rc" -eq 0 ]; then _add_fb exit ok ok; else _add_fb exit failed "exit_${rc}"; fi
  fi
  local svc_safe
  _pass_clean "$service_name" 128; svc_safe=${REPLY:-ont-backup.service}
  printf 'AP_PASS {"schema":1,"service":"%s","invocation":"%s","members":[%s]}\n' "$svc_safe" "$inv_safe" "$json" >&2
}
trap emit_pass EXIT

while [ "$#" -gt 0 ]; do
  case "$1" in
    --verify-restore) verify_restore=1; shift ;;
    *) pass_config=failed; pass_config_code=config_invalid; echo "refuse: unknown argument" >&2; exit 2 ;;
  esac
done

default_cfg=/etc/agent-platform/backup.json
cfg=${AP_BACKUP_CONFIG-$default_cfg}
[ -n "$cfg" ] || { pass_config=failed; pass_config_code=config_empty; echo "refuse: AP_BACKUP_CONFIG is empty" >&2; exit 2; }
if [ "$cfg" != "$default_cfg" ] && [ ! -e "$cfg" ]; then
  pass_config=failed; pass_config_code=config_missing
  echo "refuse: AP_BACKUP_CONFIG does not exist" >&2
  exit 2
fi
# The settings, validated, one per line: store, state, remote (empty: none), keep, keep_daily, recipient (empty: none).
mapfile -t cfgv < <(python3 -I -c '
import json, os, re, sys
p, default_p = sys.argv[1], sys.argv[2]
d = {}
if os.path.exists(p):
    d = json.load(open(p))
    assert isinstance(d, dict)
elif p != default_p:
    sys.exit(2)
def text(k, default):
    v = d.get(k, default)
    assert isinstance(v, str) and v and v.startswith("/") and not re.search(r"[\x00-\x1f]", v), k
    return v
store = text("store", "/var/lib/ontology-platform/ont/v2")
state = text("state", "/var/lib/agent-platform/backup")
remote = d.get("remote") or ""
assert isinstance(remote, str) and (remote == "" or re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]*:[A-Za-z0-9_./-]*", remote) and ".." not in remote), "remote"
keep = d.get("keep", 14)
assert type(keep) is int and 1 <= keep <= 60, "keep"
keep_daily = d.get("keep_daily", 0)
assert type(keep_daily) is int and 0 <= keep_daily <= 400, "keep_daily"
recipient = text("recipient", "/") if "recipient" in d else ""
print(store, state, remote, keep, keep_daily, recipient, sep="\n")
' "$cfg" "$default_cfg" 2> /dev/null) || { pass_config=failed; pass_config_code=config_invalid; echo "refuse: the settings file is not valid" >&2; exit 2; }
[ "${#cfgv[@]}" -eq 6 ] || { pass_config=failed; pass_config_code=config_invalid; echo "refuse: the settings file is not valid" >&2; exit 2; }
store=${cfgv[0]}; state=${cfgv[1]}; remote=${cfgv[2]}; keep=${cfgv[3]}; keep_daily=${cfgv[4]}; recipient=${cfgv[5]}
[ -n "$store" ] && [ -n "$state" ] || { pass_config=failed; pass_config_code=config_invalid; echo "refuse: a path setting is empty" >&2; exit 2; }
# Parse `<store>/backend.json` using the `engine/crates/ont/src/backend.rs` R36-R37 contract.
store_backend=$(python3 -I -c '
import json, os, re, stat, sys
from pathlib import Path

store = Path(sys.argv[1])
if not store.is_dir():
    print("sqlite")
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
    print("sqlite")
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
    print("sqlite")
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
domains_seen, schemas_seen = set(), set()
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
print("postgresql")
' "$store" 2> /dev/null) || { pass_config=failed; pass_config_code=backend_marker_invalid; echo "refuse: the backend marker is not valid" >&2; exit 2; }
pass_config=ok; pass_config_code=ok

mkdir -p -- "$state" || { pass_lock=failed; pass_lock_code=state_dir_failed; exit 4; }
exec 9> "$state/lock"
if ! flock -n 9; then
  pass_lock=skipped; pass_lock_code=busy
  pass_backup=skipped; pass_backup_code=busy
  [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=busy; }
  echo "backup: busy"
  exit 0
fi
pass_lock=ok; pass_lock_code=ok
rm -rf -- "$state"/.last.json.* "$state"/.enc.* "$state"/.tier1.*   # files a killed run left; this run holds the lock

now() { date -u "$1"; }

# prune_names <keep> <keep_daily> <new name>: reads candidate names on stdin (sorted, oldest first) and prints the
# ones to delete, oldest first: all but the newest `keep`, the newest name of each of the newest `keep_daily` UTC days
# (the YYYYMMDD of the name) and the new name. The new name is the newest whatever its stamp: the clock may have
# stepped back since an earlier run, whose name then sorts after it.
prune_names() {
  python3 -I -c '
import re, sys
keep, daily, new = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
listed = [n for n in sys.stdin.read().split("\n") if n]
names = [n for n in listed if n != new] + [new]
stay = set(names[-keep:]) | {new}
newest = {}
for n in names:
    newest[re.search(r"([0-9]{8})T[0-9]{6}Z-", n).group(1)] = n
for day in (sorted(newest)[-daily:] if daily else []):
    stay.add(newest[day])
for n in listed:
    if n not in stay:
        print(n)
' "$1" "$2" "$3"
}
at=$(now +%Y-%m-%dT%H:%M:%SZ)
backup=""; sha=""; bytes=""; retention=null; remote_state=none; remote_name=""; rsha=""; code=""; deleted=()
detail_step=""; detail_exit=""; detail_class=""

# finish <exit status>: remove the working files, write last.json by a rename of a temporary file, print the line, exit.
finish() {
  local tmp
  pass_finish=failed; pass_finish_code=finish_failed
  rm -rf -- "$state"/.enc.* "$state"/.tier1.*
  tmp=$(mktemp "$state/.last.json.XXXXXX")
  python3 -I -c '
import json, sys
at, store, backup, sha, bytes_, retention, remote, name, rsha, code, dstep, dexit, dclass, *deleted = sys.argv[1:]
rec = {"at": at, "store": store, "backup": backup or None, "sha256": sha or None,
  "bytes": int(bytes_) if bytes_ else None, "retention_failure": json.loads(retention), "remote": remote,
  "remote_name": name or None, "recipient_sha256": rsha or None, "deleted": deleted, "code": code or None}
if dstep:
    rec["remote_detail"] = {"step": dstep, "exit": int(dexit), "class": dclass}
print(json.dumps(rec, indent=1))
' "$at" "$store" "$backup" "$sha" "$bytes" "$retention" "$remote_state" "$remote_name" "$rsha" "$code" "$detail_step" "$detail_exit" "$detail_class" "${deleted[@]}" > "$tmp"
  chmod 0644 "$tmp"
  mv -f -- "$tmp" "$state/last.json"
  pass_finish=ok; pass_finish_code=ok
  echo "backup: ${code:-ok} ${backup:--}"
  exit "$1"
}

# The previous digest and recipient digest that reached the remote (read before the record is replaced).
prev=""; prev_rsha=""
if [ -f "$state/last.json" ]; then
  read -r prev prev_rsha <<< "$(python3 -I -c '
import json, sys
try:
    r = json.load(open(sys.argv[1]))
    ok = r["remote"] in ("copied", "unchanged") and isinstance(r["sha256"], str) and isinstance(r.get("recipient_sha256"), str)
    print(r["sha256"], r["recipient_sha256"]) if ok else print("")
except Exception:
    print("")
' "$state/last.json")" || true
fi

if [ "$store_backend" = postgresql ]; then
  ap_pg_dir=${AP_PG_DIR:-/var/lib/agent-platform/pg}
  ap_pg_cmd=()
  if [ -n "${AP_PG_BIN:-}" ]; then
    ap_pg_cmd=("$AP_PG_BIN")
  elif [ -f "$(dirname -- "${BASH_SOURCE[0]}")/ap-pg" ]; then
    ap_pg_cmd=(python3 -I -B "$(dirname -- "${BASH_SOURCE[0]}")/ap-pg")
  elif [ -f /root/workspace/platforms/lifecycle-platform/scripts/ap-pg ]; then
    ap_pg_cmd=(python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg)
  fi
  if [ "${#ap_pg_cmd[@]}" -eq 0 ]; then
    pass_backup=failed; pass_backup_code=backup_failed
    [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=backup_failed; }
    code=backup_failed; remote_state=none; finish 4
  fi
  answer=$("${ap_pg_cmd[@]}" dump-hot 2> /dev/null) || answer=""
  mapfile -t got < <(python3 -I -c '
import hashlib, json, os, re, stat, sys
def file_sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()
try:
    a = json.loads(sys.argv[1])
    dumps_dir = os.path.realpath(os.path.join(sys.argv[2], "dumps"))
    assert isinstance(a, dict) and a.get("ok") is True and a.get("verb") == "dump-hot"
    path = a["file"]
    assert isinstance(path, str) and path and "\n" not in path and "\t" not in path
    st = os.lstat(path)
    assert stat.S_ISREG(st.st_mode) and not stat.S_ISLNK(st.st_mode)
    real_path = os.path.realpath(path)
    assert os.path.dirname(real_path) == dumps_dir
    assert re.fullmatch(r"ap-pg-hot-\d{8}T\d{6}Z\.dump", os.path.basename(real_path))
    size = os.path.getsize(real_path)
    reported = a.get("bytes")
    assert type(reported) is int and reported == size
    sha = file_sha256(real_path)
    print("pg", real_path, sha, size, "null", sep="\n")
except Exception:
    pass
' "$answer" "$ap_pg_dir")
  if [ "${#got[@]}" -ne 5 ] || [ "${got[0]}" != pg ]; then
    pass_backup=failed; pass_backup_code=backup_failed
    [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=backup_failed; }
    code=backup_failed; remote_state=none; finish 4
  fi
  mode=${got[0]}; backup=${got[1]}; sha=${got[2]}; bytes=${got[3]}; retention=${got[4]}
  sql_entries=()
else
  answer=$(ont --store "$store" backup 2> /dev/null) || answer=""
  # Parse and verify `ont backup` output:
  # - SQL core: result.files = [{domain, path, sha256}] (non-empty); every file's on-disk sha256 is verified.
  # - Legacy single-file fallback: result.path + result.sha256; on-disk sha256 is verified.
  # Output lines: mode (sql|single), primary backup path, overall sha256, total bytes, retention_failure JSON,
  # followed by `<domain>\t<sha256>\t<path>` lines when mode=sql.
  mapfile -t got < <(python3 -I -c '
import hashlib, json, os, re, sys
def file_sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()
try:
    a = json.loads(sys.argv[1])
    assert a["status"] == "ok"
    r = a["result"]
    retention = json.dumps(r.get("retention_failure"))
    if isinstance(r.get("files"), list):
        files = r["files"]
        assert len(files) > 0
        seen = set()
        entries = []
        total_bytes = 0
        for item in files:
            assert isinstance(item, dict)
            domain = item["domain"]
            path = item["path"]
            sha = item["sha256"]
            assert isinstance(domain, str) and re.fullmatch(r"[a-z][a-z0-9_]{0,63}", domain) and domain not in seen
            assert isinstance(path, str) and "\n" not in path and "\t" not in path and os.path.isfile(path)
            assert isinstance(sha, str) and re.fullmatch(r"[0-9a-f]{64}", sha)
            assert file_sha256(path) == sha
            seen.add(domain)
            total_bytes += os.path.getsize(path)
            entries.append((domain, sha, path))
        entries.sort(key=lambda e: e[0])
        combined = hashlib.sha256("".join(f"{d}:{s}\n" for d, s, _ in entries).encode()).hexdigest()
        primary = next((p for d, _, p in entries if d == "work"), entries[0][2])
        print("sql", primary, combined, total_bytes, retention, sep="\n")
        for d, s, p in entries:
            print(f"{d}\t{s}\t{p}")
    else:
        path = r["path"]
        sha = r["sha256"]
        assert isinstance(path, str) and "\n" not in path and os.path.isfile(path)
        assert isinstance(sha, str) and re.fullmatch(r"[0-9a-f]{64}", sha)
        assert file_sha256(path) == sha
        print("single", path, sha, os.path.getsize(path), retention, sep="\n")
except Exception:
    pass
' "$answer")
  if [ "${#got[@]}" -lt 5 ]; then
    pass_backup=failed; pass_backup_code=backup_failed
    [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=backup_failed; }
    code=backup_failed; remote_state=none; finish 4
  fi
  mode=${got[0]}; backup=${got[1]}; sha=${got[2]}; bytes=${got[3]}; retention=${got[4]}
  sql_entries=()
  if [ "$mode" = sql ]; then
    if [ "${#got[@]}" -lt 6 ]; then
      pass_backup=failed; pass_backup_code=backup_failed
      [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=backup_failed; }
      code=backup_failed; remote_state=none; finish 4
    fi
    sql_entries=("${got[@]:5}")
  elif [ "$mode" != single ] || [ "${#got[@]}" -ne 5 ]; then
    pass_backup=failed; pass_backup_code=backup_failed
    [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=backup_failed; }
    code=backup_failed; remote_state=none; finish 4
  fi
fi
pass_backup=ok; pass_backup_code=ok

# Tier-1 verification for academy* SQLite stores: verify the copied snapshot(s)
# with `ONT_ROLE=academy ont --sql-store <t1dir> describe == ok` (zero PII printed).
if [ "$mode" = sql ]; then
  has_academy=0
  for entry in "${sql_entries[@]}"; do
    IFS=$'\t' read -r domain _ _ <<< "$entry"
    if [[ "$domain" == academy* ]]; then
      has_academy=1
      break
    fi
  done
  if [ "$has_academy" -eq 1 ]; then
    t1dir=$(mktemp -d "$state/.tier1.XXXXXX") || {
      pass_backup=failed; pass_backup_code=tier1_verify_failed
      [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=tier1_verify_failed; }
      code=tier1_verify_failed; remote_state=none; finish 4
    }
    chmod 0700 -- "$t1dir" || {
      pass_backup=failed; pass_backup_code=tier1_verify_failed
      [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=tier1_verify_failed; }
      code=tier1_verify_failed; remote_state=none; finish 4
    }
    for entry in "${sql_entries[@]}"; do
      IFS=$'\t' read -r domain _ fpath <<< "$entry"
      cp -- "$fpath" "$t1dir/${domain}.sqlite" && chmod 0600 -- "$t1dir/${domain}.sqlite" || {
        pass_backup=failed; pass_backup_code=tier1_verify_failed
        [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=tier1_verify_failed; }
        code=tier1_verify_failed; remote_state=none; finish 4
      }
    done
    # Copy `<store>/roles.json` when present (matching `ont` principal.rs R113
    # rules: regular non-symlink, owned by uid 0 or real uid, not group/other
    # writable, <= 65536 bytes) into `$t1dir/roles.json` with mode 0600 so
    # role-checked academy stores admit `ONT_ROLE=academy`.
    python3 -I -c '
import errno, os, stat, sys
ROLES_MAX = 65536
src = os.path.join(sys.argv[1], "roles.json")
dst = os.path.join(sys.argv[2], "roles.json")
rflags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_NOCTTY", 0) | getattr(os, "O_CLOEXEC", 0)
try:
    fd = os.open(src, rflags)
except OSError as e:
    if e.errno == errno.ENOENT:
        sys.exit(0)
    sys.exit(1)
try:
    st = os.fstat(fd)
    uid = os.getuid()
    if not stat.S_ISREG(st.st_mode) or st.st_uid not in (0, uid) or (st.st_mode & 0o022) != 0:
        sys.exit(1)
    chunks = []
    total = 0
    while total <= ROLES_MAX:
        chunk = os.read(fd, ROLES_MAX + 1 - total)
        if not chunk:
            break
        chunks.append(chunk)
        total += len(chunk)
    if total > ROLES_MAX:
        sys.exit(1)
    data = b"".join(chunks)
finally:
    os.close(fd)
wflags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0)
wfd = os.open(dst, wflags, 0o600)
try:
    os.fchmod(wfd, 0o600)
    view = memoryview(data)
    written = 0
    while written < len(data):
        n = os.write(wfd, view[written:])
        if n <= 0:
            sys.exit(1)
        written += n
finally:
    os.close(wfd)
' "$store" "$t1dir" 2> /dev/null || {
      rm -rf -- "$t1dir"
      pass_backup=failed; pass_backup_code=tier1_verify_failed
      [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=tier1_verify_failed; }
      code=tier1_verify_failed; remote_state=none; finish 4
    }
    t1_out=$(printf '{}' | ONT_ROLE=academy ont --sql-store "$t1dir" describe 2> /dev/null) || t1_out=""
    t1_ok=$(python3 -I -c '
import json, sys
try:
    a = json.loads(sys.argv[1])
    print("ok" if isinstance(a, dict) and a.get("status") == "ok" else "")
except Exception:
    pass
' "$t1_out" 2> /dev/null) || t1_ok=""
    rm -rf -- "$t1dir"
    if [ "$t1_ok" != ok ]; then
      pass_backup=failed; pass_backup_code=tier1_verify_failed
      [ -z "$remote" ] || { pass_copy=skipped; pass_copy_code=tier1_verify_failed; }
      code=tier1_verify_failed; remote_state=none; finish 4
    fi
  fi
fi

if [ "$retention" != "null" ] && [ -n "$retention" ]; then
  pass_retention=failed
  pass_retention_code=$(python3 -I -c 'import json, sys
try:
    v = json.loads(sys.argv[1])
    print(v if isinstance(v, str) and v else "retention_failed")
except Exception:
    print("retention_failed")' "$retention" 2>/dev/null || echo retention_failed)
else
  pass_retention=ok; pass_retention_code=ok
fi

[ -n "$remote" ] || finish 0

# From here the remote step; a failure of it leaves the local backup as it is.
remote_state=failed
[ -n "$recipient" ] || { pass_encrypt=failed; pass_encrypt_code=recipient_missing; code=recipient_missing; finish 3; }
if [ -f "$recipient" ] && [ -s "$recipient" ]; then
  rsha=$(sha256sum < "$recipient" 2> /dev/null | cut -d' ' -f1) || rsha=""
  [[ "$rsha" =~ ^[0-9a-f]{64}$ ]] || rsha=""
fi
[ -n "$rsha" ] || { pass_encrypt=failed; pass_encrypt_code=encrypt_failed; code=encrypt_failed; finish 3; }
if [ "$verify_restore" -eq 0 ] && [ -n "$prev" ] && [ "$sha" = "$prev" ] && [ "$rsha" = "$prev_rsha" ]; then
  pass_copy=skipped; pass_copy_code=unchanged
  remote_state=unchanged; finish 0
fi

# Encrypt to the public key of `recipient`, with a GnuPG home of this run: the home of the user is not touched.
command -v gpg > /dev/null 2>&1 || { pass_encrypt=failed; pass_encrypt_code=encrypt_failed; code=encrypt_failed; finish 3; }
work=$(mktemp -d "$state/.enc.XXXXXX") || { pass_encrypt=failed; pass_encrypt_code=encrypt_failed; code=encrypt_failed; finish 3; }
mkdir -m 0700 -- "$work/home" || { pass_encrypt=failed; pass_encrypt_code=encrypt_failed; code=encrypt_failed; finish 3; }

encrypt_one() {
  local src=$1 dst=$2
  gpg --homedir "$work/home" --batch --no-tty --quiet --encrypt --recipient-file "$recipient" --output "$dst" -- "$src" \
    < /dev/null > /dev/null 2>&1 || return 1
  # The encrypted file must exist, be nonempty and not be an SQLite file, whatever gpg did.
  [ -f "$dst" ] && [ -s "$dst" ] \
    && [ "$(head -c 16 -- "$dst" | od -An -v -tx1 | tr -d ' \n')" != 53514c69746520666f726d6174203300 ]
}

# enc_facts <encrypted file>: enc_size (bytes) and enc_md5 of it, computed before the work directory goes.
enc_facts() {
  enc_size=$(stat -c %s -- "$1" 2> /dev/null) || return 1
  enc_md5=$(md5sum < "$1" 2> /dev/null | cut -d' ' -f1) || return 1
  [[ "$enc_size" =~ ^[0-9]+$ ]] && [[ "$enc_md5" =~ ^[0-9a-f]{32}$ ]]
}

# classify <file of rclone's standard error>: one of auth, quota, not_found, rate_limit, network, other by fixed
# patterns; the text itself is read here and never printed or kept.
classify() {
  local e
  e=$(tr '[:upper:]' '[:lower:]' < "$1" 2> /dev/null | head -c 65536) || e=""
  if   grep -Eq 'quota|insufficient (storage|space)|storage (is )?full|no space left' <<< "$e"; then echo quota
  elif grep -Eq 'rate ?limit|too many requests|\b429\b|slow down' <<< "$e"; then echo rate_limit
  elif grep -Eq 'unauthori[sz]ed|unauthenticated|\b401\b|\b403\b|forbidden|invalid_grant|invalid credentials|oauth|token (has )?(been )?(expired|revoked)|permission denied|access denied|insufficient permission' <<< "$e"; then echo auth
  elif grep -Eq 'not found|\b404\b|no such file|does not exist' <<< "$e"; then echo not_found
  elif grep -Eq 'timeout|timed out|connection (refused|reset|closed)|no such host|dial tcp|network is unreachable|temporary failure in name resolution|tls handshake|unexpected eof|broken pipe' <<< "$e"; then echo network
  else echo other; fi
}
# step_failed <step> <exit status>: the diagnostic for last.json, from the error file of this run.
step_failed() { detail_step=$1; detail_exit=$2; detail_class=$(classify "$work/rclone.err"); }

# list_remote: one listing of the remote, `hash;size;path` per line, into `listing` (a failure ends the run).
list_remote() {
  local rc=0
  listing=$(rclone lsf --format hsp --hash MD5 "$remote" 2> "$work/rclone.err") || rc=$?
  if [ "$rc" -ne 0 ]; then pass_list=failed; pass_list_code=remote_list_failed; step_failed lsf "$rc"; code=remote_list_failed; finish 3; fi
  pass_list=ok; pass_list_code=ok
}

# verify_listing <name> <size> <md5>...: every name in the listing with that size and MD5 (an empty hash fails).
verify_listing() {
  python3 -I -c '
import sys
a = sys.argv[1:]
exp = {a[i]: (a[i + 1], a[i + 2].lower()) for i in range(0, len(a), 3)}
seen = {n: [] for n in exp}
for line in sys.stdin.read().split("\n"):
    parts = line.split(";", 2)
    if len(parts) == 3 and parts[2] in seen:
        seen[parts[2]].append((parts[1].strip(), parts[0].strip().lower()))
for n, (size, md5) in exp.items():
    if not seen[n] or any(s != size or len(h) != 32 or h != md5 for s, h in seen[n]):
        sys.exit(1)
' "$@" <<< "$listing" > /dev/null 2>&1
}

# copy_one <source> <remote file>: copyto, the error text kept only in the work directory.
copy_one() {
  local rc=0
  rclone copyto "$1" "$2" > /dev/null 2> "$work/rclone.err" || rc=$?
  if [ "$rc" -ne 0 ]; then pass_copy=failed; pass_copy_code=remote_copy_failed; step_failed copyto "$rc"; code=remote_copy_failed; finish 3; fi
}

# delete_one <name>: deletefile; a failure ends the run as remote_prune_failed.
delete_one() {
  local rc=0
  rclone deletefile "$base$1" > /dev/null 2> "$work/rclone.err" || rc=$?
  if [ "$rc" -ne 0 ]; then pass_prune=failed; pass_prune_code=remote_prune_failed; remote_state=failed; step_failed deletefile "$rc"; code=remote_prune_failed; finish 3; fi
  deleted+=("$1")
}

# candidates <regex>: the path field of the listing that matches, sorted, oldest first.
candidates() { sed -n 's/^[^;]*;[^;]*;//p' <<< "$listing" | grep -E "$1" | LC_ALL=C sort || true; }

stamp=$(now +%Y%m%dT%H%M%SZ)
base=$remote; case "$base" in *:|*/) ;; *) base=$base/ ;; esac

if [ "$mode" = sql ]; then
  enc_paths=(); remote_names=(); domains=(); expect=()
  for entry in "${sql_entries[@]}"; do
    IFS=$'\t' read -r domain fsha fpath <<< "$entry"
    enc=$work/${domain}.gpg
    encrypt_one "$fpath" "$enc" || { pass_encrypt=failed; pass_encrypt_code=encrypt_failed; code=encrypt_failed; finish 3; }
    enc_facts "$enc" || { pass_encrypt=failed; pass_encrypt_code=encrypt_failed; code=encrypt_failed; finish 3; }
    domains+=("$domain")
    enc_paths+=("$enc")
    remote_names+=("${domain}-${stamp}-${fsha:0:12}.sqlite.gpg")
    expect+=("${remote_names[-1]}" "$enc_size" "$enc_md5")
  done
  pass_encrypt=ok; pass_encrypt_code=ok
  for (( i = 0; i < ${#domains[@]}; i++ )); do
    copy_one "${enc_paths[i]}" "$base${remote_names[i]}"
  done
  pass_copy=ok; pass_copy_code=ok
  list_remote
  verify_listing "${expect[@]}" || { pass_verify=failed; pass_verify_code=remote_verify_failed; code=remote_verify_failed; finish 3; }
  pass_verify=ok; pass_verify_code=ok
  remote_state=copied
  remote_name=$(IFS=,; printf '%s' "${remote_names[*]}")
  os_epoch=$(date -u +%s)
  all_gated=1
  for (( i = 0; i < ${#domains[@]}; i++ )); do
    domain=${domains[i]}; name=${remote_names[i]}
    if [[ "$domain" == academy* ]] && [ "$os_epoch" -lt "$ACADEMY_REMOTE_PRUNE_GATE_EPOCH" ]; then
      continue
    fi
    all_gated=0
    mapfile -t old < <(candidates "^${domain}-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite(\.gpg)?$")
    mapfile -t gone < <(printf '%s\n' "${old[@]}" | prune_names "$keep" "$keep_daily" "$name")
    for g in "${gone[@]}"; do
      [ -n "$g" ] || continue
      delete_one "$g"
    done
  done
  if [ "$all_gated" -eq 1 ] && [ "${#domains[@]}" -gt 0 ]; then
    pass_prune=skipped; pass_prune_code=pre_gate_blocked
  else
    pass_prune=ok; pass_prune_code=ok
  fi
elif [ "$mode" = pg ]; then
  enc=$work/backup.gpg
  encrypt_one "$backup" "$enc" || { pass_encrypt=failed; pass_encrypt_code=encrypt_failed; code=encrypt_failed; finish 3; }
  enc_facts "$enc" || { pass_encrypt=failed; pass_encrypt_code=encrypt_failed; code=encrypt_failed; finish 3; }
  pass_encrypt=ok; pass_encrypt_code=ok
  name=pg-hot-${stamp}-${sha:0:12}.dump.gpg
  copy_one "$enc" "$base$name"
  pass_copy=ok; pass_copy_code=ok
  list_remote
  verify_listing "$name" "$enc_size" "$enc_md5" || { pass_verify=failed; pass_verify_code=remote_verify_failed; code=remote_verify_failed; finish 3; }
  pass_verify=ok; pass_verify_code=ok
  remote_state=copied; remote_name=$name
  # Keep legacy .sqlite(.gpg) untouched; prune only pg-hot-*.dump.gpg with the same keep / keep_daily rules.
  mapfile -t old < <(candidates '^pg-hot-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.dump\.gpg$')
  mapfile -t gone < <(printf '%s\n' "${old[@]}" | prune_names "$keep" "$keep_daily" "$name")
  for g in "${gone[@]}"; do
    [ -n "$g" ] || continue
    delete_one "$g"
  done
  pass_prune=ok; pass_prune_code=ok
else
  enc=$work/backup.gpg
  encrypt_one "$backup" "$enc" || { pass_encrypt=failed; pass_encrypt_code=encrypt_failed; code=encrypt_failed; finish 3; }
  enc_facts "$enc" || { pass_encrypt=failed; pass_encrypt_code=encrypt_failed; code=encrypt_failed; finish 3; }
  pass_encrypt=ok; pass_encrypt_code=ok
  name=${stamp}-${sha:0:12}.sqlite.gpg
  copy_one "$enc" "$base$name"
  pass_copy=ok; pass_copy_code=ok
  list_remote   # a here-string below: no pipe, so no SIGPIPE on a long listing
  verify_listing "$name" "$enc_size" "$enc_md5" || { pass_verify=failed; pass_verify_code=remote_verify_failed; code=remote_verify_failed; finish 3; }
  pass_verify=ok; pass_verify_code=ok
  remote_state=copied; remote_name=$name
  # Only names of the two forms this script writes or wrote are candidates; the newest `keep` and the daily ones stay;
  # the new file never goes.
  mapfile -t old < <(candidates '^[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite(\.gpg)?$')
  mapfile -t gone < <(printf '%s\n' "${old[@]}" | prune_names "$keep" "$keep_daily" "$name")
  for g in "${gone[@]}"; do
    [ -n "$g" ] || continue
    delete_one "$g"
  done
  pass_prune=ok; pass_prune_code=ok
fi
finish 0
