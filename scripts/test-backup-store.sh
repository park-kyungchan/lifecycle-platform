#!/usr/bin/env bash
# Test of scripts/backup-store.sh with a fake `ont`, a fake `rclone` and (but for the round trip) a fake `gpg` on PATH,
# every path under one temporary directory: each exit and each `code`, the name form, the encryption and the rule that
# a plain file never leaves, the pruning of a remote that holds foreign files and both name forms, an unchanged digest
# and key, a busy lock, the settings refusals, the working files, and last.json after a kill. The round trip makes its
# own key pair with the real gpg of the PATH the test started with (skipped, and printed, when there is none).
# Run by ./check.
set -uo pipefail
script=${1:-$(cd "$(dirname "$0")" && pwd -P)/backup-store.sh}
origpath=$PATH; realgpg=$(command -v gpg || true)
t=$(mktemp -d); gh=""
cleanup() {
  if [ -n "$gh" ]; then gpgconf --homedir "$gh" --kill all > /dev/null 2>&1; rm -rf -- "$gh"; fi
  rm -rf -- "$t"
}
trap cleanup EXIT
fake=$t/bin; fakegpg=$t/fakegpg; mkdir -p "$fake" "$fakegpg" "$t/remote/r" "$t/home"
# fake ont: `--store S backup` copies S (file or dir of `<domain>.sqlite` files) into $t/backups/ and answers like the engine;
# ONT_FAIL=1 refuses; ONT_BAD_SHA=1 corrupts a reported sha256; ONT_EMPTY_FILES=1 returns empty files=[].
cat > "$fake/ont" <<'FAKE'
#!/usr/bin/env bash
if [ "$1" = --sql-store ] && [ "$3" = describe ] && [ "$#" -eq 3 ]; then
  echo "ont --role=${ONT_ROLE:-} $*" >> "$FAKE_LOG"
  [ "${ONT_ROLE:-}" = academy ] || { echo '{"code":"role_not_admitted","status":"refused"}'; exit 2; }
  [ -d "$2" ] || { echo '{"code":"store_not_found","status":"refused"}'; exit 2; }
  [ -z "${ONT_DESCRIBE_FAIL:-}" ] || { echo '{"code":"store_failure","status":"refused"}'; exit 2; }
  roles_res=$(python3 -I -c '
import json, os, stat, sys
p = os.path.join(sys.argv[1], "roles.json")
if not os.path.lexists(p):
    print("roles_file_absent")
    sys.exit(0)
try:
    st = os.lstat(p)
    uid = os.getuid()
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        print("roles_file_unusable"); sys.exit(0)
    if st.st_uid not in (0, uid) or (st.st_mode & 0o777) != 0o600:
        print("roles_file_unusable"); sys.exit(0)
    data = json.load(open(p, "r", encoding="utf-8"))
    roles = data.get("principals", {}).get(f"uid:{uid}", [])
    if isinstance(roles, list) and "academy" in roles:
        print("ok")
    else:
        print("role_not_listed")
except Exception:
    print("roles_file_unusable")
' "$2")
  [ "$roles_res" = ok ] || { printf '{"code":"role_not_admitted","detail":"%s","status":"refused"}\n' "$roles_res"; exit 2; }
  echo '{"status":"ok","result":{"domains":["academy_memory","academy_read"]}}'
  exit 0
fi
[ "$1" = --store ] && [ "$3" = backup ] && [ "$#" -eq 3 ] || { echo "fake ont: unexpected: $*" >> "$FAKE_LOG"; exit 9; }
echo "ont $*" >> "$FAKE_LOG"
[ -z "${ONT_FAIL:-}" ] || { echo '{"code":"store_not_found","status":"refused"}'; exit 2; }
mkdir -p "$FAKE_DIR/backups"; n=$(ls "$FAKE_DIR/backups" | wc -l)
if [ -n "${ONT_EMPTY_FILES:-}" ]; then
  printf '{"result":{"files":[],"retention_failure":%s},"status":"ok"}\n' "${ONT_RETENTION:-null}"
  exit 0
fi
if [ -d "$2" ]; then
  items=()
  for src in "$2"/*.sqlite; do
    [ -f "$src" ] || continue
    dom=$(basename "$src" .sqlite)
    f=$FAKE_DIR/backups/${dom}-${n}.sqlite
    cp "$src" "$f"
    s=$(sha256sum "$f" | cut -d' ' -f1)
    [ -z "${ONT_BAD_SHA:-}" ] || s=0000000000000000000000000000000000000000000000000000000000000000
    items+=("$(printf '{"domain":"%s","path":"%s","sha256":"%s"}' "$dom" "$f" "$s")")
  done
  joined=$(IFS=,; printf '%s' "${items[*]}")
  printf '{"result":{"files":[%s],"retention_failure":%s},"status":"ok"}\n' "$joined" "${ONT_RETENTION:-null}"
else
  f=$FAKE_DIR/backups/ontology-$n.sqlite
  cp "$2" "$f"; s=$(sha256sum "$f" | cut -d' ' -f1)
  [ -z "${ONT_BAD_SHA:-}" ] || s=0000000000000000000000000000000000000000000000000000000000000000
  printf '{"result":{"edits_log":"written","path":"%s","retention_failure":%s,"sha256":"%s"},"status":"ok"}\n' "$f" "${ONT_RETENTION:-null}" "$s"
fi
FAKE
# fake rclone: the remote `r:dir` is the directory $t/remote/r/dir; it prints a secret on both streams.
# lsf answers `rclone lsf --format hsp --hash MD5 <remote>`: `<md5>;<size>;<path>` per entry (a directory: empty hash,
# size -1, a path ending /). Modes: RCLONE_FAIL=<verb> exits RCLONE_EXIT (default 1), after printing RCLONE_ERR (a known
# error text) on stderr; LSF_HIDE=<regex> makes a listing that holds such an entry fail (a truncated listing);
# LSF_DROP=<regex> leaves the entries out; LSF_BAD=size|md5|emptyhash corrupts the entries of regular files whose path
# matches LSF_BAD_RE (default: all).
cat > "$fake/rclone" <<'FAKE'
#!/usr/bin/env bash
verb=$1; echo "rclone $*" >> "$FAKE_LOG"; echo SECRET_TOKEN; echo SECRET_TOKEN >&2
dir() { printf '%s/remote/%s' "$FAKE_DIR" "${1/:/\/}"; }
[ "${RCLONE_FAIL:-}" != "$verb" ] || { [ -z "${RCLONE_ERR:-}" ] || echo "$RCLONE_ERR" >&2; exit "${RCLONE_EXIT:-1}"; }
case "$verb" in
  copyto) [ "$(head -c 15 "$2")" != "SQLite format 3" ] || echo PLAIN_COPIED >> "$FAKE_LOG"; cp "$2" "$(dir "${3%/*}")/${3##*/}" ;;
  lsf) [ "$2 $3 $4 $5" = "--format hsp --hash MD5" ] || exit 9
       [ -z "${KILL_PIDFILE:-}" ] || kill -9 "$(cat "$KILL_PIDFILE")"; d=$(dir "$6")
       # the names are read into a variable first: no pipe whose reader may stop early (SIGPIPE under pipefail)
       names=$(ls -p "$d"); [ -z "${LSF_HIDE:-}" ] || ! grep -q "$LSF_HIDE" <<< "$names" || exit 1
       ls -p "$d" | { [ -z "${LSF_DROP:-}" ] && cat || grep -v "$LSF_DROP"; } | while IFS= read -r e; do
         case "$e" in */) printf ';-1;%s\n' "$e"; continue ;; esac
         h=$(md5sum < "$d/$e" | cut -d' ' -f1); z=$(stat -c %s "$d/$e")
         if [ -n "${LSF_BAD:-}" ] && [[ "$e" =~ ${LSF_BAD_RE:-.} ]]; then
           case "$LSF_BAD" in size) z=$((z + 1)) ;; md5) h=00000000000000000000000000000000 ;; emptyhash) h="" ;; esac
         fi
         printf '%s;%s;%s\n' "$h" "$z" "$e"
       done
       [ -z "${LSF_EXTRA:-}" ] || seq 1 "$LSF_EXTRA" | sed 's/^/;0;zz-foreign-name-of-some-length-/' ;;
  deletefile) rm "$(dir "${2%/*}")/${2##*/}" ;;
  *) exit 9 ;;
esac
FAKE
# fake gpg: writes FAKEPGP, the digest of the recipient file and the input to --output; it prints a secret on both
# streams and needs its --homedir to exist. GPG_MODE: copy (the input as it is), empty (exit 0, no output), emptyfile
# (exit 0, an empty output), fail (exit 1).
cat > "$fakegpg/gpg" <<'FAKE'
#!/usr/bin/env bash
echo "gpg $*" >> "$FAKE_LOG"; echo SECRET_TOKEN; echo SECRET_TOKEN >&2
args=("$@"); out=""; rf=""; home=""
for (( i = 0; i < $#; i++ )); do
  case "${args[i]}" in --output) out=${args[i+1]} ;; --recipient-file) rf=${args[i+1]} ;; --homedir) home=${args[i+1]} ;; esac
done
in=${args[$#-1]}
[ -d "$home" ] && [ -f "$rf" ] && [ -f "$in" ] || { echo "fake gpg: unexpected: $*" >> "$FAKE_LOG"; exit 9; }
case "${GPG_MODE:-normal}" in
  copy) cp "$in" "$out" ;;
  empty) ;;
  emptyfile) : > "$out" ;;
  fail) exit 1 ;;
  *) { echo "FAKEPGP $(sha256sum < "$rf" | cut -d' ' -f1)"; cat "$in"; } > "$out" ;;
esac
FAKE
chmod +x "$fake/ont" "$fake/rclone" "$fakegpg/gpg"
# the home of the user running the script must stay untouched: HOME is an empty directory, GNUPGHOME names nothing.
export FAKE_DIR=$t FAKE_LOG=$t/calls.log PATH="$fake:$fakegpg:$PATH" HOME=$t/home GNUPGHOME=$t/home-gnupg-env
fails=0; ok() { echo "ok   $1"; }; bad() { printf 'FAIL: test-backup-store %s\n' "$(printf '%s' "$1" | tr '\n' ' ')"; fails=$((fails+1)); }
state=$t/state\ dir; store=$t/my\ store.sqlite; echo one > "$store"
conf() { printf '{"store":"%s","state":"%s"%s}\n' "$store" "$state" "${1:-}" > "$t/c.json"; }
run() { AP_BACKUP_CONFIG=$t/c.json bash "$script" > "$t/out" 2> "$t/err"; rc=$?; }
rec() { python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); v = eval(sys.argv[2], {"r": r}); print("null" if v is None else v)' "$state/last.json" "$1"; }
calls() { grep -c "^rclone $1" "$t/calls.log" || true; }
remote_files() { ls "$t/remote/r/dir" | tr '\n' ' '; }
rcp=$t/recipient.pub; echo PUBKEY-ONE > "$rcp"; rcp_sha=$(sha256sum < "$rcp" | cut -d' ' -f1)
R=',"remote":"r:dir","recipient":"'$rcp'"'
gcalls() { grep -c '^gpg ' "$t/calls.log" || true; }
nothing_left() { ! grep -q '^\(gpg\|rclone\) ' "$t/calls.log"; }
state_clean() { [ "$(ls -A "$state" | tr '\n' ' ')" = "last.json lock " ]; }
mkdir -p "$t/remote/r/dir"; conf "$R"

# a remote copy: name form, record, exit 0, only the three verbs, no secret anywhere.
run; name=$(rec 'r["remote_name"]')
# (changed from the base: the name ends .sqlite.gpg, and the remote file is the encryption of the store, not its bytes.)
sha=$(rec 'r["sha256"]'); path=$(rec 'r["backup"]')
{ [ "$rc" -eq 0 ] && [[ "$name" =~ ^[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite\.gpg$ ]] && [ "$(rec 'r["remote"]')" = copied ] && [ "$(rec 'r["code"]')" = null ] \
  && [ "$(remote_files)" = "$name " ] && ! cmp -s "$t/remote/r/dir/$name" "$store" && [ "$(head -n 1 "$t/remote/r/dir/$name")" = "FAKEPGP $rcp_sha" ] \
  && tail -n +2 "$t/remote/r/dir/$name" | cmp -s - "$store"; } && ok "copied: exit 0, name form <time>-<12 of digest>.sqlite.gpg, the remote holds the encryption of the bytes" || bad "copied rc=$rc $(cat "$t/err" "$t/out")"
{ [[ "$name" == *"-${sha:0:12}.sqlite.gpg" ]] && [ "$(sha256sum < "$path" | cut -d' ' -f1)" = "$sha" ] && [ "$(rec 'r["bytes"]')" = "$(stat -c %s "$path")" ] \
  && [ "$(cat "$t/out")" = "backup: ok $path" ] && [ "$(rec 'r["retention_failure"]')" = null ] && [ "$(rec 'r["deleted"]')" = '[]' ] && [ "$(rec 'r["recipient_sha256"]')" = "$rcp_sha" ] \
  && [ "$(rec 'list(r)')" = "['at', 'store', 'backup', 'sha256', 'bytes', 'retention_failure', 'remote', 'remote_name', 'recipient_sha256', 'deleted', 'code']" ]; } \
  && ok "record: exactly the members, digest, bytes, path, recipient digest, line 'backup: ok <path>'" || bad "record $(cat "$state/last.json")"
! grep -rq SECRET_TOKEN "$t/out" "$t/err" "$state" && ! grep -v '^rclone \(copyto\|lsf\|deletefile\) \|^ont \|^gpg ' "$t/calls.log" | grep -q . && ok "no credential in output or record; only copyto, lsf, deletefile, gpg and ont backup run" || bad "secret or verb"
# the gpg call: public-key encryption to the recipient file, a home of this run under state, no passphrase, no symmetric key, no import.
gl=$(grep '^gpg ' "$t/calls.log" | head -n 1)
{ [ "$(gcalls)" -eq 1 ] && [[ "$gl" == *" --batch "* ]] && [[ "$gl" == *" --encrypt "* ]] && [[ "$gl" == *" --recipient-file $rcp "* ]] && [[ "$gl" == *" --homedir $state/.enc."* ]] \
  && [[ "$gl" != *symmetric* ]] && [[ "$gl" != *passphrase* ]] && [[ "$gl" != *import* ]] && [[ "$gl" != *" -c "* ]]; } && ok "gpg: one call, --batch --encrypt --recipient-file <recipient>, a home under state, no passphrase" || bad "gpg call: $gl"
src=$(grep '^rclone copyto ' "$t/calls.log" | head -n 1 | cut -d' ' -f3-)
[[ "$src" == "$state/.enc."* ]] && ok "the source of the copy is the encrypted file of this run, under state" || bad "copy source: $src"
state_clean && ok "after the run state holds lock and last.json only" || bad "state: $(ls -A "$state")"

# an unchanged store: the digest equals the previous copied one: nothing copied or deleted.
: > "$t/calls.log"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = unchanged ] && [ "$(rec 'r["remote_name"]')" = null ] && [ "$(calls copyto)" -eq 0 ] && [ "$(calls lsf)" -eq 0 ] \
  && [ "$(calls deletefile)" -eq 0 ] && [ "$(remote_files)" = "$name " ] && [ "$(rec 'r["sha256"]')" = "$sha" ]; } && ok "unchanged digest: exit 0, remote unchanged, nothing copied or deleted" || bad "unchanged rc=$rc"
[ "$(gcalls)" -eq 0 ] && [ "$(rec 'r["recipient_sha256"]')" = "$rcp_sha" ] && ok "unchanged: no gpg call, the record keeps the recipient digest" || bad "unchanged gpg"
run; [ "$(rec 'r["remote"]')" = unchanged ] && ok "a second unchanged run stays unchanged" || bad "second unchanged"
echo two > "$store"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [ "$(rec 'r["sha256"]')" != "$sha" ]; } && ok "a changed store is copied again" || bad "changed rc=$rc"

# the rule of unchanged: the same digest AND the same key digest. A record of the base's script has no recipient_sha256; a changed key is a new key.
echo same > "$store"; run; [ "$(rec 'r["remote"]')" = copied ] || bad "3c setup"
python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); del r["recipient_sha256"]; json.dump(r, open(sys.argv[1], "w"))' "$state/last.json"
: > "$t/calls.log"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [ "$(calls copyto)" -eq 1 ] && [ "$(gcalls)" -eq 1 ] && [ "$(rec 'r["recipient_sha256"]')" = "$rcp_sha" ]; } \
  && ok "a previous record without recipient_sha256 never counts: the unchanged store is copied" || bad "3c base record rc=$rc"
: > "$t/calls.log"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = unchanged ] && nothing_left; } && ok "same digest and same key: unchanged, no gpg and no rclone call" || bad "3c same rc=$rc"
echo PUBKEY-TWO > "$rcp"; : > "$t/calls.log"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [ "$(calls copyto)" -eq 1 ] && [ "$(rec 'r["recipient_sha256"]')" != "$rcp_sha" ] \
  && [ "$(rec 'r["recipient_sha256"]')" = "$(sha256sum < "$rcp" | cut -d' ' -f1)" ]; } && ok "another recipient file: the unchanged store is copied again" || bad "3c other key rc=$rc"
echo PUBKEY-ONE > "$rcp"

# pruning: sixteen files of the script's form and foreign names; the newest fourteen of the form stay, foreigners stay.
rm -rf "$t/remote/r/dir"; mkdir -p "$t/remote/r/dir/subdir"; cd "$t/remote/r/dir"
for i in $(seq 1 16); do : > "$(printf '2020%02d01T000000Z-0123456789ab.sqlite' "$i")"; done
: > 'notes.txt'; : > '20200101T000000Z-short.sqlite'; : > 'a b.sqlite'; : > '$(touch pwn).sqlite'; cd "$OLDPWD"
echo three > "$store"; run; name=$(rec 'r["remote_name"]')
form=$(ls "$t/remote/r/dir" | grep -cE '^[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite(\.gpg)?$')
{ [ "$rc" -eq 0 ] && [ "$form" -eq 14 ] && [ -e "$t/remote/r/dir/$name" ] && [ -e "$t/remote/r/dir/notes.txt" ] && [ -e "$t/remote/r/dir/a b.sqlite" ] \
  && [ -e "$t/remote/r/dir/\$(touch pwn).sqlite" ] && [ -e "$t/remote/r/dir/20200101T000000Z-short.sqlite" ] && [ -d "$t/remote/r/dir/subdir" ] \
  && [ ! -e "$t/remote/r/dir/20200101T000000Z-0123456789ab.sqlite" ] && [ -e "$t/remote/r/dir/20200401T000000Z-0123456789ab.sqlite" ] \
  && [ ! -e "$t/remote/r/dir/pwn" ] && [ ! -e "$PWD/pwn" ] \
  && [ "$(rec 'r["deleted"]')" = "['20200101T000000Z-0123456789ab.sqlite', '20200201T000000Z-0123456789ab.sqlite', '20200301T000000Z-0123456789ab.sqlite']" ]; } \
  && ok "pruning: 16 old of the form + 2 foreign (and odd) names: newest 14 stay, only the 3 oldest of the form deleted, foreign kept" || bad "prune rc=$rc form=$form $(cat "$state/last.json")"
# a keep of 1 keeps only the new file of the form.
sleep 1; conf "$R,\"keep\":1"; echo four > "$store"; run
{ [ "$rc" -eq 0 ] && [ "$(ls "$t/remote/r/dir" | grep -cE '^[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite(\.gpg)?$')" -eq 1 ] && [ -e "$t/remote/r/dir/notes.txt" ]; } && ok "keep 1 leaves the newest file of the form" || bad "keep 1 rc=$rc"

# keep_daily: besides the newest keep=2, the newest file of each of the newest 3 UTC days stays; the rest of the form goes.
mkdir -p "$t/remote/r/daily"
for day in 01 02 03 04 05; do for hh in 01 02 03; do echo old > "$t/remote/r/daily/202001${day}T${hh}0000Z-aaaaaaaaaaaa.sqlite.gpg"; done; done
echo x > "$t/remote/r/daily/notes.txt"
printf '{"store":"%s","state":"%s","remote":"r:daily","recipient":"%s","keep":2,"keep_daily":3}\n' "$store" "$state" "$rcp" > "$t/c.json"
echo daily > "$store"; run; name=$(rec 'r["remote_name"]')
left=$(ls "$t/remote/r/daily" | tr '\n' ' ')
{ [ "$rc" -eq 0 ] && [ "$left" = "20200104T030000Z-aaaaaaaaaaaa.sqlite.gpg 20200105T030000Z-aaaaaaaaaaaa.sqlite.gpg $name notes.txt " ] \
  && [ "$(rec 'len(r["deleted"])')" -eq 13 ]; } \
  && ok "keep_daily 3 with keep 2: the new file, the newest of 2020-01-05 and of 2020-01-04 stay; 13 older deleted; foreign kept" || bad "keep_daily rc=$rc left=$left"
conf "$R"
# a listing of more than 64 KiB after the new name: the name is still found (no SIGPIPE of the match), the run ends 0 and prunes.
conf "$R,\"keep\":2"; echo big > "$store"
LSF_EXTRA=4000 run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [ "$(rec 'r["code"]')" = null ] && [ "$(ls "$t/remote/r/dir" | grep -cE '^[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite(\.gpg)?$')" -le 2 ]; } \
  && ok "a remote listing over 64 KiB: the name is found, exit 0, pruned" || bad "big listing rc=$rc $(cat "$t/out")"

# pruning over both name forms: the plain copies of the base's script and the encrypted ones, newest keep=3 together.
rm -rf "$t/remote/r/dir"; mkdir -p "$t/remote/r/dir/subdir"; cd "$t/remote/r/dir"
: > 20200101T000000Z-aaaaaaaaaaaa.sqlite; : > 20200201T000000Z-bbbbbbbbbbbb.sqlite.gpg; : > 20200301T000000Z-cccccccccccc.sqlite
: > 20200401T000000Z-dddddddddddd.sqlite.gpg; : > 20200501T000000Z-eeeeeeeeeeee.sqlite
: > notes.txt; : > 20200101T000000Z-short.sqlite.gpg; : > x.sqlite.gpg; : > 20200101T000000Z-aaaaaaaaaaaa.sqlite.gpg.bak; cd "$OLDPWD"
conf "$R,\"keep\":3"; echo both > "$store"; : > "$t/calls.log"; run; name=$(rec 'r["remote_name"]')
order=$(grep '^rclone deletefile ' "$t/calls.log" | sed 's|.*/||' | tr '\n' ' ')
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [ -e "$t/remote/r/dir/$name" ] \
  && [ ! -e "$t/remote/r/dir/20200101T000000Z-aaaaaaaaaaaa.sqlite" ] && [ ! -e "$t/remote/r/dir/20200201T000000Z-bbbbbbbbbbbb.sqlite.gpg" ] && [ ! -e "$t/remote/r/dir/20200301T000000Z-cccccccccccc.sqlite" ] \
  && [ -e "$t/remote/r/dir/20200401T000000Z-dddddddddddd.sqlite.gpg" ] && [ -e "$t/remote/r/dir/20200501T000000Z-eeeeeeeeeeee.sqlite" ] \
  && [ -e "$t/remote/r/dir/notes.txt" ] && [ -e "$t/remote/r/dir/20200101T000000Z-short.sqlite.gpg" ] && [ -e "$t/remote/r/dir/x.sqlite.gpg" ] \
  && [ -e "$t/remote/r/dir/20200101T000000Z-aaaaaaaaaaaa.sqlite.gpg.bak" ] && [ -d "$t/remote/r/dir/subdir" ] \
  && [ "$order" = "20200101T000000Z-aaaaaaaaaaaa.sqlite 20200201T000000Z-bbbbbbbbbbbb.sqlite.gpg 20200301T000000Z-cccccccccccc.sqlite " ] \
  && [ "$(rec 'r["deleted"]')" = "['20200101T000000Z-aaaaaaaaaaaa.sqlite', '20200201T000000Z-bbbbbbbbbbbb.sqlite.gpg', '20200301T000000Z-cccccccccccc.sqlite']" ] \
  && ! grep -q '^rclone [^cld]' "$t/calls.log"; } \
  && ok "prune both forms: the newest 3 of .sqlite and .sqlite.gpg together stay, the older are deleted oldest first, the new file and foreign names stay, deleted lists exactly those" \
  || bad "prune both forms rc=$rc order=$order $(remote_files) $(cat "$state/last.json")"
conf "$R"

# a missing recipient: the remote step ends recipient_missing before any gpg or rclone call; the local backup stays.
conf ',"remote":"r:dir"'; echo norecipient > "$store"; : > "$t/calls.log"; run; p=$(rec 'r["backup"]')
{ [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = recipient_missing ] && [ "$(rec 'r["remote"]')" = failed ] && [ "$(rec 'r["recipient_sha256"]')" = null ] && nothing_left \
  && [ -f "$p" ] && [ "$(cat "$t/out")" = "backup: recipient_missing $p" ] && state_clean; } && ok "recipient_missing: exit 3, no gpg and no rclone call, the local backup stays" || bad "recipient_missing rc=$rc $(cat "$t/out")"
# a recipient file that is absent, empty or not a regular file: encrypt_failed, nothing run.
: > "$t/rcp-empty"; mkdir -p "$t/rcp-dir"
for rf in "$t/rcp-absent" "$t/rcp-empty" "$t/rcp-dir"; do
  conf ",\"remote\":\"r:dir\",\"recipient\":\"$rf\""; echo "rf-${rf##*/}" > "$store"; : > "$t/calls.log"; run; p=$(rec 'r["backup"]')
  { [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = encrypt_failed ] && [ "$(rec 'r["remote"]')" = failed ] && [ "$(rec 'r["recipient_sha256"]')" = null ] && nothing_left \
    && [ -f "$p" ] && [ "$(cat "$t/out")" = "backup: encrypt_failed $p" ] && state_clean; } && ok "recipient ${rf##*/}: encrypt_failed, exit 3, no gpg and no rclone call" || bad "recipient ${rf##*/} rc=$rc"
done
# gpg not on PATH: encrypt_failed, no rclone call.
mkdir -p "$t/nogpg"
for tool in bash env python3 mkdir flock rm date mktemp chmod mv sha256sum cut head od tr grep sort cp cat ls kill seq sed wc dirname tail; do
  ln -sf "$(PATH=$origpath command -v "$tool")" "$t/nogpg/$tool"
done
conf "$R"; echo nogpg > "$store"; : > "$t/calls.log"; PATH="$fake:$t/nogpg" run
{ [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = encrypt_failed ] && [ "$(rec 'r["remote"]')" = failed ] && nothing_left && state_clean; } && ok "gpg not on PATH: encrypt_failed, exit 3, no rclone call" || bad "no gpg rc=$rc $(cat "$t/out")"

# a plain file never leaves: gpg that copies its input, exits 0 with no output, with an empty output, or exits 1.
printf 'SQLite format 3\0%s' "plain-store-bytes" > "$store"; rm -rf "$t/remote/r/dir"; mkdir -p "$t/remote/r/dir"; conf "$R"
good=1
for mode in copy empty emptyfile fail; do
  : > "$t/calls.log"; GPG_MODE=$mode run; p=$(rec 'r["backup"]')
  { [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = encrypt_failed ] && [ "$(rec 'r["remote"]')" = failed ] && ! grep -q '^rclone ' "$t/calls.log" && ! grep -q PLAIN_COPIED "$t/calls.log" \
    && [ -z "$(remote_files)" ] && [ -f "$p" ] && cmp -s "$p" "$store" && [ "$(cat "$t/out")" = "backup: encrypt_failed $p" ] && state_clean && ! grep -rq SECRET_TOKEN "$t/out" "$t/err" "$state"; } || { good=0; bad "plain never leaves, gpg $mode: rc=$rc $(cat "$t/out")"; }
done
[ "$good" -eq 1 ] && ok "plain never leaves: a gpg that copies its input, writes nothing, writes an empty file or fails ends encrypt_failed, exit 3, rclone is never called, the local backup stays"

# no remote: exit 0, remote none, neither gpg nor rclone runs (a recipient or none).
conf ""; : > "$t/calls.log"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = none ] && [ "$(calls '')" -eq 0 ] && [ "$(gcalls)" -eq 0 ] && [ "$(rec 'r["sha256"]')" != null ]; } && ok "no remote: exit 0, remote none, rclone never runs" || bad "none rc=$rc"
conf ",\"recipient\":\"$rcp\""; : > "$t/calls.log"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = none ] && nothing_left && [ "$(rec 'r["recipient_sha256"]')" = null ] && state_clean; } && ok "no remote with a recipient: no gpg call, no rclone call, recipient_sha256 null" || bad "none+recipient rc=$rc"
conf ',"remote":""'; : > "$t/calls.log"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = none ] && [ "$(calls '')" -eq 0 ] && [ "$(gcalls)" -eq 0 ]; } && ok "an empty remote is no remote" || bad "empty remote rc=$rc"
ONT_RETENTION='"prune_failed"' run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["retention_failure"]')" = prune_failed ]; } && ok "retention_failure is recorded as the engine answered" || bad "retention"

# the four failures of the remote step and the failed backup.
conf "$R"; echo five > "$store"
for pair in "copyto remote_copy_failed" "lsf remote_list_failed" "deletefile remote_prune_failed"; do
  set -- $pair; echo "x$1" > "$store"; : > "$t/calls.log"
  [ "$1" = deletefile ] && for i in 1 2 3; do : > "$t/remote/r/dir/2020010${i}T000000Z-0123456789ab.sqlite"; done
  [ "$1" = deletefile ] && conf "$R,\"keep\":1"
  RCLONE_FAIL=$1 run; p=$(rec 'r["backup"]')
  { [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = "$2" ] && [ "$(rec 'r["remote"]')" = failed ] && [ -f "$p" ] && [ "$(cat "$t/out")" = "backup: $2 $p" ]; } \
    && ok "$2: exit 3, the local backup stays, line 'backup: $2 <path>'" || bad "$2 rc=$rc $(cat "$t/out" "$t/err")"
  state_clean || bad "$2: state holds $(ls -A "$state")"
  conf "$R"
done
echo hide > "$store"; LSF_HIDE='gpg$' run
{ [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = remote_list_failed ]; } && ok "remote_list_failed: the listing lacks the new name: exit 3" || bad "list hides rc=$rc"
# after a failed remote step the same digest is copied again (a failed record is not a previous copy).
: > "$t/calls.log"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [ "$(calls copyto)" -eq 1 ]; } && ok "a digest whose remote step failed is copied on the next run" || bad "retry rc=$rc"
: > "$t/calls.log"; ONT_FAIL=1 run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = backup_failed ] && [ "$(rec 'r["backup"]')" = null ] && [ "$(cat "$t/out")" = "backup: backup_failed -" ] && [ "$(calls '')" -eq 0 ] && [ "$(gcalls)" -eq 0 ] && state_clean; } \
  && ok "backup_failed: exit 4, line 'backup: backup_failed -', nothing copied or deleted" || bad "backup_failed rc=$rc"
! grep -q '^ont .*\(compact\|schema\|action\)' "$t/calls.log" && ok "the script runs only 'ont --store S backup'" || bad "other ont verb"

# the new file is verified on the remote before anything is deleted: the listing (hash, size, path) must show every new
# name with the size and MD5 of the local encrypted file. A missing name, a wrong size, a wrong MD5 or an empty hash:
# remote_verify_failed, exit 3, remote failed, nothing deleted, no remote_detail, no secret anywhere.
leak_free() { ! grep -rq SECRET_TOKEN "$t/out" "$t/err" "$state" && { [ -z "${1:-}" ] || ! grep -rqF -- "$1" "$t/out" "$t/err" "$state" "$t/remote"; }; }
vclean() { rm -rf "$t/remote/r/dir"; mkdir -p "$t/remote/r/dir"; for i in 1 2 3; do : > "$t/remote/r/dir/2020010${i}T000000Z-0123456789ab.sqlite"; done; : > "$t/remote/r/dir/notes.txt"; }
conf "$R,\"keep\":1"
for pair in "LSF_BAD=size" "LSF_BAD=md5" "LSF_BAD=emptyhash" "LSF_DROP=gpg\$"; do
  vclean; echo "verify-$pair" > "$store"; : > "$t/calls.log"
  env "$pair" bash -c 'AP_BACKUP_CONFIG=$1 bash "$2" > "$3" 2> "$4"' x "$t/c.json" "$script" "$t/out" "$t/err"; rc=$?; p=$(rec 'r["backup"]')
  { [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = remote_verify_failed ] && [ "$(rec 'r["remote"]')" = failed ] && [ "$(rec 'r["deleted"]')" = '[]' ] \
    && [ "$(rec '"remote_detail" in r')" = False ] && [ "$(calls deletefile)" -eq 0 ] && [ "$(calls lsf)" -eq 1 ] && [ -f "$p" ] \
    && [ "$(cat "$t/out")" = "backup: remote_verify_failed $p" ] && [ "$(ls "$t/remote/r/dir" | grep -c '^2020010')" -eq 3 ] && state_clean && leak_free; } \
    && ok "remote_verify_failed ($pair): exit 3, remote failed, nothing deleted, no detail, no secret" || bad "verify $pair rc=$rc $(cat "$t/out" "$t/err")"
done
# the same with several domains: one domain's file wrong (LSF_BAD_RE) fails the run, nothing deleted.
vsql=$t/vsql; mkdir -p "$vsql"; printf 'SQLite format 3\0w1' > "$vsql/work.sqlite"; printf 'SQLite format 3\0a1' > "$vsql/notes.sqlite"
rm -rf "$t/remote/r/dir"; mkdir -p "$t/remote/r/dir"; : > "$t/remote/r/dir/work-20200101T000000Z-cccccccccccc.sqlite.gpg"; : > "$t/remote/r/dir/work-20200201T000000Z-dddddddddddd.sqlite.gpg"
printf '{"store":"%s","state":"%s","remote":"r:dir","recipient":"%s","keep":1}\n' "$vsql" "$state" "$rcp" > "$t/c.json"; : > "$t/calls.log"
LSF_BAD=md5 LSF_BAD_RE='^work-2026' run
{ [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = remote_verify_failed ] && [ "$(calls copyto)" -eq 2 ] && [ "$(calls lsf)" -eq 1 ] && [ "$(calls deletefile)" -eq 0 ] \
  && [ "$(ls "$t/remote/r/dir" | grep -c '^work-2020')" -eq 2 ] && state_clean && leak_free; } \
  && ok "remote_verify_failed, two domains: one wrong MD5 stops every deletion" || bad "verify sql rc=$rc $(cat "$t/out" "$t/err")"
sleep 1; : > "$t/calls.log"; run   # a new second: new names; the files of the failed run above are older candidates too
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [ "$(rec '"remote_detail" in r')" = False ] && [ "$(calls lsf)" -eq 1 ] && [ "$(calls deletefile)" -eq 4 ] \
  && grep -q '^rclone lsf --format hsp --hash MD5 r:dir$' "$t/calls.log" && [ "$(rec 'len(r["deleted"])')" -eq 4 ] && [ "$(ls "$t/remote/r/dir" | wc -l)" -eq 2 ]; } \
  && ok "two domains verified: one listing (hash, size, path), the older files of both domains deleted, no remote_detail" || bad "verify sql ok rc=$rc del=$(calls deletefile) lsf=$(calls lsf) $(grep '^rclone' "$t/calls.log") $(cat "$state/last.json")"

# a failed copy, listing or deletefile: remote_detail {step, exit, class}, the class from rclone's error text, which is
# printed nowhere and kept in no file; the decoy secret neither.
conf "$R,\"keep\":1"
cls() { # <error text> <expected class>
  local txt=$1 want=$2
  vclean; echo "detail-$want-$RANDOM" > "$store"; : > "$t/calls.log"
  RCLONE_FAIL=copyto RCLONE_ERR="$txt" RCLONE_EXIT=7 run; p=$(rec 'r["backup"]')
  { [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = remote_copy_failed ] && [ "$(rec 'r["remote_detail"]')" = "{'step': 'copyto', 'exit': 7, 'class': '$want'}" ] \
    && [ "$(cat "$t/out")" = "backup: remote_copy_failed $p" ] && state_clean && leak_free "$txt"; } \
    && ok "remote_detail copyto: class $want, exit 7, the error text and the decoy nowhere" || bad "detail $want rc=$rc $(cat "$t/out" "$t/err" "$state/last.json")"
}
cls 'Failed to copy: googleapi: Error 403: The user has exceeded their Drive storage quota, storageQuotaExceeded' quota
cls 'Failed to copy: googleapi: Error 403: Rate Limit Exceeded, rateLimitExceeded' rate_limit
cls 'Failed to create file system: couldn'"'"'t get token: oauth2: cannot fetch token: 400 Bad Request {"error": "invalid_grant"}' auth
cls 'Failed to copy: googleapi: Error 401: Invalid Credentials, authError' auth
cls 'Failed to copy: directory not found' not_found
cls 'Failed to copy: Put "https://example.invalid/upload": dial tcp: lookup example.invalid: no such host' network
cls 'Failed to copy: something odd happened' other
cls '' other
# the listing and the deletefile fail with their own step, exit and class.
vclean; echo detail-lsf > "$store"; : > "$t/calls.log"
RCLONE_FAIL=lsf RCLONE_ERR='error listing: i/o timeout' RCLONE_EXIT=5 run
{ [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = remote_list_failed ] && [ "$(rec 'r["remote_detail"]')" = "{'step': 'lsf', 'exit': 5, 'class': 'network'}" ] && state_clean && leak_free 'i/o timeout'; } \
  && ok "remote_detail lsf: step lsf, exit 5, class network" || bad "detail lsf rc=$rc $(cat "$state/last.json")"
vclean; echo detail-del > "$store"; : > "$t/calls.log"
RCLONE_FAIL=deletefile RCLONE_ERR='object not found: 404' RCLONE_EXIT=4 run
{ [ "$rc" -eq 3 ] && [ "$(rec 'r["code"]')" = remote_prune_failed ] && [ "$(rec 'r["remote_detail"]')" = "{'step': 'deletefile', 'exit': 4, 'class': 'not_found'}" ] && state_clean && leak_free 'object not found'; } \
  && ok "remote_detail deletefile: step deletefile, exit 4, class not_found" || bad "detail deletefile rc=$rc $(cat "$state/last.json")"
# a run that does not fail the remote step has no remote_detail (absent: null to a reader).
vclean; echo detail-none > "$store"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r.get("remote_detail")')" = null ] && [ "$(rec '"remote_detail" in r')" = False ]; } && ok "no remote failure: remote_detail absent (null)" || bad "detail none rc=$rc"
conf "$R"

# a busy lock: exit 0, `backup: busy`, the record untouched.
cp "$state/last.json" "$t/before.json"; : > "$t/calls.log"
flock "$state/lock" sleep 20 & holder=$!; sleep 0.5; run; pkill -P "$holder"; kill "$holder" 2> /dev/null; wait "$holder" 2> /dev/null
{ [ "$rc" -eq 0 ] && [ "$(cat "$t/out")" = "backup: busy" ] && cmp -s "$state/last.json" "$t/before.json" && [ ! -s "$t/calls.log" ]; } && ok "busy lock: exit 0, 'backup: busy', nothing run, record untouched" || bad "busy rc=$rc $(cat "$t/out")"

# lock_free: the fake rclone that ends a killed run outlives it and holds the inherited lock descriptor for a moment; the next
# run would answer `backup: busy` and remove nothing. Wait (bounded) until the lock can be taken, then release it.
lock_free() { flock -w 20 "$state/lock" true; }

# a kill between the copy and the listing: last.json is the previous record, whole; with no previous one, absent (never partial).
echo kill1 > "$store"; run; cp "$state/last.json" "$t/before.json"; echo kill2 > "$store"
krc=$( (KILL_PIDFILE=$t/pid AP_BACKUP_CONFIG=$t/c.json bash -c 'echo $$ > "$1"; exec bash "$2"' x "$t/pid" "$script" > /dev/null 2>&1; echo $?) 2> /dev/null)
lock_free
{ [ "$krc" -eq 137 ] && cmp -s "$state/last.json" "$t/before.json" && python3 -I -c 'import json, sys; json.load(open(sys.argv[1]))' "$state/last.json" \
  && [ -z "$(ls -A "$state" | grep '^\.last')" ] && ls -A "$state" | grep -q '^\.enc\.'; } && ok "kill between copy and listing: last.json is the previous record, whole (the working files of the killed run are left)" || bad "kill rc=$krc"
run; { [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && state_clean; } && ok "the run after a kill recovers (the lock is free, the digest is copied, the left working files are removed)" || bad "after kill rc=$rc $(ls -A "$state")"
rm -rf "$state"; echo kill3 > "$store"
: $( (KILL_PIDFILE=$t/pid AP_BACKUP_CONFIG=$t/c.json bash -c 'echo $$ > "$1"; exec bash "$2"' x "$t/pid" "$script" > /dev/null 2>&1; echo $?) 2> /dev/null)
lock_free
[ ! -e "$state/last.json" ] && [ -z "$(ls -A "$state" | grep '^\.last')" ] && ok "kill on the first run: no last.json and no partial file" || bad "kill first run"
run; { [ "$rc" -eq 0 ] && state_clean; } && ok "the first run after that kill leaves lock and last.json only" || bad "after first kill rc=$rc $(ls -A "$state")"

# settings that are refused: exit 2 before the lock; nothing runs, no record, nothing under a bad path.
rm -rf "$state"; : > "$t/calls.log"
for bad_conf in ',"remote":"r:../x"' ',"remote":"r:dir; touch pwn"' ',"remote":"-r:dir"' ',"remote":"r:dir x"' ',"remote":"dir"' ',"remote":"r:$(id)"' ',"remote":5' ',"keep":0' ',"keep":61' ',"keep":"5"' ',"keep":true' ',"keep":1.5' ',"keep_daily":-1' ',"keep_daily":401' ',"keep_daily":"3"' ',"keep_daily":true'; do
  conf ",\"remote\":\"r:dir\"$bad_conf"; case "$bad_conf" in *remote*) conf "$bad_conf" ;; esac
  run; { [ "$rc" -eq 2 ] && [ ! -e "$state" ] && [ ! -s "$t/calls.log" ] && [ ! -e "$PWD/pwn" ] && [ -z "$(cat "$t/out")" ]; } || bad "refuse $bad_conf rc=$rc"
done; ok "refused settings (shell characters, spaces, a leading dash, no colon, wrong types, keep out of 1..60, keep_daily out of 0..400): exit 2, nothing run"
good=1
for bad_rcp in '"rel/path"' '5' '"/a\u0001b"' '"/a\nb"' '""' 'null' '["/x"]' 'true'; do
  conf ",\"remote\":\"r:dir\",\"recipient\":$bad_rcp"; : > "$t/calls.log"; run
  { [ "$rc" -eq 2 ] && [ ! -e "$state" ] && [ ! -s "$t/calls.log" ] && [ -z "$(cat "$t/out")" ]; } || { good=0; bad "refuse recipient $bad_rcp rc=$rc"; }
  conf ",\"recipient\":$bad_rcp"; run; { [ "$rc" -eq 2 ] && [ ! -e "$state" ] && [ ! -s "$t/calls.log" ]; } || { good=0; bad "refuse recipient (no remote) $bad_rcp rc=$rc"; }
done
[ "$good" -eq 1 ] && ok "refused recipient (relative, a number, a control character, empty, null, a list, a boolean): exit 2, nothing run, no state"
echo '{"store":"relative","state":"'"$state"'"}' > "$t/c.json"; run; [ "$rc" -eq 2 ] && ok "a relative path is refused" || bad "relative rc=$rc"
echo 'not json' > "$t/c.json"; run; [ "$rc" -eq 2 ] && ok "a settings file that is not JSON is refused" || bad "not json rc=$rc"
AP_BACKUP_CONFIG= bash "$script" > /dev/null 2>&1; [ "$?" -eq 2 ] && ok "an empty AP_BACKUP_CONFIG is refused" || bad "empty config var"
[ "$(ls "$t"/state* 2> /dev/null | wc -l)" -eq 0 ] || bad "a refusal made a state directory"

# the round trip with the real gpg of the PATH the test started with: its own key pair, in a short path (the agent's
# socket path is bounded), removed at exit with its agent.
if [ -z "$realgpg" ]; then
  echo "skip round trip: gpg is not on PATH"
  [ -z "${CHECK_SKIPS:-}" ] || echo backup-round-trip >> "$CHECK_SKIPS"
else
  # /tmp when it is writable; else the scratch TMPDIR (a stage's view), where the path may be too long for the socket.
  gh=$(mktemp -d /tmp/bkgpg.XXXXXX 2> /dev/null || mktemp -d "${TMPDIR:-/tmp}/g.XXXXXX"); chmod 700 "$gh"
  g() { "$realgpg" --homedir "$gh" --batch --pinentry-mode loopback --passphrase '' "$@"; }
  # gpg_said <recipient file>: after a failed round trip, the real gpg's version and what it says to the encryption
  # backup-store.sh makes (its options, a GnuPG home of its own), run again here; each line begins "  gpg> ".
  gpg_said() {
    local home=$t/said-gnupg
    rm -rf -- "$home" "$t/said.gpg"; mkdir -m 0700 -- "$home"
    {
      "$realgpg" --version 2>&1 | head -n 2
      "$realgpg" --homedir "$home" --batch --no-tty --quiet --encrypt --recipient-file "$1" --output "$t/said.gpg" -- "$store" < /dev/null 2>&1
      echo "exit $?"
    } | sed 's/^/  gpg> /'
    rm -rf -- "$home" "$t/said.gpg"
  }
  # the longest socket gpg-agent makes in its home is S.gpg-agent.browser; sun_path holds 108 bytes with the NUL, and gpg-agent refuses a path of 107.
  if [ "$((${#gh} + 1 + 19))" -gt 106 ]; then
    bad "round trip: the GnuPG home path is too long for gpg-agent's socket ($((${#gh} + 20)) > 106 bytes): $gh; set a shorter TMPDIR"
  # The key pair is made at a fixed past time: one made now is "created in the future" for gpg, which then refuses
  # it, whenever the clock steps back before the encryption (the check host's clock steps).
  elif g --faked-system-time 20200101T000000 --quick-generate-key backup-test@example.invalid default default never > /dev/null 2>&1 \
      && g --export > "$t/rt.pub" 2> /dev/null && g --armor --export > "$t/rt.asc" 2> /dev/null && [ -s "$t/rt.pub" ] && [ -s "$t/rt.asc" ]; then
    rm -rf "$state" "$t/remote/r/dir"; mkdir -p "$t/remote/r/dir"; : > "$t/calls.log"; good=1
    for kind in pub asc; do
      { printf 'SQLite format 3\0'; head -c 20000 /dev/urandom; } > "$store"
      conf ",\"remote\":\"r:dir\",\"recipient\":\"$t/rt.$kind\""
      PATH="$fake:$origpath" run; name=$(rec 'r["remote_name"]'); path=$(rec 'r["backup"]'); f=$t/remote/r/dir/$name
      { [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [[ "$name" =~ ^[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite\.gpg$ ]] && [ -s "$f" ] \
        && [ "$(head -c 16 "$f" | od -An -v -tx1 | tr -d ' \n')" != 53514c69746520666f726d6174203300 ] \
        && g --output "$t/rt.dec" --decrypt "$f" > /dev/null 2>&1 && cmp -s "$t/rt.dec" "$path" && cmp -s "$t/rt.dec" "$store" \
        && [ "$(sha256sum < "$t/rt.dec" | cut -c1-12)" = "$(sed -E 's/^[0-9]{8}T[0-9]{6}Z-([0-9a-f]{12})\.sqlite\.gpg$/\1/' <<< "$name")" ] \
        && state_clean && ! grep -q PLAIN_COPIED "$t/calls.log"; } || { good=0; bad "round trip ($kind) rc=$rc name=$name $(cat "$t/out" "$t/err")"; gpg_said "$t/rt.$kind"; }
      rm -f "$t/rt.dec"
    done
    [ "$good" -eq 1 ] && ok "round trip: the remote file, decrypted with the test's private key, equals the backup byte for byte (binary and armored recipient), its digest begins with the 12 hex of the name, the name ends .sqlite.gpg, the file is not SQLite"
  else
    bad "round trip: the test could not make its key pair"
  fi
fi
# SQL-core multi-domain store (`files: [{domain, path, sha256}]`) and default store path `/var/lib/ontology-platform/ont/v2`.
# Default store path check (when `store` is omitted from config):
# Isolate from any live PostgreSQL marker at /var/lib/ontology-platform/ont/v2/backend.json.
mkdir -p "$t/iso-pg/dumps"
cat > "$t/iso-ap-pg" <<'PY'
#!/usr/bin/env python3
import os, sys
with open(os.environ["FAKE_LOG"], "a", encoding="utf-8") as log:
    log.write("ap-pg " + " ".join(sys.argv[1:]) + "\n")
sys.exit(1)
PY
chmod 0755 "$t/iso-ap-pg"
rm -rf "$state"; printf '{"state":"%s"}\n' "$state" > "$t/c.json"; : > "$t/calls.log"
ONT_FAIL=1 AP_PG_DIR="$t/iso-pg" AP_PG_BIN="$t/iso-ap-pg" run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["store"]')" = /var/lib/ontology-platform/ont/v2 ] \
  && { grep -qxF 'ont --store /var/lib/ontology-platform/ont/v2 backup' "$t/calls.log" \
       || grep -qxF 'ap-pg dump-hot' "$t/calls.log"; }; } \
  && ok "default store path is /var/lib/ontology-platform/ont/v2" || bad "default store path: $(cat "$t/calls.log") $(cat "$state/last.json")"

# 2. Multi-domain SQL-core backup: copies & encrypts every domain, verifies sha256, prunes per domain, detects unchanged/changed.
sqldir=$t/sql\ v2; mkdir -p "$sqldir"
printf 'SQLite format 3\0work-v1' > "$sqldir/work.sqlite"
printf 'SQLite format 3\0notes-v1' > "$sqldir/notes.sqlite"
rm -rf "$state" "$t/remote/r/dir"; mkdir -p "$t/remote/r/dir"
printf '{"store":"%s","state":"%s","remote":"r:dir","recipient":"%s","keep":2}\n' "$sqldir" "$state" "$rcp" > "$t/c.json"
: > "$t/calls.log"; run
rnames=$(rec 'r["remote_name"]')
IFS=, read -r n1 n2 <<< "$rnames"
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [ "$(rec 'r["code"]')" = null ] \
  && [[ "$n1" =~ ^notes-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite\.gpg$ ]] \
  && [[ "$n2" =~ ^work-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite\.gpg$ ]] \
  && [ "$(gcalls)" -eq 2 ] && [ "$(calls copyto)" -eq 2 ] \
  && tail -n +2 "$t/remote/r/dir/$n1" | cmp -s - "$sqldir/notes.sqlite" \
  && tail -n +2 "$t/remote/r/dir/$n2" | cmp -s - "$sqldir/work.sqlite" \
  && ! grep -q PLAIN_COPIED "$t/calls.log" && state_clean; } \
  && ok "sql multi-domain: encrypts and copies each domain separately, records comma-joined remote_name" \
  || bad "sql multi-domain rc=$rc rnames=$rnames $(cat "$t/out" "$t/err" "$state/last.json")"

# Unchanged multi-domain store: 0 gpg, 0 rclone.
: > "$t/calls.log"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = unchanged ] && nothing_left; } \
  && ok "sql multi-domain unchanged: no gpg and no rclone calls" || bad "sql unchanged rc=$rc"

# Changing one domain triggers re-copy, and per-domain pruning keeps newest keep=2 per domain.
: > "$t/remote/r/dir/notes-20200101T000000Z-aaaaaaaaaaaa.sqlite.gpg"
: > "$t/remote/r/dir/notes-20200201T000000Z-bbbbbbbbbbbb.sqlite.gpg"
: > "$t/remote/r/dir/work-20200101T000000Z-cccccccccccc.sqlite.gpg"
: > "$t/remote/r/dir/work-20200201T000000Z-dddddddddddd.sqlite.gpg"
: > "$t/remote/r/dir/foreign.txt"
sleep 1
printf 'SQLite format 3\0work-v2' > "$sqldir/work.sqlite"
: > "$t/calls.log"; run
notes_cnt=$(ls "$t/remote/r/dir" | grep -cE '^notes-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite\.gpg$')
work_cnt=$(ls "$t/remote/r/dir" | grep -cE '^work-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.sqlite\.gpg$')
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [ "$notes_cnt" -eq 2 ] && [ "$work_cnt" -eq 2 ] \
  && [ -e "$t/remote/r/dir/foreign.txt" ] \
  && [ ! -e "$t/remote/r/dir/notes-20200101T000000Z-aaaaaaaaaaaa.sqlite.gpg" ] \
  && [ ! -e "$t/remote/r/dir/work-20200101T000000Z-cccccccccccc.sqlite.gpg" ]; } \
  && ok "sql multi-domain pruning: keeps newest keep=2 per domain independently, foreign kept" \
  || bad "sql prune rc=$rc notes=$notes_cnt work=$work_cnt $(remote_files)"

# Mismatched sha256 or empty files[] refuses with backup_failed (exit 4) and runs no gpg/rclone.
: > "$t/calls.log"; ONT_BAD_SHA=1 run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = backup_failed ] && nothing_left; } \
  && ok "sql sha256 mismatch: backup_failed, exit 4, nothing encrypted or copied" || bad "sql bad sha rc=$rc"
: > "$t/calls.log"; ONT_EMPTY_FILES=1 run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = backup_failed ] && nothing_left; } \
  && ok "sql empty files[]: backup_failed, exit 4, nothing encrypted or copied" || bad "sql empty files rc=$rc"

# AP_PASS stderr contract: emitted exactly once when INVOCATION_ID is non-empty, absent when unset, bounded <= 32 KiB, no secrets.
check_pass() {
  local want_inv=$1 want_spec=$2
  local cnt
  cnt=$(grep -c '^AP_PASS ' "$t/err" || true)
  [ "$cnt" -eq 1 ] || { echo "expected 1 AP_PASS line, got $cnt: $(cat "$t/err")"; return 1; }
  python3 -I -c '
import json, sys
err_path, want_inv, spec = sys.argv[1], sys.argv[2], sys.argv[3]
lines = [l for l in open(err_path, "r", encoding="utf-8") if l.startswith("AP_PASS ")]
assert len(lines) == 1, lines
line = lines[0]
assert len(line.encode("utf-8")) <= 32768, len(line.encode("utf-8"))
obj = json.loads(line[len("AP_PASS "):])
assert obj["schema"] == 1 and obj["service"] == "ont-backup.service", obj
assert obj["invocation"] == want_inv, obj
names = [m["member"] for m in obj["members"]]
assert len(names) == len(set(names)), ("duplicate member names", obj)
by_m = {m["member"]: m for m in obj["members"]}
for item in spec.split(","):
    if not item:
        continue
    name, res, code = item.split("=")
    m = by_m.get(name)
    assert m is not None, (name, obj)
    assert m["member_result"] == res, (name, m, obj)
    if code != "*":
        assert m["reason_code"] == code, (name, m, obj)
' "$t/err" "$want_inv" "$want_spec"
}
# unset INVOCATION_ID emits no AP_PASS line
conf "$R"; echo pass-unset > "$store"; env -u INVOCATION_ID AP_BACKUP_CONFIG="$t/c.json" bash "$script" > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 0 ] && ! grep -q '^AP_PASS ' "$t/err"; } && ok "AP_PASS omitted when INVOCATION_ID unset" || bad "AP_PASS unset rc=$rc $(cat "$t/err")"
# ok remote copy + prune (includes config, lock, backup, retention, remote_encrypt, remote_copy, remote_list, remote_verify, remote_prune, finish — all unique)
vclean; conf "$R,\"keep\":1"; echo pass-ok > "$store"; INVOCATION_ID=bk-ok run
{ [ "$rc" -eq 0 ] && check_pass bk-ok "config=ok=ok,lock=ok=ok,backup=ok=ok,retention=ok=ok,remote_encrypt=ok=ok,remote_copy=ok=ok,remote_list=ok=ok,remote_verify=ok=ok,remote_prune=ok=ok,finish=ok=ok" && ! grep -q SECRET_TOKEN "$t/err"; } \
  && ok "AP_PASS ok copy+prune: single bounded line, all 10 unique members ok, no secrets" || bad "AP_PASS ok rc=$rc $(cat "$t/err")"
# unchanged remote
INVOCATION_ID=bk-unchanged run
{ [ "$rc" -eq 0 ] && check_pass bk-unchanged "config=ok=ok,lock=ok=ok,backup=ok=ok,retention=ok=ok,remote_copy=skipped=unchanged,finish=ok=ok"; } \
  && ok "AP_PASS unchanged: backup/retention/finish ok, remote_copy skipped" || bad "AP_PASS unchanged rc=$rc $(cat "$t/err")"
# busy lock
flock "$state/lock" sleep 20 & holder=$!; sleep 0.5; INVOCATION_ID=bk-busy run; pkill -P "$holder"; kill "$holder" 2> /dev/null; wait "$holder" 2> /dev/null
{ [ "$rc" -eq 0 ] && check_pass bk-busy "config=ok=ok,lock=skipped=busy,backup=skipped=busy,remote_copy=skipped=busy"; } \
  && ok "AP_PASS busy lock: exit 0, config ok, lock/backup/remote_copy skipped" || bad "AP_PASS busy rc=$rc $(cat "$t/err")"
# remote copy failure
vclean; echo pass-copy-fail > "$store"; INVOCATION_ID=bk-copy-fail RCLONE_FAIL=copyto RCLONE_ERR='timeout' run
{ [ "$rc" -eq 3 ] && check_pass bk-copy-fail "config=ok=ok,lock=ok=ok,backup=ok=ok,retention=ok=ok,remote_encrypt=ok=ok,remote_copy=failed=remote_copy_failed,finish=ok=ok" && ! grep -q SECRET_TOKEN "$t/err"; } \
  && ok "AP_PASS copy fail: backup/encrypt/finish ok, remote_copy failed" || bad "AP_PASS copy fail rc=$rc $(cat "$t/err")"
# remote lsf failure
vclean; echo pass-lsf-fail > "$store"; INVOCATION_ID=bk-lsf-fail RCLONE_FAIL=lsf RCLONE_ERR='not found' run
{ [ "$rc" -eq 3 ] && check_pass bk-lsf-fail "config=ok=ok,lock=ok=ok,backup=ok=ok,retention=ok=ok,remote_encrypt=ok=ok,remote_copy=ok=ok,remote_list=failed=remote_list_failed,finish=ok=ok" && ! grep -q SECRET_TOKEN "$t/err"; } \
  && ok "AP_PASS lsf fail: copy/finish ok, remote_list failed" || bad "AP_PASS lsf fail rc=$rc $(cat "$t/err")"
# remote prune failure
vclean; echo pass-prune-fail > "$store"; INVOCATION_ID=bk-prune-fail RCLONE_FAIL=deletefile RCLONE_ERR='404' run
{ [ "$rc" -eq 3 ] && check_pass bk-prune-fail "config=ok=ok,lock=ok=ok,backup=ok=ok,retention=ok=ok,remote_encrypt=ok=ok,remote_copy=ok=ok,remote_list=ok=ok,remote_verify=ok=ok,remote_prune=failed=remote_prune_failed,finish=ok=ok" && ! grep -q SECRET_TOKEN "$t/err"; } \
  && ok "AP_PASS prune fail: copy/list/verify/finish ok, remote_prune failed" || bad "AP_PASS prune fail rc=$rc $(cat "$t/err")"
# backup failure
INVOCATION_ID=bk-bkp-fail ONT_FAIL=1 run
{ [ "$rc" -eq 4 ] && check_pass bk-bkp-fail "config=ok=ok,lock=ok=ok,backup=failed=backup_failed,remote_copy=skipped=backup_failed,finish=ok=ok"; } \
  && ok "AP_PASS backup fail: backup failed, remote_copy skipped, finish ok" || bad "AP_PASS bkp fail rc=$rc $(cat "$t/err")"
# early config refusals
INVOCATION_ID=bk-cfg-empty AP_BACKUP_CONFIG="" bash "$script" > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 2 ] && check_pass bk-cfg-empty "config=failed=config_empty"; } \
  && ok "AP_PASS empty AP_BACKUP_CONFIG: config failed" || bad "AP_PASS cfg empty rc=$rc $(cat "$t/err")"
echo 'not json' > "$t/c.json"; INVOCATION_ID=bk-cfg-bad run
{ [ "$rc" -eq 2 ] && check_pass bk-cfg-bad "config=failed=config_invalid"; } \
  && ok "AP_PASS invalid config JSON: config failed" || bad "AP_PASS cfg bad rc=$rc $(cat "$t/err")"
# python3 unavailable (PATH=/nonexistent): pure-bash fallback still emits 1 valid AP_PASS line
conf "$R"
env -i PATH=/nonexistent INVOCATION_ID='bk-nopy/1"2' AP_BACKUP_CONFIG="$t/c.json" /bin/bash "$script" > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 2 ] && check_pass 'bk-nopy_1_2' "config=failed=config_invalid"; } \
  && ok "AP_PASS PATH=/nonexistent: pure-bash fallback emits 1 valid JSON line" || bad "AP_PASS nopy rc=$rc $(cat "$t/err")"

# PostgreSQL backend.json support: refuses invalid markers, uses `ap-pg dump-hot` (never `ont backup`),
# uploads `pg-hot-<stamp>-<12hex>.dump.gpg`, prunes only pg-hot-*.dump.gpg while leaving legacy .sqlite.gpg untouched.
export AP_PG_DIR=$t/pg-dir
mkdir -p "$AP_PG_DIR/dumps"
cat > "$fake/ap-pg" <<'FAKE'
#!/usr/bin/env bash
[ "$1" = dump-hot ] && [ "$#" -eq 1 ] || { echo "fake ap-pg: unexpected: $*" >> "$FAKE_LOG"; exit 9; }
echo "ap-pg $*" >> "$FAKE_LOG"
[ -z "${AP_PG_FAIL:-}" ] || { echo '{"ok":false,"verb":"dump-hot","error":"pg_dump_failed"}'; exit 1; }
mkdir -p "$AP_PG_DIR/dumps"
f=$AP_PG_DIR/dumps/ap-pg-hot-20261219T000000Z.dump
if [ "${AP_PG_BAD_PATH:-}" = outside ]; then
  f=$FAKE_DIR/outside-dump.dump
elif [ "${AP_PG_BAD_PATH:-}" = badname ]; then
  f=$AP_PG_DIR/dumps/not-a-hot-dump.dump
fi
tar -cf "$f" -C "$FAKE_DIR/pg-src" .
sz=$(stat -c %s "$f")
[ -z "${AP_PG_BAD_BYTES:-}" ] || sz=$((sz + 1))
printf '{"ok":true,"verb":"dump-hot","file":"%s","databases":["corpus"],"bytes":%s,"kept":1,"removed":[]}\n' "$f" "$sz"
FAKE
chmod +x "$fake/ap-pg"

pgsrc=$t/pg-src; mkdir -p "$pgsrc"; printf 'PGDMP-v1' > "$pgsrc/corpus.dump"
pgstore=$t/pg-store; mkdir -p "$pgstore"
valid_pg_marker='{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"corpus","user":"ont_engine","domains":[{"name":"work","pg_schema":"work"},{"name":"academy_memory","pg_schema":"academy_memory"}]}'

# Invalid / corrupt / edge-case / symlink / non-regular backend.json markers refuse cleanly (exit 2), before lock, nothing run.
rm -rf "$state"; printf '{"store":"%s","state":"%s"%s}\n' "$pgstore" "$state" "$R" > "$t/c.json"
good=1
for bad_marker in \
  'not json' \
  '{"backend":"postgres"}' \
  '{"backend":"sqlite","backend":"sqlite"}' \
  '{"backend":"sqlite","extra":1}' \
  '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"corpus","user":"ont_engine"}' \
  '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":true,"database":"corpus","user":"ont_engine","domains":[{"name":"work","pg_schema":"work"}]}' \
  '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":"5432","database":"corpus","user":"ont_engine","domains":[{"name":"work","pg_schema":"work"}]}' \
  '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"corpus","user":"ont_engine","domains":[]}' \
  '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"corpus","user":"ont_engine","domains":[{"name":"work","pg_schema":"Work"}]}' \
  '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"corpus","user":"ont_engine","domains":[{"name":"work","pg_schema":"work"},{"name":"other","pg_schema":"work"}]}' \
  '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"corpus","user":"ont_engine","domains":[{"name":"work","pg_schema":"work"}],"password":"secret"}'
do
  rm -rf "$state"; printf '%s\n' "$bad_marker" > "$pgstore/backend.json"; : > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg run
  { [ "$rc" -eq 2 ] && [ ! -e "$state" ] && [ ! -s "$t/calls.log" ]; } || { good=0; bad "pg bad marker rc=$rc marker=$bad_marker"; }
done
# >4096 bytes marker
rm -rf "$state"; python3 -I -c 'import sys; open(sys.argv[1],"w").write("{\"backend\":\"sqlite\",\"pad\":\"" + "a"*4200 + "\"}")' "$pgstore/backend.json"; : > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg run
{ [ "$rc" -eq 2 ] && [ ! -e "$state" ] && [ ! -s "$t/calls.log" ]; } || { good=0; bad "pg oversized marker rc=$rc"; }
# non-regular file (directory)
rm -rf "$state" "$pgstore/backend.json"; mkdir -p "$pgstore/backend.json"; : > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg run
{ [ "$rc" -eq 2 ] && [ ! -e "$state" ] && [ ! -s "$t/calls.log" ]; } || { good=0; bad "pg dir marker rc=$rc"; }
rm -rf "$pgstore/backend.json"
# symlink
rm -rf "$state"; ln -s "$t/nonexistent" "$pgstore/backend.json"; : > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg run
{ [ "$rc" -eq 2 ] && [ ! -e "$state" ] && [ ! -s "$t/calls.log" ]; } || { good=0; bad "pg symlink marker rc=$rc"; }
rm -f "$pgstore/backend.json"
[ "$good" -eq 1 ] && ok "backend.json invalid/corrupt/dupes/oversized/dir/port/schema/empty-domains/extra/symlink markers: exit 2, no state dir, nothing run"

# Explicit {"backend":"sqlite"} marker stays on SQLite path (`ont backup`, never `ap-pg`).
sq_marker_store=$t/sq-marker; mkdir -p "$sq_marker_store"
printf 'SQLite format 3\0work-m1' > "$sq_marker_store/work.sqlite"
printf '{"backend":"sqlite"}\n' > "$sq_marker_store/backend.json"
rm -rf "$state" "$t/remote/r/dir"; mkdir -p "$t/remote/r/dir"
printf '{"store":"%s","state":"%s","remote":"r:dir","recipient":"%s"}\n' "$sq_marker_store" "$state" "$rcp" > "$t/c.json"
: > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg run
{ [ "$rc" -eq 0 ] && grep -q '^ont --store ' "$t/calls.log" && ! grep -q '^ap-pg ' "$t/calls.log"; } \
  && ok "explicit backend.json sqlite: uses ont backup, never ap-pg" || bad "sqlite marker rc=$rc $(cat "$t/calls.log")"

# Valid postgresql marker: calls `ap-pg dump-hot` (never `ont backup`), uploads pg-hot-*.dump.gpg,
# prunes only pg-hot-*.dump.gpg while leaving legacy .sqlite.gpg untouched.
printf '%s\n' "$valid_pg_marker" > "$pgstore/backend.json"
rm -rf "$state" "$t/remote/r/dir"; mkdir -p "$t/remote/r/dir"
: > "$t/remote/r/dir/work-20200101T000000Z-aaaaaaaaaaaa.sqlite.gpg"
: > "$t/remote/r/dir/pg-hot-20200101T000000Z-bbbbbbbbbbbb.dump.gpg"
: > "$t/remote/r/dir/pg-hot-20200201T000000Z-cccccccccccc.dump.gpg"
: > "$t/remote/r/dir/notes.txt"
printf '{"store":"%s","state":"%s","remote":"r:dir","recipient":"%s","keep":2}\n' "$pgstore" "$state" "$rcp" > "$t/c.json"
: > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg run; pg_name=$(rec 'r["remote_name"]'); pg_sha=$(rec 'r["sha256"]')
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && [ "$(rec 'r["code"]')" = null ] \
  && [[ "$pg_name" =~ ^pg-hot-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.dump\.gpg$ ]] \
  && [[ "$pg_name" == *"-${pg_sha:0:12}.dump.gpg" ]] \
  && grep -qxF 'ap-pg dump-hot' "$t/calls.log" && ! grep -q '^ont ' "$t/calls.log" \
  && [ "$(rec 'list(r)')" = "['at', 'store', 'backup', 'sha256', 'bytes', 'retention_failure', 'remote', 'remote_name', 'recipient_sha256', 'deleted', 'code']" ] \
  && [ -e "$t/remote/r/dir/$pg_name" ] \
  && [ ! -e "$t/remote/r/dir/pg-hot-20200101T000000Z-bbbbbbbbbbbb.dump.gpg" ] \
  && [ -e "$t/remote/r/dir/pg-hot-20200201T000000Z-cccccccccccc.dump.gpg" ] \
  && [ -e "$t/remote/r/dir/work-20200101T000000Z-aaaaaaaaaaaa.sqlite.gpg" ] \
  && [ -e "$t/remote/r/dir/notes.txt" ] \
  && [ "$(rec 'r["deleted"]')" = "['pg-hot-20200101T000000Z-bbbbbbbbbbbb.dump.gpg']" ] \
  && ! grep -rq SECRET_TOKEN "$t/out" "$t/err" "$state" \
  && state_clean; } \
  && ok "pg dump-hot: calls ap-pg (not ont), uploads pg-hot-*.dump.gpg, prunes pg-hot only, preserves legacy .sqlite.gpg and exact last.json schema" \
  || bad "pg dump-hot rc=$rc name=$pg_name $(cat "$t/out" "$t/err" "$t/calls.log" "$state/last.json")"

# Unchanged PG dump digest -> remote unchanged, 0 gpg, 0 rclone.
: > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = unchanged ] && nothing_left; } \
  && ok "pg unchanged digest: no gpg and no rclone calls" || bad "pg unchanged rc=$rc"

# Default ap-pg resolution without AP_PG_BIN override (invokes sibling python3 -I -B <dir>/ap-pg, not PATH).
sib=$t/sib; mkdir -p "$sib"
cp "$script" "$sib/backup-store.sh"
cat > "$sib/ap-pg" <<'PY'
import json, os, sys, tarfile
assert sys.argv[1:] == ["dump-hot"], sys.argv
with open(os.environ["FAKE_LOG"], "a", encoding="utf-8") as log:
    log.write("sib-ap-pg dump-hot\n")
dumps = os.path.join(os.environ["AP_PG_DIR"], "dumps")
os.makedirs(dumps, exist_ok=True)
f = os.path.join(dumps, "ap-pg-hot-20261219T000001Z.dump")
with tarfile.open(f, "w") as tf:
    tf.add(os.path.join(os.environ["FAKE_DIR"], "pg-src", "corpus.dump"), arcname="corpus.dump")
print(json.dumps({"ok": True, "verb": "dump-hot", "file": f, "databases": ["corpus"], "bytes": os.path.getsize(f), "kept": 1, "removed": []}))
PY
printf 'PGDMP-v2-sib' > "$pgsrc/corpus.dump"
: > "$t/calls.log"
env -u AP_PG_BIN AP_BACKUP_CONFIG="$t/c.json" bash "$sib/backup-store.sh" > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] && grep -qxF 'sib-ap-pg dump-hot' "$t/calls.log"; } \
  && ok "pg default resolution without AP_PG_BIN: invokes sibling ap-pg via python3 -I -B" \
  || bad "pg sibling rc=$rc $(cat "$t/out" "$t/err" "$t/calls.log")"

# ap-pg failure, byte-size mismatch, or path outside AP_PG_DIR/dumps / bad basename -> exit 4, backup_failed, nothing encrypted or copied.
: > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg AP_PG_FAIL=1 run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = backup_failed ] && nothing_left && state_clean; } \
  && ok "pg dump-hot failure: exit 4, backup_failed, nothing encrypted or copied" || bad "pg fail rc=$rc"
: > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg AP_PG_BAD_BYTES=1 run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = backup_failed ] && nothing_left && state_clean; } \
  && ok "pg dump-hot byte mismatch: exit 4, backup_failed, nothing encrypted or copied" || bad "pg bad bytes rc=$rc"
: > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg AP_PG_BAD_PATH=outside run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = backup_failed ] && nothing_left && state_clean; } \
  && ok "pg dump-hot path outside AP_PG_DIR/dumps: exit 4, backup_failed, nothing encrypted or copied" || bad "pg bad path outside rc=$rc"
: > "$t/calls.log"; AP_PG_BIN=$fake/ap-pg AP_PG_BAD_PATH=badname run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = backup_failed ] && nothing_left && state_clean; } \
  && ok "pg dump-hot invalid dump basename: exit 4, backup_failed, nothing encrypted or copied" || bad "pg bad path name rc=$rc"

# Academy SQLite store: Tier-1 `ONT_ROLE=academy ont --sql-store <dir> describe == ok`,
# `--verify-restore` closes the same-digest unchanged bypass, and OS clock remote prune gate (< 1797836220)
# blocks `rclone deletefile` for academy* domains while preserving older remote copies.
acad_store=$t/acad-store; mkdir -p "$acad_store"
printf 'SQLite format 3\0acad-mem-1' > "$acad_store/academy_memory.sqlite"
printf 'SQLite format 3\0acad-read-1' > "$acad_store/academy_read.sqlite"
rm -rf "$state" "$t/remote/r/dir"; mkdir -p "$t/remote/r/dir"
: > "$t/remote/r/dir/academy_memory-20200101T000000Z-aaaaaaaaaaaa.sqlite.gpg"
: > "$t/remote/r/dir/academy_memory-20200201T000000Z-bbbbbbbbbbbb.sqlite.gpg"
: > "$t/remote/r/dir/academy_read-20200101T000000Z-cccccccccccc.sqlite.gpg"
: > "$t/remote/r/dir/academy_read-20200201T000000Z-dddddddddddd.sqlite.gpg"
printf '{"store":"%s","state":"%s","remote":"r:dir","recipient":"%s","keep":1}\n' "$acad_store" "$state" "$rcp" > "$t/c.json"

# 1a. Missing roles.json on a role-checked academy store -> exit 4, tier1_verify_failed, zero gpg/rclone calls.
: > "$t/calls.log"; run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = tier1_verify_failed ] && nothing_left && state_clean; } \
  && ok "academy missing roles.json: exit 4, tier1_verify_failed, nothing encrypted or copied" \
  || bad "academy missing roles.json rc=$rc $(cat "$t/out" "$t/err" "$t/calls.log")"

# 1b. Symlink roles.json -> rejected before invoking describe (exit 4, tier1_verify_failed).
acad_uid=$(id -u)
printf '{"principals":{"uid:%s":["academy"]}}\n' "$acad_uid" > "$t/outside-roles.json"
chmod 0600 "$t/outside-roles.json"
ln -s "$t/outside-roles.json" "$acad_store/roles.json"
: > "$t/calls.log"; run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = tier1_verify_failed ] && ! grep -q '^ont --role=academy' "$t/calls.log" && nothing_left && state_clean; } \
  && ok "academy symlink roles.json: exit 4, tier1_verify_failed before describe" \
  || bad "academy symlink roles.json rc=$rc $(cat "$t/out" "$t/err" "$t/calls.log")"
rm -f "$acad_store/roles.json"

# 1c. Group-writable or world-writable roles.json -> rejected before invoking describe (exit 4, tier1_verify_failed).
printf '{"principals":{"uid:%s":["academy"]}}\n' "$acad_uid" > "$acad_store/roles.json"
for bad_mode in 0660 0646; do
  chmod "$bad_mode" "$acad_store/roles.json"
  : > "$t/calls.log"; run
  { [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = tier1_verify_failed ] && ! grep -q '^ont --role=academy' "$t/calls.log" && nothing_left && state_clean; } \
    && ok "academy roles.json mode $bad_mode: exit 4, tier1_verify_failed before describe" \
    || bad "academy roles.json mode $bad_mode rc=$rc $(cat "$t/out" "$t/err" "$t/calls.log")"
done

# 1d. Valid regular roles.json that does not admit academy -> exit 4, tier1_verify_failed.
printf '{"principals":{"uid:%s":["reader"]}}\n' "$acad_uid" > "$acad_store/roles.json"
chmod 0644 "$acad_store/roles.json"
: > "$t/calls.log"; run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = tier1_verify_failed ] && grep -q '^ont --role=academy --sql-store ' "$t/calls.log" && nothing_left && state_clean; } \
  && ok "academy roles.json without academy role: exit 4, tier1_verify_failed" \
  || bad "academy roles.json unlisted rc=$rc $(cat "$t/out" "$t/err" "$t/calls.log")"

# Install valid 0644 roles.json admitting academy for the current uid (copied as 0600 into t1dir).
printf '{"principals":{"uid:%s":["academy"]}}\n' "$acad_uid" > "$acad_store/roles.json"
chmod 0644 "$acad_store/roles.json"

# 1e. Academy Tier-1 verify failure -> exit 4, code tier1_verify_failed, zero gpg/rclone calls.
: > "$t/calls.log"; ONT_DESCRIBE_FAIL=1 run
{ [ "$rc" -eq 4 ] && [ "$(rec 'r["code"]')" = tier1_verify_failed ] && nothing_left && state_clean; } \
  && ok "academy Tier-1 describe failure: exit 4, tier1_verify_failed, nothing encrypted or copied" \
  || bad "academy tier1 fail rc=$rc $(cat "$t/out" "$t/err" "$t/calls.log")"

# 2. Academy Tier-1 describe == ok -> uploads encrypted copies; before 2026-12-21T06:57:00Z (1797836220)
# remote deletefile is blocked on academy* domains even with keep=1.
: > "$t/calls.log"; run
now_epoch=$(date -u +%s)
if [ "$now_epoch" -lt 1797836220 ]; then
  { [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] \
    && grep -q '^ont --role=academy --sql-store ' "$t/calls.log" \
    && [ "$(calls deletefile)" -eq 0 ] \
    && [ -e "$t/remote/r/dir/academy_memory-20200101T000000Z-aaaaaaaaaaaa.sqlite.gpg" ] \
    && [ -e "$t/remote/r/dir/academy_read-20200101T000000Z-cccccccccccc.sqlite.gpg" ] \
    && state_clean; } \
    && ok "academy Tier-1 ok + pre-gate OS clock (< 1797836220) blocks remote deletefile" \
    || bad "academy pre-gate rc=$rc deletes=$(calls deletefile) $(cat "$t/calls.log" "$state/last.json")"
else
  { [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] \
    && grep -q '^ont --role=academy --sql-store ' "$t/calls.log" \
    && state_clean; } \
    && ok "academy Tier-1 ok (post-gate OS clock >= 1797836220)" \
    || bad "academy post-gate rc=$rc $(cat "$t/calls.log" "$state/last.json")"
fi

# 3. Same digest WITHOUT --verify-restore -> unchanged (0 gpg, 0 rclone);
# same digest WITH --verify-restore -> closes bypass (runs encrypt + copy + verify!).
: > "$t/calls.log"; run
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = unchanged ] && nothing_left; } \
  && ok "academy same-digest without --verify-restore: unchanged" \
  || bad "academy unchanged rc=$rc $(cat "$t/calls.log")"
: > "$t/calls.log"
AP_BACKUP_CONFIG=$t/c.json bash "$script" --verify-restore > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 0 ] && [ "$(rec 'r["remote"]')" = copied ] \
  && grep -q '^ont --role=academy --sql-store ' "$t/calls.log" \
  && [ "$(gcalls)" -eq 2 ] && [ "$(calls copyto)" -eq 2 ] && state_clean; } \
  && ok "academy --verify-restore closes same-digest bypass (Tier-1 + encrypt + copy + verify)" \
  || bad "academy verify-restore rc=$rc $(cat "$t/calls.log" "$state/last.json")"

# 4. Unknown CLI flag -> exit 2 before lock.
AP_BACKUP_CONFIG=$t/c.json bash "$script" --unknown-flag > "$t/out" 2> "$t/err"; rc=$?
[ "$rc" -eq 2 ] && ok "unknown argument refused with exit 2" || bad "unknown flag rc=$rc"

# 5. Missing non-default AP_BACKUP_CONFIG fails closed (exit 2) before lock and never falls back to ont/v2 defaults.
rm -rf "$state"; : > "$t/calls.log"
INVOCATION_ID=bk-cfg-missing AP_BACKUP_SERVICE=ont-backup-academy.service \
  AP_BACKUP_CONFIG="$t/nonexistent/backup-academy.json" bash "$script" > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 2 ] && [ ! -e "$state" ] && [ ! -s "$t/calls.log" ] && [ -z "$(cat "$t/out")" ] \
  && python3 -I -c '
import json, sys
lines = [l for l in open(sys.argv[1], "r", encoding="utf-8") if l.startswith("AP_PASS ")]
assert len(lines) == 1, lines
obj = json.loads(lines[0][len("AP_PASS "):])
assert obj["service"] == "ont-backup-academy.service", obj
assert obj["invocation"] == "bk-cfg-missing", obj
by_m = {m["member"]: m for m in obj["members"]}
assert by_m["config"]["member_result"] == "failed" and by_m["config"]["reason_code"] == "config_missing", obj
' "$t/err"; } \
  && ok "missing non-default AP_BACKUP_CONFIG: exit 2, config_missing, zero calls, no fallback to ont/v2" \
  || bad "missing non-default config rc=$rc out=$(cat "$t/out") err=$(cat "$t/err") calls=$(cat "$t/calls.log")"

acad_wrap=$(dirname "$script")/ap-academy-backup
if [ -x "$acad_wrap" ]; then
  : > "$t/calls.log"
  AP_BACKUP_STORE_SCRIPT="$script" AP_BACKUP_CONFIG="$t/nonexistent/backup-academy.json" \
    bash "$acad_wrap" > "$t/out" 2> "$t/err"; rc=$?
  { [ "$rc" -eq 2 ] && [ ! -s "$t/calls.log" ] && [ -z "$(cat "$t/out")" ]; } \
    && ok "ap-academy-backup with missing config: exit 2, zero calls" \
    || bad "ap-academy-backup missing config rc=$rc out=$(cat "$t/out") err=$(cat "$t/err")"
fi

# the home of the user was neither read nor written: HOME is still empty and GNUPGHOME was never made.
[ -z "$(ls -A "$HOME")" ] && [ ! -e "$GNUPGHOME" ] && ok "the GnuPG home of the user is untouched (HOME empty, GNUPGHOME not made)" || bad "HOME or GNUPGHOME touched: $(ls -A "$HOME")"
[ "$fails" -eq 0 ] && echo "test-backup-store: PASS" || { echo "test-backup-store: $fails FAILED"; exit 1; }
