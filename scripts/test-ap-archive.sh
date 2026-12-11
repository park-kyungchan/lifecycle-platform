#!/usr/bin/env bash
# Test of scripts/ap-archive (specs/ap/archive.md) with fakes of `rclone`, `gpg`, `gpgconf` and `ont` on PATH and the
# real `zstd` (a fake of it on a check host that has none), every path under one temporary directory but the GnuPG homes of the runs under /dev/shm (R21): the
# forms that answer `usage`, the selection of whole old sessions in a scratch tree, plan, the upload as ciphertext,
# its verification against the fake remote, check-restore to `restorable` with every SHA-256 equal, each refusal and
# each failed step, the lock, a run killed during the upload and the abandonment that follows. No network, no real
# remote, no host record. Run by ./check.
set -uo pipefail
tool=${1:-$(cd "$(dirname "$0")" && pwd -P)/ap-archive}
[ -d /dev/shm ] || { echo "FAIL /dev/shm is absent: the GnuPG home of a run lives there"; exit 1; }
t=$(mktemp -d)
cleanup() {
  # The homes a killed run left under /dev/shm: only those the fake gpg was given.
  if [ -f "$t/calls.log" ]; then
    cat "$t/calls.log" "$t/calls-all.log" 2> /dev/null | sed -n 's|^home \(/dev/shm/ap-archive\.[A-Za-z0-9_]*\)$|\1|p' | sort -u | while read -r h; do rm -rf -- "$h"; done
  fi
  rm -rf -- "$t"
}
trap cleanup EXIT
fake=$t/bin; mkdir -p "$fake" "$t/home" "$t/tmp" "$t/remote/r"
export LC_ALL=C

# fake rclone: the remote `r:dir` is the directory $t/remote/r/dir. Each call is logged; it prints a secret on standard
# error (and on standard output for rcat). lsjson: exit 3 for a directory that does not exist; LSJSON_FAIL=1 exit 1,
# LSJSON_HIDE=1 an empty listing, LSJSON_DUP=1 each object twice, LSJSON_BADMD5=1 another MD5. rcat: logs the first
# byte it receives and `rcat-end` when its input ended; RCAT_KILL=1 kills its parent after 64 bytes; RCAT_FAIL=1 exit 1.
# cat: CAT_FAIL=1 exit 1. Any other verb is logged FORBIDDEN.
cat > "$fake/rclone" <<'FAKE'
#!/usr/bin/env bash
verb=$1; echo "rclone $*" >> "$FAKE_LOG"; echo SECRET_TOKEN >&2
dir() { printf '%s/remote/%s' "$FAKE_DIR" "${1/:/\/}"; }
case "$verb" in
  lsjson)
    [ -z "${LSJSON_FAIL:-}" ] || exit 1
    d=$(dir "${!#}"); [ -d "$d" ] || exit 3
    python3 -I -c '
import hashlib, json, os, sys
d = sys.argv[1]; out = []
for n in sorted(os.listdir(d)):
    data = open(os.path.join(d, n), "rb").read()
    md5 = "0" * 32 if os.environ.get("LSJSON_BADMD5") else hashlib.md5(data).hexdigest()
    o = {"Path": n, "Name": n, "Size": len(data), "MimeType": "application/octet-stream", "ModTime": "2026-12-11T00:00:00Z",
         "IsDir": False, "Hashes": {"md5": md5}, "ID": "id-" + n}
    out += [o, o] if os.environ.get("LSJSON_DUP") else [o]
print(json.dumps([] if os.environ.get("LSJSON_HIDE") else out))
' "$d" ;;
  rcat)
    echo SECRET_TOKEN; f=$(dir "$2"); mkdir -p "${f%/*}"; [ ! -e "$f" ] || echo "OVERWRITE $2" >> "$FAKE_LOG"
    if [ -n "${RCAT_KILL:-}" ]; then head -c 64 > "$f"; kill -9 "$PPID"; sleep 1; exit 1; fi
    if [ -n "${RCAT_FAIL:-}" ]; then cat > /dev/null; exit 1; fi
    cat > "$f"; echo "rcat-first $(od -An -tx1 -N1 "$f" | tr -d ' ')" >> "$FAKE_LOG"; echo "rcat-end $2" >> "$FAKE_LOG" ;;
  cat)
    [ -z "${CAT_FAIL:-}" ] || exit 1
    cat -- "$(dir "$2")" ;;
  *) echo "FORBIDDEN $verb" >> "$FAKE_LOG"; exit 9 ;;
esac
FAKE
# fake gpg: its --homedir must be a directory of mode 0700 under /dev/shm (logged as `home <dir>`). --encrypt writes the
# byte 0x85 (an OpenPGP packet's first byte), `FAKEPGP <digest of the recipient file>` and its input with each byte
# turned by 128; --import keeps the key file in the home; --decrypt undoes --encrypt when the imported key file reads
# `KEY <that digest>`, else exits 2. GPG_MODE: fail (no output, exit 1), plain (its input as it is), late (the
# encryption, then exit 1). It prints a secret on standard error.
cat > "$fake/gpg" <<'FAKE'
#!/usr/bin/env bash
export LC_ALL=C
echo "gpg $*" >> "$FAKE_LOG"; echo SECRET_TOKEN >&2
home=""; rf=""; mode=""; key=""
while [ $# -gt 0 ]; do
  case "$1" in --homedir) home=$2; shift ;; --recipient-file) rf=$2; shift ;; --encrypt) mode=enc ;; --decrypt) mode=dec ;; --import) mode=imp; key=$2; shift ;; esac
  shift
done
[ -d "$home" ] && [ "$(stat -c %a "$home")" = 700 ] && [[ "$home" == /dev/shm/* ]] || { echo "fake gpg: bad home $home" >> "$FAKE_LOG"; exit 9; }
echo "home $home" >> "$FAKE_LOG"
case "$mode" in
  enc)
    [ -f "$rf" ] || exit 9
    case "${GPG_MODE:-}" in fail) cat > /dev/null; exit 1 ;; plain) cat; exit 0 ;; esac
    printf '\205FAKEPGP %s\n' "$(sha256sum < "$rf" | cut -d' ' -f1)"; tr '\000-\377' '\200-\377\000-\177'
    [ "${GPG_MODE:-}" != late ] || exit 1 ;;
  imp) cp -- "$key" "$home/imported" ;;
  dec)
    IFS= read -r head; want=$(cat "$home/imported" 2> /dev/null)
    [ "${head#?}" = "FAKEPGP ${want#KEY }" ] || { cat > /dev/null; exit 2; }
    tr '\000-\377' '\200-\377\000-\177' ;;
  *) exit 9 ;;
esac
FAKE
printf '#!/usr/bin/env bash\necho "gpgconf $*" >> "$FAKE_LOG"\n' > "$fake/gpgconf"
printf '#!/usr/bin/env bash\necho "ont $*" >> "$FAKE_LOG"\nexit 9\n' > "$fake/ont"
chmod +x "$fake/rclone" "$fake/gpg" "$fake/gpgconf" "$fake/ont"
# zstd: the real one when the host has it; else (or with TEST_FAKE_ZSTD=1) a fake that takes exactly the two argument
# lists of the tool, `-q -c` (a line FAKEZSTD, then its input) and `-d -q -c` (the input without that line, else exit 1).
if [ -n "${TEST_FAKE_ZSTD:-}" ] || ! command -v zstd > /dev/null 2>&1; then
  echo "note: no zstd on this host: a fake zstd stands in"
  cat > "$fake/zstd" <<'FAKE'
#!/usr/bin/env bash
export LC_ALL=C
case "$*" in
  "-q -c") printf 'FAKEZSTD\n'; exec cat ;;
  "-d -q -c") IFS= read -r h; [ "$h" = FAKEZSTD ] || { cat > /dev/null; exit 1; }; exec cat ;;
  *) echo "fake zstd: unexpected: $*" >> "$FAKE_LOG"; exit 9 ;;
esac
FAKE
  chmod +x "$fake/zstd"
fi
export FAKE_DIR=$t FAKE_LOG=$t/calls.log PATH="$fake:$PATH" HOME=$t/home GNUPGHOME=$t/home-gnupg-env TMPDIR=$t/tmp
# The calls of each step; every call of the test is kept in calls-all.log for the invariants at the end.
reset() { cat "$FAKE_LOG" >> "$t/calls-all.log" 2> /dev/null; : > "$FAKE_LOG"; }
: > "$FAKE_LOG"

fails=0; ok() { echo "ok   $1"; }; bad() { echo "FAIL $1"; fails=$((fails+1)); }
state=$t/state; remote=$t/remote/r/vps-session-records-enc
rcp=$t/recipient.pub; echo PUBKEY-ONE > "$rcp"; rcp_sha=$(sha256sum < "$rcp" | cut -d' ' -f1)
key=$t/key.asc; echo "KEY $rcp_sha" > "$key"; badkey=$t/other-key.asc; echo "KEY 0000" > "$badkey"
printf '{"remote":"r:vps-store-backup-enc","recipient":"%s"}\n' "$rcp" > "$t/c.json"
printf '{"recipient":"%s"}\n' "$rcp" > "$t/c-noremote.json"
printf '{"remote":"r:vps-store-backup-enc"}\n' > "$t/c-norecipient.json"
export AP_BACKUP_CONFIG=$t/c.json AP_ARCHIVE_STATE=$state AP_ARCHIVE_ROOTS="$t/tree/a:$t/tree/b" AP_ARCHIVE_NOW=2026-12-11T14:00:00Z
ep() { date -u -d "$1" +%s; }
old=$(ep 2026-11-01T00:00:00Z); new=$(ep 2026-12-10T00:00:00Z); cutoff=$(ep 2026-11-27T14:00:00Z)
mk() { mkdir -p "$(dirname "$1")"; printf '%s\n' "$2" > "$1"; touch -d "@$3" "$1"; }

# The scratch tree: two roots, sessions with and without a directory, old and new files, links, and FIFOs where a
# read of a file outside a session would hang (the run's time limit then fails the test).
A=$t/tree/a/projects/p1; B=$t/tree/b/projects/p2
mk "$A/s1.jsonl" '{"s":1}' "$old"; mk "$A/s1/sub/tool.txt" 'tool output of s1' "$old"; ln -s /etc/hostname "$A/s1/link"
mk "$A/s2.jsonl" '{"s":2}' "$old"                                   # a session with no directory
mk "$A/s3.jsonl" '{"s":3}' "$old"; mk "$A/s3/new.txt" 'new' "$new"  # one new file: not selected
mk "$A/s4.jsonl" '{"s":4}' "$new"                                   # new: not selected
mk "$A/s8.jsonl" '{"s":8}' "$cutoff"                                # at the cutoff, not before it: not selected
mk "$t/elsewhere/s5-target.jsonl" '{"s":5}' "$old"; ln -s "$t/elsewhere/s5-target.jsonl" "$A/s5.jsonl"  # a link: no session
mk "$A/s6.jsonl" '{"s":6}' "$old"; mk "$t/elsewhere/s6dir/x.txt" 'x' "$old"; ln -s "$t/elsewhere/s6dir" "$A/s6"  # a link directory: no session
mkdir -p "$A/orphan"; mkfifo "$A/orphan/pipe"                       # a directory without a .jsonl file: no session
mkfifo "$A/notes.fifo" "$t/tree/a/.credentials.json" "$t/tree/a/settings.json"
mk "$B/s7.jsonl" 'ALPHA-CONTENT-OF-S7' "$old"
tree_sums() { find "$t/tree" -type f -exec sha256sum {} + | sort; find "$t/tree" -exec stat -c '%n %Y %s' {} + | sort; }
tree_sums > "$t/tree.before"

run() { timeout 120 python3 -I -B "$tool" "$@" > "$t/out" 2> "$t/err"; rc=$?; cat "$t/out" "$t/err" >> "$t/all-output"; }
js() { python3 -I -c 'import json, sys; r = json.loads(sys.argv[1]); v = eval(sys.argv[2], {"r": r}); print("null" if v is None else v)' "$1" "$2"; }
out() { cat "$t/out"; }
err_is() { [ "$(cat "$t/err")" = "{\"error\":{\"code\":\"$1\"}}" ]; }
last() { python3 -I -c '
import json, sys
recs = {}
for line in open(sys.argv[1]):
    r = json.loads(line); recs[r["id"]] = r
print(json.dumps(recs[sys.argv[2]], separators=(",", ":")))' "$state/log.jsonl" "$1"; }
lines() { wc -l < "$state/log.jsonl" 2> /dev/null || echo 0; }
state_files() { ls -A "$state" | tr '\n' ' '; }
calls() { grep -c "^$1" "$FAKE_LOG" || true; }
homes_gone() { ! sed -n 's|^home ||p' "$FAKE_LOG" | sort -u | while read -r h; do [ ! -e "$h" ] || echo "$h"; done | grep -q .; }

# spec: specs/ap/archive.md#R1
# spec: specs/ap/archive.md#R3
# spec: specs/ap/archive.md#R2
# The forms this unit does not build, and every other list, answer `usage`: exit 2, one line on standard error, none on standard output.
allusage=1
for args in "" "frobnicate" "restore x --into $t/i --key-file $key" "prune x --owner-word k --client c --agent a --session s" \
  "close x --client c --agent a --session s" "plan" "plan session-records extra" "plan session-records --x y" "upload" \
  "upload --verify" "upload session-records --verify x" "upload --verify a --verify b" "check-restore x" \
  "check-restore x --key-file" "check-restore x --key-file $key --key-file $key" "check-restore x y --key-file $key" \
  "check-restore x --other v --key-file $key" "check-restore --key-file=$key x"; do
  # shellcheck disable=SC2086
  run $args
  { [ "$rc" -eq 2 ] && err_is usage && [ ! -s "$t/out" ]; } || { allusage=0; echo "  usage form: [$args] rc=$rc $(cat "$t/err")"; }
done
AP_ARCHIVE_NOW=yesterday run plan session-records; { [ "$rc" -eq 2 ] && err_is usage; } || allusage=0
{ [ "$allusage" = 1 ] && [ ! -e "$state" ] && [ ! -s "$FAKE_LOG" ]; } && ok "usage: restore, prune, close and every other list exit 2 with {\"error\":{\"code\":\"usage\"}}, nothing made, no process" || bad "usage"
run check-restore x --key-file "$key"; [ "$rc" -eq 2 ] && err_is unknown_record && ok "the options of a verb come in any order (check-restore <id> --key-file)" || bad "order rc=$rc"
run check-restore --key-file "$key" x; [ "$rc" -eq 2 ] && err_is unknown_record && ok "the options of a verb come in any order (check-restore --key-file <path> <id>)" || bad "order2 rc=$rc"

# spec: specs/ap/archive.md#R5
run plan task-dirs; p1=$rc; e1=$(cat "$t/err"); run upload task-dirs
{ [ "$p1" -eq 2 ] && [ "$e1" = '{"error":{"code":"unknown_class"}}' ] && [ "$rc" -eq 2 ] && err_is unknown_class && [ ! -s "$t/out" ]; } \
  && ok "a class that is not a row of the table: unknown_class (exit 2), by plan as by upload" || bad "unknown_class $p1 $rc"

# spec: specs/ap/archive.md#R7
# spec: specs/ap/archive.md#R8
# spec: specs/ap/archive.md#R9
# spec: specs/ap/archive.md#R10
rm -rf -- "$state"; reset
run plan session-records
plan_want='{"class":"session-records","cutoff":"2026-11-27T14:00:00Z","sessions":3,"files":4,"bytes":'$(( $(stat -c %s "$A/s1.jsonl") + $(stat -c %s "$A/s1/sub/tool.txt") + $(stat -c %s "$A/s2.jsonl") + $(stat -c %s "$B/s7.jsonl") ))',"links_skipped":1}'
{ [ "$rc" -eq 0 ] && [ "$(out)" = "$plan_want" ] && [ ! -s "$t/err" ]; } && ok "plan: three whole old sessions of two roots, four files, one link skipped, the cutoff now minus 14 days" || bad "plan rc=$rc $(out) $(cat "$t/err")"
{ [ ! -e "$state" ] && [ ! -s "$FAKE_LOG" ]; } && ok "plan reads neither settings, remote nor state: no state directory, no process" || bad "plan touched $(cat "$FAKE_LOG")"
AP_ARCHIVE_ROOTS=$t/no-such-root run plan session-records
{ [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["sessions"]')" = 0 ]; } && ok "plan exits 0 when nothing is selected" || bad "plan empty rc=$rc"

# spec: specs/ap/archive.md#R6
rm -rf -- "$state"
AP_BACKUP_CONFIG=$t/c-norecipient.json run upload session-records; r1=$rc; e1=$(cat "$t/err")
AP_BACKUP_CONFIG=$t/absent.json run upload session-records; r2=$rc; e2=$(cat "$t/err")
AP_BACKUP_CONFIG=$t/c-noremote.json run upload session-records; r3=$rc; e3=$(cat "$t/err")
AP_BACKUP_CONFIG=$t/c-noremote.json run upload --verify x; r4=$rc; e4=$(cat "$t/err")
AP_BACKUP_CONFIG=$t/c-noremote.json run check-restore x --key-file "$key"; r5=$rc; e5=$(cat "$t/err")
{ [ "$r1$r2$r3$r4$r5" = 22222 ] && [ "$e1" = '{"error":{"code":"recipient_missing"}}' ] && [ "$e2" = "$e1" ] \
  && [ "$e3" = '{"error":{"code":"remote_missing"}}' ] && [ "$e4" = "$e3" ] && [ "$e5" = "$e3" ] && [ ! -s "$FAKE_LOG" ] \
  && [ "$(state_files)" = "lock " ] && [ "$(stat -c %a "$state")" = 700 ]; } \
  && ok "settings: recipient_missing, remote_missing (exit 2, no process); the state directory is made 0700 and holds the lock alone" || bad "settings $r1$r2$r3$r4$r5 $(state_files)"

# spec: specs/ap/archive.md#R4
holder() { python3 -I -c 'import fcntl, subprocess, sys; f = open(sys.argv[1], "a"); fcntl.flock(f, fcntl.LOCK_EX); sys.exit(subprocess.run(sys.argv[2:]).returncode)' "$state/lock" "$@"; }
holder timeout 60 python3 -I -B "$tool" upload session-records > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 2 ] && err_is busy && [ ! -s "$t/out" ] && [ ! -s "$FAKE_LOG" ] && [ ! -e "$state/log.jsonl" ]; } && ok "busy: another run holds the lock: upload refused busy without waiting, nothing changed" || bad "busy rc=$rc"
holder timeout 60 python3 -I -B "$tool" check-restore x --key-file "$key" > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 2 ] && err_is busy; } && ok "busy: check-restore too" || bad "busy check-restore rc=$rc"
holder timeout 60 python3 -I -B "$tool" plan session-records > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 0 ] && [ "$(out)" = "$plan_want" ]; } && ok "plan takes no lock: it runs while another run holds it" || bad "plan under lock rc=$rc"

# spec: specs/ap/archive.md#R11
# spec: specs/ap/archive.md#R12
LSJSON_FAIL=1 run upload session-records
{ [ "$rc" -eq 3 ] && err_is remote_failed && [ ! -s "$t/out" ] && [ ! -e "$state/log.jsonl" ] && [ "$(calls 'rclone ')" -eq 1 ]; } \
  && ok "a listing that fails: remote_failed (exit 3) before any other step" || bad "list fail rc=$rc"
reset; AP_ARCHIVE_ROOTS=$t/no-such-root run upload session-records
{ [ "$rc" -eq 0 ] && [ "$(out)" = '{"state":"nothing_selected"}' ] && [ ! -e "$state/log.jsonl" ] && [ "$(calls 'rclone rcat')" -eq 0 ] && [ "$(calls 'gpg ')" -eq 0 ]; } \
  && ok "nothing selected: {\"state\":\"nothing_selected\"}, exit 0, no record and no write to the remote" || bad "nothing rc=$rc $(out)"

# spec: specs/ap/archive.md#R13
# spec: specs/ap/archive.md#R14
# spec: specs/ap/archive.md#R15
# spec: specs/ap/archive.md#R16
# spec: specs/ap/archive.md#R17
# spec: specs/ap/archive.md#R18
# spec: specs/ap/archive.md#R31
# spec: specs/ap/archive.md#R32
# spec: specs/ap/archive.md#R33
# The first upload: the record at the end is verified.
reset; run upload session-records; rec=$(out); id=$(js "$rec" 'r["id"]')
python3 -I -c '
import gzip, sys
sys.stdout.buffer.write(gzip.decompress(open(sys.argv[1], "rb").read()))' "$state/$id.manifest.gz" > "$t/manifest" 2> /dev/null
msha=$(sha256sum < "$t/manifest" | cut -d' ' -f1)
{ [ "$rc" -eq 0 ] && [ ! -s "$t/err" ] && [[ "$id" =~ ^session-records-older-14d-20261211T140000Z-[0-9a-f]{8}$ ]] && [ "${id##*-}" = "${msha:0:8}" ] \
  && [ "$(js "$rec" 'r["state"]')" = verified ] && [ "$(js "$rec" 'r["sha256"]')" = "$msha" ]; } \
  && ok "upload: exit 0, the id <class>-older-14d-<now>-<8 hex of the manifest>, the record verified, its sha256 that of the manifest" || bad "upload rc=$rc $rec $(cat "$t/err")"
want_manifest=$(python3 -I -c '
import hashlib, json, os, sys
rows = []
for p in sys.argv[1:]:
    st = os.stat(p); data = open(p, "rb").read()
    rows.append({"path": p[1:], "size": len(data), "mtime_ns": st.st_mtime_ns, "sha256": hashlib.sha256(data).hexdigest()})
rows.sort(key=lambda r: r["path"])
sys.stdout.write("".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows))' "$A/s1.jsonl" "$A/s1/sub/tool.txt" "$A/s2.jsonl" "$B/s7.jsonl")
[ "$(cat "$t/manifest")" = "$want_manifest" ] && ok "the manifest: one line a file, sorted by path (absolute without its first /), size, mtime_ns, sha256; nothing outside the three sessions" || bad "manifest $(cat "$t/manifest")"
{ [ "$(js "$rec" 'list(r)')" = "['id', 'class', 'cutoff', 'sessions', 'files', 'bytes', 'links_skipped', 'remote', 'remote_id', 'md5', 'remote_bytes', 'sha256', 'recipient_sha256', 'state']" ] \
  && [ "$(js "$rec" '(r["class"], r["cutoff"], r["sessions"], r["files"], r["links_skipped"], r["recipient_sha256"])')" = "('session-records', '2026-11-27T14:00:00Z', 3, 4, 1, '$rcp_sha')" ] \
  && [ "$(js "$rec" 'r["bytes"]')" = "$(js "$plan_want" 'r["bytes"]')" ] \
  && [ "$(js "$rec" 'r["remote"]')" = "r:vps-session-records-enc/$id.tar.zst.gpg" ] && [ "$(js "$rec" 'r["remote_id"]')" = "id-$id.tar.zst.gpg" ] \
  && [ "$(js "$rec" 'r["md5"]')" = "$(md5sum < "$remote/$id.tar.zst.gpg" | cut -d' ' -f1)" ] && [ "$(js "$rec" 'r["remote_bytes"]')" = "$(stat -c %s "$remote/$id.tar.zst.gpg")" ]; } \
  && ok "the record: exactly the fields, remote <name>:<directory>/<id>.tar.zst.gpg, remote_id, md5 and byte count of the ciphertext" || bad "record $rec"
states=$(python3 -I -c 'import json, sys; print(" ".join(json.loads(l)["state"] for l in open(sys.argv[1])))' "$state/log.jsonl")
up=$(sed -n 1p "$state/log.jsonl")
{ [ "$states" = "uploading uploaded verified" ] && [ "$(js "$up" '(r["md5"], r["remote_id"], r["remote_bytes"])')" = "('', '', None)" ] \
  && [ "$(js "$up" 'r["sha256"]')" = "$msha" ]; } && ok "the log: uploading (md5 and remote_id empty), uploaded, verified; each line the whole record" || bad "log states: $states"
gl=$(grep '^gpg ' "$FAKE_LOG" | head -n 1)
{ [ "$(calls 'gpg ')" -eq 1 ] && [[ "$gl" == "gpg --homedir /dev/shm/ap-archive."*" --batch --no-tty --quiet --encrypt --recipient-file $rcp" ]] \
  && [[ "$gl" != *symmetric* ]] && [[ "$gl" != *passphrase* ]] && homes_gone; } && ok "gpg: one public-key encryption to the recipient file in a 0700 home of the run, removed at its end" || bad "gpg: $gl"
{ [ "$(grep '^rcat-first ' "$FAKE_LOG")" = "rcat-first 85" ] && [ "$(head -c 1 "$remote/$id.tar.zst.gpg" | od -An -tx1 | tr -d ' ')" = 85 ] \
  && ! grep -aq 'ALPHA-CONTENT-OF-S7\|tool output of s1' "$remote/$id.tar.zst.gpg" && ! grep -aq '"sha256"' "$remote/$id.tar.zst.gpg"; } \
  && ok "only ciphertext left: the first byte rclone rcat received is an OpenPGP packet's, no plain file or manifest on the remote" || bad "ciphertext"
{ [ "$(state_files)" = "lock log.jsonl $id.manifest.gz " ] && [ -z "$(ls -A "$t/tmp")" ] && [ "$(ls "$remote")" = "$id.tar.zst.gpg" ]; } \
  && ok "nothing staged: the state directory holds the lock, the log and the manifest; the temporary directory is empty" || bad "staged: $(state_files) / $(ls -A "$t/tmp")"
tree_sums > "$t/tree.after"; cmp -s "$t/tree.before" "$t/tree.after" && ok "no file of the tree is changed" || bad "tree changed"

# spec: specs/ap/archive.md#R20
# spec: specs/ap/archive.md#R21
# check-restore: the object read back with the key file given, every member equal to the manifest.
reset; run check-restore "$id" --key-file "$key"; crec=$(out)
{ [ "$rc" -eq 0 ] && [ ! -s "$t/err" ] && [ "$(js "$crec" 'r["state"]')" = restorable ] && [ "$(last "$id")" = "$crec" ] \
  && [ "$(js "$crec" '{k: v for k, v in r.items() if k != "state"}')" = "$(js "$rec" '{k: v for k, v in r.items() if k != "state"}')" ]; } \
  && ok "check-restore: exit 0, every member's name, size and SHA-256 equal: the record restorable" || bad "check-restore rc=$rc $crec $(cat "$t/err")"
gi=$(grep '^gpg .*--import' "$FAKE_LOG"); gd=$(grep '^gpg .*--decrypt' "$FAKE_LOG")
{ [[ "$gi" == "gpg --homedir /dev/shm/ap-archive."*" --batch --no-tty --quiet --import $key" ]] && [[ "$gd" == "gpg --homedir /dev/shm/ap-archive."*" --batch --no-tty --quiet --decrypt" ]] \
  && [ "$(calls 'rclone cat ')" -eq 1 ] && grep -q "^rclone cat r:vps-session-records-enc/$id.tar.zst.gpg$" "$FAKE_LOG" && homes_gone \
  && [ "$(state_files)" = "lock log.jsonl $id.manifest.gz " ] && [ -z "$(ls -A "$t/tmp")" ]; } \
  && ok "check-restore: the key file imported into a 0700 home under /dev/shm, removed at the end; no member written to disk" || bad "check-restore gpg: $gi / $gd"
run check-restore "$id" --key-file "$key"; { [ "$rc" -eq 2 ] && err_is record_not_verified && [ ! -s "$t/out" ]; } && ok "check-restore of a restorable record: record_not_verified (exit 2)" || bad "not verified rc=$rc"
run check-restore no-such-id --key-file "$key"; { [ "$rc" -eq 2 ] && err_is unknown_record; } && ok "check-restore of an id the log does not hold: unknown_record" || bad "unknown rc=$rc"

# spec: specs/ap/archive.md#R19
# spec: specs/ap/archive.md#R34
# Between uploaded and verified: the listing hides the object, then holds it twice, with another MD5, or fails.
nowv=2026-12-11T14:01:00Z
reset; AP_ARCHIVE_NOW=$nowv LSJSON_HIDE=1 run upload session-records; vrec=$(out); vid=$(js "$vrec" 'r["id"]')
{ [ "$rc" -eq 3 ] && err_is readback_mismatch && [ "$(js "$vrec" 'r["state"]')" = uploaded ] && [ "$(last "$vid")" = "$vrec" ] && [ -f "$remote/$vid.tar.zst.gpg" ]; } \
  && ok "no object of the name in the listing: readback_mismatch (exit 3), the record stays uploaded" || bad "hide rc=$rc $vrec"
run check-restore "$vid" --key-file "$key"; { [ "$rc" -eq 2 ] && err_is record_not_verified; } && ok "check-restore of an uploaded record: record_not_verified" || bad "uploaded check-restore rc=$rc"
LSJSON_DUP=1 run upload --verify "$vid"; d1=$rc; e1=$(cat "$t/err")
LSJSON_BADMD5=1 run upload --verify "$vid"; d2=$rc; e2=$(cat "$t/err")
LSJSON_FAIL=1 run upload --verify "$vid"; d3=$rc; e3=$(cat "$t/err")
{ [ "$d1$d2$d3" = 333 ] && [ "$e1" = '{"error":{"code":"readback_mismatch"}}' ] && [ "$e2" = "$e1" ] && [ "$e3" = '{"error":{"code":"remote_failed"}}' ] \
  && [ "$(js "$(last "$vid")" 'r["state"]')" = uploaded ]; } && ok "upload --verify: two objects of the name or another MD5 readback_mismatch, a failed listing remote_failed; still uploaded" || bad "verify faults $d1$d2$d3"
reset; run upload --verify "$vid"
{ [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = verified ] && [ "$(last "$vid")" = "$(out)" ] && [ "$(calls 'rclone ')" -eq 1 ] && [ "$(calls 'rclone lsjson')" -eq 1 ] && [ "$(calls 'gpg ')" -eq 0 ]; } \
  && ok "upload --verify reads the remote again: verified, with one listing and no other process" || bad "verify rc=$rc $(out)"
run upload --verify "$vid"; v1=$rc; e1=$(cat "$t/err"); run upload --verify no-such-id
{ [ "$v1" -eq 2 ] && [ "$e1" = '{"error":{"code":"record_not_uploaded"}}' ] && [ "$rc" -eq 2 ] && err_is unknown_record; } \
  && ok "upload --verify: record_not_uploaded for a verified record, unknown_record for an unknown id" || bad "verify refusals $v1 $rc"

# spec: specs/ap/archive.md#R24
# A changed object (one byte of a file's content, read back through the same decryption) and a wrong key.
python3 -I -c '
import subprocess, sys
p = sys.argv[1]; data = open(p, "rb").read()
head, body = data.split(b"\n", 1)
rot = bytes((b + 128) % 256 for b in range(256))
plain = subprocess.run(["zstd", "-d", "-q", "-c"], input=body.translate(rot), capture_output=True, check=True).stdout
assert plain.count(b"ALPHA-CONTENT-OF-S7") == 1
plain = plain.replace(b"ALPHA-CONTENT-OF-S7", b"OMEGA-CONTENT-OF-S7")
body = subprocess.run(["zstd", "-q", "-c"], input=plain, capture_output=True, check=True).stdout.translate(rot)
open(p, "wb").write(head + b"\n" + body)' "$remote/$vid.tar.zst.gpg" || bad "tamper"
lines_before=$(lines)
run check-restore "$vid" --key-file "$key"
{ [ "$rc" -eq 3 ] && err_is restore_mismatch && [ "$(js "$(out)" 'r["state"]')" = verified ] && [ "$(lines)" = "$lines_before" ]; } \
  && ok "a member whose SHA-256 differs: restore_mismatch (exit 3), the state unchanged" || bad "mismatch rc=$rc $(cat "$t/err")"
mv "$state/$vid.manifest.gz" "$t/vid.manifest.gz"; printf '{"path":"x","size":1,"mtime_ns":1,"sha256":"00"}\n' | gzip > "$state/$vid.manifest.gz"
run check-restore "$vid" --key-file "$key"; { [ "$rc" -eq 3 ] && err_is restore_mismatch; } && ok "a manifest file whose SHA-256 is not the record's: restore_mismatch" || bad "manifest sha rc=$rc"
mv "$t/vid.manifest.gz" "$state/$vid.manifest.gz"
run check-restore "$vid" --key-file "$badkey"; b1=$rc; e1=$(cat "$t/err"); CAT_FAIL=1 run check-restore "$vid" --key-file "$key"
{ [ "$b1" -eq 3 ] && [ "$e1" = '{"error":{"code":"stream_failed"}}' ] && [ "$rc" -eq 3 ] && err_is remote_failed && [ "$(lines)" = "$lines_before" ] && homes_gone; } \
  && ok "another key: stream_failed; an object that cannot be read: remote_failed; the state unchanged, the homes removed" || bad "key/cat $b1 $rc"

# A stream that fails: gpg ends 1 with nothing, gpg writes no OpenPGP packet, gpg ends 1 after its output, rclone ends 1.
n=2; streamok=1
for mode in GPG_MODE=fail GPG_MODE=plain GPG_MODE=late RCAT_FAIL=1; do
  n=$((n+1)); reset
  env "$mode" AP_ARCHIVE_NOW="2026-12-11T14:0$n:00Z" timeout 120 python3 -I -B "$tool" upload session-records > "$t/out" 2> "$t/err"; rc=$?
  fid=$(js "$(out)" 'r["id"]')
  { [ "$rc" -eq 3 ] && err_is stream_failed && [ "$(js "$(out)" 'r["state"]')" = uploading ] && [ "$(last "$fid")" = "$(out)" ] && ! grep -q '^rcat-end' "$FAKE_LOG" && homes_gone; } \
    || { streamok=0; echo "  $mode rc=$rc $(out) $(cat "$t/err")"; }
  case $mode in GPG_MODE=fail|GPG_MODE=plain) [ "$(calls 'rclone rcat')" -eq 0 ] || { streamok=0; echo "  $mode: rclone rcat started"; } ;; esac
  [ "$(grep -c '^abandoned$' <(python3 -I -c 'import json, sys; [print(json.loads(l)["state"]) for l in open(sys.argv[1])]' "$state/log.jsonl"))" -eq $((n-3)) ] || { streamok=0; echo "  $mode: abandoned count"; }
done
[ "$streamok" = 1 ] && ok "a failed process of the stream: stream_failed (exit 3), the record stays uploading, rclone never sees the end of its input; no rcat without an OpenPGP packet; each next upload abandons the last" || bad "stream failures"

# A run killed during the upload, then the next upload: the abandonment names the object the listing holds.
reset; { AP_ARCHIVE_NOW=2026-12-11T14:10:00Z RCAT_KILL=1 run upload session-records; } 2> /dev/null
kid=$(python3 -I -c 'import json, sys; print([json.loads(l) for l in open(sys.argv[1])][-1]["id"])' "$state/log.jsonl")
tree_sums > "$t/tree.after"
{ [ "$rc" -eq 137 ] && [ "$(js "$(last "$kid")" 'r["state"]')" = uploading ] && [ -f "$remote/$kid.tar.zst.gpg" ] && cmp -s "$t/tree.before" "$t/tree.after"; } \
  && ok "killed during the upload: the record says uploading, no local file is changed" || bad "kill rc=$rc"
reset; AP_ARCHIVE_NOW=2026-12-11T14:11:00Z run upload session-records; nid=$(js "$(out)" 'r["id"]')
ab=$(last "$kid")
{ [ "$rc" -eq 0 ] && [ "$(js "$ab" 'r["state"]')" = abandoned ] && [ "$(js "$ab" 'r["remote_object"]')" = "$kid.tar.zst.gpg" ] && [ -f "$remote/$kid.tar.zst.gpg" ] \
  && [ "$(js "$(out)" 'r["state"]')" = verified ] && [ "$nid" != "$kid" ]; } \
  && ok "the next upload: the killed record abandoned with remote_object, the object left on the remote, a new archive verified" || bad "abandon rc=$rc $ab"
run check-restore "$nid" --key-file "$key"; [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] && ok "the new archive reads back restorable" || bad "nid check-restore rc=$rc"
# spec: specs/ap/archive.md#R38
# An id already used is never written again: the same now and the same selection fail before any write.
lines_before=$(lines); reset; AP_ARCHIVE_NOW=2026-12-11T14:11:00Z run upload session-records
{ [ "$rc" -eq 3 ] && err_is stream_failed && [ "$(calls 'rclone rcat')" -eq 0 ] && [ "$(( $(lines) - lines_before ))" -eq 0 ]; } && ok "an id the log already holds: the upload fails before it writes, the remote object is not overwritten" || bad "reuse rc=$rc"

# The invariants across every run.
reset
! grep -q '^FORBIDDEN\|^OVERWRITE\|^ont \|^fake gpg: bad home\|^fake zstd' "$t/calls-all.log" && [ "$(sed -n 's/^rclone \([a-z]*\) .*/\1/p' "$t/calls-all.log" | sort -u | tr '\n' ' ')" = "cat lsjson rcat " ] && ok "no rclone verb but lsjson, rcat and cat, no object overwritten, no ont call" || bad "forbidden: $(grep '^FORBIDDEN\|^OVERWRITE\|^ont \|^fake gpg' "$t/calls-all.log")"
! grep -q SECRET_TOKEN "$t/all-output" "$state/log.jsonl" && ! grep -q 'PUBKEY-ONE\|KEY ' "$t/all-output" && ok "no output and no record holds what gpg or rclone printed, a key or a recipient" || bad "secret printed"
tree_sums > "$t/tree.after"; cmp -s "$t/tree.before" "$t/tree.after" && ok "no file of the tree is changed or deleted by any run" || bad "tree changed at the end"
[ -z "$(ls -A "$t/tmp")" ] && [ "$(ls -A "$state" | grep -v '\.manifest\.gz$' | tr '\n' ' ')" = "lock log.jsonl " ] && ok "after every run the state directory holds the lock, the log and manifests only" || bad "state: $(state_files)"

[ "$fails" -eq 0 ] && echo "test-ap-archive: ok" || { echo "test-ap-archive: $fails failed"; exit 1; }
